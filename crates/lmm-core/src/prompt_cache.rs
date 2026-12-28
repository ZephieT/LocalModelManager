//! The prompt cache an engine keeps in memory beside the model.
//!
//! llama-server saves the state of earlier conversations in RAM so it can go back to
//! them without reading the prompt again. The cache grows up to `--cache-ram` (8192 MiB
//! unless set), on top of the weights and the KV cache. The parameter that sets it is
//! marked `prompt_cache = true` in the engine's manifest.

use serde::Serialize;
use serde_json::Value;

use crate::config::LoadParams;
use crate::engine::{params_from_args, InstalledEngine, ParamSpec};

const MIB: u64 = 1 << 20;
/// Kept free when the cache is sized, like the automatic context does.
const RESERVE: u64 = 1 << 30;
/// A smaller cache holds next to nothing, so it is turned off instead.
const SMALLEST_MIB: u64 = 512;

/// What a launch keeps for cached prompts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptCache {
    /// The most it can hold, counted in the estimate.
    pub bytes: u64,
    /// The cap in MiB; -1 is no cap.
    pub limit_mib: i64,
    /// "set" (the user's, a start script's or the model's default value), "engine" (the
    /// engine's own default, nothing is passed) or "auto" (the app lowered that default
    /// because it doesn't fit beside the model).
    pub source: &'static str,
    /// The engine's own default in MiB.
    pub engine_default_mib: i64,
}

impl PromptCache {
    /// Bytes nobody asked for by name: they fill up only with use, so another model may
    /// load beside them until they really are taken.
    pub(crate) fn unasked_bytes(&self) -> u64 {
        if self.source == "set" {
            0
        } else {
            self.bytes
        }
    }
}

/// The cache parameter of an engine for one launch, and the value it is set to, if any.
pub(crate) struct CacheRule<'a> {
    spec: &'a ParamSpec,
    set: Option<i64>,
    engine_default: i64,
    unused: bool,
}

impl<'a> CacheRule<'a> {
    /// None when the engine keeps no prompt cache, or this build of it doesn't know the flag.
    pub(crate) fn find(engine: &'a InstalledEngine, params: &LoadParams) -> Option<Self> {
        let spec = engine.manifest.params.iter().find(|p| p.prompt_cache)?;
        if spec.requires.as_deref().is_some_and(|flag| !engine.supports(flag)) {
            return None;
        }
        let int = |v: &Value| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok());
        // Extra arguments come last on the command line, and the engine takes the last value.
        let extra = params_from_args(&engine.manifest, &params.extra_args);
        let set = extra
            .values
            .get(&spec.key)
            .and_then(int)
            .or_else(|| params.values.get(&spec.key).and_then(int))
            .or_else(|| spec.default.as_ref().and_then(int));
        let engine_default =
            spec.requires.as_deref().and_then(|flag| default_in_help(&engine.help_text, flag)).or(spec.engine_default).unwrap_or(0);
        let unused = params.extra_args.iter().any(|a| spec.unused_with.iter().any(|u| u == a.split('=').next().unwrap_or_default()));
        Some(Self { spec, set, engine_default, unused })
    }

    fn bytes(&self, limit_mib: i64, kv: u64) -> u64 {
        if self.unused {
            0
        } else if limit_mib < 0 {
            // Without a size cap llama.cpp still stops at the context length in tokens,
            // which takes about as much as the KV cache of a full context.
            kv
        } else {
            (limit_mib as u64).saturating_mul(MIB)
        }
    }

    /// Bytes a value the user set takes, for fitting the context beside it. An unset
    /// cache takes what the context leaves, so it counts nothing here.
    pub(crate) fn set_bytes(&self, kv: u64) -> u64 {
        self.set.map_or(0, |n| self.bytes(n, kv))
    }

    /// Settles the cache once the rest of the launch is known. `needed` is the estimate
    /// without the cache; `room` is what may be used in all, None when it isn't known.
    /// Also returns the arguments to add when the engine's default has to be lowered.
    pub(crate) fn settle(&self, needed: u64, kv: u64, room: Option<u64>) -> (PromptCache, Vec<String>) {
        let cache = |limit_mib, source| PromptCache {
            bytes: self.bytes(limit_mib, kv),
            limit_mib,
            source,
            engine_default_mib: self.engine_default,
        };
        if let Some(n) = self.set {
            return (cache(n, "set"), vec![]);
        }
        let default = cache(self.engine_default, "engine");
        let Some(room) = room else { return (default, vec![]) };
        let left = room.saturating_sub(needed).saturating_sub(RESERVE);
        if default.bytes <= left {
            return (default, vec![]);
        }
        let mib = left / MIB / 256 * 256;
        let mib = if mib < SMALLEST_MIB { 0 } else { mib as i64 };
        let args = self.spec.args.iter().map(|a| a.replace("{value}", &mib.to_string())).collect();
        (cache(mib, "auto"), args)
    }
}

/// The default an engine's `--help` states for a flag: the first number after "default:"
/// in that option's own text.
fn default_in_help(help: &str, flag: &str) -> Option<i64> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let at = help.match_indices(flag).map(|(i, _)| i).find(|&i| {
        // Only other spellings may come first on its line, or this is a mention in another option's text.
        let line = help[..i].rfind('\n').map_or(0, |n| n + 1);
        help[line..i].split(',').map(str::trim).all(|t| t.is_empty() || t.starts_with('-') && t.chars().all(is_word))
            && !help[..i].ends_with(is_word)
            && !help[i + flag.len()..].starts_with(is_word)
    })?;
    let text = &help[at..];
    // Up to the next option, which starts a line with a dash.
    let end = text.match_indices('\n').map(|(i, _)| i).find(|&i| text[i + 1..].trim_start_matches(' ').starts_with('-'));
    let text = &text[..end.unwrap_or(text.len())];
    let value = text[text.find("default:")? + "default:".len()..].trim_start();
    let len = value.char_indices().take_while(|&(i, c)| c.is_ascii_digit() || i == 0 && c == '-').count();
    value[..len].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{build_launch, tests::*, MemInfo};

    const GB: u64 = 1 << 30;
    /// From llama-server build 13005 (0a069810e).
    const HELP: &str = "\
-ctxcp, --ctx-checkpoints, --swa-checkpoints N
                                        max number of context checkpoints to create per slot (default: 32)
-cram,  --cache-ram N                   set the maximum cache size in MiB (default: 8192, 0 for decision models, -1 -
                                        no limit, 0 - disable)[(more info)](https://github.com/ggml-org/llama.cpp/pull/16391)
                                        (env: LLAMA_ARG_CACHE_RAM)
--cache-idle-slots, --no-cache-idle-slots
                                        save idle slots to the prompt cache on new task (default: enabled, requires
                                        cache-ram)
--parallel N                            slots (default: -1)
";

    #[test]
    fn reads_the_default_from_the_help_text() {
        assert_eq!(default_in_help(HELP, "--cache-ram"), Some(8192));
        assert_eq!(default_in_help(HELP, "--ctx-checkpoints"), Some(32));
        assert_eq!(default_in_help(HELP, "--parallel"), Some(-1));
        // No number, no such option, or only a mention of it.
        assert_eq!(default_in_help(HELP, "--cache-idle-slots"), None);
        assert_eq!(default_in_help(HELP, "--cache"), None);
        assert_eq!(default_in_help("--other N  needs --cache-ram (default: 5)", "--cache-ram"), None);
        assert_eq!(default_in_help("  see --cache-ram (default: 5)", "--cache-ram"), None);
        assert_eq!(default_in_help("", "--cache-ram"), None);
    }

    fn launch(help: &str, params: &LoadParams, free: u64) -> crate::engine::LaunchSpec {
        let mut e = entry();
        e.size_bytes = 10 * GB;
        let mem = MemInfo { total_bytes: 64 * GB, free_budget_bytes: free, ..Default::default() };
        build_launch(&installed("llamacpp", help), &e, params, None, 1, mem).unwrap()
    }

    #[test]
    fn the_engine_default_counts_when_it_fits() {
        let none = launch("--parallel", &LoadParams::default(), 30 * GB);
        assert_eq!(none.prompt_cache, None, "a build without the flag keeps no cache");
        let spec = launch(HELP, &LoadParams::default(), 30 * GB);
        let cache = spec.prompt_cache.clone().unwrap();
        assert_eq!((cache.bytes, cache.limit_mib, cache.source), (8 * GB, 8192, "engine"));
        assert_eq!(spec.uncapped_bytes, none.uncapped_bytes + 8 * GB);
        // Nothing changes on the command line.
        assert!(!spec.command_line().contains("--cache-ram"));
        // The build's own default wins over the one in the manifest.
        let other = launch(&HELP.replace("8192", "2048"), &LoadParams::default(), 30 * GB);
        assert_eq!(other.prompt_cache.unwrap().bytes, 2 * GB);
    }

    #[test]
    fn a_default_that_does_not_fit_shrinks_instead_of_blocking_the_load() {
        // 10.8 GiB for the model, 1 GiB kept free: 2.2 GiB left, in steps of 256 MiB.
        let spec = launch(HELP, &LoadParams::default(), 14 * GB);
        let cache = spec.prompt_cache.clone().unwrap();
        assert_eq!((cache.limit_mib, cache.source, cache.engine_default_mib), (2048, "auto", 8192));
        assert!(spec.command_line().contains("--cache-ram 2048"), "{}", spec.command_line());
        assert!(spec.required_bytes() <= 14 * GB);
        // Too little for a useful cache: off. The model still loads as before.
        let spec = launch(HELP, &LoadParams::default(), 12 * GB);
        assert_eq!(spec.prompt_cache.clone().unwrap().bytes, 0);
        assert!(spec.command_line().contains("--cache-ram 0"));
        assert!(spec.required_bytes() <= 12 * GB);
    }

    #[test]
    fn memory_in_use_right_now_limits_the_default_too() {
        let mut e = entry();
        e.size_bytes = 10 * GB;
        let mem = MemInfo { total_bytes: 64 * GB, free_budget_bytes: 54 * GB, cache_room_bytes: Some(15 * GB), ..Default::default() };
        let spec = build_launch(&installed("llamacpp", HELP), &e, &LoadParams::default(), None, 1, mem).unwrap();
        assert_eq!(spec.prompt_cache.unwrap().limit_mib, 3072);
    }

    #[test]
    fn a_set_value_is_counted_as_it_is() {
        let mut p = LoadParams::default();
        p.values.insert("cache_ram".into(), 4096.into());
        let spec = launch(HELP, &p, 12 * GB);
        let cache = spec.prompt_cache.clone().unwrap();
        assert_eq!((cache.bytes, cache.source), (4 * GB, "set"));
        assert!(spec.required_bytes() > 12 * GB, "the load check reports it");
        assert_eq!(spec.command_line().matches("--cache-ram").count(), 1);
        // The last flag on the command line is the one the engine uses.
        p.extra_args = vec!["-cram".into(), "0".into()];
        let spec = launch(HELP, &p, 12 * GB);
        assert_eq!(spec.prompt_cache.unwrap().bytes, 0);
        // A value no machine has is still refused, not wrapped around to nothing.
        p.extra_args.clear();
        p.values.insert("cache_ram".into(), (1i64 << 44).into());
        assert_eq!(launch(HELP, &p, 12 * GB).required_bytes(), u64::MAX);
        // "auto" is the same as leaving it empty.
        let mut p = LoadParams::default();
        p.values.insert("cache_ram".into(), "auto".into());
        assert_eq!(launch(HELP, &p, 14 * GB).prompt_cache.unwrap().limit_mib, 2048);
    }

    #[test]
    fn embedding_servers_never_fill_it() {
        let p = LoadParams { extra_args: vec!["--embeddings".into()], ..Default::default() };
        let spec = launch(HELP, &p, 12 * GB);
        assert_eq!(spec.prompt_cache.clone().unwrap().bytes, 0);
        assert!(!spec.command_line().contains("--cache-ram"));
    }

    #[test]
    fn the_automatic_context_keeps_room_for_a_set_cache() {
        let mut e = entry();
        e.size_bytes = 10 * GB;
        // 64 KiB of KV cache per token at f16.
        e.gguf = Some(crate::detect::gguf::GgufInfo {
            architecture: Some("qwen4".into()),
            context_length: Some(131072),
            block_count: Some(32),
            head_count_kv: Some(1),
            key_length: Some(512),
            value_length: Some(512),
            ..Default::default()
        });
        let eng = installed("llamacpp", HELP);
        let mem = MemInfo { total_bytes: 64 * GB, free_budget_bytes: 22 * GB, ..Default::default() };
        let auto = build_launch(&eng, &e, &LoadParams::default(), None, 1, mem).unwrap();
        // Unset: the context is what it was before the cache was counted.
        assert_eq!(auto.context, Some(131072));
        assert_eq!(auto.prompt_cache.unwrap().source, "auto");
        let mut p = LoadParams::default();
        p.values.insert("cache_ram".into(), 4096.into());
        let set = build_launch(&eng, &e, &p, None, 1, mem).unwrap();
        assert_eq!(set.context, Some(65536));
        assert!(set.required_bytes() <= 22 * GB);
        // No size cap: about one more context's worth.
        p.values.insert("cache_ram".into(), (-1).into());
        let open = build_launch(&eng, &e, &p, None, 1, mem).unwrap();
        assert_eq!(open.context, Some(65536));
        assert_eq!(open.prompt_cache.unwrap().bytes, open.kv_bytes.unwrap());
    }
}
