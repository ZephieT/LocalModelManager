//! Persistent settings: `config.toml` (user-editable) and `profiles.json`
//! (per-model load and sampling parameters, written by the app).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Default port of the OpenAI-compatible gateway and the management API.
pub const DEFAULT_GATEWAY_PORT: u16 = 11500;

/// Format version of config.toml and the files the app writes, separate from the
/// API version. Files without one are from 1.1.x or earlier (version 1). Every
/// version reads the others' files: unknown fields are ignored when reading and
/// kept when the app saves settings.json or profiles.json, so going back to an
/// older version and forward again loses nothing. A new version only adds fields.
pub const CONFIG_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Written into a newly created config.toml. The app never rewrites an existing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    /// Legacy setting retained to show the migration notice. Management always uses loopback.
    pub bind: String,
    pub gateway_port: u16,
    /// Optional key that local inference clients must send (`Authorization: Bearer ...` or `x-api-key`).
    pub api_key: Option<String>,
    /// Optional path for a local Open WebUI installation outside the usual data directories.
    pub open_webui_db: Option<PathBuf>,
    /// Optional path for a local Cindy profile database outside the usual data directories.
    pub cindy_db: Option<PathBuf>,
    /// First port handed to backend processes; each loaded model takes the next free one.
    pub backend_port_start: u16,
    /// When true, `/v1/models` lists every known model and a request loads it on demand.
    pub auto_load: bool,
    /// Extra folders to scan for GGUF files or MLX model folders.
    pub model_dirs: Vec<PathBuf>,
    #[serde(skip)]
    pub folders: FolderSettings,
    /// Interface preferences, kept in settings.json.
    #[serde(skip)]
    pub ui: UiPrefs,
    /// Which notifications the desktop app shows, kept in settings.json.
    #[serde(skip)]
    pub desktop: DesktopPrefs,
    /// Explicit executable path per engine id, e.g. `llamacpp = "/opt/llama/bin/llama-server"`.
    pub engine_paths: BTreeMap<String, PathBuf>,
    /// OpenAI-compatible servers you run yourself (Ollama, LM Studio, vLLM, another machine).
    /// Their models are forwarded through the gateway; this app doesn't start or stop them.
    pub remote_servers: Vec<RemoteServer>,
    /// Browser origins allowed to call the gateway directly (for web clients that
    /// run in a browser tab). "*" allows any origin. Never applies to /lmm.
    pub cors_origins: Vec<String>,
    /// Ports probed at start-up for OpenAI-compatible servers that are already running.
    pub probe_ports: Vec<u16>,
    /// Seconds to wait for a backend to become ready after it starts.
    pub load_timeout_secs: u64,
    /// A request to an engine is stopped when the engine sends nothing for this many
    /// seconds once it has started answering (the first answer may take up to an hour). A stream that keeps
    /// producing tokens is never cut off, however long it runs.
    pub stream_idle_timeout_secs: u64,
    /// Fraction of total memory the app plans to use for models (0.0 to 1.0).
    pub memory_budget_fraction: f64,
    /// Leave what models in other programs (Ollama, LM Studio, ...) hold out of that budget.
    pub count_other_programs: bool,
    /// How many models this app keeps loaded at once. 1 (the default) unloads the
    /// current model when another one is loaded; 0 means no limit.
    pub max_loaded_models: usize,
    /// When models that clients loaded are unloaded again, and how long a switch waits.
    pub residency: ResidencyConfig,
    /// Models that are not files on disk, e.g. a Hugging Face reference that splash downloads itself.
    pub custom_models: Vec<CustomModel>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: Some(CONFIG_SCHEMA_VERSION),
            bind: "127.0.0.1".into(),
            gateway_port: DEFAULT_GATEWAY_PORT,
            api_key: None,
            open_webui_db: None,
            cindy_db: None,
            backend_port_start: 18100,
            auto_load: true,
            model_dirs: Vec::new(),
            folders: FolderSettings::default(),
            ui: UiPrefs::default(),
            desktop: DesktopPrefs::default(),
            engine_paths: BTreeMap::new(),
            remote_servers: Vec::new(),
            cors_origins: Vec::new(),
            probe_ports: vec![8000, 8080, 1234, 11434, 10000],
            load_timeout_secs: 600,
            stream_idle_timeout_secs: 600,
            memory_budget_fraction: 0.85,
            count_other_programs: true,
            max_loaded_models: 1,
            residency: ResidencyConfig::default(),
            custom_models: Vec::new(),
        }
    }
}

/// `[residency]`: how long models stay loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResidencyConfig {
    /// Unload a model that a client's request loaded after this many idle minutes.
    /// 0 (the default) never does. Models loaded by hand and pinned models stay.
    pub idle_unload_minutes: u64,
    /// How many seconds a request for another model waits for the loaded one to finish
    /// answering before it gets 409. 0 refuses at once.
    pub switch_wait_secs: u64,
    /// A small embedding model (under 1.5 GiB) stays beside the chat model instead of
    /// replacing it, and doesn't count towards `max_loaded_models`.
    pub embedding_slot: bool,
    /// Models that stay loaded, set in the app.
    #[serde(skip)]
    pub pinned: BTreeSet<String>,
}

impl Default for ResidencyConfig {
    fn default() -> Self {
        Self { idle_unload_minutes: 0, switch_wait_secs: 10, embedding_slot: true, pinned: BTreeSet::new() }
    }
}

/// Longest wait for a switch. The app refuses more; a larger value in config.toml counts as this.
pub(crate) const MAX_SWITCH_WAIT_SECS: u64 = 300;

impl ResidencyConfig {
    pub(crate) fn switch_wait(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.switch_wait_secs.min(MAX_SWITCH_WAIT_SECS))
    }
}

impl AppConfig {
    pub fn local_openai_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.gateway_port)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomModel {
    /// Model id shown to clients, e.g. "qwen4-35b-a3b".
    pub id: String,
    /// Engine id from an engine manifest, e.g. "splash".
    pub engine: String,
    /// Passed to the engine as `{model_name}`. For splash: `OWNER/REPO:VARIANT`.
    pub model_ref: String,
    #[serde(default)]
    pub draft_model: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteServer {
    pub name: String,
    /// Base URL including /v1, e.g. "http://127.0.0.1:11434/v1".
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Remember a paired Manager so discovery can retry after an offline startup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lmm_catalog: bool,
}

/// Load-time parameters. Changing these requires restarting the engine process.
/// Keys in `values` are the `key`s of the engine manifest's `[[params]]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LoadParams {
    /// Force an engine id; otherwise the best installed engine for the format.
    pub engine: Option<String>,
    /// Catalog id, path or reference of a draft model. "none" turns drafting off.
    pub draft_model: Option<String>,
    /// Extra command-line arguments appended verbatim.
    pub extra_args: Vec<String>,
    #[serde(flatten)]
    pub values: BTreeMap<String, serde_json::Value>,
}

impl LoadParams {
    pub fn int(&self, key: &str) -> Option<u64> {
        self.values.get(key).and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    }
    pub fn str(&self, key: &str) -> Option<String> {
        self.values.get(key).and_then(|v| v.as_str().map(str::to_string))
    }
}

/// Default sampling values the gateway adds to requests that don't set them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SamplingDefaults {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub min_p: Option<f64>,
    pub repeat_penalty: Option<f64>,
    pub max_tokens: Option<u32>,
}

impl SamplingDefaults {
    /// Inserts each set value into `body` unless the client already sent that key.
    pub fn apply(&self, body: &mut serde_json::Map<String, serde_json::Value>) {
        let has_mct = body.contains_key("max_completion_tokens");
        let mut put = |k: &str, v: serde_json::Value| {
            if !body.contains_key(k) {
                body.insert(k.to_string(), v);
            }
        };
        if let Some(v) = self.temperature {
            put("temperature", v.into());
        }
        if let Some(v) = self.top_p {
            put("top_p", v.into());
        }
        if let Some(v) = self.top_k {
            put("top_k", v.into());
        }
        if let Some(v) = self.min_p {
            put("min_p", v.into());
        }
        if let Some(v) = self.repeat_penalty {
            put("repeat_penalty", v.into());
        }
        if let Some(v) = self.max_tokens {
            if !has_mct {
                put("max_tokens", v.into());
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModelProfile {
    pub load: LoadParams,
    pub sampling: SamplingDefaults,
    /// Unload after this many idle minutes, also when loaded by hand
    /// (None = the global default for models a client loaded, else never; 0 = never).
    pub idle_unload_minutes: Option<u64>,
    /// Fields a newer version wrote, kept when this one saves.
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

pub type Profiles = BTreeMap<String, ModelProfile>;

pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LMM_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("local-model-manager")
}

pub fn load_config(dir: &Path) -> Result<AppConfig> {
    let path = dir.join("config.toml");
    if !path.try_exists()? {
        // Saved before config.toml, so a crash in between can't turn a fresh install into an
        // old one. Any other saved file means the user only deleted config.toml.
        if !FILES.iter().any(|name| dir.join(name).exists()) {
            let fresh = AppSettings { ui: UiPrefs { onboarding: Some("pending".into()), ..Default::default() }, ..Default::default() };
            if let Err(e) = save_settings(dir, &fresh) {
                tracing::warn!("Cannot save settings.json: {e}");
            }
        }
        let defaults = toml::to_string_pretty(&AppConfig::default())?;
        atomic_write(&path, defaults.as_bytes()).with_context(|| format!("writing {}", path.display()))?;
    }
    let text = std::fs::read_to_string(&path)?;
    let mut cfg: AppConfig = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    match load_settings(dir) {
        Ok(settings) => settings.apply(&mut cfg),
        Err(e) => {
            tracing::warn!("Cannot load settings.json: {e}");
            cfg.auto_load = false;
        }
    }
    Ok(cfg)
}

/// Keep UI changes separate from the hand-edited model_dirs in config.toml.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FolderSettings {
    pub added: Vec<PathBuf>,
    pub paused: Vec<PathBuf>,
}

impl FolderSettings {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.paused.is_empty()
    }
}

/// Interface preferences. They used to live in the page's localStorage, which the
/// app's install identity owns; here they survive a reinstall or a new bundle id.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UiPrefs {
    /// "system", "light" or "dark".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// The notice about the 0.3 LAN change was shown.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lan_migrated: bool,
    /// First-run guide: "pending" from a fresh install until the user finishes or skips it,
    /// then "done". None on installs from before the guide, which never show it by themselves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onboarding: Option<String>,
    /// Preferences a newer version saved, kept when this one saves.
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl UiPrefs {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Which system notifications the desktop app shows. Launch at login isn't here: the
/// system keeps that itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DesktopPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_failures: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_tuning: Option<bool>,
    /// Preferences a newer version saved, kept when this one saves.
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl DesktopPrefs {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// A model failed to load or stopped with an error. On unless switched off.
    pub fn failures(&self) -> bool {
        self.notify_failures.unwrap_or(true)
    }

    /// A speed test or tuning ended. Off unless switched on.
    pub fn tuning(&self) -> bool {
        self.notify_tuning.unwrap_or(false)
    }
}

/// The app's changes to `[residency]`, kept in settings.json.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ResidencySettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_unload_minutes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_wait_secs: Option<u64>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub pinned: BTreeSet<String>,
    /// Fields a newer version wrote, kept when this one saves.
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl ResidencySettings {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Settings changed from the app. Kept in `settings.json` so config.toml and its
/// comments stay as the user wrote them; these win over config.toml.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// See `CONFIG_SCHEMA_VERSION`. Set when the app saves the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[serde(skip_serializing_if = "UiPrefs::is_empty")]
    pub ui: UiPrefs,
    #[serde(skip_serializing_if = "DesktopPrefs::is_empty")]
    pub desktop: DesktopPrefs,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_webui_db: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cindy_db: Option<PathBuf>,
    #[serde(skip_serializing_if = "FolderSettings::is_empty")]
    pub folders: FolderSettings,
    pub max_loaded_models: Option<usize>,
    #[serde(skip_serializing_if = "ResidencySettings::is_empty")]
    pub residency: ResidencySettings,
    /// List every model to clients and load one when a client asks for it.
    pub auto_load: Option<bool>,
    /// Program paths for engines, set in the add-engine wizard (win over config.toml).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub engine_paths: BTreeMap<String, PathBuf>,
    /// Servers added in the app; one with the same name as in config.toml replaces it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remote_servers: Vec<RemoteServer>,
    /// Start script each model's parameters were last imported from. Values the user
    /// hasn't saved are read from it at every load, in place of automatic values.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub launch_scripts: BTreeMap<String, PathBuf>,
    /// Fields a newer version wrote, kept when this one saves.
    #[serde(flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl AppSettings {
    /// Applies the settings over config.toml. Safe to call again on an already applied config.
    pub fn apply(&self, cfg: &mut AppConfig) {
        if self.open_webui_db.is_some() {
            cfg.open_webui_db.clone_from(&self.open_webui_db);
        }
        if self.cindy_db.is_some() {
            cfg.cindy_db.clone_from(&self.cindy_db);
        }
        cfg.folders.clone_from(&self.folders);
        cfg.ui.clone_from(&self.ui);
        cfg.desktop.clone_from(&self.desktop);
        if let Some(n) = self.max_loaded_models {
            cfg.max_loaded_models = n;
        }
        if let Some(n) = self.residency.idle_unload_minutes {
            cfg.residency.idle_unload_minutes = n;
        }
        if let Some(n) = self.residency.switch_wait_secs {
            cfg.residency.switch_wait_secs = n;
        }
        cfg.residency.pinned.clone_from(&self.residency.pinned);
        // On unless switched off in the app. config.toml's old default (false) was written
        // out automatically, so it can't tell us what the user wants.
        cfg.auto_load = self.auto_load.unwrap_or(true);
        for (k, v) in &self.engine_paths {
            cfg.engine_paths.insert(k.clone(), v.clone());
        }
        for r in &self.remote_servers {
            cfg.remote_servers.retain(|x| x.name != r.name);
            cfg.remote_servers.push(r.clone());
        }
    }
}

pub fn load_settings(dir: &Path) -> Result<AppSettings> {
    Ok(read_json(&dir.join("settings.json"))?.unwrap_or_default())
}

pub fn load_profiles(dir: &Path) -> Result<Profiles> {
    Ok(read_json(&dir.join("profiles.json"))?.unwrap_or_default())
}

pub fn save_settings(dir: &Path, settings: &AppSettings) -> Result<()> {
    let mut settings = settings.clone();
    // Never mark a newer version's file as older.
    settings.schema_version = Some(settings.schema_version.unwrap_or(0).max(CONFIG_SCHEMA_VERSION));
    save_json(&dir.join("settings.json"), &settings)
}

/// Whether a newer version of the app wrote config.toml or settings.json.
pub(crate) fn written_by_newer(dir: &Path, cfg: &AppConfig) -> bool {
    let settings = load_settings(dir).ok().and_then(|s| s.schema_version);
    [cfg.schema_version, settings].into_iter().flatten().any(|v| v > CONFIG_SCHEMA_VERSION)
}

pub fn save_profiles(dir: &Path, profiles: &Profiles) -> Result<()> {
    save_json(&dir.join("profiles.json"), profiles)
}

// Serde also accepts positional arrays for named structs, including [] for
// settings with defaults. Only objects are valid LMM configuration files.
fn parse_config<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    anyhow::ensure!(bytes.trim_ascii_start().starts_with(b"{"), "expected a JSON object");
    Ok(serde_json::from_slice(bytes)?)
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(Some(parse_config(&std::fs::read(path)?)?))
}

/// Temporary files are private (0600 on Unix) and on the destination volume.
pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("missing configuration directory")?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

/// The caller holds the lock covering the entire read/modify/write. Never
/// overwrite a damaged file, even if it changed after the application started.
pub(crate) fn save_json<T: Serialize + serde::de::DeserializeOwned>(path: &Path, value: &T) -> Result<()> {
    let new = serde_json::to_vec_pretty(value)?;
    if path.try_exists()? {
        let old = std::fs::read(path)?;
        parse_config::<T>(&old)?;
        if old == new {
            return Ok(());
        }
        atomic_write(&path.with_extension("json.bak"), &old)?;
    }
    atomic_write(path, &new)
}

const FILES: &[&str] =
    &["settings.json", "profiles.json", "open-webui-sync.json", "opencode-sync.json", "cindy-sync.json", "sharing.json", "model-ids.json"];

fn validate(name: &str, bytes: &[u8]) -> Result<()> {
    match name {
        "settings.json" => {
            parse_config::<AppSettings>(bytes)?;
        }
        "profiles.json" => {
            parse_config::<Profiles>(bytes)?;
        }
        _ if crate::clients::RECORDS.contains(&name) => {
            parse_config::<crate::clients::Link>(bytes)?;
        }
        "sharing.json" => {
            parse_config::<crate::sharing::Preferences>(bytes)?;
        }
        "model-ids.json" => {
            parse_config::<crate::ids::ModelIds>(bytes)?;
        }
        _ => anyhow::bail!("unknown configuration file"),
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct FileIssue {
    pub name: &'static str,
    pub reason: &'static str,
    pub backup: bool,
}

pub(crate) fn issues(dir: &Path) -> Vec<FileIssue> {
    FILES
        .iter()
        .filter_map(|&name| {
            let path = dir.join(name);
            let reason = match std::fs::read(&path) {
                Ok(bytes) if validate(name, &bytes).is_ok() => return None,
                Ok(_) => "invalid",
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(_) => "unreadable",
            };
            let backup = std::fs::read(path.with_extension("json.bak")).is_ok_and(|b| validate(name, &b).is_ok());
            Some(FileIssue { name, reason, backup })
        })
        .collect()
}

pub(crate) fn recover(dir: &Path, name: &str, restore: bool) -> Result<()> {
    anyhow::ensure!(issues(dir).iter().any(|i| i.name == name), "file is not damaged");
    let path = dir.join(name);
    let old = std::fs::read(&path)?;
    anyhow::ensure!(validate(name, &old).is_err(), "file is now valid");
    let replacement = if restore {
        let bytes = std::fs::read(path.with_extension("json.bak"))?;
        validate(name, &bytes)?;
        Some(bytes)
    } else {
        None
    };
    atomic_write(&path.with_extension(format!("json.damaged-{}", uuid::Uuid::new_v4())), &old)?;
    match replacement {
        Some(bytes) => atomic_write(&path, &bytes)?,
        None => std::fs::remove_file(&path)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_defaults_do_not_override_client() {
        let d = SamplingDefaults { temperature: Some(0.6), top_p: Some(0.95), max_tokens: Some(512), ..Default::default() };
        let mut body = serde_json::json!({"temperature": 1.0, "max_completion_tokens": 9}).as_object().unwrap().clone();
        d.apply(&mut body);
        assert_eq!(body["temperature"], 1.0);
        assert_eq!(body["top_p"], 0.95);
        assert!(!body.contains_key("max_tokens"));
    }

    #[test]
    fn load_params_flatten() {
        let p: LoadParams = serde_json::from_str(r#"{"engine":"llamacpp","ctx_size":4096,"flash_attn":"on"}"#).unwrap();
        assert_eq!(p.engine.as_deref(), Some("llamacpp"));
        assert_eq!(p.int("ctx_size"), Some(4096));
        assert_eq!(p.str("flash_attn").as_deref(), Some("on"));
    }

    #[test]
    fn settings_override_config() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_config(dir.path()).unwrap().max_loaded_models, 1);
        save_settings(dir.path(), &AppSettings { max_loaded_models: Some(0), ..Default::default() }).unwrap();
        assert_eq!(load_config(dir.path()).unwrap().max_loaded_models, 0);
    }

    #[test]
    fn reads_and_keeps_a_1_1_config_dir() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/config-1.1");
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        for name in ["settings.json", "profiles.json", "compaction.json", "sharing.json"] {
            std::fs::copy(fixtures.join(name), dir.join(name)).unwrap();
        }
        assert!(issues(dir).is_empty());
        let cfg = load_config(dir).unwrap();
        assert!(!written_by_newer(dir, &cfg));
        assert_eq!(cfg.remote_servers[0].name, "study");
        assert!(crate::sharing::published_ids(dir).contains(&"tiny-test-q4_k_m".to_string()));

        // Saving keeps every field 1.1 wrote, and adds only the schema version.
        let read = |name: &str| serde_json::from_slice::<serde_json::Value>(&std::fs::read(dir.join(name)).unwrap()).unwrap();
        let before = read("settings.json");
        save_settings(dir, &load_settings(dir).unwrap()).unwrap();
        let mut after = read("settings.json");
        assert_eq!(after["schema_version"], CONFIG_SCHEMA_VERSION);
        after.as_object_mut().unwrap().remove("schema_version");
        assert_eq!(before, after);
        let before = read("profiles.json");
        save_profiles(dir, &load_profiles(dir).unwrap()).unwrap();
        assert_eq!(before, read("profiles.json"));
    }

    #[test]
    fn fields_from_a_newer_version_survive_a_save() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"schema_version":7,"auto_load":false,"ui":{"theme":"dark","accent":"teal","onboarding":"pending"},"desktop":{"notify_tuning":true,"sound":"x"},"pins":{"a":1}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("profiles.json"), r#"{"m":{"idle_unload_minutes":3,"keep_alive":"10m"}}"#).unwrap();
        let cfg = load_config(dir).unwrap();
        assert!(written_by_newer(dir, &cfg));
        assert_eq!(cfg.ui.theme.as_deref(), Some("dark"));
        assert!(cfg.desktop.failures() && cfg.desktop.tuning());
        let mut s = load_settings(dir).unwrap();
        s.auto_load = Some(true);
        s.ui.onboarding = Some("done".into());
        save_settings(dir, &s).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["schema_version"], 7);
        assert_eq!(saved["pins"]["a"], 1);
        assert_eq!(saved["ui"]["accent"], "teal");
        assert_eq!(saved["ui"]["onboarding"], "done");
        assert_eq!(saved["desktop"], serde_json::json!({"notify_tuning": true, "sound": "x"}));
        assert_eq!(saved["auto_load"], true);
        save_profiles(dir, &load_profiles(dir).unwrap()).unwrap();
        assert!(std::fs::read_to_string(dir.join("profiles.json")).unwrap().contains("keep_alive"));
    }

    #[test]
    fn a_new_config_toml_carries_the_schema_version_and_old_ones_none() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(load_config(temp.path()).unwrap().schema_version, Some(CONFIG_SCHEMA_VERSION));
        std::fs::write(temp.path().join("config.toml"), "gateway_port = 11501\n").unwrap();
        let cfg = load_config(temp.path()).unwrap();
        assert_eq!(cfg.schema_version, None);
        assert_eq!(cfg.gateway_port, 11501);
    }

    #[test]
    fn only_a_fresh_config_dir_gets_the_first_run_guide() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("new/lmm");
        assert_eq!(load_config(&dir).unwrap().ui.onboarding.as_deref(), Some("pending"));
        assert!(issues(&dir).is_empty());
        // Still pending after a restart, and other settings don't change it.
        let mut s = load_settings(&dir).unwrap();
        s.auto_load = Some(false);
        save_settings(&dir, &s).unwrap();
        assert_eq!(load_config(&dir).unwrap().ui.onboarding.as_deref(), Some("pending"));
        // Deleting config.toml to get the defaults back is not a fresh install.
        s.ui.onboarding = Some("done".into());
        save_settings(&dir, &s).unwrap();
        std::fs::remove_file(dir.join("config.toml")).unwrap();
        assert_eq!(load_config(&dir).unwrap().ui.onboarding.as_deref(), Some("done"));
    }

    #[test]
    fn an_existing_config_dir_never_gets_the_first_run_guide() {
        for (name, text) in [("config.toml", ""), ("settings.json", "{}"), ("profiles.json", "{}"), ("settings.json", "damaged")] {
            let temp = tempfile::tempdir().unwrap();
            let file = temp.path().join(name);
            std::fs::write(&file, text).unwrap();
            assert_eq!(load_config(temp.path()).unwrap().ui.onboarding, None, "{name}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "{name} is left alone");
        }
    }

    #[test]
    fn default_config_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_config(dir.path()).unwrap();
        let b = load_config(dir.path()).unwrap();
        assert_eq!(a.gateway_port, b.gateway_port);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn invalid_files_are_never_replaced_by_a_normal_save() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("settings.json");
        let expected = AppSettings { auto_load: Some(false), ..Default::default() };
        save_settings(dir, &expected).unwrap();
        save_settings(dir, &AppSettings::default()).unwrap();
        std::fs::write(&path, b"[]").unwrap();
        assert!(load_settings(dir).is_err());
        assert!(save_settings(dir, &AppSettings::default()).is_err());
        std::fs::write(&path, b"{").unwrap();
        assert!(load_settings(dir).is_err());
        assert!(save_settings(dir, &AppSettings::default()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
        assert!(issues(dir)[0].backup);
        recover(dir, "settings.json", true).unwrap();
        assert_eq!(load_settings(dir).unwrap().auto_load, Some(false));
        assert!(dir
            .read_dir()
            .unwrap()
            .flatten()
            .any(|f| f.file_name().to_string_lossy().starts_with("settings.json.damaged-") && std::fs::read(f.path()).unwrap() == b"{"));
        assert!(recover(dir, "settings.json", false).is_err());

        std::fs::write(dir.join("profiles.json"), "[]").unwrap();
        assert!(save_profiles(dir, &Profiles::default()).is_err());
        assert!(recover(dir, "profiles.json", true).is_err());
        recover(dir, "profiles.json", false).unwrap();
        assert!(issues(dir).is_empty());
    }

    #[test]
    fn a_damaged_sync_record_of_any_client_is_reported_and_can_be_repaired() {
        for name in crate::clients::RECORDS {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            std::fs::write(dir.join(name), r#"{"path":"/tmp/client","url":"http://127.0.0.1:11500/v1"}"#).unwrap();
            assert!(issues(dir).is_empty(), "{name}");
            std::fs::write(dir.join(name), "{").unwrap();
            assert_eq!(issues(dir).iter().map(|i| i.name).collect::<Vec<_>>(), [name]);
            recover(dir, name, false).unwrap();
            assert!(issues(dir).is_empty() && !dir.join(name).exists(), "{name}");
        }
    }
}
