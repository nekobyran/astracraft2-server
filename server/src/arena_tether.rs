//! Room-owned, scene-only tether for the private server.
//!
//! The projectile speed, range conversion, pull strength and pulse timing below
//! are private-server rules. They are not recovered original-server physics.
//! The caller validates the equipped skill, muzzle, participation and cooldown
//! before committing a cast. Only the owning member receives 390/391.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::MemberId;
use crate::arena_messages::{self, EmitterCreate, EmitterDestroyReason};
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::SceneSweep;
use crate::munitions_scene::{TriangleScene, vehicle_local_vector};

const RANGE_SCALE: f32 = 10.0;
const LAUNCH_SPEED_SCALE: f32 = 10.0;
const PULL_FORCE: f32 = 12_000.0;
const STOP_DISTANCE: f32 = 10.0;
const FORCE_FRAMES: u32 = 15;
const FORCE_DURATION: Duration = Duration::from_millis(500);
const MAX_PULL_TIME: Duration = Duration::from_secs(4);
const MAX_SHOT_TIME: Duration = Duration::from_secs(10);
const LATE_ACK_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct TetherCast {
    pub owner: MemberId,
    pub player_guid: u64,
    pub block_guid: u64,
    pub weapon_type: u32,
    pub action_id: String,
    pub skin_type: u32,
    pub muzzle: [f32; 3],
    pub direction: [f32; 3],
    /// Catalog distance, converted using the private rule `RANGE_SCALE`.
    pub max_distance: f32,
    /// Catalog launch speed before the private scene-unit conversion.
    pub launch_speed: f32,
    pub frame_cnt: u32,
    pub button_aggregate: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TetherError {
    InvalidCast,
    OutsideScene,
    UnsupportedAction,
    AlreadyActive,
    Encoding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TetherIssue {
    ForceIdsExhausted,
}

pub(crate) struct TargetedFrame {
    pub owner: MemberId,
    pub body: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct TetherFrames {
    /// Emitter and impact presentation for entered room members.
    pub broadcast: Vec<Vec<u8>>,
    /// Forces and stops for exactly the affected member.
    pub targeted: Vec<TargetedFrame>,
    /// The integration must surface these rather than silently dropping a shot.
    pub issues: Vec<TetherIssue>,
}

struct Pulse {
    id: u32,
    begin_frame: Option<u32>,
    acknowledged_at: Option<Instant>,
}

struct PendingStop {
    owner: MemberId,
    stop_frame: u32,
    discard_at: Instant,
}

struct Tether {
    owner: MemberId,
    block_guid: u64,
    weapon_type: u32,
    emitter_guid: u64,
    muzzle: [f32; 3],
    direction: [f32; 3],
    rotation: [f32; 4],
    endpoint: [f32; 3],
    distance: f32,
    range: f32,
    projectile_speed: f32,
    created_at: Instant,
    frame_cnt: u32,
    last_owner_frame: u32,
    impact_frame: Option<Vec<u8>>,
    attached: bool,
    pull_until: Option<Instant>,
    pulse: Option<Pulse>,
}

#[derive(Default)]
pub(crate) struct RoomTethers {
    shots: BTreeMap<(MemberId, u64), Tether>,
    pending_stops: BTreeMap<u32, PendingStop>,
}

fn length(value: [f32; 3]) -> f32 {
    value.iter().map(|axis| axis * axis).sum::<f32>().sqrt()
}

fn subtract(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|axis| a[axis] - b[axis])
}

fn vector(value: [f32; 3]) -> rmpv::Value {
    rmpv::Value::Map(vec![
        ("custom_packb_type".into(), "vector".into()),
        (
            "value".into(),
            rmpv::Value::Array(value.into_iter().map(|v| f64::from(v).into()).collect()),
        ),
    ])
}

fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    bytes
}

fn impact_frame(
    cast: &TetherCast,
    emitter: u64,
    point: [f32; 3],
    normal: [f32; 3],
) -> Result<Vec<u8>, TetherError> {
    let action = match cast.action_id.as_str() {
        "emit_1021" => b"sfx_102103".as_slice(),
        "emit_4090" | "emit_4091" | "emit_4092" | "emit_4093" => b"sfx_409003".as_slice(),
        _ => return Err(TetherError::UnsupportedAction),
    };
    let extra = pack(vec![
        ("weapon_type".into(), cast.weapon_type.into()),
        ("skin_type".into(), cast.skin_type.into()),
        ("hit_pos".into(), vector(point)),
        ("hit_normal".into(), vector(normal)),
    ]);
    let data = pack(vec![
        ("pos".into(), vector(point)),
        ("dir".into(), vector(normal)),
        ("skin_type".into(), cast.skin_type.into()),
    ]);
    arena_messages::combat_action(&crate::arena::combat::ActionRecord {
        action_type: action.to_vec(),
        attacker: cast.player_guid,
        block_guid: cast.block_guid,
        emit_guid: emitter,
        target: 0,
        session: (emitter % u64::from(u32::MAX)) as u32 + 1,
        extra_args: extra,
        data,
    })
    .map_err(|_| TetherError::Encoding)
}

impl RoomTethers {
    pub(crate) fn needs_tick(&self) -> bool {
        !self.shots.is_empty() || !self.pending_stops.is_empty()
    }

    /// Caller must suppress the generic 1020 path after this succeeds.
    pub(crate) fn cast(
        &mut self,
        scene: &TriangleScene,
        cast: TetherCast,
        now: Instant,
    ) -> Result<TetherFrames, TetherError> {
        let key = (cast.owner, cast.block_guid);
        if self.shots.contains_key(&key) {
            return Err(TetherError::AlreadyActive);
        }
        if !matches!(
            cast.action_id.as_str(),
            "emit_1021" | "emit_4090" | "emit_4091" | "emit_4092" | "emit_4093"
        ) {
            return Err(TetherError::UnsupportedAction);
        }
        let direction_length = length(cast.direction);
        let range = cast.max_distance * RANGE_SCALE;
        let projectile_speed = cast.launch_speed * LAUNCH_SPEED_SCALE;
        if cast.player_guid == 0
            || cast.block_guid == 0
            || !cast.muzzle.iter().all(|v| v.is_finite())
            || !direction_length.is_finite()
            || direction_length <= 1.0e-4
            || !range.is_finite()
            || range <= 0.0
            || !projectile_speed.is_finite()
            || projectile_speed <= 0.0
        {
            return Err(TetherError::InvalidCast);
        }
        let bounds = scene.domain();
        if !bounds.contains(cast.muzzle) {
            return Err(TetherError::OutsideScene);
        }
        let direction = cast.direction.map(|v| v / direction_length);
        let mut available = range;
        for axis in 0..3 {
            if direction[axis] > 0.0 {
                available = available.min((bounds.max[axis] - cast.muzzle[axis]) / direction[axis]);
            } else if direction[axis] < 0.0 {
                available = available.min((bounds.min[axis] - cast.muzzle[axis]) / direction[axis]);
            }
        }
        if !available.is_finite() || available <= 0.0 {
            return Err(TetherError::OutsideScene);
        }
        let limit = std::array::from_fn(|axis| cast.muzzle[axis] + direction[axis] * available);
        let hit = scene
            .sweep(cast.muzzle, limit)
            .filter(|hit| bounds.contains(hit.point));
        let endpoint = hit.map_or(limit, |hit| hit.point);
        let distance = length(subtract(endpoint, cast.muzzle));
        let rotation = crate::arena::volley::player_emitter_rotation(direction);
        let emitter_guid = crate::world::next_entity_guid();
        let extra = crate::arena::volley::player_emitter_extra(cast.button_aggregate);
        let create = arena_messages::create_emitter(&EmitterCreate {
            guid: emitter_guid,
            owner_id: cast.player_guid,
            weapon_id: cast.block_guid,
            weapon_type: cast.weapon_type,
            skin_type: cast.skin_type,
            action_type_id: cast.action_id.as_bytes(),
            combat_type: -1,
            pos: cast.muzzle,
            rot: rotation,
            extra_args: &extra,
        })
        .map_err(|_| TetherError::Encoding)?;
        let impact = hit
            .map(|hit| impact_frame(&cast, emitter_guid, hit.point, hit.normal))
            .transpose()?;
        let initial = ClientSnapshot {
            frame_cnt: cast.frame_cnt,
            pos: cast.muzzle,
            rotation,
            velocity: direction.map(|v| v * projectile_speed),
            angular_velocity: [0.0; 3],
            grounded: 0,
            in_contact: 0,
        };
        self.shots.insert(
            key,
            Tether {
                owner: cast.owner,
                block_guid: cast.block_guid,
                weapon_type: cast.weapon_type,
                emitter_guid,
                muzzle: cast.muzzle,
                direction,
                rotation,
                endpoint,
                distance,
                range,
                projectile_speed,
                created_at: now,
                frame_cnt: cast.frame_cnt,
                last_owner_frame: cast.frame_cnt,
                impact_frame: impact,
                attached: false,
                pull_until: None,
                pulse: None,
            },
        );
        Ok(TetherFrames {
            broadcast: vec![create, arena_messages::physics_full(emitter_guid, &initial)],
            ..TetherFrames::default()
        })
    }

    /// The lookup returns `None` when the member is dead, has left, is no
    /// longer in combat, or has lost this block.
    pub(crate) fn tick<F>(
        &mut self,
        now: Instant,
        mut owner_pose: F,
        next_force_id: &mut u32,
    ) -> TetherFrames
    where
        F: FnMut(MemberId, u64) -> Option<ClientSnapshot>,
    {
        self.pending_stops
            .retain(|_, pending| now < pending.discard_at);
        let mut output = TetherFrames::default();
        let keys: Vec<_> = self.shots.keys().copied().collect();
        for key in keys {
            let Some(mut shot) = self.shots.remove(&key) else {
                continue;
            };
            let pose = owner_pose(shot.owner, shot.block_guid);
            let Some(pose) = pose.filter(|pose| {
                pose.pos
                    .iter()
                    .chain(pose.rotation.iter())
                    .all(|v| v.is_finite())
            }) else {
                self.finish(shot, now, None, &mut output);
                continue;
            };
            shot.last_owner_frame = pose.frame_cnt;
            if now.saturating_duration_since(shot.created_at) >= MAX_SHOT_TIME {
                self.finish(shot, now, Some(pose.frame_cnt), &mut output);
                continue;
            }
            if !shot.attached {
                let travelled = (now.saturating_duration_since(shot.created_at).as_secs_f32()
                    * shot.projectile_speed)
                    .min(shot.distance);
                let arrived = travelled >= shot.distance;
                shot.frame_cnt = shot.frame_cnt.wrapping_add(1);
                let emitter_pose = ClientSnapshot {
                    frame_cnt: shot.frame_cnt,
                    pos: std::array::from_fn(|axis| {
                        shot.muzzle[axis] + shot.direction[axis] * travelled
                    }),
                    rotation: shot.rotation,
                    velocity: if arrived {
                        [0.0; 3]
                    } else {
                        shot.direction.map(|v| v * shot.projectile_speed)
                    },
                    angular_velocity: [0.0; 3],
                    grounded: 0,
                    in_contact: 0,
                };
                output.broadcast.push(arena_messages::physics_interval(
                    shot.emitter_guid,
                    &emitter_pose,
                    1,
                ));
                if arrived {
                    if let Some(impact) = shot.impact_frame.take() {
                        output.broadcast.push(impact);
                        shot.attached = true;
                        shot.pull_until = Some(now + MAX_PULL_TIME);
                    } else {
                        self.finish(shot, now, Some(pose.frame_cnt), &mut output);
                        continue;
                    }
                }
            }
            if shot.attached {
                let toward = subtract(shot.endpoint, pose.pos);
                let distance = length(toward);
                if !distance.is_finite()
                    || distance <= STOP_DISTANCE
                    || distance > shot.range
                    || shot.pull_until.is_some_and(|deadline| now >= deadline)
                {
                    self.finish(shot, now, Some(pose.frame_cnt), &mut output);
                    continue;
                }
                if shot
                    .pulse
                    .as_ref()
                    .and_then(|pulse| pulse.acknowledged_at)
                    .is_some_and(|ack| now.saturating_duration_since(ack) >= FORCE_DURATION)
                {
                    if let Some(pulse) = shot.pulse.take()
                        && let Some(begin) = pulse.begin_frame
                    {
                        output.targeted.push(stop_frame(
                            shot.owner,
                            pulse.id,
                            begin,
                            pose.frame_cnt,
                        ));
                    }
                }
                if shot.pulse.is_none() {
                    let Some(local) = vehicle_local_vector(
                        pose.rotation,
                        toward.map(|v| v / distance * PULL_FORCE),
                    ) else {
                        self.finish(shot, now, Some(pose.frame_cnt), &mut output);
                        continue;
                    };
                    let Some(next) = next_force_id.checked_add(1) else {
                        output.issues.push(TetherIssue::ForceIdsExhausted);
                        self.finish(shot, now, Some(pose.frame_cnt), &mut output);
                        continue;
                    };
                    let force_id = *next_force_id;
                    *next_force_id = next;
                    output.targeted.push(TargetedFrame {
                        owner: shot.owner,
                        body: arena_messages::add_server_continuous_force(
                            force_id,
                            local,
                            [0.0; 3],
                            0,
                            FORCE_FRAMES,
                        ),
                    });
                    shot.pulse = Some(Pulse {
                        id: force_id,
                        begin_frame: None,
                        acknowledged_at: None,
                    });
                }
            }
            self.shots.insert(key, shot);
        }
        output
    }

    pub(crate) fn force_reply(
        &mut self,
        owner: MemberId,
        force_id: u32,
        frame_cnt: u32,
        is_begin: bool,
        now: Instant,
    ) -> TetherFrames {
        let mut output = TetherFrames::default();
        if !is_begin {
            return output;
        }
        if self
            .pending_stops
            .get(&force_id)
            .is_some_and(|pending| pending.owner == owner && now < pending.discard_at)
        {
            let pending = self
                .pending_stops
                .remove(&force_id)
                .expect("pending stop was just found");
            output
                .targeted
                .push(stop_frame(owner, force_id, frame_cnt, pending.stop_frame));
            return output;
        }
        for shot in self.shots.values_mut().filter(|shot| shot.owner == owner) {
            if let Some(pulse) = shot
                .pulse
                .as_mut()
                .filter(|pulse| pulse.id == force_id && pulse.begin_frame.is_none())
            {
                pulse.begin_frame = Some(frame_cnt);
                pulse.acknowledged_at = Some(now);
                break;
            }
        }
        output
    }

    pub(crate) fn cancel(
        &mut self,
        owner: MemberId,
        block_guid: u64,
        frame_cnt: u32,
        now: Instant,
    ) -> TetherFrames {
        let mut output = TetherFrames::default();
        if let Some(shot) = self.shots.remove(&(owner, block_guid)) {
            self.finish(shot, now, Some(frame_cnt), &mut output);
        }
        output
    }

    /// Use on death, leave or blueprint replacement for immediate cleanup.
    pub(crate) fn remove_owner(
        &mut self,
        owner: MemberId,
        frame_cnt: u32,
        now: Instant,
    ) -> TetherFrames {
        let mut output = TetherFrames::default();
        let keys: Vec<_> = self
            .shots
            .keys()
            .filter(|(member, _)| *member == owner)
            .copied()
            .collect();
        for key in keys {
            if let Some(shot) = self.shots.remove(&key) {
                self.finish(shot, now, Some(frame_cnt), &mut output);
            }
        }
        output
    }

    fn finish(
        &mut self,
        mut shot: Tether,
        now: Instant,
        frame_cnt: Option<u32>,
        output: &mut TetherFrames,
    ) {
        if let Some(pulse) = shot.pulse.take() {
            let stopped = frame_cnt.unwrap_or(shot.last_owner_frame);
            if let Some(begin) = pulse.begin_frame {
                output
                    .targeted
                    .push(stop_frame(shot.owner, pulse.id, begin, stopped));
            } else {
                self.pending_stops.insert(
                    pulse.id,
                    PendingStop {
                        owner: shot.owner,
                        stop_frame: stopped,
                        discard_at: now + LATE_ACK_GRACE,
                    },
                );
            }
        }
        let reason = if shot.attached {
            EmitterDestroyReason::Hit
        } else {
            EmitterDestroyReason::Removed
        };
        output.broadcast.push(arena_messages::delete_emitter(
            shot.emitter_guid,
            shot.weapon_type,
            reason,
        ));
    }
}

fn stop_frame(owner: MemberId, force_id: u32, begin_frame: u32, stopped: u32) -> TargetedFrame {
    let end_frame = begin_frame.saturating_add(FORCE_FRAMES);
    TargetedFrame {
        owner,
        body: arena_messages::del_server_continuous_force(
            force_id,
            end_frame,
            stopped.clamp(begin_frame, end_frame),
        ),
    }
}


