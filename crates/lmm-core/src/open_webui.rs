//! Local Open WebUI 0.13 key/value configuration. Never create a WebUI database,
//! read chat content, or expose the API keys to the manager UI.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::{
    clients::{Action, ClientModel, Thresholds, WebSettings},
    config::AppConfig,
    reasoning::Reasoning,
};

#[derive(Default)]
struct Discovery {
    installed: bool,
    paths: Vec<PathBuf>,
}

impl Discovery {
    fn desktop(&mut self, root: &Path) {
        if !root.is_dir() {
            return;
        }
        self.installed = true;
        // Desktop uses dataDir, then installDir/data, then userData/data.
        // Don't offer a stale default database after the user moved their data.
        let config =
            std::fs::read(root.join("config.json")).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()).unwrap_or_default();
        let directory = |key: &str| config[key].as_str().map(PathBuf::from).filter(|p| p.is_absolute());
        let data = directory("dataDir").or_else(|| directory("installDir").map(|dir| dir.join("data")));
        if let Some(data) = data {
            self.paths.push(data.join("webui.db"));
        } else {
            self.paths.push(root.join("webui.db"));
            self.paths.push(root.join("data/webui.db"));
        }
    }

    fn scan(&mut self, data: &Path) {
        for name in ["open-webui", "Open WebUI"] {
            self.desktop(&data.join(name));
        }
        if let Ok(entries) = data.read_dir() {
            for entry in entries.flatten() {
                let root = entry.path();
                if entry.file_type().is_ok_and(|t| t.is_dir()) && root.join("runtime/webui").is_dir() {
                    self.desktop(&root);
                }
            }
        }
    }
}

fn databases(cfg: &AppConfig) -> Discovery {
    if let Some(path) = &cfg.open_webui_db {
        return Discovery { installed: true, paths: vec![path.clone()] };
    }
    let mut found = Discovery::default();
    if let Some(home) = dirs::home_dir() {
        found.desktop(&home.join(".open-webui"));
    }
    if let Some(data) = dirs::data_dir() {
        found.scan(&data);
    }
    #[cfg(windows)]
    if let Some(local) = dirs::data_local_dir() {
        found.scan(&local);
        for base in [Some(local.join("Programs")), std::env::var_os("ProgramFiles").map(PathBuf::from)].into_iter().flatten() {
            found.installed |= base.join("open-webui/open-webui.exe").is_file() || base.join("Open WebUI/Open WebUI.exe").is_file();
        }
    }
    #[cfg(target_os = "macos")]
    {
        found.installed |= Path::new("/Applications/Open WebUI.app").is_dir();
    }
    found.installed |= crate::engine::find_executable("open-webui", &[], None).is_some();
    found.paths.retain(|path| path.is_file() && !path.is_symlink());
    found.paths.sort();
    found.paths.dedup();
    found
}

pub fn configure(
    cfg: &AppConfig,
    action: Action,
    previous: Option<(PathBuf, String)>,
    models: &BTreeMap<String, ClientModel>,
    desired: &Thresholds,
    last: &mut WebSettings,
) -> Result<Value> {
    let Discovery { paths, installed } = databases(cfg);
    let url = cfg.local_openai_url();
    let [path] = paths.as_slice() else {
        let state = if !paths.is_empty() {
            "multiple"
        } else if installed || previous.is_some() {
            "not_found"
        } else {
            "not_detected"
        };
        return Ok(json!({"state":state, "url":url, "candidates":paths}));
    };
    let mut result = json!({"path":path,"url":url});
    let state = if action.target_changed(path) || previous.as_ref().is_some_and(|(old, _)| old != path) {
        "modified"
    } else if !path.is_absolute() || !path.is_file() || path.is_symlink() {
        "not_found"
    } else {
        let key = cfg.api_key.as_deref().filter(|key| !key.is_empty());
        let save = action.writes_client();
        let mut db = open_database(path, save)?;
        let tx = db.transaction()?;
        let mut state = sync_address(&tx, &url, key, save, previous.as_ref().map(|(_, url)| url.as_str()))?;
        if state == "current" {
            state = sync_models(&tx, &url, save, models, desired, last, &mut result)?;
        }
        if save && state == "current" {
            tx.commit()?;
        }
        state
    };
    result["state"] = json!(state);
    Ok(result)
}

fn same_endpoint(base: &str, url: &str) -> bool {
    let base = base.trim().trim_end_matches('/');
    base == url || base.replacen("http://localhost:", "http://127.0.0.1:", 1) == url
}

fn open_database(path: &Path, save: bool) -> Result<Connection> {
    let flags = if save { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "trusted_schema", false)?;
    Ok(db)
}

fn reasoning_control(reasoning: &Reasoning) -> (&'static str, Value) {
    let options: Map<_, _> = reasoning
        .options()
        .map(|(id, params)| {
            let label = match id {
                "off" | "none" => "关闭",
                "on" => "开启",
                "minimal" => "最低",
                "low" => "低",
                "medium" => "中",
                "high" => "高",
                "xhigh" => "超高",
                "max" => "最高",
                _ => id,
            };
            (id.to_string(), json!({"label":label,"params":params}))
        })
        .collect();
    if options.contains_key("on") {
        ("thinking", json!({"label":"思考","options":options}))
    } else {
        ("reasoningEffort", json!({"label":"推理强度","options":options}))
    }
}

// Do not replace a custom selector or recreate one the user removed.
fn update_reasoning(params: &mut Value, next: Option<&Reasoning>, previous: Option<&Reasoning>) -> bool {
    if next == previous || !params.is_object() {
        return false;
    }
    let controls = &params["model_controls"];
    if !controls.is_null() && !controls.is_object() {
        return false;
    }
    let old = previous.map(reasoning_control);
    for key in ["thinking", "reasoningEffort"] {
        let expected = old.as_ref().filter(|(name, _)| *name == key).map(|(_, value)| value);
        if controls.get(key) != expected {
            return false;
        }
    }
    if let Some((key, _)) = old {
        params["model_controls"].as_object_mut().unwrap().remove(key);
    }
    if let Some((key, control)) = next.map(reasoning_control) {
        params["model_controls"][key] = control;
    }
    true
}

// Open WebUI 0.13 stores production model settings and immutable historical
// snapshots separately. Keep both changes inside the same SQLite transaction.
fn sync_models(
    tx: &Connection,
    url: &str,
    save: bool,
    models: &BTreeMap<String, ClientModel>,
    desired: &Thresholds,
    last: &mut WebSettings,
    result: &mut Value,
) -> Result<&'static str> {
    let config = |key: &str| -> Result<Value> {
        let text: Option<String> = tx.query_row("SELECT CAST(value AS TEXT) FROM config WHERE key=?", [key], |r| r.get(0)).optional()?;
        Ok(serde_json::from_str(text.as_deref().unwrap_or("null"))?)
    };
    let enabled = config("chat.context_compaction.enable")? == true;
    let cap = config("chat.context_compaction.token_cap")?
        .as_u64()
        .filter(|&n| n > 0)
        .or(config("chat.context_compaction.token_threshold")?.as_u64().filter(|&n| n > 0))
        .unwrap_or(80000);
    result["cap"] = json!(if enabled { cap } else { 0 });
    if !tx.table_exists(None, "model")? || !tx.table_exists(None, "model_history")? {
        return Ok(if desired.is_empty() { "current" } else { "manual" });
    }
    let urls = config("openai.api_base_urls")?;
    let Some(index) = urls.as_array().and_then(|items| items.iter().position(|u| u.as_str().is_some_and(|s| same_endpoint(s, url)))) else {
        return Ok("modified");
    };
    let options = config("openai.api_configs")?;
    let entry = options.get(index.to_string()).unwrap_or(&options[urls[index].as_str().unwrap()]);
    let prefix = entry["prefix_id"].as_str().unwrap_or_default();
    let allowed = entry["model_ids"].as_array().filter(|list| !list.is_empty());
    let mut actual = Thresholds::new();
    let mut state = "current";
    // A global, unprefixed row may belong to another provider.
    let unique = !prefix.is_empty() || urls.as_array().is_some_and(|items| items.len() == 1);
    for (id, model) in models {
        let target = desired.get(id).copied();
        let previous = last.reasoning.get(id);
        let next = model.reasoning.as_ref();
        if allowed.is_some_and(|list| !list.iter().any(|v| v == id)) {
            if target.is_some() {
                return Ok("manual");
            }
            continue;
        }
        // A host threshold is a suggestion. An incompatible WebUI policy or
        // a hand-edited value must not prevent the reasoning menu from syncing.
        let inherited = target.is_none() && model.remote_threshold.is_some();
        let mut target = target.or_else(|| model.remote_threshold.filter(|&n| unique && enabled && n <= cap));
        let model_id = if prefix.is_empty() { id.clone() } else { format!("{prefix}.{id}") };
        let existing = tx
            .query_row("SELECT name,params,meta,user_id,version_id,base_model_id,is_active FROM model WHERE id=?", [&model_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            })
            .optional()?;
        let create = existing.is_none();
        let new_threshold = target.is_some() && !last.thresholds.contains_key(id);
        let new_control = unique && next.is_some() && previous.is_none() && target.is_none();
        let (name, mut params, mut meta, owner, parent) = match existing {
            Some((name, params, meta, owner, parent, None, true)) => (
                name,
                serde_json::from_str::<Value>(params.as_deref().unwrap_or("{}"))?,
                serde_json::from_str::<Value>(meta.as_deref().unwrap_or("{}"))?,
                owner,
                parent,
            ),
            None if new_threshold || new_control => {
                // Only create a base model when the owner and connection are unambiguous.
                if !unique {
                    return Ok("manual");
                }
                let owner = tx
                    .query_row("SELECT id FROM user WHERE role='admin' AND (SELECT count(*) FROM user)=1", [], |r| r.get(0))
                    .optional()?;
                (model_id.clone(), json!({}), json!({}), owner, None)
            }
            _ if target.is_some() && !inherited => return Ok("modified"),
            _ => continue,
        };
        let current = params["compact_token_threshold"].as_u64();
        if inherited && (owner.is_none() || current != last.thresholds.get(id).copied()) {
            target = None;
        }
        if let Some(value) = current {
            actual.insert(id.clone(), value);
        }
        if let Some(value) = target {
            if !enabled || value > cap {
                return Ok("limited");
            }
            if current != target && last.thresholds.contains_key(id) && last.thresholds.get(id).copied() != current {
                return Ok("modified");
            }
            last.thresholds.insert(id.clone(), value);
        }
        let threshold_changed = target.is_some() && current != target;
        let controls_changed = unique && owner.is_some() && update_reasoning(&mut params, next, previous);
        if !threshold_changed && !controls_changed {
            continue;
        }
        let Some(owner) = owner else {
            return Ok("manual");
        };
        if !params.is_object() || !meta.is_object() {
            return Ok("manual");
        }
        if !save {
            state = "outdated";
            continue;
        }
        if let Some(value) = target {
            params["compact_token_threshold"] = json!(value);
            actual.insert(id.clone(), value);
        }
        let version = uuid::Uuid::new_v4().to_string();
        let fields = meta.as_object_mut().unwrap();
        fields.remove("hidden");
        fields.remove("chat_variables_schema");
        let snapshot = json!({"name":name,"base_model_id":null,"params":params,"meta":meta});
        tx.execute(
            "INSERT INTO model_history(id,model_id,parent_id,snapshot,user_id,commit_message,created_at)
            VALUES(?1,?2,?3,?4,?5,'Local Model Manager',unixepoch())",
            params![version, model_id, parent, snapshot.to_string(), owner],
        )?;
        if create {
            tx.execute(
                "INSERT INTO model(id,user_id,name,params,meta,version_id,is_active,created_at,updated_at)
              VALUES(?1,?2,?3,?4,'{}',?5,1,unixepoch(),unixepoch())",
                params![model_id, owner, name, params.to_string(), version],
            )?;
        } else if tx.execute(
            "UPDATE model SET params=?1,version_id=?2,updated_at=unixepoch() WHERE id=?3 AND version_id IS ?4",
            params![params.to_string(), version, model_id, parent],
        )? != 1
        {
            return Ok("modified");
        }
        if controls_changed {
            if let Some(reasoning) = next {
                last.reasoning.insert(id.clone(), reasoning.clone());
            } else {
                last.reasoning.remove(id);
            }
        }
    }
    result["thresholds"] = json!(actual);
    Ok(state)
}

pub(crate) fn validate_database(path: &Path) -> Result<()> {
    anyhow::ensure!(path.is_absolute() && path.is_file() && !path.is_symlink(), "invalid database path");
    let db = open_database(path, false)?;
    anyhow::ensure!(supported_schema(&db)?, "unsupported Open WebUI database");
    Ok(())
}

fn supported_schema(db: &Connection) -> rusqlite::Result<bool> {
    Ok(db.table_exists(None, "config")?
        && db.table_exists(None, "chat")?
        && db.table_exists(None, "user")?
        && db.column_exists(None, "config", "key")?
        && db.column_exists(None, "config", "value")?
        && db.column_exists(None, "config", "updated_at")?)
}

fn sync_address(tx: &Connection, url: &str, key: Option<&str>, save: bool, previous: Option<&str>) -> Result<&'static str> {
    if !supported_schema(tx)? {
        return Ok("manual");
    }
    let mut config = Map::new();
    {
        let mut stmt = tx.prepare(
            "SELECT key, value FROM config WHERE key IN ('openai.enable','openai.api_base_urls','openai.api_keys','openai.api_configs')",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let Ok(value) = serde_json::from_str::<Value>(&row.get::<_, String>(1)?) else { return Ok("manual") };
            if config.insert(row.get(0)?, value).is_some() {
                return Ok("manual");
            }
        }
    }
    if config.get("openai.enable") == Some(&Value::Bool(false)) {
        return Ok("disabled");
    }
    if config.get("openai.enable") != Some(&Value::Bool(true)) {
        return Ok("manual");
    }
    let original = config.clone();
    let (Some(Value::Array(mut urls)), Some(Value::Array(mut keys)), Some(Value::Object(mut options))) =
        (config.remove("openai.api_base_urls"), config.remove("openai.api_keys"), config.remove("openai.api_configs"))
    else {
        return Ok("manual");
    };
    if !urls.iter().all(Value::is_string) || !keys.iter().all(Value::is_string) || keys.len() > urls.len() {
        return Ok("manual");
    }

    let matches: Vec<usize> = urls
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            let base = v.as_str()?;
            (same_endpoint(base, url) || previous.is_some_and(|old| same_endpoint(base, old))).then_some(i)
        })
        .collect();
    let (idx, state) = match matches.as_slice() {
        [] if previous.is_some() => return Ok("modified"),
        [] => (urls.len(), "missing"),
        [i] => (*i, "outdated"),
        _ => return Ok("manual"),
    };
    let index = idx.to_string();
    if idx == urls.len() {
        if options.contains_key(&index) {
            return Ok("manual");
        }
        options.insert(index, json!({"enable": true,"connection_type":"local","auth_type":"bearer","model_ids":[]}));
        urls.push(json!(url));
    } else {
        let entry = options.get(&index).or_else(|| options.get(urls[idx].as_str().unwrap()));
        if entry.is_some_and(|v| !v.is_object() || v.get("enable").is_some_and(|enabled| enabled != true)) {
            return Ok("disabled");
        }
        if key.is_some() && entry.and_then(|v| v["auth_type"].as_str()).is_some_and(|kind| kind != "bearer") {
            return Ok("manual");
        }
        let same_url = same_endpoint(urls[idx].as_str().unwrap(), url);
        let same_key = key.is_none_or(|k| keys.get(idx).and_then(Value::as_str) == Some(k));
        if same_url && same_key {
            return Ok("current");
        }
        // Do not move another credential to a new endpoint or silently replace an edited key.
        if !same_url
            && (options.contains_key(urls[idx].as_str().unwrap())
                || (key.is_none() && keys.get(idx).and_then(Value::as_str).is_some_and(|k| !k.is_empty() && k != "local")))
        {
            return Ok("manual");
        }
        if !same_key && previous.is_some() {
            return Ok("modified");
        }
        if !same_url {
            urls[idx] = json!(url);
        }
    }
    if !save {
        return Ok(state);
    }
    keys.resize(urls.len(), json!(""));
    if let Some(key) = key {
        keys[idx] = json!(key);
    }
    for (name, value) in [
        ("openai.api_base_urls", Value::Array(urls)),
        ("openai.api_keys", Value::Array(keys)),
        ("openai.api_configs", Value::Object(options)),
    ] {
        if original.get(name) == Some(&value) {
            continue;
        }
        if tx.execute("UPDATE config SET value=?1, updated_at=unixepoch() WHERE key=?2", params![value.to_string(), name])? != 1 {
            return Ok("manual");
        }
    }
    Ok("current")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENABLE: Action = Action::Apply { target: None, enable: true };

    fn sync(path: &Path, url: &str, key: Option<&str>, action: Action, previous: Option<&str>) -> Result<&'static str> {
        let save = action != Action::Preview;
        let mut db = open_database(path, save)?;
        let tx = db.transaction()?;
        let state = sync_address(&tx, url, key, save, previous)?;
        if state == "current" {
            tx.commit()?;
        }
        Ok(state)
    }

    #[test]
    fn desktop_prefers_its_active_data_location_over_an_old_database() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Open WebUI");
        let install = dir.path().join("runtime");
        let custom = dir.path().join("数据库");
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data/webui.db"), b"old").unwrap();
        for (config, expected) in [
            (json!({"installDir":install}), install.join("data/webui.db")),
            (json!({"installDir":install,"dataDir":custom}), custom.join("webui.db")),
        ] {
            std::fs::write(root.join("config.json"), config.to_string()).unwrap();
            let mut found = Discovery::default();
            found.scan(dir.path());
            assert!(found.installed);
            assert_eq!(found.paths, std::slice::from_ref(&expected));
            assert!(validate_database(&expected).is_err());
            assert!(!expected.exists());
        }
        assert!(validate_database(&root.join("data/webui.db")).is_err());
    }

    #[test]
    fn reasoning_updates_only_the_unchanged_generated_menu() {
        let toggle = Reasoning::from_template("{{ enable_thinking }}", None);
        let effort = Reasoning::from_template("{% if reasoning_effort not in ['low', 'high'] %}", None);
        let mut params = json!({"temperature":0.5,"model_controls":{"other":{}}});
        assert!(update_reasoning(&mut params, toggle.as_ref(), None));
        assert!(update_reasoning(&mut params, effort.as_ref(), toggle.as_ref()));
        assert_eq!(params["model_controls"]["reasoningEffort"]["options"]["low"]["params"], json!({"reasoning_effort":"low"}));
        assert!(params["model_controls"].get("thinking").is_none());
        assert_eq!(params["temperature"], 0.5);
        assert_eq!(params["model_controls"]["other"], json!({}));
        params["model_controls"]["reasoningEffort"]["label"] = json!("Custom");
        assert!(!update_reasoning(&mut params, toggle.as_ref(), effort.as_ref()));
        assert!(!update_reasoning(&mut params, toggle.as_ref(), None));
        assert_eq!(params["model_controls"]["reasoningEffort"]["label"], "Custom");
    }

    #[test]
    fn threshold_is_versioned_and_does_not_overwrite_manual_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(r#"CREATE TABLE config(key TEXT PRIMARY KEY, value JSON NOT NULL, updated_at INTEGER);
          CREATE TABLE user(id TEXT,role TEXT);
          CREATE TABLE chat(id TEXT);
          CREATE TABLE model(id TEXT PRIMARY KEY,user_id TEXT,name TEXT,base_model_id TEXT,params TEXT,
              meta TEXT,version_id TEXT,is_active INTEGER,created_at INTEGER,updated_at INTEGER);
          CREATE TABLE model_history(id TEXT PRIMARY KEY,model_id TEXT,parent_id TEXT,snapshot JSON,user_id TEXT,commit_message TEXT,created_at INTEGER);
          INSERT INTO user VALUES('user','admin');
          INSERT INTO config VALUES ('openai.enable','true',1),('openai.api_base_urls','[]',1),
            ('openai.api_keys','[]',1),('openai.api_configs','{}',1),
            ('chat.context_compaction.enable','true',1),('chat.context_compaction.token_cap',61440,1);"#).unwrap();
        let cfg = AppConfig { open_webui_db: Some(path), ..Default::default() };
        let models = BTreeMap::from([("model".to_string(), ClientModel { name: "model".into(), ..Default::default() })]);
        let target = Thresholds::from([("model".to_string(), 32000)]);
        let empty = Thresholds::new();
        let high = Thresholds::from([("model".to_string(), 65000)]);
        let apply = |next: &Thresholds, old: &Thresholds| {
            configure(&cfg, ENABLE, None, &models, next, &mut WebSettings { thresholds: old.clone(), ..Default::default() }).unwrap()
        };
        assert_eq!(apply(&high, &empty)["state"], "limited");
        let urls: String = db.query_row("SELECT value FROM config WHERE key='openai.api_base_urls'", [], |r| r.get(0)).unwrap();
        assert_eq!(urls, "[]");
        assert_eq!(apply(&target, &empty)["state"], "current");
        assert_eq!(apply(&target, &target)["state"], "current");
        let count: i32 = db.query_row("SELECT count(*) FROM model_history", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
        db.execute("UPDATE model SET params='{}'", []).unwrap();
        assert_eq!(apply(&target, &target)["state"], "modified");
    }

    #[test]
    fn link_only_changes_its_own_connection_and_respects_later_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE config(key TEXT PRIMARY KEY, value JSON NOT NULL, updated_at INTEGER);
            CREATE TABLE chat(id TEXT);
            CREATE TABLE user(id TEXT);
            INSERT INTO config VALUES
            ('openai.enable','true',1),
            ('openai.api_base_urls','["https://other"]',1),
            ('openai.api_keys','["other-key"]',1),
            ('openai.api_configs','{"0":{"tags":["keep"]}}',1);"#,
        )
        .unwrap();
        let read = |key: &str| {
            let raw: String = db.query_row("SELECT value FROM config WHERE key=?", [key], |row| row.get(0)).unwrap();
            serde_json::from_str::<Value>(&raw).unwrap()
        };
        let first = "http://127.0.0.1:11500/v1";
        let next = "http://127.0.0.1:11501/v1";
        let key = Some("test-key");
        assert_eq!(sync(&path, first, key, Action::Preview, None).unwrap(), "missing");
        assert_eq!(read("openai.api_keys"), json!(["other-key"]));
        assert_eq!(sync(&path, first, key, ENABLE, None).unwrap(), "current");
        assert_eq!(read("openai.api_keys"), json!(["other-key", "test-key"]));
        assert_eq!(read("openai.api_configs")["0"], json!({"tags":["keep"]}));
        db.execute(
            "UPDATE config SET value=? WHERE key='openai.api_base_urls'",
            [json!(["https://other", format!(" {first}/")]).to_string()],
        )
        .unwrap();
        assert_eq!(sync(&path, first, key, Action::Refresh, Some(first)).unwrap(), "current");
        assert_eq!(read("openai.api_base_urls")[1], format!(" {first}/"));
        assert_eq!(sync(&path, next, key, Action::Refresh, Some(first)).unwrap(), "current");
        assert_eq!(read("openai.api_base_urls"), json!(["https://other", next]));
        assert_eq!(sync(&path, next, Some("changed"), Action::Refresh, Some(next)).unwrap(), "modified");
        assert_eq!(read("openai.api_keys"), json!(["other-key", "test-key"]));
        db.execute("UPDATE config SET value='[]' WHERE key IN ('openai.api_base_urls','openai.api_keys')", []).unwrap();
        assert_eq!(sync(&path, next, key, Action::Refresh, Some(next)).unwrap(), "modified");
        db.execute("UPDATE config SET value='false' WHERE key='openai.enable'", []).unwrap();
        assert_eq!(sync(&path, next, key, ENABLE, None).unwrap(), "disabled");
    }
}
