//! Applies room-owned railgun stages using the existing match hit lifecycle.

use std::time::Instant;

use super::{IdentityCore, IdentityError, unix_millis};
use crate::arena::combat::charge_ray_runtime;
use crate::arena_infinite::DamageSource;

impl IdentityCore {
    pub(super) fn tick_room_charge_rays(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            let keys = room.charge_rays.keys();
            if keys.is_empty() {
                continue;
            }
            let room_allowed = !self
                .mode_matches
                .get(&room_id)
                .is_some_and(|mode| mode.is_preparing_capture() || mode.is_ended());
            for (ticket, block) in keys {
                let allowed = room_allowed
                    && self
                        .game_sessions
                        .get(&ticket)
                        .and_then(Option::as_ref)
                        .is_some_and(|session| {
                            session.arena == Some(room_id)
                                && !session.leaving_arena
                                && session.disconnected_at.is_none()
                        });
                let Some(room) = self.rooms.get_mut(room_id) else {
                    break;
                };
                let step = charge_ray_runtime::advance(
                    room,
                    ticket,
                    block,
                    allowed,
                    &self.config.combat,
                    now,
                );
                for frame in step.frames {
                    self.broadcast_room(room_id, frame, None)?;
                }
                for hit in step.hits {
                    let tick = self.room_hit_tick(
                        room_id,
                        hit.outcome,
                        DamageSource::shot_by(hit.attacker, hit.weapon_type),
                        unix_millis()? as f64 / 1000.0,
                    )?;
                    self.apply_arena_tick(room_id, None, tick)?;
                }
            }
        }
        Ok(())
    }
}
