//! With a proxy set for the whole system, only the update check may use it. Requests to
//! engines, other managers and remote servers carry prompts and keys, and a proxy often
//! can't reach their addresses anyway.
//!
//! Environment variables stand in for the system's proxy settings: reqwest treats both
//! alike, and `no_proxy()` turns both off. Needs python3 for the fake engine.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const MODEL: &str = "tiny-test-q4_k_m";

type Seen = Arc<Mutex<Vec<String>>>;

/// Reads one request, notes it down and answers with what `reply` makes of its first line.
fn serve(reply: fn(&str) -> (u16, String)) -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Seen::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || answer(stream, &log, reply));
        }
    });
    (port, seen)
}

fn answer(mut stream: TcpStream, log: &Mutex<Vec<String>>, reply: fn(&str) -> (u16, String)) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut got = Vec::new();
    let mut part = [0; 4096];
    loop {
        let text = String::from_utf8_lossy(&got).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
            if body.len() >= length.unwrap_or(0) {
                break;
            }
        }
        match stream.read(&mut part) {
            Ok(n) if n > 0 => got.extend_from_slice(&part[..n]),
            _ => return,
        }
    }
    let text = String::from_utf8_lossy(&got).into_owned();
    let first = text.lines().next().unwrap_or_default().to_owned();
    log.lock().unwrap().push(text);
    let (status, body) = reply(&first);
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// An OpenAI-compatible server, which is also what another manager looks like.
fn remote(first: &str) -> (u16, String) {
    if first.contains("/v1/models") {
        return (200, json!({"object": "list", "data": [{"id": "far-model", "object": "model"}]}).to_string());
    }
    if first.contains("/chat/completions") {
        let message = json!({"role": "assistant", "content": "hello from afar"});
        let choice = json!({"index": 0, "message": message, "finish_reason": "stop"});
        return (200, json!({"id": "1", "object": "chat.completion", "model": "far-model", "choices": [choice]}).to_string());
    }
    (404, "{}".into())
}

struct Modeld {
    child: Child,
    base: String,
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
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn start(root: &Path, remote_port: u16, proxy_port: u16) -> Modeld {
    let smoke = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/smoke").canonicalize().unwrap();
    std::fs::create_dir_all(root.join("engines")).unwrap();
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::copy(smoke.join("fake.toml"), root.join("engines/fake.toml")).unwrap();
    std::fs::copy(smoke.join("tiny-test-Q4_K_M.gguf"), root.join("models/tiny-test-Q4_K_M.gguf")).unwrap();
    let port = free_port();
    let config = format!(
        "gateway_port = {port}\nbackend_port_start = {}\nmodel_dirs = [{:?}]\nprobe_ports = [{remote_port}]\n[engine_paths]\nfake = {:?}\n\
         [[remote_servers]]\nname = \"far\"\nbase_url = \"http://127.0.0.1:{remote_port}/v1\"\napi_key = \"far-key\"\n",
        free_port(),
        root.join("models"),
        smoke.join("fake-engine"),
    );
    std::fs::write(root.join("config.toml"), config).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_modeld"));
    for name in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        command.env(name, format!("http://127.0.0.1:{proxy_port}"));
    }
    let child = command
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("LMM_CONFIG_DIR", root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("HF_HUB_CACHE", root.join("hf-cache"))
        .env("LLAMA_CACHE", root.join("llama-cache"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start modeld");
    Modeld { child, base: format!("http://127.0.0.1:{port}") }
}

#[tokio::test]
async fn only_the_update_check_goes_through_a_proxy() {
    let (remote_port, at_remote) = serve(remote);
    let (proxy_port, at_proxy) = serve(|_| (502, "{}".into()));
    let dir = tempfile::tempdir().unwrap();
    let modeld = start(dir.path(), remote_port, proxy_port);
    let http = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(60)).build().unwrap();
    let post = |path: &str, body: Value| http.post(format!("{}{path}", modeld.base)).json(&body).send();

    let deadline = Instant::now() + Duration::from_secs(30);
    while !http.get(format!("{}/lmm/status", modeld.base)).send().await.is_ok_and(|r| r.status().is_success()) {
        assert!(Instant::now() < deadline, "modeld did not start");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // A local engine: loading it, health checks, a chat, a speed test.
    let chat = |model: &str| json!({"model": model, "max_tokens": 5, "messages": [{"role": "user", "content": "private words"}]});
    assert_eq!(post("/v1/chat/completions", chat(MODEL)).await.unwrap().status(), 200);
    let job: Value = post(&format!("/lmm/models/{MODEL}/bench"), json!({"repeats": 1})).await.unwrap().json().await.unwrap();
    let job = job["job"].as_str().unwrap_or_else(|| panic!("no job in {job}")).to_owned();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let state: Value = http.get(format!("{}/lmm/jobs/{job}", modeld.base)).send().await.unwrap().json().await.unwrap();
        if state["status"] != "running" {
            break;
        }
        assert!(Instant::now() < deadline, "the speed test did not end");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // A server the user added, with its key.
    let models: Value = http.get(format!("{}/v1/models", modeld.base)).send().await.unwrap().json().await.unwrap();
    let ids: Vec<&str> = models["data"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
    let far = ids.iter().find(|id| id.contains("far-model")).unwrap_or_else(|| panic!("no remote model in {ids:?}"));
    assert_eq!(post("/v1/chat/completions", chat(far)).await.unwrap().status(), 200);
    let address = format!("http://127.0.0.1:{remote_port}");
    let _ = post("/lmm/remotes/test", json!({"base_url": format!("{address}/v1"), "api_key": "far-key"})).await.unwrap();
    // Pairing with another manager. This one doesn't know codes, but it must be asked directly.
    let _ = post("/lmm/remotes/pair", json!({"name": "study", "address": address, "code": "12345678"})).await.unwrap();
    post("/lmm/rescan", json!({})).await.unwrap();

    let direct = at_remote.lock().unwrap().join("\n");
    for wanted in ["private words", "far-key", "POST /pair", "12345678"] {
        assert!(direct.contains(wanted), "the remote server never got {wanted}: {direct}");
    }
    assert_eq!(*at_proxy.lock().unwrap(), Vec::<String>::new(), "requests that belong to the local network");

    // The proxy refuses, so nothing leaves this computer.
    let check = post("/lmm/updates/check", json!({})).await.unwrap();
    assert_eq!(check.status(), 502);
    let seen = at_proxy.lock().unwrap().clone();
    assert!(!seen.is_empty(), "the update check ignored the proxy");
    assert!(seen.iter().all(|r| r.starts_with("CONNECT api.github.com:443 ")), "{seen:?}");
}
