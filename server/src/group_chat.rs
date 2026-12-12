//! Official chat groups: persistent group, member and message storage in the
//! administration SQLite file, plus an outbox line for in-game delivery.
//!
//! Groups are a new feature on top of the original game (requirement 22). The
//! backend stores them; the game client only sees a message when the live
                                                                                 //! `queued` and never claims the message was delivered.

// Axum handlers return `Response` on error; the size is the framework type.
#![allow(clippy::result_large_err)]

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{AdminState, error, json_rejection, now_seconds};
use crate::admin_api::{MAX_PAGE, blocking, forbidden, open_db, store_error};
use crate::admin_auth::Actor;
use crate::admin_live::{append_json_line, group_outbox_path, new_command_id};
use crate::admin_store::{self as store, StoreError};

const MAX_GROUP_NAME: usize = 64;
const MAX_GROUP_BODY: usize = 1000;
const MEMBER_ROLES: [&str; 3] = ["owner", "admin", "member"];

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/admin/chat/groups", get(list_groups).post(create_group))
        .route(
            "/admin/chat/groups/{id}",
            patch(update_group).delete(delete_group),
        )
        .route(
            "/admin/chat/groups/{id}/members",
            post(add_member).delete(remove_member),
        )
        .route(
            "/admin/chat/groups/{id}/messages",
            get(list_messages).post(send_message),
        )
}

// ---------------------------------------------------------------- storage ----

pub(crate) fn ensure_group_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_groups (
             id         INTEGER PRIMARY KEY AUTOINCREMENT,
             name       TEXT NOT NULL,
             owner_guid TEXT NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chat_group_members (
             group_id  INTEGER NOT NULL,
             guid      TEXT NOT NULL,
             role      TEXT NOT NULL DEFAULT 'member',
             joined_at INTEGER NOT NULL,
             PRIMARY KEY (group_id, guid)
         );
         CREATE INDEX IF NOT EXISTS chat_group_members_by_guid
             ON chat_group_members (guid);
         CREATE TABLE IF NOT EXISTS chat_group_messages (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             group_id    INTEGER NOT NULL,
             sender_guid TEXT NOT NULL,
             body        TEXT NOT NULL,
             created_at  INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS chat_group_messages_by_group
             ON chat_group_messages (group_id, created_at);
         CREATE TABLE IF NOT EXISTS chat_group_read (
             group_id       INTEGER NOT NULL,
             guid           TEXT NOT NULL,
             last_message_id INTEGER NOT NULL DEFAULT 0,
             read_at        INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (group_id, guid)
         );",
    )?;
    Ok(())
}

fn open_groups(path: &Path) -> Result<Connection, StoreError> {
    let connection = open_db(path)?;
    ensure_group_schema(&connection)?;
    Ok(connection)
}

fn group_exists(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    let found: Option<i64> = conn
        .query_row("SELECT id FROM chat_groups WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(found.is_some())
}

fn group_json(conn: &Connection, id: i64) -> Result<Value, StoreError> {
    let record: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT name, owner_guid, created_at FROM chat_groups WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((name, owner_guid, created_at)) = record else {
        return Err(StoreError::NotFound);
    };
    let mut statement = conn.prepare(
        "SELECT guid, role, joined_at FROM chat_group_members WHERE group_id = ?1
          ORDER BY CASE role WHEN 'owner' THEN 0 WHEN 'admin' THEN 1 ELSE 2 END,
                   joined_at, guid",
    )?;
    let members = statement
        .query_map([id], |row| {
            Ok(json!({
                "guid": row.get::<_, String>(0)?,
                "role": row.get::<_, String>(1)?,
                "joined_at": row.get::<_, i64>(2)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let (message_count, last_message_at): (i64, Option<i64>) = conn.query_row(
        "SELECT COUNT(*), MAX(created_at) FROM chat_group_messages WHERE group_id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(json!({
        "id": id,
        "name": name,
        "owner_guid": owner_guid,
        "created_at": created_at,
        "member_count": members.len(),
        "message_count": message_count,
        "last_message_at": last_message_at,
        "members": members,
    }))
}

fn member_guids(conn: &Connection, id: i64) -> Result<Vec<String>, StoreError> {
    let mut statement =
        conn.prepare("SELECT guid FROM chat_group_members WHERE group_id = ?1 ORDER BY guid")?;
    let guids = statement
        .query_map([id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(guids)
}

fn insert_member(
    conn: &Connection,
    group_id: i64,
    guid: &str,
    role: &str,
    now: i64,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO chat_group_members (group_id, guid, role, joined_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(group_id, guid) DO UPDATE SET role = excluded.role",
        params![group_id, guid, role, now],
    )?;
    Ok(())
}

fn remove_member_row(conn: &Connection, group_id: i64, guid: &str) -> Result<usize, StoreError> {
    let removed = conn.execute(
        "DELETE FROM chat_group_members WHERE group_id = ?1 AND guid = ?2",
        params![group_id, guid],
    )?;
    Ok(removed)
}

/// Group endpoints distinguish a missing group from a missing member so the
/// panel never mistakes a real 404 for an unimplemented route.
enum GroupError {
    Group,
    Member,
    Owner,
    Store(StoreError),
}

impl From<StoreError> for GroupError {
    fn from(failure: StoreError) -> Self {
        Self::Store(failure)
    }
}

impl From<rusqlite::Error> for GroupError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(error))
    }
}

fn group_json_checked(conn: &Connection, id: i64) -> Result<Value, GroupError> {
    group_json(conn, id).map_err(|failure| match failure {
        StoreError::NotFound => GroupError::Group,
        other => GroupError::Store(other),
    })
}

fn group_failure(failure: GroupError) -> Response {
    match failure {
        GroupError::Group => error(
            StatusCode::NOT_FOUND,
            "group_not_found",
            "chat group not found",
        ),
        GroupError::Member => error(
            StatusCode::NOT_FOUND,
            "member_not_found",
            "member is not in this group",
        ),
        GroupError::Owner => error(
            StatusCode::BAD_REQUEST,
            "owner_locked",
            "the group owner cannot be removed",
        ),
        GroupError::Store(other) => store_error(other),
    }
}

// ------------------------------------------------------------- validation ----

fn parse_group_id(raw: &str) -> Result<i64, Response> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                "group_not_found",
                "chat group not found",
            )
        })
}

fn clean_name(raw: &str) -> Result<String, Response> {
    let name = raw.trim();
    let length = name.chars().count();
    if length == 0 || length > MAX_GROUP_NAME || name.chars().any(char::is_control) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "group name must be 1..=64 printable characters",
        ));
    }
    Ok(name.to_owned())
}

fn clean_guid(raw: &str) -> Result<String, Response> {
    let guid = raw.trim();
    let length = guid.chars().count();
    let allowed = guid.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':')
    });
    if length == 0 || length > 64 || !allowed {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "guid must be 1..=64 characters of [A-Za-z0-9._:-]",
        ));
    }
    Ok(guid.to_owned())
}

fn clean_body(raw: &str) -> Result<String, Response> {
    let body = raw.trim();
    let length = body.chars().count();
    let printable = body
        .chars()
        .all(|character| !character.is_control() || matches!(character, '\n' | '\t'));
    if length == 0 || length > MAX_GROUP_BODY || !printable {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "message body must be 1..=1000 characters",
        ));
    }
    Ok(body.to_owned())
}

fn guid_value(raw: &Value) -> Result<String, Response> {
    match raw {
        Value::String(text) => clean_guid(text),
        Value::Number(number) => clean_guid(&number.to_string()),
        _ => Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "guid must be a string or number",
        )),
    }
}

fn clean_role(raw: Option<&str>) -> Result<&'static str, Response> {
    match raw.map(|role| role.trim().to_ascii_lowercase()) {
        None => Ok("member"),
        Some(role) => MEMBER_ROLES
            .iter()
            .find(|known| **known == role)
            .copied()
            .ok_or_else(|| {
                error(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "role must be owner, admin or member",
                )
            }),
    }
}

fn member_guids_from(
    body: Option<Vec<Value>>,
    extra: Option<Vec<Value>>,
) -> Result<Vec<String>, Response> {
    body.into_iter()
        .chain(extra)
        .flatten()
        .map(|value| guid_value(&value))
        .collect()
}

fn message_limit(limit: Option<u32>) -> Result<u32, Response> {
    let limit = limit.unwrap_or(50);
    if limit == 0 || limit > MAX_PAGE {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "limit must be 1..=200",
        ));
    }
    Ok(limit)
}

fn json_guid(body: &Bytes) -> Result<Option<String>, Response> {
    if body.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid JSON request",
        )
    })?;
    match value.get("guid").or_else(|| value.get("player_id")) {
        Some(raw) => guid_value(raw).map(Some),
        None => Ok(None),
    }
}

// -------------------------------------------------------------- endpoints ----

async fn list_groups(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("chat groups"));
    }
    let path = state.db_path.clone();
    let groups = blocking(move || -> Result<Vec<Value>, StoreError> {
        let connection = open_groups(&path)?;
        let mut statement = connection.prepare("SELECT id FROM chat_groups ORDER BY id")?;
        let ids = statement
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.into_iter()
            .map(|id| group_json(&connection, id))
            .collect()
    })
    .await?
    .map_err(store_error)?;
    let total = groups.len();
    Ok(Json(json!({ "items": groups, "total": total })))
}

#[derive(Deserialize)]
struct CreateGroupBody {
    name: String,
    owner_guid: Option<Value>,
    member_guids: Option<Vec<Value>>,
    members: Option<Vec<Value>>,
}

async fn create_group(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateGroupBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("chat group management"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let name = clean_name(&body.name)?;
    let owner = match body.owner_guid.as_ref() {
        Some(raw) => guid_value(raw)?,
        None => "official".to_owned(),
    };
    let members = member_guids_from(body.member_guids, body.members)?;
    let path = state.db_path.clone();
    let outbox_path = group_outbox_path(&state);
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    let created = blocking(move || -> Result<Value, StoreError> {
        let connection = open_groups(&path)?;
        let now = now_seconds();
        connection.execute(
            "INSERT INTO chat_groups (name, owner_guid, created_at) VALUES (?1, ?2, ?3)",
            params![name, owner, now],
        )?;
        let id = connection.last_insert_rowid();
        insert_member(&connection, id, &owner, "owner", now)?;
        for member in &members {
            insert_member(&connection, id, member, "member", now)?;
        }
        store::audit(
            &connection,
            &actor_name,
            role,
            "chat.group.create",
            &format!("group:{id}"),
            &json!({ "name": name, "owner_guid": owner, "members": members }),
            now,
        )?;
        let mut recipients = vec![owner.clone()];
        recipients.extend(members.iter().cloned());
        queue_directory_refresh(&outbox_path, id, &recipients);
        group_json(&connection, id)
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

#[derive(Deserialize)]
struct UpdateGroupBody {
    name: Option<String>,
    add_member_guids: Option<Vec<Value>>,
    remove_member_guids: Option<Vec<Value>>,
}

async fn update_group(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdateGroupBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("chat group management"));
    }
    let id = parse_group_id(&raw_id)?;
    let Json(body) = body.map_err(json_rejection)?;
    let name = body.name.as_deref().map(clean_name).transpose()?;
    let added = member_guids_from(body.add_member_guids, None)?;
    let removed = member_guids_from(body.remove_member_guids, None)?;
    if name.is_none() && added.is_empty() && removed.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "nothing to update",
        ));
    }
    let path = state.db_path.clone();
    let outbox_path = group_outbox_path(&state);
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    let updated = blocking(move || -> Result<Value, GroupError> {
        let mut connection = open_groups(&path)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !group_exists(&transaction, id)? {
            return Err(GroupError::Group);
        }
        let mut recipients = member_guids(&transaction, id)?;
        let now = now_seconds();
        if let Some(name) = &name {
            transaction.execute(
                "UPDATE chat_groups SET name = ?1 WHERE id = ?2",
                params![name, id],
            )?;
        }
        for member in &added {
            insert_member(&transaction, id, member, "member", now)?;
        }
        for member in &removed {
            remove_member_row(&transaction, id, member)?;
        }
        store::audit(
            &transaction,
            &actor_name,
            role,
            "chat.group.update",
            &format!("group:{id}"),
            &json!({ "name": name, "added": added, "removed": removed }),
            now,
        )?;
        recipients.extend(member_guids(&transaction, id)?);
        recipients.sort_unstable();
        recipients.dedup();
        let updated = group_json_checked(&transaction, id)?;
        transaction.commit()?;
        if !recipients.is_empty() {
            queue_directory_refresh(&outbox_path, id, &recipients);
        }
        Ok(updated)
    })
    .await?
    .map_err(group_failure)?;
    Ok(Json(updated))
}

async fn delete_group(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("chat group management"));
    }
    let id = parse_group_id(&raw_id)?;
    let path = state.db_path.clone();
    let outbox_path = group_outbox_path(&state);
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    blocking(move || -> Result<(), GroupError> {
        let mut connection = open_groups(&path)?;
        if !group_exists(&connection, id)? {
            return Err(GroupError::Group);
        }
        let recipients = member_ids(&connection, id)?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM chat_group_messages WHERE group_id = ?1", [id])?;
        transaction.execute("DELETE FROM chat_group_members WHERE group_id = ?1", [id])?;
        transaction.execute("DELETE FROM chat_groups WHERE id = ?1", [id])?;
        store::audit(
            &transaction,
            &actor_name,
            role,
            "chat.group.delete",
            &format!("group:{id}"),
            &json!({}),
            now_seconds(),
        )?;
        transaction.commit()?;
        let recipients = recipients
            .into_iter()
            .map(|guid| guid.to_string())
            .collect::<Vec<_>>();
        queue_directory_refresh(&outbox_path, id, &recipients);
        Ok(())
    })
    .await?
    .map_err(group_failure)?;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

#[derive(Deserialize)]
struct AddMemberBody {
    guid: Value,
    role: Option<String>,
}

async fn add_member(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<AddMemberBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("chat group management"));
    }
    let id = parse_group_id(&raw_id)?;
    let Json(body) = body.map_err(json_rejection)?;
    let guid = guid_value(&body.guid)?;
    let member_role = clean_role(body.role.as_deref())?;
    if member_role == "owner" {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "owner role is assigned when the group is created",
        ));
    }
    let path = state.db_path.clone();
    let outbox_path = group_outbox_path(&state);
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    let updated = blocking(move || -> Result<Value, GroupError> {
        let mut connection = open_groups(&path)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !group_exists(&transaction, id)? {
            return Err(GroupError::Group);
        }
        let now = now_seconds();
        insert_member(&transaction, id, &guid, member_role, now)?;
        store::audit(
            &transaction,
            &actor_name,
            role,
            "chat.group.member_add",
            &format!("group:{id}"),
            &json!({ "guid": guid, "role": member_role }),
            now,
        )?;
        let recipients = member_guids(&transaction, id)?;
        let updated = group_json_checked(&transaction, id)?;
        transaction.commit()?;
        queue_directory_refresh(&outbox_path, id, &recipients);
        Ok(updated)
    })
    .await?
    .map_err(group_failure)?;
    Ok(Json(updated))
}

#[derive(Deserialize)]
struct MemberQuery {
    guid: Option<String>,
}

async fn remove_member(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    query: Result<Query<MemberQuery>, QueryRejection>,
    body: Bytes,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("chat group management"));
    }
    let id = parse_group_id(&raw_id)?;
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let guid = match json_guid(&body)? {
        Some(guid) => guid,
        None => match query.guid {
            Some(guid) => clean_guid(&guid)?,
            None => {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "guid is required",
                ));
            }
        },
    };
    let path = state.db_path.clone();
    let outbox_path = group_outbox_path(&state);
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    let updated = blocking(move || -> Result<Value, GroupError> {
        let mut connection = open_groups(&path)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(owner) = transaction
            .query_row(
                "SELECT owner_guid FROM chat_groups WHERE id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        else {
            return Err(GroupError::Group);
        };
        if owner == guid {
            return Err(GroupError::Owner);
        }
        let recipients = member_guids(&transaction, id)?;
        let removed = remove_member_row(&transaction, id, &guid)?;
        if removed == 0 {
            return Err(GroupError::Member);
        }
        store::audit(
            &transaction,
            &actor_name,
            role,
            "chat.group.member_remove",
            &format!("group:{id}"),
            &json!({ "guid": guid }),
            now_seconds(),
        )?;
        let updated = group_json_checked(&transaction, id)?;
        transaction.commit()?;
        queue_directory_refresh(&outbox_path, id, &recipients);
        Ok(updated)
    })
    .await?
    .map_err(group_failure)?;
    Ok(Json(updated))
}

#[derive(Deserialize)]
struct MessageQuery {
    limit: Option<u32>,
    before: Option<i64>,
}

async fn list_messages(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    query: Result<Query<MessageQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("chat groups"));
    }
    let id = parse_group_id(&raw_id)?;
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let limit = message_limit(query.limit)?;
    let path = state.db_path.clone();
    let (items, total) = blocking(move || -> Result<(Vec<Value>, i64), GroupError> {
        let connection = open_groups(&path)?;
        if !group_exists(&connection, id)? {
            return Err(GroupError::Group);
        }
        let total: i64 = connection.query_row(
            "SELECT COUNT(*) FROM chat_group_messages WHERE group_id = ?1",
            [id],
            |row| row.get(0),
        )?;
        let mut statement = connection.prepare(
            "SELECT id, sender_guid, body, created_at FROM chat_group_messages
              WHERE group_id = ?1 AND (?2 IS NULL OR id < ?2)
              ORDER BY id DESC LIMIT ?3",
        )?;
        let items = statement
            .query_map(params![id, query.before, limit], |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "group_id": id,
                    "sender_guid": row.get::<_, String>(1)?,
                    "body": row.get::<_, String>(2)?,
                    "created_at": row.get::<_, i64>(3)?,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((items, total))
    })
    .await?
    .map_err(group_failure)?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "group_id": id,
    })))
}

#[derive(Deserialize)]
struct SendMessageBody {
    body: String,
    sender_guid: Option<Value>,
}

async fn send_message(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<SendMessageBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("chat group messages"));
    }
    let id = parse_group_id(&raw_id)?;
    let Json(body) = body.map_err(json_rejection)?;
    let text = clean_body(&body.body)?;
    let sender = match body.sender_guid.as_ref() {
        Some(raw) => guid_value(raw)?,
        None => "official".to_owned(),
    };
    let path = state.db_path.clone();
    let outbox_path = group_outbox_path(&state);
    let actor_name = actor.name.clone();
    let role = actor.role.as_str();
    let (message, command) = blocking(move || -> Result<(Value, Value), GroupError> {
        let connection = open_groups(&path)?;
        let group_name: Option<String> = connection
            .query_row("SELECT name FROM chat_groups WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(group_name) = group_name else {
            return Err(GroupError::Group);
        };
        let members = member_guids(&connection, id)?;
        let now = now_seconds();
        connection.execute(
            "INSERT INTO chat_group_messages (group_id, sender_guid, body, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, sender, text, now],
        )?;
        let message_id = connection.last_insert_rowid();
        store::audit(
            &connection,
            &actor_name,
            role,
            "chat.group.message",
            &format!("group:{id}"),
            &json!({ "message_id": message_id, "sender_guid": sender }),
            now,
        )?;
        // Top-level `group`/`to`/`body` are what the live runtime parses;
        // `payload` keeps the same facts together for debugging and audit.
        let recipients = members
            .iter()
            .map(|guid| {
                guid.parse::<i64>()
                    .map(|id| json!(id))
                    .unwrap_or_else(|_| json!(guid))
            })
            .collect::<Vec<_>>();
        let command = json!({
            "id": new_command_id(),
            "type": "group_message",
            "channel": "group",
            "group": id.to_string(),
            "from": Value::Null,
            "to": recipients,
            "body": text.clone(),
            "created_at": now.saturating_mul(1000),
            "actor": actor_name,
            "payload": {
                "group_id": id,
                "group_name": group_name,
                "message_id": message_id,
                "sender_guid": sender,
                "body": text.clone(),
                "member_guids": members,
            },
        });
        append_json_line(&outbox_path, &command).map_err(|_| StoreError::Io)?;
        let message = json!({
            "id": message_id,
            "group_id": id,
            "sender_guid": sender,
            "body": text,
            "created_at": now,
        });
        Ok((message, command))
    })
    .await?
    .map_err(group_failure)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "message": message,
            "queued": true,
            "delivered": false,
            "outbox": command,
            "note": "消息已落库并写入 work/live/group-outbox.jsonl，等待 live 运行时下发",
        })),
    )
        .into_response())
}

// ------------------------------------------------- client protocol bridge ----
//
// Group conversations ride the proven private-chat frames (`1610` request,
// `614` own echo, `615` receive): the group's synthetic id travels in the
// existing `tgt_guid` / `src_guid` u64 field, so no new message id and no
// invented IDL field is involved. Player ids are small SQLite autoincrement
// values, so the top quarter of the u64 space is reserved for groups and can
// never be a real player. The client learns the group directory through
// `c_player_data(1502)`'s single JSON string field with the reserved key
// `__groups__` (see `client/local_group_chat.py`).

pub const GROUP_GUID_BASE: u64 = 0x4000_0000_0000_0000;
const GROUP_GUID_SPAN: u64 = 0x0000_0000_1000_0000;

pub fn group_guid(id: i64) -> u64 {
    GROUP_GUID_BASE | ((id as u64) & (GROUP_GUID_SPAN - 1))
}

pub fn is_group_guid(guid: u64) -> bool {
    (GROUP_GUID_BASE..GROUP_GUID_BASE + GROUP_GUID_SPAN).contains(&guid)
        && guid & (GROUP_GUID_SPAN - 1) != 0
}

pub fn group_id_from_guid(guid: u64) -> Option<i64> {
    if is_group_guid(guid) {
        Some((guid & (GROUP_GUID_SPAN - 1)) as i64)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMemberView {
    pub guid: u64,
    pub name: String,
    pub role: String,
    pub online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupView {
    pub id: i64,
    pub guid: u64,
    pub name: String,
    pub owner_guid: u64,
    pub role: String,
    pub unread: i64,
    pub last_message_id: i64,
    pub members: Vec<GroupMemberView>,
}

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )
}

/// Player display name from the server's own player table; missing tables or
/// rows yield no name instead of a fabricated one.
pub(crate) fn player_name(conn: &Connection, guid: u64) -> rusqlite::Result<Option<String>> {
    if !table_exists(conn, "players")? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT name FROM players WHERE id = ?1 LIMIT 1",
        [guid as i64],
        |row| row.get::<_, String>(0),
    )
    .optional()
}

/// A player that can be pulled into a group: existing and enabled.
pub(crate) fn player_enabled(conn: &Connection, guid: u64) -> rusqlite::Result<bool> {
    if !table_exists(conn, "players")? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT enabled FROM players WHERE id = ?1 LIMIT 1",
        [guid as i64],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|value| value == Some(1))
}

/// Resolve a member by display name for the in-game pull command.
pub(crate) fn player_id_by_name(conn: &Connection, name: &str) -> rusqlite::Result<Option<u64>> {
    if !table_exists(conn, "players")? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT id FROM players WHERE name = ?1 AND enabled = 1 ORDER BY id LIMIT 1",
        [name],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|value| value.map(|id| id as u64))
}

pub(crate) fn group_name(conn: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT name FROM chat_groups WHERE id = ?1", [id], |row| {
        row.get::<_, String>(0)
    })
    .optional()
}

pub(crate) fn group_owner(conn: &Connection, id: i64) -> rusqlite::Result<Option<u64>> {
    conn.query_row(
        "SELECT owner_guid FROM chat_groups WHERE id = ?1",
        [id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map(|value| value.and_then(|text| text.trim().parse::<u64>().ok()))
}

pub(crate) fn role_of(conn: &Connection, id: i64, guid: u64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT role FROM chat_group_members WHERE group_id = ?1 AND guid = ?2",
        params![id, guid.to_string()],
        |row| row.get::<_, String>(0),
    )
    .optional()
}

pub(crate) fn member_ids(conn: &Connection, id: i64) -> rusqlite::Result<Vec<u64>> {
    let mut statement = conn.prepare(
        "SELECT guid FROM chat_group_members WHERE group_id = ?1
          ORDER BY CASE role WHEN 'owner' THEN 0 WHEN 'admin' THEN 1 ELSE 2 END,
                   joined_at, guid",
    )?;
    let rows = statement.query_map([id], |row| row.get::<_, String>(0))?;
    let mut members = Vec::new();
    for row in rows {
        if let Ok(guid) = row?.trim().parse::<u64>() {
            members.push(guid);
        }
    }
    Ok(members)
}

pub(crate) fn last_read(conn: &Connection, id: i64, guid: u64) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT last_message_id FROM chat_group_read WHERE group_id = ?1 AND guid = ?2",
        params![id, guid.to_string()],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|value| value.unwrap_or(0))
}

pub(crate) fn mark_read(
    conn: &Connection,
    id: i64,
    guid: u64,
    message_id: i64,
    now: u64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO chat_group_read (group_id, guid, last_message_id, read_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(group_id, guid) DO UPDATE SET
             last_message_id = MAX(chat_group_read.last_message_id, excluded.last_message_id),
             read_at = excluded.read_at",
        params![id, guid.to_string(), message_id, now as i64],
    )?;
    Ok(())
}

pub(crate) fn last_message_id(conn: &Connection, id: i64) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(id), 0) FROM chat_group_messages WHERE group_id = ?1",
        [id],
        |row| row.get::<_, i64>(0),
    )
}

pub(crate) fn unread_count(conn: &Connection, id: i64, guid: u64) -> rusqlite::Result<i64> {
    let read = last_read(conn, id, guid)?;
    conn.query_row(
        "SELECT COUNT(*) FROM chat_group_messages WHERE group_id = ?1 AND id > ?2",
        params![id, read],
        |row| row.get::<_, i64>(0),
    )
}

/// Store one in-game group message in the same table the backend reads.
pub(crate) fn insert_message(
    conn: &Connection,
    id: i64,
    sender: u64,
    body: &str,
    now: u64,
) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO chat_group_messages (group_id, sender_guid, body, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, sender.to_string(), body, now as i64],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Messages this member has not received yet, oldest first.
pub(crate) fn pending_messages(
    conn: &Connection,
    id: i64,
    guid: u64,
    limit: i64,
) -> rusqlite::Result<Vec<(i64, u64, String, i64)>> {
    let read = last_read(conn, id, guid)?;
    let mut statement = conn.prepare(
        "SELECT id, sender_guid, body, created_at FROM chat_group_messages
          WHERE group_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
    )?;
    let rows = statement.query_map(params![id, read, limit], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    let mut messages = Vec::new();
    for row in rows {
        let (message_id, sender, body, created_at) = row?;
        messages.push((
            message_id,
            sender.trim().parse::<u64>().unwrap_or(0),
            body,
            created_at,
        ));
    }
    Ok(messages)
}

pub(crate) fn add_member_if_absent(
    conn: &Connection,
    id: i64,
    guid: u64,
    role: &str,
    now: u64,
) -> rusqlite::Result<bool> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO chat_group_members (group_id, guid, role, joined_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, guid.to_string(), role, now as i64],
    )?;
    Ok(inserted == 1)
}

pub(crate) fn remove_member_if_present(
    conn: &Connection,
    id: i64,
    guid: u64,
) -> rusqlite::Result<bool> {
    let removed = conn.execute(
        "DELETE FROM chat_group_members WHERE group_id = ?1 AND guid = ?2",
        params![id, guid.to_string()],
    )?;
    if removed > 0 {
        conn.execute(
            "DELETE FROM chat_group_read WHERE group_id = ?1 AND guid = ?2",
            params![id, guid.to_string()],
        )?;
    }
    Ok(removed > 0)
}

pub(crate) fn set_member_role(
    conn: &Connection,
    id: i64,
    guid: u64,
    role: &str,
) -> rusqlite::Result<bool> {
    let updated = conn.execute(
        "UPDATE chat_group_members SET role = ?1 WHERE group_id = ?2 AND guid = ?3",
        params![role, id, guid.to_string()],
    )?;
    Ok(updated > 0)
}

/// Every group the player belongs to, with real member names and presence.
pub(crate) fn group_views(
    conn: &Connection,
    viewer: u64,
    online: &dyn Fn(u64) -> bool,
) -> rusqlite::Result<Vec<GroupView>> {
    let mut statement =
        conn.prepare("SELECT group_id FROM chat_group_members WHERE guid = ?1 ORDER BY group_id")?;
    let ids = statement
        .query_map([viewer.to_string()], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut views = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(view) = group_view(conn, id, viewer, online)? {
            views.push(view);
        }
    }
    Ok(views)
}

pub(crate) fn group_view(
    conn: &Connection,
    id: i64,
    viewer: u64,
    online: &dyn Fn(u64) -> bool,
) -> rusqlite::Result<Option<GroupView>> {
    let Some((name, owner_text)) = conn
        .query_row(
            "SELECT name, owner_guid FROM chat_groups WHERE id = ?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let Some(role) = role_of(conn, id, viewer)? else {
        return Ok(None);
    };
    let mut statement = conn.prepare(
        "SELECT guid, role FROM chat_group_members WHERE group_id = ?1
          ORDER BY CASE role WHEN 'owner' THEN 0 WHEN 'admin' THEN 1 ELSE 2 END,
                   joined_at, guid",
    )?;
    let rows = statement.query_map([id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut members = Vec::new();
    for row in rows {
        let (raw_guid, member_role) = row?;
        let Ok(guid) = raw_guid.trim().parse::<u64>() else {
            continue;
        };
        let member_name = player_name(conn, guid)?.unwrap_or_else(|| raw_guid.clone());
        members.push(GroupMemberView {
            guid,
            name: member_name,
            role: member_role,
            online: online(guid),
        });
    }
    Ok(Some(GroupView {
        id,
        guid: group_guid(id),
        name,
        owner_guid: owner_text.trim().parse::<u64>().unwrap_or(0),
        role,
        unread: unread_count(conn, id, viewer)?,
        last_message_id: last_message_id(conn, id)?,
        members,
    }))
}

/// The reserved `c_player_data(1502)` payload the client patch strips before
/// the original relation logic sees it.
pub(crate) fn directory_json(views: &[GroupView]) -> String {
    let groups = views
        .iter()
        .map(|view| {
            json!({
                "id": view.id,
                "guid": view.guid,
                "name": view.name,
                "owner_guid": view.owner_guid,
                "role": view.role,
                "unread": view.unread,
                "last_message_id": view.last_message_id,
                "member_count": view.members.len(),
                "online_count": view.members.iter().filter(|member| member.online).count(),
                "members": view.members.iter().map(|member| json!({
                    "guid": member.guid,
                    "name": member.name,
                    "role": member.role,
                    "online": member.online,
                })).collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    let version = views
        .iter()
        .map(|view| view.last_message_id)
        .max()
        .unwrap_or(0);
    json!({ "__groups__": groups, "__group_version__": version }).to_string()
}

/// Ask the live runtime to re-push the directory to these players. The backend
/// has no access to live connections, so it uses the group outbox the runtime
/// already consumes every tick.
pub(crate) fn queue_directory_refresh(dir: &Path, group_id: i64, recipients: &[String]) {
    let command = json!({
        "id": new_command_id(),
        "type": "group_directory",
        "channel": "group_directory",
        "group": group_id.to_string(),
        "from": Value::Null,
        "to": recipients,
        "body": "",
    });
    let _ = append_json_line(dir, &command);
}


