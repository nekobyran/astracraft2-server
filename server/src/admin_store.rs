//! Administration persistence on the server's existing SQLite file.
//!
//! Everything here is additive: the player tables keep their original meaning
//! and only gain nullable administration columns.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Map, Value, json};

pub const REPORT_STATUSES: [&str; 3] = ["open", "resolved", "rejected"];
pub const NOTICE_KINDS: [&str; 3] = ["normal", "marquee", "emergency"];
pub const MUTE_SCOPES: [&str; 3] = ["game", "global", "friend"];
pub const BAN_SCOPES: [&str; 3] = ["account", "ip", "device"];
/// `info_season_time` currently carries seasons 1 through 25.
pub const MAX_SEASON_ID: i64 = 25;
/// Deleted accounts stay recoverable for this long before the purge.
pub const DELETION_RETENTION_SECONDS: i64 = 30 * 24 * 3600;

#[derive(Debug)]
pub enum StoreError {
    NotFound,
    Invalid(&'static str),
    PathEscape,
    Io,
    Storage(rusqlite::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("record not found"),
            Self::Invalid(field) => write!(f, "invalid {field}"),
            Self::PathEscape => f.write_str("path is outside the allowed root"),
            Self::Io => f.write_str("I/O error"),
            Self::Storage(_) => f.write_str("storage error"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

/// Extra statement helper so the schema stays readable.
fn batch(conn: &Connection, sql: &str) -> Result<(), StoreError> {
    conn.execute_batch(sql)?;
    Ok(())
}

/// Create every administration table and add the nullable player columns the
/// panel needs. Safe to call on a database written by an older build.
pub fn ensure_schema(conn: &Connection) -> Result<(), StoreError> {
    crate::registration_invites::ensure_schema(conn)?;
    batch(
        conn,
        "CREATE TABLE IF NOT EXISTS admin_accounts (
             id                   INTEGER PRIMARY KEY AUTOINCREMENT,
             username             TEXT NOT NULL UNIQUE COLLATE NOCASE,
             password_hash        TEXT NOT NULL,
             role                 TEXT NOT NULL,
             enabled              INTEGER NOT NULL DEFAULT 1,
             must_change_password INTEGER NOT NULL DEFAULT 0,
             created_at           INTEGER NOT NULL,
             last_login_at        INTEGER
         );
         CREATE TABLE IF NOT EXISTS admin_sessions (
             token      TEXT PRIMARY KEY,
             admin_id   INTEGER NOT NULL,
             created_at INTEGER NOT NULL,
             expires_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS admin_sessions_by_admin ON admin_sessions (admin_id);
         CREATE TABLE IF NOT EXISTS admin_audit (
             id         INTEGER PRIMARY KEY AUTOINCREMENT,
             actor      TEXT NOT NULL,
             role       TEXT NOT NULL,
             action     TEXT NOT NULL,
             target     TEXT NOT NULL,
             detail     TEXT NOT NULL DEFAULT '{}',
             created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS admin_audit_recent ON admin_audit (created_at);
         CREATE TABLE IF NOT EXISTS admin_settings (
             category      TEXT NOT NULL,
             setting_key   TEXT NOT NULL,
             setting_value TEXT NOT NULL,
             updated_at    INTEGER NOT NULL,
             updated_by    TEXT NOT NULL,
             PRIMARY KEY (category, setting_key)
         );
         CREATE TABLE IF NOT EXISTS admin_reports (
             id                 INTEGER PRIMARY KEY AUTOINCREMENT,
             player_id          INTEGER NOT NULL,
             reporter_player_id INTEGER,
             category           TEXT NOT NULL,
             content            TEXT NOT NULL,
             evidence           TEXT NOT NULL DEFAULT 'null',
             status             TEXT NOT NULL DEFAULT 'open',
             resolution         TEXT,
             handled_by         TEXT,
             created_at         INTEGER NOT NULL,
             updated_at         INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS admin_reports_by_player
             ON admin_reports (player_id, created_at);
         CREATE TABLE IF NOT EXISTS admin_notices (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             title         TEXT NOT NULL,
             body_markdown TEXT NOT NULL,
             kind          TEXT NOT NULL,
             rewards       TEXT NOT NULL DEFAULT '[]',
             status        TEXT NOT NULL DEFAULT 'draft',
             created_at    INTEGER NOT NULL,
             updated_at    INTEGER NOT NULL,
             published_at  INTEGER,
             published_by  TEXT
         );
         CREATE TABLE IF NOT EXISTS admin_notice_revisions (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             notice_id     INTEGER NOT NULL,
             title         TEXT NOT NULL,
             body_markdown TEXT NOT NULL,
             kind          TEXT NOT NULL,
             rewards       TEXT NOT NULL DEFAULT '[]',
             published_at  INTEGER NOT NULL,
             published_by  TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS admin_notice_revisions_by_notice
             ON admin_notice_revisions (notice_id, published_at);
         CREATE TABLE IF NOT EXISTS admin_activities (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             name        TEXT NOT NULL,
             description TEXT NOT NULL DEFAULT '',
             conditions  TEXT NOT NULL,
             rewards     TEXT NOT NULL,
             enabled     INTEGER NOT NULL DEFAULT 0,
             starts_at   INTEGER,
             ends_at     INTEGER,
             created_at  INTEGER NOT NULL,
             updated_at  INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS admin_shop_items (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             name        TEXT NOT NULL,
             item_type   TEXT NOT NULL,
             price       INTEGER NOT NULL,
             currency    TEXT NOT NULL DEFAULT 'star_coins',
             stock       INTEGER,
             enabled     INTEGER NOT NULL DEFAULT 1,
             description TEXT NOT NULL DEFAULT '',
             payload     TEXT NOT NULL DEFAULT '{}',
             created_at  INTEGER NOT NULL,
             updated_at  INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS admin_plugins (
             plugin_id     TEXT PRIMARY KEY,
             name          TEXT NOT NULL,
             version       TEXT NOT NULL,
             permissions   TEXT NOT NULL DEFAULT '[]',
             entry         TEXT,
             directory     TEXT NOT NULL,
             enabled       INTEGER NOT NULL DEFAULT 0,
             discovered_at INTEGER NOT NULL,
             updated_at    INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS admin_seasons (
             season_id  INTEGER PRIMARY KEY,
             name       TEXT NOT NULL,
             enabled    INTEGER NOT NULL DEFAULT 1,
             updated_at INTEGER NOT NULL,
             updated_by TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS admin_loading_assets (
             logical_name TEXT PRIMARY KEY,
             file_name    TEXT NOT NULL,
             content_type TEXT NOT NULL,
             size_bytes   INTEGER NOT NULL,
             enabled      INTEGER NOT NULL DEFAULT 1,
             updated_at   INTEGER NOT NULL,
             updated_by   TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS admin_loading_config (
             id         INTEGER PRIMARY KEY CHECK (id = 1),
             season_id  INTEGER,
             image      TEXT,
             enabled    INTEGER NOT NULL DEFAULT 0,
             updated_at INTEGER NOT NULL,
             updated_by TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS player_penalties (
             id           INTEGER PRIMARY KEY AUTOINCREMENT,
             player_id    INTEGER,
             kind         TEXT NOT NULL,
             scope        TEXT NOT NULL,
             target_value TEXT,
             reason       TEXT NOT NULL DEFAULT '',
             issued_by    TEXT NOT NULL,
             issued_at    INTEGER NOT NULL,
             expires_at   INTEGER,
             revoked_at   INTEGER
         );
         CREATE INDEX IF NOT EXISTS player_penalties_active
             ON player_penalties (player_id, revoked_at, expires_at);
         CREATE TABLE IF NOT EXISTS player_notifications (
             id         INTEGER PRIMARY KEY AUTOINCREMENT,
             player_id  INTEGER NOT NULL,
             title      TEXT NOT NULL,
             body       TEXT NOT NULL DEFAULT '',
             kind       TEXT NOT NULL DEFAULT 'notice',
             created_by TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             read_at    INTEGER
         );
         CREATE INDEX IF NOT EXISTS player_notifications_by_player
             ON player_notifications (player_id, created_at);
         CREATE TABLE IF NOT EXISTS player_devices (
             player_id  INTEGER NOT NULL,
             device_id  TEXT NOT NULL,
             first_seen INTEGER NOT NULL,
             last_seen  INTEGER NOT NULL,
             PRIMARY KEY (player_id, device_id)
         );",
    )?;
    for column in [
        "created_at INTEGER NOT NULL DEFAULT 0",
        "last_login_at INTEGER",
        "play_seconds INTEGER",
        "deleted_at INTEGER",
        "purge_after INTEGER",
    ] {
        let _ = conn.execute(&format!("ALTER TABLE players ADD COLUMN {column}"), []);
    }
    Ok(())
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn like_pattern(query: &str) -> String {
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerAdminRecord {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub created_at: Option<i64>,
    pub last_login_at: Option<i64>,
    pub play_seconds: Option<i64>,
    pub deleted_at: Option<i64>,
    pub purge_after: Option<i64>,
    pub email: Option<String>,
    pub device_count: Option<u32>,
    pub report_count: u32,
}

const PLAYER_SELECT: &str = "SELECT p.id, p.name, p.enabled, p.created_at, p.last_login_at,
        p.play_seconds, p.deleted_at, p.purge_after,
        (SELECT email FROM player_accounts a WHERE a.player_id = p.id),
        (SELECT COUNT(*) FROM player_devices d WHERE d.player_id = p.id),
        (SELECT COUNT(*) FROM admin_reports r WHERE r.player_id = p.id)
   FROM players p";

fn player_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlayerAdminRecord> {
    let created_at: Option<i64> = row.get(3)?;
    let devices: i64 = row.get(9)?;
    Ok(PlayerAdminRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        enabled: row.get::<_, i64>(2)? != 0,
        created_at: created_at.filter(|value| *value > 0),
        last_login_at: row.get(4)?,
        play_seconds: row.get(5)?,
        deleted_at: row.get(6)?,
        purge_after: row.get(7)?,
        email: row.get(8)?,
        device_count: (devices > 0).then_some(devices as u32),
        report_count: row.get::<_, i64>(10)? as u32,
    })
}

/// Search by numeric id, display name or registered mailbox.
pub fn search_players(
    conn: &Connection,
    query: Option<&str>,
    include_deleted: bool,
    offset: u32,
    limit: u32,
) -> Result<(Vec<PlayerAdminRecord>, u64), StoreError> {
    let mut filters: Vec<String> = Vec::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if !include_deleted {
        filters.push("p.deleted_at IS NULL".to_owned());
    }
    if let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) {
        let pattern = like_pattern(query);
        let mut parts = vec![
            "p.name LIKE ? ESCAPE '\\'".to_owned(),
            "EXISTS (SELECT 1 FROM player_accounts a WHERE a.player_id = p.id \
             AND a.email LIKE ? ESCAPE '\\')"
                .to_owned(),
        ];
        values.push(text(&pattern));
        values.push(text(&pattern));
        if let Ok(id) = query.parse::<i64>() {
            parts.push("p.id = ?".to_owned());
            values.push(SqlValue::Integer(id));
        }
        filters.push(format!("({})", parts.join(" OR ")));
    }
    let where_sql = if filters.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", filters.join(" AND "))
    };
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM players p{where_sql}"),
        params_from_iter(values.iter()),
        |row| row.get(0),
    )?;
    let mut page_values = values;
    page_values.push(SqlValue::Integer(i64::from(limit)));
    page_values.push(SqlValue::Integer(i64::from(offset)));
    let mut statement = conn.prepare(&format!(
        "{PLAYER_SELECT}{where_sql} ORDER BY p.id LIMIT ? OFFSET ?"
    ))?;
    let rows = statement.query_map(params_from_iter(page_values.iter()), player_row)?;
    Ok((rows.collect::<Result<Vec<_>, _>>()?, total as u64))
}

pub fn player(conn: &Connection, id: i64) -> Result<PlayerAdminRecord, StoreError> {
    conn.query_row(
        &format!("{PLAYER_SELECT} WHERE p.id = ?1"),
        params![id],
        player_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

pub fn record_player_login(conn: &Connection, id: i64, at: i64) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE players SET last_login_at = ?1 WHERE id = ?2",
        params![at, id],
    )?;
    Ok(())
}

/// Soft delete: the row disappears from the panel and cannot log in, but the
/// data is kept intact until `purge_after`.
pub fn soft_delete_player(conn: &Connection, id: i64, now: i64) -> Result<i64, StoreError> {
    let purge_after = now + DELETION_RETENTION_SECONDS;
    let changed = conn.execute(
        "UPDATE players SET deleted_at = ?1, purge_after = ?2, enabled = 0
          WHERE id = ?3 AND deleted_at IS NULL",
        params![now, purge_after, id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(purge_after)
}

pub fn restore_player(conn: &Connection, id: i64) -> Result<(), StoreError> {
    let changed = conn.execute(
        "UPDATE players SET deleted_at = NULL, purge_after = NULL, enabled = 1
          WHERE id = ?1 AND deleted_at IS NOT NULL",
        params![id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

/// Delete every row that references a player, then the player row itself.
/// Table names come from the schema catalog, never from request input.
fn purge_player(conn: &Connection, id: i64) -> Result<(), StoreError> {
    let tables: Vec<String> = {
        let mut statement = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for table in &tables {
        let columns: Vec<String> = {
            let mut statement = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
            let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for column in ["player_id", "owner_player_id", "reporter_player_id"] {
            if columns.iter().any(|name| name == column) {
                conn.execute(
                    &format!("DELETE FROM \"{table}\" WHERE \"{column}\" = ?1"),
                    params![id],
                )?;
            }
        }
    }
    conn.execute("DELETE FROM players WHERE id = ?1", params![id])?;
    Ok(())
}

/// Purge every soft-deleted account whose retention window has elapsed.
pub fn purge_due(conn: &mut Connection, now: i64) -> Result<Vec<i64>, StoreError> {
    let ids: Vec<i64> = {
        let mut statement = conn.prepare(
            "SELECT id FROM players WHERE deleted_at IS NOT NULL AND purge_after <= ?1 ORDER BY id",
        )?;
        let rows = statement.query_map(params![now], |row| row.get::<_, i64>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    if ids.is_empty() {
        return Ok(ids);
    }
    let transaction = conn.transaction()?;
    // Child rows are removed table by table; deferring the checks means the
    // commit only sees the final, consistent state.
    transaction.execute_batch("PRAGMA defer_foreign_keys = ON")?;
    for id in &ids {
        purge_player(&transaction, *id)?;
    }
    transaction.commit()?;
    Ok(ids)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Penalty {
    pub id: i64,
    pub player_id: Option<i64>,
    pub kind: String,
    pub scope: String,
    pub target_value: Option<String>,
    pub reason: String,
    pub issued_by: String,
    pub issued_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

impl Penalty {
    pub fn active(&self, now: i64) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|expires| expires > now)
    }
}

fn penalty_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Penalty> {
    Ok(Penalty {
        id: row.get(0)?,
        player_id: row.get(1)?,
        kind: row.get(2)?,
        scope: row.get(3)?,
        target_value: row.get(4)?,
        reason: row.get(5)?,
        issued_by: row.get(6)?,
        issued_at: row.get(7)?,
        expires_at: row.get(8)?,
        revoked_at: row.get(9)?,
    })
}

const PENALTY_COLUMNS: &str = "id, player_id, kind, scope, target_value, reason, issued_by, \
     issued_at, expires_at, revoked_at";

#[allow(clippy::too_many_arguments)]
pub fn create_penalty(
    conn: &Connection,
    player_id: Option<i64>,
    kind: &str,
    scope: &str,
    target_value: Option<&str>,
    reason: &str,
    issued_by: &str,
    now: i64,
    expires_at: Option<i64>,
) -> Result<Penalty, StoreError> {
    let allowed = match kind {
        "mute" => MUTE_SCOPES.contains(&scope),
        "ban" => BAN_SCOPES.contains(&scope),
        _ => false,
    };
    if !allowed {
        return Err(StoreError::Invalid("penalty kind or scope"));
    }
    if kind == "ban" && scope != "account" && target_value.is_none_or(|value| value.is_empty()) {
        return Err(StoreError::Invalid("penalty target"));
    }
    conn.execute(
        "INSERT INTO player_penalties
             (player_id, kind, scope, target_value, reason, issued_by, issued_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            player_id,
            kind,
            scope,
            target_value,
            reason,
            issued_by,
            now,
            expires_at
        ],
    )?;
    let id = conn.last_insert_rowid();
    Ok(conn.query_row(
        &format!("SELECT {PENALTY_COLUMNS} FROM player_penalties WHERE id = ?1"),
        params![id],
        penalty_row,
    )?)
}

pub fn list_penalties(
    conn: &Connection,
    player_id: i64,
    now: i64,
) -> Result<Vec<Penalty>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {PENALTY_COLUMNS} FROM player_penalties
          WHERE player_id = ?1 OR (kind = 'ban' AND scope = 'account'
                AND target_value = CAST(?1 AS TEXT))
          ORDER BY id DESC"
    ))?;
    let rows = statement.query_map(params![player_id], penalty_row)?;
    let mut penalties = rows.collect::<Result<Vec<_>, _>>()?;
    penalties.sort_by_key(|penalty| !penalty.active(now));
    Ok(penalties)
}

pub fn revoke_penalty(conn: &Connection, id: i64, now: i64) -> Result<(), StoreError> {
    let changed = conn.execute(
        "UPDATE player_penalties SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
        params![now, id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub id: i64,
    pub player_id: i64,
    pub player_name: Option<String>,
    pub reporter_player_id: Option<i64>,
    pub category: String,
    pub content: String,
    pub evidence: Value,
    pub status: String,
    pub resolution: Option<String>,
    pub handled_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub total_for_player: u32,
}

fn report_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Report> {
    let evidence: String = row.get(6)?;
    Ok(Report {
        id: row.get(0)?,
        player_id: row.get(1)?,
        player_name: row.get(2)?,
        reporter_player_id: row.get(3)?,
        category: row.get(4)?,
        content: row.get(5)?,
        evidence: serde_json::from_str(&evidence).unwrap_or(Value::Null),
        status: row.get(7)?,
        resolution: row.get(8)?,
        handled_by: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        total_for_player: row.get::<_, i64>(12)? as u32,
    })
}

const REPORT_SELECT: &str = "SELECT r.id, r.player_id, p.name, r.reporter_player_id,
        r.category, r.content, r.evidence, r.status, r.resolution, r.handled_by,
        r.created_at, r.updated_at,
        (SELECT COUNT(*) FROM admin_reports x WHERE x.player_id = r.player_id)
   FROM admin_reports r LEFT JOIN players p ON p.id = r.player_id";

pub fn list_reports(
    conn: &Connection,
    status: Option<&str>,
    offset: u32,
    limit: u32,
) -> Result<(Vec<Report>, u64), StoreError> {
    if let Some(status) = status
        && !REPORT_STATUSES.contains(&status)
    {
        return Err(StoreError::Invalid("report status"));
    }
    let (where_sql, values): (String, Vec<SqlValue>) = match status {
        Some(status) => (" WHERE r.status = ?".to_owned(), vec![text(status)]),
        None => (String::new(), Vec::new()),
    };
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM admin_reports r{where_sql}"),
        params_from_iter(values.iter()),
        |row| row.get(0),
    )?;
    let mut page_values = values;
    page_values.push(SqlValue::Integer(i64::from(limit)));
    page_values.push(SqlValue::Integer(i64::from(offset)));
    let mut statement = conn.prepare(&format!(
        "{REPORT_SELECT}{where_sql} ORDER BY r.created_at DESC, r.id DESC LIMIT ? OFFSET ?"
    ))?;
    let rows = statement.query_map(params_from_iter(page_values.iter()), report_row)?;
    Ok((rows.collect::<Result<Vec<_>, _>>()?, total as u64))
}

pub fn report(conn: &Connection, id: i64) -> Result<Report, StoreError> {
    conn.query_row(
        &format!("{REPORT_SELECT} WHERE r.id = ?1"),
        params![id],
        report_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

pub fn create_report(
    conn: &Connection,
    player_id: i64,
    reporter_player_id: Option<i64>,
    category: &str,
    content: &str,
    evidence: &Value,
    now: i64,
) -> Result<Report, StoreError> {
    if category.is_empty() || content.is_empty() {
        return Err(StoreError::Invalid("report"));
    }
    let exists: Option<i64> = conn
        .query_row(
            "SELECT id FROM players WHERE id = ?1",
            params![player_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StoreError::NotFound);
    }
    conn.execute(
        "INSERT INTO admin_reports
             (player_id, reporter_player_id, category, content, evidence, status,
              created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?6)",
        params![
            player_id,
            reporter_player_id,
            category,
            content,
            evidence.to_string(),
            now
        ],
    )?;
    report(conn, conn.last_insert_rowid())
}

pub fn set_report_status(
    conn: &Connection,
    id: i64,
    status: &str,
    resolution: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<Report, StoreError> {
    if !REPORT_STATUSES.contains(&status) {
        return Err(StoreError::Invalid("report status"));
    }
    let current = report(conn, id)?;
    if current.status != "open" && current.status != status {
        return Err(StoreError::Invalid("report transition"));
    }
    conn.execute(
        "UPDATE admin_reports
            SET status = ?1, resolution = COALESCE(?2, resolution), handled_by = ?3,
                updated_at = ?4
          WHERE id = ?5",
        params![status, resolution, actor, now, id],
    )?;
    report(conn, id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: i64,
    pub title: String,
    pub body_markdown: String,
    pub kind: String,
    pub rewards: Value,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub published_at: Option<i64>,
    pub published_by: Option<String>,
}

fn notice_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Notice> {
    let rewards: String = row.get(4)?;
    Ok(Notice {
        id: row.get(0)?,
        title: row.get(1)?,
        body_markdown: row.get(2)?,
        kind: row.get(3)?,
        rewards: serde_json::from_str(&rewards).unwrap_or(Value::Null),
        status: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        published_at: row.get(8)?,
        published_by: row.get(9)?,
    })
}

const NOTICE_COLUMNS: &str = "id, title, body_markdown, kind, rewards, status, created_at, \
     updated_at, published_at, published_by";

pub fn list_notices(
    conn: &Connection,
    offset: u32,
    limit: u32,
) -> Result<(Vec<Notice>, u64), StoreError> {
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM admin_notices WHERE status <> 'deleted'",
        [],
        |row| row.get(0),
    )?;
    let mut statement = conn.prepare(&format!(
        "SELECT {NOTICE_COLUMNS} FROM admin_notices WHERE status <> 'deleted'
          ORDER BY id DESC LIMIT ?1 OFFSET ?2"
    ))?;
    let rows = statement.query_map(params![limit, offset], notice_row)?;
    Ok((rows.collect::<Result<Vec<_>, _>>()?, total as u64))
}

pub fn notice(conn: &Connection, id: i64) -> Result<Notice, StoreError> {
    conn.query_row(
        &format!("SELECT {NOTICE_COLUMNS} FROM admin_notices WHERE id = ?1"),
        params![id],
        notice_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

pub fn create_notice(
    conn: &Connection,
    title: &str,
    body_markdown: &str,
    kind: &str,
    rewards: &Value,
    now: i64,
) -> Result<Notice, StoreError> {
    if title.trim().is_empty() {
        return Err(StoreError::Invalid("notice title"));
    }
    if !NOTICE_KINDS.contains(&kind) {
        return Err(StoreError::Invalid("notice kind"));
    }
    conn.execute(
        "INSERT INTO admin_notices
             (title, body_markdown, kind, rewards, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'draft', ?5, ?5)",
        params![title.trim(), body_markdown, kind, rewards.to_string(), now],
    )?;
    notice(conn, conn.last_insert_rowid())
}

pub fn update_notice(
    conn: &Connection,
    id: i64,
    title: Option<&str>,
    body_markdown: Option<&str>,
    kind: Option<&str>,
    rewards: Option<&Value>,
    now: i64,
) -> Result<Notice, StoreError> {
    let current = notice(conn, id)?;
    if current.status == "deleted" {
        return Err(StoreError::NotFound);
    }
    if let Some(kind) = kind
        && !NOTICE_KINDS.contains(&kind)
    {
        return Err(StoreError::Invalid("notice kind"));
    }
    conn.execute(
        "UPDATE admin_notices
            SET title = ?1, body_markdown = ?2, kind = ?3, rewards = ?4, updated_at = ?5
          WHERE id = ?6",
        params![
            title.map(str::trim).unwrap_or(&current.title),
            body_markdown.unwrap_or(&current.body_markdown),
            kind.unwrap_or(&current.kind),
            rewards
                .map(Value::to_string)
                .unwrap_or_else(|| current.rewards.to_string()),
            now,
            id
        ],
    )?;
    notice(conn, id)
}

/// Publishing snapshots the current text into the history table.
pub fn publish_notice(
    conn: &Connection,
    id: i64,
    actor: &str,
    now: i64,
) -> Result<Notice, StoreError> {
    let current = notice(conn, id)?;
    if current.status == "deleted" {
        return Err(StoreError::NotFound);
    }
    conn.execute(
        "INSERT INTO admin_notice_revisions
             (notice_id, title, body_markdown, kind, rewards, published_at, published_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            current.title,
            current.body_markdown,
            current.kind,
            current.rewards.to_string(),
            now,
            actor
        ],
    )?;
    conn.execute(
        "UPDATE admin_notices SET status = 'published', published_at = ?1, published_by = ?2,
                updated_at = ?1 WHERE id = ?3",
        params![now, actor, id],
    )?;
    notice(conn, id)
}

pub fn delete_notice(conn: &Connection, id: i64, now: i64) -> Result<(), StoreError> {
    let changed = conn.execute(
        "UPDATE admin_notices SET status = 'deleted', updated_at = ?1
          WHERE id = ?2 AND status <> 'deleted'",
        params![now, id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

pub fn notice_history(conn: &Connection, id: i64) -> Result<Vec<Value>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT title, body_markdown, kind, rewards, published_at, published_by
           FROM admin_notice_revisions
          WHERE notice_id = ?1 ORDER BY published_at DESC, id DESC",
    )?;
    let rows = statement.query_map(params![id], |row| {
        let rewards: String = row.get(3)?;
        Ok(json!({
            "title": row.get::<_, String>(0)?,
            "body_markdown": row.get::<_, String>(1)?,
            "kind": row.get::<_, String>(2)?,
            "rewards": serde_json::from_str::<Value>(&rewards).unwrap_or(Value::Null),
            "published_at": row.get::<_, i64>(4)?,
            "published_by": row.get::<_, String>(5)?,
        }))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Settings are a flat `category/key -> JSON value` map. Unknown keys survive
/// every write, which keeps future server options backward compatible.
pub fn settings(
    conn: &Connection,
) -> Result<BTreeMap<String, BTreeMap<String, Value>>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT category, setting_key, setting_value FROM admin_settings
          ORDER BY category, setting_key",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut map: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    for row in rows {
        let (category, key, value) = row?;
        map.entry(category)
            .or_default()
            .insert(key, serde_json::from_str(&value).unwrap_or(Value::Null));
    }
    Ok(map)
}

pub fn put_settings(
    conn: &mut Connection,
    category: &str,
    entries: &Map<String, Value>,
    actor: &str,
    now: i64,
) -> Result<(), StoreError> {
    if category.trim().is_empty() || category.len() > 64 {
        return Err(StoreError::Invalid("settings category"));
    }
    let transaction = conn.transaction()?;
    for (key, value) in entries {
        if key.trim().is_empty() || key.len() > 128 {
            return Err(StoreError::Invalid("settings key"));
        }
        transaction.execute(
            "INSERT INTO admin_settings
                 (category, setting_key, setting_value, updated_at, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (category, setting_key)
             DO UPDATE SET setting_value = excluded.setting_value,
                           updated_at = excluded.updated_at,
                           updated_by = excluded.updated_by",
            params![category, key, value.to_string(), now, actor],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub conditions: Value,
    pub rewards: Value,
    pub enabled: bool,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn activity_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Activity> {
    let conditions: String = row.get(3)?;
    let rewards: String = row.get(4)?;
    Ok(Activity {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        conditions: serde_json::from_str(&conditions).unwrap_or(Value::Null),
        rewards: serde_json::from_str(&rewards).unwrap_or(Value::Null),
        enabled: row.get::<_, i64>(5)? != 0,
        starts_at: row.get(6)?,
        ends_at: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

const ACTIVITY_COLUMNS: &str = "id, name, description, conditions, rewards, enabled, starts_at, \
     ends_at, created_at, updated_at";

pub fn activities(conn: &Connection) -> Result<Vec<Activity>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {ACTIVITY_COLUMNS} FROM admin_activities ORDER BY id DESC"
    ))?;
    let rows = statement.query_map([], activity_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn activity(conn: &Connection, id: i64) -> Result<Activity, StoreError> {
    conn.query_row(
        &format!("SELECT {ACTIVITY_COLUMNS} FROM admin_activities WHERE id = ?1"),
        params![id],
        activity_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

#[allow(clippy::too_many_arguments)]
pub fn create_activity(
    conn: &Connection,
    name: &str,
    description: &str,
    conditions: &Value,
    rewards: &Value,
    enabled: bool,
    starts_at: Option<i64>,
    ends_at: Option<i64>,
    now: i64,
) -> Result<Activity, StoreError> {
    if name.trim().is_empty() {
        return Err(StoreError::Invalid("activity name"));
    }
    crate::client_notice::validate_activity_conditions(conditions).map_err(StoreError::Invalid)?;
    crate::client_notice::validate_activity_rewards(rewards, None).map_err(StoreError::Invalid)?;
    if starts_at
        .zip(ends_at)
        .is_some_and(|(start, end)| start >= end)
    {
        return Err(StoreError::Invalid("activity time range"));
    }
    conn.execute(
        "INSERT INTO admin_activities
             (name, description, conditions, rewards, enabled, starts_at, ends_at,
              created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            name.trim(),
            description,
            conditions.to_string(),
            rewards.to_string(),
            i64::from(enabled),
            starts_at,
            ends_at,
            now
        ],
    )?;
    activity(conn, conn.last_insert_rowid())
}

/// Patch semantics: `None` keeps the stored value, so a panel can toggle
/// `enabled` alone without re-sending the whole record.
#[allow(clippy::too_many_arguments)]
pub fn update_activity(
    conn: &Connection,
    id: i64,
    name: Option<&str>,
    description: Option<&str>,
    conditions: Option<&Value>,
    rewards: Option<&Value>,
    enabled: Option<bool>,
    starts_at: Option<Option<i64>>,
    ends_at: Option<Option<i64>>,
    now: i64,
) -> Result<Activity, StoreError> {
    let current = activity(conn, id)?;
    if let Some(conditions) = conditions {
        crate::client_notice::validate_activity_conditions(conditions)
            .map_err(StoreError::Invalid)?;
    }
    if let Some(rewards) = rewards {
        crate::client_notice::validate_activity_rewards(rewards, None)
            .map_err(StoreError::Invalid)?;
    }
    if enabled.unwrap_or(current.enabled) {
        crate::client_notice::validate_activity_conditions(
            conditions.unwrap_or(&current.conditions),
        )
        .map_err(StoreError::Invalid)?;
        crate::client_notice::validate_activity_rewards(rewards.unwrap_or(&current.rewards), None)
            .map_err(StoreError::Invalid)?;
    }
    if starts_at
        .unwrap_or(current.starts_at)
        .zip(ends_at.unwrap_or(current.ends_at))
        .is_some_and(|(start, end)| start >= end)
    {
        return Err(StoreError::Invalid("activity time range"));
    }
    conn.execute(
        "UPDATE admin_activities
            SET name = ?1, description = ?2, conditions = ?3, rewards = ?4, enabled = ?5,
                starts_at = ?6, ends_at = ?7, updated_at = ?8
          WHERE id = ?9",
        params![
            name.map(str::trim).unwrap_or(&current.name),
            description.unwrap_or(&current.description),
            conditions
                .map(Value::to_string)
                .unwrap_or_else(|| current.conditions.to_string()),
            rewards
                .map(Value::to_string)
                .unwrap_or_else(|| current.rewards.to_string()),
            i64::from(enabled.unwrap_or(current.enabled)),
            starts_at.unwrap_or(current.starts_at),
            ends_at.unwrap_or(current.ends_at),
            now,
            id
        ],
    )?;
    activity(conn, id)
}

pub fn delete_activity(conn: &Connection, id: i64) -> Result<(), StoreError> {
    let changed = conn.execute("DELETE FROM admin_activities WHERE id = ?1", params![id])?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShopItem {
    pub id: i64,
    pub name: String,
    pub item_type: String,
    pub price: i64,
    pub currency: String,
    pub stock: Option<i64>,
    pub enabled: bool,
    pub description: String,
    pub payload: Value,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Canonical currencies accepted by the native purchase handler. Legacy rows
/// and requests used both singular names and the wire aliases.
pub fn canonical_shop_currency(value: &str) -> Option<&'static str> {
    match value.trim() {
        "star_coin" | "star_coins" | "cash" => Some("star_coins"),
        "raw_stone" | "raw_stones" | "gem" => Some("raw_stones"),
        _ => None,
    }
}

/// The executable part of a shop payload. Unknown fields stay untouched so
/// plugins can extend a product without this module inventing their meaning.
pub struct NormalizedShopPayload {
    pub value: Value,
    pub type_ids: Vec<u32>,
    pub grant_currency: Option<&'static str>,
    pub grant_amount: Option<u64>,
}

pub fn normalize_shop_payload(value: &Value) -> Result<NormalizedShopPayload, StoreError> {
    let object = value
        .as_object()
        .ok_or(StoreError::Invalid("shop payload object"))?;
    if object.contains_key("type_ids")
        && (object.contains_key("type_id") || object.contains_key("client_type_id"))
    {
        return Err(StoreError::Invalid("shop payload type ids"));
    }
    let raw_ids: Vec<&Value> = if let Some(items) = object.get("type_ids") {
        items
            .as_array()
            .ok_or(StoreError::Invalid("shop payload type ids"))?
            .iter()
            .collect()
    } else {
        object
            .get("type_id")
            .or_else(|| object.get("client_type_id"))
            .into_iter()
            .collect()
    };
    if raw_ids.is_empty() {
        return Err(StoreError::Invalid("shop payload type ids"));
    }
    let mut type_ids = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let id = raw
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .filter(|id| *id > 0)
            .ok_or(StoreError::Invalid("shop payload type id"))?;
        if !type_ids.contains(&id) {
            type_ids.push(id);
        }
    }
    let grant_currency = object
        .get("grant_currency")
        .map(|value| {
            value
                .as_str()
                .and_then(canonical_shop_currency)
                .ok_or(StoreError::Invalid("shop grant currency"))
        })
        .transpose()?;
    let grant_amount = object
        .get("grant_amount")
        .map(|value| {
            value
                .as_u64()
                .filter(|amount| (1..=i32::MAX as u64).contains(amount))
                .ok_or(StoreError::Invalid("shop grant amount"))
        })
        .transpose()?;
    if grant_currency.is_some() != grant_amount.is_some() {
        return Err(StoreError::Invalid("shop grant currency or amount"));
    }
    let mut value = value.clone();
    if let (Some(currency), Some(object)) = (grant_currency, value.as_object_mut()) {
        object.insert("grant_currency".to_owned(), json!(currency));
    }
    Ok(NormalizedShopPayload {
        value,
        type_ids,
        grant_currency,
        grant_amount,
    })
}

fn shop_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ShopItem> {
    let payload: String = row.get(8)?;
    Ok(ShopItem {
        id: row.get(0)?,
        name: row.get(1)?,
        item_type: row.get(2)?,
        price: row.get(3)?,
        currency: row.get(4)?,
        stock: row.get(5)?,
        enabled: row.get::<_, i64>(6)? != 0,
        description: row.get(7)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

const SHOP_COLUMNS: &str = "id, name, item_type, price, currency, stock, enabled, description, \
     payload, created_at, updated_at";

pub fn shop_items(conn: &Connection) -> Result<Vec<ShopItem>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SHOP_COLUMNS} FROM admin_shop_items ORDER BY id"
    ))?;
    let rows = statement.query_map([], shop_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn shop_item(conn: &Connection, id: i64) -> Result<ShopItem, StoreError> {
    conn.query_row(
        &format!("SELECT {SHOP_COLUMNS} FROM admin_shop_items WHERE id = ?1"),
        params![id],
        shop_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

#[allow(clippy::too_many_arguments)]
pub fn create_shop_item(
    conn: &Connection,
    name: &str,
    item_type: &str,
    price: i64,
    currency: &str,
    stock: Option<i64>,
    enabled: bool,
    description: &str,
    payload: &Value,
    now: i64,
) -> Result<ShopItem, StoreError> {
    if name.trim().is_empty() || item_type.trim().is_empty() {
        return Err(StoreError::Invalid("shop item"));
    }
    if !(0..=i32::MAX as i64).contains(&price) || stock.is_some_and(|stock| stock < 0) {
        return Err(StoreError::Invalid("shop price or stock"));
    }
    let currency = canonical_shop_currency(currency).ok_or(StoreError::Invalid("shop currency"))?;
    let payload = normalize_shop_payload(payload)?.value;
    conn.execute(
        "INSERT INTO admin_shop_items
             (name, item_type, price, currency, stock, enabled, description, payload,
              created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            name.trim(),
            item_type.trim(),
            price,
            currency,
            stock,
            i64::from(enabled),
            description,
            payload.to_string(),
            now
        ],
    )?;
    shop_item(conn, conn.last_insert_rowid())
}

#[allow(clippy::too_many_arguments)]
pub fn update_shop_item(
    conn: &Connection,
    id: i64,
    name: Option<&str>,
    item_type: Option<&str>,
    price: Option<i64>,
    currency: Option<&str>,
    stock: Option<Option<i64>>,
    enabled: Option<bool>,
    description: Option<&str>,
    payload: Option<&Value>,
    now: i64,
) -> Result<ShopItem, StoreError> {
    let current = shop_item(conn, id)?;
    if name.is_some_and(|name| name.trim().is_empty())
        || item_type.is_some_and(|item_type| item_type.trim().is_empty())
    {
        return Err(StoreError::Invalid("shop item"));
    }
    if price.is_some_and(|price| !(0..=i32::MAX as i64).contains(&price))
        || stock.flatten().is_some_and(|stock| stock < 0)
    {
        return Err(StoreError::Invalid("shop price or stock"));
    }
    let currency = currency
        .map(|currency| {
            canonical_shop_currency(currency).ok_or(StoreError::Invalid("shop currency"))
        })
        .transpose()?;
    let payload = payload
        .map(|payload| normalize_shop_payload(payload).map(|payload| payload.value))
        .transpose()?;
    conn.execute(
        "UPDATE admin_shop_items
            SET name = ?1, item_type = ?2, price = ?3, currency = ?4, stock = ?5, enabled = ?6,
                description = ?7, payload = ?8, updated_at = ?9
          WHERE id = ?10",
        params![
            name.map(str::trim).unwrap_or(&current.name),
            item_type.map(str::trim).unwrap_or(&current.item_type),
            price.unwrap_or(current.price),
            currency.unwrap_or(&current.currency),
            stock.unwrap_or(current.stock),
            i64::from(enabled.unwrap_or(current.enabled)),
            description.unwrap_or(&current.description),
            payload
                .as_ref()
                .map(Value::to_string)
                .unwrap_or_else(|| current.payload.to_string()),
            now,
            id
        ],
    )?;
    shop_item(conn, id)
}

pub fn delete_shop_item(conn: &Connection, id: i64) -> Result<(), StoreError> {
    let changed = conn.execute("DELETE FROM admin_shop_items WHERE id = ?1", params![id])?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plugin {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub permissions: Value,
    pub entry: Option<String>,
    pub directory: String,
    pub enabled: bool,
    pub discovered_at: i64,
    pub updated_at: i64,
}

fn plugin_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Plugin> {
    let permissions: String = row.get(3)?;
    Ok(Plugin {
        plugin_id: row.get(0)?,
        name: row.get(1)?,
        version: row.get(2)?,
        permissions: serde_json::from_str(&permissions).unwrap_or(Value::Null),
        entry: row.get(4)?,
        directory: row.get(5)?,
        enabled: row.get::<_, i64>(6)? != 0,
        discovered_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

const PLUGIN_COLUMNS: &str = "plugin_id, name, version, permissions, entry, directory, enabled, \
     discovered_at, updated_at";

pub fn plugins(conn: &Connection) -> Result<Vec<Plugin>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {PLUGIN_COLUMNS} FROM admin_plugins ORDER BY plugin_id"
    ))?;
    let rows = statement.query_map([], plugin_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn plugin(conn: &Connection, plugin_id: &str) -> Result<Plugin, StoreError> {
    conn.query_row(
        &format!("SELECT {PLUGIN_COLUMNS} FROM admin_plugins WHERE plugin_id = ?1"),
        params![plugin_id],
        plugin_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

/// Record one manifest. Enabling state and the permission list are stored;
/// nothing from the plugin is ever executed.
pub fn upsert_plugin(conn: &Connection, plugin: &Plugin) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO admin_plugins
             (plugin_id, name, version, permissions, entry, directory, enabled,
              discovered_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
         ON CONFLICT (plugin_id) DO UPDATE SET
             name = excluded.name, version = excluded.version,
             permissions = excluded.permissions, entry = excluded.entry,
             directory = excluded.directory, updated_at = excluded.updated_at",
        params![
            plugin.plugin_id,
            plugin.name,
            plugin.version,
            plugin.permissions.to_string(),
            plugin.entry,
            plugin.directory,
            i64::from(plugin.enabled),
            plugin.updated_at
        ],
    )?;
    Ok(())
}

pub fn set_plugin_enabled(
    conn: &Connection,
    plugin_id: &str,
    enabled: bool,
    now: i64,
) -> Result<Plugin, StoreError> {
    let changed = conn.execute(
        "UPDATE admin_plugins SET enabled = ?1, updated_at = ?2 WHERE plugin_id = ?3",
        params![i64::from(enabled), now, plugin_id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    plugin(conn, plugin_id)
}

pub fn delete_plugin(conn: &Connection, plugin_id: &str) -> Result<Plugin, StoreError> {
    let current = plugin(conn, plugin_id)?;
    conn.execute(
        "DELETE FROM admin_plugins WHERE plugin_id = ?1",
        params![plugin_id],
    )?;
    Ok(current)
}

// --------------------------------------------------------- seasons/loading ----

#[derive(Clone, Debug, PartialEq)]
pub struct Season {
    pub season_id: i64,
    pub name: String,
    pub enabled: bool,
    pub updated_at: i64,
    pub updated_by: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadingAsset {
    pub logical_name: String,
    pub file_name: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub enabled: bool,
    pub updated_at: i64,
    pub updated_by: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadingConfig {
    pub exists: bool,
    pub season_id: Option<i64>,
    pub image: Option<String>,
    pub enabled: bool,
    pub updated_at: Option<i64>,
    pub updated_by: Option<String>,
}

const SEASON_COLUMNS: &str = "season_id, name, enabled, updated_at, updated_by";
const LOADING_ASSET_COLUMNS: &str =
    "logical_name, file_name, content_type, size_bytes, enabled, updated_at, updated_by";

fn season_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Season> {
    Ok(Season {
        season_id: row.get(0)?,
        name: row.get(1)?,
        enabled: row.get::<_, i64>(2)? != 0,
        updated_at: row.get(3)?,
        updated_by: row.get(4)?,
    })
}

fn loading_asset_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LoadingAsset> {
    Ok(LoadingAsset {
        logical_name: row.get(0)?,
        file_name: row.get(1)?,
        content_type: row.get(2)?,
        size_bytes: row.get(3)?,
        enabled: row.get::<_, i64>(4)? != 0,
        updated_at: row.get(5)?,
        updated_by: row.get(6)?,
    })
}

pub fn seasons(conn: &Connection) -> Result<Vec<Season>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SEASON_COLUMNS} FROM admin_seasons ORDER BY season_id"
    ))?;
    let rows = statement.query_map([], season_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn season(conn: &Connection, season_id: i64) -> Result<Season, StoreError> {
    conn.query_row(
        &format!("SELECT {SEASON_COLUMNS} FROM admin_seasons WHERE season_id = ?1"),
        params![season_id],
        season_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

pub fn create_season(
    conn: &Connection,
    season_id: i64,
    name: &str,
    enabled: bool,
    actor: &str,
    now: i64,
) -> Result<Season, StoreError> {
    if !(1..=MAX_SEASON_ID).contains(&season_id) {
        return Err(StoreError::Invalid("season id"));
    }
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(StoreError::Invalid("season name"));
    }
    let exists: Option<i64> = conn
        .query_row(
            "SELECT season_id FROM admin_seasons WHERE season_id = ?1",
            params![season_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_some() {
        return Err(StoreError::Invalid("season already exists"));
    }
    conn.execute(
        "INSERT INTO admin_seasons (season_id, name, enabled, updated_at, updated_by)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![season_id, name, i64::from(enabled), now, actor],
    )?;
    season(conn, season_id)
}

pub fn update_season(
    conn: &Connection,
    season_id: i64,
    name: Option<&str>,
    enabled: Option<bool>,
    actor: &str,
    now: i64,
) -> Result<Season, StoreError> {
    let current = season(conn, season_id)?;
    let next_name = match name {
        Some(value) => {
            let value = value.trim();
            if value.is_empty() || value.chars().count() > 120 {
                return Err(StoreError::Invalid("season name"));
            }
            value.to_owned()
        }
        None => current.name,
    };
    let next_enabled = enabled.unwrap_or(current.enabled);
    if !next_enabled && config_references_season(conn, season_id)? {
        return Err(StoreError::Invalid("selected season cannot be disabled"));
    }
    conn.execute(
        "UPDATE admin_seasons
            SET name = ?1, enabled = ?2, updated_at = ?3, updated_by = ?4
          WHERE season_id = ?5",
        params![next_name, i64::from(next_enabled), now, actor, season_id],
    )?;
    season(conn, season_id)
}

pub fn delete_season(conn: &Connection, season_id: i64) -> Result<(), StoreError> {
    if config_references_season(conn, season_id)? {
        return Err(StoreError::Invalid("selected season cannot be deleted"));
    }
    let changed = conn.execute(
        "DELETE FROM admin_seasons WHERE season_id = ?1",
        params![season_id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

fn config_references_season(conn: &Connection, season_id: i64) -> Result<bool, StoreError> {
    let selected: Option<Option<i64>> = conn
        .query_row(
            "SELECT season_id FROM admin_loading_config WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(selected.flatten() == Some(season_id))
}

pub fn loading_assets(conn: &Connection) -> Result<Vec<LoadingAsset>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {LOADING_ASSET_COLUMNS} FROM admin_loading_assets ORDER BY logical_name"
    ))?;
    let rows = statement.query_map([], loading_asset_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn loading_asset(conn: &Connection, logical_name: &str) -> Result<LoadingAsset, StoreError> {
    conn.query_row(
        &format!(
            "SELECT {LOADING_ASSET_COLUMNS} FROM admin_loading_assets WHERE logical_name = ?1"
        ),
        params![logical_name],
        loading_asset_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

pub fn create_loading_asset(
    conn: &Connection,
    logical_name: &str,
    file_name: &str,
    content_type: &str,
    size_bytes: i64,
    actor: &str,
    now: i64,
) -> Result<LoadingAsset, StoreError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT logical_name FROM admin_loading_assets WHERE logical_name = ?1",
            params![logical_name],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_some() {
        return Err(StoreError::Invalid("loading asset already exists"));
    }
    conn.execute(
        "INSERT INTO admin_loading_assets
             (logical_name, file_name, content_type, size_bytes, enabled,
              updated_at, updated_by)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
        params![
            logical_name,
            file_name,
            content_type,
            size_bytes,
            now,
            actor
        ],
    )?;
    loading_asset(conn, logical_name)
}

pub fn set_loading_asset_enabled(
    conn: &Connection,
    logical_name: &str,
    enabled: bool,
    actor: &str,
    now: i64,
) -> Result<LoadingAsset, StoreError> {
    if !enabled && config_references_image(conn, logical_name)? {
        return Err(StoreError::Invalid(
            "selected loading asset cannot be disabled",
        ));
    }
    let changed = conn.execute(
        "UPDATE admin_loading_assets
            SET enabled = ?1, updated_at = ?2, updated_by = ?3
          WHERE logical_name = ?4",
        params![i64::from(enabled), now, actor, logical_name],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    loading_asset(conn, logical_name)
}

pub fn delete_loading_asset(conn: &Connection, logical_name: &str) -> Result<(), StoreError> {
    if config_references_image(conn, logical_name)? {
        return Err(StoreError::Invalid(
            "selected loading asset cannot be deleted",
        ));
    }
    let changed = conn.execute(
        "DELETE FROM admin_loading_assets WHERE logical_name = ?1",
        params![logical_name],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

fn config_references_image(conn: &Connection, logical_name: &str) -> Result<bool, StoreError> {
    let selected: Option<Option<String>> = conn
        .query_row(
            "SELECT image FROM admin_loading_config WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(selected.flatten().as_deref() == Some(logical_name))
}

pub fn loading_config(conn: &Connection) -> Result<LoadingConfig, StoreError> {
    conn.query_row(
        "SELECT season_id, image, enabled, updated_at, updated_by
           FROM admin_loading_config WHERE id = 1",
        [],
        |row| {
            Ok(LoadingConfig {
                exists: true,
                season_id: row.get(0)?,
                image: row.get(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
                updated_at: Some(row.get(3)?),
                updated_by: Some(row.get(4)?),
            })
        },
    )
    .optional()
    .map(Option::unwrap_or_default)
    .map_err(StoreError::from)
}

pub fn save_loading_config(
    conn: &Connection,
    season_id: Option<i64>,
    image: Option<&str>,
    enabled: bool,
    actor: &str,
    now: i64,
) -> Result<LoadingConfig, StoreError> {
    conn.execute(
        "INSERT INTO admin_loading_config
             (id, season_id, image, enabled, updated_at, updated_by)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (id) DO UPDATE SET
             season_id = excluded.season_id,
             image = excluded.image,
             enabled = excluded.enabled,
             updated_at = excluded.updated_at,
             updated_by = excluded.updated_by",
        params![season_id, image, i64::from(enabled), now, actor],
    )?;
    loading_config(conn)
}

pub fn notifications(conn: &Connection, player_id: i64) -> Result<Vec<Value>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT id, title, body, kind, created_by, created_at, read_at
           FROM player_notifications WHERE player_id = ?1
          ORDER BY created_at DESC, id DESC",
    )?;
    let rows = statement.query_map(params![player_id], |row| {
        Ok(json!({
            "id": row.get::<_, i64>(0)?,
            "title": row.get::<_, String>(1)?,
            "body": row.get::<_, String>(2)?,
            "kind": row.get::<_, String>(3)?,
            "created_by": row.get::<_, String>(4)?,
            "created_at": row.get::<_, i64>(5)?,
            "read_at": row.get::<_, Option<i64>>(6)?,
        }))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn create_notification(
    conn: &Connection,
    player_id: i64,
    title: &str,
    body: &str,
    actor: &str,
    now: i64,
) -> Result<i64, StoreError> {
    if title.trim().is_empty() {
        return Err(StoreError::Invalid("notification title"));
    }
    conn.execute(
        "INSERT INTO player_notifications (player_id, title, body, kind, created_by, created_at)
         VALUES (?1, ?2, ?3, 'notice', ?4, ?5)",
        params![player_id, title.trim(), body, actor, now],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn player_devices(conn: &Connection, player_id: i64) -> Result<Vec<Value>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT device_id, first_seen, last_seen FROM player_devices
          WHERE player_id = ?1 ORDER BY last_seen DESC",
    )?;
    let rows = statement.query_map(params![player_id], |row| {
        Ok(json!({
            "device_id": row.get::<_, String>(0)?,
            "first_seen": row.get::<_, i64>(1)?,
            "last_seen": row.get::<_, i64>(2)?,
        }))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn audit(
    conn: &Connection,
    actor: &str,
    role: &str,
    action: &str,
    target: &str,
    detail: &Value,
    now: i64,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO admin_audit (actor, role, action, target, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![actor, role, action, target, detail.to_string(), now],
    )?;
    Ok(())
}

pub fn audit_entries(
    conn: &Connection,
    offset: u32,
    limit: u32,
) -> Result<(Vec<Value>, u64), StoreError> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM admin_audit", [], |row| row.get(0))?;
    let mut statement = conn.prepare(
        "SELECT id, actor, role, action, target, detail, created_at
           FROM admin_audit ORDER BY id DESC LIMIT ?1 OFFSET ?2",
    )?;
    let rows = statement.query_map(params![limit, offset], |row| {
        let detail: String = row.get(5)?;
        Ok(json!({
            "id": row.get::<_, i64>(0)?,
            "actor": row.get::<_, String>(1)?,
            "role": row.get::<_, String>(2)?,
            "action": row.get::<_, String>(3)?,
            "target": row.get::<_, String>(4)?,
            "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
            "created_at": row.get::<_, i64>(6)?,
        }))
    })?;
    Ok((rows.collect::<Result<Vec<_>, _>>()?, total as u64))
}

/// Live player/room/chat state written by the runtime agent. Every field is
/// optional so a partial snapshot never breaks the panel.
pub struct LiveSnapshot {
    pub generated_at: Option<i64>,
    pub online: BTreeMap<i64, Value>,
    pub rooms: Vec<Value>,
    pub chat_total: Option<i64>,
}

impl LiveSnapshot {
    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    /// Snapshot timestamps are usually seconds but the runtime also accepts
    /// milliseconds. Expired snapshots stay readable for room inspection, but
    /// must not be presented as current online state.
    pub fn generated_at_seconds(&self) -> Option<i64> {
        self.generated_at.map(|timestamp| {
            if timestamp >= 1_000_000_000_000 {
                timestamp / 1000
            } else {
                timestamp
            }
        })
    }

    pub fn is_fresh(&self, now: i64) -> bool {
        self.generated_at_seconds()
            .and_then(|timestamp| now.checked_sub(timestamp))
            .is_some_and(|age| (0..=10).contains(&age))
    }

    pub fn online_count(&self) -> usize {
        self.online.len()
    }

    pub fn not_in_room(&self) -> usize {
        self.online
            .values()
            .filter(|entry| entry.get("room_id").is_none_or(Value::is_null))
            .count()
    }
}

fn id_of(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

                                                      /// `{"generated_at":0,"chat_total":0,"online_players":[{"player_id":1,"room_id":2}],
///   "rooms":[{"room_id":2,"player_ids":[1]}]}`.
/// Arrays of bare ids are accepted for both lists.
pub fn read_live(path: &Path) -> Option<LiveSnapshot> {
    let bytes = std::fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    parse_live(&value)
}

/// Parse a snapshot that was already read from disk. Admin handlers use this
/// to build room and player indexes from one consistent snapshot.
pub fn parse_live(value: &Value) -> Option<LiveSnapshot> {
    if !value.is_object() {
        return None;
    }
    let mut online = BTreeMap::new();
    let players = value
        .get("online_players")
        .or_else(|| value.get("online"))
        .or_else(|| value.get("players"));
    if let Some(players) = players {
        match players {
            Value::Array(items) => {
                for item in items {
                    if let Some(id) = id_of(item) {
                        online.insert(id, json!({ "player_id": id }));
                    } else if let Some(id) = item
                        .get("player_id")
                        .or_else(|| item.get("id"))
                        .and_then(id_of)
                    {
                        let mut entry = item.clone();
                        entry["player_id"] = json!(id);
                        online.insert(id, entry);
                    }
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    if let Ok(id) = key.parse::<i64>() {
                        let mut entry = item.clone();
                        entry["player_id"] = json!(id);
                        online.insert(id, entry);
                    }
                }
            }
            _ => {}
        }
    }
    let mut rooms = Vec::new();
    if let Some(items) = value.get("rooms").and_then(Value::as_array) {
        for item in items {
            rooms.push(item.clone());
            let Some(room_id) = item.get("room_id").and_then(id_of) else {
                continue;
            };
            let members = item
                .get("player_ids")
                .or_else(|| item.get("members"))
                .and_then(Value::as_array);
            for member in members.into_iter().flatten() {
                let Some(player_id) = id_of(member).or_else(|| {
                    member
                        .get("player_id")
                        .or_else(|| member.get("id"))
                        .and_then(id_of)
                }) else {
                    continue;
                };
                if let Some(entry) = online.get_mut(&player_id)
                    && entry.get("room_id").is_none_or(Value::is_null)
                {
                    entry["room_id"] = json!(room_id);
                }
            }
        }
    }
    Some(LiveSnapshot {
        generated_at: value.get("generated_at").and_then(id_of),
        online,
        rooms,
        chat_total: value.get("chat_total").and_then(id_of),
    })
}


