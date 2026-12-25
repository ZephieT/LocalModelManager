//! How requests and the built-in UI change how long a model stays loaded: the
//! `keep_alive` and `ttl` fields, Ollama requests without a prompt, and pins.
//! The rules themselves are in `manager::residency`.

use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{err, request_error, rfc3339, Shared};
use crate::manager::residency::{Caller, Keep, NotYours};
use crate::manager::{now, Instance, Manager, ModelPinned, RequestLease};
use crate::{config, sharing};

/// Seconds a client should wait before it asks again for a model that couldn't be switched to.
const RETRY_AFTER: HeaderValue = HeaderValue::from_static("5");

/// Longest settings the app accepts: 30 days idle, five minutes of waiting.
const MAX_IDLE_MINUTES: u64 = 30 * 24 * 60;
const MAX_SWITCH_WAIT_SECS: u64 = 300;

/// The fields a request uses to say how long the model should stay, taken out of its
/// body: `keep_alive` (Ollama) and `ttl` (LM Studio). Values that make no sense are ignored.
pub(super) struct KeepFields(Map<String, Value>);

impl KeepFields {
    pub(super) fn take(body: &mut Value) -> Self {
        let mut taken = Map::new();
        if let Some(fields) = body.as_object_mut() {
            for name in ["keep_alive", "ttl"] {
                if let Some(v) = fields.remove(name) {
                    taken.insert(name.into(), v);
                }
            }
        }
        Self(taken)
    }

    pub(super) fn keep(&self) -> Option<Keep> {
        ["keep_alive", "ttl"].iter().find_map(|name| Keep::parse(self.0.get(*name)?))
    }

    /// Applies them to a model this app runs. Another server gets them back, since
    /// it decides about its own models.
    pub(super) fn apply(self, mgr: &Manager, lease: &RequestLease, remote: bool, body: &mut Value) {
        if !lease.managed {
            if let Some(fields) = body.as_object_mut() {
                fields.extend(self.0);
            }
        } else if let Ok(caller) = caller(remote) {
            mgr.keep_for(lease, &caller, self.keep());
        }
    }
}

fn caller(remote: bool) -> anyhow::Result<Caller> {
    Ok(if remote { Caller::Remote(sharing::caller()?) } else { Caller::Local })
}

/// 409 for a switch that would interrupt an answer. The client may ask again.
pub(super) fn busy() -> Response {
    let body = json!({"error": {"type": "model_busy", "message": "model is serving another request"}});
    (StatusCode::CONFLICT, [(header::RETRY_AFTER, RETRY_AFTER)], Json(body)).into_response()
}

/// 409 for a switch that a pinned model prevents. Asking again doesn't help, which
/// the OpenAI and Anthropic SDKs read from `x-should-retry`. A shared device isn't
/// told which model it is.
pub(super) fn pinned(e: &ModelPinned, remote: bool) -> Response {
    let mut error = json!({"type": "model_pinned", "code": "model_pinned"});
    if remote {
        error["message"] = json!("another model is pinned on this computer and stays loaded");
    } else {
        error["message"] = json!(e.to_string());
        error["details"] = json!(e);
    }
    (StatusCode::CONFLICT, [("x-should-retry", "false")], Json(json!({"error": error}))).into_response()
}

/// Ollama clients send a request without a prompt to load a model ahead of time,
/// or with `keep_alive: 0` to unload it.
pub(super) fn without_prompt(body: &Value, generate: bool) -> bool {
    let empty = |v: &Value| v.is_null() || v.as_str() == Some("") || v.as_array().is_some_and(Vec::is_empty);
    if generate {
        empty(&body["prompt"]) && empty(&body["images"])
    } else {
        empty(&body["messages"])
    }
}

/// Answers such a request. Loading follows the same rules as for any other request.
pub(super) async fn load_or_unload(mgr: &Shared, remote: bool, model: &str, fields: KeepFields, generate: bool) -> Response {
    let unload = fields.keep() == Some(Keep::Secs(0));
    let result = if unload {
        match caller(remote) {
            Ok(caller) => mgr.release(model, &caller).await,
            Err(e) => Err(e),
        }
    } else {
        mgr.instance_for(model, remote).await.map(|lease| fields.apply(mgr, &lease, remote, &mut Value::Null))
    };
    if let Err(e) = result {
        if e.is::<NotYours>() {
            return err(StatusCode::FORBIDDEN, e.to_string());
        }
        return request_error(e, remote);
    }
    let mut out = json!({
        "model": model, "created_at": rfc3339(now()), "done": true, "done_reason": if unload { "unload" } else { "load" },
    });
    if generate {
        out["response"] = json!("");
    } else {
        out["message"] = json!({"role": "assistant", "content": ""});
    }
    Json(out).into_response()
}

/// `expires_at` in `/api/ps`. Ollama gives a date far ahead for a model that stays.
pub(super) async fn expires_at(mgr: &Manager, inst: &Instance) -> String {
    const YEARS_100: u64 = 100 * 365 * 24 * 3600;
    let at = match mgr.residency_view(inst).await {
        // In use: the idle time starts again once it has answered.
        Some(view) => view.unload_at.or(view.idle_limit.map(|l| now().saturating_add(l.secs))),
        None => None,
    };
    let last = now() + YEARS_100;
    rfc3339(at.unwrap_or(last).min(last))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PinBody {
    pinned: bool,
}

/// PUT /lmm/models/{id}/pin
pub(super) async fn pin_put(State(mgr): State<Shared>, Path(id): Path<String>, Json(b): Json<PinBody>) -> Response {
    match mgr.set_pinned(&id, b.pinned).await {
        Ok(()) => Json(json!({"id": mgr.resolve_id(&id).await, "pinned": b.pinned})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, e.to_string()),
    }
}

/// `residency` in PUT /lmm/settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Patch {
    idle_unload_minutes: Option<u64>,
    switch_wait_secs: Option<u64>,
}

impl Patch {
    pub(super) fn apply(&self, settings: &mut config::AppSettings) -> Result<(), &'static str> {
        if self.idle_unload_minutes.is_some_and(|n| n > MAX_IDLE_MINUTES) {
            return Err("idle_unload_minutes must be at most 43200 (30 days); 0 turns it off");
        }
        if self.switch_wait_secs.is_some_and(|n| n > MAX_SWITCH_WAIT_SECS) {
            return Err("switch_wait_secs must be at most 300; 0 refuses at once");
        }
        settings.residency.idle_unload_minutes = self.idle_unload_minutes.or(settings.residency.idle_unload_minutes);
        settings.residency.switch_wait_secs = self.switch_wait_secs.or(settings.residency.switch_wait_secs);
        Ok(())
    }
}
