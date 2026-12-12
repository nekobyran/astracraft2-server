use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_gravity_gun};
use crate::arena::RoomId;
use crate::arena_infinite::ArenaPhase;

impl IdentityCore {
    pub(super) fn tick_room_phantom_decoys(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let deliveries = {
                let Some(room) = self.rooms.get_mut(room_id) else {
                    continue;
                };
                if room.phantom_decoys.is_empty() {
                    continue;
                }
                let mut decoys = std::mem::take(&mut room.phantom_decoys);
                let frames = if room.accepting_entrants
                    && room
                        .infinite
                        .as_ref()
                        .is_none_or(|rules| rules.phase() != ArenaPhase::Ended)
                {
                    decoys.tick(room, now, |ticket| {
                        identity_gravity_gun::session_can_control(
                            self.game_sessions.get(&ticket).and_then(Option::as_ref),
                            room_id,
                        )
                    })
                } else {
                    decoys.clear()
                };
                room.phantom_decoys = decoys;
                Self::split_arena_frames(room, frames, None).1
            };
            for (ticket, frames) in deliveries {
                if self.game_sessions.contains_key(&ticket) {
                    self.deliver(ticket, frames)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn take_member_phantom_frames(
        &mut self,
        room_id: RoomId,
        owner: u64,
    ) -> Vec<Vec<u8>> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Vec::new();
        };
        let Some(ticket) = room.members.iter().find_map(|(&ticket, member)| {
            (member.player.id.get() as u64 == owner).then_some(ticket)
        }) else {
            return Vec::new();
        };
        room.phantom_decoys
            .remove_owner(ticket)
            .into_iter()
            .map(|frame| frame.body)
            .collect()
    }
}
