//! Finds OpenAI-compatible servers that are already running on this machine.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct RunningServer {
    pub port: u16,
    pub base_url: String,
    /// Only identify the implementation if the server advertises it.
    pub kind: String,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ServiceStatus {
    Unchecked,
    Unreachable,
    AuthRequired,
    InvalidResponse,
    Online,
}

// A valid empty list means the server is reachable, even with no loaded models.
pub(crate) fn model_ids(json: &Value) -> Option<Vec<String>> {
    json.get("data")?
        .as_array()?
        .iter()
        .map(|m| {
            let id = m.get("id")?.as_str()?;
            (!id.trim().is_empty()).then(|| id.to_owned())
        })
        .collect()
}

pub(crate) async fn check_service(req: reqwest::RequestBuilder) -> Result<(String, Vec<String>, Value), ServiceStatus> {
    let resp = req.send().await.map_err(|_| ServiceStatus::Unreachable)?;
    if matches!(resp.status().as_u16(), 401 | 403) {
        return Err(ServiceStatus::AuthRequired);
    }
    if !resp.status().is_success() {
        return Err(ServiceStatus::InvalidResponse);
    }
    let header = resp.headers().get("server").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    let json = resp.json::<Value>().await.map_err(|_| ServiceStatus::InvalidResponse)?;
    let models = model_ids(&json).ok_or(ServiceStatus::InvalidResponse)?;
    let kind = if header.contains("ollama") {
        "ollama"
    } else if header.contains("lmstudio") || header.contains("lm studio") {
        "lmstudio"
    } else if header.contains("llama") {
        "llama-server"
    } else {
        "openai-compatible"
    };
    Ok((kind.to_string(), models, json))
}

pub async fn probe_running(ports: &[u16], skip: &[u16]) -> Vec<RunningServer> {
    probe_ports(ports, skip).await.0
}

pub(crate) async fn probe_ports(ports: &[u16], skip: &[u16]) -> (Vec<RunningServer>, HashMap<String, ServiceStatus>) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("http client");
    let mut seen: HashSet<_> = skip.iter().copied().collect();
    let mut tasks = Vec::new();
    for &port in ports {
        if !seen.insert(port) {
            continue;
        }
        let base_url = format!("http://127.0.0.1:{port}/v1");
        let req = client.get(format!("{base_url}/models"));
        tasks.push((port, base_url, tokio::spawn(check_service(req))));
    }
    let mut found = Vec::new();
    let mut statuses = HashMap::new();
    for (port, base_url, task) in tasks {
        let status = match task.await {
            Ok(Ok((kind, models, _))) => {
                found.push(RunningServer { port, base_url: base_url.clone(), kind, models });
                ServiceStatus::Online
            }
            Ok(Err(status)) => status,
            Err(_) => ServiceStatus::Unchecked,
        };
        statuses.insert(base_url, status);
    }
    (found, statuses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_model_lists_are_valid_but_unrelated_responses_are_not() {
        assert_eq!(model_ids(&json!({"data": []})), Some(vec![]));
        assert_eq!(model_ids(&json!({"data": [{"id": "sample"}]})), Some(vec!["sample".to_string()]));
        for json in [json!({"ok": true}), json!({"data": {}}), json!({"data": [{}]}), json!({"data": [{"id": " "}]})] {
            assert_eq!(model_ids(&json), None);
        }
    }
}
