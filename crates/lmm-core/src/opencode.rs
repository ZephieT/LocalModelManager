//! OpenCode 2 reads an explicit model list from its global provider configuration.
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use jsonc_parser::{ast, common::Ranged, parse_to_ast, ParseOptions};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::clients::{Action, ClientModel, Link, Thresholds};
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

pub(crate) fn config_dir() -> Result<PathBuf> {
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
    for (id, ClientModel { name, context, vision, tools, explicit_variants, reasoning, .. }) in available {
        let mut model = json!({"capabilities":{"tools":tools != Some(false)}});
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
    action: &Action,
    previous: Option<&Link>,
    thresholds: &Thresholds,
) -> Result<Value> {
    let inherited: Thresholds = available.iter().filter_map(|(id, m)| Some((id.clone(), m.remote_threshold?))).collect();
    let mut spec = provider(cfg, model_config(available)?);
    let dir = config_dir()?;
    let jsonc = dir.join("opencode.jsonc");
    let path = if jsonc.is_symlink() || jsonc.try_exists()? { jsonc } else { dir.join("opencode.json") };
    let mut info = json!({"path":path,"thresholds":thresholds,"remote_thresholds":inherited,"caps":{}});
    let state = if action.target_changed(&path) || previous.is_some_and(|link| link.path != path || link.provider.is_none()) {
        "modified"
    } else if spec["models"].as_object().is_some_and(Map::is_empty) && !previous.is_some_and(|link| link.shared_models) {
        "empty"
    } else {
        sync(&path, &mut spec, action, previous.and_then(|link| link.provider.as_ref()), thresholds, &inherited, &mut info)?
    };
    info["state"] = if matches!(state, "missing" | "empty") && previous.is_none() && !dir.try_exists()? && !installed() {
        json!("not_detected")
    } else {
        json!(state)
    };
    info["config"] = json!({"providers":{"lmm":spec}});
    Ok(info)
}

fn installed() -> bool {
    if crate::engine::find_executable("opencode", &[], None).is_some() {
        return true;
    }
    #[cfg(windows)]
    if dirs::data_local_dir().is_some_and(|dir| dir.join("Programs/OpenCode/OpenCode.exe").is_file()) {
        return true;
    }
    #[cfg(target_os = "macos")]
    if Path::new("/Applications/OpenCode.app").is_dir() {
        return true;
    }
    dirs::home_dir().is_some_and(|home| home.join(".local/share/opencode").is_dir() || home.join(".opencode/bin").is_dir())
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

// Replace one value or insert a first property. Leave all bytes outside the
// managed entry intact, including the BOM, comments, trailing commas and CRLF.
fn merge(text: &str, root: &ast::Object, spec: &Value) -> Result<String> {
    let providers = root.get_object("providers");
    let parent = providers.unwrap_or(root);
    let existing = providers.and_then(|obj| obj.get("lmm"));
    let indent = if providers.is_some() { "    " } else { "  " };
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let value = if providers.is_some() { serde_json::to_string_pretty(spec)? } else { serde_json::to_string_pretty(&json!({"lmm":spec}))? };
    let value = value.replace('\n', &format!("{newline}{indent}"));
    let mut output = text.to_owned();
    if let Some(prop) = existing {
        output.replace_range(prop.value.start()..prop.value.end(), &value);
    } else {
        let name = if providers.is_some() { "lmm" } else { "providers" };
        let suffix = if parent.properties.is_empty() { newline } else { "," };
        output.insert_str(parent.start() + 1, &format!("{newline}{indent}\"{name}\": {value}{suffix}"));
    }
    Ok(output)
}

fn duplicate(obj: &ast::Object, key: &str) -> bool {
    obj.properties.iter().filter(|prop| prop.name.as_str() == key).count() > 1
}

fn conflict(info: &mut Value, reason: &str) -> Result<&'static str> {
    info["reason"] = json!(reason);
    Ok("manual")
}

fn other_config(path: &Path) -> Result<bool> {
    let other = path.with_extension(if path.extension().is_some_and(|ext| ext == "jsonc") { "json" } else { "jsonc" });
    Ok(other.is_symlink() || other.try_exists()?)
}

fn takeover_token(path: &Path, bytes: &[u8], spec: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(bytes);
    hash.update([0]);
    hash.update(serde_json::to_vec(spec)?);
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

// Only model IDs are shown from an existing provider. Its settings, including
// custom endpoints, can contain credentials.
fn sync(
    path: &Path,
    spec: &mut Value,
    action: &Action,
    previous: Option<&Value>,
    thresholds: &Thresholds,
    inherited: &Thresholds,
    info: &mut Value,
) -> Result<&'static str> {
    if other_config(path)? {
        return conflict(info, "multiple_configs");
    }
    if path.is_symlink() {
        return conflict(info, "symlink");
    }
    let original = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let bytes = original.as_deref().unwrap_or(b"{\n  \"$schema\": \"https://opencode.ai/config.json\"\n}\n");
    let Ok(text) = std::str::from_utf8(bytes) else {
        return conflict(info, "invalid_utf8");
    };
    let options = ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    };
    let bom = text.starts_with('\u{feff}');
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let syntax = match parse_to_ast(text, &Default::default(), &options) {
        Ok(parsed) => parsed.value,
        Err(e) => {
            info["line"] = json!(e.line_display());
            info["column"] = json!(e.column_display());
            return conflict(info, "invalid_json");
        }
    };
    let Some(obj) = syntax.as_ref().and_then(ast::Value::as_object) else {
        return conflict(info, "invalid_root");
    };
    if obj.get("provider").is_some() {
        return conflict(info, "legacy_provider");
    }
    if obj.get("providers").is_some() && obj.get_object("providers").is_none() {
        return conflict(info, "invalid_providers");
    }
    if duplicate(obj, "providers") || obj.get_object("providers").is_some_and(|p| duplicate(p, "lmm")) {
        return conflict(info, "duplicate_key");
    }
    let policy = obj.get("compaction").map(|prop| Value::from(prop.value.clone())).unwrap_or_default();
    let buffer = policy.get("buffer").unwrap_or(&policy["reserved"]);
    let mut blocked = false;
    for (id, model) in spec["models"].as_object_mut().unwrap() {
        let target = thresholds.get(id).or_else(|| inherited.get(id)).copied().unwrap_or_default();
        let context = model["limit"]["context"].as_u64().unwrap_or(0);
        let (cap, input) = input_window(context, target, buffer);
        info["caps"][id] = json!(if policy["auto"] == false { 0 } else { cap });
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
    let existing = obj.get_object("providers").and_then(|p| p.get("lmm")).map(|prop| Value::from(prop.value.clone()));
    let current = existing.as_ref();
    if previous.is_some() && current != previous && current != Some(spec) {
        return Ok("modified");
    }
    let takeover = matches!(action, Action::Takeover(_));
    let state = match current {
        Some(old) if old == spec => return Ok(if takeover { "modified" } else { "current" }),
        Some(old) if old["name"] == NAME && old["package"] == PACKAGE => "outdated",
        Some(old) => {
            let token = takeover_token(path, bytes, spec)?;
            if !matches!(action, Action::Takeover(expected) if *expected == token) {
                info["existing_models"] = json!(old["models"].as_object().map(|m| m.keys().collect::<Vec<_>>()).unwrap_or_default());
                info["takeover"] = json!(token);
                return conflict(info, "provider_conflict");
            }
            "takeover"
        }
        None => "missing",
    };
    if takeover && state != "takeover" {
        return Ok("modified");
    }
    if !action.writes_client() {
        return Ok(state);
    }

    let output = merge(text, obj, spec)?;
    let dir = path.parent().context("missing OpenCode directory")?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    if bom {
        temp.write_all(b"\xef\xbb\xbf")?;
    }
    temp.write_all(output.as_bytes())?;
    temp.as_file().sync_all()?;
    // A manual override can appear between preview and commit.
    if other_config(path)? || path.is_symlink() {
        return Ok("modified");
    }
    if let Some(bytes) = original {
        if takeover {
            let backup = tempfile::Builder::new().prefix("opencode-lmm-").suffix(".bak").tempfile_in(dir)?;
            backup.as_file().write_all(&bytes)?;
            backup.as_file().sync_all()?;
            let (_, backup_path) = backup.keep()?;
            info["backup"] = json!(backup_path);
        }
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
        let action = if save { Action::Apply { target: None, enable: false } } else { Action::Preview };
        super::sync(path, &mut spec.clone(), &action, previous, &Thresholds::new(), &Thresholds::new(), &mut json!({}))
    }

    #[test]
    fn variants_are_specific_to_the_template_and_do_not_override_defaults() {
        let model = |template| ClientModel {
            name: "Test".into(),
            context: Some(51200),
            vision: None,
            tools: None,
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
    fn takeover_binds_the_preview_and_backs_up_the_original_jsonc() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.jsonc");
        let original = "\u{feff}{\r\n  // 保留\r\n  \"providers\": {\"other\": {}, \"lmm\": {\"settings\":{\"apiKey\":\"secret\"}, \"models\":{\"old\":{}}},},\r\n  \"agents\": {},\r\n}\r\n";
        std::fs::write(&path, original).unwrap();
        let spec = provider(&AppConfig::default(), Map::from_iter([("new".into(), json!({}))]));
        let run = |action, spec: &Value| {
            let mut info = json!({});
            let state = super::sync(&path, &mut spec.clone(), &action, None, &Thresholds::new(), &Thresholds::new(), &mut info).unwrap();
            (state, info)
        };
        let (state, preview) = run(Action::Preview, &spec);
        assert_eq!(state, "manual");
        assert_eq!(preview["existing_models"], json!(["old"]));
        assert!(!preview.to_string().contains("secret"));
        let takeover = Action::Takeover(preview["takeover"].as_str().unwrap().into());
        assert_eq!(run(Action::Apply { target: None, enable: true }, &spec).0, "manual");
        assert_eq!(run(takeover.clone(), &json!({"models":{"another":{}}})).0, "manual");
        std::fs::write(&path, format!("{original}\n")).unwrap();
        assert_eq!(run(takeover.clone(), &spec).0, "manual");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        std::fs::write(&path, original).unwrap();
        let (state, result) = run(takeover.clone(), &spec);
        assert_eq!(state, "current");
        assert_eq!(run(takeover, &spec).0, "modified");
        assert_eq!(std::fs::read_to_string(result["backup"].as_str().unwrap()).unwrap(), original);
        let merged = std::fs::read_to_string(&path).unwrap();
        assert!(merged.starts_with("\u{feff}{\r\n  // 保留\r\n  \"providers\": {\"other\": {}, \"lmm\": "));
        assert!(merged.ends_with(",},\r\n  \"agents\": {},\r\n}\r\n"));
        assert_eq!(run(Action::Preview, &spec).0, "current");
    }

    #[test]
    fn commented_files_allow_insertion_but_ambiguous_targets_stay_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        let spec = provider(&AppConfig::default(), Map::new());
        for source in ["{/* comment */}", "{\"providers\": { // keep\n \"other\": {}, },}"] {
            std::fs::write(&path, source).unwrap();
            assert_eq!(sync(&path, &spec, true, None).unwrap(), "current");
            assert_eq!(sync(&path, &spec, false, None).unwrap(), "current");
            assert!(std::fs::read_to_string(&path).unwrap().contains(&source[source.find('/').unwrap()..]));
        }
        let duplicate = r#"{"providers":{"lmm":{},"lmm":{}}}"#;
        std::fs::write(&path, duplicate).unwrap();
        assert_eq!(sync(&path, &spec, true, None).unwrap(), "manual");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), duplicate);
        std::fs::write(&path, "{}").unwrap();
        std::fs::write(path.with_extension("jsonc"), "{}").unwrap();
        assert_eq!(sync(&path, &spec, true, None).unwrap(), "manual");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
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
        for manual in [r#"{"providers":{"lmm":{"name":"Custom"}}}"#, "{/* incomplete", r#"{"provider":{}}"#] {
            std::fs::write(&path, manual).unwrap();
            assert!(matches!(sync(&path, &empty, true, Some(&spec)).unwrap(), "manual" | "modified"));
            assert_eq!(sync(&path, &spec, true, None).unwrap(), "manual");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), manual);
        }
    }
}
