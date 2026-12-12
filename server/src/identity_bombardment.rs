//! Room scheduling and entry replay for 3604020 bombardment.
//!
//! The domain module documents the private prediction tolerances and the
//! 1.7-second effect-window interpretation. No HP, shield damage, radius or
//! native landing behavior is inferred by this room adapter.

use std::collections::BTreeMap;
use std::time::Instant;

use super::{IdentityCore, IdentityError, frames_contain_block};
use crate::arena::combat::{
    CombatCatalog, CombatOutput, CombatRequest, EquipmentControl,
    bombardment::{self, BombardmentError, BombardmentProjectile},
};
use crate::arena::volley::munition_tanks;
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::arena_skills::PlacedSkills;

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    bombardment::manages(block_type, weapon_type)
}

#[derive(Debug)]
pub(crate) enum BombardmentLaunchError {
    WrongRequest,
    InvalidOwner,
    WrongEquipment,
    Domain(BombardmentError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BombardmentCommitError {
    DifferentScene,
}

pub(crate) struct BombardmentPrepared {
    scene_id: u64,
    projectile: BombardmentProjectile,
    frames: [Vec<u8>; 2],
}

struct ActiveProjectile {
    projectile: BombardmentProjectile,
    create_frame: Vec<u8>,
}

struct RoomBombardment {
    scene_id: u64,
    active: Vec<ActiveProjectile>,
}

#[derive(Default)]
pub(crate) struct BombardmentSchedule {
    rooms: BTreeMap<RoomId, RoomBombardment>,
}

/// Prepare without changing the room, cooldown, or outgoing messages.
/// The same authenticated session must later submit this prepared result.
pub(crate) fn prepare(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    request: &CombatRequest,
    fallback_geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    now: Instant,
) -> Result<BombardmentPrepared, BombardmentLaunchError> {
    let CombatRequest::Skill {
        tank_guid,
        block_guid,
        ..
    } = request
    else {
        return Err(BombardmentLaunchError::WrongRequest);
    };
    let member = room
        .members
        .get(&ticket)
        .ok_or(BombardmentLaunchError::InvalidOwner)?;
    if member.player.id.get() as u64 != *tank_guid
        || !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
    {
        return Err(BombardmentLaunchError::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == *block_guid)
        .ok_or(BombardmentLaunchError::WrongEquipment)?;
    if !member
        .health
        .values()
        .any(|health| health.block_guid == block.id && health.hp > 0)
    {
        return Err(BombardmentLaunchError::WrongEquipment);
    }
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .filter(|weapon| manages(block.block_type, weapon.weapon_type_id))
        .ok_or(BombardmentLaunchError::WrongEquipment)?;
    let geometry = room.geometry.as_deref().unwrap_or(fallback_geometry);
    let (projectile, frames) = bombardment::prepare(
        catalog, room, member, block, &weapon, request, geometry, placements, now,
    )
    .map_err(BombardmentLaunchError::Domain)?;
    Ok(BombardmentPrepared {
        scene_id: room.scene_id(),
        projectile,
        frames,
    })
}

impl BombardmentSchedule {
    pub(crate) fn discard_room(&mut self, room_id: RoomId) {
        self.rooms.remove(&room_id);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    /// Commit exactly once and append the 1042/110 pair only if the ordinary
    /// skill pipeline returned this source block's Game1047 success.
    pub(crate) fn commit(
        &mut self,
        room_id: RoomId,
        prepared: BombardmentPrepared,
        output: &mut CombatOutput,
    ) -> Result<bool, BombardmentCommitError> {
        if !frames_contain_block(&output.owner, 1047, prepared.projectile.emitter.block) {
            return Ok(false);
        }
        if self
            .rooms
            .get(&room_id)
            .is_some_and(|room| room.scene_id != prepared.scene_id)
        {
            return Err(BombardmentCommitError::DifferentScene);
        }
        let room = self
            .rooms
            .entry(room_id)
            .or_insert_with(|| RoomBombardment {
                scene_id: prepared.scene_id,
                active: Vec::new(),
            });
        room.active.push(ActiveProjectile {
            create_frame: prepared.frames[0].clone(),
            projectile: prepared.projectile,
        });
        output.owner.extend(prepared.frames.iter().cloned());
        output.observers.extend(prepared.frames);
        Ok(true)
    }

    /// Send to a new observer only, after its source tank exists. Each live
    /// emitter has one original create frame followed by its current pose.
    pub(crate) fn entry_frames(&self, room_id: RoomId, scene_id: u64) -> Vec<Vec<u8>> {
        let Some(room) = self
            .rooms
            .get(&room_id)
            .filter(|room| room.scene_id == scene_id)
        else {
            return Vec::new();
        };
        room.active
            .iter()
            .flat_map(|shot| {
                [
                    shot.create_frame.clone(),
                    arena_messages::physics_full(
                        shot.projectile.emitter.guid,
                        &shot.projectile.emitter.pose,
                    ),
                ]
            })
            .collect()
    }
}

impl IdentityCore {
    /// The caller temporarily takes the schedule out of IdentityCore. All
    /// entered observers receive each pose and terminal frame once.
    pub(super) fn tick_room_bombardments(
        &mut self,
        schedule: &mut BombardmentSchedule,
        now: Instant,
    ) -> Result<(), IdentityError> {
        let rooms: Vec<_> = schedule.rooms.keys().copied().collect();
        let mut first_error = None;
        for room_id in rooms {
            let Some(mut state) = schedule.rooms.remove(&room_id) else {
                continue;
            };
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.scene_id() != state.scene_id {
                continue;
            }
            let running = allowed
                && room.accepting_entrants
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            let tanks = if running {
                munition_tanks(room)
            } else {
                Vec::new()
            };
            let placements = self.skill_placements.get(&room_id);
            let mut frames = Vec::new();
            let mut retained = Vec::new();
            for mut shot in state.active {
                let guid = shot.projectile.emitter.guid;
                let weapon = shot.projectile.emitter.weapon_type;
                let tick = if running {
                    shot.projectile
                        .advance(room, &geometry, placements, &tanks, now)
                } else {
                    match shot.projectile.cancel() {
                        Some(event) => match shot.projectile.event_frames(event) {
                            Ok(bodies) => frames.extend(
                                bodies.into_iter().map(|body| ArenaFrame { to: None, body }),
                            ),
                            Err(error) => {
                                eprintln!("bombardment {guid} cancellation frame failed: {error}");
                                frames.push(ArenaFrame {
                                    to: None,
                                    body: arena_messages::delete_emitter(
                                        guid,
                                        weapon,
                                        EmitterDestroyReason::Removed,
                                    ),
                                });
                                first_error.get_or_insert(IdentityError::Protocol);
                            }
                        },
                        None => {}
                    }
                    continue;
                };
                match tick {
                    Ok(tick) => {
                        frames.push(ArenaFrame {
                            to: None,
                            body: arena_messages::physics_full(guid, &tick.pose),
                        });
                        let mut encoding_failed = false;
                        for event in tick.events {
                            match shot.projectile.event_frames(event) {
                                Ok(bodies) => frames.extend(
                                    bodies.into_iter().map(|body| ArenaFrame { to: None, body }),
                                ),
                                Err(error) => {
                                    eprintln!("bombardment {guid} event frame failed: {error}");
                                    let _ = shot.projectile.cancel();
                                    frames.push(ArenaFrame {
                                        to: None,
                                        body: arena_messages::delete_emitter(
                                            guid,
                                            weapon,
                                            EmitterDestroyReason::Removed,
                                        ),
                                    });
                                    first_error.get_or_insert(IdentityError::Protocol);
                                    encoding_failed = true;
                                    break;
                                }
                            }
                        }
                        if !tick.finished && !encoding_failed {
                            retained.push(shot);
                        }
                    }
                    Err(BombardmentError::NonMonotonicTime) => {
                        eprintln!("bombardment {guid} has non-monotonic room time");
                        first_error.get_or_insert(IdentityError::Protocol);
                        retained.push(shot);
                    }
                    Err(error) => {
                        eprintln!("bombardment {guid} stopped: {error:?}");
                        let _ = shot.projectile.cancel();
                        frames.push(ArenaFrame {
                            to: None,
                            body: arena_messages::delete_emitter(
                                guid,
                                weapon,
                                EmitterDestroyReason::Removed,
                            ),
                        });
                        first_error.get_or_insert(IdentityError::Protocol);
                    }
                }
            }
            state.active = retained;
            let (_, deliveries) = Self::split_arena_frames(room, frames, None);
            if !state.active.is_empty() {
                schedule.rooms.insert(room_id, state);
            }
            for (ticket, messages) in deliveries {
                if let Err(error) = self.deliver(ticket, messages) {
                    if first_error.is_none() {
                        first_error = Some(error);
                    } else {
                        eprintln!("bombardment delivery failed: {error}");
                    }
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}
