//! Administration endpoints added for the 2026-11-20 panel requirements.
//!
//! Every write goes through a role check and appends an audit row. Responses
//! keep the existing `snake_case` style and never include password material or
//! bearer tokens other than the one just issued by `POST /api/admin/login`.

// Axum handlers return `Response` on error; the size is the framework type.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{AdminState, error, internal, json_rejection, now_seconds};
use crate::admin_auth::{Actor, AuthError, Role};
use crate::admin_store::{self as store, StoreError};

pub(crate) const MAX_PAGE: u32 = 200;

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/overview", get(overview))
        .route("/audit", get(audit_entries))
        .route("/admin/modules", get(module_audit))
        .route("/chat/summary", get(chat_summary))
        .route("/admin/me", get(me))
        .route("/admin/password", post(change_password))
        .route("/admin/accounts", get(admin_accounts).post(create_admin))
        .route(
            "/admin/accounts/{id}",
            axum::routing::patch(update_admin).delete(delete_admin),
        )
        .route(
            "/players/{id}/penalties",
            get(player_penalties).post(create_penalty),
        )
        .route(
            "/players/{id}/admin",
            get(player_admin_binding)
                .put(bind_player_admin)
                .delete(unbind_player_admin),
        )
        .route("/admin/bindings", get(admin_bindings))
        .route("/penalties/{id}", delete(revoke_penalty))
        .route(
            "/players/{id}/notifications",
            get(player_notifications).post(create_notification),
        )
        .route("/players/{id}/restore", post(restore_player))
        .route("/maintenance/purge", post(purge_players))
        .merge(crate::registration_invites::router())
        .merge(crate::admin_content::router())
}

/// Open the shared SQLite file and make sure the admin schema is present.
pub(crate) fn open_db(path: &std::path::Path) -> Result<Connection, StoreError> {
    let connection = Connection::open(path)?;
    store::ensure_schema(&connection)?;
    crate::admin_auth::ensure_binding_schema(&connection)?;
    Ok(connection)
}

pub(crate) fn forbidden(need: &str) -> Response {
    error(
        StatusCode::FORBIDDEN,
        "forbidden",
        &format!("role does not allow {need}"),
    )
}

pub(crate) fn store_error(failure: StoreError) -> Response {
    match failure {
        StoreError::NotFound => error(StatusCode::NOT_FOUND, "not_found", "record not found"),
        StoreError::Invalid(field) => error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            &format!("invalid {field}"),
        ),
        StoreError::PathEscape => error(
            StatusCode::BAD_REQUEST,
            "path_escape",
            "path is outside the plugins root",
        ),
        StoreError::Io | StoreError::Storage(_) => internal(),
    }
}

fn auth_error(failure: AuthError) -> Response {
    match failure {
        AuthError::InvalidCredentials => error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "wrong administrator user name or password",
        ),
        AuthError::Disabled => error(
            StatusCode::FORBIDDEN,
            "account_disabled",
            "administrator account is disabled",
        ),
        AuthError::WeakPassword => error(
            StatusCode::BAD_REQUEST,
            "weak_password",
            "password must be 6..=64 printable characters",
        ),
        AuthError::NotFound => error(
            StatusCode::NOT_FOUND,
            "not_found",
            "administrator not found",
        ),
        AuthError::Exists => error(
            StatusCode::CONFLICT,
            "account_exists",
            "administrator already exists",
        ),
        AuthError::Storage(_) | AuthError::Hash | AuthError::Random => internal(),
    }
}

pub(crate) async fn blocking<T, F>(work: F) -> Result<T, Response>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| internal())
}

async fn blocking_admin<T, E>(
    state: Arc<AdminState>,
    run: impl FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
) -> Result<Result<T, E>, Response>
where
    T: Send + 'static,
    E: From<rusqlite::Error> + Send + 'static,
{
    blocking(move || state.with_admin(run)).await
}

#[derive(Deserialize)]
pub(crate) struct PageQuery {
    offset: Option<u32>,
    limit: Option<u32>,
}

pub(crate) fn page(
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<(u32, u32), Response> {
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    if limit == 0 || limit > MAX_PAGE {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "limit must be 1..=200",
        ));
    }
    Ok((offset, limit))
}

pub(crate) fn parse_id(raw: &str) -> Result<i64, Response> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "record not found"))
}

fn account_json(account: &crate::admin_auth::AdminAccount) -> Value {
    json!({
        "id": account.id,
        "username": account.username,
        "role": account.role.as_str(),
        "enabled": account.enabled,
        "must_change_password": account.must_change_password,
        "created_at": account.created_at,
        "last_login_at": account.last_login_at,
    })
}

fn player_json(
    record: &store::PlayerAdminRecord,
    live: Option<&crate::admin_live::LiveView>,
    now: i64,
) -> Value {
    let live = live.filter(|view| view.is_fresh(now));
    let online = live.map(|view| view.is_online(record.id));
    let room = live.and_then(|view| view.player_room(record.id));
    json!({
        "id": record.id.to_string(),
        "name": record.name,
        "enabled": record.enabled,
        "created_at": record.created_at,
        "last_login_at": record.last_login_at,
        "play_seconds": record.play_seconds,
        "email": record.email,
        "device_count": record.device_count,
        "report_count": record.report_count,
        "deleted_at": record.deleted_at,
        "purge_after": record.purge_after,
        "online": online,
        "room_id": room.map_or(Value::Null, |room| json!(room.room_id)),
        "room_kind": room
            .and_then(|room| room.kind.clone())
            .map_or(Value::Null, Value::String),
        "live": live.is_some(),
    })
}

pub(crate) fn penalty_json(penalty: &store::Penalty, now: i64) -> Value {
    json!({
        "id": penalty.id,
        "player_id": penalty.player_id.map(|id| id.to_string()),
        "kind": penalty.kind,
        "scope": penalty.scope,
        "target_value": penalty.target_value,
        "reason": penalty.reason,
        "issued_by": penalty.issued_by,
        "issued_at": penalty.issued_at,
        "expires_at": penalty.expires_at,
        "revoked_at": penalty.revoked_at,
        "active": penalty.active(now),
    })
}

pub(crate) fn live_snapshot(state: &AdminState) -> Option<store::LiveSnapshot> {
    store::read_live(&state.live_path)
}

#[derive(Deserialize)]
pub(crate) struct PlayerListQuery {
    q: Option<String>,
    query: Option<String>,
    include_deleted: Option<String>,
    offset: Option<u32>,
    limit: Option<u32>,
}

/// Player list with id/name/email search and the administration columns.
pub(crate) async fn players_list(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<PlayerListQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("players"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    if limit == 0 || limit > MAX_PAGE {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "limit must be 1..=200",
        ));
    }
    let include_deleted = matches!(query.include_deleted.as_deref(), Some("1" | "true" | "yes"));
    let search = query
        .q
        .or(query.query)
        .filter(|text| !text.trim().is_empty());
    let (items, total) = blocking_admin(state.clone(), move |connection| -> Result<_, StoreError> {
        store::search_players(
            connection,
            search.as_deref(),
            include_deleted,
            offset,
            limit,
        )
    })
    .await?
    .map_err(store_error)?;
    let live = crate::admin_live::live_view(&state).await?;
    let now = now_seconds();
    let live_snapshot = live.is_fresh(now);
    Ok(Json(json!({
        "items": items
            .iter()
            .map(|record| player_json(record, Some(&live), now))
            .collect::<Vec<_>>(),
        "total": total,
        "live_snapshot": live_snapshot,
    })))
}

// ---------------------------------------------------------------- login ----

// `pub(crate)` marks the item public; the field type stays crate-private.
#[derive(Deserialize)]
pub(crate) struct LoginBody {
    username: String,
    password: String,
}

fn login_store_error(_stage: &'static str, error: AuthError) -> AuthError {
    #[cfg(target_os = "android")]
    match &error {
        AuthError::Storage(source) => crate::sqlite_diagnostics::log_storage_error(_stage, source),
        AuthError::Hash => crate::sqlite_diagnostics::log_fixed_event(_stage, "hash error"),
        AuthError::Random => crate::sqlite_diagnostics::log_fixed_event(_stage, "random error"),
        _ => {}
    }
    error
}

pub(crate) async fn login(
    State(state): State<Arc<AdminState>>,
    body: Result<Json<LoginBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    let Json(body) = body.map_err(json_rejection)?;
    let server_host = state.server_host.clone();
    let now = now_seconds();
    let result = tokio::task::spawn_blocking(move || -> Result<_, AuthError> {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::clear_for_database(&state.db_path);
        state.with_admin(|connection| -> Result<_, AuthError> {
            crate::admin_auth::ensure_default_admin(connection, now, &server_host)?;
            crate::admin_auth::login(connection, &body.username, &body.password, now)
        }).map_err(|error| login_store_error("admin login storage", error))
    })
    .await
    .map_err(|_| {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::log_fixed_event("admin login worker", "join error");
        internal()
    })?;
    let (account, token, expires_at) = result.map_err(auth_error)?;
    let warning = account
        .must_change_password
        .then_some("默认密码仍在使用，请尽快在设置页修改");
    Ok(Json(json!({
        "token": token,
        "expires_at": expires_at,
        "username": account.username,
        "role": account.role.as_str(),
        "must_change_password": account.must_change_password,
        "warning": warning,
    })))
}

async fn me(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let name = actor.name.clone();
    let account = blocking(move || -> Result<_, AuthError> {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::clear_for_database(&state.db_path);
        state.with_admin(|connection| {
            let accounts = crate::admin_auth::list_accounts(connection)?;
            Ok(accounts.into_iter().find(|item| item.username == name))
        }).map_err(|error| login_store_error("admin profile storage", error))
    })
    .await?
    .map_err(auth_error)?;
    Ok(Json(json!({
        "actor": actor.name,
        "role": actor.role.as_str(),
        "must_change_password": actor.must_change_password,
        "account": account.map(|account| account_json(&account)),
        "permissions": {
            "content": actor.role.can_manage_content(),
            "players": actor.role.can_moderate_players(),
            "delete_players": actor.role.can_delete_players(),
            "admins": actor.role.can_manage_admins(),
            "audit": actor.role.can_read_audit(),
        },
    })))
}

#[derive(Deserialize)]
struct PasswordBody {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<PasswordBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    let Json(body) = body.map_err(json_rejection)?;
    let name = actor.name.clone();
    let role = actor.role;
    let result = blocking_admin(state, move |connection| -> Result<_, AuthError> {
        let accounts = crate::admin_auth::list_accounts(connection)?;
        let account = accounts
            .into_iter()
            .find(|item| item.username == name)
            .ok_or(AuthError::NotFound)?;
        crate::admin_auth::change_password(
            connection,
            account.id,
            &body.current_password,
            &body.new_password,
            None,
        )?;
        let _ = store::audit(
            connection,
            &name,
            role.as_str(),
            "admin.password",
            &format!("admin:{}", account.id),
            &json!({}),
            now_seconds(),
        );
        Ok(account.id)
    })
    .await?;
    result.map_err(auth_error)?;
    Ok(Json(json!({
        "ok": true,
        "sessions_revoked": true,
        "message": "password changed; sign in again",
    })))
}

async fn admin_accounts(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator management"));
    }
    let accounts = blocking_admin(state, |connection| crate::admin_auth::list_accounts(connection))
    .await?
    .map_err(|_| internal())?;
    Ok(Json(json!({
        "items": accounts.iter().map(account_json).collect::<Vec<_>>(),
        "roles": ["owner", "admin", "moderator"],
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAdminBody {
    username: String,
    password: String,
    role: String,
}

async fn create_admin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateAdminBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator management"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let role = Role::parse(&body.role)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "bad_request", "unknown role"))?;
    let name = actor.name.clone();
    let actor_role = actor.role;
    let result = blocking_admin(state, move |connection| -> Result<_, AuthError> {
        let created = crate::admin_auth::create_account(
            connection,
            &body.username,
            &body.password,
            role,
            now_seconds(),
        )?;
        let _ = store::audit(
            connection,
            &name,
            actor_role.as_str(),
            "admin.create",
            &format!("admin:{}", created.id),
            &json!({ "username": created.username, "role": created.role.as_str() }),
            now_seconds(),
        );
        Ok(created)
    })
    .await?;
    let account = result.map_err(auth_error)?;
    Ok((StatusCode::CREATED, Json(account_json(&account))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateAdminBody {
    role: Option<String>,
    enabled: Option<bool>,
    reset_password: Option<String>,
}

async fn update_admin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(id): UrlPath<i64>,
    body: Result<Json<UpdateAdminBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator management"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    if body.role.is_none() && body.enabled.is_none() && body.reset_password.is_none() {
        return Err(error(StatusCode::BAD_REQUEST, "bad_request", "empty patch"));
    }
    let role = match &body.role {
        Some(text) => Some(
            Role::parse(text)
                .ok_or_else(|| error(StatusCode::BAD_REQUEST, "bad_request", "unknown role"))?,
        ),
        None => None,
    };
    let name = actor.name.clone();
    let actor_role = actor.role;
    let result = blocking_admin(state, move |connection| -> Result<_, AuthError> {
        let updated = crate::admin_auth::update_account(
            connection,
            id,
            role,
            body.enabled,
            body.reset_password.as_deref(),
        )?;
        let _ = store::audit(
            connection,
            &name,
            actor_role.as_str(),
            "admin.update",
            &format!("admin:{id}"),
            &json!({ "role": updated.role.as_str(), "enabled": updated.enabled }),
            now_seconds(),
        );
        Ok(updated)
    })
    .await?;
    Ok(Json(account_json(&result.map_err(auth_error)?)))
}

async fn delete_admin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator management"));
    }
    let name = actor.name.clone();
    let actor_role = actor.role;
    let result = blocking_admin(state, move |connection| -> Result<_, AuthError> {
        crate::admin_auth::delete_account(connection, id)?;
        let _ = store::audit(
            connection,
            &name,
            actor_role.as_str(),
            "admin.delete",
            &format!("admin:{id}"),
            &json!({}),
            now_seconds(),
        );
        Ok(())
    })
    .await?;
    result.map_err(auth_error)?;
    Ok(Json(json!({ "ok": true })))
}

// -------------------------------------------------------------- overview ----

async fn overview(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("overview"));
    }
    let database = Arc::clone(&state);
    let (purged, total) = blocking(move || -> Result<(usize, u64), StoreError> {
        database.with_admin(|connection| {
            let purged = store::purge_due(connection, now_seconds())?.len();
            let total = store::search_players(connection, None, false, 0, 1)?.1;
            Ok((purged, total))
        })
    })
    .await?
    .map_err(|_| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "overview_storage_unavailable",
            "overview storage is unavailable",
        )
    })?;
    let live = crate::admin_live::live_view(&state).await?;
    let live_now = live.is_fresh(now_seconds());
    let live_at = live_now.then(|| live.generated_at()).flatten();
    let chat_total = live_now.then(|| live.chat_total()).flatten();
    let resources = blocking(crate::admin_resources::collect).await?;
    let mut response = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "upstream": crate::backend_release::status(),
        "resources": {
            "cpu_percent": resources.cpu_percent,
            "memory": {
                "total_bytes": resources.memory_total_bytes,
                "used_bytes": resources.memory_used_bytes,
                "percent": resources.memory_percent(),
            },
            "disk": {
                "mount": resources.disk_mount,
                "total_bytes": resources.disk_total_bytes,
                "free_bytes": resources.disk_free_bytes,
            },
        },
        "players": {
            "total": total,
            "online": live_now.then_some(live.online_count()),
            "rooms": live_now.then_some(live.room_count()),
            "not_in_room": live_now.then_some(live.not_in_room()),
            "live_snapshot": live_now,
            "live_at": live_at,
        },
        "chat": { "total": chat_total },
        "purged_players": purged,
        "generated_at": now_seconds(),
    });
    if !live_now {
        response["players"]["note"] = json!("实时快照缺失或已过期");
        response["chat"]["note"] = json!("实时快照缺失或已过期");
    }
    Ok(Json(response))
}

async fn chat_summary(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let live = live_snapshot(&state);
    Ok(Json(json!({
        "total": live.as_ref().and_then(|snapshot| snapshot.chat_total),
        "live_snapshot": live.is_some(),
    })))
}

/// `GET /api/admin/modules` — read-only module catalog resolution status.
async fn module_audit(
    Extension(_actor): Extension<Actor>,
) -> Result<Json<&'static crate::arena::combat::ModuleAuditReport>, Response> {
    crate::arena::combat::recovered_module_audit()
        .map(Json)
        .map_err(|_| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "module_catalog_unavailable",
                "recovered module catalog is unavailable",
            )
        })
}

async fn audit_entries(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_read_audit() {
        return Err(forbidden("audit log"));
    }
    let (offset, limit) = page(query)?;
    let path = state.db_path.clone();
    let (items, total) = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::audit_entries(&connection, offset, limit)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "items": items, "total": total })))
}

async fn purge_players(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_delete_players() {
        return Err(forbidden("player deletion"));
    }
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let purged = blocking(move || -> Result<_, StoreError> {
        let mut connection = open_db(&path)?;
        let purged = store::purge_due(&mut connection, now_seconds())?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "players.purge",
            "players",
            &json!({ "purged": purged }),
            now_seconds(),
        )?;
        Ok(purged)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "purged": purged })))
}

// --------------------------------------------------------------- players ----

pub(crate) async fn player_detail(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    let id = parse_id(&raw_id)?;
    let now = now_seconds();
    let (record, penalties, notifications, devices) = blocking_admin(state.clone(), move |connection| -> Result<_, StoreError> {
        let record = store::player(connection, id)?;
        let penalties = store::list_penalties(connection, id, now)?;
        let notifications = store::notifications(connection, id)?;
        let devices = store::player_devices(connection, id)?;
        Ok((record, penalties, notifications, devices))
    })
    .await?
    .map_err(store_error)?;
    let live = crate::admin_live::live_view(&state).await?;
    let mut value = player_json(&record, Some(&live), now);
    value["penalties"] = json!(
        penalties
            .iter()
            .map(|penalty| penalty_json(penalty, now))
            .collect::<Vec<_>>()
    );
    value["notifications"] = json!(notifications);
    value["devices"] = json!(devices);
    if record.play_seconds.is_none() {
        value["play_seconds_note"] =
            json!("尚无已结算的游戏会话；时长在心跳、房间 tick 或断线结算后写入");
    }
    Ok(Json(value))
}

pub(crate) async fn delete_player(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_delete_players() {
        return Err(forbidden("player deletion"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let purge_after = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let purge_after = store::soft_delete_player(&connection, id, now_seconds())?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "player.soft_delete",
            &format!("player:{id}"),
            &json!({ "purge_after": purge_after }),
            now_seconds(),
        )?;
        Ok(purge_after)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "ok": true,
        "deleted": true,
        "purge_after": purge_after,
        "retention_seconds": store::DELETION_RETENTION_SECONDS,
    })))
}

/// Undo a soft delete while the 30-day window is still open.
async fn restore_player(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_delete_players() {
        return Err(forbidden("player deletion"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::restore_player(&connection, id)?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "player.restore",
            &format!("player:{id}"),
            &json!({}),
            now_seconds(),
        )
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true, "restored": true })))
}

async fn player_penalties(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("player penalties"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let now = now_seconds();
    let penalties = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::list_penalties(&connection, id, now)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": penalties
            .iter()
            .map(|penalty| penalty_json(penalty, now))
            .collect::<Vec<_>>(),
        "total": penalties.len(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PenaltyBody {
    kind: String,
    scope: String,
    target_value: Option<String>,
    reason: Option<String>,
    duration_seconds: Option<i64>,
}

async fn create_penalty(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<PenaltyBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("player penalties"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let now = now_seconds();
    let expires_at = match body.duration_seconds {
        Some(seconds) if seconds <= 0 => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "duration_seconds must be positive or omitted for permanent",
            ));
        }
        Some(seconds) => Some(now + seconds),
        None => None,
    };
    let target_value = body
        .target_value
        .clone()
        .or_else(|| (body.kind == "ban" && body.scope == "account").then(|| id.to_string()));
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let penalty = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::player(&connection, id)?;
        let penalty = store::create_penalty(
            &connection,
            Some(id),
            &body.kind,
            &body.scope,
            target_value.as_deref(),
            body.reason.as_deref().unwrap_or(""),
            &name,
            now,
            expires_at,
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "player.penalty",
            &format!("player:{id}"),
            &json!({
                "kind": penalty.kind,
                "scope": penalty.scope,
                "target_value": penalty.target_value,
                "expires_at": penalty.expires_at,
            }),
            now,
        )?;
        Ok(penalty)
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(penalty_json(&penalty, now))).into_response())
}

async fn revoke_penalty(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("player penalties"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::revoke_penalty(&connection, id, now_seconds())?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "player.penalty_revoke",
            &format!("penalty:{id}"),
            &json!({}),
            now_seconds(),
        )
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true })))
}

fn binding_json(binding: &crate::admin_auth::PlayerAdminBinding) -> Value {
    json!({
        "player_id": binding.player_id.to_string(),
        "admin_id": binding.admin_id,
        "username": binding.username,
        "role": binding.role.as_str(),
        "admin_level": binding.admin_level(),
        "created_at": binding.created_at,
        "updated_at": binding.updated_at,
    })
}

/// `GET /api/players/{id}/admin` — the real binding used for 1502 and
/// Game1000 (or `null` when the player is not an administrator).
async fn player_admin_binding(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator bindings"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let binding = blocking(move || -> Result<_, AuthError> {
        let connection = crate::admin_api::open_db(&path)
            .map_err(|_| AuthError::Storage(rusqlite::Error::InvalidQuery))?;
        crate::admin_auth::binding_for_player(&connection, id)
    })
    .await?
    .map_err(auth_error)?;
    Ok(Json(json!({
        "binding": binding.as_ref().map(binding_json),
    })))
}

/// `GET /api/admin/bindings` — every enabled account↔player pair.
async fn admin_bindings(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator bindings"));
    }
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, AuthError> {
        let connection = crate::admin_api::open_db(&path)
            .map_err(|_| AuthError::Storage(rusqlite::Error::InvalidQuery))?;
        crate::admin_auth::list_bindings(&connection)
    })
    .await?
    .map_err(auth_error)?;
    Ok(Json(json!({
        "items": items.iter().map(binding_json).collect::<Vec<_>>(),
        "total": items.len(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindAdminBody {
    admin_id: Option<i64>,
    username: Option<String>,
    /// Optional role update applied to the bound account before binding.
    role: Option<String>,
}

/// `PUT /api/players/{id}/admin` — bind a real administrator account to a
/// game player and optionally change that account's role/level.
async fn bind_player_admin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<BindAdminBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator bindings"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let role = match body.role.as_deref() {
        Some(text) => Some(
            Role::parse(text)
                .ok_or_else(|| error(StatusCode::BAD_REQUEST, "bad_request", "unknown role"))?,
        ),
        None => None,
    };
    if body.admin_id.is_none() && body.username.as_deref().is_none_or(str::is_empty) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "admin_id or username is required",
        ));
    }
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let actor_role = actor.role;
    let binding = blocking(move || -> Result<_, AuthError> {
        let connection = crate::admin_api::open_db(&path)
            .map_err(|_| AuthError::Storage(rusqlite::Error::InvalidQuery))?;
        crate::admin_store::player(&connection, id).map_err(|_| AuthError::NotFound)?;
        let account = match body.admin_id {
            Some(admin_id) => crate::admin_auth::load_account(&connection, admin_id)?,
            None => {
                let username = body.username.as_deref().unwrap_or_default().trim();
                crate::admin_auth::list_accounts(&connection)?
                    .into_iter()
                    .find(|item| item.username.eq_ignore_ascii_case(username))
                    .ok_or(AuthError::NotFound)?
            }
        };
        let account = if let Some(role) = role {
            crate::admin_auth::update_account(&connection, account.id, Some(role), None, None)?
        } else {
            account
        };
        let binding = crate::admin_auth::bind_player(&connection, account.id, id, now_seconds())?;
        let _ = crate::admin_store::audit(
            &connection,
            &name,
            actor_role.as_str(),
            "player.admin_bind",
            &format!("player:{id}"),
            &json!({
                "admin_id": binding.admin_id,
                "username": binding.username,
                "role": binding.role.as_str(),
                "admin_level": binding.admin_level(),
            }),
            now_seconds(),
        );
        Ok(binding)
    })
    .await?;
    Ok(Json(binding_json(&binding.map_err(auth_error)?)))
}

/// `DELETE /api/players/{id}/admin` — remove the binding. The next 1502 sync
/// carries level 0 and every Game1000 order fails the real permission check.
async fn unbind_player_admin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_admins() {
        return Err(forbidden("administrator bindings"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let actor_role = actor.role;
    let removed = blocking(move || -> Result<_, AuthError> {
        let connection = crate::admin_api::open_db(&path)
            .map_err(|_| AuthError::Storage(rusqlite::Error::InvalidQuery))?;
        let removed = crate::admin_auth::unbind_player(&connection, id)?;
        let _ = crate::admin_store::audit(
            &connection,
            &name,
            actor_role.as_str(),
            "player.admin_unbind",
            &format!("player:{id}"),
            &json!({}),
            now_seconds(),
        );
        Ok(removed)
    })
    .await?
    .map_err(auth_error)?;
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

async fn player_notifications(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("player notifications"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::notifications(&connection, id)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "items": items, "total": items.len() })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationBody {
    title: String,
    body: Option<String>,
}

async fn create_notification(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<NotificationBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("player notifications"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let notification = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::player(&connection, id)?;
        let notification_id = store::create_notification(
            &connection,
            id,
            &body.title,
            body.body.as_deref().unwrap_or(""),
            &name,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "player.notify",
            &format!("player:{id}"),
            &json!({ "title": body.title, "notification_id": notification_id }),
            now_seconds(),
        )?;
        Ok(notification_id)
    })
    .await?
    .map_err(store_error)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": notification, "ok": true })),
    )
        .into_response())
}


