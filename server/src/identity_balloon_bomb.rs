//! Room scheduling and delivery for admitted balloon-gun skills.
//!
//! The normal skill path owns admission, fuel and cancellation. The room's
//! 250 ms held pulse is a private-server compatibility rule, not a recovered
//! native firing interval. Each pulse requires a current validated barrel.
//! The client performs the 1038 emitter while the room checks real contact.

use std::time::Instant;

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, encoded_response, identity_magnet,
    unix_millis,
};
use crate::arena::combat::{EquipmentControl, balloon_bomb, block_message};
use crate::arena::{MemberId, Participation, RoomId};
use crate::arena_infinite::{ArenaPhase, DamageSource};
use crate::arena_skills;

enum HoldStep {
    None,
    Stopped {
        owner_frames: Vec<Vec<u8>>,
        present: bool,
    },
    Emitted(Vec<u8>),
}

impl IdentityCore {
    /// Run once on the room clock, before that clock advances robot physics.
    /// The caller must not invoke this from packet handlers or more than once
    /// per physics step, because robot force is accumulated for the next step.
    pub(super) fn tick_room_balloon_bombs(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            let keys: Vec<_> = room.balloon_bombs.keys().collect();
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
                let step = {
                    let Some(room) = self.rooms.get_mut(room_id) else {
                        break;
                    };
                    let state = room.members.get(&ticket).and_then(|member| {
                        let gun = member.plan.plan.iter().find(|gun| gun.id == block)?;
                        let weapon = self.config.combat.weapon(
                            crate::blueprints::garage_mode(member.plan.id),
                            gun,
                            EquipmentControl::Player,
                        )?;
                        if !balloon_bomb::manages(gun.block_type, weapon.weapon_type_id) {
                            return None;
                        }
                        let guid = member.player.id.get() as u64;
                        let holding = member.entered
                            && !member.dismantled
                            && member.participation == Participation::Combat
                            && member
                                .health
                                .values()
                                .any(|cell| cell.block_guid == block && cell.hp > 0)
                            && member
                                .skills
                                .get(&block)
                                .is_some_and(|skill| skill.is_consuming_fuel())
                            && room.combat_alive.get(&guid) != Some(&false)
                            && !room.emp_silence.is_silenced(guid, block, now)
                            && !room.infinite.as_ref().is_some_and(|rules| {
                                rules.phase() == ArenaPhase::Ended
                                    || rules.competitor(guid).is_some_and(|entry| !entry.alive)
                            });
                        Some((weapon.config, holding))
                    });
                    if !allowed || !present || !matches!(state, Some((_, true))) {
                        room.balloon_bombs.stop(ticket, block);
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
                        HoldStep::Stopped {
                            owner_frames,
                            present,
                        }
                    } else if !room.balloon_bombs.take_due(ticket, block, now) {
                        HoldStep::None
                    } else {
                        let mut bombs = std::mem::take(&mut room.balloon_bombs);
                        let projectile = arena_skills::next_placed_guid();
                        let launch =
                            bombs.launch(room, &self.config.combat, ticket, block, projectile, now);
                        let frame = match launch {
                            Ok(launch) => match launch.presentation() {
                                Ok(frame) => {
                                    bombs.new_issue(ticket, block, None);
                                    Some(frame)
                                }
                                Err(error) => {
                                    bombs.discard_flight(projectile);
                                    eprintln!(
                                        "balloon emitter encoding failed in room {room_id} for block {block}: {error}"
                                    );
                                    None
                                }
                            },
                            Err(issue) => {
                                if let Some(issue) = bombs.new_issue(ticket, block, Some(issue))
                                    && issue != balloon_bomb::BalloonError::InvalidEmitter
                                {
                                    eprintln!(
                                        "balloon emitter unavailable in room {room_id} for block {block}: {issue:?}"
                                    );
                                }
                                None
                            }
                        };
                        room.balloon_bombs = bombs;
                        frame.map_or(HoldStep::None, HoldStep::Emitted)
                    }
                };
                match step {
                    HoldStep::None => {}
                    HoldStep::Stopped {
                        owner_frames,
                        present,
                    } => {
                        if present {
                            self.deliver(ticket, owner_frames)?;
                        }
                        self.broadcast_room(room_id, block_message(367, block), Some(ticket))?;
                    }
                    HoldStep::Emitted(frame) => self.broadcast_room(room_id, frame, None)?,
                }
            }
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let running = allowed
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            let mut bombs = std::mem::take(&mut room.balloon_bombs);
            let output = if running {
                bombs.tick(
                    room,
                    &geometry,
                    self.skill_placements.get(&room_id),
                    now,
                    true,
                )
            } else {
                bombs.clear_all()
            };
            room.balloon_bombs = bombs;
            for force in &output.robot_forces {
                if !room.bots.queue_magnet_force(force.guid, force.world_force) {
                    eprintln!(
                        "balloon force rejected in room {room_id} for robot {}",
                        force.guid
                    );
                }
            }
            self.deliver_balloon_output(room_id, None, output)?;
        }
        Ok(())
    }

    fn deliver_balloon_output(
        &mut self,
        room_id: RoomId,
        except: Option<MemberId>,
        output: balloon_bomb::BalloonOutput,
    ) -> Result<(), IdentityError> {
        let mut frames = Vec::new();
        for created in output.created {
            self.skill_placements
                .entry(room_id)
                .or_default()
                .insert(created.placed);
            frames.push(created.frame.body);
        }
        for removed in output.removed {
            // The common damage/leave path may already have sent Game397.
            if self
                .skill_placements
                .get_mut(&room_id)
                .and_then(|placed| placed.remove(removed.guid))
                .is_some()
            {
                frames.push(removed.frame.body);
            }
        }
        for (projectile, issue) in output.issues {
            if issue != balloon_bomb::BalloonError::OutsideScene {
                eprintln!("balloon projectile {projectile} in room {room_id}: {issue:?}");
            }
        }
        for shield in output.shield_hits {
            let Some(room) = self.rooms.get_mut(room_id) else {
                break;
            };
            let ticket = room.members.iter().find_map(|(&ticket, member)| {
                (member.player.id.get() as u64 == shield.target).then_some(ticket)
            });
            let outcome = match ticket {
                Some(ticket) => room.resolve_member_shield_hit(
                    ticket,
                    shield.block_hash,
                    shield.damage,
                    b"attr_subshield_3511010",
                    shield.attacker,
                    shield.position,
                    &self.config.combat,
                ),
                None => room.resolve_bot_shield_hit(
                    shield.attacker,
                    shield.target,
                    shield.block_hash,
                    shield.damage,
                    b"attr_subshield_3511010",
                    &self.config.combat,
                ),
            };
            if let Some(outcome) = outcome {
                let tick = self.room_hit_tick(
                    room_id,
                    outcome,
                    DamageSource::shot_by(shield.attacker, shield.weapon_type),
                    unix_millis()? as f64 / 1000.0,
                )?;
                self.apply_arena_tick(room_id, None, tick)?;
            }
        }
        for frame in frames {
            self.broadcast_room(room_id, frame, except)?;
        }
        Ok(())
    }

    /// Game1042 may be requested by any currently entered observer.
    pub(super) fn game_balloon_size(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let (Some(room_id), Some(guid)) = (game.arena, arena_skills::decode_guid(payload)) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena || game.disconnected_at.is_some() {
            return Ok(Vec::new());
        }
        let (Some(room), Some(placed)) =
            (self.rooms.get(room_id), self.skill_placements.get(&room_id))
        else {
            return Ok(Vec::new());
        };
        if !room
            .members
            .get(&game.ticket)
            .is_some_and(|member| member.entered)
        {
            return Ok(Vec::new());
        }
        Ok(room
            .balloon_bombs
            .size_reply(room, placed, guid, Instant::now())
            .into_iter()
            .map(encoded_response)
            .collect())
    }

    /// Replay after the joining client has received the target entities.
    pub(super) fn balloon_replay_frames(&self, room_id: RoomId, now: Instant) -> Vec<Vec<u8>> {
        let (Some(room), Some(placed)) =
            (self.rooms.get(room_id), self.skill_placements.get(&room_id))
        else {
            return Vec::new();
        };
        room.balloon_bombs.active_frames(room, placed, now)
    }

    /// Call at member departure, before or after the common placement cleanup.
    pub(super) fn clear_room_balloon_owner(
        &mut self,
        room_id: RoomId,
        owner: u64,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let departing = room.members.iter().find_map(|(&ticket, member)| {
            (member.player.id.get() as u64 == owner).then_some(ticket)
        });
        let output = room.balloon_bombs.remove_owner(owner);
        self.deliver_balloon_output(room_id, departing, output)
    }

    /// Call before disposing of a room or ending a match.
    pub(super) fn clear_room_balloons(&mut self, room_id: RoomId) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let output = room.balloon_bombs.clear_all();
        self.deliver_balloon_output(room_id, None, output)
    }
}
