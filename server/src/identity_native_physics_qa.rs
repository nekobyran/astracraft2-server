//! Private physics diagnostics for a selected synthetic account on a debug loopback server.
use super::{ClearFrame, IdentityCore, PlayerId, unix_millis, wire};
use crate::arena::combat::grid_position_key;
use crate::arena::{ArenaMember, ArenaRoom};
use crate::client_gameplay::{ClientSnapshot, InputSync, PosForce, ToggleClientSimulateReply};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const TARGET_ENV: &str = "ASTRACRAFT_NATIVE_PHYSICS_QA_PLAYER";
const COM_Z_ENV: &str = "ASTRACRAFT_NATIVE_PHYSICS_QA_COM_Z";
const TRAINING_SPAWN_RISE_ENV: &str = "ASTRACRAFT_NATIVE_PHYSICS_QA_TRAINING_SPAWN_RISE";

#[derive(Clone, Copy)]
pub(super) struct NativePhysicsQa {
    pub(super) player: PlayerId,
    com_z: Option<f32>,
    training_spawn_rise: Option<f32>,
}

impl IdentityCore {
    pub(crate) fn with_native_physics_qa(mut self, loopback: bool) -> Self {
        if cfg!(debug_assertions) && loopback {
            self.native_physics_qa = std::env::var(TARGET_ENV)
                .ok()
                .and_then(|value| value.parse().ok())
                .filter(|id: &i64| *id > 0)
                .map(|id| NativePhysicsQa {
                    player: PlayerId::from_i64(id),
                    com_z: std::env::var(COM_Z_ENV).ok().and_then(|value| {
                        let override_z = value.parse::<f32>().ok().filter(|z| z.is_finite());
                        if override_z.is_none() {
                            eprintln!("native_physics_qa invalid COM z override");
                        }
                        override_z
                    }),
                    training_spawn_rise: std::env::var(TRAINING_SPAWN_RISE_ENV).ok().and_then(
                        |value| {
                            let rise = value
                                .parse::<f32>()
                                .ok()
                                .filter(|rise| (0.0..=100.0).contains(rise));
                            if rise.is_none() {
                                eprintln!("native_physics_qa invalid training spawn rise");
                            }
                            rise
                        },
                    ),
                });
        }
        self
    }
}

fn emit(kind: &str, sample: Value) {
    eprintln!(
        "native_physics_qa {}",
        json!({"kind":kind,"epoch_ms":unix_millis().ok(),"sample":sample})
    );
}

impl NativePhysicsQa {
    pub(super) fn training_spawn_pose(
        &self,
        player: PlayerId,
        room: &ArenaRoom,
    ) -> Option<([f32; 3], [f32; 4])> {
        if player != self.player || room.match_type() != 400 || room.scene_id() & 255 != 203 {
            return None;
        }
        let mut snapshot = room.world.initial_snapshot();
        snapshot.pos[1] += self.training_spawn_rise?;
        Some((snapshot.pos, snapshot.rotation))
    }

    pub(super) fn apply_tank_override(&self, player: PlayerId, frames: &mut [ClearFrame]) {
        let Some(z) = self.com_z.filter(|_| player == self.player) else {
            return;
        };
        let guid = (player.get() as u64).to_be_bytes();
        for frame in frames {
            let Some((1000, offset)) = wire::decode_message_id(&frame.body) else {
                continue;
            };
            let payload = &mut frame.body[offset..];
            if payload.len() >= 42 && payload.starts_with(&guid) {
                let center_z = payload.len() - 16;
                payload[center_z..center_z + 4].copy_from_slice(&z.to_be_bytes());
            }
        }
    }

    pub(super) fn observe_outbound(&self, player: PlayerId, frames: &[ClearFrame]) {
        if player != self.player {
            return;
        }
        let guid = (player.get() as u64).to_be_bytes();
        for frame in frames {
            let Some((id, offset)) = wire::decode_message_id(&frame.body) else {
                continue;
            };
            let payload = &frame.body[offset..];
            match id {
                1220 if payload.len() == 6 => emit(
                    "stage_finish",
                    json!({
                        "stage":u32::from_be_bytes(payload[2..6].try_into().unwrap()),
                        "result":payload[0], "first_pass":payload[1],
                    }),
                ),
                45 if payload.len() >= 12 => emit(
                    "scene_enter",
                    json!({
                        "scene_id":u64::from_be_bytes(payload[..8].try_into().unwrap()),
                        "match_type":u32::from_be_bytes(payload[8..12].try_into().unwrap())
                    }),
                ),
                1000 if payload.len() >= 42 && payload.starts_with(&guid) => {
                    let source = u16::from_be_bytes(payload[8..10].try_into().unwrap());
                    let blueprint_id = u32::from_be_bytes(payload[10..14].try_into().unwrap());
                    let tail = payload.len() - 28;
                    let value = |i: usize| read_float(payload, tail + i * 4);
                    emit(
                        "tank_update",
                        json!({
                            "source":source,"blueprint_id":blueprint_id,
                            "mass":value(0),
                            "mass_center":[value(1),value(2),value(3)],
                            "inertia_tensor":[value(4),value(5),value(6)]
                        }),
                    );
                }
                110 if payload.len() == 68 && payload.starts_with(&guid) => {
                    let vector = |offset| {
                        [
                            read_float(payload, offset),
                            read_float(payload, offset + 4),
                            read_float(payload, offset + 8),
                        ]
                    };
                    let [qx, qy, qz] = vector(26);
                    emit(
                        "initial_pose",
                        json!({
                            "frame":u32::from_be_bytes(payload[8..12].try_into().unwrap()),
                            "position":vector(14),"rotation":[qx,qy,qz,read_float(payload,38)],
                            "velocity":vector(42),"angular_velocity":vector(54)
                        }),
                    );
                }
                111 if payload.len() == 6 => emit(
                    "simulate_request",
                    json!({
                        "frame":u32::from_be_bytes(payload[..4].try_into().unwrap()),
                        "wire_flag":payload[4],
                        "wire_aux_flag":payload[5]
                    }),
                ),
                390 | 391 | 392 => {
                    if let Some((kind, sample)) = server_force_event(id, payload) {
                        emit(kind, sample);
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn stage_hit(stage: u32, weapon: u32, hit: &crate::arena::HitOutcome) {
    emit("stage_hit", json!({
        "stage":stage, "weapon":weapon, "block_type":hit.block_type,
        "before":hit.before_hp, "after":hit.after_hp, "core_broken":hit.core_broken,
    }));
}

fn read_float(data: &[u8], offset: usize) -> f32 {
    f32::from_be_bytes(data[offset..offset + 4].try_into().unwrap())
}

/// Decode only the selected client's fixed-length server force messages.
/// The malformed case records the message and length without the raw body.
fn server_force_event(id: u16, payload: &[u8]) -> Option<(&'static str, Value)> {
    let expected = match id {
        390 => 36,
        391 => 12,
        392 => 40,
        _ => return None,
    };
    if payload.len() != expected {
        return Some((
            "server_force_invalid",
            json!({"message_id": id, "payload_len": payload.len()}),
        ));
    }
    let uint = |offset| u32::from_be_bytes(payload[offset..offset + 4].try_into().unwrap());
    let force_id = uint(0);
    if id == 391 {
        return Some((
            "server_force_end",
            json!({
                "force_id": force_id,
                "old_frame_end": uint(4),
                "frame_end": uint(8)
            }),
        ));
    }
    let vector = |offset| {
        [
            read_float(payload, offset),
            read_float(payload, offset + 4),
            read_float(payload, offset + 8),
        ]
    };
    let direction = vector(4);
    let position = vector(16);
    let decrease_rate = i32::from_be_bytes(payload[28..32].try_into().unwrap());
    let mut sample = json!({
        "force_id": force_id,
        "direction": direction,
        "direction_finite": direction.iter().all(|value| value.is_finite()),
        "position": position,
        "position_finite": position.iter().all(|value| value.is_finite()),
        "decrease_rate": decrease_rate
    });
    let object = sample.as_object_mut().expect("force sample is an object");
    if id == 390 {
        object.insert("lasting_frames".into(), json!(uint(32)));
        Some(("server_force_begin", sample))
    } else {
        object.insert("frame_begin".into(), json!(uint(32)));
        object.insert("frame_end".into(), json!(uint(36)));
        Some(("server_force_sync", sample))
    }
}

/// Record nonzero force values only. Counts distinguish an empty array from
/// explicitly supplied zero entries. Non-finite values are marked because JSON
/// represents them as null.
fn force_summary(forces: &[PosForce]) -> Value {
    let nonzero: Vec<_> = forces
        .iter()
        .filter(|force| force.value.iter().any(|value| *value != 0.0))
        .map(|force| {
            json!({
                "value": force.value,
                "value_finite": force.value.iter().all(|value| value.is_finite()),
                "position": force.pos,
                "position_finite": force.pos.iter().all(|value| value.is_finite()),
                "mode": force.mode
            })
        })
        .collect();
    json!({
        "count": forces.len(),
        "nonzero_count": nonzero.len(),
        "entries": nonzero
    })
}

pub(super) fn pose(snapshot: &ClientSnapshot) {
    emit(
        "pose",
        json!({
            "frame":snapshot.frame_cnt,"position":snapshot.pos,
            "rotation":snapshot.rotation,"velocity":snapshot.velocity,
            "angular_velocity":snapshot.angular_velocity,"grounded":snapshot.grounded,
            "in_contact":snapshot.in_contact
        }),
    );
}

pub(super) fn showroom_barrel(
    member: &ArenaMember,
    block: &crate::trial_messages::BlueprintBlock,
    extra: &Value,
) {
    let planned = <[i16; 3]>::try_from(block.position.as_slice()).ok();
    let mount = planned.map(|grid| {
        crate::arena::volley::block_world_position(member.snapshot, grid_position_key(grid))
    });
    let barrel = member.barrels.get(&block.id);
    let vectors: Vec<_> = barrel.into_iter().flat_map(|entry| {
        entry.positions.iter().zip(&entry.directions).map(move |(pos, dir)| {
            let offset = mount.map(|center| {
                (0..3).map(|axis| (pos[axis] - center[axis]).powi(2)).sum::<f32>().sqrt()
            });
            json!({"socket":pos,"direction":dir,"from_mount":offset,
                   "direction_norm":dir.iter().map(|x| x * x).sum::<f32>().sqrt()})
        })
    }).collect();
    emit("showroom_barrel", json!({
        "grid":planned,"mount":mount,"selected_sync":barrel.map(|entry| entry.selected),
        "explicit_cast_selection":extra.get("select_barrel"),
        "target_count":extra.get("target_list").and_then(Value::as_array).map(Vec::len),
        "vectors":vectors
    }));
}

/// One admission sample on the selected loopback client, before settlement.
/// No identifiers, account information or unfiltered request body are logged.
pub(super) fn stage_gatling_aim(
    room: &ArenaRoom,
    member: &ArenaMember,
    block: &crate::trial_messages::BlueprintBlock,
    extra: &Value,
    npc: u64,
) {
    use crate::arena::combat::{firegun_hit::tutorial_gatling_target, skill_emitter::SkillEmitter};
    use crate::arena::volley::block_world_position;
    showroom_barrel(member, block, extra);
    let Some(actor) = room.bots.actor(npc) else { return };
    let snapshot = actor.snapshot();
    let mut samples = Vec::new();
    if let Some(barrels) = member.barrels.get(&block.id) {
        for index in 0..barrels.positions.len() {
            let Some((origin, direction)) = SkillEmitter::barrel_pose(member, block, index) else {
                samples.push(json!({"index":index, "valid_pose":false}));
                continue;
            };
            let mut nearest = None;
            for (&key, cell) in room.bots.health(npc).into_iter().flatten() {
                if cell.hp == 0 { continue; }
                let center = block_world_position(snapshot, key);
                let delta: [f32; 3] = std::array::from_fn(|i| center[i] - origin[i]);
                let depth = (0..3).map(|i| delta[i] * direction[i]).sum::<f32>();
                let offset = (0..3).map(|i| (delta[i] - depth * direction[i]).powi(2))
                    .sum::<f32>().sqrt();
                if depth >= 0.0 && nearest.is_none_or(|(d, _, _)| offset < d) {
                    nearest = Some((offset, depth, center));
                }
            }
            let wall = room.geometry.as_ref().map(|g| format!("{:?}", g.raycast(origin, direction, 500.0)));
            let target = tutorial_gatling_target(room, member.player.id.get() as u64, npc, origin, direction);
            samples.push(json!({
                "index":index, "valid_pose":true, "closest_offset_depth_center":nearest,
                "scene":wall, "intersects_npc":target.is_some(),
            }));
        }
    }
    emit("stage_gatling_aim", json!({
        "vehicle":member.snapshot.pos, "rotation":member.snapshot.rotation,
        "npc":snapshot.pos, "npc_rotation":snapshot.rotation, "samples":samples,
    }));
}

pub(super) fn control(input: &InputSync) {
    emit(
        "control",
        json!({
            "frame":input.frame_cnt,"drive":input.drive,"turn":input.turn,
            "all_legs":input.use_all_leg,"jump_blocks":input.jump_block_ids.len(),
            "forces":force_summary(&input.forces),
            "local_forces":force_summary(&input.local_forces),
            "local_torque":force_summary(&input.local_torque)
        }),
    );
}

/// Game1039 is a client-to-server acknowledgement here. The same numeric ID
/// has an unrelated server-to-client missile meaning and is not decoded above.
pub(super) fn force_reply(force_id: u32, frame_cnt: u32, is_begin: u8) {
    emit(
        "server_force_reply",
        json!({"force_id": force_id, "frame": frame_cnt, "is_begin": is_begin}),
    );
}

pub(super) fn wheel_reply(member: &ArenaMember, reply: &ToggleClientSimulateReply) {
    let parts: BTreeMap<_, _> = member
        .plan
        .plan
        .iter()
        .filter_map(|block| {
            let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
            Some((
                grid_position_key(grid),
                (grid, block.block_type, block.rotation),
            ))
        })
        .collect();
    let wheels: Vec<_> = reply
        .wheel_data
        .iter()
        .map(|wheel| {
            let part = parts.get(&wheel.block_hash);
            json!({
                "grid":part.map(|part| part.0),
                "block_type":part.map(|part| part.1),
                "block_rotation":part.map(|part| part.2),
                "wheel_index":wheel.wheel_index,
                "compression":wheel.compression,
                "cached_hit_normal":wheel.cached_hit_normal,
                "road_force":wheel.road_force,
                "reset_ground_ray_time":wheel.reset_ground_ray_time,
                "drive_power":wheel.drive_power,
                "angular_velocity":wheel.angular_velocity
            })
        })
        .collect();
    emit(
        "wheel_reply",
        json!({
            "sent_frame":reply.sent_frame_cnt,"frame":reply.frame_cnt,"wire_flag":reply.enable,
            "position":reply.pos,"rotation":reply.rotation,"velocity":reply.velocity,
            "angular_velocity":reply.angular_velocity,"wheels":wheels
        }),
    );
}


