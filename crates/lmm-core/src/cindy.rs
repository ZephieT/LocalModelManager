//! Local Cindy desktop client synchronization via its SQLite `custom_providers` table.
//! Never create a Cindy database, touch other providers, read chats, or write secrets.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rusqlite::{params, types::Value as Sql, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    clients::{Action, ClientModel, Link},
    config::AppConfig,
    reasoning::Reasoning,
};

const PROVIDER_ID: &str = "lmm";
const PROVIDER_NAME: &str = "Local Model Manager";
const USER_DATA_DIRS: [&str; 3] = ["Cindy", "CindyGlobal", "CindyDev"];

const PI_EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const CODEX_EFFORTS: [&str; 7] = ["low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

#[derive(Default)]
struct Discovery {
    installed: bool,
    paths: Vec<PathBuf>,
}

impl Discovery {
    fn scan_user_data(&mut self, base: &Path) {
        for name in USER_DATA_DIRS {
            let root = base.join(name);
            if !root.is_dir() {
                continue;
            }
            self.installed = true;
            self.scan_profile_dir(&root);
        }
    }

    fn scan_profile_dir(&mut self, root: &Path) {
        let Ok(entries) = root.read_dir() else { return };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_file() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !is_profile_db_name(name) {
                continue;
            }
            let path = entry.path();
            if may_be_cindy(&path) {
                self.paths.push(path);
            }
        }
    }
}

/// Only a database that was read and turned out to be something else is left out. One that is
/// locked or unreadable right now still counts: without it, another account's database would
/// look like the only one, and a sync that only has to wait would report a missing database.
fn may_be_cindy(path: &Path) -> bool {
    match open_database(path, false).and_then(|db| Ok(supported_schema(&db)?)) {
        Ok(supported) => supported,
        Err(e) => e.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()) != Some(rusqlite::ErrorCode::NotADatabase),
    }
}

fn is_profile_db_name(name: &str) -> bool {
    name.starts_with("cindy-") && name.ends_with(".db") && !name.ends_with(".lock.db")
}

fn is_local_guest_db(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("cindy-local-"))
}

/// When the database was last written. A running Cindy writes to the `-wal` file beside it,
/// and the database itself can stay unchanged for days.
fn modified_ms(path: &Path) -> Option<u64> {
    let time = |path: &Path| {
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        Some(modified.duration_since(UNIX_EPOCH).ok()?.as_millis().min(u64::MAX as u128) as u64)
    };
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    time(path).max(time(Path::new(&wal)))
}

fn candidate_info(path: &Path) -> Value {
    json!({
        "path": path,
        "kind": if is_local_guest_db(path) { "local" } else { "account" },
        "modified_ms": modified_ms(path),
    })
}

fn sort_candidates(paths: &mut Vec<PathBuf>) {
    paths.sort();
    paths.dedup();
    // Show signed-in account databases before the offline guest database, most recently used first.
    paths.sort_by(|a, b| {
        is_local_guest_db(a).cmp(&is_local_guest_db(b)).then_with(|| modified_ms(b).cmp(&modified_ms(a))).then_with(|| a.cmp(b))
    });
}

fn databases(cfg: &AppConfig) -> Discovery {
    if let Some(path) = &cfg.cindy_db {
        return Discovery { installed: true, paths: vec![path.clone()] };
    }
    let mut found = Discovery::default();
    let mut roots = BTreeSet::new();
    if let Some(dir) = dirs::config_dir() {
        roots.insert(dir);
    }
    if let Some(dir) = dirs::data_dir() {
        roots.insert(dir);
    }
    for root in roots {
        found.scan_user_data(&root);
    }
    #[cfg(windows)]
    if let Some(local) = dirs::data_local_dir() {
        for base in [Some(local.join("Programs")), std::env::var_os("ProgramFiles").map(PathBuf::from)].into_iter().flatten() {
            for (folder, exe) in [("Cindy", "Cindy.exe"), ("CindyGlobal", "Cindy.exe"), ("CindyDev", "CindyDev.exe")] {
                found.installed |= base.join(folder).join(exe).is_file();
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        found.installed |= Path::new("/Applications/Cindy.app").is_dir() || Path::new("/Applications/CindyDev.app").is_dir();
    }
    found.installed |=
        crate::engine::find_executable("cindy", &[], None).is_some() || crate::engine::find_executable("cindy-host", &[], None).is_some();
    found.paths.retain(|path| path.is_file() && !path.is_symlink());
    sort_candidates(&mut found.paths);
    found
}

fn open_database(path: &Path, save: bool) -> Result<Connection> {
    let flags = if save { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "trusted_schema", false)?;
    Ok(db)
}

fn supported_schema(db: &Connection) -> rusqlite::Result<bool> {
    Ok(db.table_exists(None, "custom_providers")?
        && db.column_exists(None, "custom_providers", "id")?
        && db.column_exists(None, "custom_providers", "name")?
        && db.column_exists(None, "custom_providers", "runtimes")?
        && db.column_exists(None, "custom_providers", "auth")?
        && db.column_exists(None, "custom_providers", "sort_order")?
        && db.column_exists(None, "custom_providers", "created_at")?
        && db.column_exists(None, "custom_providers", "updated_at")?)
}

pub(crate) fn validate_database(path: &Path) -> Result<()> {
    anyhow::ensure!(path.is_absolute() && path.is_file() && !path.is_symlink(), "invalid database path");
    let db = open_database(path, false)?;
    anyhow::ensure!(supported_schema(&db)?, "unsupported Cindy database");
    Ok(())
}

fn allowed_efforts(agent: &str) -> &'static [&'static str] {
    match agent {
        "pi" => &PI_EFFORTS,
        "claude-code" => &CLAUDE_EFFORTS,
        "codex" => &CODEX_EFFORTS,
        _ => &[],
    }
}

fn runtime_model(id: &str, model: &ClientModel, agent: &str, route: Option<Value>) -> Value {
    let name = if model.name.trim().is_empty() { id } else { model.name.trim() };
    let mut entry = json!({
        "id": id.trim(),
        "name": name,
    });
    let obj = entry.as_object_mut().unwrap();
    if let Some(ctx) = model.context.filter(|&n| n > 0) {
        obj.insert("contextWindow".into(), json!(ctx));
    }
    if model.embedding {
        obj.insert("mode".into(), json!("embedding"));
        return entry;
    }
    if let Some(output) = model.output_limit() {
        obj.insert("maxOutputTokens".into(), json!(output));
    }
    if let Some(vision) = model.vision {
        obj.insert("supportsImageInput".into(), json!(vision));
    }
    obj.insert("supportsToolCalls".into(), json!(model.supports_tools()));
    if let Some(route) = route {
        obj.insert("route".into(), route);
    }
    apply_model_reasoning(obj, model.reasoning.as_ref(), model.explicit_variants, agent);
    entry
}

fn apply_model_reasoning(obj: &mut Map<String, Value>, reasoning: Option<&Reasoning>, explicit_variants: bool, agent: &str) {
    let Some(reasoning) = reasoning else {
        if explicit_variants {
            obj.insert("reasoning".into(), json!(false));
        }
        return;
    };
    let allowed = allowed_efforts(agent);
    let efforts: Vec<&str> = reasoning.levels().iter().map(String::as_str).filter(|l| allowed.contains(l)).collect();
    if !efforts.is_empty() {
        obj.insert("reasoning".into(), json!(true));
        obj.insert("reasoningEfforts".into(), json!(efforts));
        if let Some(default) = reasoning.default_effort().filter(|d| efforts.contains(d)) {
            obj.insert("reasoningDefaultEffort".into(), json!(default));
        }
        if reasoning.has_off() {
            // In Cindy's ModelConfigFlyout, thinkingToggle hides the multi-level slider on pi.
            // Only enable thinkingToggle when there isn't a multi-level effort slider to show.
            if efforts.len() <= 1 {
                obj.insert("thinkingToggle".into(), json!(true));
            }
            obj.insert("reasoningOffEffort".into(), json!("none"));
        }
    } else if reasoning.is_toggle_only() || reasoning.has_off() {
        obj.insert("reasoning".into(), json!(true));
        obj.insert("thinkingToggle".into(), json!(true));
        obj.insert("discoveredMetadata".into(), json!({"supportsReasoning": true, "reasoningOffEffort": "none"}));
    }
}

fn provider_spec(cfg: &AppConfig, models: &BTreeMap<String, ClientModel>) -> Value {
    let openai_url = cfg.local_openai_url();
    let anthropic_url = openai_url.trim_end_matches("/v1").to_owned();
    let auth_required = cfg.api_key.as_deref().is_some_and(|k| !k.is_empty());
    // Cindy validates that auth.method = "none" only uses loopback base URLs, which local_openai_url always is.
    // When the gateway requires an API key, auth stays null (apiKey mode) so Cindy prompts for/reads it from its own keystore.
    let auth = if auth_required { Value::Null } else { json!({"method": "none"}) };

    let pi_models: Vec<Value> = models.iter().map(|(id, m)| runtime_model(id, m, "pi", None)).collect();
    let codex_models: Vec<Value> = models.iter().filter(|(_, m)| !m.embedding).map(|(id, m)| runtime_model(id, m, "codex", None)).collect();

    let any_anthropic = models.values().any(|m| !m.embedding && m.anthropic);
    let (claude_base, claude_wire) =
        if any_anthropic { (anthropic_url, "anthropic-messages") } else { (openai_url.clone(), "openai-chat") };
    let claude_models: Vec<Value> = models
        .iter()
        .filter(|(_, m)| !m.embedding)
        .map(|(id, m)| {
            let route = (any_anthropic && !m.anthropic).then(|| json!({"baseUrl": openai_url, "wireProtocol": "openai-chat"}));
            runtime_model(id, m, "claude-code", route)
        })
        .collect();

    let runtimes = json!({
        "pi": {
            "baseUrl": openai_url,
            "wireProtocol": "openai-chat",
            "models": pi_models,
        },
        "codex": {
            "baseUrl": openai_url,
            "wireProtocol": "openai-chat",
            "models": codex_models,
        },
        "claude-code": {
            "baseUrl": claude_base,
            "wireProtocol": claude_wire,
            "models": claude_models,
        },
    });
    json!({
        "id": PROVIDER_ID,
        "name": PROVIDER_NAME,
        "auth": auth,
        "runtimes": runtimes,
    })
}

fn is_loopback_base(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else {
        return false;
    };
    let host = rest.split(['/', ':']).next().unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost")
}

fn looks_like_lmm(name: &str, runtimes: &Value) -> bool {
    if name != PROVIDER_NAME {
        return false;
    }
    let Some(obj) = runtimes.as_object() else { return false };
    !obj.is_empty() && obj.values().all(|rt| rt["baseUrl"].as_str().is_some_and(is_loopback_base))
}

fn existing_model_ids(runtimes: &Value) -> Vec<String> {
    let mut ids = BTreeSet::new();
    if let Some(obj) = runtimes.as_object() {
        for rt in obj.values() {
            if let Some(models) = rt["models"].as_array() {
                for m in models {
                    if let Some(id) = m["id"].as_str() {
                        ids.insert(id.to_owned());
                    }
                }
            }
        }
    }
    ids.into_iter().collect()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

/// Entries kept per database, newest first.
const KEEP_ENTRIES: usize = 5;

/// `cindy-entries.json`: what this app last wrote to each database, to tell the user's own
/// changes from ours, and the changed entries it replaced or removed, so they can go back.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Entries {
    written: BTreeMap<PathBuf, Value>,
    kept: Vec<Kept>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    path: PathBuf,
    kept_ms: i64,
    /// The row as stored, by column.
    row: Map<String, Value>,
}

impl Entries {
    /// A damaged file is set aside: it must not stop a sync or be overwritten.
    fn load(file: &Path) -> Self {
        let Ok(bytes) = std::fs::read(file) else { return Self::default() };
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            tracing::warn!("{} is damaged and was set aside: {e}", file.display());
            let _ = std::fs::rename(file, file.with_extension("json.damaged"));
            Self::default()
        })
    }

    fn save(&self, file: &Path) -> Result<()> {
        crate::config::save_json(file, self)
    }

    fn is_ours(&self, path: &Path, spec: &Value, previous: Option<&Value>) -> bool {
        previous == Some(spec) || self.written.get(path) == Some(spec)
    }

    fn keep(&mut self, path: &Path, row: &Row) {
        self.kept.insert(0, Kept { path: path.to_owned(), kept_ms: now_ms(), row: row.columns.clone() });
        let mut n = 0;
        self.kept.retain(|k| {
            k.path != path || {
                n += 1;
                n <= KEEP_ENTRIES
            }
        });
    }

    fn latest(&self, path: &Path) -> Option<usize> {
        self.kept.iter().position(|k| k.path == path)
    }

    fn preview(&self, path: &Path) -> Option<Value> {
        let kept = &self.kept[self.latest(path)?];
        let runtimes = kept.row.get("runtimes").and_then(Value::as_str).and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default();
        Some(json!({"kept_ms": kept.kept_ms, "name": kept.row.get("name"), "models": existing_model_ids(&runtimes).len()}))
    }
}

/// Our id's row, whole.
struct Row {
    columns: Map<String, Value>,
    updated_at: i64,
    /// None when the entry can't be read as one.
    spec: Option<Value>,
}

impl Row {
    fn read(db: &Connection) -> rusqlite::Result<Option<Self>> {
        let mut query = db.prepare("SELECT * FROM custom_providers WHERE id = ?1")?;
        let names: Vec<String> = query.column_names().into_iter().map(str::to_owned).collect();
        query
            .query_row([PROVIDER_ID], |r| {
                let mut columns = Map::new();
                for (i, name) in names.iter().enumerate() {
                    let value = match r.get(i)? {
                        Sql::Null => Value::Null,
                        Sql::Integer(n) => json!(n),
                        Sql::Real(n) => json!(n),
                        Sql::Text(t) => json!(t),
                        // Cindy stores none here; the column keeps its value on an update.
                        Sql::Blob(_) => continue,
                    };
                    columns.insert(name.clone(), value);
                }
                let updated_at = columns.get("updated_at").and_then(Value::as_i64).unwrap_or(0);
                Ok(Self { spec: Self::spec(&columns), columns, updated_at })
            })
            .optional()
    }

    fn spec(columns: &Map<String, Value>) -> Option<Value> {
        let runtimes: Value = serde_json::from_str(columns.get("runtimes")?.as_str()?).ok()?;
        let auth = match columns.get("auth")? {
            Value::Null => Value::Null,
            raw => serde_json::from_str(raw.as_str()?).ok()?,
        };
        Some(json!({"id": PROVIDER_ID, "name": columns.get("name")?.as_str()?, "auth": auth, "runtimes": runtimes}))
    }

    fn looks_like_lmm(&self) -> bool {
        self.spec.as_ref().is_some_and(|s| looks_like_lmm(s["name"].as_str().unwrap_or(""), &s["runtimes"]))
    }
}

/// Why the entry can't be removed or put back. The text is the API's stable code.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Refused {
    /// Another database than the one the user confirmed, or it isn't there.
    Changed,
    /// Made by hand under our id. Only Cindy should delete it.
    NotOurs,
    NoEntry,
    NothingKept,
}

impl Refused {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Changed => "client_changed",
            Self::NotOurs => "not_ours",
            Self::NoEntry => "no_entry",
            Self::NothingKept => "nothing_kept",
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Changed => "the Cindy database is not the confirmed one any more",
            Self::NotOurs => "this entry was not written by the manager",
            Self::NoEntry => "the manager has no entry in this database",
            Self::NothingKept => "no earlier entry was kept for this database",
        })
    }
}

impl std::error::Error for Refused {}

fn confirmed_database(cfg: &AppConfig, target: &Path) -> Result<Connection> {
    let paths = databases(cfg).paths;
    anyhow::ensure!(paths.as_slice() == [target] && target.is_absolute() && target.is_file() && !target.is_symlink(), Refused::Changed);
    let db = open_database(target, true)?;
    anyhow::ensure!(supported_schema(&db)?, Refused::Changed);
    Ok(db)
}

/// Deletes our entry and nothing else. One the user changed is kept first.
pub(crate) fn remove(cfg: &AppConfig, target: &Path, previous: Option<&Link>, file: &Path) -> Result<()> {
    let mut db = confirmed_database(cfg, target)?;
    // Taken at once, so the row that is judged and kept is the row that goes.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = Row::read(&tx)?.ok_or(Refused::NoEntry)?;
    let mut entries = Entries::load(file);
    let last = previous.filter(|link| link.path == target).and_then(|link| link.provider.as_ref());
    let ours = row.spec.as_ref().is_some_and(|spec| entries.is_ours(target, spec, last));
    anyhow::ensure!(ours || row.looks_like_lmm(), Refused::NotOurs);
    if !ours {
        entries.keep(target, &row);
        entries.save(file)?;
    }
    tx.execute("DELETE FROM custom_providers WHERE id = ?1", [PROVIDER_ID])?;
    tx.commit()?;
    if entries.written.remove(target).is_some() {
        entries.save(file)?;
    }
    Ok(())
}

/// Puts the entry back that was kept last. A changed one in its place is kept in turn.
pub(crate) fn restore(cfg: &AppConfig, target: &Path, previous: Option<&Link>, file: &Path) -> Result<()> {
    let mut entries = Entries::load(file);
    let kept = entries.latest(target).map(|i| entries.kept[i].clone()).ok_or(Refused::NothingKept)?;
    let mut db = confirmed_database(cfg, target)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = Row::read(&tx)?;
    if let Some(row) = &existing {
        let last = previous.filter(|link| link.path == target).and_then(|link| link.provider.as_ref());
        let ours = row.spec.as_ref().is_some_and(|spec| entries.is_ours(target, spec, last));
        anyhow::ensure!(ours || row.looks_like_lmm(), Refused::NotOurs);
        if !ours {
            entries.keep(target, row);
            entries.save(file)?;
        }
    }
    let text = |key: &str| kept.row.get(key).and_then(Value::as_str);
    match existing {
        Some(row) => {
            tx.execute(
                "UPDATE custom_providers SET name = ?1, runtimes = ?2, auth = ?3, updated_at = ?4 WHERE id = ?5",
                params![text("name"), text("runtimes"), text("auth"), now_ms().max(row.updated_at.saturating_add(1)), PROVIDER_ID],
            )?;
        }
        None => {
            // Columns of a later Cindy keep their defaults; those of an earlier one are gone.
            let mut columns = Vec::new();
            for (name, value) in &kept.row {
                if tx.column_exists(None, "custom_providers", name)? {
                    let value = match value {
                        _ if name == "updated_at" => Sql::Integer(now_ms()),
                        Value::String(t) => Sql::Text(t.clone()),
                        Value::Number(n) => n.as_i64().map_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0)), Sql::Integer),
                        _ => Sql::Null,
                    };
                    columns.push((format!("\"{}\"", name.replace('"', "\"\"")), value));
                }
            }
            let names: Vec<&str> = columns.iter().map(|(name, _)| name.as_str()).collect();
            let marks = vec!["?"; columns.len()].join(", ");
            let sql = format!("INSERT INTO custom_providers ({}) VALUES ({marks})", names.join(", "));
            tx.execute(&sql, rusqlite::params_from_iter(columns.iter().map(|(_, value)| value)))?;
        }
    }
    tx.commit()?;
    entries.kept.retain(|k| k.path != kept.path || k.kept_ms != kept.kept_ms || k.row != kept.row);
    entries.written.remove(target);
    entries.save(file)
}

/// What the card needs to offer: whether our entry can be removed, whether the user changed
/// it, and what was kept from before.
fn entry_info(path: &Path, previous: Option<&Link>, file: &Path, info: &mut Value) {
    let entries = Entries::load(file);
    info["kept"] = json!(entries.preview(path));
    let row = open_database(path, false).and_then(|db| Ok(if supported_schema(&db)? { Row::read(&db)? } else { None }));
    let Ok(Some(row)) = row else { return };
    let last = previous.filter(|link| link.path == path).and_then(|link| link.provider.as_ref());
    let ours = row.spec.as_ref().is_some_and(|spec| entries.is_ours(path, spec, last));
    info["removable"] = json!(ours || row.looks_like_lmm());
    info["edited"] = json!(!ours);
}

pub fn configure(
    available: BTreeMap<String, ClientModel>,
    cfg: &AppConfig,
    action: &Action,
    previous: Option<&Link>,
    file: &Path,
) -> Result<Value> {
    let Discovery { paths, installed } = databases(cfg);
    let url = cfg.local_openai_url();
    let auth_required = cfg.api_key.as_deref().is_some_and(|k| !k.is_empty());
    let spec = provider_spec(cfg, &available);
    let [path] = paths.as_slice() else {
        let state = if !paths.is_empty() {
            "multiple"
        } else if installed || previous.is_some() {
            "not_found"
        } else {
            "not_detected"
        };
        return Ok(json!({
            "state": state,
            "url": url,
            "auth_required": auth_required,
            "candidates": paths,
            "candidate_info": paths.iter().map(|p| candidate_info(p)).collect::<Vec<_>>(),
            "config": {"providers": {"lmm": spec}},
        }));
    };

    let mut info = json!({
        "path": path,
        "url": url,
        "auth_required": auth_required,
        "config": {"providers": {"lmm": spec}},
    });
    let empty = available.is_empty() && !previous.is_some_and(|link| link.shared_models);
    let state = if action.target_changed(path) || previous.is_some_and(|link| link.path != *path || link.provider.is_none()) {
        "modified"
    } else if !path.is_absolute() || !path.is_file() || path.is_symlink() {
        "not_found"
    } else if empty {
        "empty"
    } else {
        sync(path, &spec, action, previous.and_then(|link| link.provider.as_ref()), file, &mut info)?
    };
    info["state"] = json!(state);
    if path.is_absolute() && path.is_file() && !path.is_symlink() {
        entry_info(path, previous, file, &mut info);
    }
    Ok(info)
}

fn sync(path: &Path, spec: &Value, action: &Action, previous: Option<&Value>, file: &Path, info: &mut Value) -> Result<&'static str> {
    let save = action.writes_client();
    let mut db = open_database(path, save)?;
    if !supported_schema(&db)? {
        return Ok("manual");
    }
    let tx = db.transaction()?;
    let existing = Row::read(&tx)?;
    if existing.as_ref().is_some_and(|row| row.spec.is_none()) {
        return Ok("manual");
    }
    let old = existing.as_ref().and_then(|row| row.spec.as_ref());
    if previous.is_some() && old != previous && old != Some(spec) {
        return Ok("modified");
    }

    let state = match &existing {
        None => "missing",
        Some(_) if old == Some(spec) => "current",
        Some(row) if row.looks_like_lmm() => "outdated",
        Some(_) => {
            info["reason"] = json!("provider_conflict");
            info["existing_models"] = json!(old.map(|spec| existing_model_ids(&spec["runtimes"])));
            return Ok("manual");
        }
    };
    if state == "current" || !save {
        return Ok(state);
    }

    let name = spec["name"].as_str().unwrap_or(PROVIDER_NAME);
    let runtimes_json = serde_json::to_string(&spec["runtimes"])?;
    let auth_json = if spec["auth"].is_null() { None } else { Some(serde_json::to_string(&spec["auth"])?) };
    let now = now_ms();
    let mut entries = Entries::load(file);

    match &existing {
        None => {
            tx.execute(
                "INSERT INTO custom_providers (id, name, runtimes, auth, sort_order, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, COALESCE((SELECT MAX(sort_order) FROM custom_providers), -1) + 1, ?5, ?5)",
                params![PROVIDER_ID, name, runtimes_json, auth_json, now],
            )?;
        }
        Some(row) => {
            let next_updated = now.max(row.updated_at.saturating_add(1));
            let changed = tx.execute(
                "UPDATE custom_providers SET name = ?1, runtimes = ?2, auth = ?3, updated_at = ?4 WHERE id = ?5 AND updated_at = ?6",
                params![name, runtimes_json, auth_json, next_updated, PROVIDER_ID, row.updated_at],
            )?;
            if changed != 1 {
                return Ok("modified");
            }
            // The user's own changes are on disk before they are gone from Cindy.
            if !old.is_some_and(|old| entries.is_ours(path, old, previous)) {
                entries.keep(path, row);
                entries.save(file)?;
            }
        }
    }
    tx.commit()?;
    entries.written.insert(path.to_owned(), spec.clone());
    if let Err(e) = entries.save(file) {
        tracing::warn!("cannot note what was written to Cindy: {e:#}");
    }
    Ok("current")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Beside the test's database, so that tests don't share one.
    fn configure(models: BTreeMap<String, ClientModel>, cfg: &AppConfig, action: &Action, previous: Option<&Link>) -> Result<Value> {
        super::configure(models, cfg, action, previous, &entries_file(cfg))
    }

    fn entries_file(cfg: &AppConfig) -> PathBuf {
        cfg.cindy_db.as_ref().unwrap().with_file_name("cindy-entries.json")
    }

    const ENABLE: Action = Action::Apply { target: None, enable: true };

    fn create_cindy_db(path: &Path) -> Connection {
        let db = Connection::open(path).unwrap();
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
        db
    }

    #[test]
    fn discovery_finds_only_valid_profile_dbs_and_skips_locks() {
        let dir = tempfile::tempdir().unwrap();
        let cindy = dir.path().join("Cindy");
        std::fs::create_dir_all(&cindy).unwrap();
        let local_db = cindy.join("cindy-local-v1.db");
        let user_db = cindy.join("cindy-user123.db");
        create_cindy_db(&local_db);
        create_cindy_db(&user_db);
        // Lock DBs and unrelated files must be ignored.
        std::fs::write(cindy.join("device-link-ownership-x.lock.db"), b"").unwrap();
        std::fs::write(cindy.join("cindy-other.lock.db"), b"").unwrap();
        let invalid = cindy.join("cindy-broken.db");
        let broken = Connection::open(&invalid).unwrap();
        broken.execute_batch("CREATE TABLE unrelated (id TEXT);").unwrap();
        drop(broken);

        let mut found = Discovery::default();
        found.scan_user_data(dir.path());
        sort_candidates(&mut found.paths);
        assert!(found.installed);
        assert_eq!(found.paths, vec![user_db.clone(), local_db.clone()], "account database sorted before offline guest database");
        assert_eq!(candidate_info(&user_db)["kind"], "account");
        assert_eq!(candidate_info(&local_db)["kind"], "local");
        assert!(validate_database(&found.paths[0]).is_ok());
        assert!(validate_database(&invalid).is_err());
    }

    #[test]
    fn the_account_in_use_is_listed_first() {
        let dir = tempfile::tempdir().unwrap();
        let (used, idle) = (dir.path().join("cindy-a.db"), dir.path().join("cindy-b.db"));
        let at = |path: &Path, secs| {
            let file = std::fs::File::create(path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
        };
        at(&used, 100);
        at(&dir.path().join("cindy-a.db-wal"), 300);
        at(&idle, 200);
        let mut paths = vec![idle.clone(), used.clone()];
        sort_candidates(&mut paths);
        assert_eq!(paths, [used.clone(), idle]);
        assert_eq!(candidate_info(&used)["modified_ms"], 300_000);
    }

    #[test]
    fn a_locked_database_stays_a_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let cindy = dir.path().join("Cindy");
        std::fs::create_dir_all(&cindy).unwrap();
        let (local, user) = (cindy.join("cindy-local-v1.db"), cindy.join("cindy-user123.db"));
        create_cindy_db(&local);
        let held = create_cindy_db(&user);
        std::fs::write(cindy.join("cindy-notes.db"), "not a database, but long enough to have a header".repeat(20)).unwrap();
        held.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;").unwrap();

        let mut found = Discovery::default();
        found.scan_user_data(dir.path());
        sort_candidates(&mut found.paths);
        assert_eq!(found.paths, [user.clone(), local], "the locked account database must not leave the guest one as the only choice");

        // Busy is reported as such, so the background sync tries again.
        let cfg = AppConfig { cindy_db: Some(user), ..Default::default() };
        let models = BTreeMap::from([("chat".into(), ClientModel { name: "Chat".into(), ..Default::default() })]);
        let busy = configure(models, &cfg, &ENABLE, None).unwrap_err();
        assert_eq!(busy.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()), Some(rusqlite::ErrorCode::DatabaseBusy));
    }

    #[test]
    fn builds_valid_runtimes_for_pi_codex_and_claude_code_with_efforts_and_embeddings() {
        let qwen = Reasoning::from_template("{%- if enable_thinking and reasoning_effort not in ('xhigh', 'high', 'low', 'off') -%}", None)
            .unwrap()
            .with_default(&["--reasoning-effort".into(), "high".into()]);
        let minimal = Reasoning::from_template("{% if reasoning_effort not in ['minimal', 'low', 'high'] %}", None).unwrap();
        let gemma = Reasoning::from_template("{% if enable_thinking is defined and enable_thinking %}", None).unwrap();

        let models = BTreeMap::from([
            (
                "qwen4".into(),
                ClientModel {
                    name: "Qwen4".into(),
                    context: Some(51200),
                    output: Some(8192),
                    vision: Some(true),
                    tools: Some(true),
                    explicit_variants: true,
                    reasoning: Some(qwen),
                    embedding: false,
                    anthropic: true,
                },
            ),
            (
                "gemma4".into(),
                ClientModel {
                    name: "Gemma4".into(),
                    context: Some(32768),
                    output: None,
                    vision: Some(false),
                    tools: Some(false),
                    explicit_variants: true,
                    reasoning: Some(gemma),
                    embedding: false,
                    anthropic: true,
                },
            ),
            (
                "mlx-min".into(),
                ClientModel {
                    name: "MLX Minimal".into(),
                    context: Some(16384),
                    output: None,
                    vision: None,
                    tools: None,
                    explicit_variants: true,
                    reasoning: Some(minimal),
                    embedding: false,
                    anthropic: false,
                },
            ),
            (
                "bge-m3".into(),
                ClientModel {
                    name: "BGE M3".into(),
                    context: Some(2048),
                    output: None,
                    vision: None,
                    tools: None,
                    explicit_variants: false,
                    reasoning: None,
                    embedding: true,
                    anthropic: false,
                },
            ),
        ]);

        let spec = provider_spec(&AppConfig::default(), &models);
        assert_eq!(spec["id"], "lmm");
        assert_eq!(spec["auth"], json!({"method": "none"}));

        let pi = &spec["runtimes"]["pi"];
        assert_eq!(pi["baseUrl"], "http://127.0.0.1:11500/v1");
        assert_eq!(pi["wireProtocol"], "openai-chat");
        let pi_models = pi["models"].as_array().unwrap();
        assert_eq!(pi_models.len(), 4);
        let pi_bge = pi_models.iter().find(|m| m["id"] == "bge-m3").unwrap();
        assert_eq!(pi_bge["mode"], "embedding");
        assert_eq!(pi_bge["contextWindow"], 2048);

        let pi_qwen = pi_models.iter().find(|m| m["id"] == "qwen4").unwrap();
        assert_eq!(pi_qwen["reasoning"], true);
        assert_eq!(pi_qwen["reasoningEfforts"], json!(["low", "high", "xhigh"]));
        assert_eq!(pi_qwen["reasoningDefaultEffort"], "high");
        assert!(pi_qwen.get("thinkingToggle").is_none(), "multi-level slider must not be hidden by thinkingToggle");
        assert_eq!(pi_qwen["reasoningOffEffort"], "none");
        assert_eq!(pi_qwen["supportsImageInput"], true);
        assert_eq!(pi_qwen["maxOutputTokens"], 8192);

        let pi_gemma = pi_models.iter().find(|m| m["id"] == "gemma4").unwrap();
        assert_eq!(pi_gemma["reasoning"], true);
        assert_eq!(pi_gemma["thinkingToggle"], true);
        assert!(pi_gemma.get("reasoningEfforts").is_none());
        assert_eq!(pi_gemma["discoveredMetadata"], json!({"supportsReasoning": true, "reasoningOffEffort": "none"}));
        assert_eq!(pi_gemma["supportsToolCalls"], false);

        // minimal is valid for pi, filtered out for claude-code and codex.
        let pi_min = pi_models.iter().find(|m| m["id"] == "mlx-min").unwrap();
        assert_eq!(pi_min["reasoningEfforts"], json!(["minimal", "low", "high"]));

        let cc = &spec["runtimes"]["claude-code"];
        assert_eq!(cc["baseUrl"], "http://127.0.0.1:11500");
        assert_eq!(cc["wireProtocol"], "anthropic-messages");
        let cc_models = cc["models"].as_array().unwrap();
        assert_eq!(cc_models.len(), 3, "embedding model excluded from claude-code");
        let cc_min = cc_models.iter().find(|m| m["id"] == "mlx-min").unwrap();
        assert_eq!(cc_min["reasoningEfforts"], json!(["low", "high"]));
        assert_eq!(cc_min["route"], json!({"baseUrl": "http://127.0.0.1:11500/v1", "wireProtocol": "openai-chat"}));
        let cc_qwen = cc_models.iter().find(|m| m["id"] == "qwen4").unwrap();
        assert!(cc_qwen.get("route").is_none());

        let codex = &spec["runtimes"]["codex"];
        assert_eq!(codex["baseUrl"], "http://127.0.0.1:11500/v1");
        assert_eq!(codex["wireProtocol"], "openai-chat");
        assert_eq!(codex["models"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn sync_inserts_updates_and_respects_manual_edits_and_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-local-v1.db");
        let db = create_cindy_db(&path);
        db.execute(
            "INSERT INTO custom_providers (id, name, runtimes, auth, sort_order, created_at, updated_at)
             VALUES ('other', 'Other', '{}', NULL, 2, 100, 100)",
            [],
        )
        .unwrap();

        let cfg = AppConfig { cindy_db: Some(path.clone()), ..Default::default() };
        let models = BTreeMap::from([(
            "chat".into(),
            ClientModel { name: "Chat".into(), context: Some(8192), anthropic: true, ..Default::default() },
        )]);

        // Preview does not write.
        let preview = configure(models.clone(), &cfg, &Action::Preview, None).unwrap();
        assert_eq!(preview["state"], "missing");
        let count: i64 = db.query_row("SELECT count(*) FROM custom_providers WHERE id='lmm'", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);

        // Apply inserts with sort_order = max + 1 and auth = none.
        let applied = configure(models.clone(), &cfg, &ENABLE, None).unwrap();
        assert_eq!(applied["state"], "current");
        let (order, auth, created): (i64, Option<String>, i64) = db
            .query_row("SELECT sort_order, auth, created_at FROM custom_providers WHERE id='lmm'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(order, 3);
        assert_eq!(auth.as_deref(), Some(r#"{"method":"none"}"#));

        // API key mode sets auth = NULL (never writes the secret).
        let prev = Link {
            path: path.clone(),
            url: cfg.local_openai_url(),
            provider: applied.pointer("/config/providers/lmm").cloned(),
            shared_models: false,
            web: Default::default(),
        };
        let cfg_key = AppConfig { cindy_db: Some(path.clone()), api_key: Some("secret-key".into()), ..Default::default() };
        let updated = configure(models.clone(), &cfg_key, &Action::Refresh, Some(&prev)).unwrap();
        assert_eq!(updated["state"], "current");
        let (auth2, created2, updated2): (Option<String>, i64, i64) = db
            .query_row("SELECT auth, created_at, updated_at FROM custom_providers WHERE id='lmm'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert!(auth2.is_none());
        assert_eq!(created2, created, "preserves original created_at");
        assert!(updated2 > created);

        // Manual edit pauses sync instead of overwriting.
        let prev2 = Link { provider: updated.pointer("/config/providers/lmm").cloned(), ..prev };
        db.execute("UPDATE custom_providers SET name = 'Custom LMM' WHERE id = 'lmm'", []).unwrap();
        assert_eq!(configure(models.clone(), &cfg_key, &Action::Refresh, Some(&prev2)).unwrap()["state"], "modified");
        // Without a link, an unrelated 'lmm' row is reported as provider_conflict.
        let conflict = configure(models, &cfg_key, &Action::Preview, None).unwrap();
        assert_eq!(conflict["state"], "manual");
        assert_eq!(conflict["reason"], "provider_conflict");
        // Other provider row untouched.
        let other: String = db.query_row("SELECT name FROM custom_providers WHERE id='other'", [], |r| r.get(0)).unwrap();
        assert_eq!(other, "Other");
    }

    fn chat_model() -> BTreeMap<String, ClientModel> {
        BTreeMap::from([("chat".into(), ClientModel { name: "Chat".into(), context: Some(8192), ..Default::default() })])
    }

    fn link(path: &Path, result: &Value) -> Link {
        Link {
            path: path.to_owned(),
            url: result["url"].as_str().unwrap().into(),
            provider: result.pointer("/config/providers/lmm").cloned(),
            shared_models: false,
            web: Default::default(),
        }
    }

    /// Every table's rows except the managed entry, exactly as stored.
    fn foreign_rows(db: &Connection) -> Vec<Vec<rusqlite::types::Value>> {
        ["SELECT * FROM custom_providers WHERE id <> 'lmm' ORDER BY id", "SELECT * FROM messages"]
            .iter()
            .flat_map(|sql| {
                let mut stmt = db.prepare(sql).unwrap();
                let n = stmt.column_count();
                let rows = stmt.query_map([], |r| (0..n).map(|i| r.get(i)).collect()).unwrap();
                rows.map(Result::unwrap).collect::<Vec<Vec<_>>>()
            })
            .collect()
    }

    // Cindy keeps its database open in WAL mode for as long as it runs.
    #[test]
    fn works_beside_a_running_cindy_and_leaves_everything_else_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-user.db");
        let cindy = create_cindy_db(&path);
        cindy
            .execute_batch(
                r#"PRAGMA journal_mode = WAL;
                ALTER TABLE custom_providers ADD COLUMN later TEXT DEFAULT 'kept';
                CREATE TABLE messages(id INTEGER PRIMARY KEY, body TEXT);
                INSERT INTO messages VALUES (1, 'private');
                INSERT INTO custom_providers VALUES
                    ('other', 'Other', '{ "pi":{"baseUrl":"https://example.com",  "future":[1, 2.50]} }', 7, 1, 2, '{"method" : "oauth"}', 'x'),
                    ('broken', 'Broken', 'not json', 8, 1, 2, 'not json', NULL);"#,
            )
            .unwrap();
        let before = foreign_rows(&cindy);
        let version = || cindy.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)).unwrap();
        let row = || {
            cindy
                .query_row("SELECT runtimes, updated_at, later FROM custom_providers WHERE id='lmm'", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))
                })
                .unwrap()
        };
        let cfg = AppConfig { cindy_db: Some(path.clone()), ..Default::default() };

        let untouched = version();
        assert_eq!(configure(chat_model(), &cfg, &Action::Preview, None).unwrap()["state"], "missing");
        assert_eq!(version(), untouched, "a preview writes nothing");
        let applied = configure(chat_model(), &cfg, &ENABLE, None).unwrap();
        assert_eq!(applied["state"], "current");
        assert_eq!(foreign_rows(&cindy), before);

        // Nothing changed: nothing is written, however often the sync runs.
        let link = link(&path, &applied);
        let (written, first) = (version(), row());
        for _ in 0..3 {
            assert_eq!(configure(chat_model(), &cfg, &Action::Refresh, Some(&link)).unwrap()["state"], "current");
        }
        assert_eq!((version(), row()), (written, first));

        // Cindy is in the middle of a write: wait, report busy, and change nothing.
        cindy.execute_batch("BEGIN IMMEDIATE; UPDATE messages SET body = 'new' WHERE id = 1;").unwrap();
        let mut more = chat_model();
        more.insert("second".into(), ClientModel { name: "Second".into(), ..Default::default() });
        assert_eq!(configure(more.clone(), &cfg, &Action::Preview, Some(&link)).unwrap()["state"], "outdated");
        assert!(configure(more.clone(), &cfg, &Action::Refresh, Some(&link)).is_err());
        cindy.execute_batch("COMMIT").unwrap();
        assert_eq!(configure(more, &cfg, &Action::Refresh, Some(&link)).unwrap()["state"], "current");
        let (runtimes, _, later) = row();
        assert!(runtimes.contains("second"));
        assert_eq!(later.as_deref(), Some("kept"), "a column this app doesn't know keeps its value");
        assert_eq!(cindy.query_row("SELECT body FROM messages", [], |r| r.get::<_, String>(0)).unwrap(), "new");
        assert_eq!(foreign_rows(&cindy)[..2], before[..2]);

        // Deleted in Cindy while linked: not added again behind the user's back.
        cindy.execute("DELETE FROM custom_providers WHERE id='lmm'", []).unwrap();
        assert_eq!(configure(chat_model(), &cfg, &Action::Refresh, Some(&link)).unwrap()["state"], "modified");
        assert_eq!(foreign_rows(&cindy)[..2], before[..2]);
        assert_eq!(cindy.query_row("SELECT count(*) FROM custom_providers", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn refuses_what_it_does_not_understand_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-user.db");
        let apply =
            |path: &Path| configure(chat_model(), &AppConfig { cindy_db: Some(path.to_owned()), ..Default::default() }, &ENABLE, None);

        assert_eq!(apply(&path).unwrap()["state"], "not_found");
        assert!(!path.exists(), "a missing database is never created");

        std::fs::write(&path, b"").unwrap();
        assert_eq!(apply(&path).unwrap()["state"], "manual");
        assert_eq!(std::fs::read(&path).unwrap(), b"");

        let junk = "not a database ".repeat(100);
        std::fs::write(&path, &junk).unwrap();
        assert!(apply(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), junk);

        // An entry of ours that no longer parses, and one from another schema.
        std::fs::remove_file(&path).unwrap();
        let db = create_cindy_db(&path);
        for (runtimes, auth) in [("{", None), ("[]", None), ("{}", Some("{")), ("null", None)] {
            db.execute("DELETE FROM custom_providers", []).unwrap();
            db.execute("INSERT INTO custom_providers VALUES ('lmm', 'Local Model Manager', ?1, 0, 1, 1, ?2)", params![runtimes, auth])
                .unwrap();
            assert_eq!(apply(&path).unwrap()["state"], "manual", "{runtimes} {auth:?}");
            let kept: String = db.query_row("SELECT runtimes FROM custom_providers", [], |r| r.get(0)).unwrap();
            assert_eq!(kept, runtimes);
        }
        db.execute_batch("DELETE FROM custom_providers; ALTER TABLE custom_providers RENAME COLUMN runtimes TO agents;").unwrap();
        assert_eq!(apply(&path).unwrap()["state"], "manual");
        assert!(validate_database(&path).is_err());

        #[cfg(unix)]
        {
            let real = dir.path().join("cindy-real.db");
            create_cindy_db(&real);
            let alias = dir.path().join("cindy-alias.db");
            std::os::unix::fs::symlink(&real, &alias).unwrap();
            assert_eq!(apply(&alias).unwrap()["state"], "not_found");
            assert!(validate_database(&alias).is_err());
        }
    }

    #[test]
    fn the_gateway_key_and_derived_limits_never_reach_the_database_or_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-user.db");
        create_cindy_db(&path);
        let key = "sk-very-secret-key";
        let cfg = AppConfig { cindy_db: Some(path.clone()), api_key: Some(key.into()), ..Default::default() };
        for action in [Action::Preview, ENABLE, Action::Preview] {
            let answer = configure(chat_model(), &cfg, &action, None).unwrap();
            assert!(!answer.to_string().contains(key));
            assert_eq!(answer["auth_required"], true);
            let model = &answer["config"]["providers"]["lmm"]["runtimes"]["pi"]["models"][0];
            // Only what was measured: no output limit was saved, so none is made up from the context.
            assert_eq!(model, &json!({"id": "chat", "name": "Chat", "contextWindow": 8192, "supportsToolCalls": true}));
        }
        assert!(!String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains(key));
    }

    fn runtimes(db: &Connection) -> Option<String> {
        db.query_row("SELECT runtimes FROM custom_providers WHERE id='lmm'", [], |r| r.get(0)).optional().unwrap()
    }

    fn refused(result: Result<()>) -> Option<Refused> {
        result.unwrap_err().downcast_ref().copied()
    }

    #[test]
    fn an_entry_changed_in_cindy_is_kept_and_can_go_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-user.db");
        // Cindy stays open in WAL mode the whole time.
        let cindy = create_cindy_db(&path);
        cindy
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                ALTER TABLE custom_providers ADD COLUMN later TEXT DEFAULT 'new';
                CREATE TABLE messages(id INTEGER PRIMARY KEY, body TEXT);
                INSERT INTO messages VALUES (1, 'private');
                INSERT INTO custom_providers VALUES ('other', 'Other', '{ }', 7, 1, 2, NULL, 'x');",
            )
            .unwrap();
        let others = foreign_rows(&cindy);
        let cfg = AppConfig { cindy_db: Some(path.clone()), ..Default::default() };
        let file = entries_file(&cfg);
        let mut more = chat_model();
        more.insert("second".into(), ClientModel { name: "Second".into(), ..Default::default() });

        // Our own entry is replaced without a copy, also while auto-sync is off.
        configure(chat_model(), &cfg, &ENABLE, None).unwrap();
        let seen = configure(more.clone(), &cfg, &Action::Preview, None).unwrap();
        assert_eq!((&seen["state"], &seen["edited"], &seen["removable"]), (&json!("outdated"), &json!(false), &json!(true)));
        let seen = configure(more.clone(), &cfg, &ENABLE, None).unwrap();
        assert!(seen["kept"].is_null());

        // One the user changed is copied first, whole and as stored.
        let own = r#"{"pi":{"baseUrl":"http://127.0.0.1:11500/v1", "models":[{"id":"mine","hidden":true}]}}"#;
        cindy.execute("UPDATE custom_providers SET runtimes = ?1, sort_order = 42, later = 'theirs' WHERE id = 'lmm'", [own]).unwrap();
        assert_eq!(configure(more.clone(), &cfg, &Action::Preview, None).unwrap()["edited"], true);
        let seen = configure(more.clone(), &cfg, &ENABLE, None).unwrap();
        assert_eq!((&seen["state"], &seen["kept"]["models"]), (&json!("current"), &json!(1)));
        assert_ne!(runtimes(&cindy).unwrap(), own);

        // Back again. What was there was ours, so nothing else is kept.
        restore(&cfg, &path, None, &file).unwrap();
        assert_eq!(runtimes(&cindy).unwrap(), own);
        let seen = configure(more.clone(), &cfg, &Action::Preview, None).unwrap();
        assert_eq!((&seen["state"], &seen["edited"], &seen["kept"]), (&json!("outdated"), &json!(true), &Value::Null));
        assert_eq!(refused(restore(&cfg, &path, None, &file)), Some(Refused::NothingKept));

        // Removing a changed one keeps it too, and it comes back with every column.
        remove(&cfg, &path, None, &file).unwrap();
        assert_eq!(runtimes(&cindy), None);
        assert_eq!(refused(remove(&cfg, &path, None, &file)), Some(Refused::NoEntry));
        assert_eq!(configure(more.clone(), &cfg, &Action::Preview, None).unwrap()["state"], "missing");
        restore(&cfg, &path, None, &file).unwrap();
        let row = cindy.query_row("SELECT runtimes, sort_order, later, created_at > 0 FROM custom_providers WHERE id='lmm'", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?))
        });
        assert_eq!(row.unwrap(), (own.into(), 42, "theirs".into(), true));
        assert_eq!(foreign_rows(&cindy), others, "other providers and the chats stay as they were");
    }

    #[test]
    fn removing_takes_only_the_entry_this_app_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-user.db");
        let cindy = create_cindy_db(&path);
        cindy.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE messages(id INTEGER PRIMARY KEY, body TEXT);").unwrap();
        let cfg = AppConfig { cindy_db: Some(path.clone()), ..Default::default() };
        let file = entries_file(&cfg);

        // Someone's own provider that happens to have our id.
        let theirs = r#"{"pi":{"baseUrl":"https://example.com/v1","models":[]}}"#;
        cindy.execute("INSERT INTO custom_providers VALUES ('lmm', 'Mine', ?1, 0, 1, 1, NULL)", [theirs]).unwrap();
        assert_eq!(configure(chat_model(), &cfg, &Action::Preview, None).unwrap()["removable"], false);
        assert_eq!(refused(remove(&cfg, &path, None, &file)), Some(Refused::NotOurs));
        assert_eq!(runtimes(&cindy).unwrap(), theirs);
        cindy.execute("DELETE FROM custom_providers", []).unwrap();

        configure(chat_model(), &cfg, &ENABLE, None).unwrap();
        // Cindy is in the middle of a write: report busy, change nothing.
        cindy.execute_batch("BEGIN IMMEDIATE; INSERT INTO messages VALUES (1, 'new');").unwrap();
        assert!(crate::clients::is_busy(&remove(&cfg, &path, None, &file).unwrap_err()));
        cindy.execute_batch("COMMIT").unwrap();
        assert!(runtimes(&cindy).is_some());
        // Another database than the confirmed one.
        assert_eq!(refused(remove(&cfg, &dir.path().join("cindy-b.db"), None, &file)), Some(Refused::Changed));

        remove(&cfg, &path, None, &file).unwrap();
        assert_eq!(runtimes(&cindy), None);
        assert_eq!(refused(restore(&cfg, &path, None, &file)), Some(Refused::NothingKept), "our own entry needs no copy");
    }

    #[test]
    fn the_last_five_changed_entries_are_kept_and_a_damaged_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cindy-user.db");
        let cindy = create_cindy_db(&path);
        let cfg = AppConfig { cindy_db: Some(path.clone()), ..Default::default() };
        let file = entries_file(&cfg);
        std::fs::write(&file, "{").unwrap();
        configure(chat_model(), &cfg, &ENABLE, None).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("cindy-entries.json.damaged")).unwrap(), "{");
        for n in 0..7 {
            let own = format!(r#"{{"pi":{{"baseUrl":"http://127.0.0.1:11500/v1","models":[{{"id":"m{n}"}}]}}}}"#);
            cindy.execute("UPDATE custom_providers SET runtimes = ?1", [own]).unwrap();
            configure(chat_model(), &cfg, &ENABLE, None).unwrap();
        }
        let entries = Entries::load(&file);
        assert_eq!(entries.kept.len(), KEEP_ENTRIES);
        assert!(entries.kept[0].row["runtimes"].as_str().unwrap().contains("m6"));
    }
}
