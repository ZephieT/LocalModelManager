//! OpenCode 2 reads an explicit model list from its global provider configuration.
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};

use crate::clients::{Link, Thresholds};
use crate::config::AppConfig;
use crate::Manager;

const PACKAGE: &str = "@opencode/ai/providers/openai-compatible";
const NAME: &str = "Local Model Manager";

fn config_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|p| p.join(".config")))
        .context("cannot find the OpenCode configuration directory")?;
    Ok(base.join("opencode"))
}

fn provider(cfg: &AppConfig, models: Map<String, Value>) -> Value {
    let url = cfg.local_openai_url();
    let mut p = json!({"name": NAME, "package": PACKAGE, "settings": {"baseURL": url}, "models": models});
    if cfg.api_key.as_deref().is_some_and(|key| !key.is_empty()) {
        // Do not copy the gateway key into a preview, the clipboard or another config file.
        p["env"] = json!(["LMM_API_KEY"]);
    } else {
        p["settings"]["apiKey"] = json!("local");
    }
    p
}

pub async fn configure(mgr: &Manager, cfg: &AppConfig, save: bool, previous: Option<&Link>, thresholds: &Thresholds) -> Result<Value> {
    let mut models = Map::new();
    for (id, _) in mgr.servable_models().await {
        let mut model = json!({"capabilities":{"tools":true}});
        let instance = mgr.instances.read().await.get(&id).cloned();
        let context = if let Some(i) = instance {
            i.monitor.engine_context().flatten().or(i.context)
        } else {
            let params = mgr.effective_params(&id, None).await;
            mgr.plan_launch(&id, &params, 0).await.ok().and_then(|(spec, _, _)| spec.context)
        };
        if let Some(size) = context.filter(|&size| size > 0) {
            model["limit"] = json!({"context":size});
        }
        let name = mgr.entry(&id).await.map(|entry| entry.display_name).unwrap_or_else(|| id.clone());
        // OpenCode expands file and environment references inside configuration strings.
        anyhow::ensure!(!id.contains('{') && !name.contains('{'), "model contains an unsupported configuration placeholder");
        model["name"] = json!(name);
        models.insert(id, model);
    }
    let mut spec = provider(cfg, models);
    let mut caps = Thresholds::new();
    let dir = config_dir()?;
    let path = dir.join("opencode.json");
    let state = if previous.is_some_and(|link| link.path != path || link.provider.is_none()) {
        "modified"
    } else {
        sync(&path, &mut spec, save, previous.and_then(|link| link.provider.as_ref()), thresholds, &mut caps)?
    };
    Ok(json!({"path":path,"state":state,"thresholds": thresholds,"caps":caps,"config":{"providers":{"lmm":spec}}}))
}

// OpenCode 2.5 uses min(input, context) minus a buffer shared by all
// providers. Search each monotonic interval separately: the default reserve
// changes at 32k and an explicit reserve is ignored for smaller windows.
fn input_window(context: u64, target: u64, buffer: &Value) -> (u64, Option<u64>) {
    let fixed = buffer.as_u64();
    let percent = buffer.as_str().and_then(|s| s.strip_suffix('%')).and_then(|s| s.parse::<f64>().ok());
    let trigger = |size: u64| {
        let reserved = percent.map(|pct| (size as f64 * pct / 100.0).round() as u64).or(fixed);
        let default = ((size as f64 * 0.15).floor() as u64).max(if size >= 32000 { 16000 } else { 0 });
        size - reserved.filter(|&n| n < size).unwrap_or(default)
    };
    let mut maximum = 0;
    let mut window = None;
    let mut ends = [31999.min(context), fixed.unwrap_or(0).min(context), context];
    ends.sort_unstable();
    let mut start = 1;
    for end in ends {
        if end < start {
            continue;
        }
        maximum = maximum.max(trigger(end));
        if target > 0 && target >= trigger(start) && target <= trigger(end) {
            let mut lo = start;
            let mut hi = end;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if trigger(mid) <= target {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if trigger(lo) == target {
                window = Some(lo);
            }
        }
        start = end + 1;
    }
    (maximum, window)
}

// Only the generated provider is returned to the UI. Other settings may contain credentials.
fn sync(
    path: &Path,
    spec: &mut Value,
    save: bool,
    previous: Option<&Value>,
    thresholds: &Thresholds,
    caps: &mut Thresholds,
) -> Result<&'static str> {
    if spec["models"].as_object().is_none_or(Map::is_empty) {
        return Ok("empty");
    }
    if path.with_extension("jsonc").try_exists()? || path.is_symlink() {
        return Ok("manual");
    }
    let original = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut root = match &original {
        Some(bytes) => match serde_json::from_slice::<Value>(bytes) {
            Ok(value) if value.is_object() => value,
            _ => return Ok("manual"),
        },
        None => json!({"$schema":"https://opencode.ai/config.json"}),
    };
    if root.get("provider").is_some() || root.get("providers").is_some_and(|v| !v.is_object()) {
        return Ok("manual");
    }
    let policy = &root["compaction"];
    let buffer = policy.get("buffer").unwrap_or(&policy["reserved"]);
    let mut blocked = false;
    for (id, model) in spec["models"].as_object_mut().unwrap() {
        let target = thresholds.get(id).copied().unwrap_or_default();
        let context = model["limit"]["context"].as_u64().unwrap_or(0);
        let (cap, input) = input_window(context, target, buffer);
        caps.insert(id.clone(), if policy["auto"] == false { 0 } else { cap });
        if target == 0 {
            continue;
        }
        match input {
            Some(size) if policy["auto"] != false => model["limit"]["input"] = json!(size),
            _ => blocked = true,
        }
    }
    if blocked {
        return Ok("limited");
    }
    let current = root["providers"].get("lmm");
    if previous.is_some() && current != previous && current != Some(spec) {
        return Ok("modified");
    }
    let state = match current {
        Some(old) if old == spec => return Ok("current"),
        Some(old) if old["name"] == NAME && old["package"] == PACKAGE => "outdated",
        Some(_) => return Ok("manual"),
        None => "missing",
    };
    if !save {
        return Ok(state);
    }

    root["providers"]["lmm"] = spec.clone();
    let dir = path.parent().context("missing OpenCode directory")?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut temp, &root)?;
    writeln!(temp)?;
    temp.as_file().sync_all()?;
    // A manual override can appear between preview and commit.
    if path.with_extension("jsonc").try_exists()? || path.is_symlink() {
        return Ok("manual");
    }
    if let Some(bytes) = original {
        anyhow::ensure!(std::fs::read(path)? == bytes, "OpenCode settings changed, refresh and retry");
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok("current")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync(path: &Path, spec: &Value, save: bool, previous: Option<&Value>) -> Result<&'static str> {
        super::sync(path, &mut spec.clone(), save, previous, &Thresholds::new(), &mut Thresholds::new())
    }

    #[test]
    fn compaction_respects_per_model_context_and_shared_reserve() {
        assert_eq!(input_window(51200, 32000, &Value::Null), (35200, Some(48000)));
        assert_eq!(input_window(81920, 56000, &Value::Null), (65920, Some(72000)));
        assert_eq!(input_window(51200, 36000, &Value::Null).1, None);
        assert_eq!(input_window(32000, 25000, &Value::Null).1, Some(29411));
        assert_eq!(input_window(81920, 56000, &json!("20%")).1, Some(70000));
        assert_eq!(input_window(51200, 32000, &json!(8000)).1, Some(40000));
    }

    #[test]
    fn merge_preserves_other_providers_and_keeps_credentials_out_of_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        let old = json!({"model":"other/default","providers":{"other":{"name":"other"}}});
        std::fs::write(&path, old.to_string()).unwrap();
        let cfg = AppConfig { bind: "0.0.0.0".into(), gateway_port: 12345, api_key: Some("private-key".into()), ..Default::default() };
        let mut spec = provider(&cfg, Map::from_iter([("first".into(), json!({}))]));
        assert_eq!(sync(&path, &spec, false, None).unwrap(), "missing");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old.to_string());
        assert_eq!(sync(&path, &spec, true, None).unwrap(), "current");
        let saved = spec.clone();
        spec["models"] = json!({"second":{}});
        assert_eq!(sync(&path, &spec, true, Some(&json!({"different":true}))).unwrap(), "modified");
        assert_eq!(sync(&path, &spec, false, None).unwrap(), "outdated");
        assert_eq!(sync(&path, &spec, true, Some(&saved)).unwrap(), "current");
        let data = std::fs::read_to_string(&path).unwrap();
        assert!(!data.contains("private-key"));
        let value: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(value["providers"]["lmm"]["settings"]["baseURL"], "http://127.0.0.1:12345/v1");
        assert_eq!(value["providers"]["lmm"], spec);
        assert_eq!(value["providers"]["other"], old["providers"]["other"]);
        assert_eq!(value["model"], old["model"]);
    }

    #[test]
    fn refuses_to_clobber_manual_settings_or_clear_the_last_model_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        let spec = provider(&AppConfig::default(), Map::from_iter([("test".into(), json!({}))]));
        assert_eq!(sync(&path, &spec, true, None).unwrap(), "current");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(sync(&path, &provider(&AppConfig::default(), Map::new()), true, None).unwrap(), "empty");
        assert_eq!(bytes, std::fs::read(&path).unwrap());
        for manual in [r#"{"providers":{"lmm":{"name":"Custom"}}}"#, "{/* keep comments */}", r#"{"provider":{}}"#] {
            std::fs::write(&path, manual).unwrap();
            assert_eq!(sync(&path, &spec, true, None).unwrap(), "manual");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), manual);
        }
    }
}
