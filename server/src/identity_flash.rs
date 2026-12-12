//! Room integration for the 3511020 flash projectile.
//!
//! An accepted cast owns one native emitter; flight, selection, and the
//! four-second lock-ban/screen-effect state have separate lifecycles. The
//! original `persist -> tank_search -> addbuff` connection and exact flash
//! geometry have not been observed. The flight fuse, radius, sight check, and
//! forward-half-space threshold used here are private-server choices.

use std::sync::Arc;
use std::time::Instant;

use super::{
    IdentityCore, IdentityError, RoomBuffKey, RoomBuffOrigin, RoomCombatBuffs, identity_magnet,
    unix_millis,
};
use crate::arena::combat::{
    ActionRecord, CombatCatalog, CombatRequest, EquippedWeapon, bomb_plane_flight,
    skill_emitter::SkillEmitter,
};
use crate::arena::{ArenaMember, ArenaRoom};
use crate::arena_flash::{
    FLASH_BUFF_SECONDS, FLASH_BUFF_TYPE, FLASH_SPEC_PERMISSIONS, FlashEvent, FlashFlight,
    FlashTarget, select_flash_targets,
};
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::combat_skill_effects::{BuffEffect, Reapply, SkillFamily};
use crate::combat_skill_runtime::{RoomSkillParticipant, room_participants};
use crate::combat_status::TeamScope;
use crate::munitions::{MunitionOrigin, SweepTarget};
use crate::munitions_scene::MunitionScene;
use crate::trial_messages::BlueprintBlock;

pub(crate) struct FlashProjectile {
    pub(crate) emitter: SkillEmitter,
    pub(crate) flight: FlashFlight,
    pub(crate) last_tick: Instant,
}

pub(crate) fn manages(weapon_type: u32) -> bool {
    weapon_type == FLASH_BUFF_TYPE
}

/// Validate before accepting 3041; add the returned projectile and frames only
/// once the ordinary skill state has accepted the request.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
    team: u32,
    now: Instant,
) -> Option<(FlashProjectile, [Vec<u8>; 2])> {
    if !manages(weapon.weapon_type_id)
        || weapon.config.skill_type.as_deref() != Some("skill_flash_bomb")
    {
        return None;
    }
    let (emitter, frames) = SkillEmitter::prepare(catalog, member, block, weapon, request)?;
    let origin = MunitionOrigin {
        owner: emitter.owner,
        team,
        weapon: u64::from(emitter.weapon_type),
        block: emitter.block,
    };
    let flight = match FlashFlight::new(origin, emitter.pose.pos, emitter.direction) {
        Ok(flight) => flight,
        Err(error) => {
            eprintln!(
                "flash projectile for block {} was rejected: {error}",
                emitter.block
            );
            return None;
        }
    };
    Some((
        FlashProjectile {
            emitter,
            flight,
            last_tick: now,
        },
        frames,
    ))
}

/// The block description requires facing the blast. The strict front-half
/// space is a private threshold; local +Z is the existing tank-forward axis.
fn faces_flash(position: [f32; 3], rotation: [f32; 4], center: [f32; 3]) -> bool {
    let toward = std::array::from_fn(|axis| center[axis] - position[axis]);
    crate::munitions_scene::vehicle_local_vector(rotation, toward)
        .is_some_and(|local| local[2].is_finite() && local[2] > 0.0)
}

fn flash_buff(skin_type: u32) -> BuffEffect {
    BuffEffect {
        family: SkillFamily::Flash,
        type_id: FLASH_BUFF_TYPE,
        duration: FLASH_BUFF_SECONDS,
        spec_perm: FLASH_SPEC_PERMISSIONS,
        skin_type,
        // Target permissions are enforced before applying the effect.
        team_scope: Some(TeamScope::Any),
    }
}

/// Returns the true target-skin id only for an active ultimate shield. The
/// current robot runtime has no ultimate-shield energy ledger.
fn ultimate_shield_skin(room: &ArenaRoom, target: SweepTarget) -> Option<u32> {
    let hash = u32::try_from(target.block).ok()?;
    let member = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == target.player)?;
    let block = member.health.get(&hash)?;
    if !crate::arena::combat::is_ult_shield_block(block.block_type) {
        return None;
    }
    let state = member.skills.get(&block.block_guid)?;
    let sync = state.shield_sync();
    if !(state.is_ultimate_shield() && sync.enabled && sync.status.is_some_and(|value| value > 0.0))
    {
        return None;
    }
    Some(crate::arena_skills::block_skin_type(
        &member.plan,
        block.block_guid,
    ))
}

fn target_snapshot(
    room: &ArenaRoom,
    participant: &RoomSkillParticipant,
    now: Instant,
) -> Option<([f32; 4], bool)> {
    if participant.bot {
        let actor = room.bots.actor(participant.guid)?;
        Some((
            actor.snapshot().rotation,
            room.bots.is_protected(participant.guid),
        ))
    } else {
        let member = room
            .members
            .values()
            .find(|member| member.player.id.get() as u64 == participant.guid)?;
        Some((
            member.snapshot.rotation,
            member.protected_until.is_some_and(|until| now < until),
        ))
    }
}

fn targets_at_flash(
    room: &ArenaRoom,
    geometry: &crate::arena_geometry::ArenaGeometry,
    owner: u64,
    center: [f32; 3],
    normal: Option<[f32; 3]>,
    now: Instant,
) -> Vec<u64> {
    let candidates: Vec<_> = room_participants(room)
        .into_iter()
        .filter_map(|participant| {
            let (rotation, protected) = target_snapshot(room, &participant, now)?;
            Some(FlashTarget {
                guid: participant.guid,
                position: participant.position,
                eligible: participant.alive
                    && !protected
                    && bomb_plane_flight::hostile(
                        room,
                        owner,
                        participant.guid,
                        participant.bot,
                        now,
                    )
                    && faces_flash(participant.position, rotation, center),
            })
        })
        .collect();
    select_flash_targets(center, normal, owner, &candidates, geometry)
}

fn vector(value: [f32; 3]) -> rmpv::Value {
    rmpv::Value::Map(vec![
        ("custom_packb_type".into(), "vector".into()),
        (
            "value".into(),
            rmpv::Value::Array(
                value
                    .into_iter()
                    .map(|axis| f64::from(axis).into())
                    .collect(),
            ),
        ),
    ])
}

fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    bytes
}

fn action_session(emitter: u64) -> u32 {
    (emitter % u64::from(u32::MAX)) as u32 + 1
}

fn flash_presentation(
    emitter: &SkillEmitter,
    point: [f32; 3],
) -> Result<[Vec<u8>; 2], crate::fields::FieldError> {
    let extra = pack(vec![
        ("hit_pos".into(), vector(point)),
        ("skin_type".into(), emitter.skin.into()),
    ]);
    let mut action = ActionRecord {
        action_type: b"sound_3511020".to_vec(),
        attacker: emitter.owner,
        block_guid: emitter.block,
        emit_guid: emitter.guid,
        target: emitter.owner,
        session: action_session(emitter.guid),
        extra_args: extra,
        data: pack(vec![
            ("pos".into(), vector(point)),
            ("skin_type".into(), emitter.skin.into()),
        ]),
    };
    let sound = arena_messages::combat_action(&action)?;
    action.action_type = b"sfx_351102001".to_vec();
    action.target = 0;
    action.data = pack(vec![
        ("pos".into(), vector(point)),
        ("dir".into(), vector([0.0, 1.0, 0.0])),
        ("skin_type".into(), emitter.skin.into()),
    ]);
    let visual = arena_messages::combat_action(&action)?;
    Ok([sound, visual])
}

fn shield_presentation(
    emitter: &SkillEmitter,
    point: [f32; 3],
    normal: [f32; 3],
    target: SweepTarget,
    target_skin: u32,
) -> Result<Vec<u8>, crate::fields::FieldError> {
    arena_messages::combat_action(&ActionRecord {
        action_type: b"sfx_330701001".to_vec(),
        attacker: emitter.owner,
        block_guid: emitter.block,
        emit_guid: emitter.guid,
        target: target.player,
        session: action_session(emitter.guid),
        extra_args: pack(vec![
            ("pos".into(), vector(point)),
            ("hit_normal".into(), vector(normal)),
            ("tgt_block_hash".into(), target.block.into()),
        ]),
        data: pack(vec![
            ("pos".into(), vector(point)),
            ("dir".into(), vector(normal)),
            ("skin_type".into(), target_skin.into()),
        ]),
    })
}

struct PendingFlashBuff {
    owner: u64,
    block: u64,
    targets: Vec<u64>,
}

impl IdentityCore {
    /// Preserve existing buffs' elapsed time before adding or refreshing one.
    fn apply_flash_buffs(
        &mut self,
        room_id: crate::arena::RoomId,
        pending: PendingFlashBuff,
    ) -> Result<(), IdentityError> {
        let now = unix_millis()? as f64 / 1000.0;
        let elapsed = self.combat_buffs.get_mut(&room_id).map(|state| {
            let elapsed = (now - state.last_tick).max(0.0) as f32;
            state.last_tick = now;
            elapsed
        });
        if let Some(elapsed) = elapsed.filter(|elapsed| *elapsed > 0.0) {
            self.advance_combat_buffs(room_id, elapsed)?;
        }
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(());
        };
        let mut participants = room_participants(room);
        for participant in &mut participants {
            participant.team = Some(crate::arena_skills::team_of(room, participant.guid));
        }
        let Some(source) = participants
            .iter()
            .find(|participant| participant.guid == pending.owner)
            .copied()
        else {
            return Ok(());
        };
        // The recovered buff row has no linked skin variant. Use the native
        // default, rather than claiming a weapon skin is a buff asset.
        let buff = flash_buff(0);
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(now));
        let mut frames = Vec::new();
        for guid in pending.targets {
            let Some(target) = participants
                .iter()
                .find(|participant| participant.guid == guid)
            else {
                continue;
            };
            match state
                .runtime
                .apply_participant_effect(&source, target, &buff, Reapply::Refresh)
            {
                Ok(Some(event)) => {
                    state.origins.insert(
                        RoomBuffKey {
                            target: guid,
                            type_id: buff.type_id,
                            skin_type: buff.skin_type,
                        },
                        RoomBuffOrigin {
                            source: pending.owner,
                            block_guid: pending.block,
                        },
                    );
                    frames.push(event.frame());
                }
                Ok(None) => {}
                Err(error) => {
                    eprintln!("flash status rejected for target {guid} in room {room_id}: {error}")
                }
            }
        }
        self.sync_room_spec_perms(room_id);
        for body in frames {
            self.broadcast_room(room_id, body, None)?;
        }
        Ok(())
    }

    pub(super) fn tick_room_flash(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let (deliveries, pending) = {
                let Some(room) = self.rooms.get_mut(room_id) else {
                    continue;
                };
                if room.flash_projectiles.is_empty() {
                    continue;
                }
                let running = allowed
                    && room.accepting_entrants
                    && !room
                        .infinite
                        .as_ref()
                        .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
                let mut frames = Vec::new();
                let mut pending = Vec::new();
                let shots = std::mem::take(&mut room.flash_projectiles);
                if running {
                    identity_magnet::refresh_fixed_combat_teams(
                        room,
                        self.mode_matches.get(&room_id),
                    );
                    let geometry = room
                        .geometry
                        .clone()
                        .unwrap_or_else(|| self.arena_geometry.clone());
                    let mesh = room.munitions.ensure_mesh(&geometry);
                    if let Some(mesh) = mesh {
                        let mut scene = MunitionScene::from_shared(mesh);
                        scene
                            .set_shared_tanks(Arc::new(crate::arena::volley::munition_tanks(room)));
                        for mut shot in shots {
                            scene.ignore_player(Some(shot.emitter.owner));
                            let tick = shot.flight.advance(
                                now.saturating_duration_since(shot.last_tick),
                                &scene,
                                |target| ultimate_shield_skin(room, target).is_some(),
                            );
                            shot.last_tick = now;
                            shot.emitter.pose.pos = tick.position;
                            shot.emitter.pose.velocity = tick.velocity;
                            shot.emitter.pose.frame_cnt =
                                shot.emitter.pose.frame_cnt.wrapping_add(1);
                            let contact = tick
                                .events
                                .iter()
                                .any(|event| matches!(event, FlashEvent::Contact { .. }));
                            if tick.finished || contact || shot.emitter.pose.frame_cnt % 2 == 0 {
                                frames.push(ArenaFrame {
                                    to: None,
                                    body: arena_messages::physics_interval(
                                        shot.emitter.guid,
                                        &shot.emitter.pose,
                                        2,
                                    ),
                                });
                            }
                            let mut reason = EmitterDestroyReason::Removed;
                            for event in tick.events {
                                match event {
                                    FlashEvent::Contact { .. } => {}
                                    FlashEvent::Detonated {
                                        position, normal, ..
                                    } => {
                                        for body in flash_presentation(&shot.emitter, position)
                                            .map_err(|_| IdentityError::Protocol)?
                                        {
                                            frames.push(ArenaFrame { to: None, body });
                                        }
                                        let targets = targets_at_flash(
                                            room,
                                            &geometry,
                                            shot.emitter.owner,
                                            position,
                                            normal,
                                            now,
                                        );
                                        if !targets.is_empty() {
                                            pending.push(PendingFlashBuff {
                                                owner: shot.emitter.owner,
                                                block: shot.emitter.block,
                                                targets,
                                            });
                                        }
                                    }
                                    FlashEvent::UltimateShield {
                                        position,
                                        normal,
                                        target,
                                    } => {
                                        reason = EmitterDestroyReason::Hit;
                                        if let (Some(normal), Some(skin)) =
                                            (normal, ultimate_shield_skin(room, target))
                                        {
                                            let body = shield_presentation(
                                                &shot.emitter,
                                                position,
                                                normal,
                                                target,
                                                skin,
                                            )
                                            .map_err(|_| IdentityError::Protocol)?;
                                            frames.push(ArenaFrame { to: None, body });
                                        }
                                    }
                                    FlashEvent::OutsideScene { position } => eprintln!(
                                        "flash projectile {} left known scene at {position:?}",
                                        shot.emitter.guid
                                    ),
                                }
                            }
                            if tick.finished {
                                frames.push(ArenaFrame {
                                    to: None,
                                    body: arena_messages::delete_emitter(
                                        shot.emitter.guid,
                                        shot.emitter.weapon_type,
                                        reason,
                                    ),
                                });
                            } else {
                                room.flash_projectiles.push(shot);
                            }
                        }
                    } else {
                        eprintln!("flash projectiles cannot resolve room {room_id} geometry");
                        for shot in shots {
                            frames.push(ArenaFrame {
                                to: None,
                                body: arena_messages::delete_emitter(
                                    shot.emitter.guid,
                                    shot.emitter.weapon_type,
                                    EmitterDestroyReason::Removed,
                                ),
                            });
                        }
                    }
                } else {
                    for shot in shots {
                        frames.push(ArenaFrame {
                            to: None,
                            body: arena_messages::delete_emitter(
                                shot.emitter.guid,
                                shot.emitter.weapon_type,
                                EmitterDestroyReason::Removed,
                            ),
                        });
                    }
                }
                let (_, deliveries) = Self::split_arena_frames(room, frames, None);
                (deliveries, pending)
            };
            for (ticket, frames) in deliveries {
                self.deliver(ticket, frames)?;
            }
            for effect in pending {
                self.apply_flash_buffs(room_id, effect)?;
            }
        }
        Ok(())
    }
}


