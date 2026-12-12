//! Finds OpenAI-compatible servers that are already running on this machine.

use std::time::Duration;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct RunningServer {
    pub port: u16,
    pub base_url: String,
    /// Best guess from response headers and endpoints: "llama-server", "lmstudio", "ollama", "openai-compatible".
    pub kind: String,
    pub models: Vec<String>,
}

pub async fn probe_running(ports: &[u16], skip: &[u16]) -> Vec<RunningServer> {
    let client = reqwest::Client::builder().timeout(Duration::from_millis(1500)).no_proxy().build().expect("http client");
    let mut tasks = Vec::new();
    for &port in ports.iter().filter(|p| !skip.contains(p)) {
        let client = client.clone();
        tasks.push(tokio::spawn(async move { probe_one(&client, port).await }));
    }
    let mut out = Vec::new();
    for t in tasks {
        if let Ok(Some(s)) = t.await {
            out.push(s);
        }
    }
    out
}

async fn probe_one(client: &reqwest::Client, port: u16) -> Option<RunningServer> {
    let base = format!("http://127.0.0.1:{port}/v1");
    let resp = client.get(format!("{base}/models")).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let server_hdr = resp.headers().get("server").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    let json: serde_json::Value = resp.json().await.ok()?;
    let models: Vec<String> = json["data"].as_array()?.iter().filter_map(|m| m["id"].as_str().map(str::to_string)).collect();
    let kind = if server_hdr.contains("llama") {
        "llama-server"
    } else if port == 1234 {
        "lmstudio"
    } else if port == 11434 {
        "ollama"
    } else {
        "openai-compatible"
    };
    Some(RunningServer { port, base_url: base, kind: kind.into(), models })
}
