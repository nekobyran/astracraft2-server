//! Tick Shock Bomb emitters in the same room that admitted their launch.

use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_magnet};
use crate::arena::combat::quantum_flight::QuantumEndKind;
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_messages::{self, EmitterDestroyReason};

impl IdentityCore {
    pub(super) fn tick_room_shock(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.shock_projectiles.is_empty() {
                continue;
            }
            let running = allowed
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|r| r.phase() == ArenaPhase::Ended);
            if running {
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
            }
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            let mut frames = Vec::new();
            for mut shot in std::mem::take(&mut room.shock_projectiles) {
                let guid = shot.emitter.guid;
                let weapon_type = shot.emitter.weapon_type;
                let mut reason = EmitterDestroyReason::Removed;
                if running {
                    let tick =
                        shot.flight
                            .tick(room, &geometry, self.skill_placements.get(&room_id), now);
                    if let Some(issue) = tick.issue {
                        eprintln!("shock bomb flight {guid} at {:?}: {issue:?}", tick.position);
                    }
                    shot.emitter.pose.pos = tick.position;
                    let frame = &mut shot.emitter.pose.frame_cnt;
                    *frame = frame.wrapping_add(1);
                    if tick.finished || *frame % 2 == 0 {
                        frames.push(ArenaFrame {
                            to: None,
                            body: arena_messages::physics_interval(guid, &shot.emitter.pose, 2),
                        });
                    }
                    if !tick.finished {
                        room.shock_projectiles.push(shot);
                        continue;
                    }
                    if let Some(end) = tick.end
                        && !matches!(end.kind, QuantumEndKind::Range | QuantumEndKind::Expired)
                    {
                        reason = EmitterDestroyReason::Hit;
                        frames.extend(shot.impact(room, end));
                    }
                }
                frames.push(ArenaFrame {
                    to: None,
                    body: arena_messages::delete_emitter(guid, weapon_type, reason),
                });
            }
            let (_, deliveries) = Self::split_arena_frames(room, frames, None);
            for (ticket, frames) in deliveries {
                self.deliver(ticket, frames)?;
            }
        }
        Ok(())
    }
}
