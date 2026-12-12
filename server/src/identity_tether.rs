//! Delivery for room-owned tethers. The affected client's local tank receives
//! its own force windows. All entered clients can see the emitter.

use std::time::Instant;

use super::{IdentityCore, IdentityError};
use crate::arena::{ArenaRoom, Participation, RoomId};
use crate::arena_tether::TetherFrames;

impl IdentityCore {
    pub(super) fn tick_room_tethers(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let sessions = &self.game_sessions;
            let Some(ArenaRoom {
                members,
                combat_alive,
                infinite,
                tethers,
                next_force_id,
                ..
            }) = self.rooms.get_mut(room_id)
            else {
                continue;
            };
            if !tethers.needs_tick() {
                continue;
            }
            let frames = tethers.tick(
                now,
                |ticket, block_guid| {
                    let session = sessions.get(&ticket)?.as_ref()?;
                    let member = members.get(&ticket)?;
                    let guid = member.player.id.get() as u64;
                    (session.disconnected_at.is_none()
                        && !session.leaving_arena
                        && member.entered
                        && member.participation == Participation::Combat
                        && !member.dismantled
                        && combat_alive.get(&guid) != Some(&false)
                        && infinite
                            .as_ref()
                            .and_then(|rules| rules.competitor(guid))
                            .is_none_or(|entry| entry.alive)
                        && member.plan.plan.iter().any(|block| block.id == block_guid))
                    .then_some(member.snapshot)
                },
                next_force_id,
            );
            for issue in frames.issues {
                eprintln!("tether stopped in room {room_id}: {issue:?}");
            }
            for frame in frames.targeted {
                if self
                    .game_sessions
                    .get(&frame.owner)
                    .and_then(Option::as_ref)
                    .is_some_and(|session| {
                        session.arena == Some(room_id)
                            && session.disconnected_at.is_none()
                            && !session.leaving_arena
                    })
                {
                    self.deliver(frame.owner, vec![frame.body])?;
                }
            }
            for body in frames.broadcast {
                self.broadcast_room(room_id, body, None)?;
            }
        }
        Ok(())
    }

    pub(super) fn take_departing_tethers(&mut self, room_id: RoomId, guid: u64) -> TetherFrames {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return TetherFrames::default();
        };
        let Some((ticket, member)) = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == guid)
        else {
            return TetherFrames::default();
        };
        room.tethers
            .remove_owner(*ticket, member.snapshot.frame_cnt, Instant::now())
    }
}
