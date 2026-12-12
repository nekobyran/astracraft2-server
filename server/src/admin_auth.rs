//! Administrator accounts, roles and short-lived bearer sessions.
//!
//! Passwords are only stored as Argon2id PHC strings; plaintext never reaches
//! the database or any response body. The pre-existing access-profile token
//! keeps working as an owner-level actor so an existing deployment never gets
//! locked out by the introduction of named accounts.

use std::fmt;

use std::path::Path;

use argon2::password_hash::{PasswordHash, PasswordHasher, SaltString};
use argon2::{Argon2, PasswordVerifier};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

/// Session lifetime. Short-lived for an internal panel, long enough to work.
pub const SESSION_TTL_SECONDS: i64 = 8 * 3600;
const PASSWORD_MIN_CHARS: usize = 6;
const PASSWORD_MAX_CHARS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Moderator,
    Admin,
    Owner,
}

impl Role {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "moderator" => Some(Self::Moderator),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Moderator => "moderator",
        }
    }

    /// Content, settings, activities, shop and plugin management.
    pub fn can_manage_content(self) -> bool {
        self >= Self::Admin
    }

    /// Mute, ban, report handling and single-player notifications.
    pub fn can_moderate_players(self) -> bool {
        true
    }

    /// Soft delete and restore of player accounts.
    pub fn can_delete_players(self) -> bool {
        self >= Self::Admin
    }

    /// Admin account and role management stays with the owner.
    pub fn can_manage_admins(self) -> bool {
        self == Self::Owner
    }

    pub fn can_read_audit(self) -> bool {
        self >= Self::Admin
    }

    /// Game-side administrator level carried by `c_player_data` 1502.
    /// `0` is a normal player; the stored role is the only source.
    pub const fn admin_level(self) -> u8 {
        match self {
            Self::Moderator => 1,
            Self::Admin => 2,
            Self::Owner => 3,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One resolved caller. `name` is the account name or `"access-profile"` for
/// the legacy bearer token.
#[derive(Clone, Debug)]
pub struct Actor {
    pub name: String,
    pub role: Role,
    pub must_change_password: bool,
}

impl Actor {
    pub fn profile() -> Self {
        Self {
            name: "access-profile".to_owned(),
            role: Role::Owner,
            must_change_password: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminAccount {
    pub id: i64,
    pub username: String,
    pub role: Role,
    pub enabled: bool,
    pub must_change_password: bool,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// Failures carry a short token only; no password material is ever included.
#[derive(Debug)]
pub enum AuthError {
    InvalidCredentials,
    Disabled,
    WeakPassword,
    NotFound,
    Exists,
    Storage(rusqlite::Error),
    Random,
    Hash,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCredentials => "wrong administrator user name or password",
            Self::Disabled => "administrator account is disabled",
            Self::WeakPassword => "password must be 6..=64 printable characters",
            Self::NotFound => "administrator account not found",
            Self::Exists => "administrator account already exists",
            Self::Storage(_) => "administrator storage error",
            Self::Random => "random source unavailable",
            Self::Hash => "password hash operation failed",
        })
    }
}

impl std::error::Error for AuthError {}

impl From<rusqlite::Error> for AuthError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

pub fn hash_password(password: &str) -> Result<String, AuthError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| AuthError::Random)?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| AuthError::Hash)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| AuthError::Hash)
}

fn verify_password(stored: &str, password: &str) -> Result<bool, AuthError> {
    let parsed = PasswordHash::new(stored).map_err(|_| AuthError::Hash)?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

pub fn check_password(password: &str) -> Result<(), AuthError> {
    let length = password.chars().count();
    if !(PASSWORD_MIN_CHARS..=PASSWORD_MAX_CHARS).contains(&length)
        || password.chars().any(char::is_control)
    {
        return Err(AuthError::WeakPassword);
    }
    Ok(())
}

fn new_token() -> Result<String, AuthError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| AuthError::Random)?;
    Ok(raw.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn account_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AdminAccount> {
    let role: String = row.get("role")?;
    Ok(AdminAccount {
        id: row.get("id")?,
        username: row.get("username")?,
        role: Role::parse(&role).unwrap_or(Role::Moderator),
        enabled: row.get::<_, i64>("enabled")? != 0,
        must_change_password: row.get::<_, i64>("must_change_password")? != 0,
        created_at: row.get("created_at")?,
        last_login_at: row.get("last_login_at")?,
    })
}

const ACCOUNT_COLUMNS: &str = "id, username, role, enabled, must_change_password, created_at, \
     last_login_at";

/// No built-in password. Bootstrap only on an explicit local operator request.
pub fn ensure_default_admin(conn: &Connection, now: i64, _server_host: &str) -> Result<bool, AuthError> {
    let existing: i64 = conn.query_row("SELECT COUNT(*) FROM admin_accounts", [], |row| row.get(0))?;
    if existing > 0 { return Ok(false); }
    let Ok(password) = std::env::var("ASTRACRAFT_INITIAL_ADMIN_PASSWORD") else { return Ok(false) };
    check_password(&password)?;
    let hash = hash_password(&password)?;
    conn.execute("INSERT INTO admin_accounts (username, password_hash, role, enabled, must_change_password, created_at)
                  VALUES ('owner', ?1, 'owner', 1, 1, ?2)", params![hash,now])?;
    Ok(true)
}

pub fn list_accounts(conn: &Connection) -> Result<Vec<AdminAccount>, AuthError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {ACCOUNT_COLUMNS} FROM admin_accounts ORDER BY id"
    ))?;
    let rows = statement.query_map([], account_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn load_account(conn: &Connection, id: i64) -> Result<AdminAccount, AuthError> {
    conn.query_row(
        &format!("SELECT {ACCOUNT_COLUMNS} FROM admin_accounts WHERE id = ?1"),
        params![id],
        account_row,
    )
    .optional()?
    .ok_or(AuthError::NotFound)
}

pub fn create_account(
    conn: &Connection,
    username: &str,
    password: &str,
    role: Role,
    now: i64,
) -> Result<AdminAccount, AuthError> {
    check_password(password)?;
    let username = username.trim();
    if username.is_empty() || username.len() > 64 {
        return Err(AuthError::WeakPassword);
    }
    let exists: Option<i64> = conn
        .query_row(
            "SELECT id FROM admin_accounts WHERE username = ?1 COLLATE NOCASE",
            params![username],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_some() {
        return Err(AuthError::Exists);
    }
    let hash = hash_password(password)?;
    conn.execute(
        "INSERT INTO admin_accounts
             (username, password_hash, role, enabled, must_change_password, created_at)
         VALUES (?1, ?2, ?3, 1, 0, ?4)",
        params![username, hash, role.as_str(), now],
    )?;
    load_account(conn, conn.last_insert_rowid())
}

pub fn update_account(
    conn: &Connection,
    id: i64,
    role: Option<Role>,
    enabled: Option<bool>,
    reset_password: Option<&str>,
) -> Result<AdminAccount, AuthError> {
    let current = load_account(conn, id)?;
    if let Some(role) = role
        && role != current.role
    {
        conn.execute(
            "UPDATE admin_accounts SET role = ?1 WHERE id = ?2",
            params![role.as_str(), id],
        )?;
    }
    if let Some(enabled) = enabled
        && enabled != current.enabled
    {
        conn.execute(
            "UPDATE admin_accounts SET enabled = ?1 WHERE id = ?2",
            params![i64::from(enabled), id],
        )?;
        if !enabled {
            conn.execute(
                "DELETE FROM admin_sessions WHERE admin_id = ?1",
                params![id],
            )?;
        }
    }
    if let Some(password) = reset_password {
        check_password(password)?;
        let hash = hash_password(password)?;
        conn.execute(
            "UPDATE admin_accounts SET password_hash = ?1, must_change_password = 1 WHERE id = ?2",
            params![hash, id],
        )?;
        conn.execute(
            "DELETE FROM admin_sessions WHERE admin_id = ?1",
            params![id],
        )?;
    }
    load_account(conn, id)
}

pub fn delete_account(conn: &Connection, id: i64) -> Result<(), AuthError> {
    ensure_binding_schema(conn)?;
    let owners: i64 = conn.query_row(
        "SELECT COUNT(*) FROM admin_accounts WHERE role = 'owner' AND enabled = 1 AND id <> ?1",
        params![id],
        |row| row.get(0),
    )?;
    let target = load_account(conn, id)?;
    if target.role == Role::Owner && owners == 0 {
        return Err(AuthError::Disabled);
    }
    conn.execute(
        "DELETE FROM admin_sessions WHERE admin_id = ?1",
        params![id],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO admin_binding_revocations (player_id, created_at)
         SELECT player_id, CAST(strftime('%s', 'now') AS INTEGER)
           FROM admin_player_bindings WHERE admin_id = ?1",
        params![id],
    )?;
    conn.execute(
        "DELETE FROM admin_player_bindings WHERE admin_id = ?1",
        params![id],
    )?;
    let removed = conn.execute("DELETE FROM admin_accounts WHERE id = ?1", params![id])?;
    if removed == 0 {
        return Err(AuthError::NotFound);
    }
    Ok(())
}

/// Verify a name/password pair and issue a fresh session token.
pub fn login(
    conn: &Connection,
    username: &str,
    password: &str,
    now: i64,
) -> Result<(AdminAccount, String, i64), AuthError> {
    let row: Option<(i64, String, i64)> = conn
        .query_row(
            "SELECT id, password_hash, enabled FROM admin_accounts
              WHERE username = ?1 COLLATE NOCASE",
            params![username.trim()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((id, hash, enabled)) = row else {
        return Err(AuthError::InvalidCredentials);
    };
    if !verify_password(&hash, password)? {
        return Err(AuthError::InvalidCredentials);
    }
    if enabled == 0 {
        return Err(AuthError::Disabled);
    }
    conn.execute(
        "DELETE FROM admin_sessions WHERE expires_at <= ?1",
        params![now],
    )?;
    let token = new_token()?;
    let expires_at = now + SESSION_TTL_SECONDS;
    conn.execute(
        "INSERT INTO admin_sessions (token, admin_id, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![token, id, now, expires_at],
    )?;
    conn.execute(
        "UPDATE admin_accounts SET last_login_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok((load_account(conn, id)?, token, expires_at))
}

/// Resolve a session token to its account. Expired sessions are dropped.
pub fn resolve_session(
    conn: &Connection,
    token: &str,
    now: i64,
) -> Result<Option<AdminAccount>, AuthError> {
    let row: Option<(i64, i64)> = conn
        .query_row(
            "SELECT admin_id, expires_at FROM admin_sessions WHERE token = ?1",
            params![token],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((admin_id, expires_at)) = row else {
        return Ok(None);
    };
    if expires_at <= now {
        conn.execute(
            "DELETE FROM admin_sessions WHERE token = ?1",
            params![token],
        )?;
        return Ok(None);
    }
    let account = load_account(conn, admin_id)?;
    if !account.enabled {
        return Ok(None);
    }
    Ok(Some(account))
}

pub fn change_password(
    conn: &Connection,
    admin_id: i64,
    current: &str,
    new_password: &str,
    keep_token: Option<&str>,
) -> Result<(), AuthError> {
    let hash: String = conn
        .query_row(
            "SELECT password_hash FROM admin_accounts WHERE id = ?1",
            params![admin_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(AuthError::NotFound)?;
    if !verify_password(&hash, current)? {
        return Err(AuthError::InvalidCredentials);
    }
    check_password(new_password)?;
    let new_hash = hash_password(new_password)?;
    conn.execute(
        "UPDATE admin_accounts SET password_hash = ?1, must_change_password = 0 WHERE id = ?2",
        params![new_hash, admin_id],
    )?;
    match keep_token {
        Some(token) => conn.execute(
            "DELETE FROM admin_sessions WHERE admin_id = ?1 AND token <> ?2",
            params![admin_id, token],
        )?,
        None => conn.execute(
            "DELETE FROM admin_sessions WHERE admin_id = ?1",
            params![admin_id],
        )?,
    };
    Ok(())
}

/// Open the shared SQLite file and make sure the admin account schema exists.
/// Returns whether the default owner was inserted or migrated.
pub fn open_with_default(path: &Path, now: i64, server_host: &str) -> Result<bool, AuthError> {
    #[cfg(target_os = "android")]
    crate::sqlite_diagnostics::clear_for_database(path);
    let connection = Connection::open(path).map_err(|error| {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::log_database_path_state(path);
        crate::sqlite_diagnostics::report_storage_error("admin startup open", error)
    })?;
    crate::admin_store::ensure_schema(&connection).map_err(|error| {
        let source = match error {
            crate::admin_store::StoreError::Storage(source) => source,
            _ => rusqlite::Error::InvalidQuery,
        };
        AuthError::Storage(crate::sqlite_diagnostics::report_storage_error(
            "admin startup schema",
            source,
        ))
    })?;
    let result = ensure_default_admin(&connection, now, server_host);
    #[cfg(target_os = "android")]
    if let Err(AuthError::Storage(error)) = &result {
        crate::sqlite_diagnostics::log_storage_error("admin startup owner", error);
    }
    result
}

// ------------------------------------------------------- player bindings ----

/// One real administrator account bound to one game `player_id`/GUID. The
/// binding is the only source of a player's `admin_level`; client input never
/// supplies the level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerAdminBinding {
    pub player_id: i64,
    pub admin_id: i64,
    pub username: String,
    pub role: Role,
    pub created_at: i64,
    pub updated_at: i64,
}

impl PlayerAdminBinding {
    pub const fn admin_level(&self) -> u8 {
        self.role.admin_level()
    }
}

const BINDING_COLUMNS: &str = "b.player_id, b.admin_id, a.username, a.role, b.created_at, \
     b.updated_at";

/// Additive table; safe to call on every admin/game startup.
pub fn ensure_binding_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS admin_player_bindings (
             player_id INTEGER PRIMARY KEY,
             admin_id INTEGER NOT NULL UNIQUE,
             created_at INTEGER NOT NULL,
             updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS admin_binding_revocations (
             player_id INTEGER PRIMARY KEY,
             created_at INTEGER NOT NULL
         );",
    )
}

fn binding_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlayerAdminBinding> {
    let role: String = row.get(3)?;
    Ok(PlayerAdminBinding {
        player_id: row.get(0)?,
        admin_id: row.get(1)?,
        username: row.get(2)?,
        // Unknown text never grants a level.
        role: Role::parse(&role).unwrap_or(Role::Moderator),
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

fn binding_query(
    conn: &Connection,
    filter: &str,
    key: i64,
) -> Result<PlayerAdminBinding, AuthError> {
    let sql = format!(
        "SELECT {BINDING_COLUMNS}
           FROM admin_player_bindings b
           JOIN admin_accounts a ON a.id = b.admin_id
          WHERE a.enabled = 1 AND {filter}"
    );
    conn.query_row(&sql, params![key], binding_row)
        .optional()?
        .ok_or(AuthError::NotFound)
}

fn binding_optional(
    conn: &Connection,
    filter: &str,
    key: i64,
) -> Result<Option<PlayerAdminBinding>, AuthError> {
    let sql = format!(
        "SELECT {BINDING_COLUMNS}
           FROM admin_player_bindings b
           JOIN admin_accounts a ON a.id = b.admin_id
          WHERE a.enabled = 1 AND {filter}"
    );
    Ok(conn.query_row(&sql, params![key], binding_row).optional()?)
}

pub fn list_bindings(conn: &Connection) -> Result<Vec<PlayerAdminBinding>, AuthError> {
    ensure_binding_schema(conn)?;
    let mut statement = conn.prepare(&format!(
        "SELECT {BINDING_COLUMNS}
           FROM admin_player_bindings b
           JOIN admin_accounts a ON a.id = b.admin_id
          WHERE a.enabled = 1
          ORDER BY b.player_id"
    ))?;
    let rows = statement.query_map([], binding_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn binding_for_player(
    conn: &Connection,
    player_id: i64,
) -> Result<Option<PlayerAdminBinding>, AuthError> {
    ensure_binding_schema(conn)?;
    binding_optional(conn, "b.player_id = ?1", player_id)
}

pub fn binding_for_admin(
    conn: &Connection,
    admin_id: i64,
) -> Result<Option<PlayerAdminBinding>, AuthError> {
    ensure_binding_schema(conn)?;
    binding_optional(conn, "b.admin_id = ?1", admin_id)
}

/// Bind one enabled administrator account to one game player. Re-binding
/// either side replaces its previous pair, keeping both sides unique.
pub fn bind_player(
    conn: &Connection,
    admin_id: i64,
    player_id: i64,
    now: i64,
) -> Result<PlayerAdminBinding, AuthError> {
    ensure_binding_schema(conn)?;
    if player_id <= 0 {
        return Err(AuthError::NotFound);
    }
    let account = load_account(conn, admin_id)?;
    if !account.enabled {
        return Err(AuthError::Disabled);
    }
    let player_exists: Option<i64> = conn
        .query_row(
            "SELECT id FROM players WHERE id = ?1",
            params![player_id],
            |row| row.get(0),
        )
        .optional()?;
    if player_exists.is_none() {
        return Err(AuthError::NotFound);
    }
    conn.execute(
        "DELETE FROM admin_player_bindings WHERE player_id = ?1 OR admin_id = ?2",
        params![player_id, admin_id],
    )?;
    conn.execute(
        "DELETE FROM admin_binding_revocations WHERE player_id = ?1",
        params![player_id],
    )?;
    conn.execute(
        "INSERT INTO admin_player_bindings (player_id, admin_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)",
        params![player_id, admin_id, now],
    )?;
    binding_query(conn, "b.player_id = ?1", player_id)
}

pub fn unbind_player(conn: &Connection, player_id: i64) -> Result<bool, AuthError> {
    ensure_binding_schema(conn)?;
    let removed = conn.execute(
        "DELETE FROM admin_player_bindings WHERE player_id = ?1",
        params![player_id],
    )? > 0;
    if removed {
        // One persisted "send level 0 once" marker for the next live sync.
        conn.execute(
            "INSERT OR REPLACE INTO admin_binding_revocations (player_id, created_at)
             VALUES (?1, CAST(strftime('%s', 'now') AS INTEGER))",
            params![player_id],
        )?;
    }
    Ok(removed)
}

/// Game-path lookup over a short-lived read-only connection. A missing table,
/// missing account or disabled account is a real level of `0`; nothing is
/// fabricated from the client payload.
pub fn binding_for_player_at(path: &Path, player_id: i64) -> Option<PlayerAdminBinding> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let _ = connection.busy_timeout(std::time::Duration::from_millis(250));
    binding_optional(&connection, "b.player_id = ?1", player_id)
        .ok()
        .flatten()
}

pub fn player_admin_level(path: &Path, player_id: i64) -> u8 {
    binding_for_player_at(path, player_id)
        .map(|binding| binding.admin_level())
        .unwrap_or(0)
}

/// Live-sync state for `c_player_data`: a real binding, a one-shot level-0
/// notice left by an unbind, or nothing at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerAdminState {
    Bound(u8),
    Revoked,
    None,
}

pub fn player_admin_state(path: &Path, player_id: i64) -> PlayerAdminState {
    let Ok(connection) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return PlayerAdminState::None;
    };
    let _ = connection.busy_timeout(std::time::Duration::from_millis(250));
    let row: Option<(Option<String>, Option<i64>)> = connection
        .query_row(
            "SELECT
                 (SELECT a.role FROM admin_player_bindings b
                    JOIN admin_accounts a ON a.id = b.admin_id
                   WHERE a.enabled = 1 AND b.player_id = ?1),
                 (SELECT 1 FROM admin_binding_revocations WHERE player_id = ?1)",
            params![player_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    match row {
        Some((Some(role), _)) => Role::parse(&role)
            .map(|role| PlayerAdminState::Bound(role.admin_level()))
            .unwrap_or(PlayerAdminState::None),
        Some((None, Some(_))) => PlayerAdminState::Revoked,
        _ => PlayerAdminState::None,
    }
}

/// Consume one unbind notice. Returns `true` only for the sync that actually
/// deleted it, so later frames stop carrying the level-0 record.
pub fn take_revocation(path: &Path, player_id: i64) -> bool {
    let Ok(connection) = Connection::open(path) else {
        return false;
    };
    connection
        .execute(
            "DELETE FROM admin_binding_revocations WHERE player_id = ?1",
            params![player_id],
        )
        .map(|removed| removed > 0)
        .unwrap_or(false)
}


