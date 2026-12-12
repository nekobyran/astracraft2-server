//! Native room watch seats for capture rooms.
//!
//! The room panel's watch seat is not the same state as dying in a match.
//! Room watchers are registered here, never join a `ModeMatch`, and never
//! receive their own tank creation frame. Their client uses the original
//! `is_spectate=1` panel and switches targets through Game4853/4851.

use std::collections::BTreeMap;

use crate::arena::{ArenaRoom, Participation, RoomId};
use crate::fields::{self, FieldError};
use crate::wire;

pub const ROOM_STATUS_WAIT: u8 = 0;
pub const ROOM_STATUS_GAME: u8 = 1;
pub const ROOM_STATUS_CREATING_SCENE: u8 = 2;

pub const PLAYER_ROOM_STATUS_NONE: u8 = 0;
pub const PLAYER_ROOM_STATUS_READY: u8 = 1;
pub const PLAYER_ROOM_STATUS_GARAGE: u8 = 2;
pub const PLAYER_ROOM_STATUS_GAMING: u8 = 3;

pub const ROOM_SYNC_ON_JOIN: u64 = 0;
pub const ROOM_SYNC_ON_BACK_TO_LOBBY: u64 = 1;
pub const ROOM_SYNC_ON_BACK_ROOM: u64 = 2;
pub const ROOM_SYNC_ON_ENTER_COMBAT_SCENE: u64 = 3;
pub const ROOM_SYNC_ON_UPDATE: u64 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerRoomState {
    pub guid: u64,
    pub ready_status: u8,
    pub seat: u64,
    pub team: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomStateInfo {
    pub room_id: u64,
    pub owner_id: u64,
    pub room_status: u8,
    pub match_type: u64,
    pub scene_grp_id: u64,
    pub max_player_num: u64,
    pub members: Vec<PlayerRoomState>,
    pub watcher_guids: Vec<u64>,
    pub room_settings: Vec<(String, String)>,
    pub ban_type_ids: Vec<u32>,
    pub limit_capacity: u32,
    pub party_id: u64,
}

impl RoomStateInfo {
    pub fn encode(&self) -> Result<Vec<u8>, FieldError> {
        let mut out = Vec::new();
        out.extend(fields::encode_u64(self.room_id));
        out.extend(fields::encode_u64(self.owner_id));
        out.extend(fields::encode_u8(self.room_status));
        out.extend(fields::encode_u64(self.match_type));
        out.extend(fields::encode_u64(self.scene_grp_id));
        out.extend(fields::encode_u64(self.max_player_num));
        out.extend(fields::encode_uleb32(self.members.len()));
        for member in &self.members {
            out.extend(fields::encode_u64(member.guid));
            out.extend(fields::encode_u8(member.ready_status));
            out.extend(fields::encode_u64(member.seat));
            out.extend(fields::encode_u8(member.team));
        }
        out.extend(fields::encode_uleb32(self.watcher_guids.len()));
        for guid in &self.watcher_guids {
            out.extend(fields::encode_u64(*guid));
        }
        out.extend(fields::encode_uleb32(self.room_settings.len()));
        for (key, value) in &self.room_settings {
            out.extend(fields::encode_string(key.as_bytes())?);
            out.extend(fields::encode_string(value.as_bytes())?);
        }
        out.extend(fields::encode_uleb32(self.ban_type_ids.len()));
        for type_id in &self.ban_type_ids {
            out.extend(fields::encode_u32(*type_id));
        }
        out.extend(fields::encode_u32(self.limit_capacity));
        out.extend(fields::encode_u64(self.party_id));
        Ok(out)
    }
}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("spectator message ids are non-zero")
}

pub fn encode_join_room_success(room: &RoomStateInfo) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1430);
    out.extend(room.encode()?);
    Ok(out)
}

/// Game1433 `c_query_room_result {room_inf:room_state_info}`.
pub fn encode_query_room_result(room: &RoomStateInfo) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1433);
    out.extend(room.encode()?);
    Ok(out)
}

/// Game1434 `c_query_room_fail` has no body.
pub fn encode_query_room_fail() -> Vec<u8> {
    message_id(1434)
}

pub fn encode_room_member_status(room: &RoomStateInfo) -> Vec<u8> {
    let mut out = message_id(1432);
    out.extend(fields::encode_u64(room.room_id));
    out.extend(fields::encode_u64(room.owner_id));
    out.extend(fields::encode_uleb32(room.watcher_guids.len()));
    for guid in &room.watcher_guids {
        out.extend(fields::encode_u64(*guid));
    }
    out.extend(fields::encode_uleb32(room.members.len()));
    for member in &room.members {
        out.extend(fields::encode_u64(member.guid));
        out.extend(fields::encode_u8(member.ready_status));
        out.extend(fields::encode_u64(member.seat));
        out.extend(fields::encode_u8(member.team));
    }
    out
}

pub fn encode_sync_room_info(sync_event: u64, room: &RoomStateInfo) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1435);
    out.extend(fields::encode_u64(sync_event));
    out.extend(room.encode()?);
    Ok(out)
}

pub fn encode_change_room_status(status: u8) -> Vec<u8> {
    let mut out = message_id(1436);
    out.extend(fields::encode_u64(u64::from(status)));
    out
}

pub fn encode_room_left() -> Vec<u8> {
    let mut out = message_id(1438);
    out.push(0);
    out
}

pub fn encode_room_operation_failure(message_id_value: u64) -> Vec<u8> {
    let mut out = message_id(1431);
    out.extend(fields::encode_u64(message_id_value));
    out
}

/// Game1461 with the native spectator-panel flag. A room watcher uses
/// `is_spectate=1`; death observation keeps the ordinary `is_spectate=0`
/// branch and is not expanded into a watch seat.
pub fn encode_observe_start(is_spectate: bool, can_revive: bool) -> Vec<u8> {
    let mut out = message_id(1461);
    out.extend([1, u8::from(is_spectate), u8::from(can_revive)]);
    out
}

pub fn encode_observe_list(guids: &[u64]) -> Vec<u8> {
    let mut out = message_id(1466);
    out.extend(fields::encode_uleb32(guids.len()));
    for guid in guids {
        out.extend(fields::encode_u64(*guid));
    }
    out
}

pub fn encode_set_is_spectator(is_spectator: bool) -> Vec<u8> {
    let mut out = message_id(1341);
    out.push(u8::from(is_spectator));
    out
}

pub fn encode_common_spectator_settle(settle_data: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1470);
    out.extend(fields::encode_string(settle_data.as_bytes())?);
    Ok(out)
}

/// Living humans and robots in the same arena, in deterministic order.
pub fn observe_targets(room: &ArenaRoom, observer: u64) -> Vec<(u64, Vec<u8>)> {
    let mut targets: Vec<_> = room
        .members
        .values()
        .filter_map(|member| {
            let guid = member.player.id.get() as u64;
            (guid != 0
                && guid != observer
                && member.entered
                && member.participation == Participation::Combat
                && room
                    .infinite
                    .as_ref()
                    .and_then(|rules| rules.competitor(guid))
                    .is_none_or(|entry| entry.alive))
            .then(|| (guid, member.player.name.as_bytes().to_vec()))
        })
        .collect();
    for guid in room.bots.guids() {
        if guid != 0
            && guid != observer
            && let Some(actor) = room.bots.actor(guid)
            && actor.is_alive()
        {
            targets.push((guid, actor.name().to_vec()));
        }
    }
    targets
}

pub fn next_target(
    targets: &[(u64, Vec<u8>)],
    previous: Option<u64>,
    explicit: Option<u64>,
) -> Option<(u64, Vec<u8>)> {
    if let Some(explicit) = explicit {
        return targets.iter().find(|entry| entry.0 == explicit).cloned();
    }
    let index = previous
        .and_then(|guid| targets.iter().position(|entry| entry.0 == guid))
        .map_or(0, |index| (index + 1) % targets.len().max(1));
    targets.get(index).cloned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpectatorEntry {
    pub room_id: RoomId,
    pub target: u64,
}

#[derive(Default)]
pub struct SpectatorRegistry {
    entries: BTreeMap<[u8; 32], SpectatorEntry>,
}

impl SpectatorRegistry {
    pub fn insert(&mut self, ticket: [u8; 32], room_id: RoomId, target: u64) {
        self.entries
            .insert(ticket, SpectatorEntry { room_id, target });
    }

    pub fn remove(&mut self, ticket: &[u8; 32]) -> Option<SpectatorEntry> {
        self.entries.remove(ticket)
    }

    pub fn get(&self, ticket: &[u8; 32]) -> Option<SpectatorEntry> {
        self.entries.get(ticket).copied()
    }

    pub fn contains(&self, ticket: &[u8; 32]) -> bool {
        self.entries.contains_key(ticket)
    }

    pub fn set_target(&mut self, ticket: &[u8; 32], target: u64) {
        if let Some(entry) = self.entries.get_mut(ticket) {
            entry.target = target;
        }
    }

    pub fn tickets_for_room(&self, room_id: RoomId) -> Vec<[u8; 32]> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.room_id == room_id)
            .map(|(ticket, _)| *ticket)
            .collect()
    }
}


