//! HTTP routes of speed tests, tuning, their jobs and history.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::{history, BenchRequest, TuneRequest};
use crate::jobs::CancelError;
use crate::manager::{Job, Manager};

type Shared = Arc<Manager>;

pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .route("/lmm/models/{id}/bench", post(bench))
        .route("/lmm/models/{id}/autotune", post(autotune))
        .route("/lmm/models/{id}/tune-history", get(tune_history))
        .route("/lmm/jobs", get(jobs))
        .route("/lmm/jobs/{id}", get(job))
        .route("/lmm/jobs/{id}/cancel", post(cancel))
}

fn error(status: StatusCode, code: &str, message: impl Into<String>, details: Value) -> Response {
    let mut e = json!({"message": message.into(), "type": "lmm_error", "code": code});
    if !details.is_null() {
        e["details"] = details;
    }
    (status, Json(json!({ "error": e }))).into_response()
}

/// The request body, where nothing at all means the defaults.
fn body<T: DeserializeOwned>(bytes: &Bytes) -> Result<T, Box<Response>> {
    let bytes: &[u8] = if bytes.trim_ascii().is_empty() { b"{}" } else { bytes };
    serde_json::from_slice(bytes).map_err(|e| Box::new(error(StatusCode::BAD_REQUEST, "invalid_request", e.to_string(), Value::Null)))
}

fn started(job: Result<String, Box<Job>>) -> Response {
    match job {
        Ok(id) => Json(json!({"job": id})).into_response(),
        Err(running) => error(
            StatusCode::CONFLICT,
            "tune_busy",
            format!("a speed test or tuning of {} is already running", running.model_id),
            json!({"job": running.id, "kind": running.kind, "model_id": running.model_id}),
        ),
    }
}

/// Speed tests and tuning measure generated text, and an embedding model writes none.
async fn refuse_embedding(mgr: &Manager, id: &str) -> Option<Response> {
    let entry = mgr.entry(&mgr.resolve_id(id).await).await?;
    entry.gguf.filter(|g| g.is_embedding())?;
    Some(error(
        StatusCode::CONFLICT,
        "embedding_model",
        format!("{id} is an embedding model; it generates no text to measure"),
        Value::Null,
    ))
}

async fn bench(State(mgr): State<Shared>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let req: BenchRequest = match body(&bytes) {
        Ok(r) => r,
        Err(e) => return *e,
    };
    if let Some(refused) = refuse_embedding(&mgr, &id).await {
        return refused;
    }
    let model = id.clone();
    started(mgr.start_measuring("bench", &id, move |m, job, cancel| super::bench_loaded(m, job, model, req, cancel)).await)
}

async fn autotune(State(mgr): State<Shared>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let req: TuneRequest = match body(&bytes) {
        Ok(r) => r,
        Err(e) => return *e,
    };
    if let Some(refused) = refuse_embedding(&mgr, &id).await {
        return refused;
    }
    let model = id.clone();
    started(mgr.start_measuring("autotune", &id, move |m, job, cancel| super::autotune(m, job, model, req, cancel)).await)
}

async fn tune_history(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    let mut ids = vec![mgr.resolve_id(&id).await];
    ids.extend(mgr.aliases_of(&ids[0]));
    let dir = mgr.config_dir.clone();
    let records = tokio::task::spawn_blocking(move || history::list(&dir, &ids)).await.unwrap_or_default();
    Json(json!({"records": records})).into_response()
}

async fn jobs(State(mgr): State<Shared>) -> Response {
    let jobs = mgr.jobs.read().await;
    let mut list: Vec<&Job> = jobs.values().collect();
    // Ids are "job" and a growing number.
    list.sort_by_key(|j| std::cmp::Reverse((j.id.len(), j.id.clone())));
    let rows: Vec<Value> = list
        .into_iter()
        .map(|j| json!({"id": j.id, "kind": j.kind, "model_id": j.model_id, "status": j.status, "started_at": j.started_at}))
        .collect();
    Json(json!({"jobs": rows})).into_response()
}

async fn job(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    match mgr.jobs.read().await.get(&id) {
        Some(j) => Json(j).into_response(),
        None => error(StatusCode::NOT_FOUND, "unknown_job", "unknown job", Value::Null),
    }
}

async fn cancel(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    match mgr.cancel_job(&id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(CancelError::Unknown) => error(StatusCode::NOT_FOUND, "unknown_job", "unknown job", Value::Null),
        Err(CancelError::NotRunning) => error(StatusCode::CONFLICT, "job_not_running", "the job has already ended", Value::Null),
        Err(CancelError::Unsupported) => {
            error(StatusCode::CONFLICT, "job_not_cancellable", "this kind of job can't be cancelled", Value::Null)
        }
    }
}
