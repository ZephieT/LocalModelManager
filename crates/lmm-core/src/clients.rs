//! One opt-in record per local client. A background update must match the last
//! destination approved in the UI. Never persist the rest of a client's config.
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{cindy, config, detect::CatalogEntry, manager::Instance, open_webui, opencode, reasoning::Reasoning, Manager};

// Per-model compaction thresholds that older versions wrote to Open WebUI.
// Kept only so the values this app wrote can be handed back to Open WebUI.
pub type Thresholds = BTreeMap<String, u64>;

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum Client {
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "open-webui")]
    OpenWebUi,
    #[serde(rename = "cindy")]
    Cindy,
}

/// Every client's opt-in record. Whatever treats these files as a group (damage checks,
/// keeping model ids stable) goes by this list, so a new client can't be left out.
pub(crate) const RECORDS: [&str; 3] = ["opencode-sync.json", "open-webui-sync.json", "cindy-sync.json"];

/// Entries of Cindy's that were changed by hand before this app replaced or removed them.
const CINDY_ENTRIES: &str = "cindy-entries.json";

impl Client {
    fn record(self) -> &'static str {
        match self {
            Self::OpenCode => RECORDS[0],
            Self::OpenWebUi => RECORDS[1],
            Self::Cindy => RECORDS[2],
        }
    }
}

#[derive(Clone, PartialEq)]
pub enum Action {
    Preview,
    Apply { target: Option<PathBuf>, enable: bool },
    Disable,
    Refresh,
    Takeover(String),
}

impl Action {
    pub fn writes_client(&self) -> bool {
        matches!(self, Self::Apply { .. } | Self::Refresh | Self::Takeover(_))
    }

    pub fn target_changed(&self, path: &std::path::Path) -> bool {
        matches!(self, Self::Apply { target: Some(target), .. } if target != path)
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WebSettings {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub thresholds: Thresholds,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasoning: BTreeMap<String, Reasoning>,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub struct Link {
    pub path: PathBuf,
    pub url: String,
    // Generated OpenCode provider only. It contains an environment variable name, never a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Value>,
    // Distinguish a revoked catalog from temporarily having no local model loaded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_models: bool,
    #[serde(flatten)]
    pub(crate) web: WebSettings,
}

#[derive(Clone, Default, PartialEq)]
pub struct ClientModel {
    pub name: String,
    pub context: Option<u64>,
    // The model's saved "最大输出 token". Never derived from the context.
    pub output: Option<u64>,
    pub vision: Option<bool>,
    /// False only when the model's chat template has no tool support and the
    /// engine has no fallback for that. None when unknown (reported as supported).
    pub tools: Option<bool>,
    pub explicit_variants: bool,
    pub reasoning: Option<Reasoning>,
    pub embedding: bool,
    pub anthropic: bool,
}

impl ClientModel {
    pub fn efforts(&self) -> Vec<&str> {
        self.reasoning.as_ref().map(Reasoning::ids).unwrap_or_default()
    }

    /// `efforts` are the levels the engine itself takes for this model.
    pub fn new(entry: &CatalogEntry, context: Option<u64>, engine: &str, args: &[String], efforts: &[String]) -> Self {
        let declared = Reasoning::declared(efforts);
        let from_template = entry.gguf.is_some() && Reasoning::available(engine, args);
        let explicit_variants = from_template || declared.is_some();
        let reasoning = entry
            .gguf
            .as_ref()
            .filter(|_| from_template)
            .and_then(|info| info.reasoning.clone())
            .or(declared)
            .map(|r| r.with_default(args));
        let vision =
            matches!(engine, "llamacpp" | "splash").then(|| args.iter().any(|arg| arg == "--mmproj" || arg.starts_with("--mmproj=")));
        // llama.cpp falls back to a generic tool-call format for templates without tools.
        let tools = entry.gguf.as_ref().and_then(|info| info.template_tools).map(|t| t || engine == "llamacpp");
        let embedding = entry.gguf.as_ref().is_some_and(|info| info.is_embedding());
        Self {
            name: entry.display_name.clone(),
            context,
            output: None,
            vision,
            tools,
            explicit_variants,
            reasoning,
            embedding,
            anthropic: false,
        }
    }

    /// What clients are told about tool calling: supported unless known otherwise.
    pub fn supports_tools(&self) -> bool {
        self.tools != Some(false)
    }

    pub fn remote(row: &Value) -> Option<Self> {
        let info = row.get("lmm")?.as_object()?;
        // Never copy provider settings or free-form request bodies. In
        // particular, OpenCode expands file/env placeholders in config text.
        let id = row["id"].as_str()?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
            return None;
        }
        let name = info
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && !s.contains('{') && !s.chars().any(char::is_control))
            .unwrap_or(id)
            .to_owned();
        let context = row["max_input_tokens"].as_u64().filter(|n| (1..=u32::MAX as u64).contains(n));
        let output = row["max_output_tokens"].as_u64().filter(|n| (1..=u32::MAX as u64).contains(n));
        let reasoning = Reasoning::from_remote(&row["lmm"]["reasoning"]);
        let vision = row["supports_vision"].as_bool();
        // A 1.1 sharer always says true.
        let tools = row["supports_function_calling"].as_bool();
        let embedding = row["mode"].as_str() == Some("embedding");
        Some(Self { name, context, output, vision, tools, explicit_variants: true, reasoning, embedding, anthropic: false })
    }

    /// The output limit to report, never above the loaded context.
    pub fn output_limit(&self) -> Option<u64> {
        let output = self.output.filter(|&n| n > 0)?;
        Some(self.context.filter(|&n| n > 0).map_or(output, |context| output.min(context)))
    }

    pub fn running(instance: &Instance) -> Option<Self> {
        let mut model = instance.client_model.clone()?;
        model.context = instance.monitor.engine_context().flatten().or(instance.context);
        model.anthropic = instance.api.iter().any(|a| a == "anthropic");
        Some(model)
    }
}

pub(crate) async fn local_model(mgr: &Manager, id: &str, engine: &str, client: Client) -> ClientModel {
    let mut model = capacity(mgr, id, engine, client).await;
    if !model.anthropic {
        model.anthropic = mgr.serves_api(id, false, "anthropic").await == Some(true);
    }
    with_saved_output(mgr, id, model).await
}

/// The gateway caps output with this value for every request that omits one,
/// so it is the output limit on this computer, also for a shared model.
pub(crate) async fn with_saved_output(mgr: &Manager, id: &str, mut model: ClientModel) -> ClientModel {
    if let Some(n) = mgr.profile(id).await.sampling.max_tokens.filter(|&n| n > 0) {
        model.output = Some(n.into());
    }
    model
}

async fn capacity(mgr: &Manager, id: &str, engine: &str, client: Client) -> ClientModel {
    let entry = mgr.entry(id).await;
    let instance = mgr.instances.read().await.get(id).cloned();
    let active = instance.as_ref().filter(|i| !i.failed.load(std::sync::atomic::Ordering::Relaxed));
    if let Some(model) = active.and_then(|i| ClientModel::running(i)) {
        return model;
    }
    let Some(entry) = entry else {
        let context = active.and_then(|i| i.monitor.engine_context().flatten().or(i.context));
        return ClientModel { name: id.to_owned(), context, ..Default::default() };
    };
    let params = mgr.effective_params(id, None).await;
    let plan = if matches!(client, Client::OpenCode | Client::Cindy) {
        mgr.plan_launch(id, &params, 0).await.ok().map(|(spec, _, _)| spec)
    } else {
        None
    };
    let engine = plan.as_ref().map(|s| s.engine_id.as_str()).or(params.engine.as_deref()).unwrap_or(engine);
    let args = plan.as_ref().map(|s| &s.args).unwrap_or(&params.extra_args);
    let engine = if engine.is_empty() { entry.preferred_engine.as_deref().unwrap_or("") } else { engine };
    let efforts = mgr.engines.read().await.iter().find(|e| e.id() == engine).map(|e| e.manifest.efforts(&entry)).unwrap_or_default();
    ClientModel::new(&entry, plan.as_ref().and_then(|s| s.context), engine, args, &efforts)
}

pub async fn configure(mgr: &Manager, client: Client, action: Action) -> Result<Value> {
    let _guard = mgr.client_lock.lock().await;
    configure_locked(mgr, client, action).await
}

pub async fn select_database(mgr: &Manager, path: Option<PathBuf>) -> Result<()> {
    let _settings = mgr.settings_lock.lock().await;
    let _clients = mgr.client_lock.lock().await;
    anyhow::ensure!(!mgr.config_dir.join("open-webui-sync.json").try_exists()?, "disable sync before changing databases");
    anyhow::ensure!(config::issues(&mgr.config_dir).is_empty(), "repair local configuration first");
    if let Some(candidate) = path.clone() {
        tokio::task::spawn_blocking(move || open_webui::validate_database(&candidate)).await??;
    }
    let mut settings = config::load_settings(&mgr.config_dir)?;
    settings.open_webui_db = path;
    config::save_settings(&mgr.config_dir, &settings)?;
    mgr.reload_config().await
}

pub async fn select_cindy_database(mgr: &Manager, path: Option<PathBuf>) -> Result<()> {
    let _settings = mgr.settings_lock.lock().await;
    let _clients = mgr.client_lock.lock().await;
    anyhow::ensure!(!mgr.config_dir.join("cindy-sync.json").try_exists()?, "disable sync before changing databases");
    anyhow::ensure!(config::issues(&mgr.config_dir).is_empty(), "repair local configuration first");
    if let Some(candidate) = path.clone() {
        tokio::task::spawn_blocking(move || cindy::validate_database(&candidate)).await??;
    }
    let mut settings = config::load_settings(&mgr.config_dir)?;
    settings.cindy_db = path;
    config::save_settings(&mgr.config_dir, &settings)?;
    mgr.reload_config().await
}

/// What the user can do with this app's entry in Cindy besides syncing it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CindyEntry {
    Remove,
    Restore,
}

/// Removes the entry or puts back the one from before, then stops syncing: the next sync
/// would add or replace it again. Returns the card's new state.
pub async fn cindy_entry(mgr: &Manager, change: CindyEntry, target: PathBuf) -> Result<Value> {
    let _guard = mgr.client_lock.lock().await;
    anyhow::ensure!(config::issues(&mgr.config_dir).is_empty(), "repair the local configuration before changing client settings");
    let record = mgr.config_dir.join(Client::Cindy.record());
    let previous: Option<Link> = if record.try_exists()? { Some(serde_json::from_slice(&std::fs::read(&record)?)?) } else { None };
    let cfg = mgr.config.read().await.clone();
    let entries = mgr.config_dir.join(CINDY_ENTRIES);
    tokio::task::spawn_blocking(move || match change {
        CindyEntry::Remove => cindy::remove(&cfg, &target, previous.as_ref(), &entries),
        CindyEntry::Restore => cindy::restore(&cfg, &target, previous.as_ref(), &entries),
    })
    .await??;
    // Until the record is gone a background sync finds an entry it didn't write and pauses.
    configure_locked(mgr, Client::Cindy, Action::Disable).await
}

async fn configure_locked(mgr: &Manager, client: Client, action: Action) -> Result<Value> {
    if action.writes_client() && !config::issues(&mgr.config_dir).is_empty() {
        anyhow::bail!("repair the local configuration before changing client settings");
    }
    let record = mgr.config_dir.join(client.record());
    let mut previous: Option<Link> = if record.try_exists()? { Some(serde_json::from_slice(&std::fs::read(&record)?)?) } else { None };
    // Opting out is local and remains possible if another file needs repair.
    // Parse the record first so we never delete a damaged configuration.
    if action == Action::Disable && previous.take().is_some() {
        std::fs::remove_file(&record)?;
    }
    if action == Action::Refresh && previous.is_none() {
        return Ok(Value::Null);
    }

    let save = action.writes_client();
    let cfg = mgr.config.read().await.clone();
    let url = cfg.local_openai_url();
    let mut models = BTreeMap::new();
    let mut shared_models = false;
    for (id, engine) in mgr.servable_models().await {
        let model = local_model(mgr, &id, &engine, client).await;
        shared_models |= engine.starts_with("external:") && model.explicit_variants;
        models.insert(id, model);
    }
    let mut applied = WebSettings::default();
    let probe = match client {
        Client::OpenCode => opencode::configure(models, &cfg, &action, previous.as_ref()),
        Client::Cindy => {
            let action = action.clone();
            let prev = previous.as_ref().map(|link| Link {
                path: link.path.clone(),
                url: link.url.clone(),
                provider: link.provider.clone(),
                shared_models: link.shared_models,
                web: link.web.clone(),
            });
            let entries = mgr.config_dir.join(CINDY_ENTRIES);
            tokio::task::spawn_blocking(move || cindy::configure(models, &cfg, &action, prev.as_ref(), &entries)).await?
        }
        Client::OpenWebUi => {
            let old = previous.as_ref().map(|link| (link.path.clone(), link.url.clone()));
            let mut last = previous.as_ref().map(|link| link.web.clone()).unwrap_or_default();
            // The menu lists the levels, not the default. A running model's default comes from its
            // command line and is unknown otherwise, so comparing it would write a new version of
            // the model into Open WebUI on every load and unload.
            for reasoning in models.values_mut().filter_map(|m| m.reasoning.as_mut()).chain(last.reasoning.values_mut()) {
                reasoning.forget_default();
            }
            // A threshold an older version wrote is released once its model is visible again.
            let unchanged =
                models.iter().all(|(id, model)| !last.thresholds.contains_key(id) && last.reasoning.get(id) == model.reasoning.as_ref());
            if action == Action::Refresh && unchanged && previous.as_ref().is_some_and(|link| link.url == url && link.web == last) {
                return Ok(Value::Null);
            }
            let action = action.clone();
            let (result, settings) = tokio::task::spawn_blocking(move || {
                let result = open_webui::configure(&cfg, action, old, &models, &mut last);
                (result, last)
            })
            .await?;
            applied = settings;
            result
        }
    };
    let mut enabled = previous.is_some();
    let mut data = match probe {
        Ok(data) => data,
        // Losing access to the client must never prevent opting out.
        Err(_) if !save => json!({"state":"unavailable"}),
        Err(err) => return Err(err),
    };
    if save && data["state"] == "current" && (enabled || matches!(action, Action::Apply { enable: true, .. })) {
        let link = Link {
            web: applied,
            path: serde_json::from_value(data["path"].clone())?,
            url,
            provider: data.pointer("/config/providers/lmm").cloned(),
            shared_models: matches!(client, Client::OpenCode | Client::Cindy) && shared_models,
        };
        if previous.as_ref() != Some(&link) {
            config::save_json(&record, &link)?;
        }
        enabled = true;
    }
    data["auto_sync"] = Value::Bool(enabled);
    if matches!(client, Client::OpenWebUi) {
        data["database_selected"] = json!(config::load_settings(&mgr.config_dir).is_ok_and(|s| s.open_webui_db.is_some()));
    } else if matches!(client, Client::Cindy) {
        data["database_selected"] = json!(config::load_settings(&mgr.config_dir).is_ok_and(|s| s.cindy_db.is_some()));
    }
    Ok(data)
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
        for client in [Client::OpenCode, Client::OpenWebUi, Client::Cindy] {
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

pub(crate) fn is_busy(err: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(err.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()), Some(DatabaseBusy | DatabaseLocked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::tests::test_manager;

    // A model with a default effort on its command line used to get a new version in
    // Open WebUI each time it was loaded or unloaded.
    #[tokio::test]
    async fn a_known_default_effort_does_not_rewrite_the_model_in_open_webui() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 32 << 30);
        let path = dir.path().join("webui.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE config(key TEXT PRIMARY KEY, value JSON NOT NULL, updated_at INTEGER);
            CREATE TABLE user(id TEXT,role TEXT);
            CREATE TABLE chat(id TEXT);
            CREATE TABLE model(id TEXT PRIMARY KEY,user_id TEXT,name TEXT,base_model_id TEXT,params TEXT,
                meta TEXT,version_id TEXT,is_active INTEGER,created_at INTEGER,updated_at INTEGER);
            CREATE TABLE model_history(id TEXT PRIMARY KEY,model_id TEXT,parent_id TEXT,snapshot JSON,user_id TEXT,
                commit_message TEXT,created_at INTEGER);
            INSERT INTO user VALUES('user','admin');
            INSERT INTO config VALUES ('openai.enable','true',1),('openai.api_base_urls','[]',1),
                ('openai.api_keys','[]',1),('openai.api_configs','{}',1);"#,
        )
        .unwrap();
        mgr.config.write().await.open_webui_db = Some(path);
        let reasoning = Reasoning::from_template("{% if reasoning_effort not in ['off', 'high'] %}", None);
        assert!(reasoning.is_some());
        mgr.catalog.write().await[0].gguf = Some(crate::detect::gguf::GgufInfo { reasoning, ..Default::default() });
        let versions = || db.query_row("SELECT count(*) FROM model_history", [], |r| r.get::<_, i32>(0)).unwrap();

        let enable = Action::Apply { target: None, enable: true };
        assert_eq!(configure(&mgr, Client::OpenWebUi, enable).await.unwrap()["state"], "current");
        assert_eq!(versions(), 1);
        for args in [vec!["--reasoning-effort".into(), "high".into()], vec![]] {
            mgr.profiles.write().await.entry("big".into()).or_default().load.extra_args = args;
            configure(&mgr, Client::OpenWebUi, Action::Refresh).await.unwrap();
            assert_eq!(configure(&mgr, Client::OpenWebUi, Action::Preview).await.unwrap()["state"], "current");
            assert_eq!(versions(), 1);
        }
    }

    #[tokio::test]
    async fn cindy_database_selection_and_sync_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(dir.path(), 32 << 30);
        let path = dir.path().join("cindy-local-v1.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE custom_providers (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                runtimes TEXT DEFAULT '{}' NOT NULL,
                sort_order INTEGER DEFAULT 0 NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                auth TEXT
            );"#,
        )
        .unwrap();

        select_cindy_database(&mgr, Some(path.clone())).await.unwrap();
        let preview = configure(&mgr, Client::Cindy, Action::Preview).await.unwrap();
        assert_eq!(preview["state"], "missing");
        assert_eq!(preview["database_selected"], true);

        let enable = Action::Apply { target: Some(path.clone()), enable: true };
        let connected = configure(&mgr, Client::Cindy, enable).await.unwrap();
        assert_eq!(connected["state"], "current");
        assert_eq!(connected["auto_sync"], true);
        // Changing database while sync is active must be rejected.
        assert!(select_cindy_database(&mgr, None).await.is_err());

        let disabled = configure(&mgr, Client::Cindy, Action::Disable).await.unwrap();
        assert_eq!(disabled["auto_sync"], false);

        // Removing also stops the sync, so the entry doesn't come back by itself.
        let enable = Action::Apply { target: Some(path.clone()), enable: true };
        assert_eq!(configure(&mgr, Client::Cindy, enable).await.unwrap()["auto_sync"], true);
        let removed = cindy_entry(&mgr, CindyEntry::Remove, path.clone()).await.unwrap();
        assert_eq!((&removed["state"], &removed["auto_sync"]), (&json!("missing"), &json!(false)));
        assert!(configure(&mgr, Client::Cindy, Action::Refresh).await.unwrap().is_null());
        let left: i64 = db.query_row("SELECT count(*) FROM custom_providers", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        assert!(select_cindy_database(&mgr, None).await.is_ok());
    }

    // The device test runs on a copy of the user's configuration, on another port. A record
    // copied as it is would make that copy rewrite the real client's settings.
    #[test]
    fn the_device_test_leaves_every_sync_record_behind() {
        let script = include_str!("../../../tools/smoke/device_test.py");
        let skip = script.lines().find(|l| l.trim_start().starts_with("skip = {")).unwrap();
        for record in RECORDS {
            assert!(skip.contains(&format!("\"{record}\"")), "{record}");
        }
    }
}
