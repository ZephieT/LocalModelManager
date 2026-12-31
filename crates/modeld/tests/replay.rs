//! Replays requests the way real clients send them (Open WebUI, OpenCode, LM Studio
//! Bionic, Claude Code) through a modeld that runs the fake engine from tools/smoke,
//! and checks what the client gets back and what reached the engine. Each file in
//! tests/replay is one request; its `source` says whether it was captured from the
//! client or reconstructed from the client's code or docs.
//!
//! Needs python3 for the fake engine. No real model is used.
#![cfg(unix)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const MODEL: &str = "tiny-test-q4_k_m";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

struct Modeld {
    child: Child,
    base: String,
    record: PathBuf,
    dir: tempfile::TempDir,
}

impl Drop for Modeld {
    fn drop(&mut self) {
        // SIGTERM lets modeld stop the fake engine it started.
        let _ = Command::new("kill").arg(self.child.id().to_string()).status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// With `record` the fake engine writes down what it got and keeps its answers short.
async fn start(with_record: bool) -> Modeld {
    let smoke = repo().join("tools/smoke");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("engines")).unwrap();
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::copy(smoke.join("fake.toml"), root.join("engines/fake.toml")).unwrap();
    std::fs::copy(smoke.join("tiny-test-Q4_K_M.gguf"), root.join("models/tiny-test-Q4_K_M.gguf")).unwrap();
    let port = free_port();
    let config = format!(
        "gateway_port = {port}\nbackend_port_start = {}\nmodel_dirs = [{:?}]\nprobe_ports = []\n[engine_paths]\nfake = {:?}\n",
        free_port(),
        root.join("models"),
        smoke.join("fake-engine"),
    );
    std::fs::write(root.join("config.toml"), config).unwrap();
    let record = root.join("engine-requests.jsonl");
    let mut command = Command::new(env!("CARGO_BIN_EXE_modeld"));
    if with_record {
        command.env("LMM_REPLAY_RECORD", &record);
    }
    let child = command
        .env("LMM_CONFIG_DIR", root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("HF_HUB_CACHE", root.join("hf-cache"))
        .env("LLAMA_CACHE", root.join("llama-cache"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start modeld");
    let modeld = Modeld { child, base: format!("http://127.0.0.1:{port}"), record, dir };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if http.get(format!("{}/lmm/status", modeld.base)).send().await.is_ok_and(|r| r.status().is_success()) {
            break;
        }
        assert!(Instant::now() < deadline, "modeld did not start");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    modeld
}

fn fill(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace("{model}", MODEL).replace("{key}", "unused-key")),
        Value::Array(a) => Value::Array(a.iter().map(fill).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), fill(v))).collect()),
        other => other.clone(),
    }
}

/// Each `pointer: value` pair must match exactly.
fn check_json(what: &str, got: &Value, want: &Value) {
    for (pointer, expected) in want.as_object().into_iter().flatten() {
        assert_eq!(got.pointer(pointer), Some(expected), "{what}: {pointer} in {got}");
    }
}

/// `pointer: {fields}`: the array at pointer holds an object with these fields.
fn check_contains(what: &str, got: &Value, want: &Value) {
    for (pointer, fields) in want.as_object().into_iter().flatten() {
        let items = got.pointer(pointer).and_then(Value::as_array).unwrap_or_else(|| panic!("{what}: no array at {pointer} in {got}"));
        let matches = |item: &Value| fields.as_object().unwrap().iter().all(|(k, v)| item.get(k) == Some(v));
        assert!(items.iter().any(matches), "{what}: nothing like {fields} at {pointer} in {got}");
    }
}

fn engine_requests(path: &Path) -> Vec<Value> {
    let Ok(file) = std::fs::File::open(path) else { return vec![] };
    std::io::BufReader::new(file).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()).collect()
}

async fn replay(modeld: &Modeld, http: &reqwest::Client, name: &str, fixture: &Value) {
    let fixture = fill(fixture);
    let req = &fixture["request"];
    let expect = &fixture["expect"];
    let url = format!("{}{}", modeld.base, req["path"].as_str().unwrap());
    let method = reqwest::Method::from_bytes(req["method"].as_str().unwrap().as_bytes()).unwrap();
    let mut builder = http.request(method, url).timeout(Duration::from_secs(60));
    for (k, v) in req["headers"].as_object().into_iter().flatten() {
        builder = builder.header(k, v.as_str().unwrap());
    }
    if !req["body"].is_null() {
        builder = builder.body(req["body"].to_string());
    }
    let seen_before = engine_requests(&modeld.record).len();
    let resp = builder.send().await.unwrap_or_else(|e| panic!("{name}: {e}"));
    let status = resp.status().as_u16();
    let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let text = resp.text().await.unwrap();
    assert_eq!(status as u64, expect["status"].as_u64().unwrap(), "{name}: status, body {text}");
    if let Some(ct) = expect["content_type"].as_str() {
        assert!(content_type.starts_with(ct), "{name}: content type {content_type}");
    }
    for needle in expect["body_contains"].as_array().into_iter().flatten() {
        assert!(text.contains(needle.as_str().unwrap()), "{name}: {needle} not in {text}");
    }
    if expect["json"].is_object() || expect["json_contains"].is_object() {
        let body: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: not JSON ({e}): {text}"));
        check_json(name, &body, &expect["json"]);
        check_contains(name, &body, &expect["json_contains"]);
    }
    if let Some(engine) = expect["engine"].as_object() {
        let requests = engine_requests(&modeld.record);
        let path = engine["path"].as_str().unwrap();
        let sent = requests[seen_before..]
            .iter()
            .rev()
            .find(|r| r["path"] == path)
            .unwrap_or_else(|| panic!("{name}: the engine got no request on {path}"));
        let body = &sent["body"];
        check_json(&format!("{name} (engine)"), body, &engine.get("json").cloned().unwrap_or(json!({})));
        for pointer in engine.get("absent").and_then(Value::as_array).into_iter().flatten() {
            let pointer = pointer.as_str().unwrap();
            assert!(body.pointer(pointer).is_none(), "{name}: the engine got {pointer} in {body}");
        }
    }
}

#[tokio::test]
async fn client_requests_replay_against_the_gateway() {
    let modeld = start(true).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/replay");
    let mut files: Vec<_> =
        std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension() == Some("json".as_ref())).collect();
    files.sort();
    assert!(files.len() >= 10, "fixtures missing in {}", dir.display());
    for file in files {
        let name = file.file_stem().unwrap().to_string_lossy().into_owned();
        let fixture: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        for key in ["client", "source", "request", "expect"] {
            assert!(!fixture[key].is_null(), "{name}: missing {key}");
        }
        // A misspelled check would pass without checking anything.
        for key in fixture["expect"].as_object().unwrap().keys() {
            let known = ["status", "content_type", "body_contains", "json", "json_contains", "engine"];
            assert!(known.contains(&key.as_str()), "{name}: unknown check {key}");
        }
        replay(&modeld, &http, &name, &fixture).await;
    }
}

/// Quitting doesn't wait for a long answer to end: it runs on for a moment, then the
/// model stops, and a request that comes in meanwhile starts none.
#[tokio::test]
async fn quitting_ends_a_long_answer_and_leaves_no_engine_behind() {
    let mut modeld = start(false).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let body = json!({"model": MODEL, "stream": true, "max_tokens": 3000, "messages": [{"role": "user", "content": "hi"}]});
    let mut answer = http.post(format!("{}/v1/chat/completions", modeld.base)).json(&body).send().await.unwrap();
    assert!(answer.chunk().await.unwrap().is_some());
    let running: Value = serde_json::from_slice(&std::fs::read(modeld.dir.path().join("running.json")).unwrap()).unwrap();
    let engine = running.pointer("/engines/0/pid").and_then(Value::as_u64).unwrap_or_else(|| panic!("no engine in {running}"));

    let asked = Instant::now();
    assert!(Command::new("kill").arg(modeld.child.id().to_string()).status().unwrap().success());
    let reading = tokio::spawn(async move { while matches!(answer.chunk().await, Ok(Some(_))) {} });
    while modeld.child.try_wait().unwrap().is_none() {
        assert!(asked.elapsed() < Duration::from_secs(15), "still waiting for the answer");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(asked.elapsed() > Duration::from_secs(2), "the answer got a moment: {:?}", asked.elapsed());
    tokio::time::timeout(Duration::from_secs(5), reading).await.expect("the client sees the end").unwrap();
    assert!(
        !Command::new("kill").args(["-0", &engine.to_string()]).stderr(Stdio::null()).status().unwrap().success(),
        "the engine still runs"
    );
}
