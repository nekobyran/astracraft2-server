//! Native social, chat and voice-control message bodies.
//!
//! Field order comes from the recovered NXS IDL exported in
//! `ReferenceData/social-voice-20261101/README.md`. No audio payload is encoded
//! here: the original voice engine handles media outside these game messages.

use std::fmt;

use serde::Serialize;

use crate::fields::{self, FieldError};
use crate::wire;

pub const S_RELATION_ADD: u16 = 1601;
pub const S_RELATION_DEL: u16 = 1602;
pub const S_RELATION_BE_ADDED_AGREE: u16 = 1603;
pub const S_RELATION_BE_ADDED_IGNORE: u16 = 1604;
pub const S_RELATION_SEARCH: u16 = 1600;
pub const S_RELATION_GET_STATES: u16 = 1608;
pub const S_RELATION_CHAT: u16 = 1610;
pub const S_RELATION_CHAT_RECV_SUCC: u16 = 1618;
pub const S_PLAYER_CHAT: u16 = 1801;
pub const S_PLAYER_CHAT_ROOM_INVITE: u16 = 1807;
pub const S_CCMINI_JOIN_STREAM: u16 = 1802;
pub const S_PLAYER_CHAT_BLOCK: u16 = 1805;
pub const S_PLAYER_CHAT_BLOCK_CANCEL: u16 = 1806;
pub const S_SYNC_CCMINI_VOICE_TYPE: u16 = 1808;
pub const S_PLAYER_COMBAT_CHAT: u16 = 5661;
pub const S_PLAYER_COMBAT_CHAT_BLOCK: u16 = 5662;
pub const S_PLAYER_COMBAT_CHAT_BLOCK_CANCEL: u16 = 5663;

pub const C_RELATION_SYNC_MAIN_INFO: u16 = 600;
pub const C_RELATION_SYNC_ADD_LIST: u16 = 601;
pub const C_RELATION_SYNC_BE_ADDED_LIST: u16 = 602;
pub const C_RELATION_ADD: u16 = 603;
pub const C_RELATION_DEL: u16 = 604;
pub const C_RELATION_BE_ADDED: u16 = 605;
pub const C_RELATION_BE_ADDED_DEL: u16 = 606;
pub const C_RELATION_SEARCH_RESULT: u16 = 607;
pub const C_RELATION_PLAYER_DETAIL: u16 = 608;
pub const C_RELATION_SYNC_STATE: u16 = 612;
pub const C_RELATION_PLAYER_STATE_CHANGE: u16 = 613;
pub const C_RELATION_CHAT: u16 = 614;
pub const C_RELATION_CHAT_RECV: u16 = 615;
/// `c_player_data { json_data:string }`, IDL `save:false`. The private server
/// uses it for out-of-band client state with reserved keys; requirement 22
/// carries the group directory in `__groups__` and the original relation code
/// never sees that key (the client patch pops it first).
pub const C_PLAYER_DATA: u16 = 1502;
pub const C_PLAYER_CHAT: u16 = 750;
pub const C_PLAYER_CHAT_ROOM_INVITE: u16 = 758;
pub const C_CCMINI_ADD_STREAM: u16 = 751;
pub const C_CCMINI_REMOVE_STREAM: u16 = 752;
pub const C_CCMINI_ADD_MEMBERS: u16 = 753;
pub const C_CCMINI_REMOVE_MEMBER: u16 = 754;
pub const C_CCMINI_JOIN_STREAM: u16 = 755;
pub const C_CHAT_DEL: u16 = 756;
pub const C_PLAYER_CHAT_SYNC: u16 = 757;
pub const C_SYNC_CCMINI_VOICE_TYPE: u16 = 759;
pub const C_PLAYER_COMBAT_CHAT: u16 = 3621;
pub const C_SYNC_COMBAT_CHAT_BLOCK_PLAYERS: u16 = 3622;
pub const C_SYNC_COMBAT_CHAT_STATUS: u16 = 3623;
pub const C_SYNC_ROOM_TEAM_CCMINI_VOICE_TYPE: u16 = 3631;
pub const C_SYNC_CHAT_COOLING_END: u16 = 3645;
pub const C_CHILD_SYNC: u16 = 1950;

pub const CHANNEL_CURRENT: u8 = 0;
pub const CHANNEL_FRIEND: u8 = 1;
pub const CHANNEL_TEAM: u8 = 2;
pub const CHANNEL_INVITATION: u8 = 3;
pub const CHANNEL_ROOM: u8 = 4;
pub const CHANNEL_SCENE: u8 = 5;
pub const CHANNEL_SCENE_TEAM: u8 = 6;

pub const CHAT_TYPE_COMMON: u32 = 0;
pub const CHAT_TYPE_WEEKEND_BOX: u32 = 5;
pub const RELATION_CODE_FRIEND: u8 = 1;
pub const MAX_CHAT_LEN: usize = 60;
pub const CURRENT_CHAT_CD_SECONDS: u64 = 10;

pub const PLAYER_STATE_OFFLINE: u32 = 0;
pub const PLAYER_STATE_ONLINE: u32 = 1;

pub const VOICE_TYPE_MUTE: u8 = 0;
pub const VOICE_TYPE_ALL: u8 = 1;
pub const VOICE_TYPE_TEAM: u8 = 2;
pub const VOICE_TYPE_SCOPE: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatInfo {
    pub channel: u32,
    pub language: String,
    pub msg_type: u32,
    pub src_id: u64,
    pub src_name: String,
    pub src_head_type: u32,
    pub src_head_frame: u32,
    pub src_chat_frame: u32,
    pub src_title: u32,
    pub msg: String,
    pub voice_key: String,
    pub extra_data: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CombatChatInfo {
    pub channel: u32,
    pub language: String,
    pub msg_type: u32,
    pub src_id: u64,
    pub src_name: String,
    pub msg: String,
    pub voice_key: String,
    pub extra_data: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationChatMsg {
    pub msg_type: u32,
    pub msg: String,
    pub voice_key: String,
    pub extra_data: String,
    pub int_time: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RelationView {
    pub guid: u64,
    pub name: String,
    pub type_id: u32,
    pub head_type_id: u32,
    pub head_frame: u32,
    pub state: u32,
    pub degree: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatSubmission {
    pub channel: u8,
    pub language: String,
    pub msg_type: u32,
    pub msg: String,
    pub voice_key: String,
    pub block_type: u32,
    pub extra_msg: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationChatSubmission {
    pub tgt_guid: u64,
    pub msg_type: u32,
    pub msg: String,
    pub voice_key: String,
    pub block_type: u32,
    pub extra_msg: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageDecodeError;

impl fmt::Display for MessageDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("malformed social message")
    }
}

impl std::error::Error for MessageDecodeError {}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message ID")
}

fn string(out: &mut Vec<u8>, value: &str) -> Result<(), FieldError> {
    out.extend(fields::encode_string(value.as_bytes())?);
    Ok(())
}

fn count(out: &mut Vec<u8>, length: usize) {
    out.extend(fields::encode_uleb32(length));
}

fn relation_json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("fixed relation view serializes")
}

fn chat_info_fields(out: &mut Vec<u8>, info: &ChatInfo) -> Result<(), FieldError> {
    out.extend(fields::encode_u32(info.channel));
    string(out, &info.language)?;
    out.extend(fields::encode_u32(info.msg_type));
    out.extend(fields::encode_u64(info.src_id));
    string(out, &info.src_name)?;
    out.extend(fields::encode_u32(info.src_head_type));
    out.extend(fields::encode_u32(info.src_head_frame));
    out.extend(fields::encode_u32(info.src_chat_frame));
    out.extend(fields::encode_u32(info.src_title));
    string(out, &info.msg)?;
    string(out, &info.voice_key)?;
    string(out, &info.extra_data)?;
    Ok(())
}

pub fn encode_player_chat(info: &ChatInfo) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_PLAYER_CHAT);
    chat_info_fields(&mut out, info)?;
    Ok(out)
}

/// `c_player_chat_room_invite { msg:chat_info, room_id, match_type }`: the
/// lobby bulletin entry that carries a usable room invitation.
pub fn encode_player_chat_room_invite(
    info: &ChatInfo,
    room_id: u64,
    match_type: u32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_PLAYER_CHAT_ROOM_INVITE);
    chat_info_fields(&mut out, info)?;
    out.extend(fields::encode_u64(room_id));
    out.extend(fields::encode_u32(match_type));
    Ok(out)
}

pub fn encode_combat_chat(info: &CombatChatInfo) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_PLAYER_COMBAT_CHAT);
    out.extend(fields::encode_u32(info.channel));
    string(&mut out, &info.language)?;
    out.extend(fields::encode_u32(info.msg_type));
    out.extend(fields::encode_u64(info.src_id));
    string(&mut out, &info.src_name)?;
    string(&mut out, &info.msg)?;
    string(&mut out, &info.voice_key)?;
    string(&mut out, &info.extra_data)?;
    Ok(out)
}

fn relation_chat_msg(out: &mut Vec<u8>, message: &RelationChatMsg) -> Result<(), FieldError> {
    out.extend(fields::encode_u32(message.msg_type));
    string(out, &message.msg)?;
    string(out, &message.voice_key)?;
    string(out, &message.extra_data)?;
    out.extend(fields::encode_u64(message.int_time));
    Ok(())
}

pub fn encode_relation_chat(
    tgt_guid: u64,
    message: &RelationChatMsg,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_CHAT);
    out.extend(fields::encode_u64(tgt_guid));
    relation_chat_msg(&mut out, message)?;
    Ok(out)
}

pub fn encode_relation_chat_recv(
    src_guid: u64,
    message: &RelationChatMsg,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_CHAT_RECV);
    out.extend(fields::encode_u64(src_guid));
    relation_chat_msg(&mut out, message)?;
    Ok(out)
}

pub fn encode_relation_sync_main_info(
    name: &str,
    head_type_id: u32,
    head_frame: u32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_SYNC_MAIN_INFO);
    string(&mut out, name)?;
    out.extend(fields::encode_u32(head_type_id));
    out.extend(fields::encode_u32(head_frame));
    Ok(out)
}

pub fn encode_relation_sync_add_list(relations: &[RelationView]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_SYNC_ADD_LIST);
    string(
        &mut out,
        &String::from_utf8_lossy(&relation_json(&relations)),
    )?;
    Ok(out)
}

pub fn encode_relation_sync_be_added_list(
    relations: &[RelationView],
    has_new: u8,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_SYNC_BE_ADDED_LIST);
    string(
        &mut out,
        &String::from_utf8_lossy(&relation_json(&relations)),
    )?;
    out.push(has_new);
    Ok(out)
}

pub fn encode_relation_add(relation: &RelationView) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_ADD);
    string(&mut out, &String::from_utf8_lossy(&relation_json(relation)))?;
    Ok(out)
}

pub fn encode_relation_del(guid: u64) -> Vec<u8> {
    let mut out = message_id(C_RELATION_DEL);
    out.extend(fields::encode_u64(guid));
    out
}

pub fn encode_relation_be_added(
    relation: &RelationView,
    has_new: u8,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_BE_ADDED);
    string(&mut out, &String::from_utf8_lossy(&relation_json(relation)))?;
    out.push(has_new);
    Ok(out)
}

pub fn encode_relation_be_added_del(guid: u64) -> Vec<u8> {
    let mut out = message_id(C_RELATION_BE_ADDED_DEL);
    out.extend(fields::encode_u64(guid));
    out
}

pub fn encode_relation_search_result(relation: &RelationView) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_SEARCH_RESULT);
    string(&mut out, &String::from_utf8_lossy(&relation_json(relation)))?;
    Ok(out)
}

pub fn encode_relation_player_detail(json: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_RELATION_PLAYER_DETAIL);
    string(&mut out, json)?;
    Ok(out)
}

pub fn encode_player_data(json: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_PLAYER_DATA);
    string(&mut out, json)?;
    Ok(out)
}

pub fn encode_relation_sync_state(guids: &[u64], states: &[u32]) -> Vec<u8> {
    let mut out = message_id(C_RELATION_SYNC_STATE);
    count(&mut out, guids.len());
    for guid in guids {
        out.extend(fields::encode_u64(*guid));
    }
    count(&mut out, states.len());
    for state in states {
        out.extend(fields::encode_u32(*state));
    }
    out
}

pub fn encode_relation_player_state_change(guid: u64, state: u32) -> Vec<u8> {
    let mut out = message_id(C_RELATION_PLAYER_STATE_CHANGE);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u32(state));
    out
}

pub fn encode_player_chat_sync(blocked: &[u64]) -> Vec<u8> {
    let mut out = message_id(C_PLAYER_CHAT_SYNC);
    count(&mut out, blocked.len());
    for guid in blocked {
        out.extend(fields::encode_u64(*guid));
    }
    out
}

pub fn encode_combat_chat_block_players(blocked: &[u64]) -> Vec<u8> {
    let mut out = message_id(C_SYNC_COMBAT_CHAT_BLOCK_PLAYERS);
    count(&mut out, blocked.len());
    for guid in blocked {
        out.extend(fields::encode_u64(*guid));
    }
    out
}

pub fn encode_combat_chat_status(is_ban: bool) -> Vec<u8> {
    let mut out = message_id(C_SYNC_COMBAT_CHAT_STATUS);
    out.push(u8::from(is_ban));
    out
}

pub fn encode_chat_del(src_guid: u64) -> Vec<u8> {
    let mut out = message_id(C_CHAT_DEL);
    out.extend(fields::encode_u64(src_guid));
    out
}

pub fn encode_chat_cooling_end(cool_end: u32) -> Vec<u8> {
    let mut out = message_id(C_SYNC_CHAT_COOLING_END);
    out.extend(fields::encode_u32(cool_end));
    out
}

pub fn encode_child_sync(set_type: u8, set_value: u8, forget_time: u32) -> Vec<u8> {
    let mut out = message_id(C_CHILD_SYNC);
    out.extend([1, set_type, 1, set_value]);
    out.extend(fields::encode_u32(forget_time));
    out
}

pub fn encode_ccmini_add_stream(
    stream_id: &str,
    stream_type: u8,
    mode: u8,
    perm: u8,
    vad: u8,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_CCMINI_ADD_STREAM);
    string(&mut out, stream_id)?;
    out.push(stream_type);
    out.push(mode);
    out.push(perm);
    out.push(vad);
    Ok(out)
}

pub fn encode_ccmini_remove_stream(stream_id: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_CCMINI_REMOVE_STREAM);
    string(&mut out, stream_id)?;
    Ok(out)
}

pub fn encode_ccmini_add_members(
    stream_id: &str,
    player_guids: &[u64],
    eids: &[i32],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_CCMINI_ADD_MEMBERS);
    string(&mut out, stream_id)?;
    count(&mut out, player_guids.len());
    for guid in player_guids {
        out.extend(fields::encode_u64(*guid));
    }
    count(&mut out, eids.len());
    for eid in eids {
        out.extend(fields::encode_i32(*eid));
    }
    Ok(out)
}

pub fn encode_ccmini_remove_member(
    stream_id: &str,
    player_guid: u64,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_CCMINI_REMOVE_MEMBER);
    string(&mut out, stream_id)?;
    out.extend(fields::encode_u64(player_guid));
    Ok(out)
}

pub fn encode_ccmini_join_stream(stream_id: &str, join_js: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(C_CCMINI_JOIN_STREAM);
    string(&mut out, stream_id)?;
    string(&mut out, join_js)?;
    Ok(out)
}

pub fn encode_sync_ccmini_voice_type(player_guid: u64, voice_type: u8) -> Vec<u8> {
    let mut out = message_id(C_SYNC_CCMINI_VOICE_TYPE);
    out.extend(fields::encode_u64(player_guid));
    out.push(voice_type);
    out
}

pub fn encode_sync_room_team_ccmini_voice_type(
    player_guids: &[u64],
    voice_types: &[u8],
) -> Vec<u8> {
    let mut out = message_id(C_SYNC_ROOM_TEAM_CCMINI_VOICE_TYPE);
    count(&mut out, player_guids.len());
    for guid in player_guids {
        out.extend(fields::encode_u64(*guid));
    }
    count(&mut out, voice_types.len());
    out.extend_from_slice(voice_types);
    out
}

struct Reader<'a> {
    input: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input }
    }

    fn u8(&mut self) -> Result<u8, MessageDecodeError> {
        let (value, used) = fields::read_u8(self.input).ok_or(MessageDecodeError)?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn u32(&mut self) -> Result<u32, MessageDecodeError> {
        let (value, used) = fields::read_u32(self.input).ok_or(MessageDecodeError)?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn u64(&mut self) -> Result<u64, MessageDecodeError> {
        let (value, used) = fields::read_u64(self.input).ok_or(MessageDecodeError)?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn string(&mut self) -> Result<String, MessageDecodeError> {
        let (value, used) = fields::read_string(self.input).ok_or(MessageDecodeError)?;
        self.input = &self.input[used..];
        String::from_utf8(value).map_err(|_| MessageDecodeError)
    }

    fn count(&mut self, element_size: usize) -> Result<usize, MessageDecodeError> {
        let (length, used) = fields::decode_uleb32(self.input).ok_or(MessageDecodeError)?;
        self.input = &self.input[used..];
        if length > self.input.len() / element_size {
            return Err(MessageDecodeError);
        }
        Ok(length)
    }

    fn finish(&self) -> Result<(), MessageDecodeError> {
        if self.input.is_empty() {
            Ok(())
        } else {
            Err(MessageDecodeError)
        }
    }
}

pub fn decode_chat_submission(payload: &[u8]) -> Result<ChatSubmission, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let submission = ChatSubmission {
        channel: r.u8()?,
        language: r.string()?,
        msg_type: r.u32()?,
        msg: r.string()?,
        voice_key: r.string()?,
        block_type: r.u32()?,
        extra_msg: r.string()?,
    };
    r.finish()?;
    Ok(submission)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomInviteChat {
    pub channel: u8,
    pub language: String,
    pub msg_type: u32,
    pub room_id: u64,
    pub match_type: u32,
    pub cur_player_count: u32,
    pub max_player_count: u32,
    pub msg: String,
    pub block_type: u32,
    pub extra_msg: String,
}

pub fn decode_room_invite_chat(payload: &[u8]) -> Result<RoomInviteChat, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let request = RoomInviteChat {
        channel: r.u8()?,
        language: r.string()?,
        msg_type: r.u32()?,
        room_id: r.u64()?,
        match_type: r.u32()?,
        cur_player_count: r.u32()?,
        max_player_count: r.u32()?,
        msg: r.string()?,
        block_type: r.u32()?,
        extra_msg: r.string()?,
    };
    r.finish()?;
    Ok(request)
}

pub fn decode_relation_chat(payload: &[u8]) -> Result<RelationChatSubmission, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let submission = RelationChatSubmission {
        tgt_guid: r.u64()?,
        msg_type: r.u32()?,
        msg: r.string()?,
        voice_key: r.string()?,
        block_type: r.u32()?,
        extra_msg: r.string()?,
    };
    r.finish()?;
    Ok(submission)
}

pub fn decode_guid_code(payload: &[u8]) -> Result<(u64, u8), MessageDecodeError> {
    let mut r = Reader::new(payload);
    let value = (r.u64()?, r.u8()?);
    r.finish()?;
    Ok(value)
}

pub fn decode_relation_search(payload: &[u8]) -> Result<String, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let value = r.string()?;
    r.finish()?;
    Ok(value)
}

pub fn decode_guid(payload: &[u8]) -> Result<u64, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let value = r.u64()?;
    r.finish()?;
    Ok(value)
}

pub fn decode_guid_array(payload: &[u8]) -> Result<Vec<u64>, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let length = r.count(8)?;
    let mut values = Vec::with_capacity(length);
    for _ in 0..length {
        values.push(r.u64()?);
    }
    r.finish()?;
    Ok(values)
}

pub fn decode_relation_chat_ack(payload: &[u8]) -> Result<(u64, u32), MessageDecodeError> {
    let mut r = Reader::new(payload);
    let value = (r.u64()?, r.u32()?);
    r.finish()?;
    Ok(value)
}

pub fn decode_voice_type(payload: &[u8]) -> Result<u8, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let value = r.u8()?;
    r.finish()?;
    Ok(value)
}

pub fn decode_stream_id(payload: &[u8]) -> Result<String, MessageDecodeError> {
    let mut r = Reader::new(payload);
    let value = r.string()?;
    r.finish()?;
    Ok(value)
}


