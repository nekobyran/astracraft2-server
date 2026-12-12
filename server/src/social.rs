//! Persistent friends, private chat, lobby chat and presence.
//!
//! This module is deliberately independent of `identity.rs`: it returns
//! addressed native bodies and never touches a `GameSession`, arena or client
//! file. The host wires each returned body through its existing saved-frame
//! sequencing and outbox.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use crate::group_chat;
use crate::live_snapshot::{ChatEvent, MuteRegistry};
use crate::penalty_gate::{MuteScope, PenaltyGate};
use crate::social_messages::{
    self as messages, CHANNEL_CURRENT, CHANNEL_ROOM, CHAT_TYPE_WEEKEND_BOX,
    CURRENT_CHAT_CD_SECONDS, MAX_CHAT_LEN, PLAYER_STATE_OFFLINE, PLAYER_STATE_ONLINE,
    RELATION_CODE_FRIEND, RelationChatMsg, RelationView,
};

pub const MAX_VOICE_KEY_CHARS: usize = 128;
/// How many unread group messages one login/reconnect may replay per group.
const GROUP_INBOX_LIMIT: i64 = 50;

const BLOCK_KEYWORDS: &[&str] = &[
    "#30", "#38", "#901", "#902", "#903", "#904", "#905", "#906", "#907",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocialProfile {
    pub guid: u64,
    pub name: String,
    pub head_type_id: u32,
    pub head_frame: u32,
    pub type_id: u32,
}

impl SocialProfile {
    pub fn new(
        guid: u64,
        name: impl Into<String>,
        head_type_id: u32,
        head_frame: u32,
        type_id: u32,
    ) -> Self {
        Self {
            guid,
            name: name.into(),
            head_type_id,
            head_frame,
            type_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredMessage {
    pub id: i64,
    pub sender: u64,
    pub recipient: u64,
    pub message: RelationChatMsg,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outbound {
    pub to: u64,
    pub body: Vec<u8>,
}

impl Outbound {
    pub(crate) fn new(to: u64, body: Vec<u8>) -> Self {
        Self { to, body }
    }
}

#[derive(Debug)]
pub enum SocialError {
    Storage(rusqlite::Error),
    Malformed,
    EmptyMessage,
    MessageTooLong,
    InvalidContent,
    SelfRelation,
    UnknownPlayer,
    NotFriend,
    /// The group id carried by `tgt_guid` has no `chat_groups` row.
    UnknownGroup,
    /// Sender is not a member of the addressed group.
    NotGroupMember,
    /// Owner/admin-only group action attempted by a plain member.
    GroupPermission,
    /// The target is already in the group.
    AlreadyMember,
    /// Requirement 22: a group may only pull players that are online.
    TargetOffline,
    /// The group owner cannot leave the group it owns.
    OwnerLocked,
    /// A room-channel chat was submitted without lobby room membership.
    NotInLobbyRoom,
    /// Remaining mute seconds (`0` for a permanent mute).
    Muted(u32),
}

impl fmt::Display for SocialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Storage(_) => "social storage error",
            Self::Malformed => "malformed social message",
            Self::EmptyMessage => "message has neither text nor a voice key",
            Self::MessageTooLong => "message exceeds the original 60-character limit",
            Self::InvalidContent => "message contains unsupported control data",
            Self::SelfRelation => "a player cannot befriend or message itself",
            Self::UnknownPlayer => "social target is not a known local player",
            Self::NotFriend => "direct chat requires an existing friendship",
            Self::UnknownGroup => "group chat target is not an existing group",
            Self::NotGroupMember => "only group members may use this group chat",
            Self::GroupPermission => "group role does not allow this action",
            Self::AlreadyMember => "player is already a member of this group",
            Self::TargetOffline => "player is not online",
            Self::OwnerLocked => "the group owner cannot leave the group",
            Self::NotInLobbyRoom => "player is not a member of a lobby room",
            Self::Muted(_) => "player is muted in this chat scope",
        })
    }
}

impl std::error::Error for SocialError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for SocialError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

/// Separate tables in the same private-server SQLite database.
pub struct SocialStore {
    connection: Connection,
}

impl SocialStore {
    pub fn open(path: &Path) -> Result<Self, SocialError> {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::clear();
        let connection = Connection::open(path).map_err(|error| {
            crate::sqlite_diagnostics::report_storage_error("social open", error)
        })?;
        connection
            .busy_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| {
                crate::sqlite_diagnostics::report_storage_error("social timeout", error)
            })?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS social_profiles (
                 player_id    INTEGER PRIMARY KEY,
                 name         TEXT NOT NULL,
                 head_type_id INTEGER NOT NULL,
                 head_frame   INTEGER NOT NULL,
                 type_id      INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS social_friends (
                 player_id INTEGER NOT NULL,
                 friend_id INTEGER NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (player_id, friend_id),
                 CHECK (player_id <> friend_id)
             );
             CREATE TABLE IF NOT EXISTS social_requests (
                 from_id INTEGER NOT NULL,
                 to_id   INTEGER NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (from_id, to_id),
                 CHECK (from_id <> to_id)
             );
             CREATE TABLE IF NOT EXISTS social_messages (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 sender INTEGER NOT NULL,
                 recipient INTEGER NOT NULL,
                 msg_type INTEGER NOT NULL,
                 msg TEXT NOT NULL,
                 voice_key TEXT NOT NULL,
                 extra_data TEXT NOT NULL,
                 int_time INTEGER NOT NULL,
                 delivered_at INTEGER,
                 read_at INTEGER
             );
             CREATE INDEX IF NOT EXISTS social_messages_offline
                 ON social_messages (recipient, delivered_at, id);
             CREATE TABLE IF NOT EXISTS social_blocks (
                 owner_id INTEGER NOT NULL,
                 blocked_id INTEGER NOT NULL,
                 PRIMARY KEY (owner_id, blocked_id),
                 CHECK (owner_id <> blocked_id)
             );",
            )
            .map_err(|error| {
                crate::sqlite_diagnostics::report_storage_error("social schema", error)
            })?;
        // Requirement 22: the same connection also reads the administration
        // group tables so a backend-created group is immediately visible to
        // the game client and in-game messages land in the backend view.
        crate::group_chat::ensure_group_schema(&connection).map_err(|error| {
            crate::sqlite_diagnostics::report_storage_error("social group schema", error)
        })?;
        Ok(Self { connection })
    }

    /// Read-only view for the group-table queries, which share this file.
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    fn lobby_member_room(&self, player: u64) -> Result<Option<u64>, SocialError> {
        let player = i64::try_from(player).map_err(|_| SocialError::Malformed)?;
        self.connection
            .query_row(
                "SELECT room_id FROM lobby_room_members WHERE player_id = ?1",
                params![player],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(|room_id| u64::try_from(room_id).map_err(|_| SocialError::Malformed))
            .transpose()
    }

    fn lobby_room_members(&self, room_id: u64) -> Result<Vec<u64>, SocialError> {
        let room_id = i64::try_from(room_id).map_err(|_| SocialError::Malformed)?;
        let mut statement = self.connection.prepare(
            "SELECT player_id FROM lobby_room_members
                 WHERE room_id = ?1 ORDER BY player_id",
        )?;
        let rows = statement.query_map(params![room_id], |row| row.get::<_, i64>(0))?;
        let mut members = Vec::new();
        for row in rows {
            let player = row?;
            if let Ok(player) = u64::try_from(player) {
                members.push(player);
            }
        }
        Ok(members)
    }

    pub fn upsert_profile(&mut self, profile: &SocialProfile) -> Result<(), SocialError> {
        self.connection.execute(
            "INSERT INTO social_profiles
                 (player_id, name, head_type_id, head_frame, type_id)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (player_id) DO UPDATE SET
                 name = excluded.name,
                 head_type_id = excluded.head_type_id,
                 head_frame = excluded.head_frame,
                 type_id = excluded.type_id",
            params![
                profile.guid as i64,
                profile.name,
                profile.head_type_id,
                profile.head_frame,
                profile.type_id
            ],
        )?;
        Ok(())
    }

    pub fn profile(&self, guid: u64) -> Result<Option<SocialProfile>, SocialError> {
        self.connection
            .query_row(
                "SELECT name, head_type_id, head_frame, type_id
                   FROM social_profiles WHERE player_id = ?1",
                [guid as i64],
                |row| {
                    Ok(SocialProfile {
                        guid,
                        name: row.get(0)?,
                        head_type_id: row.get(1)?,
                        head_frame: row.get(2)?,
                        type_id: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(SocialError::Storage)
    }

    pub fn find_profile(&self, name_or_id: &str) -> Result<Option<SocialProfile>, SocialError> {
        let lookup = name_or_id.trim();
        if lookup.is_empty() {
            return Ok(None);
        }
        if let Ok(guid) = lookup.parse::<u64>() {
            if let Some(profile) = self.profile(guid)? {
                return Ok(Some(profile));
            }
            return self.player_profile_by_id(guid);
        }
        let profile = self
            .connection
            .query_row(
                "SELECT player_id, name, head_type_id, head_frame, type_id
                   FROM social_profiles WHERE name = ?1 ORDER BY player_id LIMIT 1",
                [lookup],
                |row| {
                    Ok(SocialProfile {
                        guid: row.get::<_, i64>(0)? as u64,
                        name: row.get(1)?,
                        head_type_id: row.get(2)?,
                        head_frame: row.get(3)?,
                        type_id: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(SocialError::Storage)?;
        if profile.is_some() {
            return Ok(profile);
        }
        self.player_profile_by_name(lookup)
    }

    fn player_profile_by_id(&self, guid: u64) -> Result<Option<SocialProfile>, SocialError> {
        if !self.has_players_table()? {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT id, name FROM players
                   WHERE id = ?1 AND enabled = 1 LIMIT 1",
                [guid as i64],
                |row| {
                    Ok(SocialProfile {
                        guid: row.get::<_, i64>(0)? as u64,
                        name: row.get(1)?,
                        head_type_id: 0,
                        head_frame: 0,
                        type_id: 0,
                    })
                },
            )
            .optional()
            .map_err(SocialError::Storage)
    }

    fn player_profile_by_name(&self, name: &str) -> Result<Option<SocialProfile>, SocialError> {
        if !self.has_players_table()? {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT id, name FROM players
                   WHERE name = ?1 AND enabled = 1 ORDER BY id LIMIT 1",
                [name],
                |row| {
                    Ok(SocialProfile {
                        guid: row.get::<_, i64>(0)? as u64,
                        name: row.get(1)?,
                        head_type_id: 0,
                        head_frame: 0,
                        type_id: 0,
                    })
                },
            )
            .optional()
            .map_err(SocialError::Storage)
    }

    fn has_players_table(&self) -> Result<bool, SocialError> {
        self.connection
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM sqlite_master
                      WHERE type = 'table' AND name = 'players'
                 )",
                [],
                |row| row.get(0),
            )
            .map_err(SocialError::Storage)
    }

    pub fn add_request(&mut self, from: u64, to: u64, now: u64) -> Result<bool, SocialError> {
        let changed = self.connection.execute(
            "INSERT OR IGNORE INTO social_requests (from_id, to_id, created_at)
             VALUES (?1, ?2, ?3)",
            params![from as i64, to as i64, now as i64],
        )?;
        Ok(changed == 1)
    }

    pub fn has_request(&self, from: u64, to: u64) -> Result<bool, SocialError> {
        self.connection
            .query_row(
                "SELECT 1 FROM social_requests WHERE from_id = ?1 AND to_id = ?2",
                params![from as i64, to as i64],
                |_| Ok(()),
            )
            .optional()
            .map(|value| value.is_some())
            .map_err(SocialError::Storage)
    }

    pub fn requests_to(&self, player: u64) -> Result<Vec<u64>, SocialError> {
        let mut statement = self.connection.prepare(
            "SELECT from_id FROM social_requests WHERE to_id = ?1 ORDER BY created_at, from_id",
        )?;
        let rows = statement.query_map([player as i64], |row| row.get::<_, i64>(0))?;
        rows.map(|row| row.map(|value| value as u64).map_err(SocialError::Storage))
            .collect()
    }

    pub fn accept_request(&mut self, from: u64, to: u64, now: u64) -> Result<bool, SocialError> {
        let transaction = self.connection.transaction()?;
        let deleted = transaction.execute(
            "DELETE FROM social_requests WHERE from_id = ?1 AND to_id = ?2",
            params![from as i64, to as i64],
        )?;
        if deleted == 0 {
            transaction.commit()?;
            return Ok(false);
        }
        for (a, b) in [(from, to), (to, from)] {
            transaction.execute(
                "INSERT OR IGNORE INTO social_friends
                     (player_id, friend_id, created_at) VALUES (?1, ?2, ?3)",
                params![a as i64, b as i64, now as i64],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }

    pub fn ignore_request(&mut self, from: u64, to: u64) -> Result<bool, SocialError> {
        let deleted = self.connection.execute(
            "DELETE FROM social_requests WHERE from_id = ?1 AND to_id = ?2",
            params![from as i64, to as i64],
        )?;
        Ok(deleted == 1)
    }

    pub fn delete_friend(&mut self, player: u64, friend: u64) -> Result<bool, SocialError> {
        let transaction = self.connection.transaction()?;
        let deleted = transaction.execute(
            "DELETE FROM social_friends
              WHERE (player_id = ?1 AND friend_id = ?2)
                 OR (player_id = ?2 AND friend_id = ?1)",
            params![player as i64, friend as i64],
        )?;
        transaction.commit()?;
        Ok(deleted > 0)
    }

    pub fn friends(&self, player: u64) -> Result<Vec<u64>, SocialError> {
        let mut statement = self.connection.prepare(
            "SELECT friend_id FROM social_friends WHERE player_id = ?1 ORDER BY friend_id",
        )?;
        let rows = statement.query_map([player as i64], |row| row.get::<_, i64>(0))?;
        rows.map(|row| row.map(|value| value as u64).map_err(SocialError::Storage))
            .collect()
    }

    pub fn are_friends(&self, player: u64, friend: u64) -> Result<bool, SocialError> {
        self.connection
            .query_row(
                "SELECT 1 FROM social_friends WHERE player_id = ?1 AND friend_id = ?2",
                params![player as i64, friend as i64],
                |_| Ok(()),
            )
            .optional()
            .map(|value| value.is_some())
            .map_err(SocialError::Storage)
    }

    pub fn set_block(&mut self, owner: u64, blocked: u64, value: bool) -> Result<(), SocialError> {
        if value {
            self.connection.execute(
                "INSERT OR IGNORE INTO social_blocks (owner_id, blocked_id) VALUES (?1, ?2)",
                params![owner as i64, blocked as i64],
            )?;
        } else {
            self.connection.execute(
                "DELETE FROM social_blocks WHERE owner_id = ?1 AND blocked_id = ?2",
                params![owner as i64, blocked as i64],
            )?;
        }
        Ok(())
    }

    pub fn blocks(&self, owner: u64) -> Result<Vec<u64>, SocialError> {
        let mut statement = self.connection.prepare(
            "SELECT blocked_id FROM social_blocks WHERE owner_id = ?1 ORDER BY blocked_id",
        )?;
        let rows = statement.query_map([owner as i64], |row| row.get::<_, i64>(0))?;
        rows.map(|row| row.map(|value| value as u64).map_err(SocialError::Storage))
            .collect()
    }

    pub fn is_blocked(&self, owner: u64, target: u64) -> Result<bool, SocialError> {
        self.connection
            .query_row(
                "SELECT 1 FROM social_blocks WHERE owner_id = ?1 AND blocked_id = ?2",
                params![owner as i64, target as i64],
                |_| Ok(()),
            )
            .optional()
            .map(|value| value.is_some())
            .map_err(SocialError::Storage)
    }

    pub fn queue_message(&mut self, message: &StoredMessage) -> Result<i64, SocialError> {
        self.connection.execute(
            "INSERT INTO social_messages
                 (sender, recipient, msg_type, msg, voice_key, extra_data, int_time)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                message.sender as i64,
                message.recipient as i64,
                message.message.msg_type,
                message.message.msg,
                message.message.voice_key,
                message.message.extra_data,
                message.message.int_time as i64
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn mark_delivered(&mut self, ids: &[i64], now: u64) -> Result<(), SocialError> {
        for id in ids {
            self.connection.execute(
                "UPDATE social_messages SET delivered_at = ?1
                  WHERE id = ?2 AND delivered_at IS NULL",
                params![now as i64, *id],
            )?;
        }
        Ok(())
    }

    pub fn take_offline(
        &mut self,
        recipient: u64,
        now: u64,
    ) -> Result<Vec<StoredMessage>, SocialError> {
        let mut statement = self.connection.prepare(
            "SELECT id, sender, msg_type, msg, voice_key, extra_data, int_time
               FROM social_messages
              WHERE recipient = ?1 AND delivered_at IS NULL
              ORDER BY id",
        )?;
        let rows = statement.query_map([recipient as i64], |row| {
            Ok(StoredMessage {
                id: row.get(0)?,
                sender: row.get::<_, i64>(1)? as u64,
                recipient,
                message: RelationChatMsg {
                    msg_type: row.get(2)?,
                    msg: row.get(3)?,
                    voice_key: row.get(4)?,
                    extra_data: row.get(5)?,
                    int_time: row.get::<_, i64>(6)? as u64,
                },
            })
        })?;
        let messages: Vec<_> = rows
            .map(|row| row.map_err(SocialError::Storage))
            .collect::<Result<_, _>>()?;
        drop(statement);
        let ids: Vec<_> = messages.iter().map(|message| message.id).collect();
        self.mark_delivered(&ids, now)?;
        Ok(messages)
    }

    pub fn mark_read(&mut self, sender: u64, int_time: u64, now: u64) -> Result<(), SocialError> {
        self.connection.execute(
            "UPDATE social_messages SET read_at = ?1, delivered_at = COALESCE(delivered_at, ?1)
              WHERE sender = ?2 AND int_time = ?3",
            params![now as i64, sender as i64, int_time as i64],
        )?;
        Ok(())
    }
}

/// In-memory presence and routing around the persistent social store.
pub struct SocialHub {
    store: SocialStore,
    online: BTreeMap<u64, SocialProfile>,
    last_lobby_chat: BTreeMap<u64, u64>,
    last_room_chat: BTreeMap<u64, u64>,
    mutes: Option<std::sync::Arc<MuteRegistry>>,
    penalties: Option<std::sync::Arc<PenaltyGate>>,
    chat_events: Vec<ChatEvent>,
}

impl SocialHub {
    pub fn new(store: SocialStore) -> Self {
        Self {
            store,
            online: BTreeMap::new(),
            last_lobby_chat: BTreeMap::new(),
            last_room_chat: BTreeMap::new(),
            mutes: None,
            penalties: None,
            chat_events: Vec::new(),
        }
    }

    pub fn with_mutes(mut self, mutes: std::sync::Arc<MuteRegistry>) -> Self {
        self.mutes = Some(mutes);
        self
    }

    pub fn set_mutes(&mut self, mutes: std::sync::Arc<MuteRegistry>) {
        self.mutes = Some(mutes);
    }

    pub fn with_penalties(mut self, penalties: std::sync::Arc<PenaltyGate>) -> Self {
        self.penalties = Some(penalties);
        self
    }

    pub fn set_penalties(&mut self, penalties: std::sync::Arc<PenaltyGate>) {
        self.penalties = Some(penalties);
    }

    /// Reject a chat message for a muted player. The legacy live file keeps
    /// its scope names (`lobby`, `private`, `scene`); the admin panel uses
    /// `global`, `friend`, `game`.
    fn check_mute(&self, guid: u64, scope: MuteScope, now: u64) -> Result<(), SocialError> {
        let legacy = match scope {
            MuteScope::Game => "scene",
            MuteScope::Global => "lobby",
            MuteScope::Friend => "private",
        };
        if self
            .mutes
            .as_ref()
            .is_some_and(|mutes| mutes.is_muted(guid, legacy, now))
        {
            return Err(SocialError::Muted(0));
        }
        let Some(penalties) = self.penalties.as_ref() else {
            return Ok(());
        };
        match penalties.mute_remaining(guid as i64, scope, (now / 1_000) as i64) {
            Some(seconds) => Err(SocialError::Muted(seconds)),
            None => Ok(()),
        }
    }

    pub fn drain_chat_events(&mut self) -> Vec<ChatEvent> {
        std::mem::take(&mut self.chat_events)
    }

    pub fn online_guids(&self) -> Vec<u64> {
        self.online.keys().copied().collect()
    }

    pub fn online_count(&self) -> usize {
        self.online.len()
    }

    pub fn online_profile(&self, guid: u64) -> Option<&SocialProfile> {
        self.online.get(&guid)
    }

    pub fn store(&self) -> &SocialStore {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut SocialStore {
        &mut self.store
    }

    pub fn is_online(&self, guid: u64) -> bool {
        self.online.contains_key(&guid)
    }

    /// Insert presence, publish online state and return the native sync frames
    /// for this player, followed by any private messages that arrived offline.
    pub fn attach(
        &mut self,
        profile: SocialProfile,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        self.store.upsert_profile(&profile)?;
        let guid = profile.guid;
        self.online.insert(guid, profile.clone());

        let mut output = Vec::new();
        output.push(Outbound::new(
            guid,
            messages::encode_relation_sync_main_info(
                &profile.name,
                profile.head_type_id,
                profile.head_frame,
            )
            .map_err(|_| SocialError::Malformed)?,
        ));

        let friends = self.store.friends(guid)?;
        let mut views = Vec::with_capacity(friends.len());
        let mut friend_guids = Vec::with_capacity(friends.len());
        let mut friend_states = Vec::with_capacity(friends.len());
        for friend in friends {
            if let Some(view) = self.view(friend)? {
                views.push(view.clone());
                friend_guids.push(friend);
                friend_states.push(view.state);
            }
        }
        output.push(Outbound::new(
            guid,
            messages::encode_relation_sync_add_list(&views).map_err(|_| SocialError::Malformed)?,
        ));

        let mut incoming = Vec::new();
        for requester in self.store.requests_to(guid)? {
            if let Some(view) = self.view(requester)? {
                incoming.push(view.clone());
                friend_guids.push(requester);
                friend_states.push(view.state);
            }
        }
        output.push(Outbound::new(
            guid,
            messages::encode_relation_sync_be_added_list(&incoming, (!incoming.is_empty()) as u8)
                .map_err(|_| SocialError::Malformed)?,
        ));
        if !friend_guids.is_empty() {
            output.push(Outbound::new(
                guid,
                messages::encode_relation_sync_state(&friend_guids, &friend_states),
            ));
        }
        output.push(Outbound::new(
            guid,
            messages::encode_player_chat_sync(&self.store.blocks(guid)?),
        ));

        for friend in self.store.friends(guid)? {
            if self.online.contains_key(&friend) {
                output.push(Outbound::new(
                    friend,
                    messages::encode_relation_player_state_change(guid, PLAYER_STATE_ONLINE),
                ));
            }
        }

        for message in self.store.take_offline(guid, now)? {
            output.push(Outbound::new(
                guid,
                messages::encode_relation_chat_recv(message.sender, &message.message)
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        // Requirement 22: the group directory and every unread group message
        // are part of the same login push, so a backend-created group and its
        // messages reach the client without any extra protocol.
        output.extend(self.group_login_frames(guid, now)?);
        Ok(output)
    }

    pub fn detach(&mut self, guid: u64) -> Result<Vec<Outbound>, SocialError> {
        self.online.remove(&guid);
        self.last_lobby_chat.remove(&guid);
        self.last_room_chat.remove(&guid);
        let mut output = Vec::new();
        for friend in self.store.friends(guid)? {
            if self.online.contains_key(&friend) {
                output.push(Outbound::new(
                    friend,
                    messages::encode_relation_player_state_change(guid, PLAYER_STATE_OFFLINE),
                ));
            }
        }
        Ok(output)
    }

    pub fn friends(&self, guid: u64) -> Result<Vec<u64>, SocialError> {
        self.store.friends(guid)
    }

    pub fn pending_requests(&self, guid: u64) -> Result<Vec<u64>, SocialError> {
        self.store.requests_to(guid)
    }

    pub fn view(&self, guid: u64) -> Result<Option<RelationView>, SocialError> {
        let profile = match self.online.get(&guid).cloned() {
            Some(profile) => Some(profile),
            None => self.store.profile(guid)?,
        };
        let Some(profile) = profile else {
            return Ok(None);
        };
        Ok(Some(RelationView {
            guid,
            name: profile.name,
            type_id: profile.type_id,
            head_type_id: profile.head_type_id,
            head_frame: profile.head_frame,
            state: if self.online.contains_key(&guid) {
                PLAYER_STATE_ONLINE
            } else {
                PLAYER_STATE_OFFLINE
            },
            degree: 0,
        }))
    }

    /// Route one client game message. `None` means this module does not own the
    /// id and the caller should keep its existing dispatcher.
    pub fn handle(
        &mut self,
        guid: u64,
        message_id: u16,
        payload: &[u8],
        now: u64,
    ) -> Result<Option<Vec<Outbound>>, SocialError> {
        let output = match message_id {
            messages::S_RELATION_SEARCH => self.search_relation(guid, payload)?,
            messages::S_RELATION_ADD => self.add_relation(guid, payload, now)?,
            messages::S_RELATION_DEL => self.delete_relation(guid, payload)?,
            messages::S_RELATION_BE_ADDED_AGREE => self.accept_relation(guid, payload, now)?,
            messages::S_RELATION_BE_ADDED_IGNORE => self.ignore_relation(guid, payload)?,
            messages::S_RELATION_GET_STATES => self.relation_states(guid, payload)?,
            messages::S_RELATION_CHAT => self.private_chat(guid, payload, now)?,
            messages::S_RELATION_CHAT_RECV_SUCC => {
                let (sender, int_time) = messages::decode_relation_chat_ack(payload)
                    .map_err(|_| SocialError::Malformed)?;
                self.store.mark_read(sender, u64::from(int_time), now)?;
                Vec::new()
            }
            messages::S_PLAYER_CHAT => self.lobby_chat(guid, payload, now)?,
            messages::S_PLAYER_CHAT_BLOCK => self.block(guid, payload, true)?,
            messages::S_PLAYER_CHAT_BLOCK_CANCEL => self.block(guid, payload, false)?,
            _ => return Ok(None),
        };
        Ok(Some(output))
    }

    fn search_relation(
        &self,
        requester: u64,
        payload: &[u8],
    ) -> Result<Vec<Outbound>, SocialError> {
        let lookup =
            messages::decode_relation_search(payload).map_err(|_| SocialError::Malformed)?;
        let Some(profile) = self.store.find_profile(&lookup)? else {
            return Ok(Vec::new());
        };
        if profile.guid == requester {
            return Ok(Vec::new());
        }
        let relation = RelationView {
            guid: profile.guid,
            name: profile.name,
            type_id: profile.type_id,
            head_type_id: profile.head_type_id,
            head_frame: profile.head_frame,
            state: if self.online.contains_key(&profile.guid) {
                PLAYER_STATE_ONLINE
            } else {
                PLAYER_STATE_OFFLINE
            },
            degree: 0,
        };
        Ok(vec![Outbound::new(
            requester,
            messages::encode_relation_search_result(&relation)
                .map_err(|_| SocialError::Malformed)?,
        )])
    }

    fn add_relation(
        &mut self,
        guid: u64,
        payload: &[u8],
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let (target, code) =
            messages::decode_guid_code(payload).map_err(|_| SocialError::Malformed)?;
        if group_chat::is_group_guid(target) {
            // A group is a conversation, never a player row.
            return Ok(Vec::new());
        }
        if code != RELATION_CODE_FRIEND || guid == target {
            return Err(SocialError::SelfRelation);
        }
        if self.view(target)?.is_none() {
            return Err(SocialError::UnknownPlayer);
        }
        if self.store.are_friends(guid, target)? {
            return Ok(Vec::new());
        }
        if !self.store.add_request(guid, target, now)? {
            return Ok(Vec::new());
        }
        if !self.online.contains_key(&target) {
            return Ok(Vec::new());
        }
        let relation = self.view(guid)?.ok_or(SocialError::UnknownPlayer)?;
        Ok(vec![Outbound::new(
            target,
            messages::encode_relation_be_added(&relation, 1).map_err(|_| SocialError::Malformed)?,
        )])
    }

    fn delete_relation(&mut self, guid: u64, payload: &[u8]) -> Result<Vec<Outbound>, SocialError> {
        let target = messages::decode_guid(payload).map_err(|_| SocialError::Malformed)?;
        if !self.store.delete_friend(guid, target)? {
            return Ok(Vec::new());
        }
        let mut output = Vec::new();
        if self.online.contains_key(&guid) {
            output.push(Outbound::new(guid, messages::encode_relation_del(target)));
        }
        if self.online.contains_key(&target) {
            output.push(Outbound::new(target, messages::encode_relation_del(guid)));
        }
        Ok(output)
    }

    fn accept_relation(
        &mut self,
        guid: u64,
        payload: &[u8],
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let requester = messages::decode_guid(payload).map_err(|_| SocialError::Malformed)?;
        if !self.store.accept_request(requester, guid, now)? {
            return Ok(Vec::new());
        }
        let requester_view = self.view(requester)?.ok_or(SocialError::UnknownPlayer)?;
        let acceptor_view = self.view(guid)?.ok_or(SocialError::UnknownPlayer)?;
        let mut output = Vec::new();
        if self.online.contains_key(&guid) {
            output.push(Outbound::new(
                guid,
                messages::encode_relation_be_added_del(requester),
            ));
            output.push(Outbound::new(
                guid,
                messages::encode_relation_add(&requester_view)
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        if self.online.contains_key(&requester) {
            output.push(Outbound::new(
                requester,
                messages::encode_relation_add(&acceptor_view)
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        Ok(output)
    }

    fn ignore_relation(&mut self, guid: u64, payload: &[u8]) -> Result<Vec<Outbound>, SocialError> {
        let requester = messages::decode_guid(payload).map_err(|_| SocialError::Malformed)?;
        if !self.store.ignore_request(requester, guid)? {
            return Ok(Vec::new());
        }
        Ok(vec![Outbound::new(
            guid,
            messages::encode_relation_be_added_del(requester),
        )])
    }

    fn relation_states(
        &self,
        requester: u64,
        payload: &[u8],
    ) -> Result<Vec<Outbound>, SocialError> {
        let guids = messages::decode_guid_array(payload).map_err(|_| SocialError::Malformed)?;
        let states: Vec<_> = guids
            .iter()
            .map(|guid| {
                if self.online.contains_key(guid) {
                    PLAYER_STATE_ONLINE
                } else {
                    PLAYER_STATE_OFFLINE
                }
            })
            .collect();
        Ok(vec![Outbound::new(
            requester,
            messages::encode_relation_sync_state(&guids, &states),
        )])
    }

    fn private_chat(
        &mut self,
        guid: u64,
        payload: &[u8],
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let request =
            messages::decode_relation_chat(payload).map_err(|_| SocialError::Malformed)?;
        if let Some(group_id) = group_chat::group_id_from_guid(request.tgt_guid) {
            return self.group_send(guid, group_id, request, now);
        }
        if request.tgt_guid == guid {
            return Err(SocialError::SelfRelation);
        }
        if !self.store.are_friends(guid, request.tgt_guid)? {
            return Err(SocialError::NotFriend);
        }
        let (msg, voice_key) = validate_content(&request.msg, &request.voice_key)?;
        validate_message_type(request.msg_type)?;
        self.check_mute(guid, MuteScope::Friend, now)?;
        let message = RelationChatMsg {
            msg_type: request.msg_type,
            msg,
            voice_key,
            extra_data: request.extra_msg,
            int_time: now / 1000,
        };
        let stored = StoredMessage {
            id: 0,
            sender: guid,
            recipient: request.tgt_guid,
            message: message.clone(),
        };
        let id = self.store.queue_message(&stored)?;
        let recipient_online = self.online.contains_key(&request.tgt_guid);
        if recipient_online {
            self.store.mark_delivered(&[id], now)?;
        }

        let mut output = Vec::new();
        if self.online.contains_key(&guid) {
            output.push(Outbound::new(
                guid,
                messages::encode_relation_chat(request.tgt_guid, &message)
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        if recipient_online {
            output.push(Outbound::new(
                request.tgt_guid,
                messages::encode_relation_chat_recv(guid, &message)
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        self.chat_events.push(ChatEvent::new(
            "private",
            None,
            guid,
            self.online
                .get(&guid)
                .map(|profile| profile.name.clone())
                .unwrap_or_default(),
            Some(request.tgt_guid),
            message.msg.clone(),
            now,
            "private",
        ));
        Ok(output)
    }

    fn lobby_chat(
        &mut self,
        guid: u64,
        payload: &[u8],
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let request =
            messages::decode_chat_submission(payload).map_err(|_| SocialError::Malformed)?;
        let room_chat = match request.channel {
            CHANNEL_CURRENT => false,
            CHANNEL_ROOM => true,
            _ => return Err(SocialError::Malformed),
        };
        validate_language(&request.language)?;
        validate_message_type(request.msg_type)?;
        let (msg, voice_key) = validate_content(&request.msg, &request.voice_key)?;
        self.check_mute(guid, MuteScope::Global, now)?;
        let room_id = if room_chat {
            Some(
                self.store
                    .lobby_member_room(guid)?
                    .ok_or(SocialError::NotInLobbyRoom)?,
            )
        } else {
            None
        };
        let last_chat = if room_chat {
            &self.last_room_chat
        } else {
            &self.last_lobby_chat
        };
        if let Some(last) = last_chat.get(&guid)
            && now.saturating_sub(*last) < CURRENT_CHAT_CD_SECONDS * 1000
        {
            // Re-arm the client's cooldown instead of dropping its connection.
            let cool_end =
                (*last / 1_000 + CURRENT_CHAT_CD_SECONDS).min(u64::from(u32::MAX)) as u32;
            return Ok(vec![Outbound::new(
                guid,
                messages::encode_chat_cooling_end(cool_end),
            )]);
        }
        if room_chat {
            self.last_room_chat.insert(guid, now);
        } else {
            self.last_lobby_chat.insert(guid, now);
        }

        let profile = self.online.get(&guid).ok_or(SocialError::UnknownPlayer)?;
        let info = messages::ChatInfo {
            channel: u32::from(if room_chat {
                CHANNEL_ROOM
            } else {
                CHANNEL_CURRENT
            }),
            language: request.language,
            msg_type: request.msg_type,
            src_id: guid,
            src_name: profile.name.clone(),
            src_head_type: profile.head_type_id,
            src_head_frame: profile.head_frame,
            src_chat_frame: 0,
            src_title: 0,
            msg,
            voice_key,
            extra_data: request.extra_msg,
        };
        let body = messages::encode_player_chat(&info).map_err(|_| SocialError::Malformed)?;
        let recipients: Vec<_> = match room_id {
            Some(room_id) => self
                .store
                .lobby_room_members(room_id)?
                .into_iter()
                .filter(|recipient| self.online.contains_key(recipient))
                .collect(),
            None => self.online.keys().copied().collect(),
        };
        let cool_end = (now / 1_000 + CURRENT_CHAT_CD_SECONDS).min(u64::from(u32::MAX)) as u32;
        let mut output = vec![Outbound::new(
            guid,
            messages::encode_chat_cooling_end(cool_end),
        )];
        for recipient in recipients {
            if self.store.is_blocked(recipient, guid)? {
                continue;
            }
            output.push(Outbound::new(recipient, body.clone()));
        }
        self.chat_events.push(ChatEvent::new(
            "lobby",
            room_id,
            guid,
            profile.name.clone(),
            None,
            info.msg.clone(),
            now,
            "public",
        ));
        Ok(output)
    }

    fn block(
        &mut self,
        guid: u64,
        payload: &[u8],
        value: bool,
    ) -> Result<Vec<Outbound>, SocialError> {
        let target = messages::decode_guid(payload).map_err(|_| SocialError::Malformed)?;
        if group_chat::is_group_guid(target) {
            return Ok(Vec::new());
        }
        if target == guid {
            return Err(SocialError::SelfRelation);
        }
        self.store.set_block(guid, target, value)?;
        let mut output = vec![Outbound::new(
            guid,
            messages::encode_player_chat_sync(&self.store.blocks(guid)?),
        )];
        if value {
            output.push(Outbound::new(guid, messages::encode_chat_del(target)));
        }
        Ok(output)
    }

    /// Publish one room invitation on the lobby channel. The caller has
    /// already checked that `room_id` is a real room; this only applies the
    /// chat rules (mute, cooldown, length) and builds the native frame.
    #[allow(clippy::too_many_arguments)]
    pub fn post_room_invite(
        &mut self,
        guid: u64,
        language: String,
        msg_type: u32,
        msg: &str,
        extra_msg: &str,
        room_id: u64,
        match_type: u32,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        validate_language(&language)?;
        validate_message_type(msg_type)?;
        let (msg, voice_key) = validate_content(msg, "")?;
        self.check_mute(guid, MuteScope::Global, now)?;
        if let Some(last) = self.last_lobby_chat.get(&guid)
            && now.saturating_sub(*last) < CURRENT_CHAT_CD_SECONDS * 1000
        {
            let cool_end =
                (*last / 1_000 + CURRENT_CHAT_CD_SECONDS).min(u64::from(u32::MAX)) as u32;
            return Ok(vec![Outbound::new(
                guid,
                messages::encode_chat_cooling_end(cool_end),
            )]);
        }
        self.last_lobby_chat.insert(guid, now);
        let profile = self.online.get(&guid).ok_or(SocialError::UnknownPlayer)?;
        let info = messages::ChatInfo {
            channel: u32::from(CHANNEL_CURRENT),
            language,
            msg_type,
            src_id: guid,
            src_name: profile.name.clone(),
            src_head_type: profile.head_type_id,
            src_head_frame: profile.head_frame,
            src_chat_frame: 0,
            src_title: 0,
            msg,
            voice_key,
            extra_data: extra_msg.to_owned(),
        };
        let body = messages::encode_player_chat_room_invite(&info, room_id, match_type)
            .map_err(|_| SocialError::Malformed)?;
        let recipients: Vec<_> = self.online.keys().copied().collect();
        let cool_end = (now / 1_000 + CURRENT_CHAT_CD_SECONDS).min(u64::from(u32::MAX)) as u32;
        let mut output = vec![Outbound::new(
            guid,
            messages::encode_chat_cooling_end(cool_end),
        )];
        for recipient in recipients {
            if self.store.is_blocked(recipient, guid)? {
                continue;
            }
            output.push(Outbound::new(recipient, body.clone()));
        }
        self.chat_events.push(ChatEvent::new(
            "lobby",
            Some(room_id),
            guid,
            profile.name.clone(),
            None,
            info.msg.clone(),
            now,
            "public",
        ));
        Ok(output)
    }
}

// ------------------------------------------------------------- group chat ----

/// Commands typed inside a group conversation. They reuse the normal chat
/// input and the normal `1610` frame; the server decides what is allowed.
enum GroupCommand {
    Invite(String),
    Kick(String),
    Promote(String),
    Demote(String),
    Leave,
    Members,
    Help,
}

fn parse_group_command(text: &str) -> Option<GroupCommand> {
    let trimmed = text.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let verb = parts.next()?;
    if !verb.starts_with('/') {
        return None;
    }
    let argument = parts.next().unwrap_or("").trim().to_owned();
    match verb.to_ascii_lowercase().as_str() {
        "/invite" | "/pull" if !argument.is_empty() => Some(GroupCommand::Invite(argument)),
        "/kick" if !argument.is_empty() => Some(GroupCommand::Kick(argument)),
        "/admin" if !argument.is_empty() => Some(GroupCommand::Promote(argument)),
        "/unadmin" if !argument.is_empty() => Some(GroupCommand::Demote(argument)),
        "/leave" | "/quit" => Some(GroupCommand::Leave),
        "/members" | "/member" => Some(GroupCommand::Members),
        "/help" | "/group" => Some(GroupCommand::Help),
        _ => None,
    }
}

fn resolve_player(conn: &Connection, needle: &str) -> Result<Option<u64>, SocialError> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(None);
    }
    if let Ok(guid) = needle.parse::<u64>()
        && group_chat::player_enabled(conn, guid)?
    {
        return Ok(Some(guid));
    }
    group_chat::player_id_by_name(conn, needle).map_err(SocialError::Storage)
}

impl SocialHub {
    fn online_guids_in(&self, guids: &[u64]) -> Vec<u64> {
        guids
            .iter()
            .copied()
            .filter(|guid| self.online.contains_key(guid))
            .collect()
    }

    fn group_reply(
        &self,
        guid: u64,
        group_guid: u64,
        text: String,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let message = RelationChatMsg {
            msg_type: 0,
            msg: text,
            voice_key: String::new(),
            extra_data: String::new(),
            int_time: now / 1000,
        };
        Ok(vec![Outbound::new(
            guid,
            messages::encode_relation_chat_recv(group_guid, &message)
                .map_err(|_| SocialError::Malformed)?,
        )])
    }

    /// Directory refresh for the players that just changed membership.
    pub fn group_directory_outbounds(
        &mut self,
        include: &[u64],
    ) -> Result<Vec<Outbound>, SocialError> {
        let mut output = Vec::new();
        for guid in self.online_guids_in(include) {
            let store = &self.store;
            let online = &self.online;
            let views = group_chat::group_views(store.connection(), guid, &|probe| {
                online.contains_key(&probe)
            })?;
            output.push(Outbound::new(
                guid,
                messages::encode_player_data(&group_chat::directory_json(&views))
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        Ok(output)
    }

    /// Group directory plus every unread group message for one login.
    fn group_login_frames(&mut self, guid: u64, now: u64) -> Result<Vec<Outbound>, SocialError> {
        let mut output = Vec::new();
        {
            let store = &self.store;
            let online = &self.online;
            let conn = store.connection();
            let views = group_chat::group_views(conn, guid, &|probe| online.contains_key(&probe))?;
            if views.is_empty() {
                // Players without groups keep the original login frames.
                return Ok(Vec::new());
            }
            for view in &views {
                let pending = group_chat::pending_messages(conn, view.id, guid, GROUP_INBOX_LIMIT)?;
                let mut last = group_chat::last_read(conn, view.id, guid)?;
                for (message_id, sender, body, created_at) in pending {
                    let sender_name = if sender == 0 {
                        String::new()
                    } else {
                        group_chat::player_name(conn, sender)?.unwrap_or_default()
                    };
                    let text = if sender_name.is_empty() {
                        body
                    } else {
                        format!("{sender_name}: {body}")
                    };
                    let message = RelationChatMsg {
                        msg_type: 0,
                        msg: text,
                        voice_key: String::new(),
                        extra_data: String::new(),
                        int_time: created_at.max(0) as u64,
                    };
                    output.push(Outbound::new(
                        guid,
                        messages::encode_relation_chat_recv(view.guid, &message)
                            .map_err(|_| SocialError::Malformed)?,
                    ));
                    last = message_id;
                }
                if last > 0 {
                    group_chat::mark_read(conn, view.id, guid, last, now)?;
                }
            }
            output.push(Outbound::new(
                guid,
                messages::encode_player_data(&group_chat::directory_json(&views))
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        Ok(output)
    }

    /// Deliver everything a group still owes to its online members. Used by
    /// the live runtime for messages the backend wrote.
    pub fn group_outbox_frames(
        &mut self,
        group_id: i64,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let (members, group_guid) = {
            let conn = self.store.connection();
            if group_chat::group_name(conn, group_id)?.is_none() {
                return Err(SocialError::UnknownGroup);
            }
            (
                group_chat::member_ids(conn, group_id)?,
                group_chat::group_guid(group_id),
            )
        };
        let mut output = Vec::new();
        for member in members {
            if !self.online.contains_key(&member) {
                continue;
            }
            let store = &self.store;
            let conn = store.connection();
            let pending = group_chat::pending_messages(conn, group_id, member, GROUP_INBOX_LIMIT)?;
            let mut last = group_chat::last_read(conn, group_id, member)?;
            for (message_id, sender, body, created_at) in pending {
                let sender_name = if sender == 0 {
                    String::new()
                } else {
                    group_chat::player_name(conn, sender)?.unwrap_or_default()
                };
                let text = if sender_name.is_empty() {
                    body
                } else {
                    format!("{sender_name}: {body}")
                };
                let message = RelationChatMsg {
                    msg_type: 0,
                    msg: text,
                    voice_key: String::new(),
                    extra_data: String::new(),
                    int_time: created_at.max(0) as u64,
                };
                output.push(Outbound::new(
                    member,
                    messages::encode_relation_chat_recv(group_guid, &message)
                        .map_err(|_| SocialError::Malformed)?,
                ));
                last = message_id;
            }
            if last > 0 {
                group_chat::mark_read(conn, group_id, member, last, now)?;
            }
        }
        Ok(output)
    }

    fn group_send(
        &mut self,
        guid: u64,
        group_id: i64,
        request: messages::RelationChatSubmission,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        let group_guid = group_chat::group_guid(group_id);
        let (role, group_name) = {
            let conn = self.store.connection();
            let Some(group_name) = group_chat::group_name(conn, group_id)? else {
                return self.group_reply(guid, group_guid, "该群不存在".to_owned(), now);
            };
            let Some(role) = group_chat::role_of(conn, group_id, guid)? else {
                return self.group_reply(
                    guid,
                    group_guid,
                    "你不是该群成员，消息未发送".to_owned(),
                    now,
                );
            };
            (role, group_name)
        };
        if let Some(command) = parse_group_command(&request.msg) {
            return self.group_command(
                guid,
                group_id,
                group_guid,
                &group_name,
                &role,
                command,
                now,
            );
        }
        let (msg, voice_key) = validate_content(&request.msg, &request.voice_key)?;
        validate_message_type(request.msg_type)?;
        self.check_mute(guid, MuteScope::Global, now)?;
        let sender_name = self
            .online
            .get(&guid)
            .map(|profile| profile.name.clone())
            .unwrap_or_default();
        let (message_id, members) = {
            let conn = self.store.connection();
            let message_id = group_chat::insert_message(conn, group_id, guid, &msg, now / 1000)?;
            group_chat::mark_read(conn, group_id, guid, message_id, now)?;
            (message_id, group_chat::member_ids(conn, group_id)?)
        };
        let int_time = now / 1000;
        let mut output = Vec::new();
        if self.online.contains_key(&guid) {
            let own = RelationChatMsg {
                msg_type: request.msg_type,
                msg: msg.clone(),
                voice_key,
                extra_data: request.extra_msg,
                int_time,
            };
            output.push(Outbound::new(
                guid,
                messages::encode_relation_chat(group_guid, &own)
                    .map_err(|_| SocialError::Malformed)?,
            ));
        }
        for member in members {
            if member == guid || !self.online.contains_key(&member) {
                continue;
            }
            let received = RelationChatMsg {
                msg_type: request.msg_type,
                msg: if sender_name.is_empty() {
                    msg.clone()
                } else {
                    format!("{sender_name}: {msg}")
                },
                voice_key: String::new(),
                extra_data: String::new(),
                int_time,
            };
            output.push(Outbound::new(
                member,
                messages::encode_relation_chat_recv(group_guid, &received)
                    .map_err(|_| SocialError::Malformed)?,
            ));
            let conn = self.store.connection();
            group_chat::mark_read(conn, group_id, member, message_id, now)?;
        }
        self.chat_events.push(ChatEvent::new(
            "group",
            Some(group_id as u64),
            guid,
            sender_name,
            None,
            msg,
            now,
            "group",
        ));
        Ok(output)
    }

    #[allow(clippy::too_many_arguments)]
    fn group_command(
        &mut self,
        guid: u64,
        group_id: i64,
        group_guid: u64,
        group_name: &str,
        role: &str,
        command: GroupCommand,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        match command {
            GroupCommand::Help => self.group_reply(
                guid,
                group_guid,
                format!(
                    "[{group_name}] /invite 名字 拉在线玩家入群，/members 成员，\
                     /kick 名字 管理员踢人，/admin 名字 设管理员，/leave 退群"
                ),
                now,
            ),
            GroupCommand::Members => {
                let conn = self.store.connection();
                let online = &self.online;
                let Some(view) = group_chat::group_view(conn, group_id, guid, &|probe| {
                    online.contains_key(&probe)
                })?
                else {
                    return self.group_reply(guid, group_guid, "你不是该群成员".to_owned(), now);
                };
                let listing = view
                    .members
                    .iter()
                    .map(|member| {
                        let mark = match member.role.as_str() {
                            "owner" => "群主",
                            "admin" => "管理",
                            _ => "成员",
                        };
                        format!(
                            "{}({}{})",
                            member.name,
                            mark,
                            if member.online { ",在线" } else { "" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("、");
                self.group_reply(
                    guid,
                    group_guid,
                    format!("[{group_name}] {} 人：{listing}", view.members.len()),
                    now,
                )
            }
            GroupCommand::Invite(needle) => {
                let target = {
                    let conn = self.store.connection();
                    resolve_player(conn, &needle)?
                };
                let Some(target) = target else {
                    return self.group_reply(
                        guid,
                        group_guid,
                        format!("找不到在线玩家 {needle}"),
                        now,
                    );
                };
                if target == guid {
                    return self.group_reply(guid, group_guid, "不能邀请自己".to_owned(), now);
                }
                if !self.online.contains_key(&target) {
                    return self.group_reply(
                        guid,
                        group_guid,
                        format!("{needle} 不在线，群聊只支持拉在线玩家"),
                        now,
                    );
                }
                let (already, target_name) = {
                    let conn = self.store.connection();
                    let already = group_chat::role_of(conn, group_id, target)?.is_some();
                    let name =
                        group_chat::player_name(conn, target)?.unwrap_or_else(|| needle.clone());
                    (already, name)
                };
                if already {
                    return self.group_reply(
                        guid,
                        group_guid,
                        format!("{target_name} 已经在群里"),
                        now,
                    );
                }
                {
                    let conn = self.store.connection();
                    group_chat::add_member_if_absent(conn, group_id, target, "member", now / 1000)?;
                }
                let members = {
                    let conn = self.store.connection();
                    group_chat::member_ids(conn, group_id)?
                };
                let mut output = self.group_directory_outbounds(&members)?;
                output.extend(self.group_reply(
                    guid,
                    group_guid,
                    format!("已把 {target_name} 拉入群聊"),
                    now,
                )?);
                Ok(output)
            }
            GroupCommand::Kick(needle) => {
                if role == "member" {
                    return self.group_reply(
                        guid,
                        group_guid,
                        "只有群主或管理员能踢人".to_owned(),
                        now,
                    );
                }
                let target = {
                    let conn = self.store.connection();
                    let owner = group_chat::group_owner(conn, group_id)?;
                    let Some(target) = resolve_player(conn, &needle)? else {
                        return self.group_reply(
                            guid,
                            group_guid,
                            format!("找不到玩家 {needle}"),
                            now,
                        );
                    };
                    if group_chat::role_of(conn, group_id, target)?.is_none() {
                        return self.group_reply(
                            guid,
                            group_guid,
                            format!("{needle} 不是本群成员"),
                            now,
                        );
                    }
                    if Some(target) == owner {
                        return self.group_reply(guid, group_guid, "不能踢出群主".to_owned(), now);
                    }
                    if target == guid {
                        return self.group_reply(
                            guid,
                            group_guid,
                            "退出请用 /leave".to_owned(),
                            now,
                        );
                    }
                    target
                };
                let (name, members) = {
                    let conn = self.store.connection();
                    group_chat::remove_member_if_present(conn, group_id, target)?;
                    (
                        group_chat::player_name(conn, target)?.unwrap_or_else(|| needle.clone()),
                        group_chat::member_ids(conn, group_id)?,
                    )
                };
                let mut recipients = members.clone();
                recipients.push(target);
                let mut output = self.group_directory_outbounds(&recipients)?;
                output.extend(self.group_reply(
                    guid,
                    group_guid,
                    format!("已把 {name} 移出群聊"),
                    now,
                )?);
                Ok(output)
            }
            GroupCommand::Promote(needle) => {
                self.group_set_role(guid, group_id, group_guid, role, needle, "admin", now)
            }
            GroupCommand::Demote(needle) => {
                self.group_set_role(guid, group_id, group_guid, role, needle, "member", now)
            }
            GroupCommand::Leave => {
                if role == "owner" {
                    return self.group_reply(
                        guid,
                        group_guid,
                        "群主不能直接退群，请让后台解散该群".to_owned(),
                        now,
                    );
                }
                let members = {
                    let conn = self.store.connection();
                    group_chat::remove_member_if_present(conn, group_id, guid)?;
                    group_chat::member_ids(conn, group_id)?
                };
                let mut recipients = members;
                recipients.push(guid);
                let mut output = self.group_directory_outbounds(&recipients)?;
                output.extend(self.group_reply(guid, group_guid, "已退出群聊".to_owned(), now)?);
                Ok(output)
            }
        }
    }
}

impl SocialHub {
    #[allow(clippy::too_many_arguments)]
    fn group_set_role(
        &mut self,
        guid: u64,
        group_id: i64,
        group_guid: u64,
        role: &str,
        needle: String,
        new_role: &'static str,
        now: u64,
    ) -> Result<Vec<Outbound>, SocialError> {
        if role != "owner" {
            return self.group_reply(guid, group_guid, "只有群主能设置管理员".to_owned(), now);
        }
        {
            let conn = self.store.connection();
            let Some(target) = resolve_player(conn, &needle)? else {
                return self.group_reply(guid, group_guid, format!("找不到玩家 {needle}"), now);
            };
            if group_chat::role_of(conn, group_id, target)?.is_none() {
                return self.group_reply(guid, group_guid, format!("{needle} 不是本群成员"), now);
            }
            if group_chat::group_owner(conn, group_id)? == Some(target) {
                return self.group_reply(guid, group_guid, "群主身份不可修改".to_owned(), now);
            }
            group_chat::set_member_role(conn, group_id, target, new_role)?;
        }
        let members = {
            let conn = self.store.connection();
            group_chat::member_ids(conn, group_id)?
        };
        let mut output = self.group_directory_outbounds(&members)?;
        let label = if new_role == "admin" {
            "管理员"
        } else {
            "普通成员"
        };
        output.extend(self.group_reply(
            guid,
            group_guid,
            format!("{needle} 现在是{label}"),
            now,
        )?);
        Ok(output)
    }
}

pub(crate) fn validate_language(language: &str) -> Result<(), SocialError> {
    if language.chars().count() <= 16 && !language.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(SocialError::InvalidContent)
    }
}

pub(crate) fn validate_message_type(msg_type: u32) -> Result<(), SocialError> {
    if msg_type <= CHAT_TYPE_WEEKEND_BOX {
        Ok(())
    } else {
        Err(SocialError::InvalidContent)
    }
}

pub(crate) fn validate_content(
    msg: &str,
    voice_key: &str,
) -> Result<(String, String), SocialError> {
    let mut text: String = msg
        .chars()
        .filter(|value| *value != '\r' && *value != '\n')
        .collect();
    text = text.trim().to_owned();
    text = text.replace("#r", "");
    for keyword in BLOCK_KEYWORDS {
        text = text.replace(keyword, "");
    }
    let voice_key = voice_key.trim();
    if text.is_empty() && voice_key.is_empty() {
        return Err(SocialError::EmptyMessage);
    }
    if text.chars().count() > MAX_CHAT_LEN || voice_key.chars().count() > MAX_VOICE_KEY_CHARS {
        return Err(SocialError::MessageTooLong);
    }
    if text.chars().any(char::is_control) || voice_key.chars().any(char::is_control) {
        return Err(SocialError::InvalidContent);
    }
    Ok((text, voice_key.to_owned()))
}


