//! Live enforcement of the administrator's mute and ban decisions.
//!
//! The admin API writes `player_penalties` rows (`kind` = `mute`/`ban`,
//! `scope` = `game|global|friend` for mutes and `account|ip|device` for bans).
//! This module is the only reader on the game path, so a penalty saved in the
//! panel applies to login and chat without restarting the server.
//!
//! Mute checks run before every chat submission. They are cached per player;
//! SQLite's `PRAGMA data_version` changes when another connection commits a
//! penalty, so a create or revoke is visible on the next message even inside
//! the cache window. Bans are always read fresh because they only matter at
//! login and on the periodic session revalidation.
//!
//! Nothing in here is exposed to other players: callers send the native
//! `c_gm_sync` frame only to the punished player, and the reason text stays in
//! the server log.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

/// How long a per-player mute snapshot may be reused when the database has
/// not changed. `PRAGMA data_version` still invalidates it on any write.
pub const MUTE_CACHE_TTL: Duration = Duration::from_secs(5);

/// `c_gm_sync` (protoid 1680): `silent_mute_timeout:uint32`,
/// `mute_timeout:uint32`. The client compares `mute_timeout` with its
/// synchronised server clock (`gm_mgr.is_mute`), so the field is an absolute
/// second, not a duration. It reaches only the muted player.
pub const C_GM_SYNC: u16 = 1680;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MuteScope {
    Game,
    Global,
    Friend,
}

impl MuteScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Global => "global",
            Self::Friend => "friend",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BanScope {
    Account,
    Ip,
    Device,
}

impl BanScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Ip => "ip",
            Self::Device => "device",
        }
    }
}

/// One active ban that applies to the connecting player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveBan {
    pub id: i64,
    pub scope: BanScope,
    pub expires_at: Option<i64>,
    /// Server-side only; never forwarded to the client.
    pub reason: String,
}

struct MuteSnapshot {
    data_version: i64,
    fetched: Instant,
    scopes: Vec<(MuteScope, i64)>,
}

/// Database-backed penalty lookup. Cheap to clone through `Arc`.
pub struct PenaltyGate {
    path: PathBuf,
    connection: Mutex<Option<Connection>>,
    mutes: Mutex<std::collections::BTreeMap<i64, MuteSnapshot>>,
    ttl: Mutex<Duration>,
    /// Accounts with a device ban but no client-side device identifier. The
    /// ban cannot be matched, so it is recorded here for the operator instead
    /// of being silently treated as an account ban.
    pending_devices: Mutex<std::collections::BTreeSet<i64>>,
}

impl PenaltyGate {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            connection: Mutex::new(None),
            mutes: Mutex::new(std::collections::BTreeMap::new()),
            ttl: Mutex::new(MUTE_CACHE_TTL),
            pending_devices: Mutex::new(std::collections::BTreeSet::new()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Drop the cached mute snapshot. `PRAGMA data_version` normally does this
    /// automatically; this remains for callers that already know they wrote.
    pub fn invalidate(&self) {
        if let Ok(mut mutes) = self.mutes.lock() {
            mutes.clear();
        }
    }

    /// Test hook; the production server keeps [`MUTE_CACHE_TTL`].
    pub fn set_cache_ttl(&self, ttl: Duration) {
        if let Ok(mut current) = self.ttl.lock() {
            *current = ttl;
        }
        self.invalidate();
    }

    /// Device bans that could not be evaluated because the connection has no
    /// device identifier. Exposed for diagnostics and tests.
    pub fn device_ban_pending(&self, player: i64) -> bool {
        self.pending_devices
            .lock()
            .map(|pending| pending.contains(&player))
            .unwrap_or(false)
    }

    /// Remaining mute seconds for `scope`, or `None` when the player may talk.
    /// A permanent mute reports `0` seconds; callers only need that it is
    /// muted.
    pub fn mute_remaining(&self, player: i64, scope: MuteScope, now: i64) -> Option<u32> {
        let mut connection = self.connection.lock().ok()?;
        if connection.is_none() {
            *connection = open_read_only(&self.path);
        }
        let connection = connection.as_ref()?;
        let data_version: i64 = connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .ok()?;
        let ttl = *self.ttl.lock().ok()?;
        let mut snapshot = self.mutes.lock().ok()?;
        let stale = snapshot.get(&player).is_none_or(|entry| {
            entry.data_version != data_version || entry.fetched.elapsed() >= ttl
        });
        if stale {
            let scopes = read_mute_scopes(connection, player, now).ok()?;
            snapshot.insert(
                player,
                MuteSnapshot {
                    data_version,
                    fetched: Instant::now(),
                    scopes,
                },
            );
        }
        let entry = snapshot.get(&player)?;
        let expires_at = entry
            .scopes
            .iter()
            .find_map(|(candidate, expires)| (*candidate == scope).then_some(*expires))?;
        if expires_at != 0 && expires_at <= now {
            return None;
        }
        Some(remaining_seconds(expires_at, now))
    }

    pub fn is_muted(&self, player: i64, scope: MuteScope, now: i64) -> bool {
        self.mute_remaining(player, scope, now).is_some()
    }

    /// First active ban that matches the account, socket/declared IP or
    /// device. Account bans match either the player row or an account-scoped
    /// ban whose `target_value` is the player id (older panel rows).
    pub fn active_ban(
        &self,
        player: i64,
        ip: Option<IpAddr>,
        device: Option<&str>,
        now: i64,
    ) -> Option<ActiveBan> {
        let connection = open_read_only(&self.path)?;
        let id = player;
        let ip_text = ip.map(|value| value.to_string());
        let ban = connection
            .query_row(
                "SELECT id, scope, expires_at, reason FROM player_penalties
                  WHERE kind = 'ban' AND revoked_at IS NULL
                    AND (expires_at IS NULL OR expires_at > ?1)
                    AND ((scope = 'account' AND (player_id = ?2 OR target_value = ?3))
                      OR (scope = 'ip' AND ?4 IS NOT NULL AND target_value = ?4)
                      OR (scope = 'device' AND ?5 IS NOT NULL AND target_value = ?5))
                  ORDER BY id DESC LIMIT 1",
                params![now, id, id.to_string(), ip_text, device],
                |row| {
                    Ok(ActiveBan {
                        id: row.get(0)?,
                        scope: match row.get::<_, String>(1)?.as_str() {
                            "ip" => BanScope::Ip,
                            "device" => BanScope::Device,
                            _ => BanScope::Account,
                        },
                        expires_at: row.get(2)?,
                        reason: row.get(3)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten();
        if device.is_none() {
            self.note_pending_device(&connection, id, now);
        }
        ban
    }

    fn note_pending_device(&self, connection: &Connection, player: i64, now: i64) {
        let Ok(mut pending) = self.pending_devices.lock() else {
            return;
        };
        if pending.contains(&player) {
            return;
        }
        let active = connection
            .query_row(
                "SELECT COUNT(*) FROM player_penalties
                  WHERE kind = 'ban' AND scope = 'device' AND revoked_at IS NULL
                    AND (expires_at IS NULL OR expires_at > ?1) AND player_id = ?2",
                params![now, player],
                |row| row.get::<_, i64>(0),
            )
            .ok()
            .unwrap_or(0);
        if active > 0 {
            pending.insert(player);
            eprintln!(
                "penalty pending: player {player} has a device ban but the client exposes no device id"
            );
        }
    }
}

fn read_mute_scopes(
    connection: &Connection,
    player: i64,
    now: i64,
) -> rusqlite::Result<Vec<(MuteScope, i64)>> {
    let mut statement = connection.prepare(
        "SELECT scope, MIN(COALESCE(expires_at, 0)) FROM player_penalties
          WHERE kind = 'mute' AND revoked_at IS NULL AND player_id = ?1
            AND (expires_at IS NULL OR expires_at > ?2)
            AND scope IN ('game', 'global', 'friend')
          GROUP BY scope",
    )?;
    let rows = statement.query_map(params![player, now], |row| {
        let scope = match row.get::<_, String>(0)?.as_str() {
            "global" => MuteScope::Global,
            "friend" => MuteScope::Friend,
            _ => MuteScope::Game,
        };
        Ok((scope, row.get::<_, i64>(1)?))
    })?;
    rows.collect()
}

fn remaining_seconds(expires_at: i64, now: i64) -> u32 {
    if expires_at == 0 {
        return 0;
    }
    expires_at.saturating_sub(now).clamp(0, i64::from(u32::MAX)) as u32
}

fn open_read_only(path: &Path) -> Option<Connection> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    // The admin panel writes on its own connection; wait briefly instead of
    // treating a concurrent commit as "no penalty".
    let _ = connection.busy_timeout(Duration::from_millis(250));
    Some(connection)
}

/// Current Unix time in seconds, the unit stored in `player_penalties`.
pub fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Login gates configured by the panel (`GET/PUT /api/settings`, category
/// `login`). Read fresh on every auth attempt so a toggle applies immediately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginPolicy {
    pub allow_register: bool,
    pub invite_code_required: bool,
    pub verification_required: bool,
    /// Allow-list used when the invite-code gate is enabled. A required gate
    /// with no non-blank entries rejects every code instead of acting as a
    /// wildcard.
    pub invite_codes: Vec<String>,
}

impl Default for LoginPolicy {
    fn default() -> Self {
        Self {
            allow_register: true,
            invite_code_required: false,
            verification_required: false,
            invite_codes: Vec::new(),
        }
    }
}

impl LoginPolicy {
    pub fn invite_code_ok(&self, code: &str) -> bool {
        let code = code.trim();
        if code.is_empty() {
            return false;
        }
        self.invite_codes.iter().any(|allowed| {
            let allowed = allowed.trim();
            !allowed.is_empty() && allowed == code
        })
    }
}

pub fn login_policy(path: &Path) -> LoginPolicy {
    let Some(connection) = open_read_only(path) else {
        return LoginPolicy::default();
    };
    let Ok(mut statement) = connection
        .prepare("SELECT setting_key, setting_value FROM admin_settings WHERE category = 'login'")
    else {
        return LoginPolicy::default();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return LoginPolicy::default();
    };
    let mut policy = LoginPolicy::default();
    for (key, raw) in rows.flatten() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        match key.as_str() {
            "allow_register" => policy.allow_register = flag(&value),
            "invite_code_required" => policy.invite_code_required = flag(&value),
            "verification_required" => policy.verification_required = flag(&value),
            "invite_code" => {
                if let Some(code) = value.as_str() {
                    policy.invite_codes.push(code.to_owned());
                }
            }
            "invite_codes" => {
                if let Some(items) = value.as_array() {
                    policy.invite_codes.extend(
                        items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned),
                    );
                }
            }
            _ => {}
        }
    }
    policy
}

pub(crate) fn flag(value: &serde_json::Value) -> bool {
    value
        .as_bool()
        .or_else(|| value.as_str().map(|text| text == "true" || text == "1"))
        .or_else(|| value.as_f64().map(|number| number != 0.0))
        .unwrap_or(false)
}

/// Native `c_gm_sync` notice. Safe to send to the punished player only.
pub fn gm_sync_frame(now_seconds: i64, remaining_seconds: u32) -> Vec<u8> {
    let mute_timeout = if remaining_seconds == 0 {
        u32::MAX
    } else {
        now_seconds
            .saturating_add(i64::from(remaining_seconds))
            .clamp(0, i64::from(u32::MAX)) as u32
    };
    let Ok(mut body) = crate::wire::encode_message_id(C_GM_SYNC) else {
        return Vec::new();
    };
    body.extend(crate::fields::encode_u32(0));
    body.extend(crate::fields::encode_u32(mute_timeout));
    body
}


