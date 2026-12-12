//! Room dispatch for 3111020 projectile contacts and detector state.
//!
//! Client-visible projectiles use 1042/110/510. A server-side contact point
//! drives 382/383 without asserting an unverified native attachment model.
//! Nearest-target routing, the wall query offset, and following a struck tank
//! are private-server rules rather than observed original dynamic behavior.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_guide_3604010, identity_magnet, unix_millis};
use crate::arena::combat::bomb_plane_flight;
use crate::arena::volley::munition_tanks;
use crate::arena::{ArenaRoom, Participation};
use crate::arena_guide_3604010::GuideContactKind;
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::client_gameplay::ClientSnapshot;
use crate::identity_instruments;

fn vehicle_pose(room: &ArenaRoom, guid: u64) -> Option<ClientSnapshot> {
    if !bomb_plane_flight::alive(room, guid) {
        return None;
    }
    if let Some(member) = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == guid)
    {
        return (member.entered
            && !member.dismantled
            && member.participation == Participation::Combat)
            .then_some(member.snapshot);
    }
    room.bots
        .actor(guid)
        .filter(|actor| actor.is_alive())
        .map(|actor| actor.snapshot())
}

/// Frames for a fresh scene entry after the source vehicle has been created.
pub(super) fn flight_entry_frames(room: &ArenaRoom) -> Vec<Vec<u8>> {
    room.detector_flights.entry_frames()
}

/// Use for a fresh scene reconstruction after its target vehicles exist, not
/// in addition to replaying the same saved 382 from a retained session.
pub(super) fn detector_entry_frames(room: &ArenaRoom, owner: u64, now: f64) -> Vec<Vec<u8>> {
    identity_instruments::detector_entry_frames(room, owner, now)
}

/// Use in a real owner death/leave path. Temporary transport loss is not a
/// leave while the room retains that member's session.
pub(super) fn clear_detector_owner(room: &mut ArenaRoom, owner: u64) -> Vec<ArenaFrame> {
    let mut frames = room.detector_flights.cancel_owner(owner);
    frames.extend(identity_instruments::clear_detectors(room, Some(owner)));
    frames
}

/// Stop all remaining projectiles and spots when this room's round ends.
pub(super) fn clear_detector_room(room: &mut ArenaRoom) -> Vec<ArenaFrame> {
    let mut frames = room.detector_flights.cancel_all();
    frames.extend(identity_instruments::clear_detectors(room, None));
    frames
}

impl IdentityCore {
    /// Step admitted flights against this room's current scene and vehicles.
    /// The ordinary detector tick runs afterwards and sends the owner 382/383.
    pub(super) fn tick_room_detector_flights(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.detector_flights.is_empty() && room.detectors.is_empty() {
                continue;
            }
            let running = allowed
                && room.accepting_entrants
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            let mut frames = Vec::new();
            if !running {
                frames.extend(clear_detector_room(room));
            } else if !room.detector_flights.is_empty() {
                let unix_now = unix_millis()? as f64 / 1000.0;
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
                let mut flights = std::mem::take(&mut room.detector_flights);
                let absent: BTreeSet<u64> = flights
                    .owners()
                    .filter(|owner| vehicle_pose(room, *owner).is_none())
                    .collect();
                for owner in absent {
                    frames.extend(flights.cancel_owner(owner));
                    frames.extend(identity_instruments::clear_detectors(room, Some(owner)));
                }
                if !flights.is_empty() {
                    let geometry = room
                        .geometry
                        .clone()
                        .unwrap_or_else(|| Arc::clone(&self.arena_geometry));
                    let mesh = room.munitions.ensure_mesh(&geometry);
                    let tanks = Arc::new(munition_tanks(room));
                    let placements = self.skill_placements.get(&room_id);
                    let tick = flights.tick(
                        now,
                        |owner| {
                            mesh.as_ref().map(|mesh| {
                                identity_guide_3604010::RoomScene::new(
                                    room,
                                    Arc::clone(mesh),
                                    Arc::clone(&tanks),
                                    placements,
                                    owner,
                                )
                            })
                        },
                        |target| {
                            identity_guide_3604010::shield_kind(room, target)
                                == GuideContactKind::UltimateShield
                        },
                    );
                    for issue in tick.issues {
                        eprintln!("detector flight in room {room_id}: {issue:?}");
                    }
                    frames.extend(tick.frames);
                    for impact in tick.impacts {
                        let Some(mut detector) = impact.to_detector(now, unix_now) else {
                            continue;
                        };
                        if let Some(target) = impact.target {
                            let Some(pose) = vehicle_pose(room, target.player) else {
                                eprintln!(
                                    "detector {} lost contacted vehicle {} in room {room_id}",
                                    impact.detector_guid, target.player
                                );
                                continue;
                            };
                            if !detector.attach_to_vehicle(target.player, pose) {
                                eprintln!(
                                    "detector {} cannot attach to vehicle {} in room {room_id}",
                                    impact.detector_guid, target.player
                                );
                                continue;
                            }
                        } else {
                            detector.attach_to_world(impact.incoming);
                        }
                        room.detectors.push(detector);
                    }
                }
                room.detector_flights = flights;
            }
            let (_, deliveries) = Self::split_arena_frames(room, frames, None);
            for (ticket, frames) in deliveries {
                self.deliver(ticket, frames)?;
            }
        }
        Ok(())
    }
}
