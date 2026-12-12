//! OpenCode 2 reads an explicit model list from its global provider configuration.
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};

use crate::clients::{ClientModel, Link, Thresholds};
use crate::config::AppConfig;

const PACKAGE: &str = "@opencode/ai/providers/openai-compatible";
const NAME: &str = "Local Model Manager";

// The exported plugin is identical on every host. Only OpenCode on the
// receiving computer should store the connection address and sharing key.
pub(crate) fn export_plugin() -> Result<PathBuf> {
    const PLUGIN: &[u8] = include_bytes!("../../../tools/opencode/lmm-remote.js");
    let downloads = dirs::download_dir().or_else(|| dirs::home_dir().map(|p| p.join("Downloads"))).context("cannot find Downloads")?;
    let dir = downloads.join(format!("{NAME} {}", env!("CARGO_PKG_VERSION")));
    std::fs::create_dir_all(&dir)?;
    anyhow::ensure!(!dir.is_symlink(), "unexpected plugin directory");
    let path = dir.join("lmm-remote.js");
    if path.is_file() && !path.is_symlink() && std::fs::metadata(&path)?.len() == PLUGIN.len() as u64 && std::fs::read(&path)? == PLUGIN {
        return Ok(path);
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(PLUGIN)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&path)?;
    Ok(path)
}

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

fn model_config(available: BTreeMap<String, ClientModel>) -> Result<Map<String, Value>> {
    let mut models = Map::new();
    for (id, ClientModel { name, context, vision, explicit_variants, reasoning, .. }) in available {
        let mut model = json!({"capabilities":{"tools":true}});
        if let Some(vision) = vision {
            model["capabilities"]["input"] = if vision { json!(["text", "image"]) } else { json!(["text"]) };
        }
        if let Some(reasoning) = reasoning {
            // Explicit bodies preserve template switches and nonstandard efforts
            // such as Qwen4's "off" with the OpenAI-compatible package.
            model["capabilities"]["reasoning"] = json!({"supported":true});
            model["variants"] = reasoning.options().map(|(id, body)| json!({ "id":id, "body":body })).collect();
        } else if explicit_variants {
            // Omitting variants makes OpenCode 2.5 invent low/medium/high.
            model["variants"] = json!([]);
        }
        if let Some(size) = context.filter(|&size| size > 0) {
            model["limit"] = json!({"context":size});
        }
        // OpenCode expands file and environment references inside configuration strings.
        anyhow::ensure!(!id.contains('{') && !name.contains('{'), "model contains an unsupported configuration placeholder");
        model["name"] = json!(name);
        models.insert(id, model);
    }
    Ok(models)
}

pub fn configure(
    available: BTreeMap<String, ClientModel>,
    cfg: &AppConfig,
    save: bool,
    previous: Option<&Link>,
    thresholds: &Thresholds,
) -> Result<Value> {
    let inherited: Thresholds = available.iter().filter_map(|(id, m)| Some((id.clone(), m.remote_threshold?))).collect();
    let mut spec = provider(cfg, model_config(available)?);
    let mut caps = Thresholds::new();
    let dir = config_dir()?;
    let path = dir.join("opencode.json");
    let state = if previous.is_some_and(|link| link.path != path || link.provider.is_none()) {
        "modified"
    } else if spec["models"].as_object().is_some_and(Map::is_empty) && !previous.is_some_and(|link| link.shared_models) {
        "empty"
    } else {
        sync(&path, &mut spec, save, previous.and_then(|link| link.provider.as_ref()), thresholds, &inherited, &mut caps)?
    };
    Ok(
        json!({"path":path,"state":state,"thresholds":thresholds,"remote_thresholds":inherited,"caps":caps,"config":{"providers":{"lmm":spec}}}),
    )
}

// OpenCode 2.5 uses min(input, context) minus a buffer shared by all
// providers. Search each monotonic interval separately: the default reserve
// changes at 32k and an explicit reserve is ignored for smaller windows.
pub(crate) fn input_window(context: u64, target: u64, buffer: &Value) -> (u64, Option<u64>) {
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
    inherited: &Thresholds,
    caps: &mut Thresholds,
) -> Result<&'static str> {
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
        let target = thresholds.get(id).or_else(|| inherited.get(id)).copied().unwrap_or_default();
        let context = model["limit"]["context"].as_u64().unwrap_or(0);
        let (cap, input) = input_window(context, target, buffer);
        caps.insert(id.clone(), if policy["auto"] == false { 0 } else { cap });
        if target == 0 {
            continue;
        }
        match input {
            Some(size) if policy["auto"] != false => model["limit"]["input"] = json!(size),
            _ if thresholds.contains_key(id) => blocked = true,
            _ => {} // Respect local compaction policy even when a remote host suggests a threshold.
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
        super::sync(path, &mut spec.clone(), save, previous, &Thresholds::new(), &Thresholds::new(), &mut Thresholds::new())
    }

    #[test]
    fn variants_are_specific_to_the_template_and_do_not_override_defaults() {
        let model = |template| ClientModel {
            name: "Test".into(),
            context: Some(51200),
            vision: None,
            explicit_variants: true,
            remote_threshold: None,
            reasoning: crate::reasoning::Reasoning::from_template(template, None),
        };
        let qwen = "{%- if enable_thinking and reasoning_effort not in ('xhigh', 'high', 'low', 'off') -%}";
        let models = model_config(BTreeMap::from([
            ("qwen".into(), model(qwen)),
            ("gemma".into(), model("{% if enable_thinking is defined and enable_thinking %}")),
            ("plain".into(), model("{# enable_thinking #}{{ message.content }}")),
        ]))
        .unwrap();
        let variants = models["qwen"]["variants"].as_array().unwrap();
        assert_eq!(variants.iter().map(|v| v["id"].as_str().unwrap()).collect::<Vec<_>>(), ["off", "low", "high", "xhigh"]);
        assert_eq!(variants[0]["body"], json!({"reasoning_effort":"off","chat_template_kwargs":{"enable_thinking":false}}));
        assert_eq!(variants[3]["body"], json!({"reasoning_effort":"xhigh","chat_template_kwargs":{"enable_thinking":true}}));
        assert!(models["qwen"].get("body").is_none());
        assert_eq!(
            models["gemma"]["variants"],
            json!([
                {"id":"off","body":{"chat_template_kwargs":{"enable_thinking":false}}},
                {"id":"on","body":{"chat_template_kwargs":{"enable_thinking":true}}}
            ])
        );
        assert_eq!(models["plain"], json!({"name":"Test","capabilities":{"tools":true},"limit":{"context":51200},"variants":[]}));
    }

    #[test]
    fn remote_metadata_cannot_supply_opencode_settings_or_unlisted_efforts() {
        let mut row = json!({
            "id":"shared", "max_input_tokens":8192, "supports_vision":true,
            "lmm":{
                "name":"{file:example}", "threshold":9000, "settings":{"baseURL":"other"},
                "reasoning":{"toggle":true,"levels":["low","high"],"default":"other","body":{"ignored":true}}
            }
        });
        let model = ClientModel::remote(&row).unwrap();
        assert_eq!(model.name, "shared");
        assert!(model.remote_threshold.is_none());
        assert!(model.reasoning.as_ref().unwrap().ollama_thinking().is_none());
        let models = model_config(BTreeMap::from([("shared".into(), model)])).unwrap();
        assert!(models["shared"].get("settings").is_none());
        assert_eq!(models["shared"]["capabilities"]["input"], json!(["text", "image"]));
        assert_eq!(
            models["shared"]["variants"][1]["body"],
            json!({"reasoning_effort":"high","chat_template_kwargs":{"enable_thinking":true}})
        );
        row["lmm"]["reasoning"]["levels"] = json!(["low", "other"]);
        assert!(ClientModel::remote(&row).unwrap().reasoning.is_none());
        row["id"] = json!("{env:VARIABLE}");
        assert!(ClientModel::remote(&row).is_none());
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
    fn refuses_to_clobber_manual_settings_when_sharing_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        let spec = provider(&AppConfig::default(), Map::from_iter([("test".into(), json!({}))]));
        assert_eq!(sync(&path, &spec, true, None).unwrap(), "current");
        let empty = provider(&AppConfig::default(), Map::new());
        assert_eq!(sync(&path, &empty, true, Some(&spec)).unwrap(), "current");
        assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap()["providers"]["lmm"], empty);
        for manual in [r#"{"providers":{"lmm":{"name":"Custom"}}}"#, "{/* keep comments */}", r#"{"provider":{}}"#] {
            std::fs::write(&path, manual).unwrap();
            assert!(matches!(sync(&path, &empty, true, Some(&spec)).unwrap(), "manual" | "modified"));
            assert_eq!(sync(&path, &spec, true, None).unwrap(), "manual");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), manual);
        }
    }
}
