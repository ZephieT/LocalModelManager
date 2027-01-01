//! Back end of the "add engine" wizard: presets for common engines, turning a
//! manifest into TOML, a test launch, and OpenAI-compatible servers that are
//! already running (added as remote servers).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::LoadParams;
use crate::engine::{self, EngineManifest};
use crate::manager::Manager;
use crate::process;

const PRESETS: &[(&str, &str)] = &[
    ("mlx-lm", include_str!("../../../engines/presets/mlx-lm.toml")),
    ("koboldcpp", include_str!("../../../engines/presets/koboldcpp.toml")),
];

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub id: String,
    pub name: String,
    /// "engine": a program the app starts; "remote": a server that is already running.
    pub kind: &'static str,
    pub description: String,
    pub install_hint: Option<String>,
    pub supported_here: bool,
    pub manifest: Option<EngineManifest>,
    /// For "remote": common addresses to pick from.
    pub examples: Vec<Value>,
}

/// Wizard presets, most useful first. Text is shown in the app as is.
pub fn presets() -> Vec<Preset> {
    let mut out = Vec::new();
    // Another llama-server build (ik_llama.cpp, a CUDA/Vulkan build, one compiled by hand):
    // the built-in llama.cpp manifest with its own id and no bundled-runtime search.
    if let Some(mut m) =
        engine::BUILTIN.iter().find(|(n, _)| *n == "llamacpp.toml").and_then(|(_, t)| toml::from_str::<EngineManifest>(t).ok())
    {
        m.id = "llamacpp-custom".into();
        m.name = "llama.cpp（另一份）".into();
        m.runtimes.clear();
        m.search_dirs.clear();
        // It may be a fork, which numbers its versions its own way.
        m.releases = None;
        m.priority = 9;
        out.push(Preset {
            id: "llamacpp-custom".into(),
            name: "另一份 llama.cpp".into(),
            kind: "engine",
            description:
                "ik_llama.cpp、自己编译的 llama-server，或 CUDA / Vulkan 版本。参数和自带的 llama.cpp 一样，只要选它的 llama-server 程序。"
                    .into(),
            install_hint: None,
            supported_here: true,
            manifest: Some(m),
            examples: vec![],
        });
    }
    for (id, text) in PRESETS {
        let Ok(m) = toml::from_str::<EngineManifest>(text) else { continue };
        let (description, hint) = match *id {
            "mlx-lm" => ("Apple 官方的 MLX 推理服务，运行 MLX 格式的模型文件夹，只能在 Apple 芯片的 Mac 上用。", "pip install mlx-lm"),
            "koboldcpp" => ("基于 llama.cpp 的单文件程序，运行 GGUF 模型。", "从 KoboldCpp 的 GitHub 发布页下载对应系统的程序"),
            _ => ("", ""),
        };
        out.push(Preset {
            id: id.to_string(),
            name: m.name.clone(),
            kind: "engine",
            description: description.into(),
            install_hint: Some(hint.into()),
            supported_here: m.supported_here(),
            manifest: Some(m),
            examples: vec![],
        });
    }
    out.push(Preset {
        id: "remote".into(),
        name: "已经在运行的服务".into(),
        kind: "remote",
        description: "Ollama、LM Studio、另一台电脑上的模型服务等，只要有 OpenAI 兼容接口。本程序不启动它，只把它的模型一起提供给客户端。"
            .into(),
        install_hint: None,
        supported_here: true,
        manifest: None,
        examples: vec![
            json!({"name": "Ollama", "base_url": "http://127.0.0.1:11434/v1"}),
            json!({"name": "LM Studio", "base_url": "http://127.0.0.1:1234/v1"}),
            json!({"name": "vLLM / SGLang", "base_url": "http://127.0.0.1:8000/v1"}),
        ],
    });
    out.push(Preset {
        id: "custom".into(),
        name: "其他程序".into(),
        kind: "engine",
        description: "任何能提供 OpenAI 兼容接口的推理程序。填写它的启动参数，用 {model_path}、{port} 等占位符表示模型和端口。".into(),
        install_hint: None,
        supported_here: true,
        manifest: Some(EngineManifest {
            id: "my-engine".into(),
            name: "我的引擎".into(),
            executable: String::new(),
            platforms: vec![],
            arch: vec![],
            formats: vec![crate::detect::ModelFormat::Gguf],
            priority: 1,
            health_path: "/v1/models".into(),
            version_args: vec!["--version".into()],
            help_args: vec!["--help".into()],
            api: vec!["openai".into()],
            args: ["--model", "{model_path}", "--host", "{host}", "--port", "{port}"].iter().map(|s| s.to_string()).collect(),
            path_args: vec![],
            draft: None,
            params: vec![],
            model_defaults: Default::default(),
            search_dirs: vec![],
            runtimes: vec![],
            fatal_logs: vec![],
            import_ignore: vec![],
            maps_model_file: false,
            http_stop: None,
            embedding: None,
            releases: None,
            reasoning: vec![],
            no_mmap_flags: vec![],
        }),
        examples: vec![],
    });
    out
}

/// TOML text for a manifest, as saved in <config dir>/engines.
pub fn manifest_toml(m: &EngineManifest) -> Result<String> {
    let body = toml::to_string_pretty(m).context("cannot write the manifest as TOML")?;
    Ok(format!(
        "# Engine manifest saved by the app's add-engine wizard. You can edit it by hand;\n# see docs/ENGINES.md for every field.\n\n{body}"
    ))
}

/// Something in a manifest the user should look at. It still saves.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Notice {
    pub code: &'static str,
    pub message: String,
}

/// Soft checks the strict validation doesn't do.
pub fn notices(m: &EngineManifest, program: Option<&Path>, builtin_ids: &[String]) -> Vec<Notice> {
    let mut out = Vec::new();
    let all_args = || m.args.iter().chain(m.path_args.iter());
    let model_ph = ["{model_path}", "{model_dir_or_file}", "{model_repo}", "{model_name}"];
    if !all_args().any(|a| model_ph.iter().any(|p| a.contains(p))) {
        out.push(Notice { code: "no_model_placeholder", message: "args don't pass the model to the engine ({model_path})".into() });
    }
    if m.formats.is_empty() {
        out.push(Notice { code: "no_formats", message: "no model format: the engine won't be offered for any model".into() });
    }
    if m.executable.trim().is_empty() && program.is_none() {
        out.push(Notice { code: "no_program", message: "no program: set executable or pick the program file".into() });
    }
    if let Some(p) = program {
        if !p.is_file() {
            out.push(Notice { code: "program_missing", message: format!("{} is not a file", p.display()) });
        }
    }
    if !m.supported_here() {
        out.push(Notice { code: "unsupported_here", message: "platforms or arch exclude this computer".into() });
    }
    if builtin_ids.contains(&m.id) {
        out.push(Notice { code: "replaces_builtin", message: format!("id {} replaces the built-in engine of that id", m.id) });
    }
    out
}

/// Where the program the wizard picked runs from: an explicit file, or the executable name.
pub fn locate(m: &EngineManifest, program: Option<&Path>) -> Result<engine::Located> {
    match program {
        Some(p) => engine::locate_engine(m, Some(p)).ok_or_else(|| anyhow!("{} is not a program file", p.display())),
        None => engine::locate_engine(m, None).ok_or_else(|| anyhow!("{} was not found in PATH or the usual folders", m.executable)),
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TestResult {
    pub program: Option<PathBuf>,
    pub version: Option<String>,
    /// Whether --help printed anything (flags marked `requires` are checked against it).
    pub help_ok: bool,
    pub model_id: Option<String>,
    pub command_line: Option<String>,
    pub ready_secs: Option<f64>,
    pub upstream_model: Option<String>,
    /// A short reply to "hello", when the chat check ran.
    pub reply: Option<String>,
    /// The model only produced thinking text before the token limit, no answer yet.
    pub thinking_only: bool,
    pub gen_tps: Option<f64>,
    pub log_tail: Vec<String>,
}

/// The answer part of a reply, without the thinking that some models put in the content:
/// `<think>…</think>`, Gemma's `<|channel>thought…<channel|>`, gpt-oss's
/// `<|channel|>analysis…<|channel|>final<|message|>`. An unclosed thinking block means
/// no answer yet.
pub fn strip_thinking(text: &str) -> String {
    let mut t = text.to_string();
    for (open, close) in [("<think>", "</think>"), ("<thinking>", "</thinking>"), ("<|channel>thought", "<channel|>")] {
        while let Some(a) = t.find(open) {
            match t[a..].find(close) {
                Some(b) => t.replace_range(a..a + b + close.len(), ""),
                None => t.truncate(a),
            }
        }
    }
    if t.contains("<|channel|>analysis") {
        t = match t.find("<|channel|>final<|message|>") {
            Some(i) => t[i + "<|channel|>final<|message|>".len()..].to_string(),
            None => String::new(),
        };
    }
    for tag in ["<|end|>", "<|return|>", "<end_of_turn>"] {
        t = t.replace(tag, "");
    }
    t.trim().to_string()
}

/// Tries an engine before it is saved: finds the program, reads its version, and if a
/// model is given starts it on a spare port, waits until it's ready, asks one short
/// question and stops it again. Progress goes to the job.
pub async fn test_engine(
    mgr: Arc<Manager>,
    job: String,
    m: EngineManifest,
    program: Option<PathBuf>,
    model: Option<String>,
) -> Result<Value> {
    let mut r = TestResult::default();
    let p = |line: String| {
        let (mgr, job) = (mgr.clone(), job.clone());
        async move { mgr.job_progress(&job, line).await }
    };
    let loc = locate(&m, program.as_deref())?;
    p(format!("program: {}", loc.program.display())).await;
    let eng = engine::probe_located(m, loc, "wizard".into()).await;
    r.program = Some(eng.path.clone());
    r.version = eng.version.clone();
    r.help_ok = !eng.help_text.trim().is_empty();
    p(format!("version: {}", eng.version.as_deref().unwrap_or("(not shown)"))).await;
    if !r.help_ok {
        p("--help printed nothing; optional flags will all be passed".into()).await;
    }
    let Some(model_id) = model else {
        return Ok(serde_json::to_value(r)?);
    };
    let entry = mgr.entry(&model_id).await.ok_or_else(|| anyhow!("unknown model {model_id}"))?;
    if !eng.manifest.formats.contains(&entry.format) {
        bail!("{} runs {:?} models, {} is {:?}", eng.manifest.name, eng.manifest.formats, model_id, entry.format);
    }
    r.model_id = Some(model_id.clone());
    // Same admission as a load, under the same lock: the test runs beside what is
    // loaded, so it gets only the budget those models leave, and loads see it too.
    let (spec, proc_, _reserved) = {
        let _guard = mgr.load_lock.lock().await;
        let taken: Vec<u16> = {
            let mut t: Vec<u16> = mgr.instances.read().await.values().filter_map(|i| i.port).collect();
            t.push(mgr.config.read().await.gateway_port);
            t
        };
        let start = mgr.config.read().await.backend_port_start.saturating_add(400);
        let port = process::free_port(start, &taken)?;
        mgr.settle_memory().await;
        let (free, _) = mgr.unlisted_budget().await;
        let mem = engine::MemInfo { total_bytes: mgr.hardware.total_memory_bytes, free_budget_bytes: free, ..Default::default() };
        let spec = engine::build_launch(&eng, &entry, &LoadParams::default(), None, port, mem)?;
        r.command_line = Some(spec.command_line());
        let required = spec.required_bytes();
        if required > free {
            return Err(crate::manager::unlisted_over_budget(required));
        }
        p(format!("starting: {}", spec.command_line())).await;
        let proc_ = process::spawn(&spec)?;
        let reserved = mgr.reserve_for(&spec);
        (spec, proc_, reserved)
    };
    let port = spec.port;
    let started = Instant::now();
    let timeout = Duration::from_secs(mgr.config.read().await.load_timeout_secs.min(600));
    let outcome = async {
        process::wait_ready(&mgr.http, &spec, &proc_, timeout).await?;
        r.ready_secs = Some(started.elapsed().as_secs_f64());
        p(format!("ready after {:.1}s", started.elapsed().as_secs_f64())).await;
        let base = format!("http://127.0.0.1:{port}/v1");
        r.upstream_model = process::upstream_model_name(&mgr.http, &base).await;
        let name = r.upstream_model.clone().unwrap_or_else(|| model_id.clone());
        p("asking a short question".into()).await;
        let t0 = Instant::now();
        let resp = mgr
            .http
            .post(format!("{base}/chat/completions"))
            .timeout(Duration::from_secs(120))
            .json(&json!({"model": name, "messages": [{"role": "user", "content": "Say hello in one short sentence."}], "max_tokens": 160, "stream": false}))
            .send()
            .await
            .context("the engine did not answer the test question")?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("the engine answered the test question with HTTP {status}: {}", crate::monitor::error_text(Some(&body), b""));
        }
        let msg = &body["choices"][0]["message"];
        let answer = strip_thinking(msg["content"].as_str().unwrap_or(""));
        if answer.is_empty() {
            // Thinking models may spend the whole limit thinking; that still proves it works.
            let thought = ["reasoning_content", "reasoning"].iter().any(|k| msg[*k].as_str().is_some_and(|s| !s.trim().is_empty()));
            r.thinking_only = thought || msg["content"].as_str().is_some_and(|s| !s.trim().is_empty());
        } else {
            r.reply = Some(answer.chars().take(200).collect());
        }
        let n = body["usage"]["completion_tokens"].as_u64().unwrap_or(0) as f64;
        let secs = t0.elapsed().as_secs_f64();
        r.gen_tps = body["timings"]["predicted_per_second"].as_f64().or((n > 0.0 && secs > 0.0).then_some(n / secs));
        Ok::<(), anyhow::Error>(())
    }
    .await;
    r.log_tail = proc_.logs.tail(40);
    p("stopping the test process".into()).await;
    mgr.stop_engine(&proc_, Duration::from_secs(5)).await;
    match outcome {
        Ok(()) => Ok(serde_json::to_value(r)?),
        // Keep the log with the error: it's what the user needs to fix the flags.
        Err(e) => Err(anyhow!("{e:#}\n\n{}", r.log_tail.iter().rev().take(15).rev().cloned().collect::<Vec<_>>().join("\n"))),
    }
}

/// Normalises a server address and lists its models. Accepts the address with or
/// without /v1 and returns the one that answered.
pub async fn probe_remote(http: &reqwest::Client, base_url: &str, api_key: Option<&str>) -> Result<(String, Vec<String>, bool)> {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        bail!("the address must start with http:// or https://");
    }
    let mut tries = vec![base.clone()];
    if !base.ends_with("/v1") {
        tries.push(format!("{base}/v1"));
    }
    let mut last_err = anyhow!("no answer");
    for b in tries {
        let mut req = http.get(format!("{b}/models")).timeout(Duration::from_secs(6));
        if let Some(k) = api_key.filter(|k| !k.is_empty()) {
            req = req.bearer_auth(k);
        }
        match req.send().await {
            Ok(r) if r.status().is_success() => {
                let v: Value = r.json().await.unwrap_or(Value::Null);
                if let Some(models) = crate::detect::running::model_ids(&v) {
                    return Ok((b, models, v["lmm_catalog"] == 1));
                }
                last_err = anyhow!("{b}/models returned an invalid model list");
            }
            Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => bail!("the server wants an API key (HTTP {})", r.status()),
            Ok(r) => last_err = anyhow!("{b}/models answered HTTP {}", r.status()),
            Err(e) => last_err = anyhow!("cannot reach {b}: {e}"),
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_is_left_out_of_the_test_reply() {
        assert_eq!(strip_thinking("<think>hmm, greet</think>\nHello there!"), "Hello there!");
        assert_eq!(strip_thinking("<|channel>thought\nThe user wants…<channel|>Hi!"), "Hi!");
        assert_eq!(strip_thinking("<|channel>thought\nstill thinking"), "");
        assert_eq!(strip_thinking("<|channel|>analysis<|message|>x<|end|><|start|>assistant<|channel|>final<|message|>Hey"), "Hey");
        assert_eq!(strip_thinking("Plain answer."), "Plain answer.");
    }

    #[test]
    fn presets_parse_and_round_trip_through_toml() {
        let ps = presets();
        let ids: Vec<&str> = ps.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["llamacpp-custom", "mlx-lm", "koboldcpp", "remote", "custom"]);
        for p in ps.iter().filter(|p| p.manifest.is_some()) {
            let m = p.manifest.as_ref().unwrap();
            let text = manifest_toml(m).unwrap();
            let back = engine::validate_manifest(&text).unwrap_or_else(|e| panic!("{}: {e:#}\n{text}", p.id));
            assert_eq!(back.id, m.id);
            assert_eq!(back.args, m.args);
            assert_eq!(back.params.len(), m.params.len());
            assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(m).unwrap(), "{}", p.id);
        }
        // The llama.cpp copy keeps the flags but not the bundled-runtime search.
        let ll = ps[0].manifest.as_ref().unwrap();
        assert!(ll.releases.is_none());
        assert!(ll.runtimes.is_empty() && ll.params.iter().any(|p| p.key == "ctx_size"));
    }

    #[test]
    fn notices_flag_missing_parts() {
        let mut m = presets().into_iter().find(|p| p.id == "custom").unwrap().manifest.unwrap();
        let codes = |m: &EngineManifest, prog: Option<&Path>| {
            notices(m, prog, &["llamacpp".into()]).into_iter().map(|n| n.code).collect::<Vec<_>>()
        };
        assert_eq!(codes(&m, None), ["no_program"]);
        m.executable = "my-server".into();
        m.args = vec!["--port".into(), "{port}".into()];
        m.id = "llamacpp".into();
        assert_eq!(codes(&m, None), ["no_model_placeholder", "replaces_builtin"]);
        assert_eq!(codes(&m, Some(Path::new("/definitely/not/here"))), ["no_model_placeholder", "program_missing", "replaces_builtin"]);
    }
}
