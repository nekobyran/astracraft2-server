//! Persistent private-server clans and administrator operations.
//!
//! This is an independent service domain. No original-client clan protocol is
//! inferred or emitted. Role concepts were informed by the public Nakama group
//! model: https://heroiclabs.com/docs/nakama/concepts/groups/

#![allow(clippy::result_large_err)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::admin::{AdminState, error, json_rejection, now_seconds};
use crate::admin_api::{MAX_PAGE, blocking, forbidden, open_db, parse_id, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};

const MAX_MEMBERS: i64 = 50;
const MAX_OFFICERS: i64 = 2;
// The client configuration gives 7; its character-counting unit is unknown.
// This service counts Unicode scalar values.
const MAX_NAME: usize = 7;
const MAX_TEXT: usize = 256;

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/clans", get(list_clans_http).post(create_clan_http))
        .route(
            "/clans/{id}",
            get(clan_detail_http)
                .patch(update_clan_http)
                .delete(disband_http),
        )
        .route(
            "/clans/{id}/members/{player_id}",
            put(put_member_http).delete(remove_member_http),
        )
        .route("/clans/{id}/leader", put(transfer_http))
        .route("/clans/{id}/applications", axum::routing::post(apply_http))
        .route("/clans/{id}/applications/{player_id}", put(decide_http))
}

/// The generic player purge recognizes `owner_player_id`; the delete trigger
/// also removes children when that purge uses a connection without FK checks.
pub(crate) fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS clans (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             name TEXT NOT NULL COLLATE NOCASE UNIQUE,
             description TEXT NOT NULL,
             owner_player_id INTEGER NOT NULL REFERENCES players(id),
             created_at INTEGER NOT NULL,
             updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS clan_members (
             clan_id INTEGER NOT NULL REFERENCES clans(id) ON DELETE CASCADE,
             player_id INTEGER NOT NULL UNIQUE REFERENCES players(id),
             role TEXT NOT NULL CHECK(role IN ('leader','officer','member')),
             joined_at INTEGER NOT NULL,
             PRIMARY KEY (clan_id, player_id)
         );
         CREATE UNIQUE INDEX IF NOT EXISTS clan_single_leader
             ON clan_members(clan_id) WHERE role = 'leader';
         CREATE TABLE IF NOT EXISTS clan_applications (
             clan_id INTEGER NOT NULL REFERENCES clans(id) ON DELETE CASCADE,
             player_id INTEGER NOT NULL REFERENCES players(id),
             message TEXT NOT NULL,
             applied_at INTEGER NOT NULL,
             PRIMARY KEY (clan_id, player_id)
         );
         CREATE INDEX IF NOT EXISTS clan_applications_by_player ON clan_applications(player_id);
         CREATE TRIGGER IF NOT EXISTS clans_remove_children AFTER DELETE ON clans BEGIN
             DELETE FROM clan_members WHERE clan_id = OLD.id;
             DELETE FROM clan_applications WHERE clan_id = OLD.id;
         END;",
    )
}

fn open_clans(path: &Path) -> Result<Connection, ClanError> {
    let conn = open_db(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA foreign_keys = ON")?;
    ensure_schema(&conn)?;
    Ok(conn)
}

#[derive(Debug)]
pub(crate) enum ClanError {
    Store(StoreError),
    NotFound,
    Forbidden,
    Invalid(&'static str),
    Conflict(&'static str),
}

impl From<StoreError> for ClanError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<rusqlite::Error> for ClanError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(StoreError::Storage(error))
    }
}

fn clan_error(failure: ClanError) -> Response {
    match failure {
        ClanError::Store(error) => store_error(error),
        ClanError::NotFound => error(StatusCode::NOT_FOUND, "not_found", "record not found"),
        ClanError::Forbidden => forbidden("clan action"),
        ClanError::Invalid(field) => error(StatusCode::BAD_REQUEST, "bad_request", field),
        ClanError::Conflict(code) => error(StatusCode::CONFLICT, code, code),
    }
}

/// Future authenticated game callers pass their own player id. Administrator
/// HTTP handlers pass the resolved panel actor, never a claimed player role.
#[derive(Clone)]
pub(crate) enum ClanActor {
    Admin(Actor),
    Player(i64),
}

/// Private-server game commands; the acting player is supplied separately by
/// the authenticated GameSession and never comes from this request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameClanRequest {
    List {
        query: String,
        offset: u32,
    },
    Pending {
        clan_id: i64,
    },
    Create {
        name: String,
        description: String,
    },
    Edit {
        clan_id: i64,
        name: String,
        description: String,
    },
    Apply {
        clan_id: i64,
        message: String,
    },
    Review {
        clan_id: i64,
        player_id: i64,
        approve: bool,
    },
    Leave {
        clan_id: i64,
    },
    Remove {
        clan_id: i64,
        player_id: i64,
    },
    Role {
        clan_id: i64,
        player_id: i64,
        role: String,
    },
    Transfer {
        clan_id: i64,
        player_id: i64,
    },
    Disband {
        clan_id: i64,
    },
}

pub(crate) fn parse_game_request(value: &Value) -> Result<GameClanRequest, &'static str> {
    fn id(value: &Value, key: &str) -> Result<i64, &'static str> {
        let text = value.get(key).and_then(Value::as_str).ok_or("编号无效")?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("编号无效");
        }
        text.parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or("编号无效")
    }
    fn required(value: &Value, key: &str) -> Result<String, &'static str> {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or("战队信息无效")
    }
    fn optional(value: &Value, key: &str) -> Result<String, &'static str> {
        match value.get(key) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(text)) => Ok(text.clone()),
            _ => Err("战队信息无效"),
        }
    }
    let clan = || id(value, "clan_id");
    let player = || id(value, "player_id");
    match value.get("op").and_then(Value::as_str) {
        Some("clan_list") => {
            let offset = match value.get("offset") {
                None | Some(Value::Null) => 0,
                Some(value) => value
                    .as_u64()
                    .and_then(|offset| u32::try_from(offset).ok())
                    .ok_or("分页位置无效")?,
            };
            Ok(GameClanRequest::List {
                query: optional(value, "query")?,
                offset,
            })
        }
        Some("clan_pending") => Ok(GameClanRequest::Pending { clan_id: clan()? }),
        Some("clan_create") => Ok(GameClanRequest::Create {
            name: required(value, "name")?,
            description: optional(value, "description")?,
        }),
        Some("clan_edit") => Ok(GameClanRequest::Edit {
            clan_id: clan()?,
            name: required(value, "name")?,
            description: required(value, "description")?,
        }),
        Some("clan_apply") => Ok(GameClanRequest::Apply {
            clan_id: clan()?,
            message: optional(value, "message")?,
        }),
        Some("clan_review") => Ok(GameClanRequest::Review {
            clan_id: clan()?,
            player_id: player()?,
            approve: value
                .get("approve")
                .and_then(Value::as_bool)
                .ok_or("审批结果无效")?,
        }),
        Some("clan_leave") => Ok(GameClanRequest::Leave { clan_id: clan()? }),
        Some("clan_remove") => Ok(GameClanRequest::Remove {
            clan_id: clan()?,
            player_id: player()?,
        }),
        Some("clan_role") => Ok(GameClanRequest::Role {
            clan_id: clan()?,
            player_id: player()?,
            role: required(value, "role")?,
        }),
        Some("clan_transfer") => Ok(GameClanRequest::Transfer {
            clan_id: clan()?,
            player_id: player()?,
        }),
        Some("clan_disband") => Ok(GameClanRequest::Disband { clan_id: clan()? }),
        _ => Err("不支持的战队请求"),
    }
}

impl ClanActor {
    fn audit_identity(&self) -> (String, &'static str) {
        match self {
            Self::Admin(actor) => (actor.name.clone(), actor.role.as_str()),
            Self::Player(id) => (format!("player:{id}"), "player"),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ClanSummary {
    #[serde(serialize_with = "serialize_id")]
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) description: String,
    #[serde(serialize_with = "serialize_id")]
    pub(crate) owner_id: i64,
    pub(crate) owner_name: String,
    pub(crate) member_count: i64,
    pub(crate) officer_count: i64,
    pub(crate) created_at: i64,
    pub(crate) updated_at: i64,
}

#[derive(Debug, Serialize)]
pub(crate) struct ClanMember {
    #[serde(serialize_with = "serialize_id")]
    player_id: i64,
    name: String,
    enabled: bool,
    role: String,
    joined_at: i64,
}

#[derive(Debug, Serialize)]
pub(crate) struct ClanApplication {
    #[serde(serialize_with = "serialize_id")]
    player_id: i64,
    name: String,
    enabled: bool,
    message: String,
    applied_at: i64,
}

#[derive(Debug, Serialize)]
pub(crate) struct ClanDetail {
    #[serde(flatten)]
    pub(crate) clan: ClanSummary,
    members: Vec<ClanMember>,
    applications: Vec<ClanApplication>,
}

/// Internal recipients captured by the same transaction as a clan mutation.
/// Only a generic refresh is sent; each client reloads its own authorized view.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ClanRefresh {
    pub(crate) clan_id: i64,
    pub(crate) members: Vec<i64>,
    pub(crate) departed: Vec<i64>,
    pub(crate) review: Option<ClanReview>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ClanReview {
    pub(crate) player_id: i64,
    pub(crate) approve: bool,
}

impl ClanRefresh {
    fn from_detail(detail: &ClanDetail) -> Self {
        Self {
            clan_id: detail.clan.id,
            members: detail
                .members
                .iter()
                .map(|member| member.player_id)
                .collect(),
            departed: Vec::new(),
            review: None,
        }
    }

    fn after_disband(detail: &ClanDetail) -> Self {
        let mut refresh = Self::from_detail(detail);
        refresh.departed = std::mem::take(&mut refresh.members);
        refresh
    }

    pub(crate) fn valid(&self) -> bool {
        self.clan_id > 0
            && self.members.len() <= MAX_MEMBERS as usize
            && self.departed.len() <= MAX_MEMBERS as usize
            && self.members.iter().chain(&self.departed).all(|id| *id > 0)
            && self
                .review
                .as_ref()
                .is_none_or(|review| review.player_id > 0)
    }
}

pub(crate) struct GameClanOutcome {
    pub(crate) event: Value,
    pub(crate) refresh: Option<ClanRefresh>,
}

fn serialize_id<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IdInput {
    Number(i64),
    Text(String),
}

impl IdInput {
    fn into_id(self) -> Result<i64, Response> {
        let text = match self {
            Self::Number(value) => value.to_string(),
            Self::Text(value) => value,
        };
        parse_id(&text)
    }
}

const CLAN_SELECT: &str = "SELECT c.id, c.name, c.description, c.owner_player_id, p.name,
    (SELECT COUNT(*) FROM clan_members m WHERE m.clan_id = c.id),
    (SELECT COUNT(*) FROM clan_members m WHERE m.clan_id = c.id AND m.role = 'officer'),
    c.created_at, c.updated_at FROM clans c JOIN players p ON p.id = c.owner_player_id";

fn summary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClanSummary> {
    Ok(ClanSummary {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        owner_id: row.get(3)?,
        owner_name: row.get(4)?,
        member_count: row.get(5)?,
        officer_count: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

pub(crate) fn clan_detail(conn: &Connection, id: i64) -> Result<ClanDetail, ClanError> {
    let clan = conn
        .query_row(&format!("{CLAN_SELECT} WHERE c.id = ?1"), [id], summary_row)
        .optional()?
        .ok_or(ClanError::NotFound)?;
    let mut query = conn.prepare(
        "SELECT m.player_id, p.name, p.enabled, m.role, m.joined_at
         FROM clan_members m JOIN players p ON p.id = m.player_id
         WHERE m.clan_id = ?1
         ORDER BY CASE m.role WHEN 'leader' THEN 0 WHEN 'officer' THEN 1 ELSE 2 END,
                  m.joined_at, m.player_id",
    )?;
    let members = query
        .query_map([id], |row| {
            Ok(ClanMember {
                player_id: row.get(0)?,
                name: row.get(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
                role: row.get(3)?,
                joined_at: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut query = conn.prepare(
        "SELECT a.player_id, p.name, p.enabled, a.message, a.applied_at
         FROM clan_applications a JOIN players p ON p.id = a.player_id
         WHERE a.clan_id = ?1 ORDER BY a.applied_at, a.player_id",
    )?;
    let applications = query
        .query_map([id], |row| {
            Ok(ClanApplication {
                player_id: row.get(0)?,
                name: row.get(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
                message: row.get(3)?,
                applied_at: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ClanDetail {
        clan,
        members,
        applications,
    })
}

/// The authenticated player's own clan, with only the fields needed by the
/// game. This read never includes pending applications or admin-only data.
pub(crate) fn player_snapshot(
    conn: &Connection,
    player_id: i64,
) -> rusqlite::Result<Option<Value>> {
    let available: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='clans')",
        [],
        |row| row.get(0),
    )?;
    if !available {
        return Ok(None);
    }
    let mut query = conn.prepare(
        "SELECT c.id, c.name, c.description, viewer_membership.role, m.player_id, p.name, m.role
         FROM clan_members viewer_membership
         JOIN players viewer ON viewer.id = viewer_membership.player_id AND viewer.enabled = 1
         JOIN clans c ON c.id = viewer_membership.clan_id
         JOIN clan_members m ON m.clan_id = c.id
         JOIN players p ON p.id = m.player_id
         WHERE viewer_membership.player_id = ?1
         ORDER BY CASE m.role WHEN 'leader' THEN 0 WHEN 'officer' THEN 1 ELSE 2 END,
                  m.joined_at, m.player_id",
    )?;
    let rows = query
        .query_map([player_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let Some((id, name, description, viewer_role, _, _, _)) = rows.first() else {
        return Ok(None);
    };
    let members = rows
        .iter()
        .map(|(_, _, _, _, id, name, role)| {
            json!({"player_id": id.to_string(), "name": name, "role": role})
        })
        .collect::<Vec<_>>();
    Ok(Some(
        json!({"id": id.to_string(), "name": name, "description": description, "viewer_role": viewer_role, "members": members}),
    ))
}

fn valid_name(value: &str) -> Result<String, ClanError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > MAX_NAME || value.chars().any(char::is_control) {
        return Err(ClanError::Invalid("name must be 1..=7 Unicode characters"));
    }
    Ok(value.to_owned())
}

fn valid_text(value: &str) -> Result<String, ClanError> {
    if value.chars().count() > MAX_TEXT {
        return Err(ClanError::Invalid("text must be at most 256 characters"));
    }
    Ok(value.trim().to_owned())
}

fn ensure_player(conn: &Connection, player: i64) -> Result<(), ClanError> {
    if player <= 0 {
        return Err(ClanError::Invalid("invalid player"));
    }
    let enabled: Option<bool> = conn
        .query_row(
            "SELECT enabled FROM players WHERE id = ?1",
            [player],
            |row| row.get(0),
        )
        .optional()?;
    if enabled != Some(true) {
        return Err(ClanError::Invalid("player is unavailable"));
    }
    Ok(())
}

fn member_role(conn: &Connection, id: i64, player: i64) -> Result<Option<String>, ClanError> {
    Ok(conn
        .query_row(
            "SELECT role FROM clan_members WHERE clan_id = ?1 AND player_id = ?2",
            params![id, player],
            |row| row.get(0),
        )
        .optional()?)
}

fn require_manager(
    conn: &Connection,
    actor: &ClanActor,
    id: i64,
    leader_only: bool,
) -> Result<(), ClanError> {
    match actor {
        ClanActor::Admin(actor) if actor.role.can_manage_content() => Ok(()),
        ClanActor::Admin(_) => Err(ClanError::Forbidden),
        ClanActor::Player(player) => {
            ensure_player(conn, *player)?;
            let role = member_role(conn, id, *player)?;
            if role.as_deref() == Some("leader")
                || (!leader_only && role.as_deref() == Some("officer"))
            {
                Ok(())
            } else {
                Err(ClanError::Forbidden)
            }
        }
    }
}

fn require_self_or_admin(
    conn: &Connection,
    actor: &ClanActor,
    player: i64,
) -> Result<(), ClanError> {
    match actor {
        ClanActor::Admin(actor) if actor.role.can_manage_content() => Ok(()),
        ClanActor::Player(id) if *id == player => ensure_player(conn, *id),
        _ => Err(ClanError::Forbidden),
    }
}

fn ensure_unaffiliated(conn: &Connection, player: i64) -> Result<(), ClanError> {
    let joined: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM clan_members WHERE player_id = ?1)",
        [player],
        |row| row.get(0),
    )?;
    if joined {
        Err(ClanError::Conflict("already_member"))
    } else {
        Ok(())
    }
}

fn transact<T>(
    conn: &mut Connection,
    actor: &ClanActor,
    action: &'static str,
    work: impl FnOnce(&Transaction<'_>, i64) -> Result<(T, i64, Value), ClanError>,
) -> Result<T, ClanError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_seconds();
    let (result, id, detail) = work(&tx, now)?;
    let (name, role) = actor.audit_identity();
    store::audit(
        &tx,
        &name,
        role,
        action,
        &format!("clan:{id}"),
        &detail,
        now,
    )?;
    tx.commit()?;
    Ok(result)
}

fn ensure_name_available(
    conn: &Connection,
    name: &str,
    except: Option<i64>,
) -> Result<(), ClanError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM clans WHERE name = ?1 COLLATE NOCASE AND (?2 IS NULL OR id != ?2)",
            params![name, except],
            |row| row.get(0),
        )
        .optional()?;
    if found.is_some() {
        Err(ClanError::Conflict("duplicate_name"))
    } else {
        Ok(())
    }
}

pub(crate) fn create_clan(
    conn: &mut Connection,
    actor: &ClanActor,
    name: &str,
    description: &str,
    owner: i64,
) -> Result<ClanDetail, ClanError> {
    let name = valid_name(name)?;
    let description = valid_text(description)?;
    transact(conn, actor, "clan.create", |tx, now| {
        require_self_or_admin(tx, actor, owner)?;
        ensure_player(tx, owner)?;
        ensure_unaffiliated(tx, owner)?;
        ensure_name_available(tx, &name, None)?;
        tx.execute(
            "INSERT INTO clans(name,description,owner_player_id,created_at,updated_at) VALUES (?1,?2,?3,?4,?4)",
            params![name, description, owner, now],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO clan_members(clan_id,player_id,role,joined_at) VALUES (?1,?2,'leader',?3)",
            params![id, owner, now],
        )?;
        tx.execute(
            "DELETE FROM clan_applications WHERE player_id = ?1",
            [owner],
        )?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"owner_id": owner.to_string()}),
        ))
    })
}

pub(crate) fn update_clan(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
    name: Option<&str>,
    description: Option<&str>,
) -> Result<ClanDetail, ClanError> {
    let name = name.map(valid_name).transpose()?;
    let description = description.map(valid_text).transpose()?;
    if name.is_none() && description.is_none() {
        return Err(ClanError::Invalid("nothing to update"));
    }
    transact(conn, actor, "clan.update", |tx, now| {
        clan_detail(tx, id)?;
        require_manager(tx, actor, id, false)?;
        if let Some(name) = name.as_deref() {
            ensure_name_available(tx, name, Some(id))?;
        }
        tx.execute(
            "UPDATE clans SET name = COALESCE(?1,name), description = COALESCE(?2,description), updated_at = ?3 WHERE id = ?4",
            params![name,description,now,id],
        )?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"name_changed":name.is_some(),"description_changed":description.is_some()}),
        ))
    })
}

fn touch(conn: &Connection, id: i64, now: i64) -> Result<(), ClanError> {
    conn.execute(
        "UPDATE clans SET updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(())
}

pub(crate) fn put_member(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
    player: i64,
    role: &str,
) -> Result<ClanDetail, ClanError> {
    if !matches!(role, "officer" | "member") {
        return Err(ClanError::Invalid("role must be officer or member"));
    }
    transact(conn, actor, "clan.member.put", |tx, now| {
        let clan = clan_detail(tx, id)?;
        require_manager(tx, actor, id, true)?;
        ensure_player(tx, player)?;
        let old = member_role(tx, id, player)?;
        if old.as_deref() == Some("leader") {
            return Err(ClanError::Conflict("leader_locked"));
        }
        if old.is_none() && matches!(actor, ClanActor::Player(_)) {
            return Err(ClanError::Forbidden);
        }
        if old.is_none() {
            ensure_unaffiliated(tx, player)?;
            if clan.clan.member_count >= MAX_MEMBERS {
                return Err(ClanError::Conflict("clan_full"));
            }
        }
        if role == "officer"
            && old.as_deref() != Some("officer")
            && clan.clan.officer_count >= MAX_OFFICERS
        {
            return Err(ClanError::Conflict("officer_limit"));
        }
        tx.execute(
            "INSERT INTO clan_members(clan_id,player_id,role,joined_at) VALUES (?1,?2,?3,?4)
             ON CONFLICT(clan_id,player_id) DO UPDATE SET role = excluded.role",
            params![id, player, role, now],
        )?;
        if old.is_none() {
            tx.execute(
                "DELETE FROM clan_applications WHERE player_id = ?1",
                [player],
            )?;
        }
        touch(tx, id, now)?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"player_id":player.to_string(),"role":role}),
        ))
    })
}

pub(crate) fn remove_member(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
    player: i64,
) -> Result<ClanDetail, ClanError> {
    transact(conn, actor, "clan.member.remove", |tx, now| {
        clan_detail(tx, id)?;
        let target = member_role(tx, id, player)?.ok_or(ClanError::NotFound)?;
        if target == "leader" {
            return Err(ClanError::Conflict("leader_locked"));
        }
        match actor {
            ClanActor::Admin(actor) if actor.role.can_manage_content() => {}
            ClanActor::Player(id_player) => {
                ensure_player(tx, *id_player)?;
                let role = member_role(tx, id, *id_player)?;
                let can_remove = *id_player == player
                    || role.as_deref() == Some("leader")
                    || (role.as_deref() == Some("officer") && target == "member");
                if !can_remove {
                    return Err(ClanError::Forbidden);
                }
            }
            _ => return Err(ClanError::Forbidden),
        }
        tx.execute(
            "DELETE FROM clan_members WHERE clan_id = ?1 AND player_id = ?2",
            params![id, player],
        )?;
        touch(tx, id, now)?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"player_id":player.to_string()}),
        ))
    })
}

pub(crate) fn transfer_leadership(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
    player: i64,
) -> Result<ClanDetail, ClanError> {
    transact(conn, actor, "clan.transfer", |tx, now| {
        let clan = clan_detail(tx, id)?;
        require_manager(tx, actor, id, true)?;
        ensure_player(tx, player)?;
        if clan.clan.owner_id == player {
            return Err(ClanError::Conflict("already_leader"));
        }
        if member_role(tx, id, player)?.is_none() {
            return Err(ClanError::NotFound);
        }
        tx.execute(
            "UPDATE clan_members SET role = 'member' WHERE clan_id = ?1 AND player_id = ?2",
            params![id, clan.clan.owner_id],
        )?;
        tx.execute(
            "UPDATE clan_members SET role = 'leader' WHERE clan_id = ?1 AND player_id = ?2",
            params![id, player],
        )?;
        tx.execute(
            "UPDATE clans SET owner_player_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![player, now, id],
        )?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"old_owner_id":clan.clan.owner_id.to_string(),"owner_id":player.to_string()}),
        ))
    })
}

pub(crate) fn submit_application(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
    player: i64,
    message: &str,
) -> Result<ClanDetail, ClanError> {
    let message = valid_text(message)?;
    transact(conn, actor, "clan.apply", |tx, now| {
        clan_detail(tx, id)?;
        require_self_or_admin(tx, actor, player)?;
        ensure_player(tx, player)?;
        ensure_unaffiliated(tx, player)?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM clan_applications WHERE clan_id = ?1 AND player_id = ?2)",
            params![id, player],
            |row| row.get(0),
        )?;
        if existing {
            return Err(ClanError::Conflict("already_applied"));
        }
        tx.execute("INSERT INTO clan_applications(clan_id,player_id,message,applied_at) VALUES (?1,?2,?3,?4)", params![id,player,message,now])?;
        touch(tx, id, now)?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"player_id":player.to_string()}),
        ))
    })
}

pub(crate) fn decide_application(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
    player: i64,
    approve: bool,
) -> Result<ClanDetail, ClanError> {
    let action = if approve {
        "clan.approve"
    } else {
        "clan.reject"
    };
    transact(conn, actor, action, |tx, now| {
        let clan = clan_detail(tx, id)?;
        require_manager(tx, actor, id, false)?;
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM clan_applications WHERE clan_id = ?1 AND player_id = ?2)",
            params![id, player],
            |row| row.get(0),
        )?;
        if !pending {
            return Err(ClanError::NotFound);
        }
        if approve {
            ensure_player(tx, player)?;
            ensure_unaffiliated(tx, player)?;
            if clan.clan.member_count >= MAX_MEMBERS {
                return Err(ClanError::Conflict("clan_full"));
            }
            tx.execute("INSERT INTO clan_members(clan_id,player_id,role,joined_at) VALUES (?1,?2,'member',?3)", params![id,player,now])?;
            tx.execute(
                "DELETE FROM clan_applications WHERE player_id = ?1",
                [player],
            )?;
        } else {
            tx.execute(
                "DELETE FROM clan_applications WHERE clan_id = ?1 AND player_id = ?2",
                params![id, player],
            )?;
        }
        touch(tx, id, now)?;
        Ok((
            clan_detail(tx, id)?,
            id,
            json!({"player_id":player.to_string()}),
        ))
    })
}

pub(crate) fn disband_clan(
    conn: &mut Connection,
    actor: &ClanActor,
    id: i64,
) -> Result<ClanDetail, ClanError> {
    transact(conn, actor, "clan.disband", |tx, _now| {
        let clan = clan_detail(tx, id)?;
        require_manager(tx, actor, id, true)?;
        tx.execute("DELETE FROM clans WHERE id = ?1", [id])?;
        let owner = clan.clan.owner_id;
        Ok((clan, id, json!({"owner_id":owner.to_string()})))
    })
}

fn list_clans(
    conn: &Connection,
    search: &str,
    offset: i64,
    limit: u32,
) -> Result<(Vec<ClanSummary>, i64), ClanError> {
    let escaped = search
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");
    let total = conn.query_row(
        "SELECT COUNT(*) FROM clans WHERE name LIKE ?1 ESCAPE '\\'",
        [&pattern],
        |row| row.get(0),
    )?;
    let mut statement = conn.prepare(&format!(
        "{CLAN_SELECT} WHERE c.name LIKE ?1 ESCAPE '\\' ORDER BY c.id DESC LIMIT ?2 OFFSET ?3"
    ))?;
    let rows = statement
        .query_map(params![pattern, limit, offset], summary_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok((rows, total))
}

/// Execute a game-originated operation against the same tables and audit
/// transaction as the administrator API.
pub(crate) fn game_action(
    conn: &mut Connection,
    player_id: i64,
    request: GameClanRequest,
) -> Result<GameClanOutcome, ClanError> {
    let actor = ClanActor::Player(player_id);
    let mut refresh = None;
    let (op, message) = match request {
        GameClanRequest::List { query, offset } => {
            ensure_player(conn, player_id)?;
            let query = query.trim();
            let (rows, total) = list_clans(conn, query, i64::from(offset), 50)?;
            let next = i64::from(offset) + rows.len() as i64;
            let items: Vec<_> = rows
                .into_iter()
                .map(|row| {
                    json!({
                        "id": row.id.to_string(), "name": row.name,
                        "description": row.description, "member_count": row.member_count,
                    })
                })
                .collect();
            return Ok(GameClanOutcome {
                event: json!({"event":"clan_directory", "items":items, "total":total,
                "next_offset": (next < total).then_some(next)}),
                refresh: None,
            });
        }
        GameClanRequest::Pending { clan_id } => {
            require_manager(conn, &actor, clan_id, false)?;
            let detail = clan_detail(conn, clan_id)?;
            let applications: Vec<_> = detail.applications.into_iter().map(|row| json!({
                "player_id":row.player_id.to_string(), "name":row.name, "message":row.message,
            })).collect();
            return Ok(GameClanOutcome {
                event: json!({"event":"clan_pending", "clan_id":clan_id.to_string(), "applications":applications}),
                refresh: None,
            });
        }
        GameClanRequest::Create { name, description } => {
            create_clan(conn, &actor, &name, &description, player_id)?;
            ("clan_create", "战队已创建")
        }
        GameClanRequest::Edit {
            clan_id,
            name,
            description,
        } => {
            let detail = update_clan(conn, &actor, clan_id, Some(&name), Some(&description))?;
            refresh = Some(ClanRefresh::from_detail(&detail));
            ("clan_edit", "战队资料已更新")
        }
        GameClanRequest::Apply { clan_id, message } => {
            submit_application(conn, &actor, clan_id, player_id, &message)?;
            ("clan_apply", "入队申请已提交")
        }
        GameClanRequest::Review {
            clan_id,
            player_id,
            approve,
        } => {
            let detail = decide_application(conn, &actor, clan_id, player_id, approve)?;
            let mut change = ClanRefresh::from_detail(&detail);
            if !approve {
                change.members.clear();
            }
            change.review = Some(ClanReview { player_id, approve });
            refresh = Some(change);
            (
                "clan_review",
                if approve {
                    "入队申请已通过"
                } else {
                    "入队申请已拒绝"
                },
            )
        }
        GameClanRequest::Leave { clan_id } => {
            let detail = remove_member(conn, &actor, clan_id, player_id)?;
            let mut change = ClanRefresh::from_detail(&detail);
            change.departed.push(player_id);
            refresh = Some(change);
            ("clan_leave", "已退出战队")
        }
        GameClanRequest::Remove { clan_id, player_id } => {
            let detail = remove_member(conn, &actor, clan_id, player_id)?;
            let mut change = ClanRefresh::from_detail(&detail);
            change.departed.push(player_id);
            refresh = Some(change);
            ("clan_remove", "成员已移出")
        }
        GameClanRequest::Role {
            clan_id,
            player_id,
            role,
        } => {
            let detail = put_member(conn, &actor, clan_id, player_id, &role)?;
            refresh = Some(ClanRefresh::from_detail(&detail));
            ("clan_role", "成员职务已更新")
        }
        GameClanRequest::Transfer { clan_id, player_id } => {
            let detail = transfer_leadership(conn, &actor, clan_id, player_id)?;
            refresh = Some(ClanRefresh::from_detail(&detail));
            ("clan_transfer", "队长已转让")
        }
        GameClanRequest::Disband { clan_id } => {
            let detail = disband_clan(conn, &actor, clan_id)?;
            refresh = Some(ClanRefresh::after_disband(&detail));
            ("clan_disband", "战队已解散")
        }
    };
    Ok(GameClanOutcome {
        event: json!({"event":"clan_result", "op":op, "message":message}),
        refresh,
    })
}

pub(crate) fn game_error_message(error: &ClanError) -> &'static str {
    match error {
        ClanError::Forbidden => "没有权限执行此战队操作",
        ClanError::NotFound => "战队、成员或申请不存在",
        ClanError::Invalid("name must be 1..=7 Unicode characters") => "战队名称需为 1 至 7 个字符",
        ClanError::Invalid("text must be at most 256 characters") => {
            "简介或申请说明最多 256 个字符"
        }
        ClanError::Invalid(_) => "战队信息无效",
        ClanError::Conflict("duplicate_name") => "战队名称已存在",
        ClanError::Conflict("already_member") => "玩家已加入战队",
        ClanError::Conflict("already_applied") => "已提交过入队申请",
        ClanError::Conflict("clan_full") => "战队成员已满",
        ClanError::Conflict("officer_limit") => "副队长人数已满",
        ClanError::Conflict("leader_locked") => "队长请先转让队长或解散战队",
        ClanError::Conflict("already_leader") => "该成员已是队长",
        ClanError::Conflict(_) => "战队状态已发生变化",
        ClanError::Store(_) => "暂时无法处理战队请求",
    }
}

#[derive(Deserialize)]
struct ListQuery {
    q: Option<String>,
    page: Option<u32>,
    page_size: Option<u32>,
}

async fn list_clans_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("clans"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let page = query.page.unwrap_or(1);
    let size = query.page_size.unwrap_or(50);
    if page == 0 || size == 0 || size > MAX_PAGE {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid pagination",
        ));
    }
    let search = query.q.unwrap_or_default().trim().to_owned();
    if search.chars().count() > MAX_NAME {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid search",
        ));
    }
    let path = state.db_path.clone();
    let offset = i64::from(page - 1) * i64::from(size);
    let (items, total) = blocking(move || {
        let conn = open_clans(&path)?;
        list_clans(&conn, &search, offset, size)
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(json!({"items":items,"total":total})))
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
    #[serde(default)]
    description: String,
    owner_id: IdInput,
}

async fn create_clan_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let owner_id = body.owner_id.into_id()?;
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let response = blocking(move || -> Result<ClanUpdateResponse, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = create_clan(
            &mut conn,
            &ClanActor::Admin(actor),
            &body.name,
            &body.description,
            owner_id,
        )?;
        let live_refresh = queue_member_refresh(
            &commands_path,
            &actor_name,
            &ClanRefresh::from_detail(&detail),
        );
        Ok(ClanUpdateResponse {
            detail,
            live_refresh,
        })
    })
    .await?
    .map_err(clan_error)?;
    Ok((StatusCode::CREATED, Json(response)).into_response())
}

async fn clan_detail_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw): UrlPath<String>,
) -> Result<Json<ClanDetail>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("clans"));
    }
    let id = parse_id(&raw)?;
    let path = state.db_path.clone();
    let detail = blocking(move || {
        let conn = open_clans(&path)?;
        clan_detail(&conn, id)
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(detail))
}

#[derive(Deserialize)]
struct UpdateBody {
    name: Option<String>,
    description: Option<String>,
}

#[derive(Serialize)]
struct ClanUpdateResponse {
    #[serde(flatten)]
    detail: ClanDetail,
    live_refresh: ClanLiveRefresh,
}

#[derive(Serialize)]
struct ClanLiveRefresh {
    queued: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'static str>,
}

fn queue_member_refresh(path: &Path, actor: &str, refresh: &ClanRefresh) -> ClanLiveRefresh {
    let command_id = crate::admin_live::new_command_id();
    let command = json!({
        "id": command_id.clone(),
        "type": "clan_refresh",
        "payload": {"membership": refresh},
        "created_at": now_seconds(),
        "actor": actor,
    });
    match crate::admin_live::append_json_line(path, &command) {
        Ok(()) => ClanLiveRefresh {
            queued: true,
            command_id: Some(command_id),
            message: None,
        },
        Err(error) => {
            eprintln!(
                "clan change committed but live refresh could not be queued: {:?}",
                error.kind()
            );
            ClanLiveRefresh {
                queued: false,
                command_id: None,
                message: Some("战队操作已保存，但在线刷新通知未能入队。"),
            }
        }
    }
}

async fn update_clan_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw): UrlPath<String>,
    body: Result<Json<UpdateBody>, JsonRejection>,
) -> Result<Json<ClanUpdateResponse>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw)?;
    let Json(body) = body.map_err(json_rejection)?;
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let response = blocking(move || -> Result<ClanUpdateResponse, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = update_clan(
            &mut conn,
            &ClanActor::Admin(actor),
            id,
            body.name.as_deref(),
            body.description.as_deref(),
        )?;
        let players: Vec<String> = detail
            .members
            .iter()
            .map(|member| member.player_id.to_string())
            .collect();
        let command_id = crate::admin_live::new_command_id();
        let command = json!({
            "id": command_id.clone(),
            "type": "clan_refresh",
            "payload": {"clan_id": id.to_string(), "players": players},
            "created_at": now_seconds(),
            "actor": actor_name,
        });
        let live_refresh = match crate::admin_live::append_json_line(&commands_path, &command) {
            Ok(()) => ClanLiveRefresh {
                queued: true,
                command_id: Some(command_id),
                message: None,
            },
            Err(error) => {
                eprintln!(
                    "clan edit committed but live refresh could not be queued: {:?}",
                    error.kind()
                );
                ClanLiveRefresh {
                    queued: false,
                    command_id: None,
                    message: Some("战队资料已保存，但在线刷新通知未能入队。"),
                }
            }
        };
        Ok(ClanUpdateResponse {
            detail,
            live_refresh,
        })
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(response))
}

async fn disband_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw)?;
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let live_refresh = blocking(move || -> Result<ClanLiveRefresh, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = disband_clan(&mut conn, &ClanActor::Admin(actor), id)?;
        Ok(queue_member_refresh(
            &commands_path,
            &actor_name,
            &ClanRefresh::after_disband(&detail),
        ))
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(
        json!({"deleted":true,"id":id.to_string(),"live_refresh":live_refresh}),
    ))
}

#[derive(Deserialize)]
struct RoleBody {
    role: String,
}

async fn put_member_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath((raw_id, raw_player)): UrlPath<(String, String)>,
    body: Result<Json<RoleBody>, JsonRejection>,
) -> Result<Json<ClanUpdateResponse>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw_id)?;
    let player = parse_id(&raw_player)?;
    let Json(body) = body.map_err(json_rejection)?;
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let response = blocking(move || -> Result<ClanUpdateResponse, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = put_member(&mut conn, &ClanActor::Admin(actor), id, player, &body.role)?;
        let live_refresh = queue_member_refresh(
            &commands_path,
            &actor_name,
            &ClanRefresh::from_detail(&detail),
        );
        Ok(ClanUpdateResponse {
            detail,
            live_refresh,
        })
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(response))
}

async fn remove_member_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath((raw_id, raw_player)): UrlPath<(String, String)>,
) -> Result<Json<ClanUpdateResponse>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw_id)?;
    let player = parse_id(&raw_player)?;
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let response = blocking(move || -> Result<ClanUpdateResponse, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = remove_member(&mut conn, &ClanActor::Admin(actor), id, player)?;
        let mut change = ClanRefresh::from_detail(&detail);
        change.departed.push(player);
        let live_refresh = queue_member_refresh(&commands_path, &actor_name, &change);
        Ok(ClanUpdateResponse {
            detail,
            live_refresh,
        })
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(response))
}

#[derive(Deserialize)]
struct PlayerBody {
    player_id: IdInput,
}

async fn transfer_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw): UrlPath<String>,
    body: Result<Json<PlayerBody>, JsonRejection>,
) -> Result<Json<ClanUpdateResponse>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw)?;
    let Json(body) = body.map_err(json_rejection)?;
    let player_id = body.player_id.into_id()?;
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let response = blocking(move || -> Result<ClanUpdateResponse, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = transfer_leadership(&mut conn, &ClanActor::Admin(actor), id, player_id)?;
        let live_refresh = queue_member_refresh(
            &commands_path,
            &actor_name,
            &ClanRefresh::from_detail(&detail),
        );
        Ok(ClanUpdateResponse {
            detail,
            live_refresh,
        })
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(response))
}

#[derive(Deserialize)]
struct ApplyBody {
    player_id: IdInput,
    #[serde(default)]
    message: String,
}

async fn apply_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw): UrlPath<String>,
    body: Result<Json<ApplyBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw)?;
    let Json(body) = body.map_err(json_rejection)?;
    let player_id = body.player_id.into_id()?;
    let path = state.db_path.clone();
    let detail = blocking(move || {
        let mut conn = open_clans(&path)?;
        submit_application(
            &mut conn,
            &ClanActor::Admin(actor),
            id,
            player_id,
            &body.message,
        )
    })
    .await?
    .map_err(clan_error)?;
    Ok((StatusCode::CREATED, Json(detail)).into_response())
}

#[derive(Deserialize)]
struct DecisionBody {
    decision: String,
}

async fn decide_http(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath((raw_id, raw_player)): UrlPath<(String, String)>,
    body: Result<Json<DecisionBody>, JsonRejection>,
) -> Result<Json<ClanUpdateResponse>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("clan management"));
    }
    let id = parse_id(&raw_id)?;
    let player = parse_id(&raw_player)?;
    let Json(body) = body.map_err(json_rejection)?;
    let approve = match body.decision.as_str() {
        "approve" => true,
        "reject" => false,
        _ => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "invalid decision",
            ));
        }
    };
    let path = state.db_path.clone();
    let commands_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let actor_name = actor.name.clone();
    let response = blocking(move || -> Result<ClanUpdateResponse, ClanError> {
        let mut conn = open_clans(&path)?;
        let detail = decide_application(&mut conn, &ClanActor::Admin(actor), id, player, approve)?;
        let mut change = ClanRefresh::from_detail(&detail);
        if !approve {
            change.members.clear();
        }
        change.review = Some(ClanReview {
            player_id: player,
            approve,
        });
        let live_refresh = queue_member_refresh(&commands_path, &actor_name, &change);
        Ok(ClanUpdateResponse {
            detail,
            live_refresh,
        })
    })
    .await?
    .map_err(clan_error)?;
    Ok(Json(response))
}


