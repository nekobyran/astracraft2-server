//! Player-visible lobby rooms and their cross-process join state.
//!
//! The admin HTTP listener and the game listener are separate processes. Room
//! membership, online marks and pending joins therefore live in the same
//! SQLite file as the player store instead of in process-local maps.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::arena::combat::CombatCatalog;
use crate::players::{PlayerId, PlayerStoreError};
use crate::trial_messages::BlueprintData;

pub const LOBBY_ROOM_ID: u64 = 1;
pub const INFINITE_ROOM_ID: u64 = 2;
pub const OCCUPY_ROOM_ID: u64 = 3;
pub const TEAM_ROOM_ID: u64 = 4;
pub const PARTY_CREATIVE_ROOM_ID: u64 = 5;
pub const PARTY_CREATIVE_TWO_ROOM_ID: u64 = 6;
pub const FOOTBALL_ROOM_ID: u64 = 7;
pub const RACE_ROOM_ID: u64 = 8;
pub const BUILDER_ROOM_ID: u64 = 9;
pub const IO_ROOM_ID: u64 = 10;
pub const SURVIVE_ROOM_ID: u64 = 11;
pub const FIERCE_HUNT_ROOM_ID: u64 = 12;
pub const ROGUE_ROOM_ID: u64 = 13;
pub const LOAD_LIMIT: u32 = 100;
pub const LOBBY_SCENE_ID: u64 = 357;
pub const SOCIAL_PARTY_MATCH_TYPE: u16 = 3002;
pub const SOCIAL_PARTY_SCENE: u16 = 204;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LobbyRoom {
    pub id: u64,
    pub name: &'static str,
    pub mode_name: &'static str,
    pub match_type: u16,
    pub scene_id: u64,
    /// `None` means the room has no player-count limit.
    pub capacity: Option<usize>,
    pub load_limit: u32,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LobbyRoomStatus {
    pub id: u64,
    pub name: &'static str,
    pub match_type: u16,
    pub mode_name: &'static str,
    pub scene_id: u64,
    pub players: usize,
    pub capacity: Option<usize>,
    pub load_limit: u32,
    pub running: bool,
}

/// The room state the native custom-room panel consumes. Watchers are kept
/// separate from `members` so the watch seat never consumes a player slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LobbyRoomSnapshot {
    pub room: LobbyRoom,
    pub owner: u64,
    pub members: Vec<u64>,
    pub watchers: Vec<u64>,
    pub room_settings: Vec<(String, String)>,
    pub ban_type_ids: Vec<u32>,
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// The original 602 custom-room defaults carry `enable_ob=forbid`, which
/// hides the native watch seat even though 602 exposes five original watcher
/// slots. Only 602 is normalized; every other mode keeps the client's values.
fn normalize_room_settings(
    match_type: u16,
    settings: &[(String, String)],
) -> Vec<(String, String)> {
    let mut normalized = settings.to_vec();
    if match_type != 602 {
        return normalized;
    }
    let mut found = false;
    for (key, value) in &mut normalized {
        if key == "enable_ob" {
            *value = "normal".to_string();
            found = true;
        }
    }
    if !found {
        normalized.push(("enable_ob".to_string(), "normal".to_string()));
    }
    normalized
}

/// Built-in rooms. Every room has no player-count cap so anyone can join; the
/// only gate is the shared 100-unit blueprint load limit.
pub fn default_rooms() -> Vec<LobbyRoom> {
    let created_at = now_seconds();
    // Each category room resolves its preview scene from the recovered
    // `info_match` table. A room whose scene row is absent would list an entry
    // the player can never enter, so `private_match_scene` is the only source of
    // truth used here.
    let room = |id: u64, name: &'static str, mode_name: &'static str, match_type: u16| LobbyRoom {
        id,
        name,
        mode_name,
        match_type,
        scene_id: crate::arena_messages::private_match_scene(match_type).map_or(0, u64::from),
        capacity: None,
        load_limit: LOAD_LIMIT,
        created_at,
    };
    vec![
        LobbyRoom {
            id: LOBBY_ROOM_ID,
            name: "联机大厅",
            mode_name: "派对",
            match_type: 0,
            scene_id: u64::from(SOCIAL_PARTY_SCENE),
            capacity: None,
            load_limit: LOAD_LIMIT,
            created_at,
        },
        room(INFINITE_ROOM_ID, "无限擂台", "无限擂台", 700),
        room(OCCUPY_ROOM_ID, "占领模式", "占领", 600),
        room(TEAM_ROOM_ID, "团队竞技", "团队", 1102),
        room(PARTY_CREATIVE_ROOM_ID, "派对创造·自由造图", "派对创造", 300),
        room(
            PARTY_CREATIVE_TWO_ROOM_ID,
            "派对创造·自由造图 2",
            "派对创造",
            301,
        ),
        room(FOOTBALL_ROOM_ID, "足球", "足球", 2000),
        room(RACE_ROOM_ID, "竞速", "竞速", 1001),
        room(BUILDER_ROOM_ID, "建造", "建造", 900),
        room(IO_ROOM_ID, "IO", "IO", 100),
        room(SURVIVE_ROOM_ID, "存活", "存活", 500),
        room(FIERCE_HUNT_ROOM_ID, "激斗猎场", "激斗猎场", 1103),
        room(ROGUE_ROOM_ID, "盗贼", "盗贼", 1111),
    ]
}

pub fn find_room(id: u64) -> Option<LobbyRoom> {
    default_rooms().into_iter().find(|room| room.id == id)
}

pub fn room_for_match_type(match_type: u16) -> Option<LobbyRoom> {
    default_rooms()
        .into_iter()
        .find(|room| room.match_type == match_type)
}

/// Rounded blueprint mass as the room's load value. `plan_mass` already uses
/// the catalog's per-block mass rows and keeps the recovered reference value
/// for block types the catalog cannot price.
pub fn blueprint_load(combat: &CombatCatalog, plan: &BlueprintData) -> u32 {
    crate::arena_messages::plan_mass(combat, plan)
        .round()
        .clamp(0.0, u32::MAX as f32) as u32
}

/// SQLite-backed room membership and pending-target state.
pub struct LobbyStore {
    connection: Connection,
}

impl LobbyStore {
    pub fn open(path: &Path) -> Result<Self, PlayerStoreError> {
        let connection = Connection::open(path).map_err(PlayerStoreError::Storage)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(PlayerStoreError::Storage)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS lobby_room_members (
                     player_id INTEGER PRIMARY KEY,
                     room_id   INTEGER NOT NULL,
                     ticket    BLOB NOT NULL CHECK (length(ticket) = 32),
                     joined_at INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS lobby_room_members_by_room
                     ON lobby_room_members (room_id);
                 CREATE TABLE IF NOT EXISTS lobby_pending_joins (
                     player_id INTEGER PRIMARY KEY,
                     room_id   INTEGER NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS lobby_room_watchers (
                     player_id INTEGER PRIMARY KEY,
                     room_id   INTEGER NOT NULL,
                     joined_at INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS lobby_room_watchers_by_room
                     ON lobby_room_watchers (room_id);
                 CREATE TABLE IF NOT EXISTS lobby_custom_rooms (
                     room_id         INTEGER PRIMARY KEY,
                     owner_id        INTEGER NOT NULL,
                     match_type      INTEGER NOT NULL,
                     scene_id        INTEGER NOT NULL,
                     max_player_num  INTEGER NOT NULL,
                     room_settings   TEXT NOT NULL,
                     ban_type_ids    TEXT NOT NULL,
                     created_at      INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS lobby_room_ready (
                     player_id INTEGER PRIMARY KEY,
                     ready     INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS lobby_room_seats (
                     player_id INTEGER PRIMARY KEY,
                     seat      INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS lobby_online_players (
                     player_id INTEGER PRIMARY KEY,
                     last_seen INTEGER NOT NULL
                 );",
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(Self { connection })
    }

    pub fn rooms(&self) -> Result<Vec<LobbyRoomStatus>, PlayerStoreError> {
        let mut counts = std::collections::BTreeMap::new();
        let mut statement = self
            .connection
            .prepare("SELECT room_id, COUNT(*) FROM lobby_room_members GROUP BY room_id")
            .map_err(PlayerStoreError::Storage)?;
        let rows = statement
            .query_map([], |row| {
                let room_id = row.get::<_, i64>(0)?;
                Ok((
                    u64::try_from(room_id).unwrap_or(u64::MAX),
                    row.get::<_, i64>(1)?.max(0) as usize,
                ))
            })
            .map_err(PlayerStoreError::Storage)?;
        for row in rows {
            let (room_id, players) = row.map_err(PlayerStoreError::Storage)?;
            counts.insert(room_id, players);
        }
        drop(statement);
        default_rooms()
            .into_iter()
            .map(|room| {
                let room = self.apply_capacity(room)?;
                let players = counts.get(&room.id).copied().unwrap_or(0);
                Ok(LobbyRoomStatus {
                    id: room.id,
                    name: room.name,
                    match_type: room.match_type,
                    mode_name: room.mode_name,
                    scene_id: room.scene_id,
                    players,
                    capacity: room.capacity,
                    load_limit: room.load_limit,
                    running: room.id == LOBBY_ROOM_ID || players > 0,
                })
            })
            .collect()
    }

    pub fn room(&self, id: u64) -> Result<Option<LobbyRoomStatus>, PlayerStoreError> {
        Ok(self.rooms()?.into_iter().find(|room| room.id == id))
    }

    pub fn join_pending(&self, player: PlayerId, room_id: u64) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "INSERT INTO lobby_pending_joins (player_id, room_id, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (player_id) DO UPDATE SET
                     room_id = excluded.room_id,
                     created_at = excluded.created_at",
                params![player.get(), room_id as i64, now_seconds() as i64],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    pub fn pending_room(&self, player: PlayerId) -> Result<Option<u64>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT room_id FROM lobby_pending_joins WHERE player_id = ?1",
                params![player.get()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(PlayerStoreError::Storage)?
            .map(|id| {
                u64::try_from(id).map_err(|_| {
                    PlayerStoreError::Storage(rusqlite::Error::IntegralValueOutOfRange(0, id))
                })
            })
            .transpose()
    }

    /// Consume the pending target exactly once. The game listener calls this
    /// immediately before selecting the room for a Game1200 request.
    pub fn take_pending_room(&self, player: PlayerId) -> Result<Option<u64>, PlayerStoreError> {
        let pending = self.pending_room(player)?;
        if pending.is_some() {
            self.connection
                .execute(
                    "DELETE FROM lobby_pending_joins WHERE player_id = ?1",
                    params![player.get()],
                )
                .map_err(PlayerStoreError::Storage)?;
        }
        Ok(pending)
    }

    pub fn enter_room(
        &self,
        player: PlayerId,
        ticket: &[u8; 32],
        room_id: u64,
    ) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "INSERT INTO lobby_room_members (player_id, room_id, ticket, joined_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (player_id) DO UPDATE SET
                     room_id = excluded.room_id,
                     ticket = excluded.ticket,
                     joined_at = excluded.joined_at",
                params![
                    player.get(),
                    room_id as i64,
                    ticket.as_slice(),
                    now_seconds() as i64
                ],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_ready WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_seats WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    /// Atomically admit a Game4831 waiting-room join without changing the
    /// automatic-match path, which may use several scenes for one mode.
    pub fn enter_waiting_room(
        &self,
        player: PlayerId,
        ticket: &[u8; 32],
        room_id: u64,
    ) -> Result<bool, PlayerStoreError> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(PlayerStoreError::Storage)?;
        let Some(room) = self.configured_room(room_id)? else {
            return Ok(false);
        };
        let already_member: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM lobby_room_members WHERE player_id=?1 AND room_id=?2)",
                params![player.get(), room_id as i64],
                |row| row.get(0),
            )
            .map_err(PlayerStoreError::Storage)?;
        if !already_member && let Some(capacity) = room.capacity {
            let count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM lobby_room_members WHERE room_id=?1",
                    params![room_id as i64],
                    |row| row.get(0),
                )
                .map_err(PlayerStoreError::Storage)?;
            if count >= capacity as i64 {
                return Ok(false);
            }
        }
        self.enter_room(player, ticket, room_id)?;
        tx.commit().map_err(PlayerStoreError::Storage)?;
        Ok(true)
    }

    pub fn leave_room(&self, player: PlayerId) -> Result<(), PlayerStoreError> {
        let room_id = self.member_room(player)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_members WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_ready WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_seats WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_custom_rooms
                 WHERE room_id NOT IN (SELECT room_id FROM lobby_room_members)
                   AND room_id NOT IN (SELECT room_id FROM lobby_room_watchers)",
                [],
            )
            .map_err(PlayerStoreError::Storage)?;
        if let Some(room_id) = room_id {
            self.connection
                .execute(
                    "UPDATE lobby_custom_rooms
                     SET owner_id = COALESCE(
                         (SELECT MIN(player_id) FROM lobby_room_members WHERE room_id = ?1),
                         owner_id)
                     WHERE room_id = ?1 AND owner_id = ?2",
                    params![room_id as i64, player.get()],
                )
                .map_err(PlayerStoreError::Storage)?;
        }
        Ok(())
    }

    pub fn members(&self, room_id: u64) -> Result<Vec<u64>, PlayerStoreError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT player_id FROM lobby_room_members WHERE room_id = ?1 ORDER BY player_id",
            )
            .map_err(PlayerStoreError::Storage)?;
        let rows = statement
            .query_map(params![room_id as i64], |row| row.get::<_, i64>(0))
            .map_err(PlayerStoreError::Storage)?;
        let mut members = Vec::new();
        for row in rows {
            let id = row.map_err(PlayerStoreError::Storage)?;
            if let Ok(id) = u64::try_from(id) {
                members.push(id);
            }
        }
        Ok(members)
    }

    /// Put one player in the room's native watch seat. The same player is
    /// removed from the playing-member table so room capacities and score
    /// rosters cannot count a spectator as a competitor.
    pub fn enter_watcher(&self, player: PlayerId, room_id: u64) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "INSERT INTO lobby_room_watchers (player_id, room_id, joined_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (player_id) DO UPDATE SET
                     room_id = excluded.room_id,
                     joined_at = excluded.joined_at",
                params![player.get(), room_id as i64, now_seconds() as i64],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_members WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_ready WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_room_seats WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "UPDATE lobby_custom_rooms
                 SET owner_id = COALESCE(
                     (SELECT MIN(player_id) FROM lobby_room_members WHERE room_id = ?1),
                     owner_id)
                 WHERE room_id = ?1 AND owner_id = ?2",
                params![room_id as i64, player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    pub fn leave_watcher(&self, player: PlayerId) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "DELETE FROM lobby_room_watchers WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        self.connection
            .execute(
                "DELETE FROM lobby_custom_rooms
                 WHERE room_id NOT IN (SELECT room_id FROM lobby_room_members)
                   AND room_id NOT IN (SELECT room_id FROM lobby_room_watchers)",
                [],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    pub fn watchers(&self, room_id: u64) -> Result<Vec<u64>, PlayerStoreError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT player_id FROM lobby_room_watchers
                 WHERE room_id = ?1 ORDER BY player_id",
            )
            .map_err(PlayerStoreError::Storage)?;
        let rows = statement
            .query_map(params![room_id as i64], |row| row.get::<_, i64>(0))
            .map_err(PlayerStoreError::Storage)?;
        let mut watchers = Vec::new();
        for row in rows {
            let id = row.map_err(PlayerStoreError::Storage)?;
            if let Ok(id) = u64::try_from(id) {
                watchers.push(id);
            }
        }
        Ok(watchers)
    }

    pub fn watcher_room(&self, player: PlayerId) -> Result<Option<u64>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT room_id FROM lobby_room_watchers WHERE player_id = ?1",
                params![player.get()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(PlayerStoreError::Storage)?
            .map(|id| {
                u64::try_from(id).map_err(|_| {
                    PlayerStoreError::Storage(rusqlite::Error::IntegralValueOutOfRange(0, id))
                })
            })
            .transpose()
    }

    pub fn member_room(&self, player: PlayerId) -> Result<Option<u64>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT room_id FROM lobby_room_members WHERE player_id = ?1",
                params![player.get()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(PlayerStoreError::Storage)?
            .map(|id| {
                u64::try_from(id).map_err(|_| {
                    PlayerStoreError::Storage(rusqlite::Error::IntegralValueOutOfRange(0, id))
                })
            })
            .transpose()
    }

    /// Allocate and store one native custom room. Custom rooms live in their
    /// own id range so they never alias the static lobby list (notably 600).
    pub fn create_custom_room(
        &self,
        owner: PlayerId,
        match_type: u16,
        max_player_num: u8,
        scene_id: u64,
        room_settings: &[(String, String)],
        ban_type_ids: &[u32],
    ) -> Result<LobbyRoom, PlayerStoreError> {
        let room_id = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(room_id), 100000) + 1 FROM lobby_custom_rooms",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(PlayerStoreError::Storage)?
            .max(100001) as u64;
        let room_settings = normalize_room_settings(match_type, room_settings);
        let settings = serde_json::to_string(&room_settings)
            .map_err(|_| PlayerStoreError::Storage(rusqlite::Error::InvalidQuery))?;
        let bans = serde_json::to_string(ban_type_ids)
            .map_err(|_| PlayerStoreError::Storage(rusqlite::Error::InvalidQuery))?;
        self.connection
            .execute(
                "INSERT INTO lobby_custom_rooms
                 (room_id, owner_id, match_type, scene_id, max_player_num,
                  room_settings, ban_type_ids, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    room_id as i64,
                    owner.get(),
                    i64::from(match_type),
                    scene_id as i64,
                    i64::from(max_player_num),
                    settings,
                    bans,
                    now_seconds() as i64
                ],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(LobbyRoom {
            id: room_id,
            name: "自定义房间",
            mode_name: "占点",
            match_type,
            scene_id,
            capacity: Some(usize::from(max_player_num)),
            load_limit: LOAD_LIMIT,
            created_at: now_seconds(),
        })
    }

    pub fn custom_room(&self, room_id: u64) -> Result<Option<LobbyRoom>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT match_type, scene_id, max_player_num, created_at
                 FROM lobby_custom_rooms WHERE room_id = ?1 AND match_type <> 0",
                params![room_id as i64],
                |row| {
                    Ok(LobbyRoom {
                        id: room_id,
                        name: "自定义房间",
                        mode_name: "占点",
                        match_type: row.get::<_, i64>(0)? as u16,
                        scene_id: row.get::<_, i64>(1)? as u64,
                        capacity: Some(row.get::<_, i64>(2)?.max(1) as usize),
                        load_limit: LOAD_LIMIT,
                        created_at: row.get::<_, i64>(3)? as u64,
                    })
                },
            )
            .optional()
            .map_err(PlayerStoreError::Storage)
    }

    pub fn room_lookup(&self, room_id: u64) -> Result<Option<LobbyRoom>, PlayerStoreError> {
        Ok(find_room(room_id).or(self.custom_room(room_id)?))
    }

    fn apply_capacity(&self, mut room: LobbyRoom) -> Result<LobbyRoom, PlayerStoreError> {
        let original = room.capacity.unwrap_or_else(|| {
            if crate::arena_infinite::is_infinite_arena(room.match_type) {
                crate::world::arena_room_capacity(room.match_type).unwrap_or(usize::MAX)
            } else {
                usize::MAX
            }
        });
        let configured =
            crate::room_capacity::effective_capacity(&self.connection, room.match_type, original)
                .map_err(PlayerStoreError::Storage)?;
        // Custom rooms remain bounded by the room owner's selected capacity.
        let capacity = if find_room(room.id).is_none() {
            configured.min(original)
        } else {
            configured
        };
        room.capacity = (capacity != usize::MAX).then_some(capacity);
        Ok(room)
    }

    /// Resolve a public or custom room with the current configured limit.
    pub fn configured_room(&self, room_id: u64) -> Result<Option<LobbyRoom>, PlayerStoreError> {
        self.room_lookup(room_id)?
            .map(|room| self.apply_capacity(room))
            .transpose()
    }

    /// Resolve the public entry for a mode with the same capacity policy.
    pub fn configured_room_for_match_type(
        &self,
        match_type: u16,
    ) -> Result<Option<LobbyRoom>, PlayerStoreError> {
        room_for_match_type(match_type)
            .map(|room| self.apply_capacity(room))
            .transpose()
    }

    pub fn set_ready(&self, player: PlayerId, ready: bool) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "INSERT INTO lobby_room_ready (player_id, ready) VALUES (?1, ?2)
                 ON CONFLICT (player_id) DO UPDATE SET ready = excluded.ready",
                params![player.get(), if ready { 1_i64 } else { 0_i64 }],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    pub fn is_ready(&self, player: PlayerId) -> Result<bool, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT ready FROM lobby_room_ready WHERE player_id = ?1",
                params![player.get()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|value| value.is_some_and(|ready| ready != 0))
            .map_err(PlayerStoreError::Storage)
    }

    pub fn set_seat(&self, player: PlayerId, seat: u64) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "INSERT INTO lobby_room_seats (player_id, seat) VALUES (?1, ?2)
                 ON CONFLICT (player_id) DO UPDATE SET seat = excluded.seat",
                params![player.get(), seat as i64],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    fn ordered_members(&self, room_id: u64) -> Result<Vec<u64>, PlayerStoreError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT m.player_id FROM lobby_room_members m
                 LEFT JOIN lobby_room_seats s ON s.player_id = m.player_id
                 WHERE m.room_id = ?1
                 ORDER BY COALESCE(s.seat, 1000000), m.player_id",
            )
            .map_err(PlayerStoreError::Storage)?;
        let rows = statement
            .query_map(params![room_id as i64], |row| row.get::<_, i64>(0))
            .map_err(PlayerStoreError::Storage)?;
        let mut members = Vec::new();
        for row in rows {
            let id = row.map_err(PlayerStoreError::Storage)?;
            if let Ok(id) = u64::try_from(id) {
                members.push(id);
            }
        }
        Ok(members)
    }

    pub fn snapshot(&self, room_id: u64) -> Result<Option<LobbyRoomSnapshot>, PlayerStoreError> {
        let Some(room) = self.configured_room(room_id)? else {
            return Ok(None);
        };
        let members = self.ordered_members(room_id)?;
        let watchers = self.watchers(room_id)?;
        let stored_owner = self
            .connection
            .query_row(
                "SELECT owner_id FROM lobby_custom_rooms WHERE room_id = ?1",
                params![room_id as i64],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(PlayerStoreError::Storage)?;
        let owner = stored_owner
            .and_then(|id| u64::try_from(id).ok())
            .filter(|id| *id != 0)
            .or_else(|| members.first().copied())
            .unwrap_or(0);
        let (room_settings, ban_type_ids) = self
            .connection
            .query_row(
                "SELECT room_settings, ban_type_ids FROM lobby_custom_rooms WHERE room_id = ?1",
                params![room_id as i64],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(PlayerStoreError::Storage)?
            .map(|(settings, bans)| {
                (
                    serde_json::from_str::<Vec<(String, String)>>(&settings).unwrap_or_default(),
                    serde_json::from_str::<Vec<u32>>(&bans).unwrap_or_default(),
                )
            })
            .unwrap_or_default();
        let room_settings = normalize_room_settings(room.match_type, &room_settings);
        Ok(Some(LobbyRoomSnapshot {
            room,
            owner,
            members,
            watchers,
            room_settings,
            ban_type_ids,
        }))
    }

    pub fn mark_online(&self, player: PlayerId) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "INSERT INTO lobby_online_players (player_id, last_seen)
                 VALUES (?1, ?2)
                 ON CONFLICT (player_id) DO UPDATE SET last_seen = excluded.last_seen",
                params![player.get(), now_seconds() as i64],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    pub fn mark_offline(&self, player: PlayerId) -> Result<(), PlayerStoreError> {
        self.connection
            .execute(
                "DELETE FROM lobby_online_players WHERE player_id = ?1",
                params![player.get()],
            )
            .map_err(PlayerStoreError::Storage)?;
        Ok(())
    }

    pub fn is_online(&self, player: PlayerId) -> Result<bool, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT 1 FROM lobby_online_players WHERE player_id = ?1",
                params![player.get()],
                |_| Ok(()),
            )
            .optional()
            .map(|value| value.is_some())
            .map_err(PlayerStoreError::Storage)
    }

    /// Remove memberships and online marks left by a previous server process.
    pub fn reset_runtime_state(&self) -> Result<(), PlayerStoreError> {
        self.connection
            .execute_batch(
                "DELETE FROM lobby_room_members;
                 DELETE FROM lobby_room_watchers;
                 DELETE FROM lobby_custom_rooms;
                 DELETE FROM lobby_room_ready;
                 DELETE FROM lobby_room_seats;
                 DELETE FROM lobby_online_players;",
            )
            .map_err(PlayerStoreError::Storage)
    }
}


