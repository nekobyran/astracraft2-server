//! Report administration on the server's existing database connection.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{AdminState, error, json_rejection, now_seconds};
use crate::admin_api::{blocking, forbidden, parse_id, penalty_json, store_error};
use crate::admin_auth::Actor;
use crate::admin_store::{self as store, StoreError};

pub(super) fn router() -> Router<Arc<AdminState>> {
    Router::new()
        .route("/reports", get(reports).post(create_report))
        .route("/reports/{id}", get(report_detail).patch(update_report))
        .route("/reports/{id}/penalty", post(report_penalty))
}

fn report_json(report: &store::Report) -> Value {
    json!({
        "id": report.id,
        "player_id": report.player_id.to_string(),
        "player_name": report.player_name,
        "reporter_player_id": report.reporter_player_id.map(|id| id.to_string()),
        "category": report.category,
        "content": report.content,
        "evidence": report.evidence,
        "status": report.status,
        "resolution": report.resolution,
        "handled_by": report.handled_by,
        "created_at": report.created_at,
        "updated_at": report.updated_at,
        "total_for_player": report.total_for_player,
    })
}

#[derive(Deserialize)]
struct StatusQuery {
    status: Option<String>,
    offset: Option<u32>,
    limit: Option<u32>,
}

async fn reports(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    query: Result<Query<StatusQuery>, QueryRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("reports"));
    }
    let Query(query) =
        query.map_err(|_| error(StatusCode::BAD_REQUEST, "bad_request", "invalid query"))?;
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    if limit == 0 || limit > crate::admin_api::MAX_PAGE {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "limit must be 1..=200",
        ));
    }
    let status = query.status;
    let (items, total) = blocking(move || {
        state.with_admin(|connection| {
            store::list_reports(connection, status.as_deref(), offset, limit)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "items": items.iter().map(report_json).collect::<Vec<_>>(),
        "total": total,
        "statuses": store::REPORT_STATUSES,
    })))
}

async fn report_detail(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("reports"));
    }
    let id = parse_id(&raw_id)?;
    let report = blocking(move || state.with_admin(|connection| store::report(connection, id)))
        .await?
        .map_err(store_error)?;
    Ok(Json(report_json(&report)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateReportBody {
    player_id: String,
    category: String,
    content: String,
    evidence: Option<Value>,
    reporter_player_id: Option<String>,
}

async fn create_report(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    body: Result<Json<CreateReportBody>, JsonRejection>,
) -> Result<Response, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("reports"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let player_id = parse_id(&body.player_id)?;
    let reporter = match body.reporter_player_id.as_deref() {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let name = actor.name;
    let role = actor.role;
    let report = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let report = store::create_report(
                connection,
                player_id,
                reporter,
                &body.category,
                &body.content,
                body.evidence.as_ref().unwrap_or(&Value::Null),
                now_seconds(),
            )?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "report.create",
                &format!("report:{}", report.id),
                &json!({ "player_id": player_id, "category": report.category }),
                now_seconds(),
            )?;
            Ok(report)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(report_json(&report))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateReportBody {
    status: String,
    resolution: Option<String>,
}

async fn update_report(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<UpdateReportBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("reports"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let name = actor.name;
    let role = actor.role;
    let report = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let report = store::set_report_status(
                connection,
                id,
                &body.status,
                body.resolution.as_deref(),
                &name,
                now_seconds(),
            )?;
            store::audit(
                connection,
                &name,
                role.as_str(),
                "report.status",
                &format!("report:{id}"),
                &json!({ "status": report.status }),
                now_seconds(),
            )?;
            Ok(report)
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(report_json(&report)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportPenaltyBody {
    kind: String,
    scope: String,
    target_value: Option<String>,
    reason: Option<String>,
    duration_seconds: Option<i64>,
}

/// Commit the penalty, report transition and audit record together.
async fn report_penalty(
    State(state): State<Arc<AdminState>>,
    Extension(actor): Extension<Actor>,
    UrlPath(raw_id): UrlPath<String>,
    body: Result<Json<ReportPenaltyBody>, JsonRejection>,
) -> Result<Json<Value>, Response> {
    if !actor.role.can_moderate_players() {
        return Err(forbidden("reports"));
    }
    let Json(body) = body.map_err(json_rejection)?;
    let id = parse_id(&raw_id)?;
    let now = now_seconds();
    let expires_at = match body.duration_seconds {
        Some(seconds) if seconds <= 0 => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "duration_seconds must be positive or omitted",
            ));
        }
        Some(seconds) => Some(now + seconds),
        None => None,
    };
    let name = actor.name;
    let role = actor.role;
    let (penalty, report) = blocking(move || {
        state.with_admin(|connection| -> Result<_, StoreError> {
            let transaction = connection.transaction()?;
            let report = store::report(&transaction, id)?;
            let target_value = body.target_value.clone().or_else(|| {
                (body.kind == "ban" && body.scope == "account")
                    .then(|| report.player_id.to_string())
            });
            let penalty = store::create_penalty(
                &transaction,
                Some(report.player_id),
                &body.kind,
                &body.scope,
                target_value.as_deref(),
                body.reason.as_deref().unwrap_or(&report.content),
                &name,
                now,
                expires_at,
            )?;
            let resolution = format!("处罚 {}/{}", penalty.kind, penalty.scope);
            let report = store::set_report_status(
                &transaction,
                id,
                "resolved",
                Some(&resolution),
                &name,
                now,
            )?;
            store::audit(
                &transaction,
                &name,
                role.as_str(),
                "report.penalty",
                &format!("report:{id}"),
                &json!({ "penalty_id": penalty.id, "kind": penalty.kind, "scope": penalty.scope }),
                now,
            )?;
            transaction.commit()?;
            Ok((penalty, report))
        })
    })
    .await?
    .map_err(store_error)?;
    Ok(Json(json!({
        "penalty": penalty_json(&penalty, now),
        "report": report_json(&report),
    })))
}


