//! HTTP server: the client gateway (OpenAI, Anthropic and Ollama styles), the
//! management API under /lmm, and the built-in web UI.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::DefaultBodyLimit;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::clients::{self, Action, Client, ClientModel};
use crate::config::{LoadParams, ModelProfile};
use crate::engine;
use crate::events::{Draft, Replay};
use crate::manager::{InstanceState, LoadOptions, Manager, ModelBusy, ModelPinned, ModelUnavailable, NotEnoughMemory, RequestLease};
use crate::network::Network;
use crate::tune;
use crate::{config, monitor, pairing, sharing};

mod embed;
mod residency;

type Shared = Arc<Manager>;

/// Inference bodies carry whole conversations and base64 images. axum's 2 MiB
/// default rejects a single phone photo, so match OpenAI's 50 MB request cap.
const GATEWAY_BODY_LIMIT: usize = 64 * 1024 * 1024;

fn variant_routes(remote: bool) -> Router<Shared> {
    Router::new()
        .route("/model/info", get(move |s| variant_catalog(s, remote, false)))
        .route("/models", get(move |s| variant_catalog(s, remote, true)))
        .route("/models/{id}", get(move |s, id| model_detail(s, id, remote, true)))
        .route("/chat/completions", post(move |s, h, b| variant_chat(s, remote, h, b)))
}

fn gateway(remote: bool) -> Router<Shared> {
    Router::new()
        .route("/v1/models", get(move |s| openai_models(s, remote)))
        .route("/v1/models/{id}", get(move |s, id| model_detail(s, id, remote, false)))
        .route("/v1/model/info", get(move |s| model_info(s, remote)))
        .route(
            "/v1/chat/completions",
            post(move |s: State<Shared>, h: HeaderMap, b: Bytes| forward(s, remote, h, b, "/chat/completions", true)),
        )
        .route("/v1/completions", post(move |s: State<Shared>, h: HeaderMap, b: Bytes| forward(s, remote, h, b, "/completions", true)))
        .route("/v1/responses", post(move |s: State<Shared>, h: HeaderMap, b: Bytes| forward(s, remote, h, b, "/responses", false)))
        .route("/v1/embeddings", post(move |s: State<Shared>, h: HeaderMap, b: Bytes| forward(s, remote, h, b, "/embeddings", false)))
        .route("/v1/messages", post(move |s: State<Shared>, h: HeaderMap, b: Bytes| forward(s, remote, h, b, "/messages", true)))
        .route(
            "/v1/messages/count_tokens",
            post(move |s: State<Shared>, h: HeaderMap, b: Bytes| forward(s, remote, h, b, "/messages/count_tokens", false)),
        )
        // Effort-suffixed model IDs (`model:high`, `model:off`) for clients that only have a model picker.
        .nest("/variants/v1", variant_routes(remote))
        // Ollama-style endpoints, for tools that only speak Ollama.
        .route("/api/version", get(|| async { Json(json!({"version": "0.12.0"})) }))
        .route("/api/tags", get(move |s| ollama_tags(s, remote)))
        .route("/api/ps", get(move |s| ollama_ps(s, remote)))
        .route("/api/show", post(move |s, b: Bytes| async move { ollama_error(ollama_show(s, remote, b).await).await }))
        .route(
            "/api/chat",
            post(move |s: State<Shared>, b: Bytes| async move { ollama_error(ollama_chat(s, remote, b, false).await).await }),
        )
        .route(
            "/api/generate",
            post(move |s: State<Shared>, b: Bytes| async move { ollama_error(ollama_chat(s, remote, b, true).await).await }),
        )
        .route(
            "/api/embed",
            post(move |s: State<Shared>, b: Bytes| async move { ollama_error(embed::ollama_embed(s, remote, b, false).await).await }),
        )
        .route(
            "/api/embeddings",
            post(move |s: State<Shared>, b: Bytes| async move { ollama_error(embed::ollama_embed(s, remote, b, true).await).await }),
        )
        .layer(DefaultBodyLimit::max(GATEWAY_BODY_LIMIT))
}

/// The address a shared listener is bound to, and the network it belongs to.
#[derive(Clone, Copy)]
pub(crate) struct Door {
    pub address: std::net::IpAddr,
    pub network: Network,
}

pub(crate) fn lan_router(mgr: Shared, door: Door) -> Router {
    gateway(true)
        .nest("/opencode/v1", variant_routes(true))
        // OpenCode uses the configured baseURL verbatim for chat, even though
        // its LiteLLM discovery adds /v1 to the same URL.
        .route("/opencode/chat/completions", post(move |s, h, b| variant_chat(s, true, h, b)))
        .layer(DefaultBodyLimit::max(GATEWAY_BODY_LIMIT))
        .route_layer(middleware::from_fn_with_state(mgr.clone(), crate::drain::gate))
        .route_layer(middleware::from_fn_with_state((mgr.clone(), door), lan_guard))
        // The only route without a key: a pairing code gets one.
        .merge(
            Router::new()
                .route("/pair", post(pair))
                .layer(DefaultBodyLimit::max(1024))
                .route_layer(middleware::from_fn_with_state((mgr.clone(), door), pair_guard)),
        )
        .with_state(mgr)
}

pub fn router(mgr: Shared) -> Router {
    let manage = Router::new()
        .route("/lmm/status", get(status))
        .route("/lmm/events", get(events))
        .route("/lmm/events/recent", get(events_recent))
        .route("/lmm/updates/check", post(check_updates))
        .route("/lmm/sharing", get(sharing_get).put(sharing_put))
        .route("/lmm/sharing/devices", post(|s, Json(edit)| device_edit(s, None, Some(edit))))
        .route(
            "/lmm/sharing/devices/{id}",
            put(|s, Path(id), Json(edit)| device_edit(s, Some(id), Some(edit))).delete(|s, Path(id)| device_edit(s, Some(id), None)),
        )
        .route("/lmm/sharing/pairing", get(pairing_get).post(pairing_start).delete(pairing_cancel))
        .route("/lmm/sharing/recent", get(|State(mgr): State<Shared>| async move { Json(mgr.sharing.lock().await.visits()) }))
        .route("/lmm/sharing/key/reveal", post(|s| sharing_key(s, false)))
        .route("/lmm/sharing/key/rotate", post(|s| sharing_key(s, true)))
        .route("/lmm/config/recover", post(config_recover))
        .route("/lmm/config/open", post(config_open))
        .route("/lmm/memory", get(system_memory))
        .route("/lmm/rescan", post(rescan))
        .route("/lmm/model-dirs", get(model_dirs).post(edit_model_dir))
        .route("/lmm/settings", put(settings_put))
        .route("/lmm/clients/opencode/export-plugin", post(export_plugin))
        .route("/lmm/clients/opencode/open", post(opencode_open))
        .route("/lmm/clients/open-webui/database", put(webui_database))
        .route("/lmm/clients/cindy/database", put(cindy_database))
        .route("/lmm/clients/cindy/remove", post(|s, b| cindy_entry(s, clients::CindyEntry::Remove, b)))
        .route("/lmm/clients/cindy/restore", post(|s, b| cindy_entry(s, clients::CindyEntry::Restore, b)))
        .route("/lmm/clients/{client}", get(client_get).put(client_put))
        .route("/lmm/engines", get(engines_list).post(engine_install))
        .route("/lmm/engines/check-updates", post(engines_check_updates))
        .route("/lmm/engines/validate", post(engine_validate))
        .route("/lmm/engines/presets", get(engine_presets))
        .route("/lmm/engines/compose", post(engine_compose))
        .route("/lmm/engines/test", post(engine_test))
        .route("/lmm/engines/{id}", axum::routing::delete(engine_delete))
        .route("/lmm/engines/{id}/manifest", get(engine_manifest))
        .route("/lmm/engines/{id}/path", put(builtin_path))
        .route("/lmm/remotes", get(remotes_list).post(remote_add))
        .route("/lmm/remotes/test", post(remote_test))
        .route("/lmm/remotes/pair", post(remote_pair))
        .route("/lmm/remotes/{name}", axum::routing::delete(remote_delete))
        .route("/lmm/models", get(models_list))
        .route("/lmm/models/{id}", get(model_get))
        .route("/lmm/models/{id}/load", post(model_load))
        .route("/lmm/models/{id}/test", post(test_chat))
        .route("/lmm/models/{id}/unload", post(model_unload))
        .route("/lmm/models/{id}/pin", put(residency::pin_put))
        .route("/lmm/models/{id}/logs", get(model_logs))
        .route("/lmm/models/{id}/monitor", get(model_monitor))
        .route("/lmm/models/{id}/profile", get(profile_get).put(profile_put))
        .route("/lmm/models/{id}/preview", post(model_preview))
        .route("/lmm/models/{id}/import", post(model_import))
        .route("/lmm/models/{id}/script", axum::routing::delete(model_forget_script))
        .route("/lmm/strays", get(strays_list))
        .route("/lmm/strays/{pid}/stop", post(stray_stop));

    let ui = Router::new()
        .route("/", get(|| async { static_file("text/html; charset=utf-8", include_str!("../../../ui/index.html")) }))
        .route("/js/{name}", get(ui_script))
        .route("/style.css", get(|| async { static_file("text/css; charset=utf-8", include_str!("../../../ui/style.css")) }))
        .route(
            "/logo.png",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "max-age=3600")],
                    &include_bytes!("../../../ui/logo.png")[..],
                )
                    .into_response()
            }),
        );

    gateway(false)
        .merge(manage)
        .merge(tune::api::routes())
        .merge(crate::requests::routes())
        .merge(crate::library::routes())
        .merge(ui)
        .layer(middleware::from_fn_with_state(mgr.clone(), crate::drain::gate))
        .layer(middleware::from_fn_with_state(mgr.clone(), guard))
        .with_state(mgr)
}

/// The page's scripts, in the order `ui/index.html` loads them.
const UI_SCRIPTS: &[(&str, &str)] = &[
    ("core.js", include_str!("../../../ui/js/core.js")),
    ("motion.js", include_str!("../../../ui/js/motion.js")),
    ("events.js", include_str!("../../../ui/js/events.js")),
    ("models.js", include_str!("../../../ui/js/models.js")),
    ("residency.js", include_str!("../../../ui/js/residency.js")),
    ("workbench.js", include_str!("../../../ui/js/workbench.js")),
    ("runbar.js", include_str!("../../../ui/js/runbar.js")),
    ("folders.js", include_str!("../../../ui/js/folders.js")),
    ("library.js", include_str!("../../../ui/js/library.js")),
    ("drawer.js", include_str!("../../../ui/js/drawer.js")),
    ("tune.js", include_str!("../../../ui/js/tune.js")),
    ("monitor.js", include_str!("../../../ui/js/monitor.js")),
    ("usage.js", include_str!("../../../ui/js/usage.js")),
    ("connect.js", include_str!("../../../ui/js/connect.js")),
    ("engines.js", include_str!("../../../ui/js/engines.js")),
    ("system.js", include_str!("../../../ui/js/system.js")),
    ("desktop.js", include_str!("../../../ui/js/desktop.js")),
    ("update.js", include_str!("../../../ui/js/update.js")),
    ("onboarding.js", include_str!("../../../ui/js/onboarding.js")),
    ("main.js", include_str!("../../../ui/js/main.js")),
];

async fn ui_script(Path(name): Path<String>) -> Response {
    match UI_SCRIPTS.iter().find(|(n, _)| *n == name) {
        Some((_, body)) => static_file("text/javascript; charset=utf-8", body),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn is_ui_path(path: &str) -> bool {
    matches!(path, "/" | "/style.css" | "/logo.png") || path.strip_prefix("/js/").is_some_and(|n| UI_SCRIPTS.iter().any(|(s, _)| *s == n))
}

fn static_file(ct: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "no-store")], body).into_response()
}

pub(crate) fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    let msg = msg.into();
    (status, Json(json!({"error": {"message": msg, "type": "lmm_error"}}))).into_response()
}

/// An error with a stable code the page and other managers can tell apart.
pub(crate) fn coded(status: StatusCode, code: &str, msg: &str) -> Response {
    (status, Json(json!({"error": {"message": msg, "type": "lmm_error", "code": code}}))).into_response()
}

fn same_origin(origin: &str, port: u16) -> bool {
    [format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")].iter().any(|o| o == origin)
}

fn credentials(h: &HeaderMap) -> impl Iterator<Item = &str> {
    let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    [bearer, h.get("x-api-key").and_then(|v| v.to_str().ok())].into_iter().flatten()
}

/// The peer's address, if this listener serves it.
fn lan_peer(door: Door, req: &Request) -> Option<std::net::IpAddr> {
    let peer = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()?.0.ip();
    door.network.accepts(door.address, peer).then_some(peer)
}

/// Pairing has no key to check yet, so everything else is checked here: where the request
/// comes from, and that no web page sent it, not even one in `cors_origins`.
async fn pair_guard(State((mgr, door)): State<(Shared, Door)>, req: Request, next: Next) -> Response {
    let Some(ip) = lan_peer(door, &req) else { return StatusCode::FORBIDDEN.into_response() };
    if req.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let visit = {
        let mut sharing = mgr.sharing.lock().await;
        if !sharing.serves(door.network, ip) {
            return StatusCode::FORBIDDEN.into_response();
        }
        sharing.begin_visit(ip, "/pair", false)
    };
    let response = next.run(req).await;
    let mut row = visit.lock().unwrap();
    row.status = Some(response.status().as_u16());
    row.result = if response.status().is_success() { "done" } else { "failed" };
    response
}

async fn pair(State(mgr): State<Shared>, body: Result<Json<pairing::Redeem>, axum::extract::rejection::JsonRejection>) -> Response {
    let Ok(Json(body)) = body else { return err(StatusCode::BAD_REQUEST, "send a pairing code") };
    let response = match mgr.sharing.lock().await.redeem(&mgr.config_dir, &body.code) {
        Ok(key) => Json(json!({"key":key, "lmm_api":crate::API_VERSION})).into_response(),
        Err(sharing::PairError::Rejected) => {
            coded(StatusCode::FORBIDDEN, "pairing_rejected", "the pairing code is wrong, expired or already used")
        }
        Err(sharing::PairError::Unavailable) => coded(StatusCode::CONFLICT, "pairing_unavailable", "cannot add the device"),
    };
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

async fn lan_guard(State((mgr, door)): State<(Shared, Door)>, req: Request, next: Next) -> Response {
    let Some(ip) = lan_peer(door, &req) else { return StatusCode::FORBIDDEN.into_response() };
    let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).map(str::to_owned);
    if let Some(o) = &origin {
        if !mgr.config.read().await.cors_origins.iter().any(|x| x == "*" || x == o) {
            return StatusCode::FORBIDDEN.into_response();
        }
        if req.method() == Method::OPTIONS {
            return cors(Response::new(Body::empty()), Some(o), requested_headers(req.headers()));
        }
    }
    let (visit, principal) = {
        let mut sharing = mgr.sharing.lock().await;
        let path = req.extensions().get::<axum::extract::OriginalUri>().map_or(req.uri(), |uri| &uri.0).path();
        let visit = sharing.begin_visit(ip, path, req.method() == Method::POST && path != "/api/show");
        let principal = credentials(req.headers()).find_map(|k| sharing.authenticate(k));
        // The network is checked too, for connections kept open from before it was switched off.
        let Some(principal) = principal.filter(|_| sharing.serves(door.network, ip) && sharing.ready(&mgr.config_dir)) else {
            let mut row = visit.lock().unwrap();
            row.status = Some(401);
            row.result = "failed";
            // With CORS headers, so a browser page can tell a wrong key from a blocked origin.
            return cors(err(StatusCode::UNAUTHORIZED, "missing or wrong API key"), origin.as_deref(), None);
        };
        visit.lock().unwrap().device = sharing.device_name(&principal);
        (visit, principal)
    };
    let response = sharing::PRINCIPAL.scope(principal, sharing::VISIT.scope(visit.clone(), next.run(req))).await;
    {
        let mut row = visit.lock().unwrap();
        row.status = Some(response.status().as_u16());
        if !response.status().is_success() {
            row.result = "failed";
        } else if row.result == "pending" {
            row.result = "done";
        }
    }
    cors(response, origin.as_deref(), None)
}

/// API key, browser-origin and CORS checks for every request.
async fn guard(State(mgr): State<Shared>, req: Request, next: Next) -> Response {
    let cfg = mgr.config.read().await.clone();
    let path = req.uri().path().to_string();
    let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()).map(str::to_string);
    let is_ui = is_ui_path(&path);
    let is_manage = path.starts_with("/lmm/");
    let allowed_cors = origin.as_deref().map(|o| cfg.cors_origins.iter().any(|c| c == "*" || c == o)).unwrap_or(false);

    let local = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().is_some_and(|p| p.0.ip().is_loopback());
    if !local {
        return StatusCode::FORBIDDEN.into_response();
    }
    if is_manage || is_ui {
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !same_origin(&format!("http://{host}"), cfg.gateway_port) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    // Browsers may only drive the management API from the app's own page.
    if is_manage {
        if let Some(o) = &origin {
            if !same_origin(o, cfg.gateway_port) {
                return err(StatusCode::FORBIDDEN, "management API only accepts requests from this app");
            }
        }
        if req.method() != Method::GET {
            let ct = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
            if !ct.starts_with("application/json") {
                return err(StatusCode::UNSUPPORTED_MEDIA_TYPE, "send JSON with Content-Type: application/json");
            }
        }
    } else if !is_ui {
        if let Some(o) = &origin {
            if !same_origin(o, cfg.gateway_port) && !allowed_cors {
                return err(StatusCode::FORBIDDEN, format!("origin {o} is not in cors_origins"));
            }
        }
        if req.method() == Method::OPTIONS {
            return cors(Response::new(Body::empty()), origin.as_deref(), requested_headers(req.headers()));
        }
    }

    if !is_ui && !is_manage {
        if let Some(key) = cfg.api_key.as_deref().filter(|k| !k.is_empty()) {
            if !credentials(req.headers()).any(|v| v == key) {
                let denied = err(StatusCode::UNAUTHORIZED, "missing or wrong API key");
                return if allowed_cors { cors(denied, origin.as_deref(), None) } else { denied };
            }
        }
    }
    let mut resp = next.run(req).await;
    if is_ui || is_manage {
        // The local UI has full management authority. Keep it out of third-party
        // frames and prevent a stale bundle surviving an application upgrade.
        let headers = resp.headers_mut();
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'; base-uri 'none'; object-src 'none'"),
        );
    } else if allowed_cors {
        return cors(resp, origin.as_deref(), None);
    }
    resp
}

/// Headers a browser preflight asked to send. Only read after the origin passed.
fn requested_headers(h: &HeaderMap) -> Option<HeaderValue> {
    h.get(header::ACCESS_CONTROL_REQUEST_HEADERS).cloned()
}

/// CORS headers for an origin in `cors_origins`. A preflight gets back the headers
/// it asked for, so browser SDKs that add their own (x-stainless-*, anthropic-beta,
/// openai-*) work; the API key still decides access.
fn cors(mut resp: Response, origin: Option<&str>, requested: Option<HeaderValue>) -> Response {
    if let Some(o) = origin.and_then(|o| HeaderValue::from_str(o).ok()) {
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
        h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, OPTIONS"));
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            requested.unwrap_or(HeaderValue::from_static("authorization, content-type, x-api-key, anthropic-version, anthropic-beta")),
        );
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        h.append(header::VARY, HeaderValue::from_static("Origin"));
    }
    resp
}

// ---------------------------------------------------------------- gateway

async fn visible_models(mgr: &Manager, remote: bool) -> Vec<(String, String, ClientModel)> {
    if remote {
        return sharing::visible(mgr).await;
    }
    let mut models = Vec::new();
    for (id, engine) in mgr.servable_models().await {
        let info = clients::local_model(mgr, &id, &engine, Client::OpenCode).await;
        models.push((id, engine, info));
    }
    models
}

// Only send public capabilities, never a launch spec or a profile. The
// context is the real loaded capacity. When to compact is the client's choice.
fn capabilities(model: &ClientModel, fixed_effort: bool) -> Value {
    let mode = if model.embedding { "embedding" } else { "chat" };
    let tools = !model.embedding && model.supports_tools();
    let has_reasoning = !model.embedding && !fixed_effort && model.reasoning.is_some();
    let mut info = json!({
        "mode": mode,
        "supports_function_calling": tools,
        "supports_reasoning": has_reasoning,
        "capabilities": { "trained_for_tool_use": tools },
    });
    info["lmm"] = json!({"name":model.name});
    if !fixed_effort && !model.embedding {
        info["supported_reasoning_efforts"] = json!(model.efforts());
        info["lmm"]["reasoning"] = json!(model.reasoning);
        if let Some(reasoning) = &model.reasoning {
            let efforts = reasoning.discovery_efforts();
            if !efforts.is_empty() {
                info["supported_efforts"] = json!(efforts);
            } else if reasoning.is_toggle_only() {
                info["supported_reasoning_levels"] = json!([{"effort": "none"}]);
            }
            if let Some(default) = reasoning.default_effort() {
                info["default_effort"] = json!(if default == "off" { "none" } else { default });
            }
        } else if model.explicit_variants {
            info["reasoning"] = json!(false);
        }
    } else if fixed_effort || model.embedding {
        info["reasoning"] = json!(false);
    }
    if let Some(context) = model.context.filter(|&n| n > 0) {
        info["context_length"] = json!(context);
        info["max_input_tokens"] = json!(context);
    }
    if let Some(output) = model.output_limit() {
        info["max_output_tokens"] = json!(output);
    }
    if let Some(vision) = model.vision {
        info["supports_vision"] = json!(vision);
        info["supports_image_input"] = json!(vision);
        info["capabilities"]["vision"] = json!(vision);
    }
    info
}

fn listed_model(id: &str, engine: &str, mut info: Value, level: Option<&str>) -> Value {
    info["name"] = match level {
        Some(level) => json!(format!("{}:{level}", info["lmm"]["name"].as_str().unwrap_or(id))),
        None => info["lmm"]["name"].clone(),
    };
    info["id"] = json!(id);
    info["object"] = json!("model");
    info["created"] = json!(0);
    info["owned_by"] = json!(engine);
    info
}

async fn model_detail(State(mgr): State<Shared>, Path(name): Path<String>, remote: bool, variants: bool) -> Response {
    let (id, level) = match name.split_once(':') {
        Some((id, level)) if variants => (id, Some(level)),
        _ => (name.as_str(), None),
    };
    let id = &mgr.resolve_id(id).await;
    let missing = || err(StatusCode::NOT_FOUND, "model not available");
    let (engine, model) = if remote {
        let Some((approved, model)) = sharing::approved(&mgr, id).await else { return missing() };
        (approved.engine, model)
    } else {
        let Some((_, engine)) = mgr.servable_models().await.into_iter().find(|(key, _)| key == id) else { return missing() };
        let model = clients::local_model(&mgr, id, &engine, Client::OpenCode).await;
        (engine, model)
    };
    if level.is_some_and(|level| !model.efforts().contains(&level)) {
        return missing();
    }
    let info = capabilities(&model, variants);
    ([(header::CACHE_CONTROL, "no-store")], Json(listed_model(&name, &engine, info, level))).into_response()
}

async fn openai_models(State(mgr): State<Shared>, remote: bool) -> Response {
    let data: Vec<Value> = visible_models(&mgr, remote)
        .await
        .into_iter()
        .map(|(id, engine, model)| listed_model(&id, &engine, capabilities(&model, false), None))
        .collect();
    let mut list = json!({"object": "list", "data": data});
    if remote {
        list["lmm_catalog"] = json!(1);
        list["lmm_api"] = json!(crate::API_VERSION);
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(list)).into_response()
}

async fn model_info(State(mgr): State<Shared>, remote: bool) -> Response {
    let mut data = Vec::new();
    for (id, _, model) in visible_models(&mgr, remote).await {
        let info = capabilities(&model, false);
        data.push(json!({"model_name":id, "model_info":info}));
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({"data":data}))).into_response()
}

// OpenCode 2.5's built-in LiteLLM provider reads one context limit and
// invents low/medium/high for supports_reasoning. Offer the actual choices
// as separate IDs only on this endpoint. The bare ID keeps engine defaults.
async fn variant_catalog(State(mgr): State<Shared>, remote: bool, listed: bool) -> Response {
    let mut data = Vec::new();
    for (id, engine, model) in visible_models(&mgr, remote).await {
        let info = capabilities(&model, true);
        for level in std::iter::once(None).chain(model.efforts().into_iter().map(Some)) {
            let name = level.map_or_else(|| id.clone(), |level| format!("{id}:{level}"));
            if listed {
                data.push(listed_model(&name, &engine, info.clone(), level));
            } else {
                data.push(json!({"model_name":name, "model_info":info}));
            }
        }
    }
    let catalog = if listed { json!({"object":"list", "data":data}) } else { json!({"data":data}) };
    ([(header::CACHE_CONTROL, "no-store")], Json(catalog)).into_response()
}

async fn variant_chat(State(mgr): State<Shared>, remote: bool, headers: HeaderMap, body: Bytes) -> Response {
    // Parse like /v1/chat/completions: no Content-Type requirement, OpenAI-style errors.
    let mut body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("body is not JSON: {e}")),
    };
    // Local model IDs are slugs without ':'. Turn the suffix into an
    // untrusted effort; chat_instance validates it under the load lock.
    if let Some((id, level)) = body["model"].as_str().and_then(|name| name.split_once(':')) {
        if ["reasoning_effort", "chat_template_kwargs", "reasoning", "thinking"].iter().any(|key| body.get(key).is_some()) {
            return err(StatusCode::BAD_REQUEST, "model selection already specifies reasoning");
        }
        let (id, level) = (id.to_owned(), level.to_owned());
        body["model"] = Value::String(id);
        body["reasoning_effort"] = Value::String(level);
    }
    forward_json(mgr, remote, headers, body, "/chat/completions", true).await
}

fn request_error(e: anyhow::Error, remote: bool) -> Response {
    if e.is::<InvalidReasoning>() {
        return err(StatusCode::BAD_REQUEST, InvalidReasoning.to_string());
    }
    if e.is::<ModelBusy>() {
        return residency::busy();
    }
    if let Some(pinned) = e.downcast_ref::<ModelPinned>() {
        return residency::pinned(pinned, remote);
    }
    if e.is::<ModelUnavailable>() {
        return err(StatusCode::NOT_FOUND, "model not available");
    }
    // Same status as any failed automatic load, so existing clients behave as before,
    // with a code they can tell apart. Shared devices get the fixed text only.
    if let Some(short) = e.downcast_ref::<NotEnoughMemory>() {
        let message = if remote { "not enough memory to load this model right now".to_string() } else { short.to_string() };
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":{"message":message, "type":"lmm_error", "code":"not_enough_memory"}})),
        )
            .into_response();
    }
    err(StatusCode::SERVICE_UNAVAILABLE, if remote { "engine unavailable".to_string() } else { e.to_string() })
}

// Only request-level inference fields cross the LAN boundary. In particular,
// exclude server-side commands, paths, templates, model loading and built-in tools.
fn inference_fields(v: &Value, chat: bool) -> bool {
    let Some(fields) = v.as_object() else { return false };
    if !fields.keys().all(|k| {
        if k == "chat_template_kwargs" {
            // Checked and reconstructed by apply_reasoning before loading.
            return chat;
        }
        matches!(
            k.as_str(),
            "model"
                | "messages"
                | "input"
                | "instructions"
                | "prompt"
                | "suffix"
                | "system"
                | "stream"
                | "stream_options"
                | "max_tokens"
                | "max_completion_tokens"
                | "max_output_tokens"
                | "temperature"
                | "top_p"
                | "top_k"
                | "min_p"
                | "frequency_penalty"
                | "presence_penalty"
                | "repeat_penalty"
                | "stop"
                | "stop_sequences"
                | "seed"
                | "n"
                | "tools"
                | "tool_choice"
                | "parallel_tool_calls"
                | "response_format"
                | "text"
                | "reasoning"
                | "reasoning_effort"
                | "thinking"
                | "logprobs"
                | "top_logprobs"
                | "logit_bias"
                | "user"
                | "metadata"
                | "store"
                | "include"
                | "service_tier"
                | "prompt_cache_key"
                | "prompt_cache_retention"
                | "safety_identifier"
                | "verbosity"
                | "cache_control"
                | "encoding_format"
                | "dimensions"
                | "truncation"
                | "previous_response_id"
                | "options"
                | "output_config"
                | "format"
                | "images"
                | "keep_alive"
        )
    }) {
        return false;
    }
    if let Some(tools) = fields.get("tools").and_then(Value::as_array) {
        if tools.iter().any(|tool| !matches!(tool.get("type").and_then(Value::as_str), None | Some("function" | "custom"))) {
            return false;
        }
    }
    // Anthropic's output settings: effort (mapped by anthropic_reasoning) and a response format.
    if let Some(config) = fields.get("output_config") {
        if !config.as_object().is_some_and(|c| c.keys().all(|k| matches!(k.as_str(), "effort" | "format"))) {
            return false;
        }
    }
    if let Some(options) = fields.get("options").and_then(Value::as_object) {
        if !options.keys().all(|k| OLLAMA_SAMPLING.iter().any(|(from, _)| from == k) || OLLAMA_LOAD_OPTIONS.contains(&k.as_str())) {
            return false;
        }
    }
    true
}

#[derive(Debug)]
struct InvalidReasoning;

impl std::fmt::Display for InvalidReasoning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unsupported reasoning option for this model")
    }
}

impl std::error::Error for InvalidReasoning {}

fn apply_reasoning(model: &ClientModel, body: &mut Value, ollama: bool) -> Result<(), InvalidReasoning> {
    let fields = body.as_object_mut().ok_or(InvalidReasoning)?;
    let effort = fields.remove("reasoning_effort");
    let effort = effort.as_ref().map(|v| v.as_str().ok_or(InvalidReasoning)).transpose()?;
    let enabled = match fields.remove("chat_template_kwargs") {
        None => None,
        Some(Value::Object(options)) if options.len() == 1 => {
            Some(options.get("enable_thinking").and_then(Value::as_bool).ok_or(InvalidReasoning)?)
        }
        _ => return Err(InvalidReasoning),
    };
    // Some Ollama clients always send think=false, even for plain chat.
    if ollama && model.reasoning.is_none() && effort.is_none() && enabled == Some(false) {
        return Ok(());
    }
    let controls = model.reasoning.as_ref().ok_or(InvalidReasoning)?;
    let Some(Value::Object(options)) = controls.request(effort, enabled) else {
        return Err(InvalidReasoning);
    };
    fields.extend(options);
    Ok(())
}

async fn chat_instance(mgr: &Shared, id: &str, remote: bool, body: &mut Value, ollama: bool) -> anyhow::Result<RequestLease> {
    if body.get("reasoning_effort").is_some() || body.get("chat_template_kwargs").is_some() {
        if remote {
            return mgr
                .checked_instance_for(id, true, |model| {
                    let effort = body["reasoning_effort"].as_str().map(str::to_owned);
                    let thinking = body["chat_template_kwargs"]["enable_thinking"].as_bool();
                    apply_reasoning(model, body, ollama)?;
                    sharing::record_model(id, effort.as_deref().or(thinking.map(|on| if on { "on" } else { "off" })));
                    Ok(())
                })
                .await;
        }
        if ollama {
            let model = clients::local_model(mgr, id, "", Client::OpenCode).await;
            apply_reasoning(&model, body, true)?;
        } else if body.get("reasoning_effort").is_some() {
            // Translate standard reasoning_effort (including "none" for off) into template
            // arguments for local clients such as Cindy; leave unrecognized requests untouched.
            let model = clients::local_model(mgr, id, "", Client::OpenCode).await;
            let mut candidate = body.clone();
            if apply_reasoning(&model, &mut candidate, false).is_ok() {
                *body = candidate;
            }
        }
    }
    mgr.instance_for(id, remote).await
}

// The Anthropic Messages fields that choose reasoning: `thinking.type` and `output_config.effort`.
fn anthropic_choice(body: &Value) -> Result<(Option<String>, Option<bool>), InvalidReasoning> {
    let effort = match &body["output_config"]["effort"] {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => return Err(InvalidReasoning),
    };
    let thinking = match &body["thinking"] {
        Value::Null => None,
        t => match t["type"].as_str() {
            Some("enabled" | "adaptive") => Some(true),
            Some("disabled") => Some(false),
            _ => return Err(InvalidReasoning),
        },
    };
    Ok((effort, thinking))
}

fn anthropic_reasoning(model: &ClientModel, effort: Option<&str>, thinking: Option<bool>) -> Result<Option<Value>, InvalidReasoning> {
    match &model.reasoning {
        None if effort.is_some() => Err(InvalidReasoning),
        None => Ok(None),
        Some(controls) => controls.anthropic(effort, thinking).ok_or(InvalidReasoning),
    }
}

/// Engines turn an Anthropic request into a chat template call. llama.cpp only
/// forwards `chat_template_kwargs` there and ignores `thinking.type`, so put the
/// checked choice into the template arguments, as the OpenAI path does.
fn apply_anthropic_reasoning(body: &mut Value, options: &Value, engine: &str) {
    let Some(fields) = body.as_object_mut() else { return };
    let mut kwargs = match fields.remove("chat_template_kwargs") {
        Some(Value::Object(existing)) => existing,
        _ => serde_json::Map::new(),
    };
    if let Some(Value::Object(chosen)) = options.get("chat_template_kwargs") {
        kwargs.extend(chosen.clone());
    }
    let effort = options.get("reasoning_effort").cloned();
    let off = effort.as_ref().is_some_and(|level| matches!(level.as_str(), Some("off" | "none")));
    if let Some(level) = &effort {
        kwargs.insert("reasoning_effort".into(), level.clone());
        if off {
            kwargs.insert("enable_thinking".into(), json!(false));
        }
    }
    if !kwargs.is_empty() {
        fields.insert("chat_template_kwargs".into(), Value::Object(kwargs));
    }
    let config = fields.entry("output_config").or_insert_with(|| json!({}));
    if let Some(config) = config.as_object_mut() {
        match effort {
            // llama.cpp would check output_config.effort again against its own
            // reading of the template, and drop a level it doesn't recognize.
            // splash rejects off and none there; the template arguments turn thinking off.
            Some(level) if engine != "llamacpp" && !off => {
                config.insert("effort".into(), level);
            }
            _ => {
                config.remove("effort");
            }
        }
        if config.is_empty() {
            fields.remove("output_config");
        }
    }
}

// The OpenAI Responses API reasoning field: `reasoning.effort`.
fn responses_choice(body: &Value) -> Result<Option<String>, InvalidReasoning> {
    match &body["reasoning"] {
        Value::Null => Ok(None),
        Value::Object(r) => match r.get("effort") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            _ => Err(InvalidReasoning),
        },
        _ => Err(InvalidReasoning),
    }
}

fn responses_reasoning(model: &ClientModel, effort: &str) -> Result<Option<Value>, InvalidReasoning> {
    let controls = model.reasoning.as_ref().ok_or(InvalidReasoning)?;
    controls.anthropic(Some(effort), None).ok_or(InvalidReasoning)
}

fn apply_responses_reasoning(body: &mut Value, options: &Value) {
    let Some(fields) = body.as_object_mut() else { return };
    let mut kwargs = match fields.remove("chat_template_kwargs") {
        Some(Value::Object(existing)) => existing,
        _ => serde_json::Map::new(),
    };
    if let Some(Value::Object(chosen)) = options.get("chat_template_kwargs") {
        kwargs.extend(chosen.clone());
    }
    let effort = options.get("reasoning_effort").cloned();
    let off = effort.as_ref().is_some_and(|level| matches!(level.as_str(), Some("off" | "none")));
    if let Some(level) = &effort {
        kwargs.insert("reasoning_effort".into(), level.clone());
        if off {
            kwargs.insert("enable_thinking".into(), json!(false));
        }
    }
    if !kwargs.is_empty() {
        fields.insert("chat_template_kwargs".into(), Value::Object(kwargs));
    }
    if let Some(reasoning) = fields.get_mut("reasoning").and_then(Value::as_object_mut) {
        match effort {
            Some(level) if !off => {
                reasoning.insert("effort".into(), level);
            }
            _ => {
                reasoning.remove("effort");
            }
        }
        if reasoning.is_empty() {
            fields.remove("reasoning");
        }
    }
}

async fn responses_instance(mgr: &Shared, id: &str, remote: bool, body: &mut Value) -> anyhow::Result<RequestLease> {
    let Some(effort) = responses_choice(body)? else {
        return mgr.instance_for(id, remote).await;
    };
    if remote {
        let mut mapped = None;
        let lease = mgr
            .checked_instance_for(id, true, |model| {
                mapped = responses_reasoning(model, &effort)?;
                sharing::record_model(id, Some(&effort));
                Ok(())
            })
            .await?;
        if let Some(options) = &mapped {
            apply_responses_reasoning(body, options);
        }
        return Ok(lease);
    }
    let model = clients::local_model(mgr, id, "", Client::OpenCode).await;
    if let Ok(Some(options)) = responses_reasoning(&model, &effort) {
        apply_responses_reasoning(body, &options);
    }
    mgr.instance_for(id, remote).await
}

async fn messages_instance(mgr: &Shared, id: &str, remote: bool, body: &mut Value) -> anyhow::Result<(RequestLease, Option<Value>)> {
    // Not an Anthropic field. Engines ignore it here; never forward it unchecked.
    if let Some(fields) = body.as_object_mut() {
        fields.remove("reasoning_effort");
    }
    let (effort, thinking) = anthropic_choice(body)?;
    if effort.is_none() && thinking.is_none() {
        return Ok((mgr.instance_for(id, remote).await?, None));
    }
    if remote {
        let mut mapped = None;
        let lease = mgr
            .checked_instance_for(id, true, |model| {
                mapped = anthropic_reasoning(model, effort.as_deref(), thinking)?;
                sharing::record_model(id, effort.as_deref().or(thinking.map(|on| if on { "on" } else { "off" })));
                Ok(())
            })
            .await?;
        return Ok((lease, mapped));
    }
    // A local client still reaches the engine unchanged when the template reader can't tell.
    let model = clients::local_model(mgr, id, "", Client::OpenCode).await;
    let mapped = anthropic_reasoning(&model, effort.as_deref(), thinking).ok().flatten();
    Ok((mgr.instance_for(id, remote).await?, mapped))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestChat {
    prompt: String,
    effort: Option<String>,
}

async fn test_chat(State(mgr): State<Shared>, Path(id): Path<String>, Json(test): Json<TestChat>) -> Response {
    if test.prompt.trim().is_empty() || test.prompt.chars().count() > 1024 {
        return err(StatusCode::BAD_REQUEST, "expected a short prompt");
    }
    if let Some(effort) = test.effort.as_deref() {
        let model = clients::local_model(&mgr, &id, "", Client::OpenCode).await;
        if !model.efforts().contains(&effort) {
            return err(StatusCode::BAD_REQUEST, InvalidReasoning.to_string());
        }
    }
    let start = Instant::now();
    let inst = match mgr.test_instance(&id).await {
        Ok(lease) => lease,
        Err(e) => return request_error(e, false),
    };
    let load_ms = start.elapsed().as_millis();
    let mut body = json!({"model":*inst.upstream_model.read().await,"stream":true,"max_tokens":128,
        "messages":[{"role":"user","content":test.prompt}]});
    if let Some(effort) = test.effort {
        body["reasoning_effort"] = json!(effort);
        if !ClientModel::running(&inst).is_some_and(|model| apply_reasoning(&model, &mut body, false).is_ok()) {
            return err(StatusCode::BAD_REQUEST, InvalidReasoning.to_string());
        }
    }
    mgr.profile(&id).await.sampling.apply(body.as_object_mut().unwrap());
    let mut req = mgr.http.post(format!("{}/chat/completions", inst.base_url)).timeout(Duration::from_secs(300)).json(&body);
    if let Some(key) = &inst.api_key {
        req = req.bearer_auth(key);
    }
    let test_id = uuid::Uuid::new_v4().to_string();
    let mut tracker = inst.monitor.begin("openai", "/v1/chat/completions", true);
    tracker.mark_test(test_id.clone());
    tracker.estimate_prompt(&body);
    tracker.set_log_mark(inst.logs.total());
    let mut response = relay(req, tracker, inst, false, Duration::from_secs(300), false).await;
    response.headers_mut().insert("x-lmm-test-id", test_id.parse().unwrap());
    response.headers_mut().insert("x-lmm-load-ms", load_ms.to_string().parse().unwrap());
    response
}

async fn forward(
    State(mgr): State<Shared>,
    remote: bool,
    headers: HeaderMap,
    body: Bytes,
    suffix: &'static str,
    sampling: bool,
) -> Response {
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("body is not JSON: {e}")),
    };
    let resp = forward_json(mgr, remote, headers, v, suffix, sampling).await;
    if suffix.starts_with("/messages") {
        return anthropic_error(resp).await;
    }
    resp
}

/// Anthropic clients expect `{"type":"error","error":{…}}`, which the gateway's own refusals
/// and OpenAI-style engines don't send.
async fn anthropic_error(resp: Response) -> Response {
    if resp.status().is_success() {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&bytes).ok();
    let error = match parsed.as_ref().map(|v| &v["error"]).filter(|e| e.is_object()) {
        Some(error) => error.clone(),
        None => json!({"type": "api_error", "message": monitor::error_text(parsed.as_ref(), &bytes)}),
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Response::from_parts(parts, Body::from(json!({"type": "error", "error": error}).to_string()))
}

async fn forward_json(mgr: Shared, remote: bool, headers: HeaderMap, mut v: Value, suffix: &'static str, sampling: bool) -> Response {
    let Some(model) = v["model"].as_str().map(str::to_string) else {
        return err(StatusCode::BAD_REQUEST, "request has no model");
    };
    let arrived = monitor::now_ms();
    let chat = suffix == "/chat/completions";
    if suffix.starts_with("/messages") {
        // Claude Code asks the server to edit old thinking blocks out of the context.
        // Engines have no such feature, and it's no reason to refuse the request.
        if let Some(fields) = v.as_object_mut() {
            fields.remove("context_management");
        }
    }
    let keep = residency::KeepFields::take(&mut v);
    if remote && !inference_fields(&v, chat) {
        return err(StatusCode::BAD_REQUEST, "unsupported inference parameters");
    }
    if suffix == "/messages/count_tokens" {
        return count_tokens(mgr, remote, headers, v, &model).await;
    }
    let anthropic = suffix.starts_with("/messages");
    // Check before loading: in single-model mode a load would stop the model another client is using.
    // OpenAI-only engines are bridged by the gateway, so only refuse when neither API is supported.
    if anthropic
        && mgr.serves_api(&model, remote, "anthropic").await == Some(false)
        && mgr.serves_api(&model, remote, "openai").await == Some(false)
    {
        if remote {
            return err(StatusCode::BAD_REQUEST, "this model has no Anthropic Messages API");
        }
        return no_messages_api(&mgr, &model).await;
    }
    let mut reasoning = None;
    let lease = if chat {
        chat_instance(&mgr, &model, remote, &mut v, false).await
    } else if suffix == "/responses" {
        responses_instance(&mgr, &model, remote, &mut v).await
    } else if suffix == "/messages" {
        messages_instance(&mgr, &model, remote, &mut v).await.map(|(lease, mapped)| {
            reasoning = mapped;
            lease
        })
    } else {
        mgr.instance_for(&model, remote).await
    };
    let inst = match lease {
        Ok(i) => i,
        Err(e) => {
            let api = if anthropic { "anthropic" } else { "openai" };
            let stream = v["stream"].as_bool().unwrap_or(false);
            return crate::requests::refused(&mgr, &model, api, &format!("/v1{suffix}"), stream, arrived, request_error(e, remote)).await;
        }
    };
    keep.apply(&mgr, &inst, remote, &mut v);
    if anthropic && !inst.api.iter().any(|a| a == "anthropic") {
        if inst.api.iter().any(|a| a == "openai") {
            return relay_anthropic_via_openai(&mgr, inst, &model, v, reasoning.as_ref(), remote).await;
        }
        return err(StatusCode::BAD_REQUEST, format!("{} runs on {}, which has no Anthropic Messages API", inst.model_id, inst.engine_id));
    }
    if let Some(options) = &reasoning {
        apply_anthropic_reasoning(&mut v, options, &inst.engine_id);
    }
    let mut hide_usage = false;
    if let Some(obj) = v.as_object_mut() {
        if sampling && !anthropic {
            mgr.profile(&inst.model_id).await.sampling.apply(obj);
        }
        // Ask built-in engines for final usage & cached token counts on OpenAI streams
        // when the client did not explicitly configure stream_options.
        hide_usage = chat
            && obj.get("stream").and_then(Value::as_bool) == Some(true)
            && !obj.contains_key("stream_options")
            && matches!(inst.engine_id.as_str(), "llamacpp" | "splash");
        if hide_usage {
            obj.insert("stream_options".into(), json!({"include_usage": true}));
        }
        obj.insert("model".into(), Value::String(inst.upstream_model.read().await.clone()));
    }
    let mut req = mgr.http.post(format!("{}{}", inst.base_url, suffix)).json(&v);
    for h in ["anthropic-version", "anthropic-beta"] {
        if let Some(val) = headers.get(h) {
            req = req.header(h, val);
        }
    }
    if let Some(k) = &inst.api_key {
        req = req.bearer_auth(k);
    }
    let stream = v["stream"].as_bool().unwrap_or(false);
    let mut tracker = inst.monitor.begin(if anthropic { "anthropic" } else { "openai" }, &format!("/v1{suffix}"), stream);
    tracker.estimate_prompt(&v);
    tracker.set_log_mark(inst.logs.total());
    let idle = mgr.stream_idle_timeout().await;
    relay(req, tracker, inst, remote, idle, hide_usage).await
}

/// Counts tokens for `/v1/messages/count_tokens`. Forwards to the upstream engine only when
/// the target model is already ready and natively supports Anthropic; otherwise answers from
/// the gateway's prompt analyzer without waking or swapping models.
async fn count_tokens(mgr: Shared, remote: bool, headers: HeaderMap, mut v: Value, model: &str) -> Response {
    let resolved = mgr.resolve_id(model).await;
    let shared = if remote { sharing::approved(&mgr, &resolved).await } else { None };
    if remote && shared.is_none() {
        return err(StatusCode::NOT_FOUND, "model not available");
    }
    let mut found = mgr.instances.read().await.get(&resolved).cloned();
    // Only local clients may use an upstream alias.
    if !remote && found.is_none() {
        found = mgr.by_upstream_name(&resolved).await;
    }
    if !remote && found.is_none() && !mgr.servable_models().await.iter().any(|(id, _)| id == &resolved) {
        return err(StatusCode::NOT_FOUND, format!("unknown model {model}"));
    }
    let estimate = json!({"input_tokens": monitor::analyze_prompt(&v).total()});
    let mut native = found.filter(|i| i.api.iter().any(|a| a == "anthropic"));
    if let Some((approved, _)) = &shared {
        native = native.filter(|i| i.shared_model.as_ref() == Some(approved));
    }
    if let Some(inst) = &native {
        if *inst.state.read().await != InstanceState::Ready {
            native = None;
        }
    }
    // No lease: counting isn't use. A lease would restart the model's idle time, hold up a
    // switch, and make the model this device's. An engine that stops meanwhile only costs
    // the exact count.
    let Some(inst) = native else { return Json(estimate).into_response() };
    if let Some(obj) = v.as_object_mut() {
        obj.insert("model".into(), Value::String(inst.upstream_model.read().await.clone()));
    }
    let mut req = mgr.http.post(format!("{}/messages/count_tokens", inst.base_url)).json(&v);
    for h in ["anthropic-version", "anthropic-beta"] {
        if let Some(val) = headers.get(h) {
            req = req.header(h, val);
        }
    }
    if let Some(k) = &inst.api_key {
        req = req.bearer_auth(k);
    }
    let Ok(up) = send_within(req).await else {
        return Json(estimate).into_response();
    };
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED) {
        return Json(estimate).into_response();
    }
    let bytes = tokio::time::timeout(FIRST_RESPONSE, up.bytes()).await.ok().and_then(Result::ok).unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&bytes).ok();
    if !status.is_success() {
        return if remote { remote_rejection(status, parsed.as_ref()) } else { (status, bytes).into_response() };
    }
    Json(parsed.filter(|v| v["input_tokens"].is_u64()).unwrap_or(estimate)).into_response()
}

/// Bridges `/v1/messages` to an OpenAI-only engine's `/v1/chat/completions` endpoint.
async fn relay_anthropic_via_openai(
    mgr: &Shared,
    inst: RequestLease,
    requested_model: &str,
    v: Value,
    reasoning: Option<&Value>,
    remote: bool,
) -> Response {
    let upstream = inst.upstream_model.read().await.clone();
    let mut oa = match crate::anthropic::to_openai(&v, &upstream, reasoning) {
        Ok(oa) => oa,
        Err(msg) => return err(StatusCode::BAD_REQUEST, msg),
    };
    if let Some(obj) = oa.as_object_mut() {
        mgr.profile(&inst.model_id).await.sampling.apply(obj);
    }
    let stream = oa["stream"].as_bool().unwrap_or(false);
    let mut req = mgr.http.post(format!("{}/chat/completions", inst.base_url)).json(&oa);
    if let Some(k) = &inst.api_key {
        req = req.bearer_auth(k);
    }
    let mut tracker = inst.monitor.begin("anthropic", "/v1/messages", stream);
    tracker.estimate_prompt(&v);
    tracker.set_log_mark(inst.logs.total());
    let idle = mgr.stream_idle_timeout().await;
    let up = match send_within(req).await {
        Ok(r) => r,
        Err(e) => {
            tracker.fail(format!("engine did not answer: {e}"));
            tracker.finish();
            return if remote {
                err(StatusCode::SERVICE_UNAVAILABLE, "engine unavailable")
            } else {
                err(StatusCode::BAD_GATEWAY, format!("engine did not answer: {e}"))
            };
        }
    };
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    tracker.set_status(status.as_u16());
    if !status.is_success() {
        // Another manager says when to come back, for one while it updates.
        let retry = up.headers().get(header::RETRY_AFTER).cloned();
        let bytes = tokio::time::timeout(FIRST_RESPONSE, up.bytes()).await.ok().and_then(Result::ok).unwrap_or_default();
        let parsed = serde_json::from_slice::<Value>(&bytes).ok();
        tracker.fail(monitor::error_text(parsed.as_ref(), &bytes));
        tracker.finish();
        let mut resp = if remote { remote_rejection(status, parsed.as_ref()) } else { (status, bytes).into_response() };
        if let Some(v) = retry {
            resp.headers_mut().insert(header::RETRY_AFTER, v);
        }
        return resp;
    }
    if !stream {
        let bytes = match tokio::time::timeout(FIRST_RESPONSE, up.bytes()).await {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                tracker.fail(e.to_string());
                tracker.finish();
                return err(StatusCode::BAD_GATEWAY, "engine response interrupted");
            }
            Err(_) => {
                tracker.fail(idle_message(FIRST_RESPONSE));
                tracker.finish();
                return err(StatusCode::GATEWAY_TIMEOUT, "engine timed out");
            }
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            tracker.fail("invalid engine JSON");
            tracker.finish();
            return err(StatusCode::BAD_GATEWAY, "engine returned invalid JSON");
        };
        tracker.observe(&parsed);
        // LM Studio reports some errors with status 200.
        if engine_error(&parsed) {
            let message = monitor::error_text(Some(&parsed), &bytes);
            tracker.fail(message.clone());
            tracker.finish();
            return if remote {
                err(StatusCode::SERVICE_UNAVAILABLE, "inference request failed")
            } else {
                err(StatusCode::BAD_GATEWAY, message)
            };
        }
        tracker.finish();
        let out = crate::anthropic::from_openai_json(&parsed, requested_model);
        return (StatusCode::OK, Json(out)).into_response();
    }
    let model_name = requested_model.to_string();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    tokio::spawn(async move {
        let mut bridge = crate::anthropic::StreamBridge::new(model_name, remote);
        let mut bytes_stream = up.bytes_stream();
        loop {
            let part = tokio::select! {
                _ = tx.closed() => return,
                part = tokio::time::timeout(idle, bytes_stream.next()) => part,
            };
            let Ok(part) = part else {
                tracker.fail(idle_message(idle));
                let _ = tx.send(Err(std::io::Error::other(idle_message(idle)))).await;
                tracker.finish();
                return;
            };
            let Some(part) = part else { break };
            match part {
                Ok(b) => {
                    let translated = bridge.feed(&b, &mut tracker);
                    if !translated.is_empty() && tx.send(Ok(Bytes::from(translated))).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    tracker.fail(format!("engine stream broke: {e}"));
                    let _ = tx.send(Err(std::io::Error::other("engine stream broke"))).await;
                    tracker.finish();
                    return;
                }
            }
        }
        let tail = bridge.end(&mut tracker);
        if !tail.is_empty() {
            let _ = tx.send(Ok(Bytes::from(tail))).await;
        }
        tracker.finish();
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, "no-cache")],
        Body::from_stream(response_stream(rx, inst)),
    )
        .into_response()
}

async fn no_messages_api(mgr: &Manager, model: &str) -> Response {
    let model = &mgr.resolve_id(model).await;
    let engine = match mgr.instances.read().await.get(model) {
        Some(i) => i.engine_id.clone(),
        None => mgr.entry(model).await.and_then(|e| e.engines.first().cloned()).unwrap_or_else(|| "its engine".into()),
    };
    err(StatusCode::BAD_REQUEST, format!("{model} runs on {engine}, which has no Anthropic Messages API"))
}

// Some engines send an error event after HTTP 200. Never proxy diagnostics
// (which may include paths or command lines) through a successful response.
pub(crate) fn engine_error(value: &Value) -> bool {
    !value["error"].is_null()
        || !value["response"]["error"].is_null()
        || matches!(value["type"].as_str(), Some("error" | "response.failed"))
}

/// A shared device only sees a generic failure, except for a context overflow:
/// clients such as OpenCode compact or trim the conversation when they can tell.
/// Rebuild llama.cpp's error from fixed text and the two counts, never the engine body.
fn remote_rejection(status: StatusCode, detail: Option<&Value>) -> Response {
    let error = detail.map(|v| &v["error"]);
    if status == StatusCode::BAD_REQUEST && error.is_some_and(|e| e["type"] == "exceed_context_size_error") {
        let mut body = json!({"error":{
            "message":"the request exceeds the available context size, try increasing it",
            "type":"exceed_context_size_error", "code":"context_length_exceeded"
        }});
        for key in ["n_prompt_tokens", "n_ctx"] {
            if let Some(n) = error.and_then(|e| e[key].as_u64()) {
                body["error"][key] = json!(n);
            }
        }
        return (status, Json(body)).into_response();
    }
    err(status, "inference request failed")
}

fn public_event(line: &[u8], output: &mut Vec<u8>) {
    let Some(data) = line.strip_prefix(b"data:") else {
        if line.starts_with(b"event:") || line.trim_ascii().is_empty() {
            output.extend_from_slice(line);
        }
        return;
    };
    let data = data.trim_ascii();
    if data == b"[DONE]" || serde_json::from_slice::<Value>(data).is_ok_and(|v| !engine_error(&v)) {
        output.extend_from_slice(line);
    } else {
        output.extend_from_slice(b"data: {\"error\":{\"message\":\"inference request failed\"}}\n");
    }
}

/// Takes the usage chunk out of a chat stream for a client that didn't ask for one. Its
/// `choices` are empty, which breaks clients that read `choices[0]` of every chunk.
/// llama.cpp moves its `timings` from the finish chunk there, so they go back to it.
#[derive(Default)]
struct HideUsage {
    line: Vec<u8>,
    /// The finish chunk, until the next one shows whether it gets the timings.
    held: Vec<u8>,
    /// The blank line that ends a hidden chunk is hidden too.
    skip_blank: bool,
}

impl HideUsage {
    fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                self.pass(line, &mut out);
            }
        }
        out
    }

    fn pass(&mut self, line: Vec<u8>, out: &mut Vec<u8>) {
        let skip = std::mem::take(&mut self.skip_blank);
        let Some(data) = line.strip_prefix(b"data:") else {
            if !(skip && line.trim_ascii().is_empty()) {
                let to = if self.held.is_empty() { out } else { &mut self.held };
                to.extend_from_slice(&line);
            }
            return;
        };
        let v = serde_json::from_slice::<Value>(data.trim_ascii()).unwrap_or_default();
        if v["usage"].is_object() && v["choices"].as_array().is_some_and(Vec::is_empty) {
            if v["timings"].is_object() {
                self.add_timings(&v["timings"]);
            }
            self.skip_blank = true;
            return;
        }
        out.append(&mut self.held);
        let to = if v["choices"][0]["finish_reason"].is_string() { &mut self.held } else { out };
        to.extend_from_slice(&line);
    }

    fn add_timings(&mut self, timings: &Value) {
        let Some(end) = self.held.iter().position(|b| *b == b'\n') else { return };
        let Ok(mut v) = serde_json::from_slice::<Value>(&self.held[b"data:".len()..end]) else { return };
        v["timings"] = timings.clone();
        self.held.splice(..end, format!("data: {v}").into_bytes());
    }

    fn end(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.held);
        out.append(&mut self.line);
        out
    }
}

/// How long the engine may take to start answering: reading a long prompt, or the
/// whole answer of a request that doesn't stream. The same as the old total limit.
const FIRST_RESPONSE: Duration = Duration::from_secs(3600);

/// Sends the request and waits for the engine to start answering. After that,
/// `idle` is the longest gap between two parts of the answer.
async fn send_within(req: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    match tokio::time::timeout(FIRST_RESPONSE, req.send()).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err(idle_message(FIRST_RESPONSE)),
    }
}

fn idle_message(idle: Duration) -> String {
    format!("engine sent nothing for {} s", idle.as_secs())
}

/// Passes the engine's answer through while the tracker reads speed and token counts from it.
/// A stream may run for hours; once it has started, it stops when the engine sends nothing for `idle`.
/// With `hide_usage` the client doesn't get the usage chunk that only we asked for.
async fn relay(
    req: reqwest::RequestBuilder,
    mut t: monitor::Tracker,
    lease: RequestLease,
    remote: bool,
    idle: Duration,
    hide_usage: bool,
) -> Response {
    match send_within(req).await {
        Err(e) => {
            t.fail(format!("engine did not answer: {e}"));
            t.finish();
            if remote {
                err(StatusCode::SERVICE_UNAVAILABLE, "engine unavailable")
            } else {
                err(StatusCode::BAD_GATEWAY, format!("engine did not answer: {e}"))
            }
        }
        Ok(up) => {
            let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            t.set_status(status.as_u16());
            // Another manager says when to come back, for one while it updates.
            let retry = up.headers().get(reqwest::header::RETRY_AFTER).filter(|_| !status.is_success());
            let retry = retry.and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok());
            if remote && !status.is_success() {
                let detail = tokio::time::timeout(FIRST_RESPONSE, up.json::<Value>()).await.ok().and_then(Result::ok);
                t.fail("upstream rejected inference request");
                t.finish();
                let mut resp = remote_rejection(status, detail.as_ref());
                if let Some(v) = retry {
                    resp.headers_mut().insert(header::RETRY_AFTER, v);
                }
                return resp;
            }
            let ct = up
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok())
                .unwrap_or(HeaderValue::from_static("application/json"));
            let content_type = ct.to_str().unwrap_or("");
            if remote && !content_type.contains("event-stream") {
                let Ok(Ok(value)) = tokio::time::timeout(FIRST_RESPONSE, up.json::<Value>()).await else {
                    t.fail("invalid engine response");
                    t.finish();
                    return err(StatusCode::SERVICE_UNAVAILABLE, "invalid engine response");
                };
                if engine_error(&value) {
                    t.fail("inference request failed");
                    t.finish();
                    return err(StatusCode::SERVICE_UNAVAILABLE, "inference request failed");
                }
                t.observe(&value);
                t.finish();
                return (status, [(header::CACHE_CONTROL, "no-store")], Json(value)).into_response();
            }
            let mut tap = monitor::BodyTap::new(content_type);
            let mut filter = (hide_usage && content_type.contains("event-stream")).then(HideUsage::default);
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
            tokio::spawn(async move {
                let mut s = up.bytes_stream();
                let mut pending = Vec::new();
                loop {
                    let part = tokio::select! {
                        _ = tx.closed() => return,
                        part = tokio::time::timeout(idle, s.next()) => part,
                    };
                    let Ok(part) = part else {
                        // Drop the connection, so the client doesn't take a cut-off answer for a whole one.
                        t.fail(idle_message(idle));
                        let _ = tx.send(Err(std::io::Error::other(idle_message(idle)))).await;
                        tap.end(&mut t);
                        t.finish();
                        return;
                    };
                    let Some(part) = part else { break };
                    match part {
                        Ok(b) => {
                            tap.feed(&b, &mut t);
                            let b = if remote {
                                let mut output = Vec::new();
                                for part in b.split_inclusive(|byte| *byte == b'\n') {
                                    pending.extend_from_slice(part);
                                    if part.ends_with(b"\n") {
                                        public_event(&pending, &mut output);
                                        pending.clear();
                                    }
                                }
                                Bytes::from(output)
                            } else {
                                b
                            };
                            let b = match &mut filter {
                                Some(filter) => Bytes::from(filter.feed(&b)),
                                None => b,
                            };
                            if b.is_empty() {
                                continue;
                            }
                            // The client went away: dropping the tracker records the request as stopped.
                            if tx.send(Ok(b)).await.is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            t.fail(format!("engine stream broke: {e}"));
                            let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                            break;
                        }
                    }
                }
                let mut rest = Vec::new();
                if !pending.is_empty() {
                    public_event(&pending, &mut rest);
                }
                if let Some(mut filter) = filter {
                    rest = filter.feed(&rest);
                    rest.extend(filter.end());
                }
                if !rest.is_empty() {
                    let _ = tx.send(Ok(rest.into())).await;
                }
                tap.end(&mut t);
                t.finish();
            });
            let mut resp = Response::new(Body::from_stream(response_stream(rx, lease)));
            *resp.status_mut() = status;
            resp.headers_mut().insert(header::CONTENT_TYPE, ct);
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            if let Some(v) = retry {
                resp.headers_mut().insert(header::RETRY_AFTER, v);
            }
            resp
        }
    }
}

// ---------------------------------------------------------------- Ollama style

fn rfc3339_now() -> String {
    rfc3339(crate::manager::now())
}

fn rfc3339(secs: u64) -> String {
    let secs = secs as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn ollama_details(entry: Option<&crate::detect::CatalogEntry>) -> Value {
    let gguf = entry.and_then(|e| e.gguf.as_ref());
    json!({
        "format": entry.map(Manager::format_of).unwrap_or("unknown"),
        "family": gguf.and_then(|g| g.architecture.as_deref()).unwrap_or_default(),
        "parameter_size": gguf.and_then(|g| g.size_label.as_deref()).unwrap_or_default(),
        "quantization_level": entry.and_then(|e| e.quant.as_deref()).unwrap_or_default(),
    })
}

async fn ollama_tags(State(mgr): State<Shared>, remote: bool) -> Response {
    let catalog = mgr.catalog.read().await.clone();
    let mut models = Vec::new();
    for (id, _, model) in visible_models(&mgr, remote).await {
        let e = catalog.iter().find(|e| e.id == id);
        let details = ollama_details(e);
        // Clients cache /api/show by digest. Invalidate it on a context or
        // template change without reading the model weights during discovery.
        let metadata = json!([id, details, model.context, model.reasoning, model.vision]);
        let digest: String = Sha256::digest(metadata.to_string().as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        models.push(json!({
            "name": id, "model": id, "modified_at": rfc3339_now(),
            "size": e.map(|e| e.size_bytes).unwrap_or(0), "digest": digest,
            "details": details
        }));
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({"models": models}))).into_response()
}

async fn ollama_ps(State(mgr): State<Shared>, remote: bool) -> Response {
    let visible = if remote { Some(sharing::visible(&mgr).await) } else { None };
    let mut models = Vec::new();
    let instances: Vec<_> = mgr.instances.read().await.values().cloned().collect();
    for i in instances {
        if visible.as_ref().is_some_and(|list| !list.iter().any(|(id, _, _)| *id == i.model_id)) {
            continue;
        }
        if *i.state.read().await == InstanceState::Ready {
            let mut model = json!({"name": i.model_id, "model": i.model_id});
            if !remote {
                model["size"] = json!(i.est_memory_bytes);
                model["size_vram"] = json!(i.est_memory_bytes);
                model["expires_at"] = json!(residency::expires_at(&mgr, &i).await);
            }
            models.push(model);
        }
    }
    Json(json!({"models": models})).into_response()
}

// Ollama clients read `error` as a string, unlike the OpenAI-style object.
async fn ollama_error(resp: Response) -> Response {
    let status = resp.status();
    if status.is_success() {
        return resp;
    }
    let retry: Vec<_> = ["retry-after", "x-should-retry"].into_iter().filter_map(|h| Some((h, resp.headers().get(h)?.clone()))).collect();
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap_or_default();
    let message = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| status.canonical_reason().unwrap_or("request failed").to_lowercase());
    let mut resp = (status, Json(json!({ "error": message }))).into_response();
    for (name, value) in retry {
        resp.headers_mut().insert(name, value);
    }
    resp
}

async fn ollama_show(State(mgr): State<Shared>, remote: bool, body: Bytes) -> Response {
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("body is not JSON: {e}")),
    };
    let name = &mgr.resolve_id(v["model"].as_str().or(v["name"].as_str()).unwrap_or_default()).await;
    let model = if remote {
        let Some((_, model)) = sharing::approved(&mgr, name).await else {
            return err(StatusCode::NOT_FOUND, "model not available");
        };
        model
    } else {
        if mgr.entry(name).await.is_none() && !mgr.instances.read().await.contains_key(name) {
            return err(StatusCode::NOT_FOUND, format!("model '{name}' not found"));
        }
        clients::local_model(&mgr, name, "", Client::OpenCode).await
    };
    let mut capabilities = vec!["completion"];
    if model.supports_tools() {
        capabilities.push("tools");
    }
    if model.vision == Some(true) {
        capabilities.push("vision");
    }
    if model.reasoning.is_some() {
        capabilities.push("thinking");
    }
    let mut info = json!({});
    if let Some(context) = model.context.filter(|&n| n > 0) {
        info["general.context_length"] = json!(context);
    }
    let mut show = json!({
        "modelfile": "", "parameters": "", "template": "",
        "details": ollama_details(mgr.entry(name).await.as_ref()),
        "model_info": info,
        "capabilities": capabilities
    });
    if let Some(thinking) = model.reasoning.as_ref().and_then(|r| r.ollama_thinking()) {
        show["thinking"] = thinking;
    }
    Json(show).into_response()
}

/// Ollama `options` that map onto request fields of the OpenAI body.
const OLLAMA_SAMPLING: [(&str, &str); 10] = [
    ("temperature", "temperature"),
    ("top_p", "top_p"),
    ("top_k", "top_k"),
    ("min_p", "min_p"),
    ("seed", "seed"),
    ("stop", "stop"),
    ("num_predict", "max_tokens"),
    ("repeat_penalty", "repeat_penalty"),
    ("presence_penalty", "presence_penalty"),
    ("frequency_penalty", "frequency_penalty"),
];

/// Ollama `options` that only matter when Ollama itself loads a model. Clients such
/// as Open WebUI and Continue send them by default. The engine's own launch
/// parameters decide these here, so they are ignored rather than rejected.
const OLLAMA_LOAD_OPTIONS: [&str; 12] = [
    "num_ctx",
    "num_gpu",
    "num_thread",
    "num_batch",
    "num_keep",
    "main_gpu",
    "low_vram",
    "use_mmap",
    "use_mlock",
    "numa",
    "f16_kv",
    "vocab_only",
];

fn ollama_to_openai(v: &Value, generate: bool) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if generate {
        if let Some(s) = v["system"].as_str() {
            messages.push(json!({"role": "system", "content": s}));
        }
        let mut content = vec![json!({"type": "text", "text": v["prompt"].as_str().unwrap_or("")})];
        for img in v["images"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            content.push(json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{img}")}}));
        }
        messages
            .push(json!({"role": "user", "content": if content.len() == 1 { content[0]["text"].clone() } else { Value::Array(content) }}));
    } else {
        for m in v["messages"].as_array().into_iter().flatten() {
            let mut out = m.clone();
            if let Some(imgs) = m["images"].as_array() {
                let mut parts = vec![json!({"type": "text", "text": m["content"].as_str().unwrap_or("")})];
                for img in imgs.iter().filter_map(Value::as_str) {
                    parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{img}")}}));
                }
                out["content"] = Value::Array(parts);
                if let Some(o) = out.as_object_mut() {
                    o.remove("images");
                }
            }
            // Ollama sends tool-call arguments as objects; OpenAI wants strings.
            if let Some(calls) = out.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for (i, c) in calls.iter_mut().enumerate() {
                    if c["function"]["arguments"].is_object() {
                        c["function"]["arguments"] = Value::String(c["function"]["arguments"].to_string());
                    }
                    if c["id"].is_null() {
                        c["id"] = json!(format!("call_{i}"));
                    }
                    c["type"] = json!("function");
                }
            }
            messages.push(out);
        }
    }
    let mut body = json!({
        "model": v["model"],
        "messages": messages,
        "stream": v["stream"].as_bool().unwrap_or(true),
    });
    let o = &v["options"];
    for (from, to) in OLLAMA_SAMPLING {
        if !o[from].is_null() {
            body[to] = o[from].clone();
        }
    }
    if !v["tools"].is_null() {
        body["tools"] = v["tools"].clone();
    }
    match &v["format"] {
        Value::String(s) if s == "json" => body["response_format"] = json!({"type": "json_object"}),
        f @ Value::Object(_) => body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "output", "schema": f}}),
        _ => {}
    }
    if body["stream"] == json!(true) {
        body["stream_options"] = json!({"include_usage": true});
    }
    body
}

fn tool_calls_to_ollama(calls: &[Value]) -> Vec<Value> {
    calls
        .iter()
        .map(|c| {
            let args = c["function"]["arguments"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(json!({}));
            json!({"function": {"name": c["function"]["name"], "arguments": args}})
        })
        .collect()
}

async fn ollama_chat(State(mgr): State<Shared>, remote: bool, body: Bytes, generate: bool) -> Response {
    let mut v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("body is not JSON: {e}")),
    };
    let model = v["model"].as_str().unwrap_or_default().to_string();
    let think = v.as_object_mut().and_then(|o| o.remove("think"));
    let keep = residency::KeepFields::take(&mut v);
    if remote && !inference_fields(&v, false) {
        return err(StatusCode::BAD_REQUEST, "unsupported inference parameters");
    }
    if residency::without_prompt(&v, generate) {
        return residency::load_or_unload(&mgr, remote, &model, keep, generate).await;
    }
    let mut oa = ollama_to_openai(&v, generate);
    match think {
        None | Some(Value::Null) => {}
        Some(Value::Bool(on)) => oa["chat_template_kwargs"] = json!({"enable_thinking":on}),
        Some(Value::String(level)) => oa["reasoning_effort"] = Value::String(level),
        Some(_) => return err(StatusCode::BAD_REQUEST, "invalid think option"),
    }
    let arrived = monitor::now_ms();
    let path = if generate { "/api/generate" } else { "/api/chat" };
    let stream = oa["stream"].as_bool().unwrap_or(true);
    let inst = match chat_instance(&mgr, &model, remote, &mut oa, true).await {
        Ok(i) => i,
        Err(e) => return crate::requests::refused(&mgr, &model, "ollama", path, stream, arrived, request_error(e, remote)).await,
    };
    keep.apply(&mgr, &inst, remote, &mut Value::Null);
    if let Some(obj) = oa.as_object_mut() {
        mgr.profile(&inst.model_id).await.sampling.apply(obj);
    }
    oa["model"] = Value::String(inst.upstream_model.read().await.clone());
    let mut req = mgr.http.post(format!("{}/chat/completions", inst.base_url)).json(&oa);
    let idle = mgr.stream_idle_timeout().await;
    if let Some(k) = &inst.api_key {
        req = req.bearer_auth(k);
    }
    let started = Instant::now();
    let mut t = inst.monitor.begin("ollama", path, stream);
    t.estimate_prompt(&oa);
    t.set_log_mark(inst.logs.total());
    let up = match send_within(req).await {
        Ok(r) => r,
        Err(e) => {
            t.fail(format!("engine did not answer: {e}"));
            t.finish();
            if remote {
                return err(StatusCode::SERVICE_UNAVAILABLE, "engine unavailable");
            }
            return err(StatusCode::BAD_GATEWAY, format!("engine did not answer: {e}"));
        }
    };
    t.set_status(up.status().as_u16());
    if !up.status().is_success() {
        let st = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let text = tokio::time::timeout(FIRST_RESPONSE, up.text()).await.ok().and_then(Result::ok).unwrap_or_default();
        let detail = serde_json::from_str(&text).ok();
        let message = monitor::error_text(detail.as_ref(), text.as_bytes());
        t.fail(message.clone());
        t.finish();
        return if remote { remote_rejection(st, detail.as_ref()) } else { err(st, message) };
    }
    let field = if generate { "response" } else { "message" };
    let wrap = move |text: &str| -> Value {
        if generate {
            Value::String(text.to_string())
        } else {
            json!({"role": "assistant", "content": text})
        }
    };

    if !stream {
        let r: Value = match tokio::time::timeout(FIRST_RESPONSE, up.json())
            .await
            .map_err(|_| idle_message(FIRST_RESPONSE))
            .and_then(|r| r.map_err(|e| e.to_string()))
        {
            Ok(r) => r,
            Err(e) => {
                t.fail(format!("engine answer is not JSON: {e}"));
                t.finish();
                if remote {
                    return err(StatusCode::SERVICE_UNAVAILABLE, "engine unavailable");
                }
                return err(StatusCode::BAD_GATEWAY, e);
            }
        };
        if remote && engine_error(&r) {
            t.fail("inference request failed");
            t.finish();
            return err(StatusCode::SERVICE_UNAVAILABLE, "inference request failed");
        }
        t.observe(&r);
        t.finish();
        let msg = &r["choices"][0]["message"];
        let mut out = json!({
            "model": model, "created_at": rfc3339_now(), "done": true,
            "done_reason": r["choices"][0]["finish_reason"].as_str().unwrap_or("stop"),
            "total_duration": started.elapsed().as_nanos() as u64,
            "prompt_eval_count": r["usage"]["prompt_tokens"], "eval_count": r["usage"]["completion_tokens"],
        });
        out[field] = wrap(msg["content"].as_str().unwrap_or(""));
        if let Some(t) = msg["reasoning_content"].as_str() {
            let target = if generate { &mut out } else { &mut out["message"] };
            target["thinking"] = json!(t);
        }
        if !generate {
            if let Some(calls) = msg["tool_calls"].as_array() {
                out["message"]["tool_calls"] = Value::Array(tool_calls_to_ollama(calls));
            }
        }
        return Json(out).into_response();
    }

    // Streaming: OpenAI server-sent events -> Ollama newline-delimited JSON.
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    tokio::spawn(async move {
        let mut s = up.bytes_stream();
        let mut buf = Vec::new();
        let mut usage = Value::Null;
        let mut finish = "stop".to_string();
        let mut calls: Vec<Value> = Vec::new();
        let send = |v: Value| {
            let mut line = v.to_string();
            line.push('\n');
            Ok::<Bytes, std::io::Error>(Bytes::from(line))
        };
        'outer: loop {
            let part = tokio::select! {
                _ = tx.closed() => return,
                part = tokio::time::timeout(idle, s.next()) => part,
            };
            let Ok(part) = part else {
                t.fail(idle_message(idle));
                t.finish();
                let _ = tx.send(send(json!({"error":"inference request failed"}))).await;
                return;
            };
            let Some(part) = part else { break };
            let part = match part {
                Ok(p) => p,
                Err(e) => {
                    // Do not end a truncated answer with done:true.
                    t.fail(format!("engine stream broke: {e}"));
                    t.finish();
                    let _ = tx.send(send(json!({"error":"inference request failed"}))).await;
                    return;
                }
            };
            buf.extend_from_slice(&part);
            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let Some(data) = line.trim_ascii().strip_prefix(b"data:") else { continue };
                let data = data.trim_ascii();
                if data == b"[DONE]" {
                    break 'outer;
                }
                let Ok(ev) = serde_json::from_slice::<Value>(data) else { continue };
                if engine_error(&ev) {
                    t.fail("inference request failed");
                    t.finish();
                    let _ = tx.send(send(json!({"error":"inference request failed"}))).await;
                    return;
                }
                t.observe(&ev);
                if ev["usage"].is_object() {
                    usage = ev["usage"].clone();
                }
                let ch = &ev["choices"][0];
                if let Some(f) = ch["finish_reason"].as_str() {
                    finish = f.to_string();
                }
                for tc in ch["delta"]["tool_calls"].as_array().into_iter().flatten() {
                    let idx = tc["index"].as_u64().unwrap_or(0) as usize;
                    while calls.len() <= idx {
                        calls.push(json!({"function": {"name": "", "arguments": ""}}));
                    }
                    if let Some(n) = tc["function"]["name"].as_str() {
                        calls[idx]["function"]["name"] = json!(n);
                    }
                    if let Some(a) = tc["function"]["arguments"].as_str() {
                        let prev = calls[idx]["function"]["arguments"].as_str().unwrap_or("").to_string();
                        calls[idx]["function"]["arguments"] = json!(prev + a);
                    }
                }
                let text = ch["delta"]["content"].as_str().unwrap_or("");
                let think = ch["delta"]["reasoning_content"].as_str().unwrap_or("");
                if text.is_empty() && think.is_empty() {
                    continue;
                }
                let mut out = json!({"model": model, "created_at": rfc3339_now(), "done": false});
                out[field] = wrap(text);
                if !think.is_empty() {
                    let target = if generate { &mut out } else { &mut out["message"] };
                    target["thinking"] = json!(think);
                }
                if tx.send(send(out)).await.is_err() {
                    return;
                }
            }
        }
        let mut last = json!({
            "model": model, "created_at": rfc3339_now(), "done": true, "done_reason": finish,
            "total_duration": started.elapsed().as_nanos() as u64,
            "prompt_eval_count": usage["prompt_tokens"], "eval_count": usage["completion_tokens"],
        });
        last[field] = wrap("");
        if !generate && !calls.is_empty() {
            last["message"]["tool_calls"] = Value::Array(tool_calls_to_ollama(&calls));
        }
        let _ = tx.send(send(last)).await;
        t.finish();
    });
    let stream = response_stream(rx, inst);
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-ndjson"));
    resp
}

// Keep the reservation until the client drains or drops the response, including
// bytes still queued after the upstream pump has finished.
fn response_stream(
    mut rx: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
    lease: RequestLease,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    futures_util::stream::poll_fn(move |cx| {
        let _keep_alive = &lease;
        rx.poll_recv(cx)
    })
}

// ---------------------------------------------------------------- management

async fn client_get(State(mgr): State<Shared>, Path(client): Path<Client>) -> Response {
    client_config(&mgr, client, Action::Preview).await
}

async fn export_plugin() -> Response {
    match crate::opencode::export_plugin() {
        Ok(path) => Json(json!({"path":path})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientBody {
    auto_sync: Option<bool>,
    takeover: Option<String>,
    target: Option<std::path::PathBuf>,
}

async fn client_put(State(mgr): State<Shared>, Path(client): Path<Client>, Json(body): Json<ClientBody>) -> Response {
    let action = match (body.auto_sync, body.takeover, body.target) {
        (Some(false), None, None) => Action::Disable,
        (Some(true) | None, None, target) => Action::Apply { target, enable: body.auto_sync == Some(true) },
        (None, Some(token), None) if matches!(client, Client::OpenCode) => Action::Takeover(token),
        _ => return err(StatusCode::UNPROCESSABLE_ENTITY, "invalid client action"),
    };
    client_config(&mgr, client, action).await
}

async fn client_config(mgr: &Manager, client: Client, action: Action) -> Response {
    let write = action.writes_client();
    match clients::configure(mgr, client, action).await {
        Ok(data) if write && data["state"] != "current" => err(StatusCode::CONFLICT, "client configuration cannot be updated safely"),
        Ok(data) => Json(data).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DatabaseBody {
    path: String,
}

async fn webui_database(State(mgr): State<Shared>, Json(body): Json<DatabaseBody>) -> Response {
    let path = (!body.path.is_empty()).then(|| body.path.into());
    match clients::select_database(&mgr, path).await {
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, e.to_string()),
    }
}

async fn cindy_database(State(mgr): State<Shared>, Json(body): Json<DatabaseBody>) -> Response {
    let path = (!body.path.is_empty()).then(|| body.path.into());
    match clients::select_cindy_database(&mgr, path).await {
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CindyTarget {
    /// The database the user confirmed.
    target: std::path::PathBuf,
}

async fn cindy_entry(State(mgr): State<Shared>, change: clients::CindyEntry, Json(body): Json<CindyTarget>) -> Response {
    match clients::cindy_entry(&mgr, change, body.target).await {
        Ok(data) => Json(data).into_response(),
        Err(e) if clients::is_busy(&e) => coded(StatusCode::CONFLICT, "client_busy", "Cindy is writing to its database; try again"),
        Err(e) => match e.downcast_ref::<crate::cindy::Refused>() {
            Some(refused) => coded(StatusCode::CONFLICT, refused.code(), &refused.to_string()),
            None => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
    }
}

// The sidebar polls this more often than the full status and model catalog.
async fn system_memory(State(mgr): State<Shared>) -> impl IntoResponse {
    let total = mgr.hardware.total_memory_bytes;
    let used = crate::detect::hardware::used_memory().filter(|&v| total > 0 && v <= total);
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({ "used_bytes": used, "total_bytes": total })))
}

async fn sharing_get(State(mgr): State<Shared>) -> Response {
    let choices = sharing::candidates(&mgr).await;
    let port = mgr.config.read().await.gateway_port;
    let firewall = crate::firewall::state(port).await;
    let mut state = mgr.sharing.lock().await;
    state.ready(&mgr.config_dir);
    Json(state.status(&choices, port, firewall)).into_response()
}

async fn sharing_put(State(mgr): State<Shared>, Json(update): Json<sharing::Update>) -> Response {
    let _guard = mgr.load_lock.lock().await;
    let choices = sharing::candidates(&mgr).await;
    let port = mgr.config.read().await.gateway_port;
    let mut state = mgr.sharing.lock().await;
    if state.update(&mgr.config_dir, update, &choices).is_err() {
        return err(StatusCode::CONFLICT, "cannot update sharing; check selected models, key and configuration");
    }
    state.refresh(&mgr).await;
    Json(state.status(&choices, port, crate::firewall::state(port).await)).into_response()
}

async fn device_edit(State(mgr): State<Shared>, id: Option<String>, edit: Option<sharing::DeviceEdit>) -> Response {
    let _guard = mgr.load_lock.lock().await;
    let choices = if edit.is_some() { sharing::candidates(&mgr).await } else { Default::default() };
    let mut state = mgr.sharing.lock().await;
    match state.edit_device(&mgr.config_dir, id, edit, &choices) {
        Ok(data) => Json(data).into_response(),
        Err(_) => err(StatusCode::CONFLICT, "check device name, sharing and model selection"),
    }
}

async fn pairing_get(State(mgr): State<Shared>) -> Response {
    Json(mgr.sharing.lock().await.pairing()).into_response()
}

async fn pairing_start(State(mgr): State<Shared>, Json(edit): Json<sharing::DeviceEdit>) -> Response {
    let _guard = mgr.load_lock.lock().await;
    let choices = sharing::candidates(&mgr).await;
    match mgr.sharing.lock().await.start_pairing(&mgr.config_dir, edit, &choices) {
        Ok(data) => Json(data).into_response(),
        Err(_) => err(StatusCode::CONFLICT, "check device name, sharing and model selection"),
    }
}

#[derive(Deserialize)]
struct PairingCancel {
    #[serde(default)]
    id: Option<String>,
}

async fn pairing_cancel(State(mgr): State<Shared>, Json(body): Json<PairingCancel>) -> Response {
    mgr.sharing.lock().await.cancel_pairing(body.id.as_deref());
    Json(json!({"ok": true})).into_response()
}

async fn sharing_key(State(mgr): State<Shared>, rotate: bool) -> Response {
    let response = match mgr.sharing.lock().await.reveal(&mgr.config_dir, rotate) {
        Ok(key) => Json(json!({"key":key})).into_response(),
        Err(_) => err(StatusCode::CONFLICT, "key unavailable"),
    };
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Recovery {
    Restore,
    Reset,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoverBody {
    name: String,
    action: Recovery,
}

async fn config_recover(State(mgr): State<Shared>, Json(body): Json<RecoverBody>) -> Response {
    let _settings = mgr.settings_lock.lock().await;
    let _clients = mgr.client_lock.lock().await;
    let mut profiles = mgr.profiles.write().await;
    let mut sharing = mgr.sharing.lock().await;
    if let Err(e) = config::recover(&mgr.config_dir, &body.name, matches!(body.action, Recovery::Restore)) {
        return err(StatusCode::CONFLICT, e.to_string());
    }
    if body.name == "sharing.json" {
        *sharing = sharing::Sharing::read(&mgr.config_dir);
    }
    if let Err(e) = sharing.pause_after_repair(&mgr.config_dir, body.name == "sharing.json") {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    drop(sharing);
    if body.name == "profiles.json" {
        match config::load_profiles(&mgr.config_dir) {
            Ok(p) => *profiles = p,
            Err(e) => return err(StatusCode::CONFLICT, e.to_string()),
        }
    }
    drop(profiles);
    if body.name == "settings.json" {
        if let Err(e) = mgr.reload_config().await {
            return err(StatusCode::CONFLICT, e.to_string());
        }
        mgr.rescan().await;
    }
    status(State(mgr.clone())).await
}

// Fixed directory and executable, never a path supplied by the request.
async fn config_open(State(mgr): State<Shared>) -> Response {
    open_directory(&mgr.config_dir).await
}

async fn opencode_open() -> Response {
    match crate::opencode::config_dir() {
        Ok(dir) if dir.is_dir() => open_directory(&dir).await,
        _ => err(StatusCode::NOT_FOUND, "OpenCode configuration directory not found"),
    }
}

async fn open_directory(dir: &std::path::Path) -> Response {
    #[cfg(target_os = "macos")]
    let opener = "/usr/bin/open";
    #[cfg(windows)]
    let opener = "explorer.exe";
    #[cfg(not(any(target_os = "macos", windows)))]
    let opener = "xdg-open";
    match tokio::process::Command::new(opener).arg(dir).status().await {
        Ok(s) if s.success() => Json(json!({"ok":true})).into_response(),
        _ => err(StatusCode::INTERNAL_SERVER_ERROR, "cannot open config directory"),
    }
}

async fn check_updates() -> Response {
    match tokio::time::timeout(Duration::from_secs(15), crate::updates::check()).await {
        Ok(Ok(update)) => Json(json!({ "update": update })).into_response(),
        _ => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": {"code": "update_check_failed", "message": "Could not check GitHub releases."}})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    /// For clients that can't set `Last-Event-ID` (a fresh `EventSource`).
    last_id: Option<String>,
}

fn sse_event(e: &crate::events::Event) -> axum::response::sse::Event {
    axum::response::sse::Event::default().id(e.id.clone()).json_data(e).unwrap_or_default()
}

/// A synthetic event: sent to one client, not kept for replay.
fn sse_notice(mgr: &Manager, id: &str, code: &'static str, message: &str) -> axum::response::sse::Event {
    let e = crate::events::Event {
        id: id.to_owned(),
        seq: 0,
        at_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64),
        code,
        message: message.to_owned(),
        model_id: None,
        reason: None,
        job_id: None,
        data: Some(json!({"boot": mgr.events.boot(), "version": env!("CARGO_PKG_VERSION"), "api_version": crate::API_VERSION})),
    };
    sse_event(&e)
}

/// `GET /lmm/events`: server-sent events. Starts with `connected`, then what the
/// client missed since `Last-Event-ID` (or one `resync`), then live events.
async fn events(State(mgr): State<Shared>, headers: HeaderMap, Query(q): Query<EventsQuery>) -> Response {
    use axum::response::sse::{KeepAlive, Sse};
    use tokio::sync::broadcast::error::RecvError;

    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok()).map(str::to_owned).or(q.last_id);
    let (replay, rx, newest) = mgr.events.resume(last.as_deref());
    let mut first = vec![sse_notice(&mgr, &newest, "connected", "event stream connected")];
    match replay {
        Replay::Missed(list) => first.extend(list.iter().map(|e| sse_event(e))),
        Replay::Resync => first.push(sse_notice(&mgr, &newest, "resync", "some events were missed; read the state again")),
    }
    let live = futures_util::stream::unfold((rx, mgr.clone()), |(mut rx, mgr)| async move {
        let item = match rx.recv().await {
            Ok(e) => sse_event(&e),
            Err(RecvError::Lagged(_)) => sse_notice(&mgr, &mgr.events.last_id(), "resync", "some events were missed; read the state again"),
            Err(RecvError::Closed) => return None,
        };
        Some((item, (rx, mgr)))
    });
    let closing = mgr.clone();
    let stream = futures_util::stream::iter(first)
        .chain(live)
        .map(Ok::<_, std::convert::Infallible>)
        .take_until(async move { closing.events.closed().await });
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

/// `GET /lmm/events/recent`: the kept events, oldest first.
async fn events_recent(State(mgr): State<Shared>) -> Response {
    Json(json!({"last_id": mgr.events.last_id(), "events": mgr.events.recent().iter().map(|e| &**e).collect::<Vec<_>>()})).into_response()
}

async fn status(State(mgr): State<Shared>) -> Response {
    let cfg = mgr.config.read().await.clone();
    let measured = mgr.memory_measured().await;
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": crate::API_VERSION,
        "hardware": mgr.hardware,
        "gateway": {
            "openai_base_url": cfg.local_openai_url(),
            "ollama_base_url": format!("http://127.0.0.1:{}", cfg.gateway_port),
            "auth_required": cfg.api_key.as_deref().is_some_and(|k| !k.is_empty()),
            "auto_load": cfg.auto_load,
        },
        "memory": {
            "budget_bytes": mgr.memory_budget().await,
            "in_use_bytes": mgr.memory_in_use().await,
            "measured_bytes": measured.0,
            "measured_models": measured.1,
            "measured_mapped_bytes": measured.2,
            "available_bytes": crate::detect::hardware::available_memory(),
            "total_bytes": mgr.hardware.total_memory_bytes,
            "other_programs": mgr.other_programs().await,
            "other_programs_counted": cfg.count_other_programs,
        },
        "max_loaded_models": cfg.max_loaded_models,
        "auto_load": cfg.auto_load,
        "residency": cfg.residency,
        "warnings": mgr.system_warnings().await,
        "engines": *mgr.engine_status.read().await,
        "discovered": *mgr.discovered.read().await,
        "running_servers": *mgr.running_found.read().await,
        "config_dir": mgr.config_dir,
        "config_issues": config::issues(&mgr.config_dir),
        "config_schema": {"version": config::CONFIG_SCHEMA_VERSION, "newer": config::written_by_newer(&mgr.config_dir, &cfg)},
        "ui": cfg.ui,
        "desktop": {"notify_failures": cfg.desktop.failures(), "notify_tuning": cfg.desktop.tuning()},
        "legacy_bind": !matches!(cfg.bind.as_str(),"127.0.0.1"|"localhost"|"::1"|"[::1]") && !mgr.config_dir.join("sharing.json").exists(),
    }))
    .into_response()
}

async fn rescan(State(mgr): State<Shared>) -> Response {
    let _settings = mgr.settings_lock.lock().await;
    mgr.rescan().await;
    status(State(mgr.clone())).await
}

async fn model_dirs(State(mgr): State<Shared>) -> Response {
    Json(json!({"folders": *mgr.folders.read().await})).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FolderAction {
    Add,
    Remove,
    Pause,
    Resume,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderEdit {
    action: FolderAction,
    path: String,
}

fn folder_error(code: &str) -> Response {
    let message = match code {
        "absolute_path" => "Enter an absolute path or a path starting with ~/.",
        "missing" => "The directory does not exist.",
        "not_directory" => "The path is not a directory.",
        "permission" => "Permission denied while reading the directory.",
        "duplicate" => "This directory is already in the scan list.",
        "in_use" => "Unload the affected models before changing the scan list.",
        "stale" => "The scan list has changed. Refresh it and try again.",
        "save_failed" => "Could not save settings.json.",
        "repair_settings" => "Repair settings.json before changing the scan list.",
        _ => "Could not read the directory.",
    };
    (StatusCode::CONFLICT, Json(json!({"error": {"type": "folder_error", "code": code, "message": message}}))).into_response()
}

async fn edit_model_dir(State(mgr): State<Shared>, Json(edit): Json<FolderEdit>) -> Response {
    use crate::detect::models::folder_error as io_error;
    use FolderAction::*;
    let _settings = mgr.settings_lock.lock().await;
    let Ok(mut settings) = config::load_settings(&mgr.config_dir) else {
        return folder_error("repair_settings");
    };
    let mut cfg = mgr.config.read().await.clone();
    let path = std::path::PathBuf::from(&edit.path);
    let folders = &mut settings.folders;
    match edit.action {
        Add => {
            let input = expand_home(&edit.path);
            if !input.is_absolute() {
                return folder_error("absolute_path");
            }
            let roots = mgr.folders.read().await.clone();
            let checked = tokio::task::spawn_blocking(move || {
                let canonical = input.canonicalize().map_err(|e| io_error(&e))?;
                std::fs::read_dir(&canonical).map_err(|e| io_error(&e))?;
                if roots.iter().any(|root| root.path.canonicalize().is_ok_and(|p| p == canonical)) {
                    return Err("duplicate");
                }
                Ok(input)
            })
            .await;
            match checked {
                Ok(Ok(input)) => folders.added.push(input),
                Ok(Err(code)) => return folder_error(code),
                Err(_) => return folder_error("unreadable"),
            }
        }
        Remove if folders.added.contains(&path) => folders.added.retain(|p| p != &path),
        Pause if cfg.model_dirs.contains(&path) && !folders.paused.contains(&path) => folders.paused.push(path),
        Resume if folders.paused.contains(&path) => folders.paused.retain(|p| p != &path),
        _ => return folder_error("stale"),
    }

    // Scan before committing. A large folder must not block existing inference.
    cfg.folders.clone_from(folders);
    let engines = mgr.engines.read().await.clone();
    let Ok((mut catalog, reports)) = Manager::scan_catalog(&cfg, &engines).await else {
        return folder_error("unreadable");
    };
    let ids_guard = mgr.ids_lock.lock().await;
    let ids = mgr.settle_ids(&mut catalog).await;
    {
        let _load = mgr.load_lock.lock().await;
        let active: Vec<_> = mgr.instances.read().await.values().filter(|i| i.managed).cloned().collect();
        let mut current = mgr.catalog.write().await;
        for instance in active {
            let old = current.iter().find(|e| e.id == instance.model_id);
            let next = catalog.iter().find(|e| e.id == instance.model_id);
            if old.map(|e| &e.path) != next.map(|e| &e.path) {
                return folder_error("in_use");
            }
        }
        if config::save_settings(&mgr.config_dir, &settings).is_err() {
            return folder_error("save_failed");
        }
        *current = catalog;
        drop(current);
        mgr.commit_ids(ids).await;
        drop(ids_guard);
        *mgr.folders.write().await = reports;
        mgr.config.write().await.folders.clone_from(&cfg.folders);
    }
    let found = mgr.running_found.read().await.clone();
    mgr.attach_external(&cfg, &found).await;
    mgr.clients_changed.notify_one();
    mgr.events.emit(Draft::new("models_changed", "model folders changed").reason("folders"));
    model_dirs(State(mgr.clone())).await
}

async fn engines_list(State(mgr): State<Shared>) -> Response {
    let installed: Vec<Value> = mgr.engines.read().await.iter().map(|e| serde_json::to_value(e).unwrap_or(Value::Null)).collect();
    Json(json!({
        "status": *mgr.engine_status.read().await,
        "installed": installed,
        "discovered": *mgr.discovered.read().await,
    }))
    .into_response()
}

/// Goes online, so only when the user asks for it.
async fn engines_check_updates(State(mgr): State<Shared>) -> Response {
    let installed: Vec<_> = mgr
        .engines
        .read()
        .await
        .iter()
        .filter_map(|e| {
            let releases = e.manifest.releases.clone()?;
            Some(crate::engine_updates::Installed { id: e.id().to_owned(), version: e.version.clone(), releases })
        })
        .collect();
    let engines = crate::engine_updates::check(&installed).await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    Json(json!({ "engines": engines, "checked_at_ms": now })).into_response()
}

#[derive(Deserialize)]
struct ManifestBody {
    toml: String,
}

async fn engine_validate(Json(b): Json<ManifestBody>) -> Response {
    match engine::validate_manifest(&b.toml) {
        Ok(m) => Json(json!({"ok": true, "manifest": m})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

/// Body of the wizard's compose, test and save calls: a manifest as TOML text, or as JSON
/// (the wizard's form), and optionally the program file the user picked.
#[derive(Deserialize, Default)]
struct WizardBody {
    #[serde(default)]
    toml: Option<String>,
    #[serde(default)]
    manifest: Option<Value>,
    /// Program file. On save: a path sets it, "" clears it, absent keeps what was set.
    #[serde(default)]
    program_path: Option<String>,
    /// Catalog id of a model to start in the test.
    #[serde(default)]
    model_id: Option<String>,
    /// When editing: the id the engine had before (its old file is removed if the id changed).
    #[serde(default)]
    replaces: Option<String>,
}

impl WizardBody {
    /// The manifest and the exact TOML text that would be saved.
    fn resolve(&self) -> anyhow::Result<(engine::EngineManifest, String)> {
        let text = match (&self.toml, &self.manifest) {
            (Some(t), _) if !t.trim().is_empty() => t.clone(),
            (_, Some(v)) => {
                let m: engine::EngineManifest =
                    serde_json::from_value(v.clone()).map_err(|e| anyhow::anyhow!("manifest fields are not valid: {e}"))?;
                crate::wizard::manifest_toml(&m)?
            }
            _ => anyhow::bail!("send toml or manifest"),
        };
        let m = engine::validate_manifest(&text)?;
        Ok((m, text))
    }
    fn program(&self) -> Option<std::path::PathBuf> {
        self.program_path.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(crate::engine::expand_home)
    }
}

fn builtin_ids() -> Vec<String> {
    engine::BUILTIN.iter().filter_map(|(_, t)| toml::from_str::<engine::EngineManifest>(t).ok()).map(|m| m.id).collect()
}

async fn engine_presets() -> Response {
    Json(json!({"presets": crate::wizard::presets()})).into_response()
}

/// Turns the wizard's form into a manifest and checks it, without saving anything.
async fn engine_compose(Json(b): Json<WizardBody>) -> Response {
    match b.resolve() {
        Ok((m, text)) => {
            let program = b.program();
            let notices = crate::wizard::notices(&m, program.as_deref(), &builtin_ids());
            let found = crate::wizard::locate(&m, program.as_deref()).ok().map(|l| l.program);
            Json(json!({"ok": true, "manifest": m, "toml": text, "notices": notices, "program_found": found})).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

/// Starts a test of an unsaved engine as a job (see wizard::test_engine).
async fn engine_test(State(mgr): State<Shared>, Json(b): Json<WizardBody>) -> Response {
    let (m, _) = match b.resolve() {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    let job = mgr.new_job("engine-test", b.model_id.as_deref().unwrap_or("")).await;
    let (mm, j, program, model) = (mgr.clone(), job.clone(), b.program(), b.model_id.clone().filter(|s| !s.is_empty()));
    tokio::spawn(async move {
        let r = crate::wizard::test_engine(mm.clone(), j.clone(), m, program, model).await;
        mm.job_finish(&j, r).await;
    });
    Json(json!({"job": job})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProgramPath {
    path: String,
}

/// A path preference must not shadow the built-in manifest with a user file.
async fn builtin_path(State(mgr): State<Shared>, Path(id): Path<String>, Json(body): Json<ProgramPath>) -> Response {
    let _settings = mgr.settings_lock.lock().await;
    let Some((manifest, _)) =
        engine::load_manifests(&mgr.config_dir).into_iter().find(|(m, source)| m.id == id && source == "builtin" && m.supported_here())
    else {
        return err(StatusCode::NOT_FOUND, "built-in engine unavailable");
    };
    let Ok(mut settings) = config::load_settings(&mgr.config_dir) else {
        return err(StatusCode::CONFLICT, "settings.json needs repair");
    };
    if body.path.is_empty() {
        settings.engine_paths.remove(&id);
    } else {
        let path = expand_home(&body.path);
        let Some(located) = engine::locate_engine(&manifest, Some(&path)) else {
            return err(StatusCode::BAD_REQUEST, "engine executable is missing");
        };
        if !path.is_absolute() || (located.runtime_dir.is_none() && path.file_stem() != Some(manifest.executable.as_ref())) {
            return err(StatusCode::BAD_REQUEST, "unexpected engine program");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !located.program.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
                return err(StatusCode::BAD_REQUEST, "engine is not executable");
            }
        }
        settings.engine_paths.insert(id, path);
    }
    if let Err(e) = config::save_settings(&mgr.config_dir, &settings) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = mgr.reload_config().await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    mgr.rescan().await;
    Json(json!({"ok":true})).into_response()
}

/// Saves an engine manifest to <config dir>/engines/<id>.toml (and the program path
/// to settings.json), then rescans.
async fn engine_install(State(mgr): State<Shared>, Json(b): Json<WizardBody>) -> Response {
    let (m, text) = match b.resolve() {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    if let Some(old) = b.replaces.as_deref().filter(|o| *o != m.id) {
        if engine_in_use(&mgr, old).await {
            return err(StatusCode::CONFLICT, format!("{old} is running a model; unload it first"));
        }
    }
    let _settings = mgr.settings_lock.lock().await;
    let mut s = match config::load_settings(&mgr.config_dir) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::CONFLICT, "settings.json needs repair"),
    };
    let dir = mgr.config_dir.join("engines");
    let target = dir.join(format!("{}.toml", m.id));
    // Other files declaring this id (or the id being replaced) would shadow or duplicate it.
    for (id, f) in engine::user_manifest_files(&mgr.config_dir) {
        if f != target && (id == m.id || Some(id.as_str()) == b.replaces.as_deref()) {
            let _ = std::fs::remove_file(&f);
        }
    }
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&target, &text)) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Some(old) = b.replaces.as_deref().filter(|o| *o != m.id) {
        // A renamed engine keeps its program unless the form set another.
        if let Some(p) = s.engine_paths.remove(old) {
            s.engine_paths.entry(m.id.clone()).or_insert(p);
        }
    }
    match (&b.program_path, b.program()) {
        (_, Some(p)) => {
            s.engine_paths.insert(m.id.clone(), p);
        }
        (Some(_), None) => {
            s.engine_paths.remove(&m.id);
        }
        (None, None) => {}
    }
    if let Err(e) = crate::config::save_settings(&mgr.config_dir, &s) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = mgr.reload_config().await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    mgr.rescan().await;
    engines_list(State(mgr.clone())).await
}

async fn engine_in_use(mgr: &Shared, id: &str) -> bool {
    mgr.instances.read().await.values().any(|i| i.managed && i.engine_id == id)
}

/// One engine's manifest for the wizard's edit view.
async fn engine_manifest(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    let Some((m, source)) = engine::load_manifests(&mgr.config_dir).into_iter().find(|(m, _)| m.id == id) else {
        return err(StatusCode::NOT_FOUND, format!("unknown engine {id}"));
    };
    let user_file = source != "builtin";
    let text = if user_file { std::fs::read_to_string(&source).ok() } else { None };
    let text = match text {
        Some(t) => t,
        None => engine::BUILTIN
            .iter()
            .find(|(_, t)| toml::from_str::<engine::EngineManifest>(t).map(|x| x.id == id).unwrap_or(false))
            .map(|(_, t)| t.to_string())
            .unwrap_or_default(),
    };
    let cfg = mgr.config.read().await;
    Json(json!({
        "id": id,
        "source": source,
        "user_file": user_file,
        "overrides_builtin": user_file && builtin_ids().contains(&id),
        "manifest": m,
        "toml": text,
        "program_path": cfg.engine_paths.get(&id),
        "in_use": engine_in_use(&mgr, &id).await,
    }))
    .into_response()
}

/// Removes an engine the user added (or their override of a built-in one).
async fn engine_delete(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    let files: Vec<_> = engine::user_manifest_files(&mgr.config_dir).into_iter().filter(|(i, _)| *i == id).collect();
    if files.is_empty() {
        return err(StatusCode::BAD_REQUEST, format!("{id} is built in and can't be removed"));
    }
    if engine_in_use(&mgr, &id).await {
        return err(StatusCode::CONFLICT, format!("{id} is running a model; unload it first"));
    }
    let _settings = mgr.settings_lock.lock().await;
    let mut s = match config::load_settings(&mgr.config_dir) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::CONFLICT, "settings.json needs repair"),
    };
    for (_, f) in files {
        if let Err(e) = std::fs::remove_file(&f) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("cannot remove {}: {e}", f.display()));
        }
    }
    if s.engine_paths.remove(&id).is_some() {
        if let Err(e) = config::save_settings(&mgr.config_dir, &s) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }
    if let Err(e) = mgr.reload_config().await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    mgr.rescan().await;
    engines_list(State(mgr.clone())).await
}

#[derive(Deserialize)]
struct RemoteBody {
    #[serde(default)]
    name: String,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
}

/// Servers the gateway forwards to: from config.toml and added in the app.
async fn remotes_list(State(mgr): State<Shared>) -> Response {
    let cfg = mgr.config.read().await.clone();
    let mine = config::load_settings(&mgr.config_dir).unwrap_or_default().remote_servers;
    let instances = mgr.instances.read().await.clone();
    let remotes = mgr.remotes.read().await;
    let rows: Vec<Value> = cfg
        .remote_servers
        .iter()
        .map(|r| {
            let base = r.base_url.trim_end_matches('/');
            let engine = format!("external:{}", r.name);
            let mut models: Vec<_> = instances.iter()
                .filter(|(_, i)| !i.managed && i.engine_id == engine && i.base_url == base)
                .map(|(id, _)| id).collect();
            models.sort();
            json!({
                "name": r.name, "base_url": r.base_url, "service_status": remotes.get(&r.name).map(|c| c.status),
                "lmm_catalog": remotes.get(&r.name).is_some_and(|c| c.manager), "has_key": r.api_key.as_deref().is_some_and(|k| !k.is_empty()),
                "api_version": remotes.get(&r.name).and_then(|c| c.api_version),
                "compatibility": remotes.get(&r.name).and_then(|c| c.api_version).map(crate::remote::compatibility),
                "source": if mine.iter().any(|m| m.name == r.name) { "app" } else { "config" },
                "models": models,
            })
        })
        .collect();
    Json(json!({"servers": rows, "found": *mgr.running_found.read().await})).into_response()
}

/// The gateway's own address would make it forward requests to itself.
async fn is_own_address(mgr: &Shared, base_url: &str) -> bool {
    let port = mgr.config.read().await.gateway_port;
    let Ok(u) = reqwest::Url::parse(base_url.trim()) else { return false };
    let host = u.host_str().unwrap_or("").trim_matches(['[', ']']);
    let local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0");
    let local = local || matches!(host.parse(), Ok(ip) if mgr.sharing.lock().await.is_own(ip));
    local && u.port_or_known_default() == Some(port)
}

async fn remote_test(State(mgr): State<Shared>, Json(b): Json<RemoteBody>) -> Response {
    if is_own_address(&mgr, &b.base_url).await {
        return err(StatusCode::BAD_REQUEST, "that is this app's own gateway address");
    }
    match crate::wizard::probe_remote(&mgr.http, &b.base_url, b.api_key.as_deref()).await {
        Ok((base, models, lmm_catalog)) => {
            Json(json!({"ok": true, "base_url": base, "models": models,"lmm_catalog":lmm_catalog})).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    }
}

/// Adds (or replaces, by name) a server in settings.json after checking that it answers.
async fn remote_add(State(mgr): State<Shared>, Json(b): Json<RemoteBody>) -> Response {
    let name = b.name.trim().to_string();
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "give the server a name");
    }
    if is_own_address(&mgr, &b.base_url).await {
        return err(StatusCode::BAD_REQUEST, "that is this app's own gateway address");
    }
    let (base, models, lmm_catalog) = match crate::wizard::probe_remote(&mgr.http, &b.base_url, b.api_key.as_deref()).await {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    };
    let api_key = b.api_key.filter(|k| !k.trim().is_empty());
    let server = crate::config::RemoteServer { name: name.clone(), base_url: base.clone(), api_key, lmm_catalog };
    if let Err(e) = save_remote(&mgr, server).await {
        return e;
    }
    Json(json!({"ok": true, "name": name, "base_url": base, "models": models, "lmm_catalog":lmm_catalog})).into_response()
}

/// Saves a server in settings.json, replacing one with the same name, and connects to it.
async fn save_remote(mgr: &Shared, server: crate::config::RemoteServer) -> Result<(), Response> {
    let _settings = mgr.settings_lock.lock().await;
    let mut s = config::load_settings(&mgr.config_dir).map_err(|_| err(StatusCode::CONFLICT, "settings.json needs repair"))?;
    s.remote_servers.retain(|r| r.name != server.name);
    s.remote_servers.push(server);
    config::save_settings(&mgr.config_dir, &s).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    mgr.reload_config().await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    mgr.rescan().await;
    Ok(())
}

#[derive(Deserialize)]
struct PairBody {
    name: String,
    address: String,
    code: String,
}

/// Connects to another manager with the code it shows: gets this computer's key and saves
/// it like one typed by hand. The key stays in settings.json and is not in the answer.
async fn remote_pair(State(mgr): State<Shared>, Json(b): Json<PairBody>) -> Response {
    let name = b.name.trim().to_string();
    if name.is_empty() {
        return coded(StatusCode::BAD_REQUEST, "invalid_name", "give the other manager a name");
    }
    let Some(root) = pairing::root_url(&b.address) else {
        return coded(StatusCode::BAD_REQUEST, "invalid_address", "enter the other manager's address");
    };
    if is_own_address(&mgr, root.as_str()).await {
        return coded(StatusCode::BAD_REQUEST, "own_address", "that is this app's own address");
    }
    // A code works once, so find out first whether the key can be saved.
    let unsaved = |code| coded(StatusCode::CONFLICT, code, "cannot save the connection; check the configuration files");
    {
        let _settings = mgr.settings_lock.lock().await;
        match config::load_settings(&mgr.config_dir) {
            Ok(s) if config::save_settings(&mgr.config_dir, &s).is_ok() && config::load_config(&mgr.config_dir).is_ok() => {}
            _ => return unsaved("not_writable"),
        }
    }
    let key = match pairing::exchange(&root, &b.code).await {
        Ok(key) => key,
        Err(e) => {
            let status = if e == pairing::Failure::InvalidCode { StatusCode::BAD_REQUEST } else { StatusCode::BAD_GATEWAY };
            return coded(status, e.code(), e.message());
        }
    };
    let base_url = format!("{}v1", root);
    let server = crate::config::RemoteServer { name: name.clone(), base_url: base_url.clone(), api_key: Some(key), lmm_catalog: true };
    if save_remote(&mgr, server).await.is_err() {
        return unsaved("save_failed");
    }
    let models: Vec<String> =
        mgr.remotes.read().await.get(&name).map(|c| c.models.iter().map(|(id, _)| id.clone()).collect()).unwrap_or_default();
    Json(json!({"ok": true, "name": name, "base_url": base_url, "models": models})).into_response()
}

async fn remote_delete(State(mgr): State<Shared>, Path(name): Path<String>) -> Response {
    let _settings = mgr.settings_lock.lock().await;
    let mut s = match config::load_settings(&mgr.config_dir) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::CONFLICT, "settings.json needs repair"),
    };
    let before = s.remote_servers.len();
    s.remote_servers.retain(|r| r.name != name);
    if s.remote_servers.len() == before {
        return err(StatusCode::BAD_REQUEST, format!("{name} wasn't added in the app; remove it from config.toml"));
    }
    if let Err(e) = crate::config::save_settings(&mgr.config_dir, &s) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = mgr.reload_config().await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    }
    mgr.rescan().await;
    Json(json!({"ok": true})).into_response()
}

async fn model_rows(mgr: &Shared) -> Vec<Value> {
    let catalog = mgr.catalog.read().await.clone();
    let instances = mgr.instances.read().await.clone();
    let mut rows = Vec::new();
    for e in &catalog {
        let inst = match instances.get(&e.id) {
            Some(i) => Some(i.view().await),
            None => None,
        };
        let mut row = serde_json::to_value(e).unwrap_or(Value::Null);
        row["instance"] = serde_json::to_value(inst).unwrap_or(Value::Null);
        row["aliases"] = json!(mgr.aliases_of(&e.id));
        row["pinned"] = json!(mgr.is_pinned(&e.id).await);
        row["embedding"] = json!(e.gguf.as_ref().is_some_and(|g| g.is_embedding()));
        if let Some(i) = instances.get(&e.id) {
            row["residency"] = json!(mgr.residency_view(i).await);
        }
        rows.push(row);
    }
    for (id, i) in &instances {
        if !catalog.iter().any(|e| &e.id == id) {
            let view = i.view().await;
            let name = match &i.client_model {
                Some(info) => info.name.clone(),
                None => i.upstream_model.read().await.clone(),
            };
            rows.push(json!({
                "id": id, "display_name": name, "format": "remote",
                "remote_capabilities": i.client_model.as_ref().map(|info| json!({
                    "context":info.context,"efforts":info.efforts(),"vision":info.vision
                })),
                "source": i.engine_id, "external": true, "size_bytes": 0, "is_draft": false,
                "engines": [i.engine_id], "draft_candidates": [], "instance": view,
            }));
        }
    }
    rows
}

async fn models_list(State(mgr): State<Shared>) -> Response {
    Json(json!({"models": model_rows(&mgr).await})).into_response()
}

async fn model_get(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    match model_rows(&mgr).await.into_iter().find(|r| r["id"] == json!(id)) {
        Some(mut r) => {
            r["profile"] = serde_json::to_value(mgr.profile(&id).await).unwrap_or(Value::Null);
            // Parameter schema of each engine that can run this model, for the tuning page.
            let engines = mgr.engines.read().await;
            let schemas: Map<String, Value> = engines
                .iter()
                .filter(|e| r["engines"].as_array().is_some_and(|a| a.contains(&json!(e.id()))))
                .map(|e| {
                    let params: Vec<Value> = e
                        .manifest
                        .params
                        .iter()
                        .filter(|p| p.requires.as_deref().map(|f| e.supports(f)).unwrap_or(true))
                        .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
                        .collect();
                    (e.id().to_string(), json!({"name": e.manifest.name, "params": params, "has_draft": e.manifest.draft.is_some()}))
                })
                .collect();
            r["engine_params"] = Value::Object(schemas);
            drop(engines);
            r["effective"] = effective_view(&mgr, &id).await;
            r["running"] = running_view(&mgr, &id).await;
            r["efforts"] = json!(clients::local_model(&mgr, &id, "", Client::OpenCode).await.efforts());
            Json(r).into_response()
        }
        None => err(StatusCode::NOT_FOUND, format!("unknown model {id}")),
    }
}

#[derive(Deserialize, Default)]
struct LoadBody {
    #[serde(default)]
    params: Option<LoadParams>,
    #[serde(flatten)]
    opts: LoadOptions,
}

async fn model_load(State(mgr): State<Shared>, Path(id): Path<String>, body: Option<Json<LoadBody>>) -> Response {
    let b = body.map(|j| j.0).unwrap_or_default();
    match mgr.load(&id, b.params, b.opts).await {
        Ok(o) => {
            let mut v = serde_json::to_value(o.instance.view().await).unwrap_or(Value::Null);
            v["unloaded"] = json!(o.unloaded);
            Json(v).into_response()
        }
        Err(e) if e.is::<ModelBusy>() || e.is::<ModelPinned>() => request_error(e, false),
        Err(e) => match e.downcast_ref::<NotEnoughMemory>() {
            Some(n) => {
                (StatusCode::CONFLICT, Json(json!({"error": {"message": n.to_string(), "type": "not_enough_memory", "details": n}})))
                    .into_response()
            }
            None => err(StatusCode::CONFLICT, e.to_string()),
        },
    }
}

#[derive(Deserialize)]
struct SettingsBody {
    max_loaded_models: Option<usize>,
    auto_load: Option<bool>,
    residency: Option<residency::Patch>,
    ui: Option<UiPatch>,
    desktop: Option<DesktopPatch>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiPatch {
    theme: Option<String>,
    lan_migrated: Option<bool>,
    onboarding: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopPatch {
    notify_failures: Option<bool>,
    notify_tuning: Option<bool>,
}

/// Settings the app can change; saved to settings.json beside config.toml.
async fn settings_put(State(mgr): State<Shared>, Json(b): Json<SettingsBody>) -> Response {
    let _settings = mgr.settings_lock.lock().await;
    let mut s = match config::load_settings(&mgr.config_dir) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::CONFLICT, "settings.json needs repair"),
    };
    if b.max_loaded_models.is_some() {
        s.max_loaded_models = b.max_loaded_models;
    }
    if b.auto_load.is_some() {
        s.auto_load = b.auto_load;
    }
    if let Some(patch) = &b.residency {
        if let Err(message) = patch.apply(&mut s) {
            return err(StatusCode::BAD_REQUEST, message);
        }
    }
    if let Some(ui) = b.ui {
        if let Some(theme) = ui.theme {
            if !matches!(theme.as_str(), "system" | "light" | "dark") {
                return err(StatusCode::BAD_REQUEST, "theme must be system, light or dark");
            }
            s.ui.theme = Some(theme);
        }
        if let Some(done) = ui.lan_migrated {
            s.ui.lan_migrated = done;
        }
        if let Some(onboarding) = ui.onboarding {
            if !matches!(onboarding.as_str(), "pending" | "done") {
                return err(StatusCode::BAD_REQUEST, "onboarding must be pending or done");
            }
            s.ui.onboarding = Some(onboarding);
        }
    }
    if let Some(desktop) = b.desktop {
        s.desktop.notify_failures = desktop.notify_failures.or(s.desktop.notify_failures);
        s.desktop.notify_tuning = desktop.notify_tuning.or(s.desktop.notify_tuning);
    }
    if let Err(e) = crate::config::save_settings(&mgr.config_dir, &s) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    s.apply(&mut *mgr.config.write().await);
    if b.residency.is_some() {
        mgr.restart_idle(None).await;
    }
    mgr.clients_changed.notify_one();
    let cfg = mgr.config.read().await;
    let data = json!({"auto_load": cfg.auto_load, "max_loaded_models": cfg.max_loaded_models, "residency": cfg.residency});
    drop(cfg);
    mgr.events.emit(Draft::new("settings_changed", "app settings changed").data(data));
    status(State(mgr.clone())).await
}

#[derive(Deserialize, Default)]
struct UnloadBody {
    #[serde(default)]
    force: bool,
}

async fn model_unload(State(mgr): State<Shared>, Path(id): Path<String>, body: Bytes) -> Response {
    let force = if body.is_empty() {
        false
    } else {
        match serde_json::from_slice::<UnloadBody>(&body) {
            Ok(body) => body.force,
            Err(_) => return err(StatusCode::BAD_REQUEST, "invalid unload options"),
        }
    };
    match mgr.unload_with_confirmation(&id, force).await {
        Err(e) if e.is::<ModelBusy>() => request_error(e, false),
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, e.to_string()),
    }
}

/// Engine processes nobody manages (their manager is gone).
async fn strays_list(State(mgr): State<Shared>) -> Response {
    mgr.scan_strays().await;
    Json(json!({"strays": mgr.strays()})).into_response()
}

/// Stops one, on the user's press. Refused unless the process still is a stray engine.
async fn stray_stop(State(mgr): State<Shared>, Path(pid): Path<u32>) -> Response {
    match mgr.stop_stray(pid).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => err(StatusCode::CONFLICT, e.to_string()),
    }
}

#[derive(Deserialize, Default)]
struct MonitorQuery {
    /// Return log lines after this many (the `next` of the previous answer).
    logs_since: Option<u64>,
    /// How many recent requests to list (default 30, at most 60).
    recent: Option<usize>,
}

/// Context length a ready llama.cpp-style engine reports in /props (asked once per instance).
async fn engine_context(mgr: &Shared, i: &crate::manager::Instance) -> Option<u64> {
    if let Some(known) = i.monitor.engine_context() {
        return known;
    }
    if !matches!(*i.state.read().await, crate::manager::InstanceState::Ready) {
        return None;
    }
    let base = i.base_url.trim_end_matches('/').trim_end_matches("/v1");
    let mut req = mgr.http.get(format!("{base}/props")).timeout(Duration::from_secs(2));
    if let Some(k) = i.api_key.as_deref().filter(|k| !k.is_empty()) {
        req = req.bearer_auth(k);
    }
    let mut n = match req.send().await {
        Ok(r) if r.status().is_success() => r
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| v.pointer("/default_generation_settings/n_ctx").or_else(|| v.get("n_ctx")).and_then(Value::as_u64)),
        _ => None,
    };
    // Engines without llama.cpp's /props (MLX servers, vLLM, splash…) often list the
    // context length with the model in /v1/models.
    if n.is_none() {
        let mut req = mgr.http.get(format!("{base}/v1/models")).timeout(Duration::from_secs(2));
        if let Some(k) = i.api_key.as_deref().filter(|k| !k.is_empty()) {
            req = req.bearer_auth(k);
        }
        if let Ok(r) = req.send().await {
            if r.status().is_success() {
                if let Ok(v) = r.json::<Value>().await {
                    n = context_from_model_list(&v, &i.model_id);
                }
            }
        }
    }
    i.monitor.set_engine_context(n);
    n
}

/// The running context length from an OpenAI-style model list. Prefers the entry whose
/// id matches, else the only (or first) entry. Fields that give the model's training
/// maximum (n_ctx_train, max_position_embeddings) are left out on purpose.
fn context_from_model_list(v: &Value, model_id: &str) -> Option<u64> {
    const KEYS: [&str; 8] = [
        "loaded_context_length",
        "context_length",
        "max_model_len",
        "max_context_length",
        "context_window",
        "n_ctx",
        "ctx_size",
        "context_size",
    ];
    let list = v.get("data").and_then(Value::as_array)?;
    let entry = list.iter().find(|m| m.get("id").and_then(Value::as_str) == Some(model_id)).or_else(|| list.first())?;
    let find = |o: &Value| KEYS.iter().find_map(|k| o.get(*k).and_then(|x| x.as_u64().or_else(|| x.as_str()?.parse().ok())));
    find(entry).or_else(|| ["meta", "status", "args", "details"].iter().find_map(|k| entry.get(*k).and_then(find))).filter(|n| *n > 0)
}

/// Live state of a loaded model, for the monitoring page (polled about once a second).
async fn model_monitor(State(mgr): State<Shared>, Path(id): Path<String>, Query(q): Query<MonitorQuery>) -> Response {
    let Some(i) = mgr.instances.read().await.get(&id).cloned() else {
        return err(StatusCode::NOT_FOUND, format!("{id} is not loaded"));
    };
    let v = i.monitor.view();
    // Includes requests from before this load.
    let recent = crate::requests::recent(&mgr, &id, q.recent.unwrap_or(30).min(60)).await;
    let gguf = mgr.entry(&id).await.and_then(|e| e.gguf);
    let embedding = gguf.as_ref().is_some_and(|g| g.is_embedding());
    let model_ctx = gguf.and_then(|g| g.context_length);
    let engine_ctx = engine_context(&mgr, &i).await;
    let context_size = engine_ctx.or(i.context).or(model_ctx);
    let last_tokens = v.last.as_ref().map(|r| r.prompt_tokens.unwrap_or(0) + r.completion_tokens.unwrap_or(0)).filter(|n| *n > 0);
    let process = v.resources.last().copied();
    // Requests under way; the oldest one still reading its prompt gets llama.cpp's progress.
    let now = crate::monitor::now_ms();
    let mut progress_used = false;
    let live: Vec<crate::monitor::LiveView> = i
        .monitor
        .live()
        .iter()
        .map(|l| {
            let mut lv = l.view(now);
            // Log lines aren't tagged with a request, so only the oldest request gets them.
            if !progress_used {
                progress_used = true;
                let (lines, _) = i.logs.since(l.log_mark());
                if let Some((done, total)) = crate::monitor::prompt_progress(&lines) {
                    lv.prompt_done = Some(done);
                    lv.prompt_total = Some(total);
                }
            }
            lv
        })
        .collect();
    let paged = i.monitor.paged_out();
    let spilled = i.monitor.vram_spilled();
    // An embedding model has no conversation to look at.
    let chats: &[crate::monitor::LiveView] = if embedding { &[] } else { &live };
    let diagnostics = crate::monitor::diagnose(spilled, chats, &recent, i.started_at * 1000, context_size);
    let mut out = json!({
        "model_id": id,
        "engine": i.engine_id,
        "managed": i.managed,
        "state": *i.state.read().await,
        "started_at": i.started_at,
        "uptime_s": crate::manager::now().saturating_sub(i.started_at),
        "est_memory_bytes": i.est_memory_bytes,
        "active": v.active,
        "live": live,
        "paged_out": paged.map(|(now, peak)| json!({"in_memory_bytes": now, "peak_bytes": peak})),
        "vram_spilled": spilled.map(|(shared, dedicated)| json!({"shared_bytes": shared, "dedicated_bytes": dedicated})),
        "diagnostics": diagnostics,
        "slots": i.slots,
        "queued": i.slots.map(|s| v.active.saturating_sub(s)),
        "totals": v.totals,
        "last": v.last,
        "recent": recent,
        "process": process.map(|p| json!({
            "pid": i.proc_.as_ref().and_then(|p| p.pid),
            "memory_bytes": p.memory_bytes,
            "vram_bytes": p.vram_bytes,
            "shared_vram_bytes": p.shared_vram_bytes,
            "mapped_bytes": p.mapped_bytes,
            "cpu_percent": p.cpu_percent,
        })),
        "resources": v.resources,
        "context": {
            "size": context_size,
            "source": i.context_source,
            "set": i.context,
            "engine_reported": engine_ctx,
            "model_max": model_ctx,
            "last_tokens": last_tokens,
        },
    });
    if let Some(since) = q.logs_since {
        let (lines, next) = i.logs.since(since);
        out["logs"] = json!({"lines": lines, "next": next});
    }
    Json(out).into_response()
}

async fn model_logs(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    match mgr.instances.read().await.get(&id) {
        Some(i) => Json(json!({"lines": i.logs.tail(500)})).into_response(),
        None => err(StatusCode::NOT_FOUND, format!("{id} is not loaded")),
    }
}

async fn profile_get(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    Json(mgr.profile(&id).await).into_response()
}

async fn profile_put(State(mgr): State<Shared>, Path(id): Path<String>, Json(mut p): Json<ModelProfile>) -> Response {
    // Keep what a newer version saved for this model; this page doesn't send it.
    for (k, v) in mgr.profile(&id).await.extra {
        p.extra.entry(k).or_insert(v);
    }
    match mgr.set_profile(&id, p).await {
        Ok(()) => Json(mgr.profile(&id).await).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Turns parsed arguments into the tuning page's shape, mapping a draft path back to a catalog id.
async fn parsed_view(mgr: &Manager, engine_id: &str, p: engine::ParsedArgs) -> Value {
    let mut draft = p.draft.clone();
    if let Some(d) = &draft {
        let catalog = mgr.catalog.read().await;
        if let Some(e) =
            catalog.iter().find(|e| e.path.as_ref().is_some_and(|x| x.display().to_string() == *d) || e.model_ref.as_deref() == Some(d))
        {
            draft = Some(e.id.clone());
        }
    }
    // `read` counts what was actually read out; `matched` also counts flags whose value was unreadable.
    let read = p.values.len() + usize::from(draft.is_some());
    json!({"engine": engine_id, "values": p.values, "draft_model": draft, "extra_args": p.extra_args, "read": read, "matched": p.matched, "unresolved": p.unresolved})
}

/// What a load with the saved settings would pass to the engine, with where each value comes from.
async fn effective_view(mgr: &Manager, id: &str) -> Value {
    let saved = mgr.profile(id).await.load;
    let params = mgr.effective_params(id, None).await;
    let Ok((spec, _, _)) = mgr.plan_launch(id, &params, 0).await else { return Value::Null };
    let engines = mgr.engines.read().await;
    let Some(eng) = engines.iter().find(|e| e.id() == spec.engine_id) else { return Value::Null };
    let parsed = engine::params_from_args(&eng.manifest, &spec.args);
    let script_info = mgr.script_values(id).await;
    let script_path = script_info.as_ref().map(|(_, p, _)| p.display().to_string());
    let script = script_info.map(|(_, _, p)| p.values).unwrap_or_default();
    let sources: Map<String, Value> = parsed
        .values
        .keys()
        .map(|k| {
            let s = if saved.values.contains_key(k) {
                "saved"
            } else if script.contains_key(k) {
                "script"
            } else {
                "auto"
            };
            (k.clone(), json!(s))
        })
        .collect();
    drop(engines);
    let mut v = parsed_view(mgr, &spec.engine_id, parsed).await;
    v["sources"] = Value::Object(sources);
    v["script_path"] = json!(script_path);
    v["context_source"] = json!(mgr.context_origin(id, &spec).await);
    v
}

/// Stops reading a model's values from the start script it was imported from.
async fn model_forget_script(State(mgr): State<Shared>, Path(id): Path<String>) -> Response {
    let _settings = mgr.settings_lock.lock().await;
    let mut s = match config::load_settings(&mgr.config_dir) {
        Ok(s) => s,
        Err(_) => return err(StatusCode::CONFLICT, "settings.json needs repair"),
    };
    if s.launch_scripts.remove(&id).is_some() {
        if let Err(e) = crate::config::save_settings(&mgr.config_dir, &s) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        mgr.clients_changed.notify_one();
    }
    Json(json!({"ok": true})).into_response()
}

/// What the running instance was actually started with.
async fn running_view(mgr: &Manager, id: &str) -> Value {
    let (engine_id, cmd) = match mgr.instances.read().await.get(id) {
        // Only a process that is up (or starting) counts as running.
        Some(i) if !i.command_line.is_empty() && matches!(*i.state.read().await, InstanceState::Ready | InstanceState::Loading) => {
            (i.engine_id.clone(), i.command_line.clone())
        }
        _ => return Value::Null,
    };
    let engines = mgr.engines.read().await;
    let Some(eng) = engines.iter().find(|e| e.id() == engine_id) else { return Value::Null };
    let Some(p) = engine::import_command(&eng.manifest, &cmd, &engine::ShellContext::default()) else { return Value::Null };
    drop(engines);
    parsed_view(mgr, &engine_id, p).await
}

#[derive(Deserialize, Default)]
struct ImportBody {
    /// A launch command or a whole start script.
    #[serde(default)]
    command: Option<String>,
    /// Path of a start script on this computer.
    #[serde(default)]
    path: Option<String>,
    /// Look for a running process that serves this model instead.
    #[serde(default)]
    scan: bool,
}

fn expand_home(p: &str) -> std::path::PathBuf {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(h)) => h.join(rest),
        _ => std::path::PathBuf::from(p),
    }
}

/// Command lines of running processes that mention this model's files.
fn processes_for(entry: &crate::detect::CatalogEntry) -> Vec<String> {
    let mut needles: Vec<String> = Vec::new();
    if let Some(p) = &entry.path {
        needles.push(p.display().to_string());
        if let Some(n) = p.file_name() {
            needles.push(n.to_string_lossy().to_string());
        }
    }
    if let Some(r) = &entry.model_ref {
        needles.push(r.clone());
    }
    needles.retain(|n| n.len() > 3);
    if needles.is_empty() {
        return vec![];
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
    );
    let me = std::process::id();
    sys.processes()
        .values()
        .filter(|p| p.pid().as_u32() != me)
        .map(|p| {
            p.cmd()
                .iter()
                .map(|a| {
                    let a = a.to_string_lossy();
                    if a.contains(char::is_whitespace) {
                        format!("'{a}'")
                    } else {
                        a.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|c| needles.iter().any(|n| c.contains(n.as_str())))
        .collect()
}

/// Reads parameter values out of a launch command, a start script or a running process.
/// Nothing is saved: the page shows the values and the user saves them.
async fn model_import(State(mgr): State<Shared>, Path(id): Path<String>, Json(b): Json<ImportBody>) -> Response {
    let Some(entry) = mgr.entry(&id).await else { return err(StatusCode::NOT_FOUND, format!("unknown model {id}")) };
    let mut ctx = engine::ShellContext { script_path: None, read_sourced: true };
    let texts: Vec<(String, String)> = if b.scan {
        ctx.read_sourced = false;
        processes_for(&entry).into_iter().map(|c| ("process".to_string(), c)).collect()
    } else if let Some(path) = b.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        // A script on this computer: reading it from disk lets `$0` and sourced env files resolve.
        let path = expand_home(path);
        let small = std::fs::metadata(&path).map(|m| m.is_file() && m.len() < 1024 * 1024).unwrap_or(false);
        if !small {
            return err(StatusCode::BAD_REQUEST, format!("{} is not a readable script file", path.display()));
        }
        match std::fs::read_to_string(&path) {
            Ok(t) => {
                ctx.script_path = Some(path);
                vec![("script".to_string(), t)]
            }
            Err(e) => return err(StatusCode::BAD_REQUEST, format!("can't read {}: {e}", path.display())),
        }
    } else {
        match b.command.filter(|c| !c.trim().is_empty()) {
            Some(c) => vec![("text".to_string(), c)],
            None => return err(StatusCode::BAD_REQUEST, "send a command, a script path or set scan"),
        }
    };
    let mut best: Option<(String, String, engine::ParsedArgs)> = None;
    {
        let engines = mgr.engines.read().await;
        for (src, text) in &texts {
            for e in engines.iter().filter(|e| entry.engines.contains(&e.id().to_string())) {
                if let Some(p) = engine::import_command(&e.manifest, text, &ctx) {
                    if best.as_ref().is_none_or(|(_, _, b)| p.matched > b.matched) {
                        best = Some((e.id().to_string(), src.clone(), p));
                    }
                }
            }
        }
    }
    match best {
        Some((eng, src, p)) => {
            // Remember the script, so values the user doesn't save still come from it at load.
            let remembered = match &ctx.script_path {
                Some(path) if src == "script" => {
                    let _settings = mgr.settings_lock.lock().await;
                    let mut s = match config::load_settings(&mgr.config_dir) {
                        Ok(s) => s,
                        Err(_) => return err(StatusCode::CONFLICT, "settings.json needs repair"),
                    };
                    s.launch_scripts.insert(id.clone(), path.clone());
                    if let Err(e) = config::save_settings(&mgr.config_dir, &s) {
                        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                    }
                    true
                }
                _ => false,
            };
            if remembered {
                mgr.clients_changed.notify_one();
            }
            let mut v = parsed_view(&mgr, &eng, p).await;
            v["source"] = json!(src);
            v["remembered"] = json!(remembered);
            Json(v).into_response()
        }
        None if b.scan => err(StatusCode::NOT_FOUND, "no running process for this model was found"),
        None => err(StatusCode::UNPROCESSABLE_ENTITY, "no parameters this engine knows were found in that text"),
    }
}

/// The GPU layers a planned launch asks for, if it names a number.
pub(crate) fn gpu_layers(manifest: &engine::EngineManifest, spec: &engine::LaunchSpec) -> Option<u64> {
    engine::params_from_args(manifest, &spec.args).values.get("gpu_layers").and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
}

/// The graphics card with memory of its own, and how much of that other programs hold right
/// now. What the loaded models matched by `leaving` hold counts as free.
pub(crate) async fn live_gpu(
    mgr: &Manager,
    leaving: impl Fn(&crate::manager::Instance) -> bool,
) -> Option<(crate::detect::gpu::Adapter, Option<u64>)> {
    mgr.hardware.gpu.as_ref()?;
    let gpu = tokio::task::spawn_blocking(crate::detect::gpu::adapter).await.ok()??;
    #[cfg(windows)]
    let other_used = {
        let luid = gpu.luid;
        let used = tokio::task::spawn_blocking(crate::monitor::vram::adapter_dedicated_by_luid)
            .await
            .ok()
            .and_then(|map| luid.and_then(|k| map.get(&k).copied()));
        let instances = mgr.instances.read().await;
        let reclaim: u64 = instances.values().filter(|i| i.managed && leaving(i)).filter_map(|i| i.monitor.vram_bytes()).sum();
        used.map(|u| u.saturating_sub(reclaim))
    };
    #[cfg(not(windows))]
    let other_used: Option<u64> = {
        let _ = leaving;
        None
    };
    Some((gpu, other_used))
}

async fn gpu_preview(
    mgr: &Manager,
    id: &str,
    params: &LoadParams,
    spec: &engine::LaunchSpec,
    leaving: &[String],
) -> Option<crate::detect::gpu::Estimate> {
    mgr.hardware.gpu.as_ref()?;
    let entry = mgr.entry(id).await?;
    let layers = entry.gguf.as_ref()?.block_count?;
    let (count, ctx_steps, supports_q8_kv) = {
        let engines = mgr.engines.read().await;
        let engine = engines.iter().find(|e| e.id() == spec.engine_id)?;
        if !engine.manifest.params.iter().any(|p| p.key == "gpu_layers") {
            return None;
        }
        let steps =
            engine.manifest.params.iter().find(|p| p.tune_role.as_deref() == Some("context")).map(|p| p.tune.clone()).unwrap_or_default();
        let has_q8 = engine.manifest.params.iter().find(|p| p.key == "cache_type").is_some_and(|p| p.choices.iter().any(|c| c == "q8_0"));
        (gpu_layers(&engine.manifest, spec), steps, has_q8)
    };
    if count == Some(0) {
        return None;
    }
    let (gpu, other_used) = live_gpu(mgr, |i| i.model_id == id || leaving.contains(&i.model_id)).await?;
    let limit = other_used.map(|u| gpu.budget_bytes().saturating_sub(u)).unwrap_or_else(|| gpu.budget_bytes());
    let suggested_ctx =
        spec.context.and_then(|ctx| engine::fit_context_for_vram(&entry, params, &ctx_steps, spec.weights_bytes, limit, ctx));
    let suggested_cache_type = (supports_q8_kv
        && spec.context.is_some_and(|ctx| engine::q8_kv_fits_vram(&entry, params, spec.weights_bytes, limit, ctx)))
    .then_some("q8_0");
    // Cached prompts stay in system memory.
    let cache = spec.prompt_cache.as_ref().map_or(0, |c| c.bytes);
    gpu.estimate_with_live(
        entry.size_bytes,
        spec.uncapped_bytes.saturating_sub(cache),
        layers,
        count,
        other_used,
        suggested_ctx,
        suggested_cache_type,
    )
}

/// Shows the command line and memory estimate for given parameters without starting anything.
async fn model_preview(State(mgr): State<Shared>, Path(id): Path<String>, body: Option<Json<LoadBody>>) -> Response {
    let overrides = body.and_then(|j| j.0.params);
    let params = mgr.effective_params(&id, overrides).await;
    let admission = mgr.admission().await;
    let budget = admission.budget;
    match mgr.arrange(&id, &params, 0, budget).await {
        Ok(crate::manager::side::Arrangement { spec, est, leaving, note, .. }) => Json(json!({
            "engine": spec.engine_id, "command_line": spec.command_line(),
            "context": spec.context,
            "est_memory_bytes": est, "required_bytes": spec.required_bytes(), "budget_bytes": budget,
            "pressure_limited": admission.pressure_limited,
            "other_programs": admission.others, "other_programs_bytes": admission.other_bytes,
            "in_use_bytes": mgr.memory_in_use().await,
            "kv_bytes": spec.kv_bytes, "prompt_cache": spec.prompt_cache, "projector_bytes": spec.projector_bytes,
            "memory_warning": mgr.launch_warning(&spec, est, mgr.reclaim_of(&leaving).await),
            "unloads": leaving, "embedding": spec.embedding, "embedding_slot": note,
            "gpu": gpu_preview(&mgr, &id, &params, &spec, &leaving).await,
        }))
        .into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_ollama_requests_may_carry_load_options() {
        let body = json!({"model":"m","messages":[],"options":{"num_ctx":8192,"num_gpu":99,"use_mmap":true,"temperature":0.2,"presence_penalty":0.5}});
        assert!(inference_fields(&body, false));
        let oa = ollama_to_openai(&body, false);
        assert_eq!(oa["temperature"], 0.2);
        assert_eq!(oa["presence_penalty"], 0.5);
        assert!(oa.get("num_ctx").is_none() && oa.get("num_gpu").is_none());
        // Anything else is still refused.
        assert!(!inference_fields(&json!({"model":"m","options":{"main_gpu_layers":1}}), false));
        assert!(!inference_fields(&json!({"model":"m","options":{"num_ctx":1,"template":"x"}}), false));
    }

    #[test]
    fn ollama_messages_without_tool_calls_stay_without() {
        let oa = ollama_to_openai(&json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
        assert!(oa["messages"][0].get("tool_calls").is_none(), "{oa}");
    }

    #[test]
    fn claude_code_messages_pass_the_lan_check() {
        let fixture: Value = serde_json::from_str(include_str!("../../modeld/tests/replay/claude-code-messages.json")).unwrap();
        let mut body = fixture["request"]["body"].clone();
        body.as_object_mut().unwrap().remove("context_management");
        assert!(inference_fields(&body, false), "{body}");
    }

    #[test]
    fn tool_support_is_reported_as_known() {
        let mut model = ClientModel { name: "m".into(), ..Default::default() };
        assert_eq!(capabilities(&model, false)["supports_function_calling"], true);
        model.tools = Some(false);
        assert_eq!(capabilities(&model, false)["supports_function_calling"], false);
        // A receiver reads it back; a 1.1 sharer's constant true stays true.
        let row = listed_model("m", "splash", capabilities(&model, false), None);
        assert_eq!(ClientModel::remote(&row).unwrap().tools, Some(false));
        let mut entry = crate::detect::CatalogEntry {
            id: "m".into(),
            display_name: "M".into(),
            format: crate::detect::ModelFormat::Gguf,
            path: None,
            shard_count: 1,
            size_bytes: 0,
            source: "folder".into(),
            repo: None,
            model_ref: None,
            gguf: Some(crate::detect::gguf::GgufInfo { template_tools: Some(false), ..Default::default() }),
            quant: None,
            is_draft: false,
            mmproj: None,
            draft_candidates: vec![],
            engines: vec![],
            preferred_engine: None,
        };
        assert_eq!(ClientModel::new(&entry, None, "splash", &[], &[]).tools, Some(false));
        assert_eq!(ClientModel::new(&entry, None, "llamacpp", &[], &[]).tools, Some(true));
        entry.gguf = None;
        assert_eq!(ClientModel::new(&entry, None, "splash", &[], &[]).tools, None);
    }

    #[test]
    fn cors_echoes_the_preflight_headers_and_varies_by_origin() {
        let asked = HeaderValue::from_static("x-stainless-os, anthropic-dangerous-direct-browser-access, content-type");
        let resp = cors(Response::new(Body::empty()), Some("http://app.example"), Some(asked.clone()));
        let h = resp.headers();
        assert_eq!(h[header::ACCESS_CONTROL_ALLOW_ORIGIN], "http://app.example");
        assert_eq!(h[header::ACCESS_CONTROL_ALLOW_HEADERS], asked);
        assert_eq!(h[header::ACCESS_CONTROL_MAX_AGE], "600");
        assert_eq!(h[header::VARY], "Origin");
        let plain = cors(Response::new(Body::empty()), None, None);
        assert!(plain.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    }

    #[tokio::test]
    async fn not_enough_memory_keeps_503_and_adds_a_code() {
        let short = || {
            anyhow::Error::new(NotEnoughMemory {
                model_id: "m".into(),
                needed_bytes: 1 << 34,
                in_use_bytes: 0,
                budget_bytes: 1 << 33,
                would_unload: vec![],
                reserved_bytes: 0,
                other_programs: vec![crate::other_programs::OtherProgram {
                    name: "Ollama".into(),
                    memory_bytes: 1 << 33,
                    processes: vec![],
                }],
            })
        };
        let (status, v) = body(request_error(short(), true)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "not_enough_memory");
        // A shared device learns neither figures nor what runs on this machine.
        assert!(!v.to_string().contains("GiB") && !v.to_string().contains("Ollama"));
        let (status, v) = body(request_error(short(), false)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "not_enough_memory");
        assert!(v["error"]["message"].as_str().unwrap().contains("Ollama (about 8.0 GiB)"));
        let (_, v) = body(request_error(anyhow::anyhow!("boom"), true)).await;
        assert!(v["error"].get("code").is_none());
    }

    #[test]
    fn page_loads_every_served_script_in_order() {
        let html = include_str!("../../../ui/index.html");
        let loaded: Vec<&str> = html.split("<script src=\"/js/").skip(1).filter_map(|s| s.split('"').next()).collect();
        let served: Vec<&str> = UI_SCRIPTS.iter().map(|(name, _)| *name).collect();
        assert_eq!(loaded, served);
        assert!(is_ui_path("/js/core.js"));
        assert!(!is_ui_path("/js/missing.js"));
        assert!(!is_ui_path("/app.js"));
    }

    #[test]
    fn anthropic_reasoning_goes_into_template_arguments() {
        assert_eq!(
            anthropic_choice(&json!({"thinking":{"type":"adaptive"},"output_config":{"effort":"high"}})).unwrap(),
            (Some("high".into()), Some(true))
        );
        assert_eq!(anthropic_choice(&json!({"thinking":{"type":"disabled"}})).unwrap(), (None, Some(false)));
        assert!(anthropic_choice(&json!({"output_config":{"effort":3}})).is_err());
        assert!(anthropic_choice(&json!({"thinking":{}})).is_err());
        assert!(anthropic_reasoning(&ClientModel::default(), Some("high"), None).is_err());
        assert_eq!(anthropic_reasoning(&ClientModel::default(), None, Some(true)).unwrap(), None);

        let options = json!({"reasoning_effort":"high","chat_template_kwargs":{"enable_thinking":true}});
        let request = json!({"model":"m","output_config":{"effort":"high"},"chat_template_kwargs":{"keep":1}});
        let mut llama = request.clone();
        apply_anthropic_reasoning(&mut llama, &options, "llamacpp");
        assert_eq!(llama, json!({"model":"m","chat_template_kwargs":{"keep":1,"enable_thinking":true,"reasoning_effort":"high"}}));
        let mut other = request.clone();
        apply_anthropic_reasoning(&mut other, &options, "splash");
        assert_eq!(other["output_config"], json!({"effort":"high"}));
        let mut splash_off = json!({"output_config":{"effort":"off"}});
        apply_anthropic_reasoning(&mut splash_off, &json!({"reasoning_effort":"off"}), "splash");
        assert_eq!(splash_off, json!({"chat_template_kwargs":{"reasoning_effort":"off","enable_thinking":false}}));
        let mut off = json!({"output_config":{"effort":"none","format":{}}});
        apply_anthropic_reasoning(&mut off, &json!({"reasoning_effort":"none"}), "llamacpp");
        assert_eq!(off, json!({"output_config":{"format":{}},"chat_template_kwargs":{"reasoning_effort":"none","enable_thinking":false}}));
    }

    #[test]
    fn remote_anthropic_output_config_only_carries_effort_and_format() {
        let base = json!({"model":"m","messages":[]});
        let with = |config: Value| {
            let mut v = base.clone();
            v["output_config"] = config;
            inference_fields(&v, false)
        };
        assert!(with(json!({"effort":"high"})));
        assert!(with(json!({"effort":"low","format":{"type":"json_schema"}})));
        assert!(!with(json!({"effort":"high","task_budget":1})));
        assert!(!with(json!("high")));
    }

    #[test]
    fn capabilities_expose_cindy_discovery_fields_for_chat_reasoning_and_embeddings() {
        let qwen = crate::reasoning::Reasoning::from_template(
            "{%- if enable_thinking and reasoning_effort not in ('xhigh', 'high', 'low', 'off') -%}",
            None,
        )
        .unwrap()
        .with_default(&["--reasoning-effort".into(), "off".into()]);
        let chat = ClientModel {
            name: "Qwen4".into(),
            context: Some(32768),
            output: Some(4096),
            vision: Some(true),
            tools: Some(true),
            explicit_variants: true,
            reasoning: Some(qwen),
            embedding: false,
            anthropic: true,
        };
        let info = capabilities(&chat, false);
        assert_eq!(info["mode"], "chat");
        assert_eq!(info["supports_image_input"], true);
        assert_eq!(info["capabilities"], json!({"trained_for_tool_use": true, "vision": true}));
        assert_eq!(info["supported_efforts"], json!(["none", "low", "high", "xhigh"]));
        assert_eq!(info["default_effort"], "none");

        let gemma = ClientModel {
            name: "Gemma4".into(),
            explicit_variants: true,
            reasoning: crate::reasoning::Reasoning::from_template("{% if enable_thinking %}", None),
            ..Default::default()
        };
        assert_eq!(capabilities(&gemma, false)["supported_reasoning_levels"], json!([{"effort": "none"}]));

        let plain = ClientModel { name: "Plain".into(), explicit_variants: true, ..Default::default() };
        assert_eq!(capabilities(&plain, false)["reasoning"], false);

        let embed = ClientModel { name: "BGE".into(), context: Some(2048), embedding: true, ..Default::default() };
        let einfo = capabilities(&embed, false);
        assert_eq!(einfo["mode"], "embedding");
        assert_eq!(einfo["supports_function_calling"], false);
        assert_eq!(einfo["reasoning"], false);
        let row = listed_model("bge", "llamacpp", einfo, None);
        assert!(ClientModel::remote(&row).unwrap().embedding);
    }

    #[test]
    fn catalogs_report_the_loaded_context_without_a_compaction_margin() {
        let model = ClientModel { name: "Test".into(), context: Some(51200), ..Default::default() };
        for fixed_effort in [false, true] {
            let info = capabilities(&model, fixed_effort);
            assert_eq!(info["context_length"], 51200);
            assert_eq!(info["max_input_tokens"], 51200);
            assert_eq!(info["lmm"], if fixed_effort { json!({"name":"Test"}) } else { json!({"name":"Test","reasoning":null}) });
        }
        assert!(capabilities(&model, false).get("max_output_tokens").is_none());
        assert!(capabilities(&ClientModel::default(), false).get("max_input_tokens").is_none());
        let limited = ClientModel { output: Some(8192), ..model.clone() };
        assert_eq!(capabilities(&limited, true)["max_output_tokens"], 8192);
        let large = ClientModel { output: Some(65536), ..model };
        assert_eq!(capabilities(&large, false)["max_output_tokens"], 51200);
        let row = listed_model("test", "fake", capabilities(&limited, false), None);
        assert_eq!(ClientModel::remote(&row).unwrap().output, Some(8192));
    }

    #[test]
    fn stream_errors_do_not_disclose_engine_diagnostics() {
        let mut output = Vec::new();
        public_event(b"event: error\n", &mut output);
        public_event(b"data: {\"type\":\"error\",\"error\":{\"message\":\"/private/model\"}}\n", &mut output);
        public_event(b"\n", &mut output);
        public_event(b"data: [DONE]\n", &mut output);
        let text = String::from_utf8(output).unwrap();
        assert!(!text.contains("/private"));
        assert!(text.contains("inference request failed"));
        assert!(text.ends_with("\n\ndata: [DONE]\n"));
    }

    /// Sends a request to a shared listener as if `peer` had connected to `local`.
    async fn knock(mgr: &Shared, network: Network, local: &str, peer: &str, req: axum::http::request::Builder, body: &str) -> Response {
        use tower::ServiceExt;
        let mut req = req.header(header::CONTENT_TYPE, "application/json").body(Body::from(body.to_owned())).unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(peer.parse().unwrap(), 50000)));
        lan_router(mgr.clone(), Door { address: local.parse().unwrap(), network }).oneshot(req).await.unwrap()
    }

    #[tokio::test]
    async fn shared_listeners_only_serve_their_own_network_and_pairing_only_gives_device_keys() {
        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let choices: std::collections::BTreeMap<_, _> = [(
            "model-a".to_string(),
            (
                sharing::SharedModel { file: "a.gguf".into(), engine: "llamacpp".into(), program: "llama-server".into(), prefix: vec![] },
                ClientModel::default(),
            ),
        )]
        .into();
        let share = |v: Value| serde_json::from_value::<sharing::Update>(v).unwrap();
        let on = share(json!({"enabled":true,"models":["model-a"],"tailscale":true,"ipv6":true}));
        mgr.sharing.lock().await.update(temp.path(), on, &choices).unwrap();
        let common = mgr.sharing.lock().await.reveal(temp.path(), false).unwrap();

        let doors = [
            (Network::Lan, "192.168.1.2", "192.168.1.9"),
            (Network::Tailscale, "100.64.0.2", "100.64.0.9"),
            (Network::Ipv6, "fd00::2", "fd00::9"),
        ];
        let get = |key: &str| axum::http::Request::get("/v1/models").header(header::AUTHORIZATION, format!("Bearer {key}"));
        for (network, local, _) in doors {
            for (own, _, peer) in doors {
                let expected = if own == network { StatusCode::OK } else { StatusCode::FORBIDDEN };
                assert_eq!(knock(&mgr, network, local, peer, get(&common), "").await.status(), expected, "{peer} to {local}");
                let expected = if own == network { StatusCode::UNAUTHORIZED } else { StatusCode::FORBIDDEN };
                assert_eq!(knock(&mgr, network, local, peer, get("wrong"), "").await.status(), expected, "{peer} to {local}");
            }
            // Nothing of the management API, whatever the network.
            for path in [
                "/lmm/status",
                "/lmm/sharing/pairing",
                "/lmm/sharing/key/reveal",
                "/lmm/remotes/pair",
                "/lmm/clients/cindy",
                "/lmm/clients/cindy/database",
                "/lmm/clients/cindy/remove",
                "/lmm/clients/cindy/restore",
                "/lmm/library",
                "/lmm/models/big/reveal",
                "/",
            ] {
                let req = axum::http::Request::post(path).header("x-api-key", &common);
                assert_eq!(
                    knock(&mgr, network, local, doors[network as usize].2, req, "{}").await.status(),
                    StatusCode::NOT_FOUND,
                    "{path}"
                );
            }
        }

        // Pairing over Tailscale. No code is pending yet, so none works.
        let (network, local, peer) = doors[1];
        let pair = || axum::http::Request::post("/pair");
        let start = || serde_json::from_value(json!({"name":"study","models":["model-a"]})).unwrap();
        let send = |code: &str| json!({"code":code}).to_string();
        let (status, reply) = body(knock(&mgr, network, local, peer, pair(), &send("12345678")).await).await;
        assert_eq!((status, reply["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("pairing_rejected")));

        let code = mgr.sharing.lock().await.start_pairing(temp.path(), start(), &choices).unwrap()["code"].as_str().unwrap().to_owned();
        let tries = |v: Value| v["pairing"]["tries_left"].as_u64();
        // None of these reaches the code: another network, a web page, a broken or an oversized body.
        assert_eq!(knock(&mgr, network, local, "192.168.1.9", pair(), &send(&code)).await.status(), StatusCode::FORBIDDEN);
        mgr.config.write().await.cors_origins = vec!["*".into()];
        let page = pair().header(header::ORIGIN, "http://example.com");
        assert_eq!(knock(&mgr, network, local, peer, page, &send(&code)).await.status(), StatusCode::FORBIDDEN);
        for bad in ["", "{}", "[]", r#"{"code":1}"#, &send(&"1".repeat(2000))] {
            assert_eq!(knock(&mgr, network, local, peer, pair(), bad).await.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
        assert_eq!(tries(mgr.sharing.lock().await.pairing()), Some(5));

        let resp = knock(&mgr, network, local, peer, pair(), &send(&code)).await;
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        let (status, reply) = body(resp).await;
        let key = reply["key"].as_str().unwrap();
        assert!(status == StatusCode::OK && key.len() == 64 && key != common);
        assert_eq!(knock(&mgr, network, local, peer, pair(), &send(&code)).await.status(), StatusCode::FORBIDDEN, "only once");
        assert_eq!(knock(&mgr, network, local, peer, get(key), "").await.status(), StatusCode::OK);
        // The access list names the attempt, never the code or the key.
        let visits = json!(mgr.sharing.lock().await.visits()).to_string();
        assert!(visits.contains("Pairing") && !visits.contains(&code) && !visits.contains(key));

        // Switched off: a connection that is still open gets nothing any more, elsewhere the key goes on.
        mgr.sharing.lock().await.update(temp.path(), share(json!({"enabled":true,"tailscale":false})), &choices).unwrap();
        assert_eq!(knock(&mgr, network, local, peer, get(key), "").await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(knock(&mgr, network, local, peer, pair(), &send(&code)).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(knock(&mgr, Network::Lan, "192.168.1.2", "192.168.1.9", get(key), "").await.status(), StatusCode::OK);
    }

    async fn body(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        (status, serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap())
    }

    #[tokio::test]
    async fn remote_rejections_only_keep_a_rebuilt_context_overflow() {
        let overflow = json!({"error":{"code":400,"type":"exceed_context_size_error","n_prompt_tokens":9000,"n_ctx":8192,
            "message":"/private/model.gguf: the request exceeds the available context size"}});
        let (status, v) = body(remote_rejection(StatusCode::BAD_REQUEST, Some(&overflow))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"]["code"], "context_length_exceeded");
        assert_eq!(v["error"]["type"], "exceed_context_size_error");
        assert_eq!((v["error"]["n_prompt_tokens"].as_u64(), v["error"]["n_ctx"].as_u64()), (Some(9000), Some(8192)));
        assert!(!v.to_string().contains("/private"));
        let other = json!({"error":{"type":"server_error","message":"/private/model.gguf failed"}});
        for (status, detail) in
            [(StatusCode::BAD_REQUEST, Some(&other)), (StatusCode::INTERNAL_SERVER_ERROR, Some(&overflow)), (StatusCode::BAD_REQUEST, None)]
        {
            let (code, v) = body(remote_rejection(status, detail)).await;
            assert_eq!(code, status);
            assert_eq!(v, json!({"error":{"message":"inference request failed","type":"lmm_error"}}));
        }
    }

    #[tokio::test]
    async fn ollama_errors_are_strings() {
        let (status, v) = body(ollama_error(err(StatusCode::NOT_FOUND, "model 'x' not found")).await).await;
        assert_eq!((status, v), (StatusCode::NOT_FOUND, json!({"error":"model 'x' not found"})));
        let (status, v) = body(ollama_error(request_error(ModelBusy.into(), true)).await).await;
        assert_eq!((status, v), (StatusCode::CONFLICT, json!({"error":"model is serving another request"})));
        let ok = ollama_error(Json(json!({"done":true})).into_response()).await;
        assert_eq!(body(ok).await, (StatusCode::OK, json!({"done":true})));
    }

    #[test]
    fn context_from_a_model_list() {
        let v = json!({"data": [{"id": "other", "context_length": 4096}, {"id": "qwen4", "max_model_len": 81920}]});
        assert_eq!(context_from_model_list(&v, "qwen4"), Some(81920));
        let v = json!({"data": [{"id": "x", "meta": {"n_ctx_train": 1048576, "n_ctx": 32768}}]});
        assert_eq!(context_from_model_list(&v, "qwen4"), Some(32768));
        let v = json!({"data": [{"id": "x", "meta": {"n_ctx_train": 1048576}}]});
        assert_eq!(context_from_model_list(&v, "x"), None);
    }

    #[test]
    fn ollama_chat_maps_options_and_images() {
        let v = json!({
            "model": "m", "stream": false,
            "messages": [{"role": "user", "content": "hi", "images": ["AAAA"]}],
            "options": {"temperature": 0.2, "num_predict": 64},
            "format": "json"
        });
        let o = ollama_to_openai(&v, false);
        assert_eq!(o["temperature"], 0.2);
        assert_eq!(o["max_tokens"], 64);
        assert_eq!(o["stream"], false);
        assert_eq!(o["response_format"]["type"], "json_object");
        assert_eq!(o["messages"][0]["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn ollama_generate_builds_messages() {
        let v = json!({"model": "m", "prompt": "2+2?", "system": "be brief"});
        let o = ollama_to_openai(&v, true);
        assert_eq!(o["messages"][0]["role"], "system");
        assert_eq!(o["messages"][1]["content"], "2+2?");
        assert_eq!(o["stream"], true);
        assert_eq!(o["stream_options"]["include_usage"], true);
    }

    #[test]
    fn time_format() {
        let t = rfc3339_now();
        assert_eq!(t.len(), 20);
        assert!(t.starts_with("20"));
    }

    #[test]
    fn responses_reasoning_translates_multi_level_and_toggle_models() {
        let multi = ClientModel {
            name: "Multi".into(),
            reasoning: crate::reasoning::Reasoning::from_template(
                "{% if reasoning_effort not in ['off', 'low', 'medium', 'high'] %}{% endif %}{% if enable_thinking %}{% endif %}",
                None,
            ),
            ..Default::default()
        };
        let mut body = json!({"model": "m", "input": "hi", "reasoning": {"effort": "high", "summary": "auto"}});
        let eff = responses_choice(&body).unwrap().unwrap();
        let opts = responses_reasoning(&multi, &eff).unwrap().unwrap();
        apply_responses_reasoning(&mut body, &opts);
        assert_eq!(body["chat_template_kwargs"]["reasoning_effort"], "high");
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(body["reasoning"], json!({"effort": "high", "summary": "auto"}));

        let mut off_body = json!({"model": "m", "input": "hi", "reasoning": {"effort": "none", "summary": "concise"}});
        let eff = responses_choice(&off_body).unwrap().unwrap();
        let opts = responses_reasoning(&multi, &eff).unwrap().unwrap();
        apply_responses_reasoning(&mut off_body, &opts);
        assert_eq!(off_body["chat_template_kwargs"]["reasoning_effort"], "off");
        assert_eq!(off_body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(off_body["reasoning"], json!({"summary": "concise"}));

        let toggle = ClientModel {
            name: "Toggle".into(),
            reasoning: crate::reasoning::Reasoning::from_template("{% if enable_thinking %}{% endif %}", None),
            ..Default::default()
        };
        let mut t_body = json!({"model": "m", "input": "hi", "reasoning": {"effort": "medium"}});
        let opts = responses_reasoning(&toggle, &responses_choice(&t_body).unwrap().unwrap()).unwrap().unwrap();
        apply_responses_reasoning(&mut t_body, &opts);
        assert_eq!(t_body["chat_template_kwargs"]["enable_thinking"], true);
        assert!(t_body.get("reasoning").is_none());

        assert!(responses_choice(&json!({"model": "m", "reasoning": {"effort": 42}})).is_err());
    }

    #[test]
    fn lan_allows_modern_client_fields() {
        let codex = json!({
            "model": "m",
            "instructions": "Be brief",
            "input": [{"role": "user", "content": "hi"}],
            "prompt_cache_key": "session-1",
            "prompt_cache_retention": "in_memory",
            "safety_identifier": "user-1",
            "verbosity": "low",
            "reasoning": {"effort": "medium"},
            "stream": true
        });
        assert!(inference_fields(&codex, false));
        let anthropic = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "cache_control": {"type": "ephemeral"},
            "max_tokens": 128
        });
        assert!(inference_fields(&anthropic, false));
    }

    async fn local_call(app: &Router, mut req: axum::http::Request<Body>) -> Response {
        use tower::ServiceExt;
        req.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 50000))));
        app.clone().oneshot(req).await.unwrap()
    }

    #[tokio::test]
    async fn the_first_run_guide_is_finished_through_settings() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("settings.json"), r#"{"ui":{"onboarding":"pending","accent":"teal"}}"#).unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let app = router(mgr.clone());
        let put = |ui: Value| {
            axum::http::Request::put("/lmm/settings")
                .header("host", format!("127.0.0.1:{}", crate::config::DEFAULT_GATEWAY_PORT))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "ui": ui }).to_string()))
                .unwrap()
        };
        assert_eq!(local_call(&app, put(json!({"onboarding": "later"}))).await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(config::load_settings(temp.path()).unwrap().ui.onboarding.as_deref(), Some("pending"));
        let (status, v) = body(local_call(&app, put(json!({"onboarding": "done"}))).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["ui"]["onboarding"], "done");
        let saved = config::load_settings(temp.path()).unwrap();
        assert_eq!(saved.ui.onboarding.as_deref(), Some("done"));
        assert_eq!(saved.ui.extra["accent"], "teal", "fields from a newer version stay");
    }

    #[tokio::test]
    async fn local_variants_and_count_tokens_work_without_loading_models() {
        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        mgr.catalog.write().await.push(crate::detect::CatalogEntry {
            id: "demo-q4".into(),
            display_name: "Demo".into(),
            format: crate::detect::ModelFormat::Gguf,
            path: None,
            shard_count: 1,
            size_bytes: 1 << 30,
            source: "folder".into(),
            repo: None,
            model_ref: None,
            gguf: Some(crate::detect::gguf::GgufInfo {
                context_length: Some(32768),
                reasoning: crate::reasoning::Reasoning::from_template(
                    "{% if reasoning_effort not in ['off', 'low', 'high'] %}{% endif %}",
                    None,
                ),
                ..Default::default()
            }),
            quant: Some("Q4_K_M".into()),
            is_draft: false,
            mmproj: None,
            draft_candidates: vec![],
            engines: vec!["llamacpp".into()],
            preferred_engine: Some("llamacpp".into()),
        });
        let app = router(mgr.clone());

        // Local /variants/v1/models lists effort-suffixed entries for local OpenAI clients.
        let req = axum::http::Request::get("/variants/v1/models").body(Body::empty()).unwrap();
        let (st, list) = body(local_call(&app, req).await).await;
        assert_eq!(st, StatusCode::OK);
        let ids: Vec<&str> = list["data"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
        assert!(ids.contains(&"demo-q4") && ids.contains(&"demo-q4:high") && ids.contains(&"demo-q4:off"), "{ids:?}");

        // /v1/messages/count_tokens answers immediately from prompt analysis without loading the model.
        let count_req = axum::http::Request::post("/v1/messages/count_tokens")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "model": "demo-q4",
                    "system": "You are helpful.",
                    "messages": [{"role": "user", "content": "hello world"}],
                    "tools": [{"name": "read", "description": "Read a file", "input_schema": {"type": "object"}}]
                })
                .to_string(),
            ))
            .unwrap();
        let (st, counted) = body(local_call(&app, count_req).await).await;
        assert_eq!(st, StatusCode::OK);
        assert!(counted["input_tokens"].as_u64().unwrap_or(0) > 20, "{counted}");
        assert!(mgr.instances.read().await.is_empty(), "count_tokens must not wake unloaded models");

        // Unknown models still return 404.
        let missing_req = axum::http::Request::post("/v1/messages/count_tokens")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"model": "missing", "messages": [{"role": "user", "content": "hi"}]}).to_string()))
            .unwrap();
        assert_eq!(local_call(&app, missing_req).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn anthropic_messages_bridges_to_openai_only_engine() {
        // Start a mock OpenAI-only engine that does not implement /v1/messages.
        let mock = Router::new().route(
            "/v1/chat/completions",
            post(|Json(req): Json<Value>| async move {
                if req["stream"] == json!(true) {
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Bridged \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_7\",\"function\":{\"name\":\"ls\",\"arguments\":\"{\\\"p\\\":\\\".\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":60,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":40}}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (StatusCode::OK, [(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                } else {
                    Json(json!({
                        "id": "cmpl_9",
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "reasoning_content": "step",
                                "content": "Hello via OpenAI",
                                "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"a\"}"}}]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {"prompt_tokens": 50, "completion_tokens": 15, "prompt_tokens_details": {"cached_tokens": 30}}
                    }))
                    .into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let inst =
            crate::manager::tests::test_external_instance("mlx-model", "mlx-lm", &format!("http://{addr}/v1"), vec!["openai".into()]);
        mgr.instances.write().await.insert("mlx-model".into(), inst.clone());
        let app = router(mgr.clone());

        // Non-streaming /v1/messages bridges cleanly.
        let req = axum::http::Request::post("/v1/messages")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "model": "mlx-model",
                    "max_tokens": 128,
                    "system": "Be concise",
                    "messages": [{"role": "user", "content": "hi"}],
                    "tools": [{"name": "read", "description": "Read", "input_schema": {"type": "object"}}]
                })
                .to_string(),
            ))
            .unwrap();
        let (st, msg) = body(local_call(&app, req).await).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(msg["type"], "message");
        assert_eq!(msg["stop_reason"], "tool_use");
        assert_eq!(msg["content"][0]["type"], "thinking");
        assert_eq!(msg["content"][1]["text"], "Hello via OpenAI");
        assert_eq!(msg["content"][2]["name"], "read");
        assert_eq!(msg["usage"], json!({"input_tokens": 20, "cache_read_input_tokens": 30, "output_tokens": 15}));

        // Streaming /v1/messages bridges OpenAI SSE into valid Anthropic SSE events.
        let stream_req = axum::http::Request::post("/v1/messages")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "model": "mlx-model",
                    "max_tokens": 128,
                    "stream": true,
                    "messages": [{"role": "user", "content": "hi"}]
                })
                .to_string(),
            ))
            .unwrap();
        let resp = local_call(&app, stream_req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let raw = String::from_utf8(axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        assert!(raw.contains("event: message_start"), "{raw}");
        assert!(raw.contains("thinking_delta"), "{raw}");
        assert!(raw.contains("text_delta"), "{raw}");
        assert!(raw.contains("input_json_delta"), "{raw}");
        assert!(raw.contains("\"stop_reason\":\"tool_use\""), "{raw}");
        assert!(raw.contains("event: message_stop"), "{raw}");
        // Wait briefly for the spawned stream task to finalize the tracker.
        for _ in 0..20 {
            if inst.monitor.view().totals.requests == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(inst.monitor.view().totals.requests, 2);
        let last = inst.monitor.view().last.unwrap();
        assert_eq!((last.prompt_tokens, last.cached_tokens, last.completion_tokens), (Some(60), Some(40), Some(12)));

        server_task.abort();
    }

    /// A model served by a stub engine outside the app; its answer depends on the request body.
    async fn stub_model(
        mgr: &Shared,
        engine: &str,
        api: &[&str],
        path: &str,
        answer: fn(Value) -> Response,
    ) -> Arc<crate::manager::Instance> {
        let stub = Router::new().route(path, post(move |Json(v): Json<Value>| async move { answer(v) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, stub).await });
        let inst = crate::manager::tests::test_external_instance("stub", engine, &base, api.iter().map(|a| a.to_string()).collect());
        mgr.instances.write().await.insert("stub".into(), inst.clone());
        inst
    }

    async fn local_post(mgr: &Shared, path: &str, v: Value) -> (StatusCode, String) {
        let req = axum::http::Request::post(path).header(header::CONTENT_TYPE, "application/json").body(Body::from(v.to_string())).unwrap();
        let resp = local_call(&router(mgr.clone()), req).await;
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn event_stream(text: String) -> Response {
        ([(header::CONTENT_TYPE, "text/event-stream")], text).into_response()
    }

    #[tokio::test]
    async fn only_clients_that_ask_get_the_usage_chunk() {
        // llama-server puts its timings into the last chunk, which is the usage one when asked for it.
        fn engine(v: Value) -> Response {
            let timings = json!({"prompt_n": 4, "predicted_n": 2, "predicted_per_second": 50.0});
            let mut end = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
            let mut chunks = vec![json!({"choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": null}]})];
            if v["stream_options"]["include_usage"] == true {
                let usage = json!({"prompt_tokens": 9, "completion_tokens": 2, "prompt_tokens_details": {"cached_tokens": 5}});
                chunks.extend([end, json!({"choices": [], "usage": usage, "timings": timings})]);
            } else {
                end["timings"] = timings;
                chunks.push(end);
            }
            event_stream(chunks.iter().map(|c| format!("data: {c}\n\n")).collect::<String>() + "data: [DONE]\n\n")
        }
        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let inst = stub_model(&mgr, "llamacpp", &["openai"], "/v1/chat/completions", engine).await;
        let ask = json!({"model": "stub", "stream": true, "messages": [{"role": "user", "content": "hi"}]});
        let chunks = |text: &str| -> Vec<Value> {
            assert!(text.ends_with("}\n\ndata: [DONE]\n\n"), "{text:?}");
            text.split("\n\n").filter_map(|l| serde_json::from_str(l.strip_prefix("data: ")?).ok()).collect()
        };

        let (_, text) = local_post(&mgr, "/v1/chat/completions", ask.clone()).await;
        let got = chunks(&text);
        assert!(got.iter().all(|c| c["choices"][0].is_object()), "{text}");
        assert_eq!(got.len(), 2, "{text}");
        assert_eq!((got[1]["choices"][0]["finish_reason"].as_str(), got[1]["timings"]["predicted_n"].as_u64()), (Some("stop"), Some(2)));
        assert!(got.iter().all(|c| c.get("usage").is_none()), "{text}");
        // The monitor still knows what the engine counted.
        while inst.monitor.view().last.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let last = inst.monitor.view().last.unwrap();
        assert_eq!((last.prompt_tokens, last.cached_tokens, last.completion_tokens), (Some(9), Some(5), Some(2)));

        let mut asked = ask.clone();
        asked["stream_options"] = json!({"include_usage": true});
        let (_, text) = local_post(&mgr, "/v1/chat/completions", asked).await;
        assert_eq!(chunks(&text).last().unwrap()["usage"]["prompt_tokens"], 9, "{text}");
        let mut declined = ask;
        declined["stream_options"] = json!({"include_usage": false});
        let (_, text) = local_post(&mgr, "/v1/chat/completions", declined).await;
        assert_eq!(chunks(&text).len(), 2, "{text}");
    }

    #[test]
    fn hiding_the_usage_chunk_changes_nothing_else() {
        let hide = |text: &str, size: usize| {
            let mut filter = HideUsage::default();
            let mut out: Vec<u8> = text.as_bytes().chunks(size).flat_map(|c| filter.feed(c)).collect();
            out.extend(filter.end());
            String::from_utf8(out).unwrap()
        };
        let same = concat!(
            ": ping\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"the \\\"usage\\\" 字\"},\"finish_reason\":null}],\"usage\":null}\r\n\r\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1}}\n\n",
            "data: {\"choices\":[{\"index\":1,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"error\":{\"message\":\"x\"}}\n\ndata: broken",
        );
        let usage = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1}}\n\n";
        for size in [1, 7, 4096] {
            assert_eq!(hide(same, size), same);
            assert_eq!(hide(&format!("{usage}{same}"), size), same);
        }
        // Azure's first chunk has no choices either, but no usage: not ours to hide.
        let filters = "data: {\"choices\":[],\"prompt_filter_results\":[]}\n\n";
        assert_eq!(hide(filters, 4096), filters);
    }

    #[tokio::test]
    async fn bridged_messages_report_engine_errors_the_anthropic_way() {
        fn engine(v: Value) -> Response {
            match v["messages"][0]["content"].as_str().unwrap() {
                // LM Studio answers 200 with an error for some requests.
                "ok" => Json(json!({"error": "Unexpected endpoint"})).into_response(),
                "late" => event_stream(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: {\"error\":{\"message\":\"boom\"}}\n\n".into(),
                ),
                "busy" => (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "7")], Json(json!({"error":{"message":"updating"}})))
                    .into_response(),
                _ => (StatusCode::BAD_REQUEST, "plain text").into_response(),
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let inst = stub_model(&mgr, "external:lmstudio", &["openai"], "/v1/chat/completions", engine).await;
        let ask = |text: &str, stream: bool| json!({"model": "stub", "max_tokens": 8, "stream": stream, "messages": [{"role": "user", "content": text}]});
        let (status, text) = local_post(&mgr, "/v1/messages", ask("ok", false)).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((v["type"].as_str(), v["error"]["message"].as_str()), (Some("error"), Some("Unexpected endpoint")));
        assert_eq!(inst.monitor.view().last.unwrap().result(), "failed");
        let (status, text) = local_post(&mgr, "/v1/messages", ask("late", true)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("event: error") && text.contains("boom") && !text.contains("message_stop"), "{text}");
        let (status, text) = local_post(&mgr, "/v1/messages", ask("other", true)).await;
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            (status, v["type"].as_str(), v["error"]["message"].as_str()),
            (StatusCode::BAD_REQUEST, Some("error"), Some("plain text"))
        );
        let req = axum::http::Request::post("/v1/messages").body(Body::from(ask("busy", true).to_string())).unwrap();
        let resp = local_call(&router(mgr.clone()), req).await;
        assert_eq!((resp.status(), resp.headers()[header::RETRY_AFTER].to_str().unwrap()), (StatusCode::SERVICE_UNAVAILABLE, "7"));
        // The gateway's own refusals have the same form.
        let (status, text) = local_post(&mgr, "/v1/messages", json!({"model": "missing", "messages": []})).await;
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((status, v["type"].as_str()), (StatusCode::NOT_FOUND, Some("error")), "{text}");
    }

    #[tokio::test]
    async fn counting_tokens_does_not_count_as_using_the_model() {
        fn engine(v: Value) -> Response {
            match v["messages"][0]["content"].as_str().unwrap() {
                "odd" => Json(json!({"error": "no"})).into_response(),
                _ => Json(json!({"input_tokens": 77})).into_response(),
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let inst = stub_model(&mgr, "llamacpp", &["openai", "anthropic"], "/v1/messages/count_tokens", engine).await;
        *inst.upstream_model.write().await = "Upstream/Name".into();
        let ask = |model: &str, text: &str| json!({"model": model, "messages": [{"role": "user", "content": text}]});
        // A local client may use the engine's own name for the model, as with /v1/messages.
        for model in ["stub", "Upstream/Name"] {
            let (status, text) = local_post(&mgr, "/v1/messages/count_tokens", ask(model, "hello")).await;
            assert_eq!((status, text.as_str()), (StatusCode::OK, "{\"input_tokens\":77}"), "{model}");
        }
        let (status, text) = local_post(&mgr, "/v1/messages/count_tokens", ask("stub", "odd")).await;
        assert!(status == StatusCode::OK && text.contains("input_tokens"), "{text}");
        // Idle unloading goes by these, and Claude Code counts before every message.
        assert_eq!(inst.last_used.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(inst.requests.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn diagnostics_leave_out_requests_from_before_this_load() {
        let temp = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(temp.path(), 64 << 30);
        let inst = crate::manager::tests::test_external_instance("stub", "llamacpp", "http://127.0.0.1:1/v1", vec!["openai".into()]);
        let mut inst = Arc::into_inner(inst).unwrap();
        inst.started_at = crate::manager::now();
        let loaded = inst.started_at * 1000;
        mgr.instances.write().await.insert("stub".into(), Arc::new(inst));
        let used = |started_ms: u64| crate::requests::Entry {
            id: 0,
            kind: Default::default(),
            run_id: None,
            model_id: "stub".into(),
            engine_id: "llamacpp".into(),
            caller: Default::default(),
            result: "done",
            record: monitor::RequestRecord {
                started_ms,
                status: 200,
                prompt_tokens: Some(40_000),
                cached_tokens: Some(0),
                ..Default::default()
            },
        };
        let codes = || async {
            let req =
                axum::http::Request::get("/lmm/models/stub/monitor").header(header::HOST, "127.0.0.1:11500").body(Body::empty()).unwrap();
            let (_, v) = body(local_call(&router(mgr.clone()), req).await).await;
            let codes: Vec<String> = v["diagnostics"].as_array().unwrap().iter().map(|d| d["code"].as_str().unwrap().to_owned()).collect();
            (v["recent"].as_array().unwrap().len(), codes)
        };
        // Loaded with 32768 tokens now. An earlier load had room for this conversation.
        mgr.requests.add(used(loaded - 60_000));
        assert_eq!(codes().await, (1, vec![]));
        // The first request after a load always finds an empty cache.
        mgr.requests.add(used(loaded + 1));
        assert_eq!(codes().await, (2, vec!["context_near_full".to_string()]));
    }
}
