//! Ollama's embedding endpoints, answered by the engine's OpenAI `/embeddings`.

use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::residency::KeepFields;
use super::{engine_error, err, idle_message, inference_fields, remote_rejection, request_error, send_within, Shared, FIRST_RESPONSE};
use crate::monitor;

/// `/api/embed` takes one text or several (`input`) and returns `embeddings`.
/// The older `/api/embeddings` takes one `prompt` and returns `embedding`.
pub(super) async fn ollama_embed(State(mgr): State<Shared>, remote: bool, body: Bytes, legacy: bool) -> Response {
    let (started, arrived) = (Instant::now(), monitor::now_ms());
    let mut v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("body is not JSON: {e}")),
    };
    let keep = KeepFields::take(&mut v);
    if let Some(fields) = v.as_object_mut() {
        // Ollama cuts a text that is too long. The engine refuses it instead, and says so.
        fields.remove("truncate");
    }
    if remote && !inference_fields(&v, false) {
        return err(StatusCode::BAD_REQUEST, "unsupported inference parameters");
    }
    let model = v["model"].as_str().unwrap_or_default().to_string();
    let input = match (legacy, &v["input"]) {
        (true, _) => json!(v["prompt"].as_str().unwrap_or_default()),
        (false, Value::Null) => json!([]),
        (false, one @ Value::String(_)) => one.clone(),
        (false, Value::Array(many)) if many.iter().all(Value::is_string) => v["input"].clone(),
        _ => return err(StatusCode::BAD_REQUEST, "input must be a string or a list of strings"),
    };
    let inst = match mgr.instance_for(&model, remote).await {
        Ok(lease) => lease,
        Err(e) => {
            let path = if legacy { "/api/embeddings" } else { "/api/embed" };
            return crate::requests::refused(&mgr, &model, "ollama", path, false, arrived, request_error(e, remote)).await;
        }
    };
    keep.apply(&mgr, &inst, remote, &mut Value::Null);
    let load = started.elapsed();
    // Without a text, the request only loads the model.
    if input.as_str() == Some("") || input.as_array().is_some_and(Vec::is_empty) {
        return Json(answer(&model, vec![], &Value::Null, started, load, legacy)).into_response();
    }

    let mut request = json!({"model": *inst.upstream_model.read().await, "input": input, "encoding_format": "float"});
    if !v["dimensions"].is_null() {
        request["dimensions"] = v["dimensions"].clone();
    }
    let mut req = mgr.http.post(format!("{}/embeddings", inst.base_url)).json(&request);
    if let Some(k) = &inst.api_key {
        req = req.bearer_auth(k);
    }
    let mut t = inst.monitor.begin("ollama", if legacy { "/api/embeddings" } else { "/api/embed" }, false);
    t.estimate_prompt(&request);
    t.set_log_mark(inst.logs.total());
    let up = match send_within(req).await {
        Ok(up) => up,
        Err(e) => {
            t.fail(format!("engine did not answer: {e}"));
            t.finish();
            if remote {
                return err(StatusCode::SERVICE_UNAVAILABLE, "engine unavailable");
            }
            return err(StatusCode::BAD_GATEWAY, format!("engine did not answer: {e}"));
        }
    };
    let status = StatusCode::from_u16(up.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    t.set_status(status.as_u16());
    let text = tokio::time::timeout(FIRST_RESPONSE, up.text())
        .await
        .map_err(|_| idle_message(FIRST_RESPONSE))
        .and_then(|r| r.map_err(|e| e.to_string()));
    let parsed = text.as_ref().ok().and_then(|text| serde_json::from_str::<Value>(text).ok());
    if !status.is_success() {
        let message = monitor::error_text(parsed.as_ref(), text.unwrap_or_default().as_bytes());
        t.fail(message.clone());
        t.finish();
        return if remote { remote_rejection(status, parsed.as_ref()) } else { err(status, message) };
    }
    let Some((value, vectors)) = parsed.filter(|v| !engine_error(v)).and_then(|v| vectors(&v).map(|vectors| (v, vectors))) else {
        t.fail("engine sent no embeddings");
        t.finish();
        return err(StatusCode::SERVICE_UNAVAILABLE, "engine sent no embeddings");
    };
    t.observe(&value);
    t.finish();
    Json(answer(&model, vectors, &value["usage"]["prompt_tokens"], started, load, legacy)).into_response()
}

/// The vectors of an OpenAI embeddings answer, in the order of the inputs.
fn vectors(v: &Value) -> Option<Vec<Value>> {
    let mut rows: Vec<&Value> = v["data"].as_array()?.iter().collect();
    rows.sort_by_key(|r| r["index"].as_u64().unwrap_or(0));
    rows.into_iter().map(|r| Some(r["embedding"].as_array()?.clone().into())).collect()
}

fn answer(model: &str, vectors: Vec<Value>, tokens: &Value, started: Instant, load: Duration, legacy: bool) -> Value {
    if legacy {
        return json!({"embedding": vectors.into_iter().next().unwrap_or_else(|| json!([]))});
    }
    let mut out = json!({
        "model": model, "embeddings": vectors,
        "total_duration": started.elapsed().as_nanos() as u64, "load_duration": load.as_nanos() as u64,
    });
    if !tokens.is_null() {
        out["prompt_eval_count"] = tokens.clone();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_follow_the_order_of_the_inputs() {
        let v = json!({"data":[{"index":1,"embedding":[3.0]},{"index":0,"embedding":[1.0, 2.0]}]});
        assert_eq!(vectors(&v).unwrap(), vec![json!([1.0, 2.0]), json!([3.0])]);
        assert!(vectors(&json!({"data":[{"embedding":"base64"}]})).is_none());
        assert!(vectors(&json!({})).is_none());
        let one = answer("m", vectors(&v).unwrap(), &json!(4), Instant::now(), Duration::ZERO, true);
        assert_eq!(one, json!({"embedding":[1.0, 2.0]}));
        let none = answer("m", vec![], &Value::Null, Instant::now(), Duration::ZERO, false);
        assert_eq!(none["embeddings"], json!([]));
        assert!(none.get("prompt_eval_count").is_none());
    }
}
