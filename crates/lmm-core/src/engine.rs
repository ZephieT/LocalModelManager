//! Engine manifests: every inference engine is described by a TOML file, so a
//! new engine can be added without recompiling. Built-in manifests live in
//! `engines/` in the repository; files in `<config dir>/engines/*.toml`
//! override them by `id` or add new engines.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AppConfig, LoadParams};
use crate::detect::{CatalogEntry, ModelFormat};
use crate::engine_updates::Releases;
use crate::prompt_cache::{CacheRule, PromptCache};

pub(crate) const BUILTIN: &[(&str, &str)] =
    &[("llamacpp.toml", include_str!("../../../engines/llamacpp.toml")), ("splash.toml", include_str!("../../../engines/splash.toml"))];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineManifest {
    pub id: String,
    pub name: String,
    /// Executable name searched in PATH and common folders.
    pub executable: String,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub arch: Vec<String>,
    pub formats: Vec<ModelFormat>,
    #[serde(default)]
    pub priority: i32,
    pub health_path: String,
    #[serde(default = "default_version_args")]
    pub version_args: Vec<String>,
    #[serde(default = "default_help_args")]
    pub help_args: Vec<String>,
    /// Client APIs served natively: "openai", "anthropic".
    #[serde(default)]
    pub api: Vec<String>,
    pub args: Vec<String>,
    #[serde(default)]
    pub path_args: Vec<String>,
    #[serde(default)]
    pub draft: Option<DraftSpec>,
    #[serde(default)]
    pub params: Vec<ParamSpec>,
    /// Load defaults keyed by the GGUF general.architecture field.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_defaults: BTreeMap<String, ModelDefaults>,
    /// Extra folders to look for the executable in.
    #[serde(default)]
    pub search_dirs: Vec<String>,
    /// Bundled runtime folders to try when the executable isn't found
    /// (for example an engine shipped inside another app's data folder).
    #[serde(default)]
    pub runtimes: Vec<RuntimeSpec>,
    /// Log lines that mean the engine is broken even if its health check passes
    /// (for example a GPU out-of-memory error during warm-up).
    #[serde(default)]
    pub fatal_logs: Vec<String>,
    /// Flags the app sets itself under other spellings (e.g. "--model"); dropped when importing a command.
    #[serde(default)]
    pub import_ignore: Vec<String>,
    /// The engine maps the model file into memory instead of reading it (llama.cpp by
    /// default). The app then counts the file's pages in memory as the model's memory,
    /// unless `no_mmap_flags` turned it off.
    #[serde(default)]
    pub maps_model_file: bool,
    #[serde(default)]
    pub no_mmap_flags: Vec<String>,
    /// How to ask the engine to exit over HTTP. Used only where Ctrl+C can't reach the
    /// engine (Windows); without it the engine is ended at once there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_stop: Option<HttpStop>,
    /// How to start the engine for a model that turns texts into vectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<EmbeddingSpec>,
    /// Where the project publishes new versions, for the check the user can ask for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub releases: Option<Releases>,
    /// Levels the engine takes as `reasoning_effort`, for models without a readable template.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning: Vec<ReasoningRule>,
}

/// `levels` for models whose name contains `model`, ignoring case and punctuation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasoningRule {
    #[serde(default)]
    pub model: String,
    pub levels: Vec<String>,
}

/// What an engine needs to serve an embedding model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingSpec {
    /// Added for a model whose file says it is an embedding model.
    pub args: Vec<String>,
    /// Leave `args` out when this flag is missing from `--help`.
    #[serde(default)]
    pub requires: Option<String>,
    /// Flags that mean the same when the user passes them in the extra arguments.
    #[serde(default)]
    pub flags: Vec<String>,
    /// Parameter values for such a model where the user set none, never above its own context length.
    #[serde(default)]
    pub values: BTreeMap<String, u64>,
}

impl EmbeddingSpec {
    /// Whether these extra arguments start the engine for embeddings.
    pub(crate) fn asked_in(&self, extra_args: &[String]) -> bool {
        extra_args.iter().any(|a| self.flags.contains(a))
    }
}

/// An engine's exit request: `POST {path}` on the engine's port.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpStop {
    pub path: String,
    /// Flags that turn the request on, added to the start command.
    #[serde(default)]
    pub args: Vec<String>,
    /// Leave the request (and `args`) out when this flag is missing from `--help`.
    #[serde(default)]
    pub requires: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDefaults {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub values: BTreeMap<String, Value>,
}

/// A runtime folder found by a glob pattern. `{runtime}` in `prefix_args` and
/// `model_dirs` is replaced with the folder that matched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSpec {
    /// Path pattern; `*` matches inside one folder name, `~/` is the home folder.
    /// When several folders match, the one with the highest version number wins.
    pub glob: String,
    /// Program to run, relative to the runtime folder.
    pub program: String,
    /// Arguments placed before every command (e.g. the launcher script).
    #[serde(default)]
    pub prefix_args: Vec<String>,
    /// Extra folders to scan for models, such as draft models stored next to the runtime.
    /// Only their first level is scanned.
    #[serde(default)]
    pub model_dirs: Vec<String>,
}

fn default_version_args() -> Vec<String> {
    vec!["--version".into()]
}
fn default_help_args() -> Vec<String> {
    vec!["--help".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftSpec {
    pub args: Vec<String>,
    /// Use `fallback_args` when this flag is missing from `--help`.
    #[serde(default)]
    pub requires: Option<String>,
    #[serde(default)]
    pub fallback_args: Vec<String>,
    /// Added when both the model and the draft are on this computer
    /// (splash: `--offline`, so it doesn't look the draft up online).
    #[serde(default)]
    pub local_args: Vec<String>,
    /// Whether the draft may be a folder instead of a single file.
    #[serde(default)]
    pub accepts_dir: bool,
    /// Use a paired draft model by default when the user hasn't picked one.
    #[serde(default)]
    pub auto: bool,
}

/// How to fill a parameter by itself when the user leaves it empty or sets "auto".
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AutoRule {
    /// Only apply on machines with at most this much memory; above it the
    /// engine's own default is used and the flag is left out.
    #[serde(default)]
    pub max_ram_gb: Option<f64>,
    /// Fixed value to use.
    #[serde(default)]
    pub value: Option<Value>,
    /// Share of total memory, written in MiB with an `M` suffix (rounded down to 256 MiB).
    #[serde(default)]
    pub ram_fraction: Option<f64>,
    /// Share of the memory budget still free for this model (budget minus the
    /// models already loaded). With `ram_fraction` the smaller of the two is used.
    #[serde(default)]
    pub free_fraction: Option<f64>,
    /// Lower bound on a memory pool. Explicit values below it are rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_bytes: Option<u64>,
    /// Value used on machines with more memory than `max_ram_gb` (instead of leaving it out).
    #[serde(default)]
    pub value_above: Option<Value>,
    /// For a context parameter: take the largest `tune` value (up to the model's own
    /// maximum) whose weights plus KV cache fit the free memory budget. The rule's other
    /// fields are the fallback when the model's size or the budget isn't known.
    #[serde(default)]
    pub fit: bool,
    /// Default context by GGUF architecture, before fitting within the memory budget.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context_by_arch: BTreeMap<String, u64>,
}

/// Memory facts used to fill "auto" values.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemInfo {
    pub total_bytes: u64,
    /// Budget still free for the model being loaded.
    pub free_budget_bytes: u64,
    /// The part of that budget cached prompts may use, when it is less than the whole:
    /// loaded models' caches may still grow, and other apps hold memory too.
    pub cache_room_bytes: Option<u64>,
    /// Dedicated GPU memory budget on discrete-GPU hosts (Windows), used to keep
    /// auto-fitted context from silently spilling into WDDM shared memory.
    pub vram_budget_bytes: Option<u64>,
}

impl MemInfo {
    pub fn total(total_bytes: u64) -> Self {
        Self { total_bytes, free_budget_bytes: total_bytes, ..Default::default() }
    }
}

fn mib_string(bytes: f64) -> Option<String> {
    let mib = (bytes / (1u64 << 20) as f64) as u64 / 256 * 256;
    (mib > 0).then(|| format!("{mib}M"))
}

/// Parses sizes like "9216M", "18G", "512MiB" or plain bytes.
pub fn parse_size(s: &str) -> Option<u64> {
    let t = s.trim().to_ascii_uppercase();
    let t = t.trim_end_matches("IB").trim_end_matches('B');
    let (num, mul) = match t.chars().last()? {
        'K' => (&t[..t.len() - 1], 1u64 << 10),
        'M' => (&t[..t.len() - 1], 1u64 << 20),
        'G' => (&t[..t.len() - 1], 1u64 << 30),
        'T' => (&t[..t.len() - 1], 1u64 << 40),
        _ => (t, 1),
    };
    let v: f64 = num.trim().parse().ok()?;
    (v >= 0.0).then_some((v * mul as f64) as u64)
}

impl AutoRule {
    pub fn resolve(&self, mem: MemInfo) -> Option<String> {
        let gb = mem.total_bytes as f64 / (1u64 << 30) as f64;
        if let Some(max) = self.max_ram_gb {
            if mem.total_bytes > 0 && gb > max + 0.01 {
                return self.value_above.as_ref().map(value_str);
            }
        }
        if let Some(v) = &self.value {
            return Some(value_str(v));
        }
        if mem.total_bytes == 0 {
            return None;
        }
        let a = self.ram_fraction.map(|f| mem.total_bytes as f64 * f);
        let b = self.free_fraction.map(|f| mem.free_budget_bytes as f64 * f);
        let bytes = match (a, b) {
            (Some(a), Some(b)) => a.min(b),
            (Some(x), None) | (None, Some(x)) => x,
            (None, None) => return None,
        };
        let rounded = mib_string(bytes);
        if let Some(min) = self.min_bytes {
            if rounded.as_deref().and_then(parse_size).unwrap_or(0) < min {
                return Some(format!("{}M", min.div_ceil(1 << 20)));
            }
        }
        rounded
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamSpec {
    pub key: String,
    pub label: String,
    /// int | float | string | choice | bool | path | mmproj
    #[serde(rename = "type")]
    pub kind: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub default: Option<Value>,
    /// Skip this parameter when the engine's `--help` doesn't mention the flag.
    #[serde(default)]
    pub requires: Option<String>,
    /// Only applies when a draft model is set.
    #[serde(default)]
    pub needs_draft: bool,
    /// Candidate values for auto-tuning.
    #[serde(default)]
    pub tune: Vec<Value>,
    /// "context" marks the parameter that sets the context length.
    #[serde(default)]
    pub tune_role: Option<String>,
    #[serde(default)]
    pub help: Option<String>,
    /// Value picked by the app when the field is empty or "auto".
    #[serde(default)]
    pub auto: Option<AutoRule>,
    /// The value caps the engine's memory use; the app then counts this much for the model.
    #[serde(default)]
    pub memory_limit: bool,
    /// The value caps a prompt cache in MiB that the engine keeps beside the model
    /// (0 turns it off, -1 is no cap); see `prompt_cache`.
    #[serde(default)]
    pub prompt_cache: bool,
    /// What the engine uses when the flag isn't passed, if its `--help` doesn't say.
    #[serde(default)]
    pub engine_default: Option<i64>,
    /// Flags that make this parameter meaningless (e.g. an embedding server has no prompt cache).
    #[serde(default)]
    pub unused_with: Vec<String>,
    /// Other spellings of the flag (e.g. "--ctx-size" for "-c"), recognised when importing a command.
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledEngine {
    #[serde(flatten)]
    pub manifest: EngineManifest,
    pub path: PathBuf,
    /// Arguments placed before every command, e.g. a launcher script.
    #[serde(default)]
    pub prefix_args: Vec<String>,
    /// Runtime folder the engine was found in, if it came from `runtimes`.
    pub runtime_dir: Option<PathBuf>,
    /// Extra folders to scan for models (first level only).
    pub model_dirs: Vec<PathBuf>,
    pub version: Option<String>,
    /// Where the manifest came from: "builtin" or a file path.
    pub manifest_source: String,
    #[serde(skip)]
    pub help_text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub supported_here: bool,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub manifest_source: String,
    pub formats: Vec<ModelFormat>,
    pub api: Vec<String>,
}

impl InstalledEngine {
    pub fn supports(&self, flag: &str) -> bool {
        // If --help printed nothing we can't tell, so assume the flag exists.
        self.help_text.is_empty()
            || self.help_text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))).any(|token| token == flag)
    }
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// The exit request to use on this system, if the installed version has it. Unix
    /// engines get Ctrl+C instead, so nothing changes in their start command.
    fn http_stop(&self, unix: bool) -> Option<&HttpStop> {
        self.manifest.http_stop.as_ref().filter(|s| !unix && s.requires.as_deref().is_none_or(|flag| self.supports(flag)))
    }

    /// Resolve once, before fitting the context, so the budget uses the same KV
    /// type and physical batch size as the engine. User and script values win.
    fn with_model_defaults<'a>(&self, entry: &CatalogEntry, params: &'a LoadParams) -> Cow<'a, LoadParams> {
        let mut resolved = self.with_embedding(entry, params);
        let Some(architecture) = entry.gguf.as_ref().and_then(|g| g.architecture.as_ref()) else { return resolved };
        let Some(rule) = self.manifest.model_defaults.get(architecture) else { return resolved };
        if rule.os.as_deref().is_some_and(|os| os != std::env::consts::OS)
            || rule.arch.as_deref().is_some_and(|arch| arch != std::env::consts::ARCH)
        {
            return resolved;
        }
        // Profiles saved before a flag was added to the manifest may still
        // supply it in extra_args. Avoid passing conflicting switches twice.
        let extra = params_from_args(&self.manifest, &params.extra_args);
        let flash = extra.values.get("flash_attn").or_else(|| params.values.get("flash_attn"));
        for p in &self.manifest.params {
            let Some(value) = rule.values.get(&p.key) else { continue };
            if params.values.contains_key(&p.key) || extra.values.contains_key(&p.key) {
                continue;
            }
            if p.requires.as_deref().is_some_and(|flag| !self.supports(flag)) {
                continue;
            }
            // Quantized V needs flash attention. Leave the engine's cache type
            // alone if the user explicitly disables it.
            if p.key == "cache_type" && flash.and_then(Value::as_str) == Some("off") {
                continue;
            }
            resolved.to_mut().values.insert(p.key.clone(), value.clone());
        }
        resolved
    }
}

impl InstalledEngine {
    /// The engine's settings for an embedding model, when `entry` is one.
    fn with_embedding<'a>(&self, entry: &CatalogEntry, params: &'a LoadParams) -> Cow<'a, LoadParams> {
        let mut resolved = Cow::Borrowed(params);
        let Some(info) = entry.gguf.as_ref().filter(|g| g.is_embedding()) else { return resolved };
        let Some(spec) = &self.manifest.embedding else { return resolved };
        if spec.requires.as_deref().is_some_and(|flag| !self.supports(flag)) {
            return resolved;
        }
        if spec.asked_in(&params.extra_args) {
            // The user set it up by hand.
            return resolved;
        }
        resolved.to_mut().extra_args.extend(spec.args.iter().cloned());
        let extra = params_from_args(&self.manifest, &params.extra_args);
        for p in &self.manifest.params {
            let Some(value) = spec.values.get(&p.key) else { continue };
            let set = params.values.get(&p.key).is_some_and(|v| !matches!(value_str(v).as_str(), "" | "auto"));
            if set || extra.values.contains_key(&p.key) || p.requires.as_deref().is_some_and(|flag| !self.supports(flag)) {
                continue;
            }
            let value = info.context_length.filter(|n| *n > 0).map_or(*value, |max| max.min(*value));
            resolved.to_mut().values.insert(p.key.clone(), value.into());
        }
        resolved
    }
}

impl EngineManifest {
    pub fn supported_here(&self) -> bool {
        let os_ok = self.platforms.is_empty() || self.platforms.iter().any(|p| p == std::env::consts::OS);
        let arch_ok = self.arch.is_empty() || self.arch.iter().any(|a| a == std::env::consts::ARCH);
        os_ok && arch_ok
    }
    pub fn param(&self, key: &str) -> Option<&ParamSpec> {
        self.params.iter().find(|p| p.key == key)
    }

    /// The reasoning levels this engine takes for `entry`. A GGUF file's own template says it better.
    pub fn efforts(&self, entry: &CatalogEntry) -> Vec<String> {
        if entry.gguf.is_some() || entry.is_draft {
            return Vec::new();
        }
        let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
        let names =
            [Some(entry.id.as_str()), Some(entry.display_name.as_str()), entry.model_ref.as_deref()].map(|n| plain(n.unwrap_or("")));
        let rule = self.reasoning.iter().find(|r| names.iter().any(|n| n.contains(&plain(&r.model))));
        rule.map(|r| r.levels.clone()).unwrap_or_default()
    }
}

const KNOWN_REASONING: &str = include_str!("../../../engines/reasoning.toml");

/// Built-in manifests, then user manifests (same id replaces the built-in one).
pub fn load_manifests(config_dir: &Path) -> Vec<(EngineManifest, String)> {
    let mut by_id: BTreeMap<String, (EngineManifest, String)> = BTreeMap::new();
    for (name, text) in BUILTIN {
        match toml::from_str::<EngineManifest>(text) {
            Ok(m) => {
                by_id.insert(m.id.clone(), (m, "builtin".into()));
            }
            Err(e) => tracing::error!("built-in manifest {name} is invalid: {e}"),
        }
    }
    let dir = config_dir.join("engines");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            if f.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let parsed = std::fs::read_to_string(&f)
                .map_err(anyhow::Error::from)
                .and_then(|t| toml::from_str::<EngineManifest>(&t).map_err(Into::into));
            match parsed {
                Ok(m) => {
                    tracing::info!("engine manifest {} from {}", m.id, f.display());
                    by_id.insert(m.id.clone(), (m, f.display().to_string()));
                }
                Err(e) => tracing::warn!("skipping engine manifest {}: {e}", f.display()),
            }
        }
    }
    // A description written before the field existed still gets what the engine's project documents.
    let known: BTreeMap<String, Vec<ReasoningRule>> = toml::from_str(KNOWN_REASONING).unwrap_or_else(|e| {
        tracing::error!("built-in reasoning levels are invalid: {e}");
        BTreeMap::new()
    });
    for (m, _) in by_id.values_mut().filter(|(m, _)| m.reasoning.is_empty()) {
        m.reasoning = known.get(&m.executable).cloned().unwrap_or_default();
    }
    by_id.into_values().collect()
}

/// Manifest files in <config dir>/engines, with the id each declares.
pub fn user_manifest_files(config_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(config_dir.join("engines")) else { return vec![] };
    let mut out: Vec<(String, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|f| f.extension().and_then(|e| e.to_str()) == Some("toml"))
        .filter_map(|f| {
            let m = toml::from_str::<EngineManifest>(&std::fs::read_to_string(&f).ok()?).ok()?;
            Some((m.id, f))
        })
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

pub(crate) fn exe_name(name: &str) -> String {
    if cfg!(windows) && !name.to_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

pub(crate) fn common_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut v = vec![];
    if cfg!(target_os = "macos") {
        v.push(PathBuf::from("/opt/homebrew/bin"));
        v.push(PathBuf::from("/usr/local/bin"));
    }
    if cfg!(unix) {
        v.push(home.join(".local/bin"));
        v.push(home.join("llama.cpp/build/bin"));
    }
    if cfg!(windows) {
        if let Some(local) = dirs::data_local_dir() {
            v.push(local.join("Microsoft/WinGet/Links"));
        }
        v.push(home.join("llama.cpp/build/bin/Release"));
        v.push(home.join("llama.cpp"));
    }
    v
}

pub(crate) fn expand_home(s: &str) -> PathBuf {
    match s.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(s),
    }
}

pub fn find_executable(name: &str, extra: &[String], explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_path_buf());
    }
    let file = exe_name(name);
    let path_dirs = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    path_dirs.into_iter().chain(extra.iter().map(|s| expand_home(s))).chain(common_dirs()).map(|d| d.join(&file)).find(|p| p.is_file())
}

/// `*` wildcard match within one name.
fn wildcard(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(idx) => rest = &rest[idx + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// Folders and files matching a pattern like `~/Library/Application Support/*/runtime/x-*`.
pub fn glob_paths(pattern: &str) -> Vec<PathBuf> {
    let full = expand_home(pattern);
    let mut current: Vec<PathBuf> = vec![PathBuf::new()];
    for comp in full.components() {
        let text = comp.as_os_str().to_string_lossy().to_string();
        if !text.contains('*') {
            for c in current.iter_mut() {
                c.push(comp.as_os_str());
            }
            continue;
        }
        let mut next = Vec::new();
        for dir in &current {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if !name.starts_with('.') && wildcard(&text, &name) {
                    next.push(dir.join(&name));
                }
            }
        }
        current = next;
    }
    current.into_iter().filter(|p| p.exists()).collect()
}

/// Numbers in a name, for picking the newest version ("llama-b13005" > "llama-b12774").
fn version_key(p: &Path) -> Vec<u64> {
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    name.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
    pub runtime_dir: Option<PathBuf>,
    pub model_dirs: Vec<PathBuf>,
}

fn runtime_subst(s: &str, root: &Path) -> String {
    s.replace("{runtime}", &root.display().to_string())
}

/// Tries one runtime folder against a runtime spec.
fn locate_in_runtime(spec: &RuntimeSpec, root: &Path) -> Option<Located> {
    let program = root.join(exe_name(&spec.program));
    if !program.is_file() {
        return None;
    }
    let prefix_args: Vec<String> = spec.prefix_args.iter().map(|a| runtime_subst(a, root)).collect();
    // A prefix that names a file (the launcher script) must exist too.
    if prefix_args.iter().any(|a| a.starts_with(&root.display().to_string()) && !Path::new(a).exists()) {
        return None;
    }
    let model_dirs = spec
        .model_dirs
        .iter()
        .map(|d| {
            let p = PathBuf::from(runtime_subst(d, root));
            std::fs::canonicalize(&p).unwrap_or(p)
        })
        .filter(|p| p.is_dir())
        .collect();
    Some(Located { program, prefix_args, runtime_dir: Some(root.to_path_buf()), model_dirs })
}

/// Finds an engine: explicit path from config.toml (a program or a runtime folder),
/// then the executable in PATH and common folders, then bundled runtime folders.
pub fn locate_engine(m: &EngineManifest, explicit: Option<&Path>) -> Option<Located> {
    let plain = |program: PathBuf| Located { program, prefix_args: vec![], runtime_dir: None, model_dirs: vec![] };
    if let Some(p) = explicit {
        if p.is_dir() {
            return m.runtimes.iter().find_map(|r| locate_in_runtime(r, p));
        }
        return p.is_file().then(|| plain(p.to_path_buf()));
    }
    if let Some(p) = find_executable(&m.executable, &m.search_dirs, None) {
        return Some(plain(p));
    }
    // Several programs may each have brought one, so the newest counts, not the first place in the list.
    let mut roots: Vec<(&RuntimeSpec, PathBuf)> =
        m.runtimes.iter().flat_map(|spec| glob_paths(&spec.glob).into_iter().map(move |p| (spec, p))).filter(|(_, p)| p.is_dir()).collect();
    roots.sort_by_key(|(_, p)| std::cmp::Reverse(version_key(p)));
    roots.iter().find_map(|(spec, root)| locate_in_runtime(spec, root))
}

async fn run_capture(path: &Path, args: &[String]) -> String {
    let mut command = tokio::process::Command::new(path);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let fut = command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    match tokio::time::timeout(Duration::from_secs(10), fut).await {
        Ok(Ok(out)) => {
            let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&out.stderr));
            s
        }
        _ => String::new(),
    }
}

fn version_line(s: &str) -> Option<String> {
    let has_dotted_number = |l: &str| {
        let b = l.as_bytes();
        (1..b.len().saturating_sub(1)).any(|i| b[i] == b'.' && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit())
    };
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty() && l.len() < 200).collect();
    lines
        .iter()
        .find(|l| l.to_lowercase().contains("version") || l.starts_with(|c: char| c.is_ascii_digit()))
        .or_else(|| lines.iter().take(3).find(|l| has_dotted_number(l)))
        .map(|l| l.chars().take(120).collect())
}

/// Runs a found engine's version and help commands.
pub async fn probe_located(m: EngineManifest, loc: Located, source: String) -> InstalledEngine {
    let with_prefix = |a: &[String]| loc.prefix_args.iter().chain(a.iter()).cloned().collect::<Vec<_>>();
    let version = version_line(&run_capture(&loc.program, &with_prefix(&m.version_args)).await).or_else(|| {
        // Bundled runtimes usually carry the version in their folder name.
        loc.runtime_dir.as_ref().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string())
    });
    let help_text = run_capture(&loc.program, &with_prefix(&m.help_args)).await;
    InstalledEngine {
        manifest: m,
        path: loc.program,
        prefix_args: loc.prefix_args,
        runtime_dir: loc.runtime_dir,
        model_dirs: loc.model_dirs,
        version,
        manifest_source: source,
        help_text,
    }
}

/// Detects every engine. Returns the installed ones and a status row for all.
pub async fn detect_engines(cfg: &AppConfig, config_dir: &Path) -> (Vec<InstalledEngine>, Vec<EngineStatus>) {
    let mut installed = Vec::new();
    let mut status = Vec::new();
    for (m, source) in load_manifests(config_dir) {
        let explicit = cfg.engine_paths.get(&m.id).map(PathBuf::as_path);
        let supported = m.supported_here();
        let located = if supported { locate_engine(&m, explicit) } else { None };
        let path = located.as_ref().map(|l| l.program.clone());
        let mut row = EngineStatus {
            id: m.id.clone(),
            name: m.name.clone(),
            installed: path.is_some(),
            supported_here: supported,
            path: path.clone(),
            version: None,
            manifest_source: source.clone(),
            formats: m.formats.clone(),
            api: m.api.clone(),
        };
        if let Some(loc) = located {
            let e = probe_located(m, loc, source).await;
            row.version = e.version.clone();
            installed.push(e);
        }
        status.push(row);
    }
    installed.sort_by_key(|e| std::cmp::Reverse(e.manifest.priority));
    (installed, status)
}

/// Engine ids (installed, best first) that can run a model of this format.
pub fn engines_for(format: ModelFormat, installed: &[InstalledEngine]) -> Vec<String> {
    installed.iter().filter(|e| e.manifest.formats.contains(&format)).map(|e| e.manifest.id.clone()).collect()
}

/// Whether an engine can take this draft (a folder needs `accepts_dir`).
pub fn engine_takes_draft(engine: &InstalledEngine, draft_path: &Path) -> bool {
    match &engine.manifest.draft {
        Some(spec) => spec.accepts_dir || !draft_path.is_dir(),
        None => false,
    }
}

/// The draft an engine would use by itself: the first paired draft it can take,
/// only for engines whose manifest turns automatic drafts on.
pub fn auto_draft(engine: &InstalledEngine, candidates: &[(String, PathBuf)]) -> Option<PathBuf> {
    if !engine.manifest.draft.as_ref().map(|d| d.auto).unwrap_or(false) {
        return None;
    }
    candidates.iter().map(|(_, p)| p).find(|p| engine_takes_draft(engine, p)).cloned()
}

/// Orders the engines that can run a model: engines that will use one of its paired
/// drafts by themselves come first, then by priority.
pub fn rank_engines(engine_ids: &[String], installed: &[InstalledEngine], candidates: &[(String, PathBuf)]) -> Vec<String> {
    let mut ids: Vec<(bool, i32, String)> = engine_ids
        .iter()
        .filter_map(|id| installed.iter().find(|e| &e.manifest.id == id))
        .map(|e| (auto_draft(e, candidates).is_some(), e.manifest.priority, e.manifest.id.clone()))
        .collect();
    ids.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    ids.into_iter().map(|t| t.2).collect()
}

pub fn choose_engine<'a>(entry: &CatalogEntry, params: &LoadParams, installed: &'a [InstalledEngine]) -> Result<&'a InstalledEngine> {
    if let Some(id) = &params.engine {
        let e = installed.iter().find(|e| &e.manifest.id == id).ok_or_else(|| anyhow!("engine {id} is not installed"))?;
        if !e.manifest.formats.contains(&entry.format) {
            bail!("{} can't run {:?} models", e.manifest.name, entry.format);
        }
        return Ok(e);
    }
    if let Some(pref) = &entry.preferred_engine {
        if let Some(e) = installed.iter().find(|e| &e.manifest.id == pref) {
            return Ok(e);
        }
    }
    // The catalog orders engines best first for this model (see `rank_engines`).
    for id in &entry.engines {
        if let Some(e) = installed.iter().find(|e| &e.manifest.id == id && e.manifest.formats.contains(&entry.format)) {
            return Ok(e);
        }
    }
    installed.iter().find(|e| e.manifest.formats.contains(&entry.format)).ok_or_else(|| anyhow!("no installed engine can run {}", entry.id))
}

#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub(crate) shared_model: Option<crate::sharing::SharedModel>,
    pub engine_id: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub port: u16,
    pub health_path: String,
    /// Context length passed to the engine, if any.
    pub context: Option<u64>,
    /// Where `context` came from: "set" (the user's value), "fit" (the largest that fits
    /// in memory), "auto" (a fixed automatic value) or "engine" (not passed; the engine decides).
    pub context_source: &'static str,
    /// Memory cap passed to the engine, if any.
    pub memory_limit: Option<u64>,
    /// Estimate including local draft, projector, KV, prompt cache and runtime overhead, before any explicit memory cap.
    pub uncapped_bytes: u64,
    pub kv_bytes: Option<u64>,
    /// Memory for cached prompts, when the engine keeps such a cache.
    pub prompt_cache: Option<PromptCache>,
    pub projector_bytes: u64,
    /// Total model weights on GPU/RAM (main model + draft + vision projector).
    pub weights_bytes: u64,
    pub fatal_logs: Vec<String>,
    /// Model files the engine maps into memory (see EngineManifest::maps_model_file).
    pub mapped_files: Vec<PathBuf>,
    /// Path that makes the engine exit by itself (see EngineManifest::http_stop); None
    /// where the engine gets Ctrl+C or has no such request.
    pub stop_path: Option<String>,
    /// Started to turn texts into vectors, not to chat.
    pub embedding: bool,
    /// Reasoning levels the engine itself takes for this model (see EngineManifest::efforts).
    pub efforts: Vec<String>,
}

impl LaunchSpec {
    /// A cap limits allocation, but very small caps do not make a large
    /// model viable. Keep the same admission rule for preview, load and tuning.
    pub fn required_bytes(&self) -> u64 {
        match self.memory_limit {
            Some(limit) => limit.max(self.uncapped_bytes / 2),
            None => self.uncapped_bytes,
        }
    }

    pub fn command_line(&self) -> String {
        let mut s = self.program.display().to_string();
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push_str(&format!("\"{a}\""));
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

fn value_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Turns a manifest, a model and load parameters into a command line.
/// `draft` is the resolved draft model (path or reference), if any.
pub fn build_launch(
    engine: &InstalledEngine,
    entry: &CatalogEntry,
    params: &LoadParams,
    draft: Option<&str>,
    port: u16,
    mem: MemInfo,
) -> Result<LaunchSpec> {
    let m = &engine.manifest;
    let given = params;
    let resolved = engine.with_model_defaults(entry, params);
    let params = resolved.as_ref();
    let embedding = m.embedding.as_ref().is_some_and(|e| e.asked_in(&params.extra_args));
    // A folder named like "x.gguf" that holds the real file: use the file inside.
    let model_file = match (&entry.path, entry.format) {
        (Some(p), ModelFormat::Gguf) if p.is_dir() => {
            Some(crate::detect::models::resolve_gguf_file(p).ok_or_else(|| anyhow!("no model file found in {}", p.display()))?)
        }
        (p, _) => p.clone(),
    };
    let model_path = model_file.as_ref().map(|p| p.display().to_string());
    // Split (sharded) GGUF models are passed as their folder to engines that take folders.
    let model_dir_or_file = model_file.as_ref().map(|p| {
        if entry.format == ModelFormat::Gguf && entry.shard_count > 1 {
            p.parent().unwrap_or(p).display().to_string()
        } else {
            p.display().to_string()
        }
    });
    let model_name = entry.model_ref.clone().unwrap_or_else(|| entry.id.clone());
    // splash wants an OWNER/REPO name even for local files; it becomes the API model name.
    let model_repo = entry.model_ref.clone().unwrap_or_else(|| format!("local/{}", entry.id));
    if let (Some(d), Some(spec)) = (draft, &m.draft) {
        if !spec.accepts_dir && Path::new(d).is_dir() {
            bail!("{} needs a draft model file, but {d} is a folder", m.name);
        }
    }
    let subst = |t: &str, value: Option<&str>| -> Result<String> {
        let mut s = t.to_string();
        if s.contains("{model_path}") {
            let p = model_path.as_deref().ok_or_else(|| anyhow!("{} needs a local model file", m.name))?;
            s = s.replace("{model_path}", p);
        }
        if s.contains("{model_dir_or_file}") {
            let p = model_dir_or_file.as_deref().ok_or_else(|| anyhow!("{} needs a local model file", m.name))?;
            s = s.replace("{model_dir_or_file}", p);
        }
        s = s
            .replace("{model_name}", &model_name)
            .replace("{model_repo}", &model_repo)
            .replace("{model_id}", &entry.id)
            .replace("{port}", &port.to_string())
            .replace("{host}", "127.0.0.1");
        if let Some(d) = draft {
            s = s.replace("{draft}", d);
        }
        if let Some(v) = value {
            s = s.replace("{value}", v);
        }
        Ok(s)
    };

    let mut args = Vec::new();
    for a in &m.args {
        args.push(subst(a, None)?);
    }
    if model_path.is_some() {
        for a in &m.path_args {
            args.push(subst(a, None)?);
        }
    }
    if let (Some(_), Some(spec)) = (draft, &m.draft) {
        let use_main = spec.requires.as_deref().map(|f| engine.supports(f)).unwrap_or(true);
        let tmpl = if use_main || spec.fallback_args.is_empty() { &spec.args } else { &spec.fallback_args };
        for a in tmpl {
            args.push(subst(a, None)?);
        }
        let draft_local = draft.map(|d| Path::new(d).exists()).unwrap_or(false);
        if draft_local && model_path.is_some() {
            for a in &spec.local_args {
                args.push(subst(a, None)?);
            }
        }
    }
    let draft_size = match draft {
        Some(d) if std::path::Path::new(d).is_dir() => std::fs::read_dir(d)
            .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
            .unwrap_or(0),
        Some(d) => std::fs::metadata(d).map(|m| m.len()).unwrap_or(0),
        None => 0,
    };

    // Resolve the projector before auto-fitting the context, even when the manifest
    // lists the context first. A projector merely found in the same folder costs nothing.
    let projector = m.params.iter().find(|p| p.kind == "mmproj").and_then(|p| {
        if p.requires.as_ref().is_some_and(|flag| !engine.supports(flag)) || (p.needs_draft && draft.is_none()) {
            return None;
        }
        let value = params.values.get(&p.key).or(p.default.as_ref())?.as_str()?;
        match value {
            "" => None,
            "auto" => entry.mmproj.clone(),
            _ => Some(PathBuf::from(value)),
        }
    });
    if projector.as_ref().is_some_and(|path| !path.is_file()) {
        bail!("vision projector is missing");
    }
    let projector_bytes = projector.as_ref().and_then(|p| p.metadata().ok()).filter(|m| m.is_file()).map_or(0, |m| m.len());
    let weights = entry.size_bytes.saturating_add(draft_size).saturating_add(projector_bytes);
    let cache_rule = CacheRule::find(engine, params);
    let mut context: Option<u64> = None;
    let mut context_source = "engine";
    // Resolve a user cap before dependent automatic values, independent of
    // parameter order. Keep the original budget for the cap itself.
    let mut allocation = mem;
    for p in m.params.iter().filter(|p| p.memory_limit) {
        if p.requires.as_deref().is_some_and(|flag| !engine.supports(flag)) {
            continue;
        }
        if let Some(raw) = params.values.get(&p.key).or(p.default.as_ref()).filter(|v| !v.is_null()) {
            let value = value_str(raw);
            if !matches!(value.as_str(), "" | "auto") {
                let cap =
                    parse_size(&value).filter(|&b| b > 0 && b < u64::MAX).with_context(|| format!("invalid memory size for {}", p.key))?;
                allocation.free_budget_bytes = allocation.free_budget_bytes.min(cap);
            }
        }
    }
    let mut memory_limit: Option<u64> = None;
    for p in &m.params {
        if p.needs_draft && draft.is_none() {
            continue;
        }
        if let Some(flag) = &p.requires {
            if !engine.supports(flag) {
                continue;
            }
        }
        let mut raw = params.values.get(&p.key).cloned().or_else(|| p.default.clone());
        let wants_auto = match &raw {
            None => true,
            Some(Value::String(s)) => s == "auto" && p.kind != "mmproj",
            Some(Value::Null) => true,
            _ => false,
        };
        let is_context = p.tune_role.as_deref() == Some("context");
        // The app's own fixed value for an embedding model isn't one the user set.
        let mut source = if embedding && params.values.get(&p.key) != given.values.get(&p.key) { "auto" } else { "set" };
        if wants_auto {
            source = "auto";
            if let Some(rule) = &p.auto {
                let preferred = entry.gguf.as_ref().filter(|_| is_context).and_then(|g| {
                    let n = *rule.context_by_arch.get(g.architecture.as_ref()?)?;
                    Some(g.context_length.filter(|max| *max > 0).map_or(n, |max| n.min(max)))
                });
                let fitted = if rule.fit && is_context {
                    let max = entry.gguf.as_ref().and_then(|g| g.context_length);
                    let mut fit_mem = allocation;
                    fit_mem.vram_budget_bytes = vram_fit_budget(m, entry, params, weights, allocation.vram_budget_bytes);
                    fit_with_weights(entry, params, &p.tune, fit_mem, weights, cache_rule.as_ref(), preferred.or(max))
                } else {
                    None
                };
                raw = match fitted {
                    Some(c) => {
                        source = "fit";
                        Some(Value::from(c))
                    }
                    None => preferred
                        .map(Value::from)
                        .or_else(|| rule.resolve(if p.memory_limit { mem } else { allocation }).map(Value::String)),
                };
            } else if raw.as_ref().and_then(Value::as_str) == Some("auto") {
                raw = None;
            }
        }
        let Some(raw) = raw else { continue };
        if raw.is_null() {
            continue;
        }
        if p.kind == "bool" {
            // Don't repeat a switch another rule already added (e.g. --offline).
            let on = raw.as_bool().unwrap_or(false);
            let rendered: Vec<String> = p.args.iter().map(|a| subst(a, None)).collect::<Result<_>>()?;
            if on && !args.windows(rendered.len().max(1)).any(|w| w == rendered.as_slice()) {
                args.extend(rendered);
            }
            continue;
        }
        let mut v = value_str(&raw);
        if !v.is_empty() && p.kind == "choice" && !p.choices.is_empty() && !p.choices.contains(&v) {
            bail!("invalid choice for {}", p.key);
        }
        if !v.is_empty() && p.kind == "int" {
            let number = v.parse::<i64>().with_context(|| format!("{} must be an integer", p.key))? as f64;
            if p.min.is_some_and(|min| number < min) || p.max.is_some_and(|max| number > max) {
                bail!("{} is out of range", p.key);
            }
        }
        if is_context {
            if let Ok(c) = v.parse::<u64>() {
                context = Some(c);
                context_source = source;
            }
        }
        if p.memory_limit && !v.is_empty() {
            memory_limit =
                Some(parse_size(&v).filter(|&b| b > 0 && b < u64::MAX).with_context(|| format!("invalid memory size for {}", p.key))?);
        }
        if let Some(minimum) = p.auto.as_ref().and_then(|rule| rule.min_bytes) {
            if !v.is_empty() {
                let bytes = parse_size(&v).with_context(|| format!("invalid memory size for {}", p.key))?;
                if bytes < minimum || bytes >= allocation.free_budget_bytes && allocation.free_budget_bytes > 0 {
                    bail!("{} is out of range for the memory budget", p.key);
                }
            }
        }
        if p.kind == "mmproj" {
            match &projector {
                Some(mp) => v = mp.display().to_string(),
                None => continue,
            }
        }
        if v.is_empty() {
            continue;
        }
        for a in &p.args {
            args.push(subst(a, Some(&v))?);
        }
    }
    let http_stop = engine.http_stop(cfg!(unix));
    args.extend(http_stop.iter().flat_map(|s| s.args.iter().cloned()));
    let (mut uncapped_bytes, kv_bytes) = estimate_for_context(entry, params, weights, context);
    let prompt_cache = cache_rule.map(|rule| {
        let room = (mem.total_bytes > 0).then(|| mem.free_budget_bytes.min(mem.cache_room_bytes.unwrap_or(u64::MAX)));
        let (cache, flags) = rule.settle(uncapped_bytes, kv_bytes.unwrap_or(0), room);
        args.extend(flags);
        uncapped_bytes = uncapped_bytes.saturating_add(cache.bytes);
        cache
    });
    if engine.manifest_source == "builtin" {
        for arg in &params.extra_args {
            let flag = arg.split('=').next().unwrap_or_default();
            if matches!(flag, "--host" | "--port" | "--listen" | "--bind") {
                bail!("the manager controls the engine address and port");
            }
        }
    }
    args.extend(params.extra_args.iter().cloned());
    let mut full = engine.prefix_args.clone();
    full.extend(args);
    let args = full;
    let mapped_files =
        if m.maps_model_file && !args.iter().any(|a| m.no_mmap_flags.contains(a)) { mapped_model_files(&args) } else { vec![] };
    let shared_model = (|| {
        if engine.manifest_source != "builtin"
            || entry.is_draft
            || entry.model_ref.is_some()
            || params.extra_args.iter().any(|arg| {
                matches!(
                    arg.split('=').next().unwrap_or_default(),
                    "-m" | "--model"
                        | "--model-dir"
                        | "-mu"
                        | "--model-url"
                        | "-hf"
                        | "--hf-repo"
                        | "-hff"
                        | "--hf-file"
                        | "--draft-model"
                        | "-md"
                        | "--spec-draft-model"
                )
            })
            || draft.is_some_and(|d| !Path::new(d).exists())
            || (m.id == "splash" && !args.iter().any(|s| s == "--offline"))
        {
            return None;
        }
        let program_name = engine.path.file_stem()?.to_str()?;
        if engine.runtime_dir.is_none() && program_name != m.executable {
            return None;
        }
        Some(crate::sharing::SharedModel {
            file: model_file.as_ref()?.canonicalize().ok()?,
            engine: m.id.clone(),
            program: engine.path.canonicalize().ok()?,
            prefix: engine.prefix_args.clone(),
        })
    })();
    Ok(LaunchSpec {
        shared_model,
        engine_id: m.id.clone(),
        program: engine.path.clone(),
        args,
        port,
        health_path: m.health_path.clone(),
        context,
        context_source,
        memory_limit,
        uncapped_bytes,
        kv_bytes,
        prompt_cache,
        projector_bytes,
        weights_bytes: weights,
        fatal_logs: m.fatal_logs.clone(),
        mapped_files,
        stop_path: http_stop.map(|s| s.path.clone()),
        embedding,
        efforts: m.efforts(entry),
    })
}

/// GGUF files named on a command line, with every part of a split model
/// (`name-00001-of-00003.gguf` brings its siblings).
pub fn mapped_model_files(args: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for a in args.iter().filter(|a| a.to_ascii_lowercase().ends_with(".gguf")) {
        let p = PathBuf::from(a);
        if !p.is_file() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        // name-00001-of-00003.gguf -> prefix "name-", suffix "-of-00003.gguf"
        let split = name.len() > 20
            && name
                .rfind("-of-")
                .is_some_and(|i| i >= 6 && name[i - 5..i].chars().all(|c| c.is_ascii_digit()) && &name[i - 6..i - 5] == "-");
        if split {
            let i = name.rfind("-of-").unwrap_or(0);
            let (prefix, suffix) = (&name[..i - 5], &name[i..]);
            if let Some(dir) = p.parent() {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    let mut parts: Vec<PathBuf> = rd
                        .flatten()
                        .map(|e| e.path())
                        .filter(|q| {
                            q.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix) && n.len() == name.len())
                        })
                        .collect();
                    parts.sort();
                    out.extend(parts);
                    continue;
                }
            }
        }
        out.push(p);
    }
    out.sort();
    out.dedup();
    out
}

/// KV cache bytes per element for the cache type the user picked.
pub fn kv_bytes_per_elem(params: &LoadParams) -> f64 {
    match params.str("cache_type").or_else(|| params.str("cache_type_k")).as_deref() {
        Some("q8_0") => 1.0625,
        Some("q4_0") | Some("q4_1") => 0.5625,
        Some("q5_0") | Some("q5_1") => 0.6875,
        Some("f32") => 4.0,
        _ => 2.0,
    }
}

pub(crate) fn estimate_bytes(weights: u64, kv: u64) -> u64 {
    // Allow for compute buffers and runtime overhead. Actual allocation depends on the backend.
    ((weights as f64 + kv as f64) * 1.08) as u64
}

/// Uncapped total and the KV portion when the model layout is known.
fn estimate_for_context(entry: &CatalogEntry, params: &LoadParams, weights: u64, context: Option<u64>) -> (u64, Option<u64>) {
    let ctx = context.filter(|c| *c > 0).or_else(|| entry.gguf.as_ref()?.context_length.map(|c| c.min(32768))).unwrap_or(4096);
    let kv = kv_cache_bytes(entry, params, ctx);
    (estimate_bytes(weights, kv.unwrap_or(0)), kv)
}

fn kv_cache_bytes(entry: &CatalogEntry, params: &LoadParams, ctx: u64) -> Option<u64> {
    let g = entry.gguf.as_ref()?;
    let bpe = kv_bytes_per_elem(params);
    let Some(swa) = g.sliding_window else {
        return g.kv_bytes_for_context(ctx, bpe).map(|n| n as u64);
    };
    // llama.cpp reserves room for a physical batch beyond the local attention
    // window, rounded up to a block. Full SWA uses the whole context instead.
    let window = if params.extra_args.iter().any(|arg| arg == "--swa-full") {
        ctx
    } else {
        let batch = params.int("ubatch_size").unwrap_or(512).min(params.int("batch_size").unwrap_or(ctx));
        let slots = params.int("parallel").unwrap_or(1).max(1);
        swa.saturating_mul(slots).saturating_add(batch).div_ceil(256).saturating_mul(256)
    };
    g.kv_bytes_for_windows(ctx, window, bpe).map(|n| n as u64)
}

/// The largest context from `steps` (capped at the model's trained maximum) whose
/// weights plus KV cache fit the free budget with 1 GiB to spare. None when the model's
/// layout or the budget isn't known.
pub fn fit_context(entry: &CatalogEntry, params: &LoadParams, steps: &[Value], mem: MemInfo) -> Option<u64> {
    let max = entry.gguf.as_ref()?.context_length;
    fit_with_weights(entry, params, steps, mem, entry.size_bytes, None, max)
}

/// Apply the discrete-GPU VRAM budget to auto-context only when the model is expected
/// to keep all layers on GPU and its weights fit in VRAM.
fn vram_fit_budget(
    manifest: &EngineManifest,
    entry: &CatalogEntry,
    params: &LoadParams,
    weights: u64,
    vram_budget: Option<u64>,
) -> Option<u64> {
    let budget = vram_budget.filter(|&b| b > 0)?;
    if !manifest.params.iter().any(|p| p.key == "gpu_layers") {
        return None;
    }
    let layers = entry.gguf.as_ref().and_then(|g| g.block_count);
    // Imported scripts and older profiles may carry these flags as extra arguments.
    let extra = params_from_args(manifest, &params.extra_args).values;
    let number = |key: &str| {
        let value = extra.get(key).or_else(|| params.values.get(key))?;
        value.as_u64().or_else(|| value.as_str()?.parse().ok())
    };
    // Experts kept on the CPU leave room in VRAM just like whole layers do.
    let partial =
        number("gpu_layers").is_some_and(|n| n == 0 || layers.is_some_and(|l| n < l)) || number("n_cpu_moe").is_some_and(|n| n > 0);
    if partial || estimate_bytes(weights, 0) >= budget {
        return None;
    }
    Some(budget)
}

/// Largest context smaller than `current_ctx` that fits weights + KV within `vram_budget`.
/// Returns None when weights alone exceed `vram_budget` or no smaller step fits.
pub(crate) fn fit_context_for_vram(
    entry: &CatalogEntry,
    params: &LoadParams,
    steps: &[Value],
    weights: u64,
    vram_budget: u64,
    current_ctx: u64,
) -> Option<u64> {
    let max = entry.gguf.as_ref()?.context_length.unwrap_or(current_ctx).min(current_ctx);
    if vram_budget == 0 || weights == 0 || estimate_bytes(weights, 0) >= vram_budget {
        return None;
    }
    let mut cands: Vec<u64> = [4096u64, 8192, 16384, 32768, 65536, 131072, 196608, 262144]
        .into_iter()
        .chain(steps.iter().filter_map(Value::as_u64))
        .filter(|&c| c > 0 && c < current_ctx && c <= max)
        .collect();
    cands.sort_unstable();
    cands.dedup();
    cands.into_iter().rev().find(|&c| kv_cache_bytes(entry, params, c).is_some_and(|kv| estimate_bytes(weights, kv) <= vram_budget))
}

/// Returns true when switching KV cache from f16/f32 to q8_0 makes `ctx` fit inside `vram_budget`.
pub(crate) fn q8_kv_fits_vram(entry: &CatalogEntry, params: &LoadParams, weights: u64, vram_budget: u64, ctx: u64) -> bool {
    if vram_budget == 0 || weights == 0 || ctx == 0 || kv_bytes_per_elem(params) <= 1.1 {
        return false;
    }
    let mut q8 = params.clone();
    q8.values.insert("cache_type".into(), Value::String("q8_0".into()));
    kv_cache_bytes(entry, &q8, ctx).is_some_and(|kv| estimate_bytes(weights, kv) <= vram_budget)
}

fn fit_with_weights(
    entry: &CatalogEntry,
    params: &LoadParams,
    steps: &[Value],
    mem: MemInfo,
    weights: u64,
    cache: Option<&CacheRule>,
    max: Option<u64>,
) -> Option<u64> {
    let max = max.filter(|n| *n > 0)?;
    if mem.free_budget_bytes == 0 || entry.size_bytes == 0 {
        return None;
    }
    let mut cands: Vec<u64> = steps.iter().filter_map(Value::as_u64).filter(|c| *c <= max).collect();
    if cands.is_empty() || max < 131072 && !cands.contains(&max) && cands.iter().all(|c| *c < max) {
        cands.push(max);
    }
    cands.sort_unstable();
    cands.dedup();
    let fits = |c: u64| {
        kv_cache_bytes(entry, params, c).is_some_and(|kv| {
            let est = estimate_bytes(weights, kv);
            let cached = cache.map_or(0, |rule| rule.set_bytes(kv));
            // Prompt cache stays in system RAM, not dedicated VRAM.
            let ram_ok = est.saturating_add(cached).saturating_add(1 << 30) <= mem.free_budget_bytes;
            let vram_ok = mem.vram_budget_bytes.is_none_or(|vb| est <= vb);
            ram_ok && vram_ok
        })
    };
    // The smallest step is the floor even if it doesn't fit; the load check reports memory.
    let best = cands.iter().rev().copied().find(|c| fits(*c)).unwrap_or(cands[0]);
    kv_cache_bytes(entry, params, best)?;
    Some(best)
}

/// What a command line sets, read back through an engine's parameters.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ParsedArgs {
    /// Parameter values by key, typed like the manifest says.
    pub values: BTreeMap<String, Value>,
    /// Value of the draft-model flag, if any.
    pub draft: Option<String>,
    /// Flags this engine's manifest doesn't describe, kept as extra arguments.
    pub extra_args: Vec<String>,
    /// How many known flags were recognised (used to pick the right engine).
    pub matched: usize,
    /// Keys whose value used a shell variable that couldn't be worked out.
    pub unresolved: Vec<String>,
}

fn has_placeholder(t: &str) -> bool {
    t.contains('{') && t.contains('}')
}

fn unresolved_var(v: &str) -> bool {
    v.contains('$')
}

/// Reads a launch command back into parameter values: the inverse of `build_launch`.
/// Flags set by the app itself (host, port, model paths) are skipped.
pub fn params_from_args(m: &EngineManifest, args: &[String]) -> ParsedArgs {
    // `--flag=value` reads like `--flag value`.
    let mut toks: Vec<String> = Vec::new();
    for a in args {
        match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") && !f.contains(char::is_whitespace) => {
                toks.push(f.to_string());
                toks.push(v.to_string());
            }
            _ => toks.push(a.clone()),
        }
    }
    enum Kind<'a> {
        Param(&'a ParamSpec),
        Draft,
        Skip,
    }
    // Every flag in a template that is followed by a placeholder takes a value;
    // a template of one bare flag is a switch.
    fn flags_in(tmpl: &[String]) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for (i, t) in tmpl.iter().enumerate() {
            if t.starts_with('-') && !has_placeholder(t) {
                out.push((t.clone(), tmpl.get(i + 1).is_some_and(|n| has_placeholder(n))));
            }
        }
        out
    }
    let mut flags: Vec<(String, Kind, bool)> = Vec::new();
    for p in &m.params {
        let fs = flags_in(&p.args);
        let takes = fs.first().map(|f| f.1).unwrap_or(false);
        for (f, t) in fs {
            flags.push((f, Kind::Param(p), t));
        }
        for a in &p.aliases {
            flags.push((a.clone(), Kind::Param(p), takes));
        }
    }
    if let Some(d) = &m.draft {
        for t in [&d.args, &d.fallback_args] {
            for (f, takes) in flags_in(t) {
                flags.push((f, Kind::Draft, takes));
            }
        }
        for (f, takes) in flags_in(&d.local_args) {
            flags.push((f, Kind::Skip, takes));
        }
    }
    // The app's own flags, e.g. --port {port} or --model-dir {model_dir_or_file}.
    let stop_args = m.http_stop.as_ref().map(|s| &s.args);
    for list in [&m.args, &m.path_args].into_iter().chain(stop_args) {
        for (f, takes) in flags_in(list) {
            flags.push((f, Kind::Skip, takes));
        }
    }

    let mut out = ParsedArgs::default();
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let next = toks.get(i + 1);
        let takes_next = next.is_some_and(|n| !n.starts_with('-') || n.parse::<f64>().is_ok());
        if m.import_ignore.iter().any(|f| f == t) {
            i += if takes_next { 2 } else { 1 };
            continue;
        }
        match flags.iter().find(|(f, _, _)| f == t) {
            Some((_, kind, takes)) => {
                // A flag that takes a value but is followed by another flag has none
                // (llama.cpp's `-fa` was once a plain switch).
                let val = if *takes && takes_next { next.cloned() } else { None };
                match kind {
                    Kind::Param(p) => {
                        let v = match (p.kind.as_str(), &val) {
                            ("bool", _) => Some(Value::Bool(true)),
                            ("choice", None) if p.choices.iter().any(|c| c == "on") => Some(Value::from("on")),
                            (_, None) => None,
                            (_, Some(s)) if unresolved_var(s) => {
                                out.unresolved.push(p.key.clone());
                                None
                            }
                            ("int", Some(s)) => s.parse::<i64>().ok().map(Value::from).or_else(|| Some(Value::String(s.clone()))),
                            ("float", Some(s)) => s.parse::<f64>().ok().map(Value::from).or_else(|| Some(Value::String(s.clone()))),
                            (_, Some(s)) => Some(Value::String(s.clone())),
                        };
                        // A parameter set by two flags (e.g. --cache-type-k and -v) counts once.
                        let first = !out.values.contains_key(&p.key);
                        if let Some(v) = v {
                            out.values.insert(p.key.clone(), v);
                        }
                        if first {
                            out.matched += 1;
                        }
                    }
                    Kind::Draft => {
                        match val {
                            Some(v) if unresolved_var(&v) => out.unresolved.push("draft_model".into()),
                            v => out.draft = v,
                        }
                        out.matched += 1;
                    }
                    Kind::Skip => {}
                }
                i += if *takes && takes_next { 2 } else { 1 };
            }
            None if t.starts_with('-') && t.len() > 1 && t.parse::<f64>().is_err() => {
                let val = if takes_next { next.cloned() } else { None };
                // A value that is still a shell variable would reach the engine literally: report it instead.
                if unresolved_var(t) || val.as_deref().is_some_and(unresolved_var) {
                    out.unresolved.push(t.clone());
                } else {
                    out.extra_args.push(t.clone());
                    out.extra_args.extend(val.clone());
                }
                i += if val.is_some() { 2 } else { 1 };
            }
            // The program, subcommands like "serve", or the model path.
            None => i += 1,
        }
    }
    out.unresolved.sort();
    out.unresolved.dedup();
    out.unresolved.retain(|k| !out.values.contains_key(k) && !(k == "draft_model" && out.draft.is_some()));
    out
}

/// Where a script came from, so `$0`, `dirname "$0"` and `. file` can be worked out.
#[derive(Debug, Clone, Default)]
pub struct ShellContext {
    /// Full path of the script, when known.
    pub script_path: Option<PathBuf>,
    /// Read files the script sources with `.` or `source` (only their `NAME=value` lines are used).
    pub read_sourced: bool,
}

/// Splits shell text into commands of words. Handles quotes, backslash line
/// continuations, comments, simple `NAME=value` variables (`$NAME`, `${NAME}`,
/// `${NAME:-default}`), `$(dirname …)` / `$(cd … && pwd)`, and sourced env files,
/// which is enough for the launch scripts people write.
pub fn split_shell(text: &str, ctx: &ShellContext) -> Vec<Vec<String>> {
    let mut vars: BTreeMap<String, String> = std::env::vars().filter(|(k, _)| k == "HOME").collect();
    if let Some(p) = &ctx.script_path {
        vars.insert("0".into(), p.display().to_string());
    }
    let mut out = Vec::new();
    run_lines(text, ctx, &mut vars, &mut out, 0);
    out
}

fn run_lines(text: &str, ctx: &ShellContext, vars: &mut BTreeMap<String, String>, out: &mut Vec<Vec<String>>, depth: usize) {
    let text = text.replace("\\\r\n", " ").replace("\\\n", " ");
    // `cd "$dir" && exec ./llama-server …` puts the engine after the first command of a
    // line. Each command is read after the ones before it, so `X=1 && cmd "$X"` works.
    for command in text.lines().flat_map(command_texts) {
        let words = split_words(command, vars);
        if words.is_empty() {
            continue;
        }
        // `. file` or `source file`: take the variables it sets.
        if (words[0] == "." || words[0] == "source") && words.len() >= 2 {
            if ctx.read_sourced && depth < 3 && !unresolved_var(&words[1]) {
                let path = Path::new(&words[1]);
                let small = std::fs::metadata(path).map(|m| m.is_file() && m.len() < 256 * 1024).unwrap_or(false);
                if path.is_absolute() && small {
                    if let Ok(t) = std::fs::read_to_string(path) {
                        let mut ignored = Vec::new();
                        run_lines(&t, ctx, vars, &mut ignored, depth + 1);
                    }
                }
            }
            continue;
        }
        // NAME=value lines (also `export NAME=value`).
        let w: Vec<&String> = words.iter().filter(|w| *w != "export" && *w != "local" && *w != "readonly").collect();
        if !w.is_empty() && w.iter().all(|x| is_assignment(x)) {
            for x in w {
                let (k, v) = x.split_once('=').unwrap();
                vars.insert(k.to_string(), v.to_string());
            }
            continue;
        }
        if depth > 0 {
            continue;
        }
        let mut words = words;
        // Drop leading `exec`, `nohup`, `env` and `NAME=value` prefixes.
        while let Some(f) = words.first() {
            if f == "exec" || f == "nohup" || f == "env" || is_assignment(f) {
                words.remove(0);
            } else {
                break;
            }
        }
        if !words.is_empty() {
            out.push(words);
        }
    }
}

fn is_assignment(w: &str) -> bool {
    match w.split_once('=') {
        Some((k, _)) => {
            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Removes `.` and `..` from a path without touching the disk.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Works out the few command substitutions launch scripts use for paths.
fn eval_subst(inner: &str, vars: &BTreeMap<String, String>) -> Option<String> {
    let mut cwd: Option<PathBuf> = None;
    let mut last = None;
    for part in inner.split("&&") {
        let w = split_words(part, vars);
        if w.iter().any(|x| unresolved_var(x)) {
            return None;
        }
        last = match w.first().map(String::as_str) {
            Some("cd") => {
                let d = Path::new(w.get(1)?);
                let d = match &cwd {
                    Some(c) if d.is_relative() => c.join(d),
                    _ => d.to_path_buf(),
                };
                if d.is_relative() {
                    return None;
                }
                cwd = Some(normalize(&d));
                None
            }
            Some("pwd") => Some(cwd.as_ref()?.display().to_string()),
            Some("dirname") => {
                let p = Path::new(w.get(1)?);
                Some(
                    p.parent()
                        .map(|x| if x.as_os_str().is_empty() { ".".into() } else { x.display().to_string() })
                        .unwrap_or_else(|| ".".into()),
                )
            }
            Some("basename") => Some(Path::new(w.get(1)?).file_name()?.to_string_lossy().to_string()),
            Some("echo") => Some(w[1..].join(" ")),
            _ => return None,
        };
    }
    last
}

/// The commands of one line, split at `;`, `&&`, `||`, `|` and `&` outside quotes and
/// `$(…)`, up to a comment.
fn command_texts(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quote, mut depth, mut word_start) = (0, None::<char>, 0usize, true);
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                chars.next();
            }
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (_, '$') if chars.peek().is_some_and(|(_, n)| *n == '(') => {
                chars.next();
                depth += 1;
            }
            (_, '(') if depth > 0 => depth += 1,
            (_, ')') if depth > 0 => depth -= 1,
            (None, '#') if depth == 0 && word_start => {
                out.push(&line[start..i]);
                return out;
            }
            (None, ';' | '&' | '|') if depth == 0 => {
                out.push(&line[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
        word_start = c.is_whitespace() || matches!(c, ';' | '&' | '|');
    }
    out.push(&line[start..]);
    out
}

fn split_words(line: &str, vars: &BTreeMap<String, String>) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '#') if !has => break,
            (None, c) if c.is_whitespace() => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, ';' | '&' | '|') => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
                // Only the first command matters here.
                break;
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                has = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => cur.push(c),
            (_, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    has = true;
                }
            }
            (_, '$') if chars.peek() == Some(&'(') => {
                has = true;
                chars.next();
                // Collect up to the matching parenthesis, minding quotes and nesting.
                let (mut inner, mut level, mut q) = (String::new(), 1, None::<char>);
                for c in chars.by_ref() {
                    match (q, c) {
                        (None, '\'' | '"') => q = Some(c),
                        (Some(x), c) if c == x => q = None,
                        (None, '(') => level += 1,
                        (None, ')') => {
                            level -= 1;
                            if level == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    inner.push(c);
                }
                match eval_subst(&inner, vars) {
                    Some(v) => cur.push_str(&v),
                    None => cur.push_str("$(…)"),
                }
            }
            (_, '$') => {
                has = true;
                let mut name = String::new();
                let mut default = None;
                if chars.peek() == Some(&'{') {
                    chars.next();
                    let mut inner = String::new();
                    for c in chars.by_ref() {
                        if c == '}' {
                            break;
                        }
                        inner.push(c);
                    }
                    match inner.split_once(":-").or_else(|| inner.split_once(":=")).or_else(|| inner.split_once('-')) {
                        Some((n, d)) => {
                            name = n.to_string();
                            let d = d.trim_matches(|c| c == '"' || c == '\'');
                            default = Some(split_words(d, vars).join(" "));
                        }
                        None => name = inner,
                    }
                } else {
                    while let Some(&c) = chars.peek() {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            name.push(c);
                            chars.next();
                            if name == "0" {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    if name.is_empty() {
                        cur.push('$');
                        continue;
                    }
                }
                match vars.get(&name).cloned().or(default) {
                    Some(v) => cur.push_str(&v),
                    None => cur.push_str(&format!("${name}")),
                }
            }
            (None, '~') if !has => {
                has = true;
                match vars.get("HOME") {
                    Some(h) => cur.push_str(h),
                    None => cur.push('~'),
                }
            }
            (_, c) => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        words.push(cur);
    }
    words
}

/// Finds the command in a script or pasted text that this engine would run,
/// and reads its parameters. Returns None when nothing matches.
pub fn import_command(m: &EngineManifest, text: &str, ctx: &ShellContext) -> Option<ParsedArgs> {
    split_shell(text, ctx).iter().map(|words| params_from_args(m, words)).filter(|p| p.matched > 0).max_by_key(|p| p.matched)
}

/// Validates a manifest file and returns a readable error, for the "add engine" flow.
pub fn validate_manifest(text: &str) -> Result<EngineManifest> {
    let m: EngineManifest = toml::from_str(text).context("manifest is not valid TOML for an engine")?;
    if m.id.is_empty() || !m.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("id must be letters, digits, '-' or '_'");
    }
    if !m.args.iter().chain(m.path_args.iter()).any(|a| a.contains("{port}")) {
        bail!("args must contain {{port}} so the app can give the engine a port");
    }
    if !m.health_path.starts_with('/') {
        bail!("health_path must start with /");
    }
    if m.http_stop.as_ref().is_some_and(|s| !s.path.starts_with('/')) {
        bail!("http_stop.path must start with /");
    }
    if let Some(releases) = &m.releases {
        releases.validate()?;
    }
    if let Some(rule) = m.reasoning.iter().find(|r| crate::reasoning::Reasoning::declared(&r.levels).is_none()) {
        bail!("reasoning levels must be known and in order from weak to strong: {}", rule.levels.join(", "));
    }
    Ok(m)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn mapped_files_include_every_split_part() {
        let dir = std::env::temp_dir().join(format!("lmm-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["big-00001-of-00002.gguf", "big-00002-of-00002.gguf", "other-00001-of-00002.gguf", "draft.gguf"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let a = |n: &str| dir.join(n).display().to_string();
        let args = vec![
            "-m".to_string(),
            a("big-00001-of-00002.gguf"),
            "-md".into(),
            a("draft.gguf"),
            "--port".into(),
            "1".into(),
            a("gone.gguf"),
        ];
        let got: Vec<String> = mapped_model_files(&args).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(got, vec!["big-00001-of-00002.gguf", "big-00002-of-00002.gguf", "draft.gguf"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn imports_a_splash_launch_script() {
        let eng = installed("splash", "--expert-memory --ple-memory --max-memory --offline --kv-format --max-concurrent-requests --default-reasoning-effort --disable-ane --idle-release --max-cache-disk --persistent-cache --mmproj");
        let script = r#"#!/bin/bash
# start the server
CONTEXT="${CONTEXT:-32768}"
RUNTIME="$HOME/rt"
exec "$RUNTIME/python/bin/python3" "$RUNTIME/install/launcher.py" serve \
    --model local/qwen --host 0.0.0.0 --port 8000 \
    --model-dir "/m/Qwen 4" --draft-model "/m/Qwen4-Dflash2" \
    --max-context "$CONTEXT" --max-concurrent-requests 1 --default-reasoning-effort high \
    --disable-ane --idle-release off --expert-memory 9216M --ple-memory 128M \
    --persistent-cache --max-cache-disk 16G --some-new-flag 3
"#;
        let p = import_command(&eng.manifest, script, &ShellContext::default()).unwrap();
        assert_eq!(p.values["max_context"], Value::from(32768));
        assert_eq!(p.values["expert_memory"], Value::from("9216M"));
        assert_eq!(p.values["ple_memory"], Value::from("128M"));
        assert_eq!(p.values["max_cache_disk"], Value::from("16G"));
        assert_eq!(p.values["idle_release"], Value::from("off"));
        assert_eq!(p.values["default_reasoning_effort"], Value::from("high"));
        assert_eq!(p.values["disable_ane"], Value::Bool(true));
        assert_eq!(p.values["persistent_cache"], Value::Bool(true));
        assert_eq!(p.draft.as_deref(), Some("/m/Qwen4-Dflash2"));
        assert_eq!(p.extra_args, vec!["--some-new-flag".to_string(), "3".to_string()]);
        assert!(!p.values.contains_key("port"));
    }

    #[test]
    fn imports_llama_flags_and_reads_back_a_launch() {
        let eng = installed("llamacpp", "--flash-attn --cache-type-k --parallel --n-gpu-layers --jinja");
        let p =
            import_command(&eng.manifest, "llama-server -m /m/g.gguf -c 16384 --port 9 -ngl 99 --jinja -np 1", &ShellContext::default())
                .unwrap();
        assert_eq!(p.values["ctx_size"], Value::from(16384));
        assert_eq!(p.values["parallel"], Value::from(1));
        // build_launch's own output reads back to the values it was given.
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), None, 1, MemInfo::total(24 * GB)).unwrap();
        let back = params_from_args(&eng.manifest, &spec.args);
        assert_eq!(back.values["ctx_size"], Value::from(8192));
        assert!(back.extra_args.is_empty(), "{:?}", back.extra_args);
    }

    #[test]
    fn import_finds_the_engine_after_other_commands_on_its_line() {
        let eng = installed("llamacpp", "--flash-attn --cache-type-k --parallel");
        let script = "#!/bin/sh\ncd \"$(dirname \"$0\")\" && exec ./llama-server -m /m/g.gguf -c 16384 --port 9 2>&1 | tee server.log\n";
        let p = import_command(&eng.manifest, script, &ShellContext::default()).unwrap();
        assert_eq!(p.values["ctx_size"], Value::from(16384));
        let p = import_command(&eng.manifest, "ulimit -n 4096; llama-server -c 8192 -np 2", &ShellContext::default()).unwrap();
        assert_eq!(p.values["parallel"], Value::from(2));
        // Variables set earlier on the same line still apply.
        let p = import_command(&eng.manifest, "CTX=4096 && llama-server -c \"$CTX\"", &ShellContext::default()).unwrap();
        assert_eq!(p.values["ctx_size"], Value::from(4096));
    }

    #[test]
    fn a_value_flag_followed_by_another_flag_takes_no_value() {
        let eng = installed("llamacpp", "--flash-attn --cache-type-k --parallel");
        // Older llama.cpp took -fa as a plain switch for "on".
        let p = import_command(&eng.manifest, "llama-server -fa -c 8192 --cache-ram -1", &ShellContext::default()).unwrap();
        assert_eq!(p.values["flash_attn"], Value::from("on"));
        assert_eq!(p.values["ctx_size"], Value::from(8192));
        assert_eq!(p.values["cache_ram"], Value::from(-1));
        let p = import_command(&eng.manifest, "llama-server -b -c 4096", &ShellContext::default()).unwrap();
        assert!(!p.values.contains_key("batch_size"));
        assert_eq!(p.values["ctx_size"], Value::from(4096));
    }

    #[test]
    fn script_paths_and_sourced_env_files_resolve() {
        let dir = std::env::temp_dir().join(format!("lmm-import-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("config/inference.env"), "CONTEXT=81920\nexport KV_TYPE=q8_0\n").unwrap();
        let script = r#"#!/bin/sh
set -eu
base="$(cd "$(dirname "$0")/.." && pwd)"
. "$base/config/inference.env"
exec "$base/runtime/python3" launcher.py serve --model local/qwen --port 8000 \
  --draft-model "$base/models/Qwen4-Dflash2" --max-context "$CONTEXT" --served-model-name qwen --announce-served-name \
  --expert-memory 9216M
"#;
        let eng = installed("splash", "--expert-memory");
        let ctx = ShellContext { script_path: Some(dir.join("bin/start")), read_sourced: true };
        let p = import_command(&eng.manifest, script, &ctx).unwrap();
        assert_eq!(p.values["max_context"], Value::from(81920));
        assert_eq!(p.draft.as_deref().map(Path::new), Some(dir.join("models/Qwen4-Dflash2").as_path()));
        assert!(p.extra_args.is_empty(), "{:?}", p.extra_args);
        assert!(p.unresolved.is_empty());
        // Without the script's location the variables stay unknown and are reported, not filled in.
        let p = import_command(&eng.manifest, script, &ShellContext::default()).unwrap();
        assert!(!p.values.contains_key("max_context"));
        assert_eq!(p.unresolved, vec!["draft_model".to_string(), "max_context".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn long_llama_flag_names_are_recognised() {
        let eng = installed("llamacpp", "--flash-attn --cache-type-k --parallel --n-gpu-layers");
        let cmd = "llama-server --model /m/g.gguf --host 0.0.0.0 --port 8080 --ctx-size 32768 --gpu-layers 99 --flash-attn on \
                   --batch-size 2048 --ubatch-size 512 --threads 8 --parallel 1 --cache-type-k q8_0 --cache-type-v q8_0 \
                   --ctx-checkpoints 2 --cache-ram 0 --jinja";
        let p = import_command(&eng.manifest, cmd, &ShellContext::default()).unwrap();
        assert_eq!(p.values["ctx_size"], Value::from(32768));
        assert_eq!(p.values["gpu_layers"], Value::from("99"));
        assert_eq!(p.values["parallel"], Value::from(1));
        assert_eq!(p.values["batch_size"], Value::from(2048));
        assert_eq!(p.values["threads"], Value::from(8));
        assert_eq!(p.values["cache_type"], Value::from("q8_0"));
        assert_eq!(p.values["ctx_checkpoints"], Value::from(2));
        assert_eq!(p.values["cache_ram"], Value::from(0));
        assert_eq!(p.extra_args, vec!["--jinja".to_string()]);
        // --cache-type-k and --cache-type-v set one parameter, counted once.
        assert_eq!(p.matched, 10);
        let p = import_command(
            &eng.manifest,
            "llama-server -c 4096 --gpu-layers all --sleep-idle-seconds \"$IDLE\" --jinja",
            &ShellContext::default(),
        )
        .unwrap();
        assert_eq!(p.values["gpu_layers"], Value::from("all"));
        assert_eq!(p.extra_args, vec!["--jinja".to_string()]);
        assert_eq!(p.unresolved, vec!["--sleep-idle-seconds".to_string()]);
    }

    pub(crate) fn installed(id: &str, help: &str) -> InstalledEngine {
        let text = BUILTIN.iter().find(|(n, _)| n.starts_with(id)).unwrap().1;
        InstalledEngine {
            manifest: toml::from_str(text).unwrap(),
            path: "/bin/x".into(),
            prefix_args: vec![],
            runtime_dir: None,
            model_dirs: vec![],
            version: None,
            manifest_source: "builtin".into(),
            help_text: help.into(),
        }
    }

    pub(crate) fn entry() -> CatalogEntry {
        CatalogEntry {
            id: "gemma-4-26b".into(),
            display_name: "Gemma 4".into(),
            format: ModelFormat::Gguf,
            path: Some("/m/gemma.gguf".into()),
            shard_count: 1,
            size_bytes: 1,
            source: "folder".into(),
            repo: None,
            model_ref: None,
            gguf: None,
            quant: None,
            is_draft: false,
            mmproj: None,
            draft_candidates: vec![],
            engines: vec!["llamacpp".into(), "splash".into()],
            preferred_engine: None,
        }
    }

    #[test]
    fn builtin_manifests_parse_and_validate() {
        for (name, text) in BUILTIN {
            validate_manifest(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let known: BTreeMap<String, Vec<ReasoningRule>> = toml::from_str(KNOWN_REASONING).unwrap();
        for rule in known.values().flatten() {
            assert!(crate::reasoning::Reasoning::declared(&rule.levels).is_some(), "{rule:?}");
        }
        let example = include_str!("../../../engines/examples/mlx-lm.toml.example");
        validate_manifest(example).unwrap();
    }

    #[test]
    fn an_engine_description_names_the_levels_its_engine_takes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("engines")).unwrap();
        let text = "id = \"mine\"\nname = \"Mine\"\nexecutable = \"muse-inference\"\nformats = [\"remote\"]\nhealth_path = \"/health\"\nargs = [\"{port}\"]\n";
        let levels = |text: &str, name: &str| {
            std::fs::write(dir.path().join("engines/mine.toml"), text).unwrap();
            let (m, _) = load_manifests(dir.path()).into_iter().find(|(m, _)| m.id == "mine").unwrap();
            let mut e = entry();
            (e.id, e.display_name, e.gguf) = (name.to_lowercase(), name.into(), None);
            m.efforts(&e).join(" ")
        };
        // Known for this executable, whatever the description is called.
        assert_eq!(levels(text, "Muse-Glimmer-1.5-30B"), "low medium high xhigh");
        assert_eq!(levels(text, "muse-glimmer-30b"), "low medium high");
        assert_eq!(levels(text, "something-else"), "");
        assert_eq!(levels(&text.replace("muse-inference", "other"), "muse-glimmer-1.5-30b"), "");
        // The description's own rows come first.
        let own = format!("{text}[[reasoning]]\nlevels = [\"off\", \"high\"]\n");
        assert_eq!(levels(&own, "muse-glimmer-1.5-30b"), "off high");
        assert!(validate_manifest(&own).is_ok());
        assert!(validate_manifest(&own.replace("\"off\", \"high\"", "\"high\", \"low\"")).is_err());
        assert!(validate_manifest(&own.replace("\"off\"", "\"turbo\"")).is_err());
    }

    #[test]
    fn releases_are_optional_and_checked_when_saved() {
        for (name, text) in BUILTIN {
            assert!(validate_manifest(text).unwrap().releases.is_some(), "{name}");
        }
        let text = include_str!("../../../engines/examples/mlx-lm.toml.example");
        assert_eq!(validate_manifest(text).unwrap().releases, None);
        let with = |table: &str| validate_manifest(&format!("{text}\n[releases]\n{table}"));
        // Fields of a newer version are ignored.
        assert!(with("github = \"ml-explore/mlx-lm\"\nfuture = 1").is_ok());
        assert!(with("github = \"https://example.com/a/b\"").is_err());
        assert!(with("github = \"a/b\"\nbuild_tag = \"b/\"").is_err());
    }

    #[test]
    fn llama_command_line() {
        let eng = installed("llamacpp", "--spec-draft-model --spec-draft-n-max --metrics");
        let mut p = LoadParams::default();
        p.values.insert("ctx_size".into(), 32768.into());
        p.values.insert("gpu_layers".into(), 99.into());
        p.values.insert("flash_attn".into(), "on".into());
        p.values.insert("draft_max".into(), 8.into());
        let spec = build_launch(&eng, &entry(), &p, Some("/m/d.gguf"), 18100, MemInfo::default()).unwrap();
        let cl = spec.command_line();
        assert!(cl.contains("-m /m/gemma.gguf --host 127.0.0.1 --port 18100 --alias gemma-4-26b"), "{cl}");
        assert!(cl.contains("--spec-draft-model /m/d.gguf"), "{cl}");
        assert!(cl.contains("-c 32768 -ngl 99 -fa on"), "{cl}");
        assert!(cl.contains("--spec-draft-n-max 8"), "{cl}");
        assert!(cl.ends_with("--metrics"), "{cl}");
    }

    #[test]
    fn llama_draft_fallback_for_old_builds() {
        let eng = installed("llamacpp", "-md, --model-draft");
        let mut p = LoadParams::default();
        p.values.insert("draft_max".into(), 8.into());
        let spec = build_launch(&eng, &entry(), &p, Some("/m/d.gguf"), 1, MemInfo::default()).unwrap();
        assert!(spec.args.windows(2).any(|w| w == ["-md", "/m/d.gguf"]));
        assert!(!spec.args.iter().any(|a| a.contains("spec-draft-n-max")));
    }

    const GB: u64 = 1 << 30;

    #[test]
    fn splash_remote_and_local() {
        let eng = installed("splash", "");
        let mut e = entry();
        e.format = ModelFormat::Remote;
        e.path = None;
        e.model_ref = Some("unsloth/Qwen4-GGUF:UD-Q4_K_M".into());
        // 64 GB machine: memory flags are left to splash.
        let spec = build_launch(&eng, &e, &LoadParams::default(), None, 18101, MemInfo::total(64 * GB)).unwrap();
        assert_eq!(
            spec.args,
            vec![
                "serve",
                "--model",
                "unsloth/Qwen4-GGUF:UD-Q4_K_M",
                "--host",
                "127.0.0.1",
                "--port",
                "18101",
                "--max-memory",
                "65536M",
                "--idle-release",
                "off"
            ]
        );
        // Remote draft reference: not local, so no --offline.
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), Some("owner/draft"), 18102, MemInfo::total(64 * GB)).unwrap();
        assert_eq!(
            spec.args,
            vec![
                "serve",
                "--model",
                "local/gemma-4-26b",
                "--host",
                "127.0.0.1",
                "--port",
                "18102",
                "--model-dir",
                "/m/gemma.gguf",
                "--draft-model",
                "owner/draft",
                "--max-memory",
                "65536M",
                "--idle-release",
                "off"
            ]
        );
    }

    #[test]
    fn splash_on_24gb_with_local_dflash_folder() {
        // Same shape as the working command on a 24 GB Mac: split GGUF folder,
        // DFlash2 draft folder, --offline, expert 9216M and PLE 128M.
        let models = tempfile::tempdir().unwrap();
        let w = models.path().join("qwen4");
        std::fs::create_dir_all(&w).unwrap();
        std::fs::write(w.join("Qwen4-UD-Q4_K_M-00001-of-00002.gguf"), b"x").unwrap();
        std::fs::write(w.join("mmproj-BF16.gguf"), b"x").unwrap();
        let draft = models.path().join("Qwen4-35B-A3B-Dflash2");
        std::fs::create_dir_all(&draft).unwrap();

        let mut eng = installed("splash", "");
        eng.path = "/rt/python/bin/python3".into();
        eng.prefix_args = vec!["/rt/install/launcher.py".into()];
        let mut e = entry();
        e.id = "qwen4".into();
        e.path = Some(w.join("Qwen4-UD-Q4_K_M-00001-of-00002.gguf"));
        e.shard_count = 2;
        e.mmproj = Some(w.join("mmproj-BF16.gguf"));
        let mut p = LoadParams::default();
        p.values.insert("max_context".into(), 8192.into());
        p.values.insert("mmproj".into(), "auto".into());
        p.values.insert("offline".into(), true.into());
        let d = draft.display().to_string();
        // Nothing else loaded: the whole budget (85% of 24 GB) is free.
        let mem = MemInfo { total_bytes: 24 * GB, free_budget_bytes: 24 * GB * 85 / 100, ..Default::default() };
        let spec = build_launch(&eng, &e, &p, Some(&d), 18185, mem).unwrap();
        let wd = w.display().to_string();
        let mm = w.join("mmproj-BF16.gguf").display().to_string();
        let expected: Vec<String> = [
            "/rt/install/launcher.py",
            "serve",
            "--model",
            "local/qwen4",
            "--host",
            "127.0.0.1",
            "--port",
            "18185",
            "--model-dir",
            &wd,
            "--draft-model",
            &d,
            "--offline",
            "--max-context",
            "8192",
            "--expert-memory",
            "9216M",
            "--ple-memory",
            "128M",
            "--max-memory",
            "20736M",
            "--idle-release",
            "off",
            "--mmproj",
            &mm,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(spec.args, expected);
        assert_eq!(spec.program, PathBuf::from("/rt/python/bin/python3"));
        assert_eq!(spec.health_path, "/ready");
        assert_eq!(spec.context, Some(8192));
        assert_eq!(spec.memory_limit, Some(20736 << 20));
    }

    #[test]
    fn splash_shrinks_to_fit_beside_another_model() {
        let eng = installed("splash", "");
        // 5 GiB of budget left after another model.
        let mem = MemInfo { total_bytes: 24 * GB, free_budget_bytes: 5 * GB, ..Default::default() };
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), None, 1, mem).unwrap();
        assert!(spec.args.windows(2).any(|w| w == ["--max-memory", "5120M"]), "{:?}", spec.args);
        assert!(spec.args.windows(2).any(|w| w == ["--expert-memory", "2560M"]), "{:?}", spec.args);
        assert_eq!(spec.memory_limit, Some(5 * GB));
        // A value set by hand wins.
        let mut p = LoadParams::default();
        p.values.insert("max_memory".into(), "4G".into());
        let spec = build_launch(&eng, &entry(), &p, None, 1, mem).unwrap();
        assert_eq!(spec.memory_limit, Some(4 * GB));
        assert!(spec.args.windows(2).any(|w| w == ["--expert-memory", "2053M"]));
        p.values.insert("expert_memory".into(), "5G".into());
        assert!(build_launch(&eng, &entry(), &p, None, 1, mem).is_err());
        p.values.insert("max_memory".into(), "bogus".into());
        assert!(build_launch(&eng, &entry(), &p, None, 1, mem).is_err());
    }

    #[test]
    fn help_flags_match_whole_options_only() {
        let eng = installed("splash", "usage: [--offline-cache] --max-memory=SIZE, --kv-format TYPE");
        assert!(!eng.supports("--offline"));
        assert!(eng.supports("--max-memory"));
        assert!(eng.supports("--kv-format"));
    }

    #[test]
    fn llama_defaults_context_and_one_slot() {
        let eng = installed("llamacpp", "--parallel --metrics");
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), None, 1, MemInfo::total(24 * GB)).unwrap();
        let cl = spec.command_line();
        assert!(cl.contains("-c 8192 -np 1"), "{cl}");
        assert_eq!(spec.context, Some(8192));
        assert!(spec.fatal_logs.iter().any(|f| f.contains("OutOfMemory")));
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), None, 1, MemInfo::total(64 * GB)).unwrap();
        assert!(spec.command_line().contains("-c 32768"));
    }

    #[test]
    fn gemma_defaults_match_the_memory_plan_and_respect_overrides() {
        let mut eng = installed("llamacpp", "--parallel --ctx-checkpoints --cache-ram");
        let mut e = entry();
        e.gguf = Some(crate::detect::gguf::GgufInfo {
            architecture: Some("gemma4".into()),
            context_length: Some(131072),
            block_count: Some(1),
            head_count_kv: Some(1),
            key_length: Some(256),
            ..Default::default()
        });
        let mut p = LoadParams::default();
        let launch =
            |eng: &InstalledEngine, e: &CatalogEntry, p: &LoadParams| build_launch(eng, e, p, None, 1, MemInfo::total(24 * GB)).unwrap();
        let local = launch(&eng, &e, &p);
        assert_eq!(local.args.contains(&"--ctx-checkpoints".into()), cfg!(all(target_os = "macos", target_arch = "aarch64")));

        // Exercise the Apple silicon preset on the other CI platforms too.
        let defaults = eng.manifest.model_defaults.get_mut("gemma4").unwrap();
        defaults.arch = None;
        defaults.os = None;
        let spec = launch(&eng, &e, &p);
        let parsed = params_from_args(&eng.manifest, &spec.args);
        assert_eq!(parsed.values["ctx_checkpoints"], 1);
        assert_eq!(parsed.values["cache_ram"], 0);
        assert_eq!(parsed.values["batch_size"], 1120);
        assert_eq!(parsed.values["ubatch_size"], 1120);
        assert_eq!(parsed.values["flash_attn"], "on");
        assert_eq!(parsed.values["cache_type"], "q8_0");
        assert_eq!(spec.kv_bytes, Some(51200 * 2 * 256 * 17 / 16));
        assert_eq!(crate::Manager::estimate_memory(&e, &p, 0, &spec), spec.uncapped_bytes);

        p.values.insert("flash_attn".into(), "off".into());
        p.values.insert("ubatch_size".into(), 512.into());
        p.extra_args = vec!["--ctx-checkpoints".into(), "3".into()];
        let custom = launch(&eng, &e, &p);
        assert_eq!(custom.args.iter().filter(|a| *a == "--ctx-checkpoints").count(), 1);
        assert!(custom.command_line().contains("-ub 512"));
        assert!(!custom.command_line().contains("--cache-type-v"));
        assert_eq!(custom.kv_bytes, Some(51200 * 2 * 256 * 2));
        e.gguf.as_mut().unwrap().architecture = Some("qwen4".into());
        let other = launch(&eng, &e, &LoadParams::default());
        assert!(!other.command_line().contains("--cache-type-k"));
        assert!(!other.command_line().contains("--ctx-checkpoints"));
    }

    #[test]
    fn mixed_attention_and_projector_match_launch() {
        let eng = installed("llamacpp", "--no-mmproj-offload --parallel");
        let mut e = entry();
        e.size_bytes = 15 * GB;
        e.gguf = Some(crate::detect::gguf::GgufInfo {
            block_count: Some(30),
            head_count_kv_total: Some(210),
            swa_kv_heads: Some(200),
            key_length: Some(512),
            value_length: Some(512),
            key_length_swa: Some(256),
            value_length_swa: Some(256),
            sliding_window: Some(1024),
            swa_layer_count: Some(25),
            ..Default::default()
        });
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(4096).unwrap();
        e.mmproj = Some(file.path().into());
        let mut p = LoadParams::default();
        p.values.insert("ctx_size".into(), 81920.into());
        p.values.insert("ubatch_size".into(), 1152.into());
        p.values.insert("cache_type".into(), "q8_0".into());
        let launch = |params: &LoadParams| build_launch(&eng, &e, params, None, 1, MemInfo::total(24 * GB)).unwrap();
        let text = launch(&p);
        // Measured llama.cpp buffers: 850 MiB global plus 239.0625 MiB sliding.
        const MIB: u64 = 1 << 20;
        assert_eq!(text.kv_bytes, Some(850 * MIB + 239 * MIB + MIB / 16));
        assert_eq!(text.projector_bytes, 0);
        assert!(!text.command_line().contains("--mmproj"));
        p.values.insert("mmproj".into(), "auto".into());
        let vision = launch(&p);
        assert_eq!(vision.projector_bytes, 4096);
        assert_eq!(crate::Manager::estimate_memory(&e, &p, 0, &vision), vision.uncapped_bytes);
        assert!(vision.uncapped_bytes > text.uncapped_bytes);
        assert!(!vision.command_line().contains("--no-mmproj-offload"));
        p.values.insert("mmproj_cpu".into(), true.into());
        let cpu = launch(&p);
        assert!(cpu.command_line().contains("--no-mmproj-offload"));
        assert_eq!(cpu.context, Some(81920));
        assert_eq!(cpu.uncapped_bytes, vision.uncapped_bytes);
        p.values.insert("ubatch_size".into(), 256.into());
        // A smaller batch needs 1,280 positions for 200 local heads, q8_0 K and V.
        let local_bytes = 1280 * 200 * (256 + 256) * 17 / 16;
        assert_eq!(launch(&p).kv_bytes, Some(850 * MIB + local_bytes));
    }

    #[test]
    fn auto_context_takes_the_largest_that_fits() {
        let eng = installed("llamacpp", "--parallel --metrics");
        let mut e = entry();
        e.size_bytes = 15_000_000_000;
        e.gguf = Some(crate::detect::gguf::GgufInfo {
            architecture: Some("gemma4".into()),
            context_length: Some(131072),
            block_count: Some(30),
            embedding_length: Some(2816),
            head_count: Some(16),
            head_count_kv: Some(8),
            key_length: Some(256),
            value_length: Some(256),
            sliding_window: Some(1024),
            swa_pattern: Some(6),
            ..Default::default()
        });
        let mut p = LoadParams::default();
        p.values.insert("cache_type".into(), "q8_0".into());
        let roomy = MemInfo { total_bytes: 24 * GB, free_budget_bytes: 24 * GB * 85 / 100, ..Default::default() };
        let spec = build_launch(&eng, &e, &p, None, 1, roomy).unwrap();
        assert_eq!((spec.context, spec.context_source), (Some(51200), "fit"));
        let splash = installed("splash", "--max-context");
        assert_eq!(build_launch(&splash, &e, &p, None, 1, roomy).unwrap().context, Some(51200));
        e.gguf.as_mut().unwrap().architecture = Some("qwen4".into());
        let spec = build_launch(&eng, &e, &p, None, 1, roomy).unwrap();
        assert_eq!((spec.context, spec.context_source), (Some(131072), "fit"));
        let tight = MemInfo { total_bytes: 24 * GB, free_budget_bytes: 18 * GB, ..Default::default() };
        let spec = build_launch(&eng, &e, &p, None, 1, tight).unwrap();
        assert_eq!(spec.context, Some(65536));
        // Nothing fits: the smallest step, and the load check reports the memory.
        let spec =
            build_launch(&eng, &e, &p, None, 1, MemInfo { total_bytes: 24 * GB, free_budget_bytes: 4 * GB, ..Default::default() }).unwrap();
        assert_eq!(spec.context, Some(8192));
        // A value the user set wins over the architecture-specific default.
        e.gguf.as_mut().unwrap().architecture = Some("gemma4".into());
        p.values.insert("ctx_size".into(), 81920.into());
        let spec = build_launch(&eng, &e, &p, None, 1, roomy).unwrap();
        assert_eq!((spec.context, spec.context_source), (Some(81920), "set"));
        // Without the model's layout the fixed rule applies.
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), None, 1, roomy).unwrap();
        assert_eq!((spec.context, spec.context_source), (Some(8192), "auto"));
    }

    #[test]
    fn vram_budget_caps_auto_context_and_suggests_smaller_context() {
        let eng = installed("llamacpp", "--parallel --metrics");
        let mut e = entry();
        e.size_bytes = 15 * GB;
        e.gguf = Some(crate::detect::gguf::GgufInfo {
            architecture: Some("qwen4".into()),
            context_length: Some(262144),
            block_count: Some(30),
            embedding_length: Some(2816),
            head_count: Some(16),
            head_count_kv: Some(8),
            key_length: Some(256),
            value_length: Some(256),
            ..Default::default()
        });
        let p = LoadParams::default();
        // Plenty of system RAM (64 GiB) but a 20 GiB dedicated VRAM budget caps auto-context.
        let ram_only = MemInfo { total_bytes: 64 * GB, free_budget_bytes: 50 * GB, ..Default::default() };
        let with_vram = MemInfo { vram_budget_bytes: Some(20 * GB), ..ram_only };
        let uncapped = build_launch(&eng, &e, &p, None, 1, ram_only).unwrap();
        let capped = build_launch(&eng, &e, &p, None, 1, with_vram).unwrap();
        assert!(uncapped.context.unwrap() > capped.context.unwrap(), "{:?} vs {:?}", uncapped.context, capped.context);
        assert!(capped.uncapped_bytes <= 20 * GB, "expected {} <= 20 GiB", capped.uncapped_bytes);

        // Explicit partial offload leaves VRAM auto-capping off so CPU/RAM layers can be used.
        let mut partial = LoadParams::default();
        partial.values.insert("gpu_layers".into(), 10.into());
        let partial_spec = build_launch(&eng, &e, &partial, None, 1, with_vram).unwrap();
        assert_eq!(partial_spec.context, uncapped.context);
        // The same choice as an extra argument, or experts kept on the CPU.
        let extra = LoadParams { extra_args: vec!["-ngl".into(), "10".into()], ..Default::default() };
        assert_eq!(build_launch(&eng, &e, &extra, None, 1, with_vram).unwrap().context, uncapped.context);
        let mut experts = LoadParams::default();
        experts.values.insert("n_cpu_moe".into(), 12.into());
        assert_eq!(build_launch(&eng, &e, &experts, None, 1, with_vram).unwrap().context, uncapped.context);
        // All layers on the GPU is not a partial offload.
        let all = LoadParams { extra_args: vec!["-ngl".into(), "99".into()], ..Default::default() };
        assert_eq!(build_launch(&eng, &e, &all, None, 1, with_vram).unwrap().context, capped.context);

        // fit_context_for_vram finds a smaller step that fits when the chosen context overflows VRAM.
        let steps: Vec<Value> = [8192, 16384, 32768, 65536, 131072, 262144].into_iter().map(Value::from).collect();
        let suggested = fit_context_for_vram(&e, &p, &steps, e.size_bytes, 20 * GB, 262144);
        assert_eq!(suggested, capped.context);
        // If weights themselves do not fit in VRAM, no context shrink can fix it.
        assert_eq!(fit_context_for_vram(&e, &p, &steps, e.size_bytes, 10 * GB, 262144), None);

        // q8_kv_fits_vram returns true when switching from f16 to q8_0 brings the context under VRAM budget.
        let kv_f16 = kv_cache_bytes(&e, &p, 262144).unwrap();
        let mut p_q8 = p.clone();
        p_q8.values.insert("cache_type".into(), Value::String("q8_0".into()));
        let kv_q8 = kv_cache_bytes(&e, &p_q8, 262144).unwrap();
        let mid_budget = (estimate_bytes(e.size_bytes, kv_q8) + estimate_bytes(e.size_bytes, kv_f16)) / 2;
        assert!(q8_kv_fits_vram(&e, &p, e.size_bytes, mid_budget, 262144));
        assert!(!q8_kv_fits_vram(&e, &p_q8, e.size_bytes, mid_budget, 262144));
    }

    #[test]
    fn auto_draft_picks_splash_for_dflash_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Qwen4-Dflash2");
        std::fs::create_dir_all(&folder).unwrap();
        let llama = installed("llamacpp", "");
        let splash = installed("splash", "");
        let cands = vec![("qwen4-dflash2".to_string(), folder.clone())];
        assert_eq!(auto_draft(&splash, &cands), Some(folder.clone()));
        assert_eq!(auto_draft(&llama, &cands), None);
        let all = vec![llama.clone(), splash.clone()];
        let ids = vec!["llamacpp".to_string(), "splash".to_string()];
        assert_eq!(rank_engines(&ids, &all, &cands), vec!["splash", "llamacpp"]);
        // Without a draft the higher priority engine stays first.
        assert_eq!(rank_engines(&ids, &all, &[]), vec!["llamacpp", "splash"]);
        let mut e = entry();
        e.engines = rank_engines(&ids, &all, &cands);
        assert_eq!(choose_engine(&e, &LoadParams::default(), &all).unwrap().id(), "splash");
    }

    #[test]
    fn sizes_and_versions() {
        assert_eq!(parse_size("9216M"), Some(9216 << 20));
        assert_eq!(parse_size("18G"), Some(18 << 30));
        assert_eq!(parse_size("512MiB"), Some(512 << 20));
        assert_eq!(version_line("Splash 1.7.7\n"), Some("Splash 1.7.7".into()));
        assert_eq!(version_line("ggml_metal_init: x\nversion: 13005 (0a069810e)\n"), Some("version: 13005 (0a069810e)".into()));
    }

    #[test]
    fn splash_memory_flags_can_be_set_or_turned_off() {
        let eng = installed("splash", "");
        let mut p = LoadParams::default();
        p.values.insert("expert_memory".into(), "12G".into());
        p.values.insert("ple_memory".into(), Value::String(String::new()));
        let spec = build_launch(&eng, &entry(), &p, None, 1, MemInfo::total(24 * GB)).unwrap();
        assert!(spec.args.windows(2).any(|w| w == ["--expert-memory", "12G"]), "{:?}", spec.args);
        assert!(!spec.args.iter().any(|a| a == "--ple-memory"), "{:?}", spec.args);
        // 16 GB machine: 37.5% is 6144M.
        let spec = build_launch(&eng, &entry(), &LoadParams::default(), None, 1, MemInfo::total(16 * GB)).unwrap();
        assert!(spec.args.windows(2).any(|w| w == ["--expert-memory", "6144M"]), "{:?}", spec.args);
    }

    #[test]
    fn llama_rejects_folder_draft_and_resolves_gguf_folder() {
        let dir = tempfile::tempdir().unwrap();
        let wrap = dir.path().join("gemma-4-26B-Q4_K_S.gguf");
        std::fs::create_dir_all(&wrap).unwrap();
        std::fs::write(wrap.join("gemma-4-26B-Q4_K_S.gguf"), b"x").unwrap();
        std::fs::write(wrap.join("gemma-4-26B-mmproj-BF16.gguf"), b"x").unwrap();
        let eng = installed("llamacpp", "");
        let mut e = entry();
        e.path = Some(wrap.clone());
        let spec = build_launch(&eng, &e, &LoadParams::default(), None, 18100, MemInfo::default()).unwrap();
        let inner = wrap.join("gemma-4-26B-Q4_K_S.gguf").display().to_string();
        assert_eq!(spec.args[..2], ["-m".to_string(), inner]);

        let err = build_launch(&eng, &entry(), &LoadParams::default(), Some(&dir.path().display().to_string()), 1, MemInfo::default());
        assert!(err.is_err());
    }

    #[test]
    fn finds_newest_bundled_runtime() {
        let base = tempfile::tempdir().unwrap();
        for v in ["llama-b12774", "llama-b13005"] {
            let d = base.path().join("Some App/runtime/llama").join(v);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(exe_name("llama-server")), b"x").unwrap();
        }
        let sp = base.path().join("Some App/runtime/splash/splash-1.7.7-arm64-macos26");
        std::fs::create_dir_all(sp.join("python/bin")).unwrap();
        std::fs::create_dir_all(sp.join("install")).unwrap();
        std::fs::write(sp.join(exe_name("python/bin/python3")), b"x").unwrap();
        std::fs::write(sp.join("install/launcher.py"), b"x").unwrap();

        let mut m: EngineManifest = toml::from_str(BUILTIN[0].1).unwrap();
        m.executable = "no-such-binary-for-test".into();
        m.runtimes[0].glob = format!("{}/*/runtime/llama/llama-*", base.path().display());
        let loc = locate_engine(&m, None).expect("llama runtime");
        assert!(loc.program.starts_with(base.path().join("Some App/runtime/llama/llama-b13005")), "{loc:?}");

        let mut s: EngineManifest = toml::from_str(BUILTIN[1].1).unwrap();
        s.executable = "no-such-binary-for-test".into();
        s.runtimes[0].glob = format!("{}/*/runtime/splash/splash-*", base.path().display());
        let loc = locate_engine(&s, None).expect("splash runtime");
        assert_eq!(loc.program, sp.join(exe_name("python/bin/python3")));
        assert_eq!(loc.prefix_args.len(), 1);
        assert_eq!(Path::new(&loc.prefix_args[0]), sp.join("install/launcher.py"));
        let parent = std::fs::canonicalize(base.path().join("Some App/runtime/splash")).unwrap();
        assert_eq!(loc.model_dirs, vec![parent]);
        // A newer one in a place listed later is taken all the same.
        let newer = base.path().join("Other App/own/splash-1.10.0-arm64-macos26");
        for file in ["python/bin/python3", "install/launcher.py"] {
            std::fs::create_dir_all(newer.join(file).parent().unwrap()).unwrap();
            std::fs::write(newer.join(exe_name(file)), b"x").unwrap();
        }
        std::fs::write(newer.join("install/launcher.py"), b"x").unwrap();
        s.runtimes[2].glob = format!("{}/*/own/splash-*", base.path().display());
        assert_eq!(locate_engine(&s, None).and_then(|l| l.runtime_dir), Some(newer));
        // Pointing config.toml at the runtime folder works too.
        assert_eq!(locate_engine(&s, Some(&sp)).map(|l| l.program), Some(sp.join(exe_name("python/bin/python3"))));
    }

    #[test]
    fn wildcard_matching() {
        assert!(wildcard("splash-*", "splash-1.7.7-arm64-macos26"));
        assert!(wildcard("*", "Gemma App"));
        assert!(wildcard("llama-*-x", "llama-b1-x"));
        assert!(!wildcard("llama-*", "splash-1"));
    }

    #[test]
    fn validation_rejects_missing_port() {
        let bad = r#"id="x"
name="x"
executable="x"
formats=["gguf"]
health_path="/health"
args=["-m","{model_path}"]"#;
        assert!(validate_manifest(bad).is_err());
    }

    #[test]
    fn the_exit_request_is_only_for_systems_without_ctrl_c() {
        let text = r#"id="x"
name="x"
executable="x"
formats=["gguf"]
health_path="/health"
args=["--port","{port}"]
[http_stop]
path="/exit"
args=["--allow-exit"]
requires="--allow-exit""#;
        let manifest = validate_manifest(text).unwrap();
        // The flag is the app's own, so a running engine's command doesn't list it as an extra argument.
        let words: Vec<String> = ["x", "--port", "1", "--allow-exit", "--other"].iter().map(|s| s.to_string()).collect();
        assert_eq!(params_from_args(&manifest, &words).extra_args, vec!["--other"]);
        let mut engine = InstalledEngine {
            manifest,
            path: "/x".into(),
            prefix_args: vec![],
            runtime_dir: None,
            model_dirs: vec![],
            version: None,
            manifest_source: "test".into(),
            help_text: "--port --allow-exit".into(),
        };
        assert!(engine.http_stop(true).is_none());
        assert_eq!(engine.http_stop(false).unwrap().path, "/exit");
        engine.help_text = "--port".into();
        assert!(engine.http_stop(false).is_none(), "this version doesn't have the flag");
        assert!(validate_manifest(&text.replace("\"/exit\"", "\"exit\"")).is_err());
    }
}
