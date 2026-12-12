//! Gravity-gun match lifecycle and the native client message routing.

use std::time::Instant;

use super::{ClearFrame, GameSession, IdentityCore, IdentityError, encoded_response};
use crate::arena::combat::block_message;
use crate::arena::{MemberId, RoomId};
use crate::arena_gravity_gun::{BallCommand, BallSnapshot, GravityOutput};
use crate::arena_infinite::ArenaFrame;
use crate::{arena_messages, arena_skills};

impl IdentityCore {
    pub(super) fn held_weapons_allowed(&self, room_id: RoomId) -> bool {
        self.rooms.get(room_id).is_none_or(|room| room.pk_1201_damage_allowed())
            && !self
            .mode_matches
            .get(&room_id)
            .is_some_and(|mode| mode.is_preparing_capture() || mode.is_ended())
    }

    fn gravity_ball_snapshot(&self, room_id: RoomId) -> Option<BallSnapshot> {
        let ball = self.mode_matches.get(&room_id)?.football_ball()?;
        Some(BallSnapshot {
            guid: ball.guid,
            pos: ball.pos,
            velocity: ball.velocity,
        })
    }

    pub(super) fn tick_room_gravity_guns(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            if self
                .rooms
                .get(room_id)
                .is_none_or(|room| room.gravity_guns.is_empty())
            {
                continue;
            }
            let ball = self.gravity_ball_snapshot(room_id);
            let allowed = self.held_weapons_allowed(room_id);
            let sessions = &self.game_sessions;
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let mut guns = std::mem::take(&mut room.gravity_guns);
            let output = guns.tick(room, ball, now, allowed, |ticket| {
                session_can_control(sessions.get(&ticket).and_then(Option::as_ref), room_id)
            });
            room.gravity_guns = guns;
            self.deliver_gravity_output(room_id, None, None, now, output)?;
        }
        Ok(())
    }

    /// Game1041 is the second press of a gravity gun that already acquired a
    /// target. The room chooses the target and release direction.
    pub(super) fn game_gravity_gun_shoot(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let (Some(room_id), Some(block)) = (game.arena, arena_skills::decode_guid(payload)) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena || !self.held_weapons_allowed(room_id) {
            return Ok(Vec::new());
        }
        let ball = self.gravity_ball_snapshot(room_id);
        let sessions = &self.game_sessions;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let now = Instant::now();
        let mut guns = std::mem::take(&mut room.gravity_guns);
        let output = guns.release(room, ball, game.ticket, block, now, |ticket| {
            ticket == game.ticket
                || session_can_control(sessions.get(&ticket).and_then(Option::as_ref), room_id)
        });
        room.gravity_guns = guns;
        Ok(self
            .deliver_gravity_output(room_id, Some(game.ticket), None, now, output)?
            .into_iter()
            .map(encoded_response)
            .collect())
    }

    pub(super) fn cancel_room_gravity_gun(
        &mut self,
        room_id: RoomId,
        owner: MemberId,
        block: u64,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let mut output = room.gravity_guns.cancel(owner, block);
        // Game1036 has already sent the shared skill end and cooldown frames.
        output.finished.clear();
        self.deliver_gravity_output(room_id, Some(owner), None, Instant::now(), output)
    }

    pub(super) fn remove_gravity_guns_for_player(
        &mut self,
        room_id: RoomId,
        guid: u64,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let output = room.gravity_guns.remove_owner(guid);
        self.deliver_gravity_output(room_id, None, Some(guid), Instant::now(), output)?;
        Ok(())
    }

    pub(super) fn deliver_gravity_output(
        &mut self,
        room_id: RoomId,
        local: Option<MemberId>,
        departing: Option<u64>,
        now: Instant,
        output: GravityOutput,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let GravityOutput {
            targets,
            frames,
            shots,
            finished,
            balls,
            issues,
        } = output;
        for issue in issues {
            eprintln!("gravity gun stopped in room {room_id}: {issue:?}");
        }
        let mut rejected_ball_shot = None;
        if let Some(mode) = self.mode_matches.get_mut(&room_id) {
            for command in balls {
                match command {
                    BallCommand::Hold {
                        guid,
                        owner_guid,
                        hold_pos,
                    } => {
                        if !mode.football_hold_ball(guid, owner_guid, hold_pos) {
                            eprintln!("gravity gun could not hold football in room {room_id}");
                        }
                    }
                    BallCommand::Launch {
                        guid,
                        owner_guid,
                        velocity,
                    } => {
                        if !mode.football_launch_ball(guid, owner_guid, velocity) {
                            rejected_ball_shot = Some(owner_guid);
                            eprintln!("gravity gun could not launch football in room {room_id}");
                        }
                    }
                    BallCommand::Release { guid, owner_guid } => {
                        mode.football_release_ball(guid, owner_guid);
                    }
                }
            }
        }
        let mut routed: Vec<_> = targets
            .into_iter()
            .map(|update| ArenaFrame {
                to: None,
                body: arena_messages::gravity_gun_targets(
                    update.owner_guid,
                    update.block,
                    update.target.as_slice(),
                ),
            })
            .collect();
        routed.extend(frames);
        routed.extend(shots.into_iter().filter_map(|shot| {
            (rejected_ball_shot != Some(shot.owner_guid)).then(|| ArenaFrame {
                to: None,
                body: arena_messages::gravity_gun_shoot(shot.owner_guid, shot.block),
            })
        }));
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        for cast in finished {
            if departing == Some(cast.owner_guid) {
                continue;
            }
            let Some(state) = room
                .members
                .get_mut(&cast.owner)
                .and_then(|member| member.skills.get_mut(&cast.block))
            else {
                continue;
            };
            state.stop(&cast.config, now);
            let stopped = block_message(345, cast.block);
            routed.push(ArenaFrame {
                to: Some(cast.owner_guid),
                body: stopped,
            });
            let disabled = block_message(367, cast.block);
            routed.extend(room.members.values().filter_map(|member| {
                let guid = member.player.id.get() as u64;
                (member.entered && guid != cast.owner_guid).then(|| ArenaFrame {
                    to: Some(guid),
                    body: disabled.clone(),
                })
            }));
            if let Some(cd) = cast.config.release_cooldown() {
                routed.push(ArenaFrame {
                    to: Some(cast.owner_guid),
                    body: arena_messages::skill_cd_start(cast.block, cd),
                });
            }
        }
        let (own, deliveries) = Self::split_arena_frames(room, routed, local);
        let departing_ticket = departing.and_then(|guid| {
            room.members.iter().find_map(|(ticket, member)| {
                (member.player.id.get() as u64 == guid).then_some(*ticket)
            })
        });
        for (ticket, frames) in deliveries {
            if Some(ticket) != departing_ticket
                && session_can_control(
                    self.game_sessions.get(&ticket).and_then(Option::as_ref),
                    room_id,
                )
            {
                self.deliver(ticket, frames)?;
            }
        }
        Ok(own)
    }
}

pub(super) fn session_can_control(game: Option<&GameSession>, room_id: RoomId) -> bool {
    game.is_some_and(|game| {
        game.arena == Some(room_id) && game.disconnected_at.is_none() && !game.leaving_arena
    })
}
