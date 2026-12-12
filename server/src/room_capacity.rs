//! Shared room-capacity settings for the admin and game processes.

#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, State};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{AdminState, json_rejection, now_seconds};
use crate::admin_api::{blocking, forbidden, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};

const MAX_CAPACITY: u16 = 255;

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new().route("/room-capacities", get(get_capacities).put(put_capacities))
}

pub(crate) fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_capacities (
             match_type INTEGER PRIMARY KEY CHECK(match_type BETWEEN -1 AND 65535),
             capacity INTEGER NOT NULL CHECK(capacity BETWEEN 1 AND 255)
         );",
    )
}

/// The capture mode has six distinct physical team lanes.
fn hard_limit(match_type: u16) -> Option<usize> {
    match match_type {
        600 | 602 | 604 => Some(crate::identity::modes::CAPTURE_SEATS_PER_TEAM * 2),
        1201 => Some(2),
        _ => None,
    }
}

/// Read without creating a schema or changing connection state. An absent
/// setting preserves the caller's original behavior, including unlimited rooms.
pub(crate) fn effective_capacity(
    conn: &Connection,
    match_type: u16,
    fallback: usize,
) -> rusqlite::Result<usize> {
    // Mode 0 is the fixed public lobby; private parties use mode 3002 and
    // retain their own capacity settings.
    if match_type == 0 {
        return Ok(usize::MAX);
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'room_capacities')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(fallback);
    }
    let configured: Option<u16> = conn
        .query_row(
            "SELECT capacity FROM room_capacities WHERE match_type IN (-1, ?1)
             ORDER BY match_type DESC LIMIT 1",
            [match_type],
            |row| row.get(0),
        )
        .optional()?;
    Ok(resolve_capacity(configured, match_type, fallback))
}

fn resolve_capacity(configured: Option<u16>, match_type: u16, fallback: usize) -> usize {
    if match_type == 0 {
        return usize::MAX;
    }
    // The original duel requires exactly two seats. A global default of one
    // must not leave a player waiting for an opponent who can never join.
    if match_type == 1201 {
        return 2;
    }
    match configured {
        None => fallback,
        Some(capacity) => {
            let capacity = usize::from(capacity);
            hard_limit(match_type).map_or(capacity, |limit| capacity.min(limit))
        }
    }
}

#[derive(Deserialize)]
struct Override {
    match_type: u16,
    capacity: Option<u16>,
}

#[derive(Deserialize)]
struct Update {
    default_capacity: Option<u16>,
    overrides: Vec<Override>,
}

fn validate(update: &Update) -> Result<(), StoreError> {
    let valid = |n: u16| (1..=MAX_CAPACITY).contains(&n);
    if update.default_capacity.is_some_and(|n| !valid(n)) {
        return Err(StoreError::Invalid("default_capacity (1..255)"));
    }
    let mut seen = BTreeSet::new();
    for entry in &update.overrides {
        if !seen.insert(entry.match_type) {
            return Err(StoreError::Invalid("duplicate match_type"));
        }
        if entry.match_type == 0 && entry.capacity.is_some() {
            return Err(StoreError::Invalid("public lobby has no capacity limit"));
        }
        if entry.capacity.is_some_and(|n| !valid(n)) {
            return Err(StoreError::Invalid("capacity (1..255)"));
        }
    }
    Ok(())
}

fn display_capacity(capacity: usize) -> Option<usize> {
    (capacity != usize::MAX).then_some(capacity)
}

fn view(conn: &Connection) -> Result<Value, StoreError> {
    let mut statement =
        conn.prepare("SELECT match_type, capacity FROM room_capacities ORDER BY match_type")?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, u16>(1)?)))?;
    let mut default = None;
    let mut overrides = BTreeMap::new();
    for row in rows {
        let (mode, capacity) = row?;
        if mode == -1 {
            default = Some(capacity);
        } else if mode != 0 {
            let mode = u16::try_from(mode).map_err(|_| StoreError::Invalid("match_type"))?;
            overrides.insert(mode, capacity);
        }
    }
    drop(statement);

    // The lobby and an independent match can share a mode but have different
    // original defaults. Show both where available, rather than inventing one.
    let lobby: BTreeMap<_, _> = crate::lobby_rooms::default_rooms()
        .into_iter()
        .map(|room| (room.match_type, room))
        .collect();
    let mut mode_ids: BTreeSet<u16> = lobby.keys().copied().collect();
    mode_ids.extend(
        crate::identity::modes::registry::all()
            .iter()
            .filter_map(|mode| {
                crate::world::arena_room_capacity(mode.match_type).map(|_| mode.match_type)
            }),
    );
    mode_ids.extend(overrides.keys().copied());
    let mut modes = Vec::with_capacity(mode_ids.len());
    for match_type in mode_ids {
        let lobby_room = lobby.get(&match_type);
        let rule = crate::identity::modes::registry::get(match_type);
        let match_fallback = crate::world::arena_room_capacity(match_type);
        let lobby_fallback = lobby_room.map(|room| {
            if crate::arena_infinite::is_infinite_arena(match_type) {
                room.capacity.or(match_fallback).unwrap_or(usize::MAX)
            } else {
                room.capacity.unwrap_or(usize::MAX)
            }
        });
        let fallback = lobby_fallback.or(match_fallback);
        let configurable = !matches!(match_type, 0 | 1201);
        let configured = if configurable {
            overrides.get(&match_type).copied().or(default)
        } else {
            None
        };
        let effective = fallback.map(|value| resolve_capacity(configured, match_type, value));
        let match_effective =
            match_fallback.map(|value| resolve_capacity(configured, match_type, value));
        modes.push(json!({
            "match_type": match_type,
            "capacity_configurable": configurable,
            "name": lobby_room.map(|room| room.mode_name).or_else(|| rule.map(|row| row.name.as_str())),
            "has_lobby_room": lobby_room.is_some(),
            "fallback_capacity": fallback.and_then(display_capacity),
            "effective_capacity": effective.and_then(display_capacity),
            "match_fallback_capacity": match_fallback,
            "match_effective_capacity": match_effective,
            "override_capacity": overrides.get(&match_type),
            "configured_capacity": configured,
            "hard_limit": hard_limit(match_type),
        }));
    }
    let entries: Vec<Value> = overrides
        .into_iter()
        .map(|(match_type, capacity)| json!({"match_type": match_type, "capacity": capacity}))
        .collect();
    Ok(json!({"default_capacity": default, "overrides": entries, "modes": modes}))
}

async fn get_capacities(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("room capacities"));
    }
    let result = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            ensure_schema(connection)?;
            view(connection)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(result))
}

async fn put_capacities(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<Update>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("room capacity management"));
    }
    let Json(update) = body.map_err(json_rejection)?;
    validate(&update).map_err(store_error)?;
    let actor_name = actor.name;
    let role = actor.role.as_str();
    let result = blocking(move || {
        state.with_admin(|connection| -> Result<Value, StoreError> {
            ensure_schema(connection)?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM room_capacities", [])?;
            if let Some(capacity) = update.default_capacity {
                tx.execute(
                    "INSERT INTO room_capacities (match_type, capacity) VALUES (-1, ?1)",
                    [capacity],
                )?;
            }
            for entry in &update.overrides {
                if let Some(capacity) = entry.capacity {
                    tx.execute(
                        "INSERT INTO room_capacities (match_type, capacity) VALUES (?1, ?2)",
                        params![entry.match_type, capacity],
                    )?;
                }
            }
            let snapshot = view(&tx)?;
            store::audit(
                &tx,
                &actor_name,
                role,
                "room.capacity.update",
                "rooms",
                &json!({
                    "default_capacity": snapshot["default_capacity"],
                    "overrides": snapshot["overrides"],
                }),
                now_seconds(),
            )?;
            tx.commit()?;
            Ok(snapshot)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(result))
}


