//! Runs active player fireguns through native room hit and placement delivery.

use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_magnet, placed_state_frame, unix_millis};
use crate::arena::Participation;
use crate::arena::combat::{EquipmentControl, block_message, firegun, firegun_hit};
use crate::arena_infinite::{ArenaPhase, DamageSource};

impl IdentityCore {
    pub(super) fn tick_room_fireguns(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            let keys: Vec<_> = room.fireguns.keys().collect();
            if keys.is_empty() {
                continue;
            }
            let mode_allowed = self.held_weapons_allowed(room_id);
            for (ticket, block) in keys {
                let present = self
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
                let state = room.members.get(&ticket).and_then(|member| {
                    let gun = member
                        .plan
                        .plan
                        .iter()
                        .find(|candidate| candidate.id == block)?;
                    let weapon = self.config.combat.weapon(
                        crate::blueprints::garage_mode(member.plan.id),
                        gun,
                        EquipmentControl::Player,
                    )?;
                    if !firegun::manages(gun.block_type, weapon.weapon_type_id) {
                        return None;
                    }
                    let guid = member.player.id.get() as u64;
                    let still_holding = member.entered
                        && !member.dismantled
                        && member.participation == Participation::Combat
                        && member
                            .health
                            .values()
                            .any(|cell| cell.block_guid == block && cell.hp > 0)
                        && member
                            .skills
                            .get(&block)
                            .is_some_and(|state| state.is_consuming_fuel())
                        && room.combat_alive.get(&guid) != Some(&false)
                        && !room.emp_silence.is_silenced(guid, block, now)
                        && !room.infinite.as_ref().is_some_and(|rules| {
                            rules.phase() == ArenaPhase::Ended
                                || rules.competitor(guid).is_some_and(|entry| !entry.alive)
                        });
                    Some((weapon.config, still_holding))
                });
                if !mode_allowed || !present || !matches!(state, Some((_, true))) {
                    room.fireguns.stop(ticket, block);
                    let mut owner_frames = vec![block_message(345, block)];
                    if let Some((config, _)) = state
                        && let Some(skill) = room
                            .members
                            .get_mut(&ticket)
                            .and_then(|member| member.skills.get_mut(&block))
                    {
                        skill.stop(&config, now);
                        owner_frames.extend(skill.fuel_message(block));
                    }
                    if present {
                        self.deliver(ticket, owner_frames)?;
                    }
                    self.broadcast_room(room_id, block_message(367, block), Some(ticket))?;
                    continue;
                }
                if !room.fireguns.take_due(ticket, block, now) {
                    continue;
                }
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
                let geometry = room
                    .geometry
                    .clone()
                    .unwrap_or_else(|| self.arena_geometry.clone());
                let pulse = firegun_hit::execute(
                    room,
                    &self.config.combat,
                    &geometry,
                    self.skill_placements.get(&room_id),
                    ticket,
                    block,
                    now,
                );
                if let Some(issue) = room.fireguns.new_issue(ticket, block, pulse.issue)
                    && issue != firegun_hit::FiregunIssue::InvalidEmitter
                {
                    eprintln!(
                        "firegun pulse unavailable in room {room_id} for block {block}: {issue:?}"
                    );
                }
                let at = unix_millis()? as f64 / 1000.0;
                for hit in pulse.hits {
                    let tick = self.room_hit_tick(
                        room_id,
                        hit.outcome,
                        DamageSource::shot_by(hit.attacker, hit.weapon_type),
                        at,
                    )?;
                    self.apply_arena_tick(room_id, None, tick)?;
                }
                for building in pulse.buildings {
                    let Some(hit) = self
                        .skill_placements
                        .get_mut(&room_id)
                        .and_then(|placed| placed.hit(building.guid, building.damage))
                    else {
                        continue;
                    };
                    let frame = if hit.after_hp <= 0.0 {
                        if let Some(room) = self.rooms.get_mut(room_id) {
                            room.remove_party_block_guid(building.guid);
                        }
                        Some(hit.item.destroy_frame())
                    } else {
                        placed_state_frame(&hit)
                    };
                    if let Some(frame) = frame {
                        self.broadcast_room(room_id, frame, None)?;
                    }
                }
            }
        }
        Ok(())
    }
}
