                                                             //!
//! The arena tick owns the authoritative room data; this module only performs
//! bounded file I/O, keeps the recent chat ring and applies administrator
//! mutes. None of these operations may fail a game tick.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

pub const CHAT_HISTORY_LIMIT: usize = 200;
pub const LIVE_DIR_ENV: &str = "ASTRACRAFT_LIVE_DIR";

pub(crate) fn embedded_live_directory(config_dir: &Path) -> PathBuf {
    config_dir.join("work/live")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatEvent {
    pub channel: String,
    pub room: Option<u64>,
    pub from: u64,
    pub from_name: String,
    pub to: Option<u64>,
    pub body: String,
    pub created_at: u64,
    pub visibility: &'static str,
}

impl ChatEvent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        channel: impl Into<String>,
        room: Option<u64>,
        from: u64,
        from_name: impl Into<String>,
        to: Option<u64>,
        body: impl Into<String>,
        created_at: u64,
        visibility: &'static str,
    ) -> Self {
        Self {
            channel: channel.into(),
            room,
            from,
            from_name: from_name.into(),
            to,
            body: body.into(),
            created_at,
            visibility,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminCommand {
    pub id: String,
    pub kind: String,
    pub payload: Value,
    pub created_at: Option<Value>,
    pub actor: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandResult {
    pub id: String,
    pub kind: String,
    pub ok: bool,
    pub reason: String,
    pub error: Option<String>,
    pub created_at: u64,
}

impl CommandResult {
    pub fn ok(id: impl Into<String>, kind: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            ok: true,
            reason: reason.into(),
            error: None,
            created_at: now_millis(),
        }
    }

    pub fn error(id: impl Into<String>, kind: impl Into<String>, error: impl Into<String>) -> Self {
        let reason = error.into();
        Self {
            id: id.into(),
            kind: kind.into(),
            ok: false,
            reason: reason.clone(),
            error: Some(reason),
            created_at: now_millis(),
        }
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "type": self.kind,
            "ok": self.ok,
            "reason": self.reason,
            "error": self.error,
            "created_at": self.created_at,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMessage {
    pub id: String,
    pub channel: String,
    pub group: Option<String>,
    pub from: Option<u64>,
    pub to: Vec<u64>,
    pub body: String,
    pub created_at: Option<Value>,
}

#[derive(Clone, Debug)]
struct MuteEntry {
    until_ms: u64,
    scopes: BTreeSet<String>,
}

#[derive(Default)]
pub struct MuteRegistry {
    entries: Mutex<BTreeMap<u64, MuteEntry>>,
}

impl MuteRegistry {
    pub fn set(&self, guid: u64, until_ms: u64, scopes: impl IntoIterator<Item = String>) {
        let scopes: BTreeSet<String> = scopes
            .into_iter()
            .map(|scope| scope.trim().to_ascii_lowercase())
            .filter(|scope| !scope.is_empty())
            .collect();
        let scopes = if scopes.is_empty() {
            BTreeSet::from(["all".to_owned()])
        } else {
            scopes
        };
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(guid, MuteEntry { until_ms, scopes });
        }
    }

    pub fn clear(&self, guid: u64) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.remove(&guid);
        }
    }

    pub fn is_muted(&self, guid: u64, scope: &str, now_ms: u64) -> bool {
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        let Some(entry) = entries.get(&guid).cloned() else {
            return false;
        };
        if entry.until_ms != 0 && entry.until_ms <= now_ms {
            entries.remove(&guid);
            return false;
        }
        entry
            .scopes
            .iter()
            .any(|allowed| scope_matches(allowed, scope))
    }

    fn refresh_from(&self, path: &Path, now_ms: u64) {
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let rows = value
            .as_array()
            .or_else(|| value.get("penalties").and_then(Value::as_array))
            .or_else(|| value.get("mutes").and_then(Value::as_array));
        for row in rows.into_iter().flatten() {
            let kind = row
                .get("kind")
                .or_else(|| row.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("mute");
            if kind != "mute" {
                continue;
            }
            if row.get("active").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(guid) = object_guid(row) else {
                continue;
            };
            let until = row
                .get("until_ms")
                .or_else(|| row.get("expires_at"))
                .or_else(|| row.get("until"))
                .and_then(json_u64)
                .unwrap_or_else(|| {
                    let duration = row
                        .get("duration_seconds")
                        .and_then(json_u64)
                        .or_else(|| row.get("duration").and_then(json_u64));
                    duration
                        .map(|seconds| now_ms.saturating_add(seconds.saturating_mul(1000)))
                        .unwrap_or(0)
                });
            if until != 0 && until <= now_ms {
                continue;
            }
            let mut scopes = Vec::new();
            if let Some(scope) = row.get("scope").and_then(Value::as_str) {
                scopes.push(scope.to_owned());
            }
            if let Some(items) = row.get("scopes").and_then(Value::as_array) {
                scopes.extend(items.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            self.set(guid, until, scopes);
        }
    }
}

fn scope_matches(allowed: &str, requested: &str) -> bool {
    allowed == "all"
        || allowed == requested
        || (allowed == "public_chat" && matches!(requested, "lobby" | "scene" | "public"))
        || (allowed == "in_match" && requested == "scene")
        || (allowed == "friend" && requested == "private")
}

pub struct LiveState {
    dir: Option<PathBuf>,
    chat: VecDeque<ChatEvent>,
    chat_total: u64,
    mutes: Arc<MuteRegistry>,
    seen_commands: BTreeSet<String>,
    command_offset: u64,
    group_offset: u64,
    last_snapshot: Option<std::time::Instant>,
}

impl Default for LiveState {
    fn default() -> Self {
        Self::disabled()
    }
}

impl LiveState {
    pub fn disabled() -> Self {
        Self {
            dir: None,
            chat: VecDeque::new(),
            chat_total: 0,
            mutes: Arc::new(MuteRegistry::default()),
            seen_commands: BTreeSet::new(),
            command_offset: 0,
            group_offset: 0,
            last_snapshot: None,
        }
    }

    pub fn detect() -> Self {
        if let Some(path) = std::env::var_os(LIVE_DIR_ENV) {
            return Self::at(PathBuf::from(path)).unwrap_or_default();
        }
        if let Some(path) = std::env::var_os("ASTRACRAFT_ADMIN_LIVE") {
            if let Some(dir) = PathBuf::from(path).parent() {
                return Self::at(dir.to_path_buf()).unwrap_or_default();
            }
        }
        let candidate = std::env::current_dir()
            .map(|dir| dir.join("work").join("live"))
            .unwrap_or_default();
        // The packaged service passes `data/config.json`, while older local
        // runs keep it in the working directory. Both layouts own the same
        // `work/live` bridge; without this check the admin snapshot stays
        // disabled on the deployed layout.
        let config_dir = std::env::current_dir().ok().is_some_and(|dir| {
            dir.join("config.json").is_file() || dir.join("data/config.json").is_file()
        });
        if candidate.is_dir() || config_dir {
            Self::at(candidate).unwrap_or_default()
        } else {
            Self::disabled()
        }
    }

    pub fn at(dir: impl Into<PathBuf>) -> Option<Self> {
        let dir = dir.into();
        if !dir.is_absolute()
            || dir.file_name().is_none_or(|name| name != "live")
            || dir
                .parent()
                .and_then(Path::file_name)
                .is_none_or(|name| name != "work")
        {
            return None;
        }
        let seen_commands = read_result_ids(&dir.join("admin-command-results.jsonl"));
        Some(Self {
            dir: Some(dir),
            chat: VecDeque::new(),
            chat_total: 0,
            mutes: Arc::new(MuteRegistry::default()),
            seen_commands,
            command_offset: 0,
            group_offset: 0,
            last_snapshot: None,
        })
    }

    pub fn enabled(&self) -> bool {
        self.dir.is_some()
    }

    pub fn mutes(&self) -> Arc<MuteRegistry> {
        Arc::clone(&self.mutes)
    }

    pub fn chat_total(&self) -> u64 {
        self.chat_total
    }

    pub fn push_chat(&mut self, event: ChatEvent) {
        self.chat_total = self.chat_total.saturating_add(1);
        self.chat.push_back(event);
        while self.chat.len() > CHAT_HISTORY_LIMIT {
            self.chat.pop_front();
        }
    }

    pub fn refresh_penalties(&self) {
        let Some(dir) = self.dir.as_ref() else {
            return;
        };
        self.mutes
            .refresh_from(&dir.join("admin-penalties.json"), now_millis());
    }

    pub fn read_commands(&mut self) -> Vec<AdminCommand> {
        let Some(dir) = self.dir.as_ref() else {
            return Vec::new();
        };
        let path = dir.join("admin-commands.jsonl");
        let Ok(lines) = read_new_lines(&path, &mut self.command_offset) else {
            return Vec::new();
        };
        lines
            .into_iter()
            .filter_map(|line| parse_command(&line))
            .collect()
    }

    pub fn mark_command(&mut self, id: &str) -> bool {
        self.seen_commands.insert(id.to_owned())
    }

    pub fn record_result(&mut self, result: CommandResult) {
        let Some(dir) = self.dir.as_ref() else {
            return;
        };
        let path = dir.join("admin-command-results.jsonl");
        let mut text = fs::read_to_string(&path).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&result.json().to_string());
        text.push('\n');
        self.seen_commands.insert(result.id.clone());
        let _ = atomic_write(&path, text.as_bytes());
    }

    pub fn read_group_outbox(&mut self) -> Vec<GroupMessage> {
        let Some(dir) = self.dir.as_ref() else {
            return Vec::new();
        };
        let path = dir.join("group-outbox.jsonl");
        let Ok(lines) = read_new_lines(&path, &mut self.group_offset) else {
            return Vec::new();
        };
        lines
            .into_iter()
            .filter_map(|line| parse_group(&line))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_snapshot(
        &mut self,
        players_total: u64,
        online: u64,
        online_players: Vec<Value>,
        rooms: Vec<Value>,
        invites: Vec<Value>,
    ) {
        let Some(dir) = self.dir.as_ref() else {
            return;
        };
        let now = std::time::Instant::now();
        if self
            .last_snapshot
            .is_some_and(|last| now.duration_since(last) < std::time::Duration::from_secs(1))
        {
            return;
        }
        self.last_snapshot = Some(now);
        let recent: Vec<_> = self.chat.iter().rev().take(100).map(chat_json).collect();
        let value = json!({
            "generated_at": now_millis(),
            "players_total": players_total,
            "online": online,
            "online_players": online_players,
            "rooms": rooms,
            "chat_total": self.chat_total,
            "recent_messages": recent,
            "invites": invites,
        });
        if let Err(error) = atomic_write(&dir.join("admin-live.json"), value.to_string().as_bytes()) {
            eprintln!("live administration snapshot not written: {:?}", error.kind());
        }
    }
}

fn chat_json(event: &ChatEvent) -> Value {
    json!({
        "channel": event.channel,
        "room": event.room,
        "from": event.from,
        "from_name": event.from_name,
        "to": event.to,
        "body": event.body,
        "created_at": event.created_at,
        "visibility": event.visibility,
        "id": format!("{}-{}-{}", event.created_at, event.from, event.channel),
        "player_id": event.from,
        "player_name": event.from_name,
        "text": event.body,
    })
}

fn read_result_ids(path: &Path) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let Ok(text) = fs::read_to_string(path) else {
        return ids;
    };
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(id) = value.get("id").and_then(id_string) {
            ids.insert(id);
        }
    }
    ids
}

fn read_new_lines(path: &Path, offset: &mut u64) -> std::io::Result<Vec<String>> {
    let mut file = match OpenOptions::new().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            *offset = 0;
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let length = file.metadata()?.len();
    if length < *offset {
        *offset = 0;
    }
    file.seek(SeekFrom::Start(*offset))?;
    let mut reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut consumed = 0_u64;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if !line.ends_with('\n') {
            break;
        }
        consumed = consumed.saturating_add(read as u64);
        lines.push(line);
    }
    *offset = offset.saturating_add(consumed);
    Ok(lines)
}

fn parse_command(line: &str) -> Option<AdminCommand> {
    let value: Value = serde_json::from_str(line).ok()?;
    Some(AdminCommand {
        id: value.get("id").and_then(id_string)?,
        kind: value
            .get("type")
            .or_else(|| value.get("kind"))
            .and_then(Value::as_str)?
            .to_owned(),
        payload: value.get("payload").cloned().unwrap_or(Value::Null),
        created_at: value.get("created_at").cloned(),
        actor: value.get("actor").cloned(),
    })
}

fn parse_group(line: &str) -> Option<GroupMessage> {
    let value: Value = serde_json::from_str(line).ok()?;
    let to = value.get("to").map(|to| match to {
        Value::Array(items) => items.iter().filter_map(json_u64).collect(),
        _ => json_u64(to).into_iter().collect(),
    });
    Some(GroupMessage {
        id: value.get("id").and_then(id_string)?,
        channel: value
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or("group")
            .to_owned(),
        group: value.get("group").and_then(id_string),
        from: value.get("from").and_then(json_u64),
        to: to.unwrap_or_default(),
        body: value
            .get("body")
            .or_else(|| value.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        created_at: value.get("created_at").cloned(),
    })
}

fn object_guid(value: &Value) -> Option<u64> {
    value
        .get("player_id")
        .or_else(|| value.get("target_guid"))
        .or_else(|| value.get("guid"))
        .or_else(|| value.get("target"))
        .and_then(json_u64)
}

fn id_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

fn json_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(tmp, path)
}

pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}


