//! Live rooms, live chat and queued room commands for the admin console.
//!
//! The game runtime owns the real room and chat state and publishes it at
                                                                                 //! only reads that snapshot; a missing or broken snapshot yields empty lists and
//! `null` counters instead of invented data.
//!
//! Operator actions never touch a live room directly. Every write appends one
                                                                               //! actor) and answers `queued`; the runtime performs the action. Appends are
//! serialized by one process-wide lock and written as a complete line.

// Axum handlers return `Response` on error; the size is the framework type.
#![allow(clippy::result_large_err)]

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{AdminState, error, json_rejection, now_seconds};
use crate::admin_api::{MAX_PAGE, blocking, forbidden, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};
use crate::lobby_rooms::{LobbyRoomSnapshot, find_room as find_lobby_room};

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/admin/live", get(live_summary))
        .route("/admin/rooms", get(rooms))
        .route("/admin/rooms/locate", get(locate_player_room))
        .route("/admin/rooms/{id}", get(room_detail).delete(delete_room))
        .route("/admin/rooms/{id}/members", get(room_members_view))
        .route("/admin/rooms/{id}/kick", post(kick))
        .route("/admin/commands/{command_id}", get(command_status))
        .route("/admin/players/{guid}/force-spectate", post(force_spectate))
        .route("/admin/chat/messages", get(chat_messages))
        .route("/admin/chat/summary", get(chat_summary))
        .route("/admin/chat/invites", get(chat_invites))
}

// ------------------------------------------------------- command plumbing ----

/// Directory holding the runtime-facing files next to the live snapshot.
pub(crate) fn live_dir(state: &AdminState) -> PathBuf {
    state
        .live_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn group_outbox_path(state: &AdminState) -> PathBuf {
    live_dir(state).join("group-outbox.jsonl")
}

static FILE_LOCK: Mutex<()> = Mutex::new(());
static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Append one complete JSON line. The lock serializes concurrent handlers so a
/// reader never sees half a record; `create_dir_all` makes the live directory
/// before the first command.
pub(crate) fn append_json_line(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let guard = FILE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&line)?;
    file.flush()?;
    drop(guard);
    Ok(())
}

pub(crate) fn new_command_id() -> String {
    let mut raw = [0u8; 8];
    let counter = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    match getrandom::fill(&mut raw) {
        Ok(()) => raw.iter().map(|byte| format!("{byte:02x}")).collect(),
        Err(_) => format!("cmd-{}-{counter}", now_seconds()),
    }
}

fn command_json(kind: &str, payload: Value, actor: &str) -> Value {
    json!({
        "id": new_command_id(),
        "type": kind,
        "payload": payload,
        "created_at": now_seconds(),
        "actor": actor,
    })
}

/// Audit the intent, release the database lock, then append the runtime command.
/// An append failure is reported and may leave the audit entry in place.
async fn queue_command(
    state: &Arc<AdminState>,
    actor: &Actor,
    action: &str,
    target: String,
    detail: Value,
    command: Value,
) -> Result<Response, Response> {
    let database = Arc::clone(state);
    let commands = live_dir(state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    let action = action.to_owned();
    let queued = command.clone();
    blocking(move || -> Result<(), StoreError> {
        database.with_admin(|connection| {
            store::audit(
                connection,
                &actor_name,
                role,
                &action,
                &target,
                &detail,
                now_seconds(),
            )
        })?;
        append_json_line(&commands, &command).map_err(|_| StoreError::Io)
    })
    .await?
    .map_err(store_error)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "queued",
            "queued": true,
            "delivered": false,
            "command_id": queued["id"].clone(),
            "status_url": format!("/api/admin/commands/{}", queued["id"].as_str().unwrap_or_default()),
            "command": queued,
            "note": "命令已写入 work/live/admin-commands.jsonl，等待 live 运行时执行",
        })),
    )
        .into_response())
}

// ------------------------------------------------------- snapshot reading ----

struct LiveData {
    raw: Value,
    online: BTreeMap<i64, Value>,
    chat_total: Option<i64>,
    generated_at: Option<i64>,
}

impl LiveData {
    fn missing() -> Self {
        Self {
            raw: Value::Null,
            online: BTreeMap::new(),
            chat_total: None,
            generated_at: None,
        }
    }

    fn present(&self) -> bool {
        !self.raw.is_null()
    }

    fn rooms(&self) -> Vec<RoomEntry> {
        room_entries(&self.raw)
    }

    fn messages(&self) -> Vec<Value> {
        raw_messages(&self.raw)
            .iter()
            .map(normalize_message)
            .collect()
    }

    fn invites(&self) -> Vec<Value> {
        collect_invites(&self.raw)
    }
}

/// Read the snapshot once. A missing file or invalid JSON is reported as
/// "not present" so every endpoint stays a normal `200` response.
fn load_live(path: &Path) -> LiveData {
    let raw = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object);
    let Some(raw) = raw else {
        return LiveData::missing();
    };
    let (online, chat_total) = store::parse_live(&raw)
        .map(|snapshot| (snapshot.online, snapshot.chat_total))
        .unwrap_or_default();
    LiveData {
        chat_total,
        generated_at: raw.get("generated_at").and_then(seconds_of),
        online,
        raw,
    }
}

fn id_of(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// The runtime writes millisecond timestamps; the panel speaks seconds.
fn seconds_of(value: &Value) -> Option<i64> {
    let raw = id_of(value)?;
    Some(if raw > 100_000_000_000 {
        raw / 1000
    } else {
        raw
    })
}

fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn field<'a>(item: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| item.get(*key))
        .filter(|value| !value.is_null())
}

fn text_field(item: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| item.get(*key).and_then(text_of))
}

fn normalize_kind(raw: Option<String>, fallback: Option<&str>) -> String {
    match raw.map(|text| text.to_ascii_lowercase()) {
        Some(text) if text.contains("lobby") || text.contains("hall") => "lobby".to_owned(),
        Some(text)
            if text.contains("match") || text.contains("battle") || text.contains("game") =>
        {
            "match".to_owned()
        }
        Some(text) => text,
        None => fallback.unwrap_or("match").to_owned(),
    }
}

fn normalize_channel(raw: &str) -> String {
    let text = raw.to_ascii_lowercase();
    if text.contains("public")
        || text.contains("world")
        || text.contains("global")
        || text.contains("lobby")
    {
        "public".to_owned()
    } else if text.contains("room") || text.contains("match") || text.contains("scene") {
        "room".to_owned()
    } else if text.contains("friend") || text.contains("private") {
        "friend".to_owned()
    } else {
        text
    }
}

/// Members as `(player id, room-member object)`. The runtime publishes objects
/// with `guid`, `name`, `team` and `hp`; bare id arrays stay supported.
fn room_members(room: &Value) -> Vec<(i64, Option<Value>)> {
    let mut members = Vec::new();
    for key in ["members", "player_ids", "players", "guids"] {
        let Some(items) = room.get(key).and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            if let Some(id) = id_of(item) {
                members.push((id, None));
            } else if let Some(id) = field(item, &["player_id", "id", "guid"]).and_then(id_of) {
                members.push((id, Some(item.clone())));
            }
        }
        if !members.is_empty() {
            break;
        }
    }
    members
}

fn member_ids(room: &Value) -> Vec<i64> {
    room_members(room).into_iter().map(|(id, _)| id).collect()
}

struct RoomEntry {
    id: i64,
    kind: String,
    raw: Value,
}

fn room_entries(raw: &Value) -> Vec<RoomEntry> {
    let mut rooms = Vec::new();
    if let Some(items) = raw.get("rooms").and_then(Value::as_array) {
        for item in items {
            if let Some(entry) = room_entry(item, None) {
                rooms.push(entry);
            }
        }
    }
    for (key, kind) in [("match_rooms", "match"), ("lobby_rooms", "lobby")] {
        if let Some(items) = raw.get(key).and_then(Value::as_array) {
            for item in items {
                if let Some(entry) = room_entry(item, Some(kind)) {
                    rooms.push(entry);
                }
            }
        }
    }
    rooms
}

fn room_entry(item: &Value, fallback_kind: Option<&str>) -> Option<RoomEntry> {
    let id = field(item, &["room_id", "id", "number", "code"]).and_then(id_of)?;
    let explicit_kind = text_field(item, &["kind", "room_type", "type"]);
    let mode_kind = text_field(item, &["mode"]).map(|mode| normalize_kind(Some(mode), None));
    let kind = match explicit_kind {
        Some(raw) => normalize_kind(Some(raw), fallback_kind),
        None if mode_kind.as_deref() == Some("lobby") => "lobby".to_owned(),
        None => fallback_kind
            .or(mode_kind.as_deref().filter(|kind| *kind == "match"))
            .unwrap_or("unknown")
            .to_owned(),
    };
    Some(RoomEntry {
        id,
        kind,
        raw: item.clone(),
    })
}

/// Fixed rooms appear while occupied. Empty custom rooms remain visible.
fn lobby_room_entry(id: i64, is_custom: bool, snapshot: LobbyRoomSnapshot) -> Option<RoomEntry> {
    if !is_custom && snapshot.members.is_empty() && snapshot.watchers.is_empty() {
        return None;
    }
    let system = find_lobby_room(id as u64).is_some();
    let mut members = snapshot
        .members
        .iter()
        .map(|guid| json!({ "guid": guid, "player_id": guid, "watcher": false }))
        .collect::<Vec<_>>();
    members.extend(
        snapshot
            .watchers
            .iter()
            .map(|guid| json!({ "guid": guid, "player_id": guid, "watcher": true })),
    );
    let raw = json!({
        "room_id": id,
        "id": id,
        "kind": "lobby",
        "namespace": format!("lobby:{id}"),
        "name": snapshot.room.name,
        "mode": "lobby",
        "match_type": snapshot.room.match_type,
        "scene": snapshot.room.scene_id,
        "capacity": snapshot.room.capacity,
        "load_limit": snapshot.room.load_limit,
        "created_at": snapshot.room.created_at,
        "owner_id": snapshot.owner,
        "system": system,
        "deletable": !system,
        "members": members,
    });
    Some(RoomEntry {
        id,
        kind: "lobby".to_owned(),
        raw,
    })
}

/// Read IDs and snapshots in separate lock scopes. In embedded mode the two
/// stores may share a database mutex, so neither closure may call the other.
fn live_lobby_room_entries(state: &AdminState) -> Result<Vec<RoomEntry>, ()> {
    // External mode opens LobbyStore here to initialize fresh lobby tables.
    // Embedded mode already owns an initialized lobby and needs no extra lock.
    if state.embedded_storage.is_none() {
        state.with_lobby(|_| Ok(())).map_err(|_| ())?;
    }
    let (custom, ids) = state
        .with_admin(|connection| -> Result<_, StoreError> {
            let mut custom = BTreeSet::new();
            let mut ids = BTreeSet::new();
            for (sql, is_custom) in [
                (
                    "SELECT room_id FROM lobby_custom_rooms ORDER BY room_id",
                    true,
                ),
                (
                    "SELECT room_id FROM lobby_room_members ORDER BY room_id",
                    false,
                ),
                (
                    "SELECT room_id FROM lobby_room_watchers ORDER BY room_id",
                    false,
                ),
            ] {
                let mut statement = connection.prepare(sql)?;
                let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
                for row in rows {
                    let id = row?;
                    if is_custom {
                        custom.insert(id);
                    }
                    ids.insert(id);
                }
            }
            Ok((custom, ids))
        })
        .map_err(|_| ())?;
    state
        .with_lobby(|lobby| {
            let mut rooms = Vec::new();
            for id in ids {
                if let Some(snapshot) = lobby.snapshot(id as u64)?
                    && let Some(entry) = lobby_room_entry(id, custom.contains(&id), snapshot)
                {
                    rooms.push(entry);
                }
            }
            Ok(rooms)
        })
        .map_err(|_| ())
}

async fn rooms_without_duplicate_entries(
    state: &Arc<AdminState>,
    data: &LiveData,
) -> Result<Vec<RoomEntry>, Response> {
    let database = Arc::clone(state);
    let lobby = blocking(move || live_lobby_room_entries(&database))
        .await?
        .map_err(|_| live_storage_error())?;
    Ok(merge_room_entries(data.rooms(), lobby))
}

fn merge_room_entries(mut rooms: Vec<RoomEntry>, lobby_rooms: Vec<RoomEntry>) -> Vec<RoomEntry> {
    let lobby_ids = lobby_rooms
        .iter()
        .map(|room| room.id)
        .collect::<std::collections::BTreeSet<_>>();
    rooms.retain(|room| room.kind != "lobby" || !lobby_ids.contains(&room.id));
    rooms.extend(lobby_rooms);
    rooms
}

/// The room assigned to a player. Lobby membership comes from SQLite and
/// therefore survives the player going offline, while a live match room wins
/// when the same numeric room id exists in both namespaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlayerRoom {
    pub(crate) room_id: i64,
    pub(crate) kind: Option<String>,
}

pub(crate) struct LiveView {
    data: LiveData,
    rooms: Vec<RoomEntry>,
    player_rooms: BTreeMap<i64, PlayerRoom>,
}

impl LiveView {
    pub(crate) fn generated_at(&self) -> Option<i64> {
        self.data.generated_at
    }

    pub(crate) fn is_fresh(&self, now: i64) -> bool {
        self.data
            .generated_at
            .and_then(|timestamp| now.checked_sub(timestamp))
            .is_some_and(|age| (0..=10).contains(&age))
    }

    pub(crate) fn online_count(&self) -> usize {
        self.data.online.len()
    }

    pub(crate) fn chat_total(&self) -> Option<i64> {
        self.data.chat_total
    }

    pub(crate) fn is_online(&self, player_id: i64) -> bool {
        self.data.online.contains_key(&player_id)
    }

    pub(crate) fn room_count(&self) -> usize {
        self.rooms.len()
    }

    pub(crate) fn rooms_of_kind(&self, kind: &str) -> usize {
        self.rooms.iter().filter(|room| room.kind == kind).count()
    }

    pub(crate) fn not_in_room(&self) -> usize {
        self.data
            .online
            .keys()
            .filter(|player_id| !self.player_rooms.contains_key(player_id))
            .count()
    }

    pub(crate) fn player_room(&self, player_id: i64) -> Option<&PlayerRoom> {
        self.player_rooms.get(&player_id)
    }
}

fn room_catalog_with_lobby(
    raw: &Value,
    lobby_rooms: Vec<RoomEntry>,
    online: &BTreeMap<i64, Value>,
) -> (Vec<RoomEntry>, BTreeMap<i64, PlayerRoom>) {
    if raw.is_null() {
        return (Vec::new(), BTreeMap::new());
    }
    let rooms = merge_room_entries(room_entries(raw), lobby_rooms);
    let mut player_rooms: BTreeMap<i64, PlayerRoom> = BTreeMap::new();
    for room in &rooms {
        let kind = match room.kind.as_str() {
            "lobby" => Some("lobby"),
            "match" => Some("match"),
            _ => None,
        };
        for player_id in member_ids(&room.raw) {
            let replace = match player_rooms.get(&player_id) {
                None => true,
                Some(existing) => match (existing.kind.as_deref(), kind) {
                    (Some("match"), _) => false,
                    (Some("lobby"), Some("match")) => true,
                    (Some(_), _) => false,
                    (None, Some(_)) => true,
                    (None, None) => false,
                },
            };
            if replace {
                player_rooms.insert(
                    player_id,
                    PlayerRoom {
                        room_id: room.id,
                        kind: kind.map(str::to_owned),
                    },
                );
            }
        }
    }
    for (player_id, entry) in online {
        if player_rooms.contains_key(player_id) {
            continue;
        }
        let Some(room_id) = entry.get("room_id").and_then(id_of) else {
            continue;
        };
        let mut matching = rooms.iter().filter(|room| room.id == room_id);
        let kind = matching
            .next()
            .and_then(|room| match room.kind.as_str() {
                "match" => Some("match"),
                "lobby" => Some("lobby"),
                _ => None,
            })
            .filter(|kind| matching.all(|room| room.kind == *kind))
            .map(str::to_owned);
        player_rooms.insert(*player_id, PlayerRoom { room_id, kind });
    }
    (rooms, player_rooms)
}

/// Load the snapshot once and build the canonical room/player index on the
/// blocking pool. Both the legacy overview and the live admin API use this
/// same view so their statistics cannot drift.
pub(crate) async fn live_view(state: &Arc<AdminState>) -> Result<LiveView, Response> {
    let state = Arc::clone(state);
    blocking(move || -> Result<_, ()> {
        let data = load_live(&state.live_path);
        let lobby = if data.raw.is_null() {
            Vec::new()
        } else {
            live_lobby_room_entries(&state)?
        };
        let (rooms, player_rooms) = room_catalog_with_lobby(&data.raw, lobby, &data.online);
        Ok(LiveView {
            data,
            rooms,
            player_rooms,
        })
    })
    .await?
    .map_err(|_| live_storage_error())
}

fn live_storage_error() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "live_storage_unavailable",
        "live room storage is unavailable",
    )
}

fn select_room(
    rooms: &[RoomEntry],
    id: i64,
    kind: Option<&str>,
    guid: Option<i64>,
) -> Result<usize, Response> {
    let candidates = rooms
        .iter()
        .enumerate()
        .filter(|(_, room)| room.id == id && kind.is_none_or(|kind| room.kind == kind))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Err(error(
            StatusCode::NOT_FOUND,
            "room_not_found",
            "room not found",
        ));
    }
    if candidates.len() == 1 {
        return Ok(candidates[0].0);
    }
    if let Some(guid) = guid {
        let members = candidates
            .iter()
            .filter(|(_, room)| member_ids(&room.raw).contains(&guid))
            .collect::<Vec<_>>();
        if members.len() == 1 {
            return Ok(members[0].0);
        }
        if members.is_empty() {
            return Err(error(
                StatusCode::NOT_FOUND,
                "member_not_found",
                "player is not in this room",
            ));
        }
    }
    let namespaces = candidates
        .iter()
        .map(|(_, room)| format!("{}:{}", room.kind, room.id))
        .collect::<Vec<_>>()
        .join(", ");
    Err(error(
        StatusCode::CONFLICT,
        "ambiguous_room",
        &format!("room number exists in multiple namespaces ({namespaces}); specify kind"),
    ))
}

async fn player_names(state: &Arc<AdminState>) -> Result<BTreeMap<i64, String>, Response> {
    let database = Arc::clone(state);
    blocking(move || {
        database.with_admin(|connection| -> Result<_, StoreError> {
            let mut statement = connection.prepare("SELECT id, name FROM players")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            Ok(rows.collect::<Result<BTreeMap<_, _>, _>>()?)
        })
    })
    .await?
    .map_err(store_error)
}

fn member_name(
    id: i64,
    online: &BTreeMap<i64, Value>,
    names: &BTreeMap<i64, String>,
) -> Option<String> {
    online
        .get(&id)
        .and_then(|entry| text_field(entry, &["name", "player_name", "nickname", "display_name"]))
        .or_else(|| names.get(&id).cloned())
}

fn member_json(
    id: i64,
    extra: Option<&Value>,
    online: &BTreeMap<i64, Value>,
    names: &BTreeMap<i64, String>,
) -> Value {
    let entry = online.get(&id);
    let name = extra
        .and_then(|extra| text_field(extra, &["name", "player_name", "nickname"]))
        .or_else(|| member_name(id, online, names));
    json!({
        "guid": id.to_string(),
        "player_id": id,
        "name": name,
        "online": entry.is_some(),
        "entered": extra.and_then(|extra| extra.get("entered").cloned()).unwrap_or(Value::Null),
        "level": entry
            .and_then(|entry| entry.get("level").cloned())
            .or_else(|| extra.and_then(|extra| extra.get("level").cloned()))
            .unwrap_or(Value::Null),
        "team": extra
            .and_then(|extra| extra.get("team").cloned())
            .or_else(|| entry.and_then(|entry| entry.get("team").cloned()))
            .unwrap_or(Value::Null),
        "hp": extra.and_then(|extra| extra.get("hp").cloned()).unwrap_or(Value::Null),
        "watcher": extra
            .and_then(|extra| extra.get("watcher"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn room_json(
    room: &RoomEntry,
    online: &BTreeMap<i64, Value>,
    names: &BTreeMap<i64, String>,
) -> Value {
    let members = room_members(&room.raw)
        .into_iter()
        .map(|(id, extra)| member_json(id, extra.as_ref(), online, names))
        .collect::<Vec<_>>();
    let system = room.kind == "lobby"
        && u64::try_from(room.id)
            .ok()
            .and_then(find_lobby_room)
            .is_some();
    json!({
        "id": room.id,
        "room_id": room.id,
        "code": room.id.to_string(),
        "kind": room.kind,
        "namespace": format!("{}:{}", room.kind, room.id),
        "system": system,
        "deletable": !system,
        "delete_block_reason": system.then_some("固定系统房间只能清空成员，不能删除房间本身"),
        "name": text_field(&room.raw, &["name", "title", "label"]),
        "mode": text_field(&room.raw, &["mode", "game_mode", "scene_mode", "match_type"]),
        "scene": text_field(&room.raw, &["scene", "map", "scene_name"]),
        "capacity": room.raw.get("capacity").cloned().unwrap_or(Value::Null),
        "created_at": room.raw.get("created_at").cloned().unwrap_or(Value::Null),
        "player_count": members.len(),
        "members": members,
    })
}

fn room_matches(
    room: &RoomEntry,
    needle: &str,
    online: &BTreeMap<i64, Value>,
    names: &BTreeMap<i64, String>,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    let id_text = room.id.to_string();
    if id_text == needle
        || id_text.starts_with(needle)
        || format!("{}:{id_text}", room.kind) == needle
    {
        return true;
    }
    for key in [
        "name",
        "title",
        "label",
        "mode",
        "game_mode",
        "match_type",
        "scene",
        "map",
    ] {
        if text_field(&room.raw, &[key])
            .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
        {
            return true;
        }
    }
    member_ids(&room.raw).into_iter().any(|id| {
        id.to_string() == needle
            || member_name(id, online, names)
                .is_some_and(|name| name.to_ascii_lowercase().contains(needle))
    })
}

fn raw_messages(raw: &Value) -> &[Value] {
    for key in ["recent_messages", "chat_messages", "messages"] {
        if let Some(items) = raw.get(key).and_then(Value::as_array) {
            return items;
        }
    }
    if let Some(chat) = raw.get("chat") {
        if let Some(items) = chat.as_array() {
            return items;
        }
        for key in ["messages", "items", "recent"] {
            if let Some(items) = chat.get(key).and_then(Value::as_array) {
                return items;
            }
        }
    }
    &[]
}

fn invite_object(item: &Value) -> Option<Value> {
    let nested = item.get("invite").filter(|value| value.is_object());
    let source = nested.unwrap_or(item);
    let room_id = field(source, &["room_id", "room"])
        .and_then(id_of)
        .or_else(|| field(item, &["room_id", "room"]).and_then(id_of));
    let room_code = text_field(source, &["room_code", "code", "room_no"])
        .or_else(|| room_id.map(|id| id.to_string()));
    if room_id.is_none() && room_code.is_none() {
        return None;
    }
    Some(json!({
        "room_id": room_id,
        "room_code": room_code,
        "mode": text_field(source, &["mode", "kind"]),
    }))
}

fn normalize_message(item: &Value) -> Value {
    let channel = normalize_channel(
        &text_field(item, &["channel", "scope"]).unwrap_or_else(|| "public".to_owned()),
    );
    json!({
        "id": field(item, &["id", "message_id"]).and_then(text_of),
        "channel": channel,
        "room_id": field(item, &["room_id", "room"]).and_then(id_of),
        "sender_guid": field(
            item,
            &["sender_guid", "player_id", "from", "sender", "guid", "player"],
        )
        .and_then(text_of),
        "sender_name": text_field(
            item,
            &["sender_name", "player_name", "from_name", "name", "nickname"],
        ),
        "body": text_field(item, &["body", "text", "content", "message"]),
        "kind": text_field(item, &["kind", "type"]),
        "visibility": text_field(item, &["visibility"]),
        "created_at": field(item, &["created_at", "time", "timestamp", "ts"]).and_then(seconds_of),
        "invite": invite_object(item),
    })
}

fn normalize_invite(item: &Value) -> Value {
    let nested = item.get("invite").filter(|value| value.is_object());
    let source = nested.unwrap_or(item);
    let invite = invite_object(item).unwrap_or(Value::Null);
    json!({
        "id": field(item, &["id", "message_id"]).and_then(text_of),
        "channel": normalize_channel(
            &text_field(item, &["channel", "scope"]).unwrap_or_else(|| "public".to_owned()),
        ),
        "sender_guid": field(
            item,
            &["sender_guid", "player_id", "from", "sender", "guid", "player"],
        )
        .and_then(text_of),
        "sender_name": text_field(
            item,
            &["sender_name", "player_name", "from_name", "name", "nickname"],
        ),
        "room_id": invite.get("room_id").cloned().unwrap_or(Value::Null),
        "room_code": invite.get("room_code").cloned().unwrap_or(Value::Null),
        "mode": text_field(source, &["mode", "game_mode"])
            .or_else(|| invite.get("mode").and_then(text_of)),
        "body": text_field(item, &["body", "text", "content", "message"]),
        "created_at": field(item, &["created_at", "time", "timestamp", "ts"]).and_then(seconds_of),
    })
}

fn collect_invites(raw: &Value) -> Vec<Value> {
    let mut invites = Vec::new();
    for key in ["invites", "chat_invites", "room_invites"] {
        if let Some(items) = raw.get(key).and_then(Value::as_array) {
            invites.extend(items.iter().map(normalize_invite));
        }
    }
    for item in raw_messages(raw) {
        let kind = text_field(item, &["kind", "type"]).unwrap_or_default();
        if kind.eq_ignore_ascii_case("invite") || item.get("invite").is_some_and(Value::is_object) {
            invites.push(normalize_invite(item));
        }
    }
    invites.sort_by_key(|invite| {
        Reverse(
            invite
                .get("created_at")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        )
    });
    invites
}

fn day_start(now: i64) -> i64 {
    now - now.rem_euclid(86_400)
}

fn channel_distribution(messages: &[Value]) -> BTreeMap<String, usize> {
    let mut channels = BTreeMap::new();
    for message in messages {
        let channel = message["channel"].as_str().unwrap_or("public").to_owned();
        *channels.entry(channel).or_insert(0usize) += 1;
    }
    channels
}

fn messages_today(messages: &[Value]) -> usize {
    let start = day_start(now_seconds());
    messages
        .iter()
        .filter(|message| {
            message["created_at"]
                .as_i64()
                .is_some_and(|created| created >= start)
        })
        .count()
}

fn parse_room_id(raw: &str) -> Result<i64, Response> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "room_not_found", "room not found"))
}

fn parse_guid(raw: &Value) -> Result<i64, Response> {
    id_of(raw).filter(|id| *id > 0).ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "guid must be a player id",
        )
    })
}

fn clean_reason(raw: Option<String>, required: bool) -> Result<String, Response> {
    let reason = raw.unwrap_or_default().trim().to_owned();
    let length = reason.chars().count();
    if reason.chars().any(char::is_control) || length > 200 || (required && length == 0) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "reason must be 1..=200 printable characters",
        ));
    }
    Ok(reason)
}

// ------------------------------------------------------------- endpoints ----

#[derive(Deserialize)]
struct RoomsQuery {
    q: Option<String>,
    query: Option<String>,
    kind: Option<String>,
    mode: Option<String>,
}

#[derive(Deserialize)]
struct RoomQuery {
    kind: Option<String>,
}

fn query_kind(raw: Option<String>) -> Result<Option<String>, Response> {
    let Some(kind) = raw else {
        return Ok(None);
    };
    let kind = kind.trim().to_ascii_lowercase();
    if kind.is_empty() {
        return Ok(None);
    }
    if kind == "match" || kind == "lobby" {
        return Ok(Some(kind));
    }
    Err(error(
        StatusCode::BAD_REQUEST,
        "bad_request",
        "kind must be match or lobby",
    ))
}

struct ResolvedRoom {
    room: Value,
    live_snapshot: bool,
    generated_at: Option<i64>,
}

/// Resolve one room from the same live snapshot for detail and member reads.
async fn resolve_room(
    state: &Arc<AdminState>,
    room_id: i64,
    kind: Option<&str>,
) -> Result<ResolvedRoom, Response> {
    let data = load_live(&state.live_path);
    let rooms = rooms_without_duplicate_entries(state, &data).await?;
    let index = select_room(&rooms, room_id, kind, None)?;
    let names = player_names(state).await?;
    Ok(ResolvedRoom {
        room: room_json(&rooms[index], &data.online, &names),
        live_snapshot: data.present(),
        generated_at: data.generated_at,
    })
}

#[derive(Deserialize)]
struct ChatQuery {
    q: Option<String>,
    query: Option<String>,
    channel: Option<String>,
    scope: Option<String>,
    limit: Option<u32>,
}

fn chat_limit(limit: Option<u32>) -> Result<usize, Response> {
    let limit = limit.unwrap_or(50);
    if limit == 0 || limit > MAX_PAGE {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "limit must be 1..=200",
        ));
    }
    Ok(limit as usize)
}

/// `GET /api/admin/live` — totals for the panel header.
async fn live_summary(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("live overview"));
    }
    let view = live_view(&state).await?;
    let data = &view.data;
    let database = Arc::clone(&state);
    let players_total = blocking(move || {
        database.with_admin(|connection| -> Result<u64, StoreError> {
            Ok(store::search_players(connection, None, false, 0, 1)?.1)
        })
    })
    .await?
    .map_err(store_error)?;
    let messages = data.messages();
    let invites = data.invites();
    let live = view.is_fresh(now_seconds());
    let match_rooms = view.rooms_of_kind("match");
    let lobby_rooms = view.rooms_of_kind("lobby");
    let not_in_room = view.not_in_room();
    let chat_total = if live {
        data.chat_total.or(Some(messages.len() as i64))
    } else {
        None
    };
    let mut body = json!({
        "generated_at": data.generated_at,
        "live_snapshot": live,
        "players": {
            "total": players_total,
            "online": live.then_some(view.online_count()),
            "rooms": live.then_some(view.room_count()),
            "not_in_room": live.then_some(not_in_room),
        },
        "rooms": {
            "total": live.then_some(view.room_count()),
            "match": live.then_some(match_rooms),
            "lobby": live.then_some(lobby_rooms),
            "other": live.then_some(view.room_count() - match_rooms - lobby_rooms),
        },
        "chat": {
            "total": chat_total,
            "today": live.then(|| messages_today(&messages)),
            "channels": channel_distribution(&messages),
            "invites": live.then_some(invites.len()),
        },
    });
    if !live {
        body["players"]["note"] = json!("live 快照缺失或已过期，在线/房间统计不可用");
        body["chat"]["note"] = json!("live 快照缺失或已过期，聊天统计不可用");
    }
    Ok(Json(body))
}

/// `GET /api/admin/rooms?q=&kind=|mode=` — room number or player search.
async fn rooms(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<RoomsQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("rooms"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let needle = query
        .q
        .or(query.query)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let kind = query
        .kind
        .or(query.mode)
        .filter(|kind| !kind.trim().is_empty())
        .map(|kind| normalize_kind(Some(kind), None));
    let data = load_live(&state.live_path);
    let names = player_names(&state).await?;
    let rooms = rooms_without_duplicate_entries(&state, &data).await?;
    let mut items = Vec::new();
    for room in rooms {
        if kind.as_ref().is_some_and(|kind| &room.kind != kind) {
            continue;
        }
        if !room_matches(&room, &needle, &data.online, &names) {
            continue;
        }
        items.push(room_json(&room, &data.online, &names));
    }
    Ok(Json(json!({
        "items": items,
        "total": items.len(),
        "live_snapshot": data.present(),
        "generated_at": data.generated_at,
    })))
}

#[derive(Deserialize)]
struct LocateQuery {
    q: Option<String>,
    query: Option<String>,
}

fn rooms_for_player(rooms: &[RoomEntry], guid: i64) -> Vec<usize> {
    let found = rooms
        .iter()
        .enumerate()
        .filter(|(_, room)| member_ids(&room.raw).contains(&guid))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let playing = found
        .iter()
        .copied()
        .filter(|index| rooms[*index].kind == "match")
        .collect::<Vec<_>>();
    if playing.is_empty() { found } else { playing }
}

/// `GET /api/admin/rooms/locate?query=` — find a player's real room.
async fn locate_player_room(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<LocateQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("room location"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let needle = query
        .q
        .or(query.query)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if needle.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "player id or name is required",
        ));
    }
    let data = load_live(&state.live_path);
    let names = player_names(&state).await?;
    let mut candidates = needle
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .map(|id| vec![id])
        .unwrap_or_default();
    if candidates.is_empty() {
        let expected = needle.to_ascii_lowercase();
        candidates.extend(
            names
                .iter()
                .filter(|(_, name)| name.trim().to_ascii_lowercase() == expected)
                .map(|(id, _)| *id),
        );
        candidates.extend(
            data.online
                .iter()
                .filter(|(_, entry)| {
                    text_field(entry, &["name", "player_name", "nickname", "display_name"])
                        .is_some_and(|name| name.to_ascii_lowercase() == expected)
                })
                .map(|(id, _)| *id),
        );
        candidates.sort_unstable();
        candidates.dedup();
    }
    if candidates.is_empty() {
        return Err(error(
            StatusCode::NOT_FOUND,
            "player_not_found",
            "player not found",
        ));
    }

    let rooms = rooms_without_duplicate_entries(&state, &data).await?;
    let mut located = BTreeMap::new();
    for guid in candidates {
        for index in rooms_for_player(&rooms, guid) {
            located
                .entry((rooms[index].kind.clone(), rooms[index].id))
                .or_insert((index, guid));
        }
    }
    if located.is_empty() {
        return Err(error(
            StatusCode::NOT_FOUND,
            "player_room_not_found",
            "player is not in a room",
        ));
    }
    if located.len() > 1 {
        let rooms = located
            .keys()
            .map(|(kind, id)| format!("{kind}:{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(error(
            StatusCode::CONFLICT,
            "ambiguous_player_room",
            &format!("multiple players or rooms match ({rooms}); use a player id"),
        ));
    }
    let ((kind, room_id), (index, guid)) = located
        .into_iter()
        .next()
        .expect("one room was checked above");
    let mut body = room_json(&rooms[index], &data.online, &names);
    body["matched_player_id"] = json!(guid);
    body["matched_player_name"] = names.get(&guid).cloned().map_or(Value::Null, Value::String);
    body["namespace"] = json!(format!("{kind}:{room_id}"));
    Ok(Json(body))
}

/// `GET /api/admin/rooms/{id}?kind=` — one room with its member details.
async fn room_detail(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    query: Result<Query<RoomQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("rooms"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let room_id = parse_room_id(&raw_id)?;
    let kind = query_kind(query.kind)?;
    let resolved = resolve_room(&state, room_id, kind.as_deref()).await?;
    let room = resolved.room;
    Ok(Json(json!({
        "room": room.clone(),
        "members": room["members"].clone(),
        "player_count": room["player_count"].clone(),
        "live_snapshot": resolved.live_snapshot,
        "generated_at": resolved.generated_at,
    })))
}

/// `GET /api/admin/rooms/{id}/members?kind=` — members from the live room.
async fn room_members_view(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    query: Result<Query<RoomQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("room members"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let room_id = parse_room_id(&raw_id)?;
    let kind = query_kind(query.kind)?;
    let resolved = resolve_room(&state, room_id, kind.as_deref()).await?;
    let room = resolved.room;
    Ok(Json(json!({
        "room_id": room["room_id"].clone(),
        "kind": room["kind"].clone(),
        "members": room["members"].clone(),
        "player_count": room["player_count"].clone(),
        "live_snapshot": resolved.live_snapshot,
        "generated_at": resolved.generated_at,
    })))
}

/// `GET /api/admin/commands/{command_id}` — did the live runtime execute it?
///
                                                                                  /// (`live_snapshot::CommandResult`); a command that is only present in
/// `admin-commands.jsonl` is still queued. Ids are compared as whole strings,
/// never by prefix.
async fn command_status(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("room commands"));
    }
    let command_id = raw_id.trim();
    if command_id.is_empty() || command_id.len() > 128 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid command id",
        ));
    }
    let dir = live_dir(&state);
    if let Some(record) = find_jsonl_record(&dir.join("admin-command-results.jsonl"), command_id) {
        let ok = record.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let message = record
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                record
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                if ok {
                    "运行时已执行该命令".to_owned()
                } else {
                    "运行时执行该命令失败".to_owned()
                }
            });
        return Ok(Json(json!({
            "id": command_id,
            "status": if ok { "ok" } else { "failed" },
            "delivered": true,
            "ok": ok,
            "message": message,
            "type": record.get("type").cloned(),
            "created_at": record.get("created_at").cloned(),
            "result": record,
        })));
    }
    if let Some(command) = find_jsonl_record(&dir.join("admin-commands.jsonl"), command_id) {
        return Ok(Json(json!({
            "id": command_id,
            "status": "queued",
            "delivered": false,
            "message": "命令已排队，运行时尚未确认执行",
            "type": command.get("type").cloned(),
            "created_at": command.get("created_at").cloned(),
            "result": Value::Null,
        })));
    }
    Err(error(
        StatusCode::NOT_FOUND,
        "command_not_found",
        "command not found",
    ))
}

/// Last JSONL record whose `id` field equals `command_id` exactly.
fn find_jsonl_record(path: &Path, command_id: &str) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|record| record.get("id").and_then(Value::as_str) == Some(command_id))
        .next_back()
}

#[derive(Deserialize)]
struct KickBody {
    guid: Option<Value>,
    player_id: Option<Value>,
    reason: Option<String>,
}

/// `POST /api/admin/rooms/{id}/kick` — queue one `kick` command.
async fn kick(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    query: Result<Query<RoomQuery>, QueryRejection>,
    body: Result<Json<KickBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("room moderation"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let Json(body) = body.map_err(json_rejection)?;
    let room_id = parse_room_id(&raw_id)?;
    let kind = query_kind(query.kind)?;
    let raw_guid = body
        .guid
        .as_ref()
        .or(body.player_id.as_ref())
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "bad_request", "guid is required"))?;
    let guid = parse_guid(raw_guid)?;
    let reason = clean_reason(body.reason, true)?;
    let data = load_live(&state.live_path);
    let rooms = rooms_without_duplicate_entries(&state, &data).await?;
    let index = select_room(&rooms, room_id, kind.as_deref(), Some(guid))?;
    let selected_kind = rooms[index].kind.clone();
    let namespaces = rooms[index]
        .raw
        .get("namespace")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{selected_kind}:{room_id}"));
    if !member_ids(&rooms[index].raw).contains(&guid) {
        return Err(error(
            StatusCode::NOT_FOUND,
            "member_not_found",
            "player is not in this room",
        ));
    }
    let command = command_json(
        "kick",
        json!({
            "room_id": room_id,
            "kind": selected_kind,
            "guid": guid,
            "player_id": guid,
            "reason": reason,
        }),
        &actor.name,
    );
    queue_command(
        &state,
        &actor,
        "live.room.kick",
        namespaces,
        json!({
            "room_id": room_id,
            "kind": selected_kind,
            "guid": guid,
            "reason": reason,
        }),
        command,
    )
    .await
}

#[derive(Deserialize)]
struct DropRoomBody {
    reason: Option<String>,
}

/// `DELETE /api/admin/rooms/{id}` — queue `delete_room`; the runtime kicks
/// every member when it executes the command.
async fn delete_room(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    query: Result<Query<RoomQuery>, QueryRejection>,
    body: Bytes,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("room deletion"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let room_id = parse_room_id(&raw_id)?;
    let kind = query_kind(query.kind)?;
    let parsed: DropRoomBody = if body.is_empty() {
        DropRoomBody { reason: None }
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "invalid JSON request",
            )
        })?
    };
    let reason = clean_reason(parsed.reason, false)?;
    let data = load_live(&state.live_path);
    let rooms = rooms_without_duplicate_entries(&state, &data).await?;
    let index = select_room(&rooms, room_id, kind.as_deref(), None)?;
    let selected_kind = rooms[index].kind.clone();
    if selected_kind == "lobby"
        && u64::try_from(room_id)
            .ok()
            .and_then(find_lobby_room)
            .is_some()
    {
        return Err(error(
            StatusCode::CONFLICT,
            "system_room_not_deletable",
            "fixed system room can only be cleared, not deleted",
        ));
    }
    let namespaces = rooms[index]
        .raw
        .get("namespace")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{selected_kind}:{room_id}"));
    let members = member_ids(&rooms[index].raw);
    let command = command_json(
        "delete_room",
        json!({
            "room_id": room_id,
            "kind": selected_kind,
            "reason": reason,
            "member_guids": members,
            "player_ids": members,
        }),
        &actor.name,
    );
    queue_command(
        &state,
        &actor,
        "live.room.delete",
        namespaces,
        json!({
            "room_id": room_id,
            "kind": selected_kind,
            "reason": reason,
            "members": members,
        }),
        command,
    )
    .await
}

#[derive(Deserialize)]
struct SpectateBody {
    room_id: Option<Value>,
    room: Option<Value>,
}

/// `POST /api/admin/players/{guid}/force-spectate` — queue a spectator entry.
async fn force_spectate(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_guid): UrlPath<String>,
    body: Result<Json<SpectateBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("spectator mode"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let guid = raw_guid
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                "player_not_found",
                "player not found",
            )
        })?;
    let raw_room = body
        .room_id
        .as_ref()
        .or(body.room.as_ref())
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "room_id is required",
            )
        })?;
    let room_id = id_of(raw_room).filter(|id| *id > 0).ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "room_id is required",
        )
    })?;
    let data = load_live(&state.live_path);
    if !data.rooms().iter().any(|room| room.id == room_id) {
        return Err(error(
            StatusCode::NOT_FOUND,
            "room_not_found",
            "room not found",
        ));
    }
    if !data.online.contains_key(&guid) {
        return Err(error(
            StatusCode::NOT_FOUND,
            "player_not_found",
            "player is not online",
        ));
    }
    let command = command_json(
        "force_spectate",
        json!({ "guid": guid, "player_id": guid, "room_id": room_id }),
        &actor.name,
    );
    queue_command(
        &state,
        &actor,
        "live.player.force_spectate",
        format!("player:{guid}"),
        json!({ "room_id": room_id }),
        command,
    )
    .await
}

/// `GET /api/admin/chat/messages?limit=&q=&channel=` — newest first.
async fn chat_messages(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<ChatQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("chat"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let limit = chat_limit(query.limit)?;
    let needle = query
        .q
        .or(query.query)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let channel = query
        .channel
        .or(query.scope)
        .filter(|channel| !channel.trim().is_empty())
        .map(|channel| normalize_channel(&channel));
    let data = load_live(&state.live_path);
    let mut messages = data.messages();
    messages.sort_by_key(|message| Reverse(message["created_at"].as_i64().unwrap_or(0)));
    let filtered = messages
        .into_iter()
        .filter(|message| {
            channel
                .as_ref()
                .is_none_or(|channel| message["channel"].as_str() == Some(channel.as_str()))
        })
        .filter(|message| {
            needle.is_empty()
                || ["body", "sender_name", "sender_guid"].iter().any(|key| {
                    message[*key]
                        .as_str()
                        .is_some_and(|text| text.to_ascii_lowercase().contains(&needle))
                })
        })
        .collect::<Vec<_>>();
    let total = filtered.len();
    let items = filtered.into_iter().take(limit).collect::<Vec<_>>();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "channels": ["public", "room", "friend"],
        "live_snapshot": data.present(),
        "generated_at": data.generated_at,
    })))
}

/// `GET /api/admin/chat/summary` — totals, today's count and channel split.
async fn chat_summary(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("chat"));
    }
    let data = load_live(&state.live_path);
    let messages = data.messages();
    let present = data.present();
    Ok(Json(json!({
        "total": if present { data.chat_total.or(Some(messages.len() as i64)) } else { None },
        "today": present.then(|| messages_today(&messages)),
        "channels": channel_distribution(&messages),
        "invites": present.then_some(data.invites().len()),
        "live_snapshot": present,
        "generated_at": data.generated_at,
    })))
}

/// `GET /api/admin/chat/invites` — public-chat room invitations.
async fn chat_invites(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<ChatQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("chat"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let limit = chat_limit(query.limit)?;
    let needle = query
        .q
        .or(query.query)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let channel = query
        .channel
        .or(query.scope)
        .filter(|channel| !channel.trim().is_empty())
        .map(|channel| normalize_channel(&channel));
    let data = load_live(&state.live_path);
    let filtered = data
        .invites()
        .into_iter()
        .filter(|invite| {
            channel
                .as_ref()
                .is_none_or(|channel| invite["channel"].as_str() == Some(channel.as_str()))
        })
        .filter(|invite| {
            needle.is_empty()
                || ["body", "sender_name", "room_code", "mode"]
                    .iter()
                    .any(|key| {
                        invite[*key]
                            .as_str()
                            .is_some_and(|text| text.to_ascii_lowercase().contains(&needle))
                    })
        })
        .collect::<Vec<_>>();
    let total = filtered.len();
    let items = filtered.into_iter().take(limit).collect::<Vec<_>>();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "live_snapshot": data.present(),
        "generated_at": data.generated_at,
    })))
}

// ------------------------------------------------------------ test support ----


