//! Room delivery and terminal ordering for 3404010 emitters.

use std::collections::VecDeque;
use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_magnet, unix_millis};
use crate::arena::RoomId;
use crate::arena::combat::{
    CombatHit,
    emp_trap::{EmpEnd, EmpProjectile},
};
use crate::arena::volley::munition_tanks;
use crate::arena_infinite::{ArenaFrame, ArenaPhase, DamageSource};
use crate::arena_messages::{self, EmitterDestroyReason};

struct EmpDelivery {
    before_hit: Vec<ArenaFrame>,
    hit: Option<CombatHit>,
    delete: Option<Vec<u8>>,
}

impl IdentityCore {
    /// Each projectile is settled completely before advancing the next one,
    /// so an earlier core break updates the room before the next collision.
    pub(super) fn tick_room_emp_traps(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.emp_projectiles.is_empty() {
                continue;
            }
            if allowed {
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
            }
            let mut pending: VecDeque<_> = std::mem::take(&mut room.emp_projectiles).into();
            while let Some(projectile) = pending.pop_front() {
                if let Err(error) = self.tick_emp_projectile(room_id, projectile, now) {
                    if let Some(room) = self.rooms.get_mut(room_id) {
                        room.emp_projectiles.extend(pending);
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn tick_emp_projectile(
        &mut self,
        room_id: RoomId,
        mut projectile: EmpProjectile,
        now: Instant,
    ) -> Result<(), IdentityError> {
        let allowed = self.held_weapons_allowed(room_id);
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let running = allowed
            && room.accepting_entrants
            && !room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
        let guid = projectile.emitter.guid;
        let weapon_type = projectile.emitter.weapon_type;
        let mut delivery = EmpDelivery {
            before_hit: Vec::new(),
            hit: None,
            delete: None,
        };
        let mut keep = false;

        if running {
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            let tanks = munition_tanks(room);
            match projectile.advance(&geometry, &tanks, now) {
                Ok(tick) => {
                    projectile.emitter.pose.frame_cnt =
                        projectile.emitter.pose.frame_cnt.wrapping_add(1);
                    // 110 carries the actual simulated pose even on the terminal tick.
                    delivery.before_hit.push(ArenaFrame {
                        to: None,
                        body: arena_messages::physics_full(guid, &projectile.emitter.pose),
                    });
                    match tick.end {
                        None => keep = true,
                        Some(end @ EmpEnd::Collision { .. }) => {
                            match projectile.impact(room, &self.config.combat, end, now) {
                                Ok(effects) => {
                                    delivery.before_hit.extend(effects.frames);
                                    delivery.hit = effects.hit;
                                }
                                Err(error) => eprintln!("emp trap {guid} impact failed: {error:?}"),
                            }
                            delivery.delete = Some(arena_messages::delete_emitter(
                                guid,
                                weapon_type,
                                EmitterDestroyReason::Hit,
                            ));
                        }
                        Some(EmpEnd::Expired { .. } | EmpEnd::OutOfRange { .. }) => {
                            delivery.delete = Some(arena_messages::delete_emitter(
                                guid,
                                weapon_type,
                                EmitterDestroyReason::Removed,
                            ));
                        }
                    }
                }
                Err(issue) => {
                    eprintln!("emp trap {guid} flight ended: {issue:?}");
                    delivery.delete = Some(arena_messages::delete_emitter(
                        guid,
                        weapon_type,
                        EmitterDestroyReason::Removed,
                    ));
                }
            }
        } else {
            delivery.delete = Some(arena_messages::delete_emitter(
                guid,
                weapon_type,
                EmitterDestroyReason::Removed,
            ));
        }

        if keep {
            room.emp_projectiles.push(projectile);
        }
        // A disconnected recipient must not leave an already-applied shield
        // hit without its central settlement or prevent emitter cleanup.
        let mut error = self.deliver_emp_frames(room_id, delivery.before_hit).err();
        if let Some(hit) = delivery.hit {
            let result = unix_millis()
                .and_then(|millis| {
                    self.room_hit_tick(
                        room_id,
                        hit.outcome,
                        DamageSource::shot_by(hit.attacker, hit.weapon_type),
                        millis as f64 / 1000.0,
                    )
                })
                .and_then(|tick| self.apply_arena_tick(room_id, None, tick).map(|_| ()));
            if let Err(issue) = result {
                if error.is_none() {
                    error = Some(issue);
                } else {
                    eprintln!("emp trap {guid} hit settlement failed: {issue}");
                }
            }
        }
        if let Some(body) = delivery.delete {
            if let Err(issue) =
                self.deliver_emp_frames(room_id, vec![ArenaFrame { to: None, body }])
            {
                if error.is_none() {
                    error = Some(issue);
                } else {
                    eprintln!("emp trap {guid} emitter deletion failed: {issue}");
                }
            }
        }
        error.map_or(Ok(()), Err)
    }

    fn deliver_emp_frames(
        &mut self,
        room_id: RoomId,
        frames: Vec<ArenaFrame>,
    ) -> Result<(), IdentityError> {
        if frames.is_empty() {
            return Ok(());
        }
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(());
        };
        let (_, deliveries) = Self::split_arena_frames(room, frames, None);
        let mut error = None;
        for (ticket, messages) in deliveries {
            if let Err(issue) = self.deliver(ticket, messages) {
                if error.is_none() {
                    error = Some(issue);
                } else {
                    eprintln!("emp trap delivery failed: {issue}");
                }
            }
        }
        error.map_or(Ok(()), Err)
    }
}
