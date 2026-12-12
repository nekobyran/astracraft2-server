//! Private-server entertainment portals in the persistent social lobby.
//!
//! These are deliberately server-defined locations, not recovered original
//! coordinates or original game features. A player must remain inside one
//! radius for one second; the room then receives a channel-5 system message and
//! the driver follows the normal native match-entry handoff.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use super::{IdentityCore, IdentityError};
use crate::arena::RoomId;
use crate::identity::Phase;
use crate::social_messages::{self, CombatChatInfo};

const DWELL: Duration = Duration::from_secs(1);
const COOLDOWN: Duration = Duration::from_secs(20);

#[derive(Clone, Copy)]
struct PlayPoint {
    pos: [f32; 3],
    radius: f32,
    vertical_tolerance: f32,
    match_type: u16,
    name: &'static str,
}

// Scene group 204 has a flat exported ground around y=72.5 near the recovered
// official entrance `[-1582, 77, -479]`. The offsets below are private-server
// placements chosen for this lobby and are not original portal coordinates.
const POINTS: [PlayPoint; 3] = [
    PlayPoint {
        pos: [-1582.0, 72.5, -379.0],
        radius: 22.0,
        vertical_tolerance: 12.0,
        match_type: 700,
        name: "无限擂台",
    },
    PlayPoint {
        pos: [-1662.0, 72.5, -419.0],
        radius: 22.0,
        vertical_tolerance: 12.0,
        match_type: 301,
        name: "派对创造",
    },
    PlayPoint {
        pos: [-1502.0, 72.5, -419.0],
        radius: 22.0,
        vertical_tolerance: 12.0,
        match_type: 1001,
        name: "极速竞速",
    },
];

#[derive(Default)]
struct PlayState {
    entered_at: Option<Instant>,
    last_trigger: Option<Instant>,
}

#[derive(Default)]
pub(super) struct LobbyPlaySchedule {
    entries: BTreeMap<(RoomId, u64), PlayState>,
}

struct Candidate {
    room_id: RoomId,
    scene_id: u64,
    ticket: [u8; 32],
    player: u64,
    name: String,
    point: PlayPoint,
}

fn point_at(pos: [f32; 3]) -> Option<PlayPoint> {
    POINTS.iter().copied().find(|point| {
        let dx = pos[0] - point.pos[0];
        let dz = pos[2] - point.pos[2];
        dx * dx + dz * dz <= point.radius * point.radius
            && (pos[1] - point.pos[1]).abs() <= point.vertical_tolerance
    })
}

impl IdentityCore {
    pub(super) fn tick_lobby_play(&mut self, now: Instant) -> Result<(), IdentityError> {
        let mut social_rooms = BTreeSet::new();
        let mut candidates = Vec::new();

        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            if room.match_type() != 0
                || room.lobby_room_id() != Some(crate::lobby_rooms::LOBBY_ROOM_ID)
            {
                continue;
            }
            social_rooms.insert(room_id);
            let scene_id = room.scene_id();
            for (ticket, member) in &room.members {
                if !member.entered || member.participation != crate::arena::Participation::Combat {
                    continue;
                }
                let Some(point) = point_at(member.snapshot.pos) else {
                    continue;
                };
                candidates.push(Candidate {
                    room_id,
                    scene_id,
                    ticket: *ticket,
                    player: member.player.id.get() as u64,
                    name: member.player.name.clone(),
                    point,
                });
            }
        }

        let schedule = &mut self.projection_schedule.lobby_play;
        schedule
            .entries
            .retain(|(room, _), _| social_rooms.contains(room));
        let in_zone = candidates
            .iter()
            .map(|candidate| (candidate.room_id, candidate.player))
            .collect::<BTreeSet<_>>();
        for (key, state) in &mut schedule.entries {
            if !in_zone.contains(key) {
                state.entered_at = None;
            }
        }

        let mut ready = Vec::new();
        for candidate in candidates {
            let state = schedule
                .entries
                .entry((candidate.room_id, candidate.player))
                .or_default();
            let entered_at = *state.entered_at.get_or_insert(now);
            if now.saturating_duration_since(entered_at) < DWELL
                || state
                    .last_trigger
                    .is_some_and(|last| now.saturating_duration_since(last) < COOLDOWN)
            {
                continue;
            }
            let Some(game) = self
                .game_sessions
                .get(&candidate.ticket)
                .and_then(Option::as_ref)
            else {
                continue;
            };
            if game.phase != Phase::GameConnected
                || game.arena != Some(candidate.room_id)
                || game.scene_id != candidate.scene_id
                || game.lobby_room_return.is_some()
            {
                continue;
            }
            ready.push(candidate);
        }

        for candidate in ready {
            let Some(room) = self.rooms.get(candidate.room_id) else {
                continue;
            };
            if room.match_type() != 0
                || room.lobby_room_id() != Some(crate::lobby_rooms::LOBBY_ROOM_ID)
                || !room.members.contains_key(&candidate.ticket)
            {
                continue;
            }
            let recipients = room
                .members
                .iter()
                .filter_map(|(ticket, member)| member.entered.then_some(*ticket))
                .collect::<Vec<_>>();
            let chat = social_messages::encode_combat_chat(&CombatChatInfo {
                channel: u32::from(social_messages::CHANNEL_SCENE),
                language: "zh-cn".into(),
                msg_type: 0,
                src_id: 0,
                src_name: "联机大厅".into(),
                msg: format!(
                    "{} 驶入了「{}」传送点",
                    candidate.name, candidate.point.name
                ),
                voice_key: String::new(),
                extra_data: String::new(),
            })
            .map_err(|_| IdentityError::Protocol)?;
            for ticket in recipients {
                if self.game_sessions.contains_key(&ticket) {
                    self.deliver(ticket, vec![chat.clone()])?;
                }
            }

            let key = (candidate.room_id, candidate.player);
            let previous_trigger = self
                .projection_schedule
                .lobby_play
                .entries
                .entry(key)
                .or_default()
                .last_trigger
                .replace(now);
            let mut game = match self
                .game_sessions
                .get_mut(&candidate.ticket)
                .and_then(Option::take)
            {
                Some(game) => game,
                None => {
                    if let Some(state) = self.projection_schedule.lobby_play.entries.get_mut(&key) {
                        state.last_trigger = previous_trigger;
                    }
                    continue;
                }
            };
            // Reuse the native lobby-to-match handoff: Game220 plus the home
            // scene is sent now, and the subsequent Game4 acknowledgement calls
            // the existing start_requested_match() for this mode.
            let result =
                self.game_match_request(&mut game, &candidate.point.match_type.to_be_bytes());
            let scheduled =
                result.is_ok() && game.arena.is_none() && game.lobby_room_return.is_some();
            if let Some(slot) = self.game_sessions.get_mut(&candidate.ticket) {
                *slot = Some(game);
            }
            match result {
                Ok(frames) if scheduled => self.deliver_frames(candidate.ticket, frames)?,
                Ok(_) | Err(_) => {
                    if let Some(state) = self.projection_schedule.lobby_play.entries.get_mut(&key) {
                        state.last_trigger = previous_trigger;
                        state.entered_at = None;
                    }
                    eprintln!(
                        "lobby_play_transition_failed player={} mode={}",
                        candidate.player, candidate.point.match_type
                    );
                }
            }
        }
        Ok(())
    }
}
