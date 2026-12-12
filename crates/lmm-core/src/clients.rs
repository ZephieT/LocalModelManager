//! One opt-in record per local client. A background update must match the last
//! destination approved in the UI. Never persist the rest of a client's config.
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{config, open_webui, opencode, Manager};

pub type Thresholds = BTreeMap<String, u64>;

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum Client {
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "open-webui")]
    OpenWebUi,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Preview,
    Apply,
    Enable,
    Disable,
    Refresh,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub struct Link {
    pub path: PathBuf,
    pub url: String,
    // Generated OpenCode provider only. It contains an environment variable name, never a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub thresholds: Thresholds,
}

pub async fn configure(mgr: &Manager, client: Client, action: Action) -> Result<Value> {
    let _guard = mgr.client_lock.lock().await;
    configure_locked(mgr, client, action).await
}

pub fn load_thresholds(mgr: &Manager) -> Result<Thresholds> {
    let file = mgr.config_dir.join("compaction.json");
    if !file.try_exists()? {
        return Ok(Thresholds::new());
    }
    Ok(serde_json::from_slice(&std::fs::read(file)?)?)
}

async fn configure_locked(mgr: &Manager, client: Client, action: Action) -> Result<Value> {
    if matches!(action, Action::Enable | Action::Apply | Action::Refresh) && !config::issues(&mgr.config_dir).is_empty() {
        anyhow::bail!("repair the local configuration before changing client settings");
    }
    let record = mgr.config_dir.join(match client {
        Client::OpenCode => "opencode-sync.json",
        Client::OpenWebUi => "open-webui-sync.json",
    });
    let mut previous: Option<Link> = if record.try_exists()? { Some(serde_json::from_slice(&std::fs::read(&record)?)?) } else { None };
    // Opting out is local and remains possible if another file needs repair.
    // Parse the record first so we never delete a damaged configuration.
    if action == Action::Disable && previous.take().is_some() {
        std::fs::remove_file(&record)?;
    }
    if action == Action::Refresh && previous.is_none() {
        return Ok(Value::Null);
    }

    let save = matches!(action, Action::Apply | Action::Enable | Action::Refresh);
    let thresholds = match load_thresholds(mgr) {
        Err(_) if action == Action::Disable => Thresholds::new(),
        result => result?,
    };
    let cfg = mgr.config.read().await.clone();
    let url = cfg.local_openai_url();
    let mut applied = Thresholds::new();
    let probe = match client {
        Client::OpenCode => opencode::configure(mgr, &cfg, save, previous.as_ref(), &thresholds).await,
        Client::OpenWebUi => {
            let old = previous.as_ref().map(|link| (link.path.clone(), link.url.clone()));
            let last = previous.as_ref().map(|link| link.thresholds.clone()).unwrap_or_default();
            let ids = mgr.servable_models().await.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
            // A hidden model (e.g. auto-load off) has not been written yet.
            applied = last.clone();
            applied.retain(|id, _| thresholds.contains_key(id));
            for id in &ids {
                if let Some(value) = thresholds.get(id) {
                    applied.insert(id.clone(), *value);
                }
            }
            // Skip unchanged settings only when the approved destination still
            // matches. A previously hidden model may now have a pending edit.
            if action == Action::Refresh && previous.as_ref().is_some_and(|link| link.url == url && link.thresholds == applied) {
                return Ok(Value::Null);
            }
            tokio::task::spawn_blocking(move || open_webui::configure(&cfg, action, old, &ids, &thresholds, &last)).await?
        }
    };
    let mut enabled = previous.is_some();
    let mut data = match probe {
        Ok(data) => data,
        // Losing access to the client must never prevent opting out.
        Err(_) if !save => json!({"state":"unavailable"}),
        Err(err) => return Err(err),
    };
    if save && data["state"] == "current" && (enabled || action == Action::Enable) {
        let link = Link {
            thresholds: applied,
            path: serde_json::from_value(data["path"].clone())?,
            url,
            provider: data.pointer("/config/providers/lmm").cloned(),
        };
        if previous.as_ref() != Some(&link) {
            config::save_json(&record, &link)?;
        }
        enabled = true;
    }
    data["auto_sync"] = Value::Bool(enabled);
    Ok(data)
}

/// Validate the complete edit before persisting it. A failed client write
/// leaves the saved intent available for retry without changing engine settings.
pub async fn update_thresholds(mgr: &Manager, edits: BTreeMap<String, Option<u64>>) -> Result<Value> {
    let _guard = mgr.client_lock.lock().await;
    anyhow::ensure!(config::issues(&mgr.config_dir).is_empty(), "repair the local configuration before changing client settings");
    let mut values = load_thresholds(mgr)?;
    let code = configure_locked(mgr, Client::OpenCode, Action::Preview).await?;
    let web = configure_locked(mgr, Client::OpenWebUi, Action::Preview).await?;
    let models = &code["config"]["providers"]["lmm"]["models"];
    for (id, target) in edits {
        let Some(n) = target else {
            values.remove(&id);
            continue;
        };
        let context = models[&id]["limit"]["context"].as_u64().unwrap_or_default();
        anyhow::ensure!(n > 0 && n < context, "threshold must be positive and below the model context");
        if code["auto_sync"] == true {
            anyhow::ensure!(code["caps"][&id].as_u64().is_some_and(|cap| n <= cap), "threshold exceeds OpenCode input budget");
        }
        if web["auto_sync"] == true && web["cap"].as_u64().is_some_and(|cap| n > cap) {
            anyhow::bail!("threshold exceeds Open WebUI cap");
        }
        values.insert(id, n);
    }
    config::save_json(&mgr.config_dir.join("compaction.json"), &values)?;
    let mut result = json!({"thresholds":values});
    for (client, name, preview) in [(Client::OpenCode, "opencode", code), (Client::OpenWebUi, "open-webui", web)] {
        if preview["auto_sync"] != true {
            result[name] = json!("off");
            continue;
        }
        result[name] = match configure_locked(mgr, client, Action::Apply).await {
            Ok(data) => data["state"].clone(),
            Err(_) => json!("unavailable"),
        };
    }
    Ok(result)
}

/// Rescan (including startup), profile edits and model transitions signal this
/// worker. Coalesce unload/load events and keep file I/O out of inference requests.
pub async fn watch(mgr: Arc<Manager>) {
    loop {
        mgr.clients_changed.notified().await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        if !config::issues(&mgr.config_dir).is_empty() {
            continue;
        }
        for client in [Client::OpenCode, Client::OpenWebUi] {
            let mut result = configure(&mgr, client, Action::Refresh).await;
            // A checkpoint or another client write can briefly lock SQLite.
            // Re-read consent and destination on each retry, outside the lock.
            for delay in [1, 3] {
                if !result.as_ref().is_err_and(is_busy) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                result = configure(&mgr, client, Action::Refresh).await;
            }
            match result {
                Err(e) => tracing::warn!("Cannot sync {client:?}: {e}"),
                Ok(data) if !data.is_null() && data["state"] != "current" && data["state"] != "empty" => {
                    tracing::warn!("Sync paused for {client:?}: {}", data["state"]);
                }
                _ => {}
            }
        }
    }
}

fn is_busy(err: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(err.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()), Some(DatabaseBusy | DatabaseLocked))
}
