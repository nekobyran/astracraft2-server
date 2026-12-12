//! Reports, notices, settings, activities, shop and plugins.
//!
//! These handlers keep the shared conventions from `admin_api`: a role check
//! before every write, one audit row per mutation, and `snake_case` JSON.

// Axum handlers return `Response` on error; the size is the framework type.
#![allow(clippy::result_large_err)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Extension, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::admin::AdminState;
use crate::admin::{error, json_rejection, now_seconds};
use crate::admin_api::{PageQuery, blocking, forbidden, open_db, page, parse_id, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};

#[path = "admin_content_reports.rs"]
mod report_handlers;

const MAX_LOADING_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const CLIENT_LOADING_NOTE: &str = "current.json 同时写 image（资源逻辑名）与 image_file（loading/uploads 实体）。客户端的 local_loading_art 把 image_file 复制到 xfile.get_res_root_path()/picked_image/，再按 picked_image/<name> 交给原 load_bg，因此上传图不需要重打 ui.npk；image 只在没有 image_file 时按 ui.npk 逻辑名加载。改动随数据包（assets/private_server/loading）进入 APK 后生效。";

pub(crate) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/admin/seasons", get(seasons).post(create_season))
        .route(
            "/admin/seasons/{season_id}",
            axum::routing::patch(update_season).delete(delete_season),
        )
        .route(
            "/admin/loading/assets",
            get(loading_assets)
                .post(upload_loading_asset)
                .patch(update_loading_asset)
                .delete(delete_loading_asset)
                .layer(DefaultBodyLimit::max(MAX_LOADING_IMAGE_BYTES + 64 * 1024)),
        )
        .route("/admin/loading/assets/preview", get(preview_loading_asset))
        .route(
            "/admin/season-loading",
            get(season_loading).put(save_season_loading),
        )
        .route(
            "/admin/season-loading/export",
            get(list_loading_packs).post(export_loading_pack),
        )
        .route(
            "/admin/season-loading/packs/{id}/{*path}",
            get(loading_pack_file),
        )
        .merge(report_handlers::router())
        .route("/notices", get(notices).post(create_notice))
        .route(
            "/notices/{id}",
            get(notice_detail)
                .patch(update_notice)
                .delete(delete_notice),
        )
        .route("/notices/{id}/publish", post(publish_notice))
        .route("/notices/{id}/history", get(notice_history))
        .route("/settings", get(read_settings).put(put_settings))
        .route("/activities", get(activities).post(create_activity))
        .route(
            "/activities/{id}",
            get(activity_detail)
                .patch(update_activity)
                .delete(delete_activity),
        )
        .route("/shop/items", get(shop_items).post(create_shop_item))
        .route(
            "/shop/items/{id}",
            get(shop_item_detail)
                .patch(update_shop_item)
                .delete(delete_shop_item),
        )
        .route("/plugins", get(plugins).post(scan_plugins))
        .route("/plugins/{id}", axum::routing::delete(remove_plugin))
        .route("/plugins/{id}/enable", post(enable_plugin))
        .route("/plugins/{id}/disable", post(disable_plugin))
}

fn notice_json(notice: &store::Notice) -> Value {
    json!({
        "id": notice.id,
        "title": notice.title,
        "body_markdown": notice.body_markdown,
        "kind": notice.kind,
        "rewards": notice.rewards,
        "status": notice.status,
        "created_at": notice.created_at,
        "updated_at": notice.updated_at,
        "published_at": notice.published_at,
        "published_by": notice.published_by,
    })
}

fn activity_json(activity: &store::Activity) -> Value {
    json!({
        "id": activity.id,
        "name": activity.name,
        "description": activity.description,
        "conditions": activity.conditions,
        "rewards": activity.rewards,
        "enabled": activity.enabled,
        "starts_at": activity.starts_at,
        "ends_at": activity.ends_at,
        "created_at": activity.created_at,
        "updated_at": activity.updated_at,
    })
}

fn shop_json(item: &store::ShopItem) -> Value {
    json!({
        "id": item.id,
        "name": item.name,
        "type": item.item_type,
        "price": item.price,
        "currency": item.currency,
        "stock": item.stock,
        "enabled": item.enabled,
        "description": item.description,
        "payload": item.payload,
        "created_at": item.created_at,
        "updated_at": item.updated_at,
    })
}

fn plugin_json(plugin: &store::Plugin) -> Value {
    json!({
        "id": plugin.plugin_id,
        "name": plugin.name,
        "version": plugin.version,
        "permissions": plugin.permissions,
        "entry": plugin.entry,
        "directory": plugin.directory,
        "enabled": plugin.enabled,
        "discovered_at": plugin.discovered_at,
        "updated_at": plugin.updated_at,
    })
}

fn season_json(season: &store::Season) -> Value {
    json!({
        "season_id": season.season_id,
        "name": season.name,
        "enabled": season.enabled,
        "updated_at": season.updated_at,
        "updated_by": season.updated_by,
    })
}

fn loading_asset_json(asset: &store::LoadingAsset) -> Value {
    json!({
        "logical_name": asset.logical_name,
        "content_type": asset.content_type,
        "size_bytes": asset.size_bytes,
        "enabled": asset.enabled,
        "updated_at": asset.updated_at,
        "updated_by": asset.updated_by,
    })
}

fn loading_config_json(config: &store::LoadingConfig) -> Value {
    json!({
        "exists": config.exists,
        "season_id": config.season_id,
        "image": config.image,
        "enabled": config.enabled,
        "updated_at": config.updated_at,
        "updated_by": config.updated_by,
    })
}

fn assets_root(state: &AdminState) -> PathBuf {
    state
        .config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn current_json_path(state: &AdminState) -> PathBuf {
    assets_root(state).join("loading").join("current.json")
}

fn read_current_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_current_json(path: &Path, value: &Value) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| StoreError::Io)?;
    }
    let raw = serde_json::to_vec_pretty(value).map_err(|_| StoreError::Io)?;
    std::fs::write(path, raw).map_err(|_| StoreError::Io)
}

/// Write the admin-selected season into the runtime world file. The whole scene
/// config is re-validated with the same parser the server uses at startup, and
/// the replacement is atomic, so a bad season can never leave a half-written
/// `world.json` behind.
fn write_season_to_world(path: &Path, season_id: i64) -> Result<Value, StoreError> {
    if !(0..=store::MAX_SEASON_ID).contains(&season_id) {
        return Err(StoreError::Invalid("season"));
    }
    let raw = std::fs::read(path).map_err(|_| StoreError::Io)?;
    let mut world: Value =
        serde_json::from_slice(&raw).map_err(|_| StoreError::Invalid("world"))?;
    world
        .as_object_mut()
        .ok_or(StoreError::Invalid("world"))?
        .insert("season_id".to_owned(), json!(season_id));
    crate::world::SceneConfig::from_json(&world).map_err(|_| StoreError::Invalid("world"))?;
    let mut temporary = path.to_path_buf();
    temporary.set_extension("json.season-tmp");
    let bytes = serde_json::to_vec_pretty(&world).map_err(|_| StoreError::Io)?;
    std::fs::write(&temporary, bytes).map_err(|_| StoreError::Io)?;
    std::fs::rename(&temporary, path).map_err(|_| StoreError::Io)?;
    Ok(json!({
        "season_id": world["season_id"].clone(),
        "path": path.to_string_lossy().replace('\\', "/"),
        "synced": true,
    }))
}

fn clean_logical_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > 180
        || name.starts_with('/')
        || name.contains('\\')
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let segments: Vec<&str> = name.split('/').collect();
    if segments
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-'))
    {
        return None;
    }
    Some(name.to_owned())
}

#[derive(Deserialize)]
struct SeasonLoadingQuery {
    logical_name: Option<String>,
}

fn required_logical_name(
    query: Result<Query<SeasonLoadingQuery>, QueryRejection>,
) -> Result<String, Response> {
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    clean_logical_name(query.logical_name.as_deref().unwrap_or("")).ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid loading asset logical name",
        )
    })
}

async fn seasons(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::seasons(&connection)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": items.iter().map(season_json).collect::<Vec<_>>(),
        "total": items.len(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSeasonBody {
    season_id: i64,
    name: String,
    #[serde(default = "enabled_default")]
    enabled: bool,
}

fn enabled_default() -> bool {
    true
}

async fn create_season(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateSeasonBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("seasons"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let season = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let season = store::create_season(
            &connection,
            body.season_id,
            &body.name,
            body.enabled,
            &name,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "season.create",
            &format!("season:{}", body.season_id),
            &json!({ "name": season.name, "enabled": season.enabled }),
            now_seconds(),
        )?;
        Ok(season)
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(season_json(&season))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSeasonBody {
    name: Option<String>,
    enabled: Option<bool>,
}

async fn update_season(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdateSeasonBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("seasons"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let season = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let season = store::update_season(
            &connection,
            id,
            body.name.as_deref(),
            body.enabled,
            &name,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "season.update",
            &format!("season:{id}"),
            &json!({ "name": season.name, "enabled": season.enabled }),
            now_seconds(),
        )?;
        Ok(season)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(season_json(&season)))
}

async fn delete_season(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("seasons"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::delete_season(&connection, id)?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "season.delete",
            &format!("season:{id}"),
            &json!({}),
            now_seconds(),
        )
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn loading_assets(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::loading_assets(&connection)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": items.iter().map(loading_asset_json).collect::<Vec<_>>(),
        "total": items.len(),
    })))
}

fn image_type(data: &[u8]) -> Option<(&'static str, &'static str)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n")
        && data.get(12..16) == Some(b"IHDR")
        && data.get(data.len().saturating_sub(8)..data.len().saturating_sub(4)) == Some(b"IEND")
    {
        return Some(("image/png", "png"));
    }
    if data.starts_with(b"\xff\xd8\xff") && data.ends_with(b"\xff\xd9") {
        return Some(("image/jpeg", "jpg"));
    }
    if (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) && data.last() == Some(&0x3b) {
        return Some(("image/gif", "gif"));
    }
    if data.len() >= 12
        && &data[..4] == b"RIFF"
        && &data[8..12] == b"WEBP"
        && u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize == data.len() - 8
    {
        return Some(("image/webp", "webp"));
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Extract the first file part from `multipart/form-data`; raw bodies pass through.
fn upload_payload<'a>(body: &'a [u8], content_type: &str) -> Result<&'a [u8], Response> {
    if !content_type.contains("multipart/form-data") {
        return Ok(body);
    }
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().trim_matches('"'))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "multipart upload needs a boundary",
            )
        })?;
    let delimiter = format!("--{boundary}");
    let start = find_subslice(body, delimiter.as_bytes())
        .map(|index| index + delimiter.len())
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "multipart file part is missing",
            )
        })?;
    let headers = find_subslice(&body[start..], b"\r\n\r\n").ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "multipart file headers are invalid",
        )
    })?;
    let payload_start = start + headers + 4;
    let close = format!("\r\n{delimiter}");
    let payload_end = payload_start
        + find_subslice(&body[payload_start..], close.as_bytes()).ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "multipart file part is incomplete",
            )
        })?;
    Ok(&body[payload_start..payload_end])
}

async fn upload_loading_asset(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<SeasonLoadingQuery>, QueryRejection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("loading assets"));
    }
    let logical_name = required_logical_name(query)?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let payload = upload_payload(&body, content_type)?;
    if payload.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "loading image body is empty",
        ));
    }
    if payload.len() > MAX_LOADING_IMAGE_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "loading image exceeds 5 MiB",
        ));
    }
    let (detected_type, extension) = image_type(payload).ok_or_else(|| {
        error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "loading asset must be PNG, JPEG, GIF or WebP",
        )
    })?;
    let root = assets_root(&state);
    let uploads = root.join("loading").join("uploads");
    std::fs::create_dir_all(&uploads).map_err(|_| crate::admin::internal())?;
    let now = now_seconds();
    let mut physical = uploads.join(format!("image-{now}.{extension}"));
    for suffix in 1..=10_000 {
        if !physical.exists() {
            break;
        }
        physical = uploads.join(format!("image-{now}-{suffix}.{extension}"));
    }
    if physical.exists() {
        return Err(crate::admin::internal());
    }
    std::fs::write(&physical, payload).map_err(|_| crate::admin::internal())?;
    let file_name = physical
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let size = payload.len() as i64;
    let result = blocking({
        let logical_name = logical_name.clone();
        let file_name = file_name.clone();
        let physical = physical.clone();
        move || -> Result<_, StoreError> {
            let connection = open_db(&path)?;
            let asset = store::create_loading_asset(
                &connection,
                &logical_name,
                &file_name,
                detected_type,
                size,
                &name,
                now,
            )
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&physical);
            })?;
            store::audit(
                &connection,
                &name,
                role.as_str(),
                "loading.asset.upload",
                &format!("loading:{logical_name}"),
                &json!({ "content_type": detected_type, "size_bytes": size }),
                now,
            )?;
            Ok(asset)
        }
    })
    .await;
    let asset = match result {
        Ok(asset) => asset.map_err(store_error)?,
        Err(failure) => {
            let _ = std::fs::remove_file(&physical);
            return Err(failure);
        }
    };
    Ok((StatusCode::CREATED, Json(loading_asset_json(&asset))).into_response())
}

async fn preview_loading_asset(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    query: Result<Query<SeasonLoadingQuery>, QueryRejection>,
) -> Result<Response, Response> {
    let logical_name = required_logical_name(query)?;
    let path = state.db_path.clone();
    let asset = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::loading_asset(&connection, &logical_name)
    })
    .await?
    .map_err(store_error)?;
    let root = assets_root(&state).join("loading").join("uploads");
    let file = root.join(&asset.file_name);
    if !is_within(&root, &file) {
        return Err(store_error(StoreError::PathEscape));
    }
    let bytes = std::fs::read(&file).map_err(|_| crate::admin::internal())?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&asset.content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    Ok((headers, bytes).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateLoadingAssetBody {
    enabled: bool,
}

async fn update_loading_asset(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<SeasonLoadingQuery>, QueryRejection>,
    body: Result<Json<UpdateLoadingAssetBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("loading assets"));
    }
    let logical_name = required_logical_name(query)?;
    let Json(body) = body.map_err(json_rejection)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let asset = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let asset = store::set_loading_asset_enabled(
            &connection,
            &logical_name,
            body.enabled,
            &name,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "loading.asset.update",
            &format!("loading:{logical_name}"),
            &json!({ "enabled": asset.enabled }),
            now_seconds(),
        )?;
        Ok(asset)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(loading_asset_json(&asset)))
}

async fn delete_loading_asset(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<SeasonLoadingQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("loading assets"));
    }
    let logical_name = required_logical_name(query)?;
    let path = state.db_path.clone();
    let root = assets_root(&state).join("loading").join("uploads");
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let asset = store::loading_asset(&connection, &logical_name)?;
        store::delete_loading_asset(&connection, &logical_name)?;
        let file = root.join(&asset.file_name);
        if file.exists() {
            if !is_within(&root, &file) {
                return Err(StoreError::PathEscape);
            }
            std::fs::remove_file(file).map_err(|_| StoreError::Io)?;
        }
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "loading.asset.delete",
            &format!("loading:{logical_name}"),
            &json!({}),
            now_seconds(),
        )
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn season_loading(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let path = state.db_path.clone();
    let current_path = current_json_path(&state);
    let current_path_for_read = current_path.clone();
    let (seasons, assets, config, current) = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        Ok((
            store::seasons(&connection)?,
            store::loading_assets(&connection)?,
            store::loading_config(&connection)?,
            read_current_json(&current_path_for_read),
        ))
    })
    .await?
    .map_err(store_error)?;
    let display_path = current_path.to_string_lossy().replace('\\', "/");
    Ok(Json(json!({
        "config": loading_config_json(&config),
        "seasons": seasons.iter().map(season_json).collect::<Vec<_>>(),
        "assets": assets.iter().map(loading_asset_json).collect::<Vec<_>>(),
        "current_json": current,
        "current_json_present": current_path.is_file(),
        "current_json_path": display_path,
        "sync_contract": "assets/private_server/loading/current.json",
        "client_note": CLIENT_LOADING_NOTE,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveSeasonLoadingBody {
    season_id: Option<i64>,
    image: Option<String>,
    enabled: bool,
}

async fn save_season_loading(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<SaveSeasonLoadingBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("season loading"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let image = match body
        .image
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(raw) => Some(clean_logical_name(raw).ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "invalid loading image logical name",
            )
        })?),
        None => None,
    };
    if body.enabled && body.season_id.is_none() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "enabled loading config needs a season",
        ));
    }
    if body.enabled && image.is_none() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "enabled loading config needs an image",
        ));
    }
    let path = state.db_path.clone();
    let current_path = current_json_path(&state);
    let current_path_for_write = current_path.clone();
    let world_path = state.world_path.clone();
    let world_path_display = world_path.to_string_lossy().replace('\\', "/");
    let command_path = crate::admin_live::live_dir(&state).join("admin-commands.jsonl");
    let name = actor.name.clone();
    let role = actor.role;
    let now = now_seconds();
    let (config, current, world, command_id) = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        if let Some(season_id) = body.season_id {
            let season =
                store::season(&connection, season_id).map_err(|failure| match failure {
                    StoreError::NotFound => StoreError::Invalid("season"),
                    other => other,
                })?;
            if !season.enabled {
                return Err(StoreError::Invalid("season is disabled"));
            }
        }
        let mut image_file = None;
        if let Some(logical_name) = image.as_deref() {
            let asset =
                store::loading_asset(&connection, logical_name).map_err(
                    |failure| match failure {
                        StoreError::NotFound => StoreError::Invalid("loading image"),
                        other => other,
                    },
                )?;
            if !asset.enabled {
                return Err(StoreError::Invalid("loading image is disabled"));
            }
            image_file = Some(asset.file_name);
        }
        let was_enabled = store::loading_config(&connection)?.enabled;
        let config = store::save_loading_config(
            &connection,
            body.season_id,
            image.as_deref(),
            body.enabled,
            &name,
            now,
        )?;
        // The uploaded file only exists under `loading/uploads/`; the client
        // wrapper copies it into the engine's writable res root. Packaged
        // logical names keep working with `image` alone.
        let mut current = json!({
            "enabled": config.enabled,
            "season_id": config.season_id.unwrap_or(0),
            "image": config.image,
            "updated_at": now,
            "updated_by": name,
        });
        if let Some(file_name) = image_file.as_deref() {
            current["image_file"] = json!(file_name);
        }
        write_current_json(&current_path_for_write, &current)?;

        // Persist the season into the live server's world file so a restart
        // keeps the same value, then ask the runtime to apply it in memory and
        // push 702/705 to connected scenes.
        let mut world = json!({"season_id": null, "path": world_path_display, "synced": false});
        let mut command_id = None;
        let selected_season = if config.enabled {
            config.season_id
        } else if was_enabled {
            Some(0)
        } else {
            None
        };
        if let Some(season_id) = selected_season {
            world = write_season_to_world(&world_path, season_id)?;
            let command = json!({
                "id": crate::admin_live::new_command_id(),
                "type": "season_set",
                "payload": {
                    "season_id": season_id,
                    "image": config.image,
                    "source": "admin/season-loading",
                },
                "created_at": now,
                "actor": name,
            });
            crate::admin_live::append_json_line(&command_path, &command)
                .map_err(|_| StoreError::Io)?;
            command_id = command["id"].as_str().map(str::to_owned);
        }
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "loading.config.update",
            "loading:current",
            &json!({
                "enabled": config.enabled,
                "season_id": config.season_id,
                "image": config.image,
                "image_file": image_file,
                "current_json": current_path_for_write.to_string_lossy(),
                "world_season_id": world["season_id"].clone(),
                "command_id": command_id,
            }),
            now,
        )?;
        Ok((config, current, world, command_id))
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "config": loading_config_json(&config),
        "current_json": current,
        "current_json_path": current_path.to_string_lossy().replace('\\', "/"),
        "world": world,
        "world_sync": {
            "queued": command_id.is_some(),
            "command_id": command_id,
            "note": "world.json 已写入赛季；运行中服务端通过 work/live/admin-commands.jsonl 同步 Game702/705",
        },
    })))
}

// ------------------------------------------------ season loading packs ----

fn packs_root(state: &AdminState) -> PathBuf {
    assets_root(state).join("loading").join("packs")
}

/// Pack ids are generated here, but the download route still validates them so
/// a hand-written URL cannot walk out of `loading/packs`.
fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        && !value.starts_with('.')
}

fn safe_relative_path(value: &str) -> Option<PathBuf> {
    if value.is_empty() || value.len() > 240 || value.starts_with('/') || value.contains('\\') {
        return None;
    }
    let mut path = PathBuf::new();
    for segment in value.split('/') {
        if !safe_segment(segment) {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

fn pack_json(id: &str, manifest: &Value, dir: &Path) -> Value {
    json!({
        "id": id,
        "version": manifest["version"].clone(),
        "season_id": manifest["season_id"].clone(),
        "image": manifest["image"].clone(),
        "image_file": manifest["image_file"].clone(),
        "files": manifest["files"].clone(),
        "created_at": manifest["created_at"].clone(),
        "path": dir.to_string_lossy().replace('\\', "/"),
        "manifest_url": format!("/api/admin/season-loading/packs/{id}/manifest-apk-assets.json"),
        "base_url": format!("/api/admin/season-loading/packs/{id}"),
    })
}

fn read_pack_manifest(dir: &Path) -> Option<Value> {
    let raw = std::fs::read(dir.join("manifest-apk-assets.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Build the data-pack slice for the current loading configuration: the exact
/// `current.json` plus the uploaded file it points at, a manifest in the same
/// format `tools/datapack_update.py` consumes, and a copy of the season ids so
/// the runtime world sync can be compared with the client file.
async fn export_loading_pack(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("season loading export"));
    }
    let source_current = current_json_path(&state);
    let uploads = assets_root(&state).join("loading").join("uploads");
    let packs = packs_root(&state);
    let world_path = state.world_path.clone();
    let db_path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let now = now_seconds();
    let pack = blocking(move || -> Result<Value, StoreError> {
        let raw = std::fs::read(&source_current).map_err(|_| StoreError::NotFound)?;
        let current: Value =
            serde_json::from_slice(&raw).map_err(|_| StoreError::Invalid("current.json"))?;
        let mut files: Vec<(String, Vec<u8>)> = vec![("loading/current.json".to_owned(), raw)];
        let image_file = current
            .get("image_file")
            .and_then(Value::as_str)
            .and_then(|value| safe_segment(value).then(|| value.to_owned()));
        if let Some(file_name) = image_file.as_deref() {
            let bytes = std::fs::read(uploads.join(file_name)).map_err(|_| StoreError::NotFound)?;
            files.push((format!("loading/uploads/{file_name}"), bytes));
        }
        let mut id = format!("loading-{now}");
        for suffix in 1..=1000 {
            if !packs.join(&id).exists() {
                break;
            }
            id = format!("loading-{now}-{suffix}");
        }
        let dir = packs.join(&id);
        std::fs::create_dir_all(&dir).map_err(|_| StoreError::Io)?;
        let mut entries = Vec::new();
        for (path, bytes) in &files {
            let target = dir.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|_| StoreError::Io)?;
            }
            std::fs::write(&target, bytes).map_err(|_| StoreError::Io)?;
            entries.push(json!({
                "path": path,
                "size": bytes.len(),
            }));
        }
        let world_season = std::fs::read(&world_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|world| world.get("season_id").and_then(Value::as_i64));
        let manifest = json!({
            "format": 1,
            "version": id,
            "target": "apk-assets",
            "restart_required": true,
            "notes": format!(
                "Astracraft loading/season {id}: season_id={} image={} image_file={}",
                current["season_id"],
                current["image"].as_str().unwrap_or("-"),
                image_file.as_deref().unwrap_or("-"),
            ),
            "created_at": now,
            "created_by": name,
            "season_id": current["season_id"].clone(),
            "image": current["image"].clone(),
            "image_file": image_file.clone(),
            "world_season_id": world_season,
            "files": entries,
        });
        std::fs::write(
            dir.join("manifest-apk-assets.json"),
            serde_json::to_vec_pretty(&manifest).map_err(|_| StoreError::Io)?,
        )
        .map_err(|_| StoreError::Io)?;
        let connection = open_db(&db_path)?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "loading.pack.export",
            &format!("loading:pack:{id}"),
            &json!({
                "season_id": manifest["season_id"].clone(),
                "image_file": manifest["image_file"].clone(),
                "files": manifest["files"].clone(),
            }),
            now,
        )?;
        Ok(pack_json(&id, &manifest, &dir))
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "pack": pack })))
}

async fn list_loading_packs(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let packs = packs_root(&state);
    let mut items = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&packs) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let dir = entry.path();
            let id = entry.file_name().to_string_lossy().into_owned();
            if let Some(manifest) = read_pack_manifest(&dir) {
                items.push(pack_json(&id, &manifest, &dir));
            }
        }
    }
    items.sort_by(|left, right| {
        right["created_at"]
            .as_i64()
            .cmp(&left["created_at"].as_i64())
    });
    Ok(Json(json!({ "packs": items })))
}

async fn loading_pack_file(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    UrlPath((id, relative)): UrlPath<(String, String)>,
) -> Result<Response, Response> {
    let Some(relative) = safe_relative_path(&relative) else {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid pack path",
        ));
    };
    if !safe_segment(&id) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid pack id",
        ));
    }
    let path = packs_root(&state).join(&id).join(&relative);
    let bytes = std::fs::read(&path).map_err(|_| {
        error(
            StatusCode::NOT_FOUND,
            "not_found",
            "loading pack file missing",
        )
    })?;
    let content_type = match relative
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    };
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        bytes,
    )
        .into_response())
}

// --------------------------------------------------------------- notices ----

async fn notices(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    let (offset, limit) = page(query)?;
    let (items, total) = blocking(move || {
        state.with_admin(|connection| store::list_notices(connection, offset, limit))
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": items.iter().map(notice_json).collect::<Vec<_>>(),
        "total": total,
        "kinds": store::NOTICE_KINDS,
    })))
}

async fn notice_detail(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    let id = parse_id(&raw_id)?;
    let notice = blocking(move || state.with_admin(|connection| store::notice(connection, id)))
        .await?
        .map_err(store_error)?;
    Ok(Json(notice_json(&notice)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateNoticeBody {
    title: String,
    #[serde(default)]
    body_markdown: String,
    kind: String,
    #[serde(default)]
    rewards: Value,
}

async fn create_notice(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateNoticeBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("notices"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let rewards = if body.rewards.is_null() {
        json!([])
    } else {
        body.rewards
    };
    let name = actor.name.clone();
    let role = actor.role;
    let notice = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let notice = store::create_notice(
                connection,
                &body.title,
                &body.body_markdown,
                &body.kind,
                &rewards,
                now_seconds(),
            )?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "notice.create",
                &format!("notice:{}", notice.id),
                &json!({ "kind": notice.kind, "title": notice.title }),
                now_seconds(),
            )?;
            Ok(notice)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(notice_json(&notice))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateNoticeBody {
    title: Option<String>,
    body_markdown: Option<String>,
    kind: Option<String>,
    rewards: Option<Value>,
}

async fn update_notice(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdateNoticeBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("notices"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let name = actor.name.clone();
    let role = actor.role;
    let notice = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let notice = store::update_notice(
                connection,
                id,
                body.title.as_deref(),
                body.body_markdown.as_deref(),
                body.kind.as_deref(),
                body.rewards.as_ref(),
                now_seconds(),
            )?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "notice.update",
                &format!("notice:{id}"),
                &json!({ "kind": notice.kind }),
                now_seconds(),
            )?;
            Ok(notice)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(notice_json(&notice)))
}

async fn delete_notice(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("notices"));
    }
    let id = parse_id(&raw_id)?;
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            store::delete_notice(connection, id, now_seconds())?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "notice.delete",
                &format!("notice:{id}"),
                &json!({}),
                now_seconds(),
            )
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn publish_notice(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("notices"));
    }
    let id = parse_id(&raw_id)?;
    let name = actor.name.clone();
    let role = actor.role;
    let notice = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let notice = store::publish_notice(connection, id, &name, now_seconds())?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "notice.publish",
                &format!("notice:{id}"),
                &json!({ "kind": notice.kind }),
                now_seconds(),
            )?;
            Ok(notice)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(notice_json(&notice)))
}

async fn notice_history(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    let id = parse_id(&raw_id)?;
    let items =
        blocking(move || state.with_admin(|connection| store::notice_history(connection, id)))
            .await?
            .map_err(store_error)?;
    Ok(Json(json!({ "items": items, "total": items.len() })))
}

// -------------------------------------------------------------- settings ----

fn default_settings() -> Map<String, Value> {
    let mut login = Map::new();
    login.insert("invite_code_required".to_owned(), json!(false));
    login.insert("verification_required".to_owned(), json!(false));
    let mut map = Map::new();
    map.insert("login".to_owned(), Value::Object(login));
    map.insert("general".to_owned(), json!({}));
    map.insert("moderation".to_owned(), json!({}));
    map.insert("features".to_owned(), json!({}));
    map
}

async fn read_settings(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let stored = blocking(move || state.with_admin(|connection| store::settings(connection)))
        .await?
        .map_err(store_error)?;
    let mut merged = default_settings();
    for (category, entries) in stored {
        let slot = merged
            .entry(category)
            .or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        if let Value::Object(target) = slot {
            for (key, value) in entries {
                target.insert(key, value);
            }
        }
    }
    Ok(Json(json!({
        "settings": Value::Object(merged),
        "categories": ["general", "login", "moderation", "features"],
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsBody {
    category: String,
    values: Map<String, Value>,
}

async fn put_settings(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<SettingsBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("settings"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    if body.values.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "empty settings",
        ));
    }
    let name = actor.name.clone();
    let role = actor.role;
    let category = body.category.clone();
    let values = body.values.clone();
    blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            store::put_settings(connection, &category, &values, &name, now_seconds())?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "settings.update",
                &format!("settings:{category}"),
                &json!({ "keys": values.keys().collect::<Vec<_>>() }),
                now_seconds(),
            )
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true, "category": body.category })))
}

// ------------------------------------------------------------ activities ----

fn validate_activity_catalog(
    config_path: &std::path::Path,
    value: &Value,
) -> Result<(), StoreError> {
    let rewards = crate::client_notice::validate_activity_rewards(value, None)
        .map_err(StoreError::Invalid)?;
    if rewards.items.is_empty() {
        return Ok(());
    }
    let config: Value =
        serde_json::from_slice(&std::fs::read(config_path).map_err(|_| StoreError::Io)?)
            .map_err(|_| StoreError::Io)?;
    let parent = config_path.parent().ok_or(StoreError::Io)?;
    let config =
        crate::runtime::ServerConfig::from_json(&config, parent).map_err(|_| StoreError::Io)?;
    let catalog = crate::catalog::Catalog::from_recovered_contract(
        &std::fs::read(config.catalog_path).map_err(|_| StoreError::Io)?,
    )
    .map_err(|_| StoreError::Io)?;
    crate::client_notice::validate_activity_rewards(value, Some(&catalog))
        .map_err(StoreError::Invalid)?;
    Ok(())
}

fn validate_shop_catalog(
    config_path: &Path,
    currency: &str,
    price: i64,
    payload: &Value,
) -> Result<(), StoreError> {
    if !(0..=i32::MAX as i64).contains(&price) || store::canonical_shop_currency(currency).is_none()
    {
        return Err(StoreError::Invalid("shop price or currency"));
    }
    let payload = store::normalize_shop_payload(payload)?;
    if payload.grant_currency.is_some() {
        return Ok(());
    }
    let config: Value =
        serde_json::from_slice(&std::fs::read(config_path).map_err(|_| StoreError::Io)?)
            .map_err(|_| StoreError::Io)?;
    let parent = config_path.parent().ok_or(StoreError::Io)?;
    let config =
        crate::runtime::ServerConfig::from_json(&config, parent).map_err(|_| StoreError::Io)?;
    let catalog = crate::catalog::Catalog::from_recovered_contract(
        &std::fs::read(config.catalog_path).map_err(|_| StoreError::Io)?,
    )
    .map_err(|_| StoreError::Io)?;
    if payload
        .type_ids
        .iter()
        .any(|type_id| !catalog.items().iter().any(|item| item.type_id == *type_id))
    {
        return Err(StoreError::Invalid("shop catalog item"));
    }
    Ok(())
}

async fn activities(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::activities(&connection)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": items.iter().map(activity_json).collect::<Vec<_>>(),
        "total": items.len(),
    })))
}

async fn activity_detail(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let activity = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::activity(&connection, id)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(activity_json(&activity)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateActivityBody {
    name: String,
    #[serde(default)]
    description: String,
    conditions: Value,
    #[serde(default)]
    rewards: Value,
    #[serde(default)]
    enabled: bool,
    starts_at: Option<i64>,
    ends_at: Option<i64>,
}

async fn create_activity(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateActivityBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("activities"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let rewards = if body.rewards.is_null() {
        json!([])
    } else {
        body.rewards
    };
    let path = state.db_path.clone();
    let config_path = state.config_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let activity = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        validate_activity_catalog(&config_path, &rewards)?;
        let activity = store::create_activity(
            &connection,
            &body.name,
            &body.description,
            &body.conditions,
            &rewards,
            body.enabled,
            body.starts_at,
            body.ends_at,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "activity.create",
            &format!("activity:{}", activity.id),
            &json!({ "name": activity.name, "enabled": activity.enabled }),
            now_seconds(),
        )?;
        Ok(activity)
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(activity_json(&activity))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateActivityBody {
    name: Option<String>,
    description: Option<String>,
    conditions: Option<Value>,
    rewards: Option<Value>,
    enabled: Option<bool>,
    /// `null` clears the time; an absent field keeps the stored value.
    #[serde(default, deserialize_with = "deserialize_some")]
    starts_at: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    ends_at: Option<Option<i64>>,
}

async fn update_activity(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdateActivityBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("activities"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let config_path = state.config_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let activity = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let current = store::activity(&connection, id)?;
        if body.rewards.is_some() || body.enabled.unwrap_or(current.enabled) {
            validate_activity_catalog(
                &config_path,
                body.rewards.as_ref().unwrap_or(&current.rewards),
            )?;
        }
        let activity = store::update_activity(
            &connection,
            id,
            body.name.as_deref(),
            body.description.as_deref(),
            body.conditions.as_ref(),
            body.rewards.as_ref(),
            body.enabled,
            body.starts_at,
            body.ends_at,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "activity.update",
            &format!("activity:{id}"),
            &json!({ "enabled": activity.enabled }),
            now_seconds(),
        )?;
        Ok(activity)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(activity_json(&activity)))
}

async fn delete_activity(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("activities"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::delete_activity(&connection, id)?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "activity.delete",
            &format!("activity:{id}"),
            &json!({}),
            now_seconds(),
        )
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ shop ----

async fn shop_items(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::shop_items(&connection)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": items.iter().map(shop_json).collect::<Vec<_>>(),
        "total": items.len(),
    })))
}

async fn shop_item_detail(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let item = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::shop_item(&connection, id)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(shop_json(&item)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateShopBody {
    name: String,
    #[serde(rename = "type")]
    item_type: String,
    price: i64,
    #[serde(default)]
    currency: Option<String>,
    stock: Option<i64>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    description: String,
    #[serde(default)]
    payload: Value,
}

async fn create_shop_item(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateShopBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("shop"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let payload = if body.payload.is_null() {
        json!({})
    } else {
        body.payload
    };
    let currency = body.currency.unwrap_or_else(|| "star_coins".to_owned());
    let path = state.db_path.clone();
    let config_path = state.config_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let item = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        validate_shop_catalog(&config_path, &currency, body.price, &payload)?;
        let item = store::create_shop_item(
            &connection,
            &body.name,
            &body.item_type,
            body.price,
            &currency,
            body.stock,
            body.enabled,
            &body.description,
            &payload,
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "shop.create",
            &format!("shop:{}", item.id),
            &json!({ "name": item.name, "type": item.item_type }),
            now_seconds(),
        )?;
        Ok(item)
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(shop_json(&item))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateShopBody {
    name: Option<String>,
    #[serde(rename = "type")]
    item_type: Option<String>,
    price: Option<i64>,
    currency: Option<String>,
    /// `null` clears the stock limit; an absent field keeps it.
    #[serde(default, deserialize_with = "deserialize_some")]
    stock: Option<Option<i64>>,
    enabled: Option<bool>,
    description: Option<String>,
    payload: Option<Value>,
}

fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

async fn update_shop_item(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdateShopBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("shop"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let config_path = state.config_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let item = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let current = store::shop_item(&connection, id)?;
        let needs_validation = body.payload.is_some()
            || body.currency.is_some()
            || body.price.is_some()
            || body.item_type.is_some()
            || body.enabled.unwrap_or(current.enabled);
        if needs_validation {
            validate_shop_catalog(
                &config_path,
                body.currency.as_deref().unwrap_or(&current.currency),
                body.price.unwrap_or(current.price),
                body.payload.as_ref().unwrap_or(&current.payload),
            )?;
        }
        let item = store::update_shop_item(
            &connection,
            id,
            body.name.as_deref(),
            body.item_type.as_deref(),
            body.price,
            body.currency.as_deref(),
            body.stock,
            body.enabled,
            body.description.as_deref(),
            body.payload.as_ref(),
            now_seconds(),
        )?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "shop.update",
            &format!("shop:{id}"),
            &json!({ "enabled": item.enabled, "price": item.price }),
            now_seconds(),
        )?;
        Ok(item)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(shop_json(&item)))
}

async fn delete_shop_item(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("shop"));
    }
    let id = parse_id(&raw_id)?;
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::delete_shop_item(&connection, id)?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "shop.delete",
            &format!("shop:{id}"),
            &json!({}),
            now_seconds(),
        )
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true })))
}

// --------------------------------------------------------------- plugins ----

async fn plugins(
    State(state): State<Arc<AdminState>>,
    Extension(_actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    let path = state.db_path.clone();
    let items = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        store::plugins(&connection)
    })
    .await?
    .map_err(store_error)?;
    let listed: Vec<Value> = items
        .iter()
        .map(|plugin| {
            let mut value = plugin_json(plugin);
            value["runtime_state"] = crate::plugin_runtime::status_for(&state, &plugin.plugin_id);
            value
        })
        .collect();
    Ok(Json(json!({
        "items": listed,
        "total": items.len(),
        "root": state.plugins_root.to_string_lossy(),
        "executes_code": true,
        "runtime": "process",
    })))
}

/// True when `candidate` resolves inside `root` and is not `root` itself.
pub(crate) fn is_within(root: &Path, candidate: &Path) -> bool {
    let (Ok(root), Ok(candidate)) = (
        std::fs::canonicalize(root),
        std::fs::canonicalize(candidate),
    ) else {
        return false;
    };
    candidate != root && candidate.starts_with(&root)
}

#[derive(Deserialize)]
struct Manifest {
    id: String,
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    permissions: Value,
    entry: Option<String>,
}

fn read_manifest(root: &Path, dir: &Path, now: i64) -> Result<store::Plugin, StoreError> {
    if !is_within(root, dir) {
        return Err(StoreError::PathEscape);
    }
    let raw = std::fs::read(dir.join("manifest.json")).map_err(|_| StoreError::Io)?;
    let manifest: Manifest =
        serde_json::from_slice(&raw).map_err(|_| StoreError::Invalid("plugin manifest"))?;
    if manifest.id.trim().is_empty() || manifest.id.len() > 128 {
        return Err(StoreError::Invalid("plugin id"));
    }
    let permissions = if manifest.permissions.is_null() {
        json!([])
    } else {
        manifest.permissions
    };
    if !permissions.is_array() {
        return Err(StoreError::Invalid("plugin permissions"));
    }
    Ok(store::Plugin {
        plugin_id: manifest.id,
        name: manifest.name.unwrap_or_else(|| "unknown".to_owned()),
        version: manifest.version.unwrap_or_else(|| "0.0.0".to_owned()),
        permissions,
        entry: manifest.entry,
        directory: dir.file_name().unwrap_or_default().to_string_lossy().into(),
        enabled: false,
        discovered_at: now,
        updated_at: now,
    })
}

/// Rescan `plugins/*/manifest.json`. Enabled state is preserved; manifests
/// are only read, never executed.
async fn scan_plugins(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    let root = state.plugins_root.clone();
    let path = state.db_path.clone();
    let name = actor.name.clone();
    let role = actor.role;
    let found = blocking(move || -> Result<Vec<store::Plugin>, StoreError> {
        let now = now_seconds();
        std::fs::create_dir_all(&root).map_err(|_| StoreError::Io)?;
        let connection = open_db(&path)?;
        let existing: Vec<store::Plugin> = store::plugins(&connection)?;
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&root).map_err(|_| StoreError::Io)? {
            let entry = entry.map_err(|_| StoreError::Io)?;
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let Ok(mut plugin) = read_manifest(&root, &entry.path(), now) else {
                continue;
            };
            if let Some(previous) = existing
                .iter()
                .find(|item| item.plugin_id == plugin.plugin_id)
            {
                plugin.enabled = previous.enabled;
                plugin.discovered_at = previous.discovered_at;
            }
            store::upsert_plugin(&connection, &plugin)?;
            found.push(plugin);
        }
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "plugins.scan",
            "plugins",
            &json!({ "found": found.len() }),
            now,
        )?;
        Ok(found)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": found.iter().map(plugin_json).collect::<Vec<_>>(),
        "total": found.len(),
    })))
}

async fn enable_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    crate::plugin_runtime::set_enabled(&state, &actor, &plugin_id, true).await
}

async fn disable_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    crate::plugin_runtime::set_enabled(&state, &actor, &plugin_id, false).await
}

async fn remove_plugin(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(plugin_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_manage_content() {
        return Err(forbidden("plugins"));
    }
    let path = state.db_path.clone();
    let root: PathBuf = state.plugins_root.clone();
    let name = actor.name.clone();
    let role = actor.role;
    // Stop the child process before its code disappears from disk.
    crate::plugin_runtime::stop_registered(&state, &plugin_id);
    let removed = blocking(move || -> Result<_, StoreError> {
        let connection = open_db(&path)?;
        let plugin = store::plugin(&connection, &plugin_id)?;
        let directory = root.join(&plugin.directory);
        if directory.exists() {
            if !is_within(&root, &directory) {
                return Err(StoreError::PathEscape);
            }
            std::fs::remove_dir_all(&directory).map_err(|_| StoreError::Io)?;
        }
        store::delete_plugin(&connection, &plugin_id)?;
        store::audit(
            &connection,
            &name,
            role.as_str(),
            "plugin.delete",
            &format!("plugin:{plugin_id}"),
            &json!({ "directory": plugin.directory }),
            now_seconds(),
        )?;
        Ok(plugin.directory)
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({ "ok": true, "directory": removed })))
}


