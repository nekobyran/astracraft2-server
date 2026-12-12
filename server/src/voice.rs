//! Original CCmini voice-room control plane.
//!
//! This module owns membership, mute/scope state and control-message fan-out.
//! It does not synthesize audio. A real media session requires the opaque
//! `join_js` expected by the native `ccmini` engine; without that provider the
//! room still works as a control plane but media login is explicitly absent.

use std::collections::BTreeMap;
use std::fmt;

use crate::social::Outbound;
use crate::social_messages::{self as messages, VOICE_TYPE_ALL, VOICE_TYPE_MUTE, VOICE_TYPE_SCOPE};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceMember {
    pub guid: u64,
    pub eid: i32,
    pub voice_type: u8,
    pub mic_enabled: bool,
}

impl VoiceMember {
    pub fn new(guid: u64, eid: i32) -> Self {
        Self {
            guid,
            eid,
            voice_type: VOICE_TYPE_ALL,
            mic_enabled: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceRoomConfig {
    pub stream_id: String,
    pub stream_type: u8,
    pub mode: u8,
    pub perm: u8,
    pub vad: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinOutcome {
    pub outbound: Vec<Outbound>,
    /// False when no vendor `join_js` was supplied. The control messages are
    /// still valid; real audio login remains pending.
    pub media_login_issued: bool,
}

struct VoiceRoom {
    config: VoiceRoomConfig,
    members: BTreeMap<u64, VoiceMember>,
}

#[derive(Default)]
pub struct VoiceHub {
    rooms: BTreeMap<u64, VoiceRoom>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceError {
    NotInRoom,
    RoomExists,
    InvalidVoiceType,
    InvalidStream,
}

impl fmt::Display for VoiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotInRoom => "player is not in this voice room",
            Self::RoomExists => "voice room already exists",
            Self::InvalidVoiceType => "voice type is outside the recovered 0..=3 range",
            Self::InvalidStream => "voice stream id is malformed",
        })
    }
}

impl std::error::Error for VoiceError {}

impl VoiceHub {
    pub(crate) fn move_room(&mut self, old_id: u64, new_id: u64) {
        if let Some(room) = self.rooms.remove(&old_id) {
            assert!(self.rooms.insert(new_id, room).is_none(), "successor room id already used");
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_room(&mut self, room_id: u64, config: VoiceRoomConfig) -> Result<(), VoiceError> {
        if config.stream_id.is_empty() || config.stream_id.chars().any(char::is_control) {
            return Err(VoiceError::InvalidStream);
        }
        if self.rooms.contains_key(&room_id) {
            return Err(VoiceError::RoomExists);
        }
        self.rooms.insert(
            room_id,
            VoiceRoom {
                config,
                members: BTreeMap::new(),
            },
        );
        Ok(())
    }

    pub fn members(&self, room_id: u64) -> Vec<VoiceMember> {
        self.rooms
            .get(&room_id)
            .map(|room| room.members.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn join(
        &mut self,
        room_id: u64,
        member: VoiceMember,
        join_js: Option<&str>,
    ) -> Result<JoinOutcome, VoiceError> {
        let room = self.rooms.get_mut(&room_id).ok_or(VoiceError::NotInRoom)?;
        let member_guid = member.guid;
        room.members.insert(member.guid, member);
        let guids: Vec<_> = room.members.keys().copied().collect();
        let eids: Vec<_> = room.members.values().map(|value| value.eid).collect();
        let voice_types: Vec<_> = room
            .members
            .values()
            .map(|value| value.voice_type)
            .collect();
        let body = messages::encode_ccmini_add_stream(
            &room.config.stream_id,
            room.config.stream_type,
            room.config.mode,
            room.config.perm,
            room.config.vad,
        )
        .map_err(|_| VoiceError::InvalidStream)?;
        let members = messages::encode_ccmini_add_members(&room.config.stream_id, &guids, &eids)
            .map_err(|_| VoiceError::InvalidStream)?;
        let state = messages::encode_sync_room_team_ccmini_voice_type(&guids, &voice_types);
        let mut outbound = vec![Outbound::new(member_guid, body)];
        for recipient in &guids {
            outbound.push(Outbound::new(*recipient, members.clone()));
            outbound.push(Outbound::new(*recipient, state.clone()));
        }

        let media_login_issued = if let Some(join_js) = join_js {
            outbound.push(Outbound::new(
                member_guid,
                messages::encode_ccmini_join_stream(&room.config.stream_id, join_js)
                    .map_err(|_| VoiceError::InvalidStream)?,
            ));
            true
        } else {
            false
        };
        Ok(JoinOutcome {
            outbound,
            media_login_issued,
        })
    }

    pub fn leave(&mut self, room_id: u64, guid: u64) -> Result<Vec<Outbound>, VoiceError> {
        let room = self.rooms.get_mut(&room_id).ok_or(VoiceError::NotInRoom)?;
        room.members.remove(&guid).ok_or(VoiceError::NotInRoom)?;
        let mut outbound = vec![Outbound::new(
            guid,
            messages::encode_ccmini_remove_stream(&room.config.stream_id)
                .map_err(|_| VoiceError::InvalidStream)?,
        )];
        let body = messages::encode_ccmini_remove_member(&room.config.stream_id, guid)
            .map_err(|_| VoiceError::InvalidStream)?;
        for recipient in room.members.keys() {
            outbound.push(Outbound::new(*recipient, body.clone()));
        }
        if room.members.is_empty() {
            self.rooms.remove(&room_id);
        }
        Ok(outbound)
    }

    /// Applies the recovered `voice_type` scope (0 mute, 1 all, 2 team, 3
    /// scoped listeners). The server only validates and fans out the value.
    pub fn set_voice_type(
        &mut self,
        room_id: u64,
        guid: u64,
        voice_type: u8,
    ) -> Result<Vec<Outbound>, VoiceError> {
        if voice_type > VOICE_TYPE_SCOPE {
            return Err(VoiceError::InvalidVoiceType);
        }
        let room = self.rooms.get_mut(&room_id).ok_or(VoiceError::NotInRoom)?;
        let member = room.members.get_mut(&guid).ok_or(VoiceError::NotInRoom)?;
        member.voice_type = voice_type;
        let body = messages::encode_sync_ccmini_voice_type(guid, voice_type);
        Ok(room
            .members
            .keys()
            .map(|recipient| Outbound::new(*recipient, body.clone()))
            .collect())
    }

    /// Local capture state is tracked separately from the native engine. The
    /// recovered IDL has no matching server control message for this change.
    pub fn set_mic(&mut self, room_id: u64, guid: u64, enabled: bool) -> Result<(), VoiceError> {
        let room = self.rooms.get_mut(&room_id).ok_or(VoiceError::NotInRoom)?;
        let member = room.members.get_mut(&guid).ok_or(VoiceError::NotInRoom)?;
        member.mic_enabled = enabled;
        Ok(())
    }

    pub fn is_muted(&self, room_id: u64, guid: u64) -> bool {
        self.rooms
            .get(&room_id)
            .and_then(|room| room.members.get(&guid))
            .is_some_and(|member| member.voice_type == VOICE_TYPE_MUTE)
    }

    pub fn handle_client_join(
        &mut self,
        room_id: u64,
        guid: u64,
        payload: &[u8],
        join_js: Option<&str>,
    ) -> Result<Option<JoinOutcome>, VoiceError> {
        let stream_id =
            messages::decode_stream_id(payload).map_err(|_| VoiceError::InvalidStream)?;
        if self
            .rooms
            .get(&room_id)
            .is_none_or(|room| room.config.stream_id != stream_id)
        {
            return Ok(None);
        }
        let eid = self
            .rooms
            .get(&room_id)
            .and_then(|room| room.members.get(&guid))
            .map(|member| member.eid)
            .unwrap_or(0);
        self.join(room_id, VoiceMember::new(guid, eid), join_js)
            .map(Some)
    }
}


