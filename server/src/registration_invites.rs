//! One-use registration invitations, separate from the login allow-list.

use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Extension, Path as UrlPath, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::admin::{AdminState, internal, now_seconds};
use crate::admin_api::{PageQuery, blocking, forbidden, page, parse_id, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};

pub(crate) fn ensure_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS registration_invites (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            code TEXT NOT NULL UNIQUE,
            created_at INTEGER NOT NULL,
            created_by TEXT NOT NULL,
            used_at INTEGER,
            used_by INTEGER,
            revoked_at INTEGER
        );",
    )
}

/// A database predating admin settings retains the existing open-registration default.
pub(crate) fn registration_allowed(connection: &Connection) -> rusqlite::Result<bool> {
    let has_settings = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'admin_settings'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_settings {
        return Ok(true);
    }
    let setting: Option<String> = connection
        .query_row(
            "SELECT setting_value FROM admin_settings WHERE category = 'login' AND setting_key = 'allow_register'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match setting {
        None => true,
        Some(raw) => {
            let value = serde_json::from_str::<Value>(&raw).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            crate::penalty_gate::flag(&value)
        }
    })
}

pub(crate) fn available_id(connection: &Connection, code: &str) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT id FROM registration_invites WHERE code = ?1 AND used_at IS NULL AND revoked_at IS NULL",
            params![code.trim()],
            |row| row.get(0),
        )
        .optional()
}

pub(crate) fn consume(
    connection: &Connection,
    id: i64,
    player_id: i64,
    now: i64,
) -> rusqlite::Result<()> {
    let changed = connection.execute(
        "UPDATE registration_invites SET used_at = ?1, used_by = ?2
         WHERE id = ?3 AND used_at IS NULL AND revoked_at IS NULL",
        params![now, player_id, id],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/admin/registration-invites", get(list).post(issue))
        .route("/admin/registration-invites/{id}", axum::routing::delete(revoke))
}

async fn list(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("registration invitations"));
    }
    let (offset, limit) = page(query)?;
    let (items, total) = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let total: i64 = connection.query_row("SELECT COUNT(*) FROM registration_invites", [], |row| row.get(0))?;
            let mut statement = connection.prepare(
                "SELECT id, created_at, created_by, used_at, used_by, revoked_at
                 FROM registration_invites ORDER BY id DESC LIMIT ?1 OFFSET ?2",
            )?;
            let rows = statement.query_map(params![limit, offset], |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "created_at": row.get::<_, i64>(1)?,
                    "created_by": row.get::<_, String>(2)?,
                    "used_at": row.get::<_, Option<i64>>(3)?,
                    "used_by": row.get::<_, Option<i64>>(4)?,
                    "revoked_at": row.get::<_, Option<i64>>(5)?,
                }))
            })?;
            Ok((rows.collect::<Result<Vec<_>, _>>()?, total))
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({"items": items, "total": total})))
}

async fn issue(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("registration invitations"));
    }
    // The original client accepts at most 15 characters in its invite panel.
    let mut random = [0u8; 9];
    getrandom::fill(&mut random).map_err(|_| internal())?;
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits = random.iter().fold(0u128, |value, byte| (value << 8) | u128::from(*byte));
    let code: String = (0..14)
        .map(|index| alphabet[((bits >> (67 - index * 5)) & 31) as usize] as char)
        .collect();
    let now = now_seconds();
    let saved_code = code.clone();
    let id = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT INTO registration_invites (code, created_at, created_by) VALUES (?1, ?2, ?3)",
                params![saved_code, now, actor.name],
            )?;
            let id = transaction.last_insert_rowid();
            store::audit(&transaction, &actor.name, actor.role.as_str(), "registration_invite.issue",
                &format!("registration_invite:{id}"), &json!({}), now)?;
            transaction.commit()?;
            Ok(id)
        })
    })
    .await?
    .map_err(store_error)?;
    let mut response = Json(json!({"id": id, "code": code, "created_at": now})).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().map_err(|_| internal())?);
    Ok(response)
}

async fn revoke(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("registration invitations"));
    }
    let id = parse_id(&raw_id)?;
    let now = now_seconds();
    blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let transaction = connection.transaction()?;
            let changed = transaction.execute(
                "UPDATE registration_invites SET revoked_at = ?1 WHERE id = ?2 AND used_at IS NULL AND revoked_at IS NULL",
                params![now, id],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound);
            }
            store::audit(&transaction, &actor.name, actor.role.as_str(), "registration_invite.revoke",
                &format!("registration_invite:{id}"), &json!({}), now)?;
            transaction.commit()?;
            Ok(())
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({"ok": true, "revoked": true})))
}
