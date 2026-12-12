//! Local-only admin HTTP API. Bearer auth, loopback binding, no cookies/CORS.
//! Handlers read the existing SQLite player store; no parallel player state.

// Axum handlers return `Response` on error; the size is the framework type.
#![allow(clippy::result_large_err)]

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Extension, Path as UrlPath, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin_auth::Actor;
use crate::players::{Player, PlayerId, PlayerStore};
use crate::runtime::ServerConfig;

#[derive(Debug)]
pub enum AdminError {
    ProfileExists,
    ProfileInvalid,
    Config,
    Accounts(crate::admin_auth::AuthError),
    EmbeddedStorage(Box<dyn std::error::Error + Send + Sync>),
    Io,
    Bind,
}

impl fmt::Display for AdminError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ProfileExists => "access profile already exists",
            Self::ProfileInvalid => "access profile is invalid",
            Self::Config => "server config is invalid",
            Self::Accounts(error) => {
                return write!(f, "administrator database could not start: {error}");
            }
            Self::EmbeddedStorage(error) => {
                return write!(f, "embedded administrator storage could not start: {error}");
            }
            Self::Io => "I/O error",
            Self::Bind => "admin listener could not bind",
        })
    }
}

impl std::error::Error for AdminError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Accounts(error) => Some(error),
            Self::EmbeddedStorage(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct AccessProfile {
    bind_ip: String,
    port: u16,
    server_url: String,
    admin_token: String,
}

/// Create a fresh loopback admin profile with its own 256-bit bearer token.
pub fn create_access_profile(output: &Path, port: u16) -> Result<(), AdminError> {
    write_access_profile(output, port)?;
    println!("created admin access profile at {}", output.display());
    Ok(())
}

fn write_access_profile(output: &Path, port: u16) -> Result<(), AdminError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| AdminError::Io)?;
    let token: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    let profile = AccessProfile {
        bind_ip: "127.0.0.1".to_owned(),
        port,
        server_url: format!("http://127.0.0.1:{port}"),
        admin_token: token,
    };
    let bytes = serde_json::to_vec_pretty(&profile).map_err(|_| AdminError::Io)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => AdminError::ProfileExists,
            _ => AdminError::Io,
        })?;
    std::io::Write::write_all(&mut file, &bytes).map_err(|_| AdminError::Io)?;
    Ok(())
}

fn load_profile(path: &Path) -> Result<AccessProfile, AdminError> {
    let text = std::fs::read_to_string(path).map_err(|_| AdminError::Io)?;
    let profile: AccessProfile =
        serde_json::from_str(&text).map_err(|_| AdminError::ProfileInvalid)?;
    if profile.admin_token.is_empty() {
        return Err(AdminError::ProfileInvalid);
    }
    Ok(profile)
}

pub(crate) struct AdminState {
    pub(crate) token: String,
    pub(crate) config_path: PathBuf,
    pub(crate) db_path: PathBuf,
    pub(crate) embedded_storage: Option<crate::admin_embedded_storage::EmbeddedAdminStorage>,
    pub(crate) world_path: PathBuf,
    pub(crate) server_host: String,
    pub(crate) auth_port: u16,
    pub(crate) web_root: PathBuf,
    /// Live runtime snapshot written by the game runtime, if present.
    pub(crate) live_path: PathBuf,
    /// Directory scanned for `manifest.json` plugin descriptors.
    pub(crate) plugins_root: PathBuf,
}

impl AdminState {
    pub(crate) fn with_admin<R, E>(
        &self,
        run: impl FnOnce(&mut rusqlite::Connection) -> Result<R, E>,
    ) -> Result<R, E>
    where
        E: From<rusqlite::Error>,
    {
        if let Some(storage) = &self.embedded_storage {
            return storage.with_admin(run).map_err(|_| E::from(storage_lock_error()))?;
        }
        let mut connection = crate::admin_api::open_db(&self.db_path).map_err(|error| match error {
            crate::admin_store::StoreError::Storage(source) => source,
            _ => rusqlite::Error::InvalidQuery,
        })?;
        run(&mut connection)
    }

    pub(crate) fn with_players<R>(
        &self,
        run: impl FnOnce(&mut PlayerStore) -> Result<R, crate::players::PlayerStoreError>,
    ) -> Result<R, crate::players::PlayerStoreError> {
        if let Some(storage) = &self.embedded_storage {
            return storage.with_players(run).map_err(|_| storage_lock_error())?;
        }
        let mut store = PlayerStore::open(&self.db_path)?;
        run(&mut store)
    }

    pub(crate) fn with_lobby<R>(
        &self,
        run: impl FnOnce(&mut crate::lobby_rooms::LobbyStore) -> Result<R, crate::players::PlayerStoreError>,
    ) -> Result<R, crate::players::PlayerStoreError> {
        if let Some(storage) = &self.embedded_storage {
            return storage.with_lobby(run).map_err(|_| storage_lock_error())?;
        }
        let mut store = crate::lobby_rooms::LobbyStore::open(&self.db_path)?;
        run(&mut store)
    }
}

fn storage_lock_error() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERNAL), None)
}

pub(crate) fn router(state: Arc<AdminState>) -> Router {
    let api: Router<Arc<AdminState>> = Router::new()
        .route("/status", get(status))
        .route(
            "/players",
            get(crate::admin_api::players_list).post(create_player),
        )
        .route(
            "/players/{id}",
            get(crate::admin_api::player_detail)
                .patch(update_player)
                .delete(crate::admin_api::delete_player),
        )
        .route("/world", get(world).put(put_world))
        .route("/bot-settings", get(bot_settings).put(put_bot_settings))
        .merge(crate::admin_api::router())
        .merge(crate::admin_live::router())
        .merge(crate::plugin_runtime::router())
        .merge(crate::group_chat::router())
        .merge(crate::clans::router())
        .merge(crate::room_capacity::router())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer,
        ));
    // Lobby discovery and target selection are public. They never expose
    // credentials or the admin token.
    let public: Router<Arc<AdminState>> = Router::new()
        .route("/lobby/rooms", get(lobby_rooms))
        .route("/lobby/join", post(lobby_join))
        .route("/admin/login", post(crate::admin_api::login));
    let index = state.web_root.join("index.html");
    Router::new()
        .route("/health", get(health))
        .nest("/api", public.merge(api))
        .fallback_service(
            tower_http::services::ServeDir::new(&state.web_root)
                .fallback(tower_http::services::ServeFile::new(index)),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn(response_headers))
        .with_state(state)
}

async fn response_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; object-src 'none'"
            .parse().expect("constant CSP"));
    headers.insert(
        header::X_FRAME_OPTIONS,
        "DENY".parse().expect("constant header"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        "nosniff".parse().expect("constant header"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("constant header"),
    );
    response
}

pub(crate) fn json_rejection(rejection: JsonRejection) -> Response {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "request body exceeds 1 MiB",
        )
    } else {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid JSON request",
        )
    }
}

async fn require_bearer(
    State(state): State<Arc<AdminState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let supplied = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned);
    let Some(token) = supplied else {
        return unauthorized();
    };
    let actor = if token == state.token {
        // The access profile keeps full owner rights so an existing
        // deployment never needs a login before the panel is updated.
        Actor::profile()
    } else {
        let database = Arc::clone(&state);
        let now = now_seconds();
        let resolved = tokio::task::spawn_blocking(move || {
            database.with_admin(|connection| -> Result<_, crate::admin_auth::AuthError> {
                Ok(crate::admin_auth::resolve_session(connection, &token, now)?.map(|account| Actor {
                    name: account.username,
                    role: account.role,
                    must_change_password: account.must_change_password,
                }))
            })
        })
        .await;
        match resolved {
            Ok(Ok(Some(actor))) => actor,
            Ok(Ok(None)) => return unauthorized(),
            _ => return internal(),
        }
    };
    request.extensions_mut().insert(actor);
    next.run(request).await
}

fn unauthorized() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "authentication required",
    )
}

pub(crate) fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "code": code, "message": message }))).into_response()
}

pub(crate) fn internal() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "internal error",
    )
}

pub(crate) fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ready" }))
}

#[cfg(target_os = "android")]
fn log_lobby_rooms_error(stage: &'static str, error: &crate::players::PlayerStoreError) {
    match error {
        crate::players::PlayerStoreError::Storage(source)
        | crate::players::PlayerStoreError::Initialize(_, source) => {
            crate::sqlite_diagnostics::log_storage_error(stage, source);
        }
        _ => crate::sqlite_diagnostics::log_fixed_event(stage, "store error"),
    }
}

async fn lobby_rooms(
    State(state): State<Arc<AdminState>>,
) -> Result<Json<Vec<crate::lobby_rooms::LobbyRoomStatus>>, Response> {
    let rooms = tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::clear_for_database(&state.db_path);
        state.with_lobby(|lobby| lobby.rooms()).map_err(|_error| {
            #[cfg(target_os = "android")]
            log_lobby_rooms_error("lobby rooms storage", &_error);
        })
    })
    .await
    .map_err(|_| {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::log_fixed_event("lobby rooms worker", "join error");
        internal()
    })?
    .map_err(|_| internal())?;
    Ok(Json(rooms))
}

#[derive(Deserialize)]
struct LobbyJoinRequest {
    guid: LobbyGuid,
    room_id: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum LobbyGuid {
    Number(u64),
    Text(String),
}

impl LobbyGuid {
    fn parse(&self) -> Option<u64> {
        let value = match self {
            Self::Number(value) => *value,
            Self::Text(value) => value.parse().ok()?,
        };
        (value > 0 && value <= i64::MAX as u64).then_some(value)
    }
}

async fn lobby_join(
    State(state): State<Arc<AdminState>>,
    request: Result<Json<LobbyJoinRequest>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    let Json(request) = request.map_err(json_rejection)?;
    let guid = request.guid.parse().ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_guid",
            "guid must be a positive decimal player id",
        )
    })?;
    let player = PlayerId::from_i64(guid as i64);
    let room_id = request.room_id;
    let result = tokio::task::spawn_blocking(move || -> Result<_, LobbyJoinHttpError> {
        let entity = state.with_players(|store| store.load(player)).map_err(|error| match error {
            crate::players::PlayerStoreError::NotFound => LobbyJoinHttpError::PlayerNotFound,
            _ => LobbyJoinHttpError::Internal,
        })?;
        if !entity.enabled {
            return Err(LobbyJoinHttpError::PlayerDisabled);
        }
        state.with_lobby(|lobby| {
            if !lobby.is_online(player)? {
                return Ok(Err(LobbyJoinHttpError::PlayerOffline));
            }
            let Some(room) = lobby.room(room_id)? else {
                return Ok(Err(LobbyJoinHttpError::RoomNotFound));
            };
            if let Some(capacity) = room.capacity {
                let members = lobby.members(room_id)?;
                if members.len() >= capacity && !members.contains(&guid) {
                    return Ok(Err(LobbyJoinHttpError::RoomFull));
                }
            }
            lobby.join_pending(player, room_id)?;
            Ok(Ok(room))
        }).map_err(|_| LobbyJoinHttpError::Internal)?
    })
    .await
    .map_err(|_| internal())?;
    let room = result.map_err(|failure| match failure {
        LobbyJoinHttpError::PlayerNotFound => error(
            StatusCode::NOT_FOUND,
            "player_not_found",
            "player does not exist",
        ),
        LobbyJoinHttpError::RoomNotFound => error(
            StatusCode::NOT_FOUND,
            "room_not_found",
            "lobby room does not exist",
        ),
        LobbyJoinHttpError::PlayerOffline => error(
            StatusCode::CONFLICT,
            "player_offline",
            "player is not connected to the game server",
        ),
        LobbyJoinHttpError::PlayerDisabled => error(
            StatusCode::CONFLICT,
            "player_disabled",
            "player is disabled",
        ),
        LobbyJoinHttpError::RoomFull => {
            error(StatusCode::CONFLICT, "room_full", "lobby room is full")
        }
        LobbyJoinHttpError::Internal => internal(),
    })?;
    Ok(Json(json!({ "ok": true, "room": room })))
}

enum LobbyJoinHttpError {
    PlayerNotFound,
    RoomNotFound,
    PlayerOffline,
    PlayerDisabled,
    RoomFull,
    Internal,
}

async fn status(State(state): State<Arc<AdminState>>) -> Result<Json<Value>, Response> {
    let (total, enabled) = counts(state)
        .await
        .map_err(|message| error(StatusCode::INTERNAL_SERVER_ERROR, "internal", &message))?;
    Ok(Json(json!({
        "player_count": total,
        "enabled_player_count": enabled
    })))
}

async fn counts(state: Arc<AdminState>) -> Result<(u64, u64), String> {
    tokio::task::spawn_blocking(move || {
        state.with_players(|store| store.player_counts()).map_err(|error| format!("counts: {error}"))
    })
    .await
    .map_err(|_| "counts_worker_failed".to_owned())?
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreatePlayer {
    name: String,
}

async fn create_player(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreatePlayer>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(crate::admin_api::forbidden("player creation"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    if !valid_name(&body.name) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "name must be 1..=64 bytes",
        ));
    }
    let database = Arc::clone(&state);
    let name = body.name;
    let insert_name = name.clone();
    let created = tokio::task::spawn_blocking(move || database.with_players(|store| store.create_player(&insert_name)))
    .await
    .map_err(|_| internal())?
    .map_err(|_| internal())?;
    let (id, credential) = created;
    let mut hex = String::with_capacity(64);
    for byte in credential.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    let pairing = json!({
        "local_player_id": id.get(),
        "local_credential": hex,
        "server_host": state.server_host,
        "auth_port": state.auth_port,
    });
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "player": { "id": id.get().to_string(), "name": name, "enabled": true },
            "pairing_json": pairing.to_string(),
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdatePlayer {
    name: Option<String>,
    enabled: Option<bool>,
}

async fn update_player(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdatePlayer>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(crate::admin_api::forbidden("player updates"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = raw_id
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .map(PlayerId::from_i64)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "player not found"))?;
    if body.name.is_none() && body.enabled.is_none() {
        return Err(error(StatusCode::BAD_REQUEST, "bad_request", "empty patch"));
    }
    if let Some(name) = &body.name
        && !valid_name(name)
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "name must be 1..=64 bytes",
        ));
    }
    let updated = tokio::task::spawn_blocking(move || -> Result<Player, StoreStep> {
        state.with_players(|store| {
            if let Some(name) = &body.name {
                store.rename(id, name)?;
            }
            if let Some(enabled) = body.enabled {
                if enabled { store.enable(id)?; } else { store.disable(id)?; }
            }
            store.load(id)
        }).map_err(StoreStep::from_store)
    })
    .await
    .map_err(|_| internal())?;
    match updated {
        Ok(player) => Ok(Json(json!({
            "id": player.id.get().to_string(),
            "name": player.name,
            "enabled": player.enabled
        }))),
        Err(StoreStep::NotFound) => Err(error(
            StatusCode::NOT_FOUND,
            "not_found",
            "player not found",
        )),
        Err(StoreStep::Internal) => Err(internal()),
    }
}

enum StoreStep {
    NotFound,
    Internal,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotSettings {
    arena_bot_preferred_distance: f32,
    arena_bot_distance_tolerance: f32,
}

enum BotSettingsError {
    Invalid,
    Internal,
}

fn read_bot_settings(path: &Path) -> Result<(Value, BotSettings), ()> {
    let value: Value =
        serde_json::from_slice(&std::fs::read(path).map_err(|_| ())?).map_err(|_| ())?;
    let config = ServerConfig::from_json(&value, path.parent().ok_or(())?).map_err(|_| ())?;
    Ok((
        value,
        BotSettings {
            arena_bot_preferred_distance: config.arena_bot_preferred_distance,
            arena_bot_distance_tolerance: config.arena_bot_distance_tolerance,
        },
    ))
}

async fn bot_settings(State(state): State<Arc<AdminState>>) -> Result<Json<Value>, Response> {
    let path = state.config_path.clone();
    let (_, settings) = tokio::task::spawn_blocking(move || read_bot_settings(&path))
        .await
        .map_err(|_| internal())?
        .map_err(|_| internal())?;
    Ok(Json(
        json!({ "config": settings, "applies_on": "next_server_start" }),
    ))
}

async fn put_bot_settings(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<BotSettings>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(crate::admin_api::forbidden("bot settings"));
    }
    let Json(settings) = body.map_err(json_rejection)?;
    let path = state.config_path.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<BotSettings, BotSettingsError> {
        let (mut value, _) = read_bot_settings(&path).map_err(|_| BotSettingsError::Internal)?;
        value["arena_bot_preferred_distance"] = json!(settings.arena_bot_preferred_distance);
        value["arena_bot_distance_tolerance"] = json!(settings.arena_bot_distance_tolerance);
        let config =
            ServerConfig::from_json(&value, path.parent().ok_or(BotSettingsError::Internal)?)
                .map_err(|_| BotSettingsError::Invalid)?;
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&value).map_err(|_| BotSettingsError::Internal)?,
        )
        .map_err(|_| BotSettingsError::Internal)?;
        Ok(BotSettings {
            arena_bot_preferred_distance: config.arena_bot_preferred_distance,
            arena_bot_distance_tolerance: config.arena_bot_distance_tolerance,
        })
    })
    .await
    .map_err(|_| internal())?;
    let settings = result.map_err(|step| match step {
        BotSettingsError::Invalid => error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid bot distance settings",
        ),
        _ => internal(),
    })?;
    Ok(Json(
        json!({ "config": settings, "applies_on": "next_server_start" }),
    ))
}

impl StoreStep {
    fn from_store(error: crate::players::PlayerStoreError) -> Self {
        match error {
            crate::players::PlayerStoreError::NotFound => Self::NotFound,
            _ => Self::Internal,
        }
    }
}

async fn world(State(state): State<Arc<AdminState>>) -> Result<Json<Value>, Response> {
    let path = state.world_path.clone();
    let config = tokio::task::spawn_blocking(move || read_world(&path))
        .await
        .map_err(|_| internal())?
        .map_err(|_| internal())?;
    Ok(Json(
        json!({ "config": config, "applies_on": "next_server_start" }),
    ))
}

async fn put_world(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(crate::admin_api::forbidden("scene configuration"));
    }
    let Json(mut value) = body.map_err(json_rejection)?;
    let object = value.as_object_mut().ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "config must be an object",
        )
    })?;
    let scene_id = object
        .get("scene_id")
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<u64>().ok())
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "scene_id must be a decimal string",
            )
        })?;
    object.insert("scene_id".to_owned(), json!(scene_id));
    if crate::world::SceneConfig::from_json(&value).is_err() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid scene configuration",
        ));
    }
    let path = state.world_path.clone();
    let stored = value.clone();
    tokio::task::spawn_blocking(move || write_world(&path, &stored))
        .await
        .map_err(|_| internal())?
        .map_err(|_| internal())?;
    let mut response = value;
    if let Some(response_object) = response.as_object_mut() {
        response_object.insert("scene_id".to_owned(), json!(scene_id.to_string()));
    }
    Ok(Json(
        json!({ "config": response, "applies_on": "next_server_start" }),
    ))
}

fn read_world(path: &Path) -> Result<Value, ()> {
    let text = std::fs::read_to_string(path).map_err(|_| ())?;
    let mut value: Value = serde_json::from_str(&text).map_err(|_| ())?;
    if let Some(object) = value.as_object_mut()
        && let Some(scene) = object.get("scene_id").and_then(Value::as_u64)
    {
        object.insert("scene_id".to_owned(), json!(scene.to_string()));
    }
    Ok(value)
}

fn write_world(path: &Path, value: &Value) -> Result<(), ()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| ())?;
    std::fs::write(path, bytes).map_err(|_| ())
}

                                                                              /// when the server runs from a deployment subdirectory.
fn live_snapshot_path(config_dir: &Path) -> PathBuf {
    if let Some(explicit) = std::env::var_os("ASTRACRAFT_ADMIN_LIVE") {
        return PathBuf::from(explicit);
    }
    let nested = config_dir.join("work/live/admin-live.json");
    // Accept the directory before the game process writes its first snapshot:
    // the admin service may start earlier and must not cache the wrong path.
    if nested.is_file() || config_dir.join("work/live").is_dir() {
        return nested;
    }
    match config_dir.parent() {
        Some(parent)
            if parent.join("work/live/admin-live.json").is_file()
                || parent.join("work/live").is_dir() =>
        {
            parent.join("work/live/admin-live.json")
        }
        _ => nested,
    }
}

fn prepare(
    game_config: &Path,
    access_profile: &Path,
    web_root: &Path,
    embedded: bool,
    game: Option<&crate::runtime::EmbeddedGame>,
) -> Result<(Router, std::net::TcpListener, tokio::runtime::Runtime), AdminError> {
    if !web_root.is_dir() {
        return Err(AdminError::Io);
    }
    let profile = load_profile(access_profile)?;
    let ip: IpAddr = profile
        .bind_ip
        .parse()
        .map_err(|_| AdminError::ProfileInvalid)?;
    if !ip.is_loopback() {
        return Err(AdminError::ProfileInvalid);
    }
    let text = std::fs::read_to_string(game_config).map_err(|_| AdminError::Io)?;
    let value: Value = serde_json::from_str(&text).map_err(|_| AdminError::Config)?;
    let dir = game_config.parent().ok_or(AdminError::Config)?;
    let config = ServerConfig::from_json(&value, dir).map_err(|_| AdminError::Config)?;
    // The documented default owner is created once; a changed password is
    // never overwritten by a later start.
    let embedded_storage = if let Some(game) = game {
        let (storage, _) = crate::admin_embedded_storage::EmbeddedAdminStorage::from_game(
            Arc::clone(&game.core),
            now_seconds(),
            &config.advertised_ip,
        )
        .map_err(|error| AdminError::EmbeddedStorage(Box::new(error)))?;
        Some(storage)
    } else if embedded {
        let (storage, _) = crate::admin_embedded_storage::EmbeddedAdminStorage::open(
            &config.db_path, now_seconds(), &config.advertised_ip,
        ).map_err(|error| AdminError::EmbeddedStorage(Box::new(error)))?;
        Some(storage)
    } else {
        crate::admin_auth::open_with_default(&config.db_path, now_seconds(), &config.advertised_ip)
            .map_err(AdminError::Accounts)?;
        None
    };
    let state = Arc::new(AdminState {
        token: profile.admin_token.clone(),
        config_path: game_config.to_path_buf(),
        db_path: config.db_path.clone(),
        embedded_storage,
        world_path: config.world_path.clone(),
        server_host: config.advertised_ip.clone(),
        auth_port: config.auth_port,
        web_root: web_root.to_path_buf(),
        live_path: if embedded {
            crate::live_snapshot::embedded_live_directory(dir).join("admin-live.json")
        } else {
            live_snapshot_path(dir)
        },
        plugins_root: dir.join("plugins"),
    });
    // Enabled plugins that ask for autostart come back with the panel.
    crate::plugin_runtime::autostart(&state);
    let app = router(state);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_io()
        .build()
        .map_err(|_| AdminError::Io)?;
    let listener = std::net::TcpListener::bind((ip, profile.port)).map_err(|_| AdminError::Bind)?;
    listener.set_nonblocking(true).map_err(|_| AdminError::Io)?;
    Ok((app, listener, runtime))
}

/// Run the admin HTTP listener (static SPA + API) until the process stops.
pub fn serve(game_config: &Path, access_profile: &Path, web_root: &Path) -> Result<(), AdminError> {
    let (app, listener, runtime) = prepare(game_config, access_profile, web_root, false, None)?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(listener).map_err(|_| AdminError::Io)?;
        axum::serve(listener, app).await.map_err(|_| AdminError::Io)
    })
}

/// A running embedded admin listener. Dropping it stops and joins its thread.
pub struct EmbeddedAdmin {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for EmbeddedAdmin {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Start the app-private admin service on the dedicated loopback port.
pub fn start_embedded(
    game_config: &Path,
    access_profile: &Path,
    web_root: &Path,
) -> Result<EmbeddedAdmin, AdminError> {
    start_embedded_on_port(game_config, access_profile, web_root, 59114)
}

/// Start the embedded panel against the existing game stores without opening
/// another SQLite connection.
pub fn start_embedded_with_game(
    game_config: &Path,
    access_profile: &Path,
    web_root: &Path,
    game: &crate::runtime::EmbeddedGame,
) -> Result<EmbeddedAdmin, AdminError> {
    start_embedded_on_port_with_game(game_config, access_profile, web_root, 59114, game)
}

fn start_embedded_on_port(
    game_config: &Path,
    access_profile: &Path,
    web_root: &Path,
    port: u16,
) -> Result<EmbeddedAdmin, AdminError> {
    start_embedded_on_port_inner(game_config, access_profile, web_root, port, None)
}

fn start_embedded_on_port_with_game(
    game_config: &Path,
    access_profile: &Path,
    web_root: &Path,
    port: u16,
    game: &crate::runtime::EmbeddedGame,
) -> Result<EmbeddedAdmin, AdminError> {
    start_embedded_on_port_inner(game_config, access_profile, web_root, port, Some(game))
}

fn start_embedded_on_port_inner(
    game_config: &Path,
    access_profile: &Path,
    web_root: &Path,
    port: u16,
    game: Option<&crate::runtime::EmbeddedGame>,
) -> Result<EmbeddedAdmin, AdminError> {
    let root = game_config.parent().ok_or(AdminError::Config)?;
    if let Some(game) = game
        && std::fs::canonicalize(game_config).map_err(|_| AdminError::Io)?
            != std::fs::canonicalize(&game.config_path).map_err(|_| AdminError::Io)?
    {
        return Err(AdminError::Config);
    }
    if std::fs::canonicalize(access_profile.parent().ok_or(AdminError::Config)?)
        .map_err(|_| AdminError::Io)?
        != std::fs::canonicalize(root).map_err(|_| AdminError::Io)?
        || std::fs::canonicalize(web_root).map_err(|_| AdminError::Io)?
            != std::fs::canonicalize(root.join("admin")).map_err(|_| AdminError::Io)?
    {
        return Err(AdminError::Config);
    }
    match std::fs::metadata(access_profile) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match write_access_profile(access_profile, port) {
                Ok(()) | Err(AdminError::ProfileExists) => {}
                Err(error) => return Err(error),
            }
        }
        Err(_) => return Err(AdminError::Io),
    }
    let profile = load_profile(access_profile)?;
    if profile.bind_ip != "127.0.0.1"
        || profile.port != port
        || profile.server_url != format!("http://127.0.0.1:{port}")
        || profile.admin_token.len() != 64
        || !profile
            .admin_token
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(AdminError::ProfileInvalid);
    }
    let (app, listener, runtime) = prepare(game_config, access_profile, web_root, true, game)?;
    let listener = {
        let _guard = runtime.enter();
        tokio::net::TcpListener::from_std(listener).map_err(|_| AdminError::Io)?
    };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("embedded-admin".to_owned())
        .spawn(move || {
            runtime.block_on(async move {
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await;
            });
        })
        .map_err(|_| AdminError::Io)?;
    Ok(EmbeddedAdmin {
        stop: Some(stop),
        thread: Some(thread),
    })
}


