//! The gate in front of the inference routes, closed while an in-app update waits
//! to restart the app: new requests get a 503 that says to try again, running
//! answers finish first.
//!
//! Each admitted request holds a [`Pass`] until its response body has been sent or
//! the client has gone, so [`Gate::active`] counts streams for as long as they run.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{OriginalUri, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::manager::Manager;

#[derive(Default)]
struct Inner {
    closed: AtomicBool,
    active: AtomicUsize,
}

#[derive(Default, Clone)]
pub struct Gate(Arc<Inner>);

struct Pass(Arc<Inner>);

impl Drop for Pass {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gate {
    fn enter(&self) -> Option<Pass> {
        // Counted before looking at `closed`, so a request that slips in while the gate
        // closes is either refused here or seen by `active`.
        self.0.active.fetch_add(1, Ordering::SeqCst);
        let pass = Pass(self.0.clone());
        (!self.0.closed.load(Ordering::SeqCst)).then_some(pass)
    }

    pub fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }

    pub fn open(&self) {
        self.0.closed.store(false, Ordering::SeqCst);
    }

    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }

    /// Inference requests that are still being answered.
    pub fn active(&self) -> usize {
        self.0.active.load(Ordering::SeqCst)
    }

    /// Waits until no request is being answered, at most `limit`. False when it gave up.
    pub async fn idle(&self, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        while self.active() > 0 {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

/// A response body that keeps its request counted until it has been sent.
struct Held {
    body: Body,
    _pass: Pass,
}

impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

/// Requests that make a model work: every POST to the client APIs except the lookup
/// `/api/show`, and the test chat in the app.
fn runs_a_model(method: &Method, path: &str) -> bool {
    if method != Method::POST || path == "/api/show" {
        return false;
    }
    !path.starts_with("/lmm/") || (path.starts_with("/lmm/models/") && path.ends_with("/test"))
}

/// Work that the restart would cut off: loading a model, a speed test, tuning and an
/// engine test. It isn't waited for, so none starts while the gate is closed.
fn starts_work(method: &Method, path: &str) -> bool {
    let model = path.strip_prefix("/lmm/models/").and_then(|rest| rest.rsplit_once('/')).map(|(_, action)| action);
    method == Method::POST && (matches!(model, Some("load" | "bench" | "autotune")) || path == "/lmm/engines/test")
}

pub(crate) async fn gate(State(mgr): State<Arc<Manager>>, req: Request, next: Next) -> Response {
    let path = req.extensions().get::<OriginalUri>().map_or(req.uri(), |uri| &uri.0).path().to_owned();
    if !runs_a_model(req.method(), &path) {
        if mgr.gate.is_closed() && starts_work(req.method(), &path) {
            return refused(&path);
        }
        return next.run(req).await;
    }
    let Some(pass) = mgr.gate.enter() else {
        return refused(&path);
    };
    next.run(req).await.map(|body| Body::new(Held { body, _pass: pass }))
}

fn refused(path: &str) -> Response {
    let message = "the app is about to restart to install an update; try again in a moment";
    let body = if path.starts_with("/api/") {
        json!({ "error": message })
    } else {
        json!({"error": {"type": "lmm_error", "code": "updating", "message": message}})
    };
    (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "30")], Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requests_that_run_a_model_are_held() {
        for (path, held) in [
            ("/v1/chat/completions", true),
            ("/v1/messages", true),
            ("/opencode/v1/chat/completions", true),
            ("/api/generate", true),
            ("/api/show", false),
            ("/lmm/models/a/test", true),
            ("/lmm/models/a/unload", false),
            ("/lmm/settings", false),
        ] {
            assert_eq!(runs_a_model(&Method::POST, path), held, "{path}");
        }
        assert!(!runs_a_model(&Method::GET, "/v1/models"));
        for (path, starts) in [
            ("/lmm/models/a/load", true),
            ("/lmm/models/a/bench", true),
            ("/lmm/models/a/autotune", true),
            ("/lmm/engines/test", true),
            ("/lmm/models/a/unload", false),
            ("/lmm/jobs/1/cancel", false),
            ("/lmm/models/a/preview", false),
        ] {
            assert_eq!(starts_work(&Method::POST, path), starts, "{path}");
        }
    }

    #[tokio::test]
    async fn a_closed_gate_refuses_new_requests_and_waits_for_running_ones() {
        let gate = Gate::default();
        let pass = gate.enter().unwrap();
        gate.close();
        assert!(gate.enter().is_none());
        assert_eq!(gate.active(), 1, "a refused request isn't counted");
        assert!(!gate.idle(Duration::from_millis(60)).await);
        let waiting = tokio::spawn({
            let gate = gate.clone();
            async move { gate.idle(Duration::from_secs(5)).await }
        });
        drop(pass);
        assert!(waiting.await.unwrap());
        gate.open();
        assert!(gate.enter().is_some());
    }

    #[tokio::test]
    async fn a_streamed_answer_counts_until_its_body_is_gone() {
        let gate = Gate::default();
        let held = Body::new(Held { body: Body::from("answer"), _pass: gate.enter().unwrap() });
        assert_eq!(held.size_hint().exact(), Some(6), "the length still reaches the client");
        assert_eq!(gate.active(), 1);
        assert_eq!(&axum::body::to_bytes(held, 100).await.unwrap()[..], b"answer");
        assert_eq!(gate.active(), 0);
    }

    #[tokio::test]
    async fn clients_are_told_to_retry_and_lookups_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(dir.path(), 16 << 30);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        mgr.config.write().await.gateway_port = port;
        let app = crate::server::router(mgr.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let post = |path: &str| mgr.http.post(format!("http://127.0.0.1:{port}{path}")).json(&json!({"model": "nobody"})).send();

        assert_eq!(post("/v1/chat/completions").await.unwrap().status(), 404);
        mgr.gate.close();
        let openai = post("/v1/chat/completions").await.unwrap();
        assert_eq!((openai.status().as_u16(), openai.headers()["retry-after"].to_str().unwrap()), (503, "30"));
        assert_eq!(openai.json::<serde_json::Value>().await.unwrap()["error"]["code"], "updating");
        let ollama = post("/api/chat").await.unwrap();
        assert_eq!(ollama.status(), 503);
        assert!(ollama.json::<serde_json::Value>().await.unwrap()["error"].is_string(), "Ollama clients expect a string");
        let models = mgr.http.get(format!("http://127.0.0.1:{port}/v1/models")).send().await.unwrap();
        assert_eq!(models.status(), 200);
        let load = post("/lmm/models/nobody/load").await.unwrap();
        assert_eq!(
            (load.status().as_u16(), load.json::<serde_json::Value>().await.unwrap()["error"]["code"].as_str()),
            (503, Some("updating"))
        );
        assert_eq!(mgr.gate.active(), 0);
        mgr.gate.open();
        assert_eq!(post("/v1/chat/completions").await.unwrap().status(), 404);
        assert_eq!(mgr.gate.active(), 0);
    }
}
