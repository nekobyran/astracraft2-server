//! Room assembly for reconstructed 3104020 target-guided emitters.
//!
//! One emitter per selected enemy, its speed, steering and contact-window
//! interpretation are private rules. They are not verified native behavior.
//! No HP or shield damage, split, blast or vehicle force is inferred.

use std::collections::VecDeque;
use std::time::Instant;

use super::{
    IdentityCore, IdentityError, identity_gravity_gun, identity_guide_3604010, identity_magnet,
};
use crate::arena::combat::{CombatCatalog, CombatRequest, bomb_plane_flight::alive};
use crate::arena::volley::munition_tanks;
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_cluster_tracker::{
    self as cluster, ClusterEnd, ClusterError, ClusterFlight, ClusterKind, ClusterScene,
    ClusterShield,
};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_guide_3604010::GuideContactKind;
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::arena_skills::PlacedSkills;

#[path = "identity_cluster_showroom_energy.rs"]
mod showroom_energy;
pub(crate) use showroom_energy::{RoomShowroomEnergy, energy_frame as showroom_energy_frame};

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    matches!(
        cluster::classify(block_type, weapon_type),
        ClusterKind::Normal | ClusterKind::Showroom | ClusterKind::ModeVariant
    )
}

/// 3104022 is a skill-only mode replacement, not an independent block. Its
/// original link to 3104020's emitter has not been established.
pub(crate) fn is_mode_variant(block_type: u32, weapon_type: u32) -> bool {
    cluster::classify(block_type, weapon_type) == ClusterKind::ModeVariant
}

#[derive(Debug)]
pub(crate) enum ClusterLaunchError {
    WrongRequest,
    Domain(ClusterError),
}

pub(crate) struct ClusterPrepared {
    flight: ClusterFlight,
    frames: [Vec<u8>; 2],
}

pub(crate) struct ClusterProjectile {
    flight: ClusterFlight,
    last_tick: Instant,
    create_frame: Vec<u8>,
}

impl ClusterPrepared {
    /// Call only after the originating block's normal 3041 returned 1047.
    pub(crate) fn commit(self, now: Instant) -> (ClusterProjectile, [Vec<u8>; 2]) {
        let create_frame = self.frames[0].clone();
        (
            ClusterProjectile {
                flight: self.flight,
                last_tick: now,
                create_frame,
            },
            self.frames,
        )
    }
}

/// Preparing produces no room insertion or outbound frames. Session admission
/// and the existing ammunition/cooldown gate remain owned by the caller.
pub(crate) fn prepare<F>(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    request: &CombatRequest,
    fallback_geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    now: Instant,
    online: F,
) -> Result<Vec<ClusterPrepared>, ClusterLaunchError>
where
    F: Fn(MemberId) -> bool,
{
    let CombatRequest::Skill { tank_guid, .. } = request else {
        return Err(ClusterLaunchError::WrongRequest);
    };
    let geometry = room.geometry.as_deref().unwrap_or(fallback_geometry);
    let tanks = munition_tanks(room);
    let scene = ClusterScene::new(room, geometry, &tanks, *tank_guid, placements);
    cluster::prepare(room, catalog, ticket, request, &scene, now, online)
        .map_err(ClusterLaunchError::Domain)
        .map(|launches| {
            launches
                .into_iter()
                .map(|launch| ClusterPrepared {
                    flight: launch.flight,
                    frames: launch.frames,
                })
                .collect()
        })
}

/// Replay only to a newly entering client, after its source vehicles exist.
/// Do not broadcast this or call it again for the same scene-entry sequence.
pub(crate) fn entry_frames(room: &ArenaRoom) -> Vec<Vec<u8>> {
    room.cluster_projectiles
        .iter()
        .flat_map(|projectile| {
            [
                projectile.create_frame.clone(),
                arena_messages::physics_full(
                    projectile.flight.emitter.guid,
                    &projectile.flight.emitter.pose,
                ),
            ]
        })
        .collect()
}

impl IdentityCore {
    pub(super) fn tick_room_cluster_showroom_energy(
        &mut self,
        now: Instant,
    ) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let sessions = &self.game_sessions;
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if !matches!(room.match_type(), 402 | 1200..=1202) {
                continue;
            }
            let mut energy = std::mem::take(&mut room.cluster_showroom_energy);
            let frames = energy.tick(room, &self.config.combat, now, |ticket| {
                allowed
                    && identity_gravity_gun::session_can_control(
                        sessions.get(&ticket).and_then(Option::as_ref),
                        room_id,
                    )
            });
            room.cluster_showroom_energy = energy;
            self.deliver_cluster_frames(room_id, frames)?;
        }
        Ok(())
    }

    pub(super) fn tick_room_cluster_tracker(&mut self, now: Instant) -> Result<(), IdentityError> {
        self.tick_cluster_showroom_target_cleanup()?;
        self.tick_room_cluster_showroom_energy(now)?;
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.cluster_projectiles.is_empty() {
                continue;
            }
            if allowed {
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
            }
            let mut pending: VecDeque<_> = std::mem::take(&mut room.cluster_projectiles).into();
            while let Some(projectile) = pending.pop_front() {
                if let Err(error) = self.tick_cluster_projectile(room_id, projectile, now) {
                    if let Some(room) = self.rooms.get_mut(room_id) {
                        room.cluster_projectiles.extend(pending);
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn tick_cluster_projectile(
        &mut self,
        room_id: RoomId,
        mut projectile: ClusterProjectile,
        now: Instant,
    ) -> Result<(), IdentityError> {
        let allowed = self.held_weapons_allowed(room_id);
        let sessions = &self.game_sessions;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let guid = projectile.flight.emitter.guid;
        let weapon_type = projectile.flight.emitter.weapon_type;
        let owner = projectile.flight.emitter.owner;
        let online = |ticket: MemberId| {
            identity_gravity_gun::session_can_control(
                sessions.get(&ticket).and_then(Option::as_ref),
                room_id,
            )
        };
        let owner_present = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == owner)
            .is_some_and(|(&ticket, member)| {
                online(ticket)
                    && member.entered
                    && !member.dismantled
                    && member.participation == Participation::Combat
                    && alive(room, owner)
            });
        let running = allowed
            && owner_present
            && room.accepting_entrants
            && !room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
        let mut frames = Vec::new();
        let mut encoding_error = None;
        let mut keep = false;

        if running {
            let Some(elapsed) = now.checked_duration_since(projectile.last_tick) else {
                eprintln!("cluster flight {guid} has non-monotonic room time");
                room.cluster_projectiles.push(projectile);
                return Ok(());
            };
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            let tanks = munition_tanks(room);
            let scene = ClusterScene::new(
                room,
                &geometry,
                &tanks,
                owner,
                self.skill_placements.get(&room_id),
            );
            match projectile
                .flight
                .advance(elapsed, room, &scene, now, online)
            {
                Ok(tick) => {
                    projectile.last_tick = now;
                    projectile.flight.emitter.pose.frame_cnt =
                        projectile.flight.emitter.pose.frame_cnt.wrapping_add(1);
                    frames.push(ArenaFrame {
                        to: None,
                        body: arena_messages::physics_full(guid, &projectile.flight.emitter.pose),
                    });
                    match tick.end {
                        None => keep = true,
                        Some(ClusterEnd::Contact {
                            position, target, ..
                        }) => {
                            let shield = target.map_or(ClusterShield::None, |target| {
                                match identity_guide_3604010::shield_kind(room, target) {
                                    GuideContactKind::WorldOrHull => ClusterShield::None,
                                    GuideContactKind::OrdinaryShield => ClusterShield::Ordinary,
                                    GuideContactKind::UltimateShield => ClusterShield::Ultimate,
                                }
                            });
                            let actions = projectile
                                .flight
                                .impact_actions(room, target, shield, now, online);
                            let session = (guid % u64::from(u32::MAX)) as u32 + 1;
                            match projectile.flight.impact_frames(&actions, position, session) {
                                Ok(bodies) => frames.extend(
                                    bodies.into_iter().map(|body| ArenaFrame { to: None, body }),
                                ),
                                Err(error) => {
                                    eprintln!(
                                        "cluster flight {guid} action encoding failed: {error}"
                                    );
                                    encoding_error = Some(IdentityError::Protocol);
                                }
                            }
                            frames.push(ArenaFrame {
                                to: None,
                                body: arena_messages::delete_emitter(
                                    guid,
                                    weapon_type,
                                    EmitterDestroyReason::Hit,
                                ),
                            });
                        }
                        Some(
                            ClusterEnd::Expired { .. }
                            | ClusterEnd::OutOfRange { .. }
                            | ClusterEnd::Cancelled { .. },
                        ) => {
                            frames.push(ArenaFrame {
                                to: None,
                                body: arena_messages::delete_emitter(
                                    guid,
                                    weapon_type,
                                    EmitterDestroyReason::Removed,
                                ),
                            });
                        }
                    }
                }
                Err(error) => {
                    eprintln!("cluster flight {guid} stopped: {error:?}");
                    frames.push(ArenaFrame {
                        to: None,
                        body: arena_messages::delete_emitter(
                            guid,
                            weapon_type,
                            EmitterDestroyReason::Removed,
                        ),
                    });
                }
            }
        } else {
            projectile.flight.cancel();
            frames.push(ArenaFrame {
                to: None,
                body: arena_messages::delete_emitter(
                    guid,
                    weapon_type,
                    EmitterDestroyReason::Removed,
                ),
            });
        }
        if keep {
            room.cluster_projectiles.push(projectile);
        }
        let delivery = self.deliver_cluster_frames(room_id, frames);
        match (encoding_error, delivery) {
            (Some(error), _) => Err(error),
            (None, result) => result,
        }
    }

    fn deliver_cluster_frames(
        &mut self,
        room_id: RoomId,
        frames: Vec<ArenaFrame>,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(());
        };
        let (_, deliveries) = Self::split_arena_frames(room, frames, None);
        let mut first_error = None;
        for (ticket, messages) in deliveries {
            if let Err(error) = self.deliver(ticket, messages) {
                if first_error.is_none() {
                    first_error = Some(error);
                } else {
                    eprintln!("cluster emitter delivery failed: {error}");
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}
