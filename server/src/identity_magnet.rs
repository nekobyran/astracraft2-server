//! Delivers room-owned magnet links and settles their delayed cooldown.

use std::time::Instant;

use super::identity_gravity_gun::session_can_control;
use super::{IdentityCore, IdentityError, modes};
use crate::arena::combat::block_message;
use crate::arena::{ArenaRoom, MemberId, RoomId};
use crate::arena_infinite::ArenaFrame;
use crate::arena_magnet::MagnetOutput;
use crate::arena_messages::skill_cd_start;

/// A room with no robots still has live team assignments in its mode roster.
pub(super) fn refresh_fixed_combat_teams(room: &mut ArenaRoom, mode: Option<&modes::ModeMatch>) {
    let Some(mode) = mode else {
        return;
    };
    if !modes::registry::get(room.match_type())
        .is_some_and(|rule| matches!(rule.team, modes::registry::TeamRule::Fixed { .. }))
    {
        return;
    }
    for guid in room
        .members
        .values()
        .map(|member| member.player.id.get() as u64)
        .chain(room.bots.guids())
    {
        if let Some(team) = mode.participant_team(guid) {
            room.combat_teams.insert(guid, team);
        }
    }
}

impl IdentityCore {
    pub(super) fn tick_room_magnets(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            if self
                .rooms
                .get(room_id)
                .is_none_or(|room| room.magnets.is_empty())
            {
                continue;
            }
            let allowed = self.held_weapons_allowed(room_id);
            let sessions = &self.game_sessions;
            let mode = self.mode_matches.get(&room_id);
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            refresh_fixed_combat_teams(room, mode);
            let mut magnets = std::mem::take(&mut room.magnets);
            let output = magnets.tick(
                room,
                self.skill_placements.get(&room_id),
                now,
                allowed,
                |ticket| {
                    session_can_control(sessions.get(&ticket).and_then(Option::as_ref), room_id)
                },
            );
            room.magnets = magnets;
            self.deliver_magnet_output(room_id, None, None, now, output)?;
        }
        Ok(())
    }

    pub(super) fn cancel_room_magnet(
        &mut self,
        room_id: RoomId,
        owner: MemberId,
        block: u64,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let mut output = room.magnets.cancel(owner, block);
        // The generic Game1036 path already handled end frames and the clock.
        output.finished.clear();
        self.deliver_magnet_output(room_id, Some(owner), None, Instant::now(), output)
    }

    pub(super) fn remove_magnets_for_player(
        &mut self,
        room_id: RoomId,
        guid: u64,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let output = room.magnets.remove_player(guid);
        self.deliver_magnet_output(room_id, None, Some(guid), Instant::now(), output)?;
        Ok(())
    }

    fn deliver_magnet_output(
        &mut self,
        room_id: RoomId,
        local: Option<MemberId>,
        departing: Option<u64>,
        now: Instant,
        mut output: MagnetOutput,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        for force in std::mem::take(&mut output.robot_forces) {
            if room.bots.queue_magnet_force(force.guid, force.world_force) {
                output.frames.push(force.owner_frame);
            } else {
                let stopped = room.magnets.cancel(force.owner, force.block);
                output.frames.extend(stopped.frames);
                output.finished.extend(stopped.finished);
                eprintln!("magnet could not apply robot force in room {room_id}");
            }
        }
        for issue in output.issues {
            eprintln!("magnet stopped in room {room_id}: {issue:?}");
        }
        for cast in output.finished {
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
            output.frames.push(ArenaFrame {
                to: Some(cast.owner_guid),
                body: block_message(345, cast.block),
            });
            let disabled = block_message(367, cast.block);
            output
                .frames
                .extend(room.members.values().filter_map(|member| {
                    let guid = member.player.id.get() as u64;
                    (member.entered && guid != cast.owner_guid).then(|| ArenaFrame {
                        to: Some(guid),
                        body: disabled.clone(),
                    })
                }));
            if let Some(cd) = cast.config.release_cooldown() {
                output.frames.push(ArenaFrame {
                    to: Some(cast.owner_guid),
                    body: skill_cd_start(cast.block, cd),
                });
            }
        }
        let (own, deliveries) = Self::split_arena_frames(room, output.frames, local);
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
