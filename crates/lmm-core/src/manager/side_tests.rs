use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;

use super::super::tests::{loaded, test_manager};
use super::super::{LoadOptions, ModelBusy, ModelPinned, RequestLease};
use super::*;
use crate::detect::gguf::GgufInfo;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// A machine with "big" (10 GiB, no context known), "chat" (its context follows the free
/// memory), "embed" (about 700 MiB) and "embed-2" (about 1.1 GiB).
pub(crate) async fn manager(dir: &std::path::Path, total: u64) -> Arc<Manager> {
    let mgr = test_manager(dir, total);
    let base = mgr.entry("big").await.unwrap();
    let entry = |id: &str, size: u64, gguf: GgufInfo| crate::detect::CatalogEntry {
        id: id.into(),
        size_bytes: size,
        path: Some(dir.join(format!("{id}.gguf"))),
        gguf: Some(gguf),
        ..base.clone()
    };
    let layout = |arch: &str, layers, width, max| GgufInfo {
        architecture: Some(arch.into()),
        block_count: Some(layers),
        head_count: Some(8),
        head_count_kv: Some(8),
        key_length: Some(width),
        context_length: Some(max),
        ..Default::default()
    };
    // 40 layers x 8 heads x (128 + 128) x 2 bytes: 160 KiB of KV cache per token.
    let chat = layout("llama", 40, 128, 262_144);
    let embed = |max| GgufInfo { pooling_type: Some(3), ..layout("qwen3", 12, 64, max) };
    mgr.catalog.write().await.extend([
        entry("chat", 10 * GIB, chat),
        entry("embed", 600 * MIB, embed(8192)),
        entry("embed-2", 1000 * MIB, embed(512)),
    ]);
    mgr
}

async fn only(mgr: &Manager, ids: &[&str]) {
    mgr.catalog.write().await.retain(|e| ids.contains(&e.id.as_str()));
}

fn embedder(id: &str, bytes: u64, last_used: u64) -> Arc<super::super::Instance> {
    let mut i = Arc::into_inner(loaded(id, bytes, last_used, bytes, 0)).unwrap();
    i.side = true;
    Arc::new(i)
}

async fn put(mgr: &Manager, list: &[Arc<super::super::Instance>]) {
    let mut all = mgr.instances.write().await;
    all.clear();
    all.extend(list.iter().map(|i| (i.model_id.clone(), i.clone())));
}

async fn arrange(mgr: &Manager, id: &str) -> Arrangement {
    arrange_with(mgr, id, &LoadParams::default()).await
}

async fn arrange_with(mgr: &Manager, id: &str, params: &LoadParams) -> Arrangement {
    let budget = mgr.admission().await.budget;
    mgr.arrange(id, params, 1, budget).await.unwrap()
}

fn state(a: &Arrangement) -> Option<(&str, &str)> {
    a.note.as_ref().map(|n| (n.state, n.model_id.as_str()))
}

fn ids(list: &[(String, u64)]) -> Vec<&str> {
    list.iter().map(|(m, _)| m.as_str()).collect()
}

#[tokio::test]
async fn an_embedding_model_is_started_for_embeddings() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    let spec = mgr.plan_alone("embed", &LoadParams::default()).await.unwrap();
    assert!(spec.embedding);
    let line = spec.command_line();
    assert!(line.contains("-c 2048") && line.contains("-b 2048 -ub 2048") && line.ends_with("--embeddings"), "{line}");
    assert_eq!((spec.context, spec.context_source), (Some(2048), "auto"));
    // It has no prompt cache, and a short model isn't given more than it was made for.
    assert_eq!(spec.prompt_cache.unwrap().bytes, 0);
    assert!(mgr.plan_alone("embed-2", &LoadParams::default()).await.unwrap().command_line().contains("-c 512"));
    // The user's own values and flag win, and the flag isn't repeated.
    let mut own = LoadParams { extra_args: vec!["--embedding".into()], ..Default::default() };
    own.values.insert("ctx_size".into(), json!(4096));
    own.values.insert("ubatch_size".into(), json!(512));
    let spec = mgr.plan_alone("embed", &own).await.unwrap();
    let line = spec.command_line();
    assert!(line.contains("-c 4096") && line.contains("-ub 512") && !line.contains("-b 2048"), "{line}");
    assert!(spec.embedding && !line.contains("--embeddings"), "{line}");
    own.extra_args.clear();
    let line = mgr.plan_alone("embed", &own).await.unwrap().command_line();
    assert!(line.contains("-c 4096") && line.contains("-b 2048 -ub 512") && line.ends_with("--embeddings"), "{line}");
    assert_eq!(spec.context_source, "set");
    // "auto" is no value of the user's.
    let auto = LoadParams { values: BTreeMap::from([("ctx_size".into(), json!("auto"))]), ..Default::default() };
    assert_eq!(mgr.plan_alone("embed", &auto).await.unwrap().context, Some(2048));
    // A chat model and a reranker are left alone.
    assert!(!mgr.plan_alone("chat", &LoadParams::default()).await.unwrap().embedding);
    mgr.catalog.write().await.iter_mut().find(|e| e.id == "embed").unwrap().gguf.as_mut().unwrap().pooling_type = Some(4);
    assert!(!mgr.plan_alone("embed", &LoadParams::default()).await.unwrap().embedding);
}

#[tokio::test]
async fn an_embedding_model_loads_beside_the_chat_model() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    put(&mgr, &[loaded("big", 11 * GIB, 1, 11 * GIB, 0)]).await;
    let a = arrange(&mgr, "embed").await;
    assert_eq!((state(&a), a.side), (Some(("beside", "embed")), true));
    assert!(a.leaving.is_empty() && mgr.switch_victims("embed").await.is_empty());
    assert_eq!(ids(&a.staying), ["big"]);
    // Another small embedding model takes its place, not the chat model's.
    put(&mgr, &[loaded("big", 11 * GIB, 1, 11 * GIB, 0), embedder("embed", GIB, 2)]).await;
    let a = arrange(&mgr, "embed-2").await;
    assert_eq!((a.leaving.as_slice(), a.replaced), (["embed".to_string()].as_slice(), 1));
    // Even a chat model that is busy or pinned doesn't mind.
    mgr.set_pinned("big", true).await.unwrap();
    let busy = mgr.instances.read().await["big"].clone();
    let _lease = RequestLease::acquire(busy);
    let err = mgr.instance_for("embed-2", false).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
}

#[tokio::test]
async fn without_room_they_replace_each_other_as_before() {
    let dir = tempfile::tempdir().unwrap();
    // 20.4 GiB of budget, 20 of it taken.
    let mgr = manager(dir.path(), 24 * GIB).await;
    put(&mgr, &[loaded("big", 20 * GIB, 1, 20 * GIB, 0)]).await;
    let a = arrange(&mgr, "embed").await;
    assert_eq!((state(&a), a.note.as_ref().unwrap().reason), (Some(("no_room", "embed")), Some("memory")));
    assert_eq!((a.leaving.as_slice(), a.side), (["big".to_string()].as_slice(), true));
    // The same with the slot turned off, also when there is room.
    put(&mgr, &[loaded("big", 11 * GIB, 1, 11 * GIB, 0)]).await;
    mgr.config.write().await.residency.embedding_slot = false;
    let a = arrange(&mgr, "embed").await;
    assert_eq!((a.leaving.as_slice(), a.side, state(&a)), (["big".to_string()].as_slice(), false, None));
    // Without a limit on the number of models there is nothing to make an exception from.
    let mut cfg = mgr.config.write().await;
    (cfg.residency.embedding_slot, cfg.max_loaded_models) = (true, 0);
    drop(cfg);
    let a = arrange(&mgr, "embed").await;
    assert!(a.leaving.is_empty() && !a.side && a.note.is_none());
}

#[tokio::test]
async fn a_large_embedding_model_is_an_ordinary_model() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    mgr.catalog.write().await.iter_mut().find(|e| e.id == "embed").unwrap().size_bytes = 2 * GIB;
    put(&mgr, &[loaded("big", 5 * GIB, 1, 5 * GIB, 0)]).await;
    let a = arrange(&mgr, "embed").await;
    assert_eq!((state(&a), a.side, a.leaving.len()), (Some(("too_large", "embed")), false, 1));
    // So is a small one with a context that makes it large, or a chat model turned into one.
    let wide = LoadParams { values: BTreeMap::from([("ctx_size".into(), json!(200_000))]), ..Default::default() };
    assert_eq!(state(&arrange_with(&mgr, "embed-2", &wide).await), Some(("too_large", "embed-2")));
    let turned = LoadParams { extra_args: vec!["--embeddings".into()], ..Default::default() };
    assert_eq!(state(&arrange_with(&mgr, "chat", &turned).await).map(|s| s.0), Some("too_large"));
}

#[tokio::test]
async fn a_chat_model_gets_what_it_would_get_alone() {
    let dir = tempfile::tempdir().unwrap();
    for total in [16, 18, 20, 22, 24, 28, 32, 48] {
        let mgr = manager(dir.path(), total * GIB).await;
        only(&mgr, &["big", "chat"]).await;
        for id in ["big", "chat"] {
            put(&mgr, &[]).await;
            let alone = arrange(&mgr, id).await;
            put(&mgr, &[embedder("embed", GIB, 5)]).await;
            let a = arrange(&mgr, id).await;
            assert_eq!(a.spec.context, alone.spec.context, "{id} on {total} GiB");
            let budget = mgr.memory_budget().await;
            let fits = alone.spec.required_bytes() <= budget;
            assert_eq!(a.spec.required_bytes() + a.staying.iter().map(|(_, m)| m).sum::<u64>() <= budget, fits, "{id} on {total} GiB");
            match state(&a).unwrap().0 {
                "stays" => assert!(a.leaving.is_empty()),
                "leaves" => assert_eq!((a.leaving.as_slice(), a.replaced), (["embed".to_string()].as_slice(), 0)),
                other => panic!("{other}"),
            }
        }
    }
}

#[tokio::test]
async fn the_embedding_model_makes_way_when_it_must_and_the_note_says_why() {
    let dir = tempfile::tempdir().unwrap();
    // "chat" with 32768 tokens takes about 16.2 GiB; the budget is 16.8.
    let mgr = manager(dir.path(), 24 * GIB).await;
    mgr.config.write().await.memory_budget_fraction = 0.7;
    let params = LoadParams { values: BTreeMap::from([("ctx_size".into(), json!(32_768))]), ..Default::default() };
    put(&mgr, &[embedder("embed", GIB, 5)]).await;
    let a = arrange_with(&mgr, "chat", &params).await;
    assert_eq!((state(&a), a.note.as_ref().unwrap().reason), (Some(("leaves", "embed")), Some("memory")));
    assert_eq!(a.leaving, ["embed"]);
    // The load goes on without it, up to the engine this test doesn't have.
    let err = mgr.load("chat", Some(params.clone()), LoadOptions::default()).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
    // While it answers, the switch waits as for any other model.
    let lease = RequestLease::acquire(mgr.instances.read().await["embed"].clone());
    assert!(mgr.load("chat", Some(params.clone()), LoadOptions::default()).await.err().unwrap().is::<ModelBusy>());
    drop(lease);
    // Pinned and with a context the user chose, only the user can send it away.
    mgr.set_pinned("embed", true).await.unwrap();
    let refused = mgr.load("chat", Some(params.clone()), LoadOptions::default()).await.err().unwrap();
    assert_eq!(refused.downcast_ref::<ModelPinned>().unwrap().models, ["embed"]);
    let confirmed = LoadOptions { replace_pinned: true, ..Default::default() };
    let err = mgr.load("chat", Some(params), confirmed).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
}

#[tokio::test]
async fn a_pinned_embedding_model_keeps_its_room() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    only(&mgr, &["chat", "embed"]).await;
    // Just enough for 32768 tokens alone, with the 1 GiB an automatic context leaves.
    let params = LoadParams { values: BTreeMap::from([("ctx_size".into(), json!(32_768))]), ..Default::default() };
    let spec = mgr.plan_alone("chat", &params).await.unwrap();
    let needed = spec.required_bytes() - spec.prompt_cache.unwrap().bytes;
    let fraction = (needed + GIB) as f64 / (24 * GIB) as f64 + 0.0001;
    mgr.config.write().await.memory_budget_fraction = fraction;
    // Not pinned: a tenant of 1.4 GiB doesn't fit beside it and doesn't shorten the context.
    put(&mgr, &[embedder("embed", 1434 * MIB, 5)]).await;
    let a = arrange(&mgr, "chat").await;
    assert_eq!((state(&a), a.note.as_ref().unwrap().reason), (Some(("leaves", "embed")), Some("performance")));
    assert_eq!(a.spec.context, Some(32_768));
    // Pinned: it stays, and the note says what that costs.
    mgr.set_pinned("embed", true).await.unwrap();
    let a = arrange(&mgr, "chat").await;
    assert_eq!((state(&a), a.note.as_ref().unwrap().context_alone), (Some(("stays", "embed")), Some(32_768)));
    assert_eq!((a.spec.context, a.leaving.len()), (Some(16_384), 0));
    // Not loaded, its room is held back all the same. It needs less than 1 GiB here, so
    // the context stays.
    put(&mgr, &[]).await;
    let a = arrange(&mgr, "chat").await;
    assert_eq!((state(&a), a.spec.context), (Some(("reserved", "embed")), Some(32_768)));
    let note = a.note.unwrap();
    assert!(note.pinned && note.bytes < GIB && note.context_alone.is_none());
    assert!(a.spec.required_bytes() + note.bytes <= mgr.memory_budget().await);
    // Where even that is too much, the chat model still loads.
    mgr.config.write().await.memory_budget_fraction = (needed + 100 * MIB) as f64 / (24 * GIB) as f64;
    let a = arrange_with(&mgr, "chat", &params).await;
    assert_eq!((state(&a), a.leaving.len()), (Some(("no_room", "embed")), 0));
    assert!(a.spec.required_bytes() <= mgr.memory_budget().await);
}

#[tokio::test]
async fn the_prompt_cache_leaves_room_for_an_embedding_model() {
    let dir = tempfile::tempdir().unwrap();
    // 20.4 GiB; "big" needs 10.8, so its cache of 8 GiB just fits alone.
    let mgr = manager(dir.path(), 24 * GIB).await;
    only(&mgr, &["big"]).await;
    let alone = arrange(&mgr, "big").await;
    assert_eq!(alone.spec.prompt_cache.as_ref().unwrap().source, "engine");
    let mgr = manager(dir.path(), 24 * GIB).await;
    let a = arrange(&mgr, "big").await;
    let cache = a.spec.prompt_cache.as_ref().unwrap();
    assert_eq!((cache.source, a.note.is_none()), ("auto", true));
    assert!(cache.limit_mib >= 6912, "{cache:?}");
    // With the cache full, the embedding model still loads beside it.
    put(&mgr, &[loaded("big", a.est, 1, a.est, 0)]).await;
    assert_eq!(state(&arrange(&mgr, "embed-2").await), Some(("beside", "embed-2")));
}

#[tokio::test]
async fn an_engine_that_takes_all_it_gets_leaves_the_slot_when_it_costs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    {
        // Like splash: the cap is what the budget leaves.
        let mut engines = mgr.engines.write().await;
        let mut capped = engines[0].clone();
        capped.manifest.id = "capped".into();
        capped.manifest.embedding = None;
        capped.manifest.params.retain(|p| p.key == "threads");
        let cap = &mut capped.manifest.params[0];
        (cap.key, cap.kind, cap.args) = ("max_memory".into(), "string".into(), vec!["--max-memory".into(), "{value}".into()]);
        cap.memory_limit = true;
        cap.auto = Some(crate::engine::AutoRule { free_fraction: Some(1.0), ..Default::default() });
        engines.push(capped);
        mgr.catalog.write().await[0].engines = vec!["capped".into()];
    }
    let budget = mgr.memory_budget().await;
    // It wants 10.8 GiB of 20.4: the cap leaves the slot free.
    let a = arrange(&mgr, "big").await;
    assert!(a.note.is_none() && a.spec.memory_limit.unwrap() + 1100 * MIB <= budget, "{:?}", a.spec.memory_limit);
    put(&mgr, &[loaded("big", a.est, 1, a.est, 0)]).await;
    assert_eq!(state(&arrange(&mgr, "embed").await), Some(("beside", "embed")));
    // A model that wants more than there is keeps all of it, and the note says so.
    put(&mgr, &[embedder("embed", GIB, 5)]).await;
    mgr.catalog.write().await[0].size_bytes = 20 * GIB;
    let a = arrange(&mgr, "big").await;
    assert_eq!((state(&a), a.note.as_ref().unwrap().reason), (Some(("leaves", "embed")), Some("performance")));
    assert!(a.spec.memory_limit.unwrap() + 256 * MIB > budget);
    // Unless the user pinned the embedding model.
    mgr.set_pinned("embed", true).await.unwrap();
    let a = arrange(&mgr, "big").await;
    assert_eq!((state(&a), a.leaving.len()), (Some(("stays", "embed")), 0));
}

#[tokio::test]
async fn a_crashed_embedding_model_is_cleared_by_the_next_load() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    let dead = embedder("embed", GIB, 5);
    dead.failed.store(true, Ordering::Relaxed);
    put(&mgr, &[dead]).await;
    assert_eq!(arrange(&mgr, "big").await.leaving, ["embed"]);
}

#[tokio::test]
async fn with_two_chat_models_allowed_a_switch_still_finds_room() {
    let dir = tempfile::tempdir().unwrap();
    // 20.4 GiB: "big" and an embedding model are loaded, "chat" needs about 12.
    let mgr = manager(dir.path(), 24 * GIB).await;
    mgr.config.write().await.max_loaded_models = 2;
    for pinned in [false, true] {
        mgr.set_pinned("embed", pinned).await.unwrap();
        put(&mgr, &[loaded("big", 11 * GIB, 1, 11 * GIB, 0), embedder("embed", GIB, 2)]).await;
        let a = arrange(&mgr, "chat").await;
        assert_eq!((a.leaving.as_slice(), state(&a)), (["big".to_string()].as_slice(), Some(("stays", "embed"))));
        let err = mgr.load("chat", None, LoadOptions::default()).await.err().unwrap();
        assert!(err.to_string().contains("engine executable is missing"), "{err}");
        // Where the embedding model alone makes enough room, the other chat model stays.
        put(&mgr, &[loaded("big", 7 * GIB, 1, 7 * GIB, 0), embedder("embed", 1434 * MIB, 2)]).await;
        let params = LoadParams { values: BTreeMap::from([("ctx_size".into(), json!(8192))]), ..Default::default() };
        let gone = if pinned { "big" } else { "embed" };
        assert_eq!(arrange_with(&mgr, "chat", &params).await.leaving, [gone]);
    }
    // No room beside a large chat model: the slot changes hands and the chat model goes too.
    mgr.set_pinned("embed", false).await.unwrap();
    put(&mgr, &[loaded("big", 20 * GIB, 1, 20 * GIB, 0), embedder("embed", 300 * MIB, 2)]).await;
    assert_eq!(arrange(&mgr, "embed-2").await.leaving, ["embed", "big"]);
}

#[tokio::test]
async fn a_pinned_embedding_model_counts_behind_a_loaded_one() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    mgr.set_pinned("embed-2", true).await.unwrap();
    put(&mgr, &[embedder("embed", 300 * MIB, 2)]).await;
    let a = arrange(&mgr, "big").await;
    let note = a.note.as_ref().unwrap();
    assert_eq!((note.state, note.model_id.as_str()), ("stays", "embed"));
    assert!(note.bytes > GIB, "room for the pinned one: {}", note.bytes);
}

#[tokio::test]
async fn a_forced_load_is_the_one_the_preview_showed() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    let program = dir.path().join("llama-server");
    std::fs::write(&program, "#!/bin/sh\nsleep 5\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("chat.gguf"), "x").unwrap();
    mgr.config.write().await.memory_budget_fraction = 0.73;
    put(&mgr, &[embedder("embed", 700 * MIB, 2)]).await;
    let shown = arrange(&mgr, "chat").await;
    assert_eq!((shown.spec.context, state(&shown)), (Some(32_768), Some(("stays", "embed"))));
    if cfg!(unix) {
        let forced = LoadOptions { force: true, ..Default::default() };
        let loaded = mgr.load("chat", None, forced).await.unwrap();
        assert_eq!((loaded.instance.context, loaded.unloaded.len()), (Some(32_768), 0));
        mgr.unload_all().await;
    }
}

#[tokio::test]
async fn splash_keeps_its_automatic_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 16 * GIB).await;
    let splash = crate::engine::BUILTIN.iter().find(|(n, _)| *n == "splash.toml").unwrap().1;
    {
        let mut engines = mgr.engines.write().await;
        let mut eng = engines[0].clone();
        eng.manifest = toml::from_str(splash).unwrap();
        engines.push(eng);
        let mut catalog = mgr.catalog.write().await;
        catalog[0].engines = vec!["splash".into()];
        catalog[0].size_bytes = 6 * GIB;
    }
    mgr.config.write().await.memory_budget_fraction = 0.5;
    let sizes = |a: &Arrangement| {
        let at = a.spec.args.iter().position(|x| x == "--expert-memory").unwrap();
        a.spec.args[at + 1].clone()
    };
    let with = arrange(&mgr, "big").await;
    // A cap the user gave the experts can leave no room for less; that is no error.
    let tight = LoadParams { values: BTreeMap::from([("expert_memory".into(), json!("7900M"))]), ..Default::default() };
    assert_eq!(state(&arrange_with(&mgr, "big", &tight).await), Some(("no_room", "embed-2")));
    only(&mgr, &["big"]).await;
    assert_eq!(sizes(&with), sizes(&arrange(&mgr, "big").await));
}

#[tokio::test]
async fn an_idle_embedding_model_makes_way_for_tuning() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    let left = || async { mgr.instances.read().await.contains_key("embed") };
    let base = LoadParams::default();
    // It stays when loading the model would leave it, except for the longest context.
    put(&mgr, &[embedder("embed", 300 * MIB, 5)]).await;
    let small = LoadParams { values: BTreeMap::from([("ctx_size".into(), json!(8192))]), ..Default::default() };
    mgr.make_way_for_tuning("chat", &small, false).await.unwrap();
    assert!(left().await);
    mgr.make_way_for_tuning("chat", &small, true).await.unwrap();
    assert!(!left().await);
    // Where a load would unload it, tuning does too, so the trials get as much room.
    mgr.catalog.write().await[0].size_bytes = 20 * GIB;
    put(&mgr, &[embedder("embed", GIB, 5)]).await;
    assert_eq!(arrange(&mgr, "big").await.leaving, ["embed"]);
    mgr.make_way_for_tuning("big", &base, false).await.unwrap();
    assert!(!left().await);
    // Not while it answers, and never when it is pinned.
    put(&mgr, &[embedder("embed", GIB, 5)]).await;
    let lease = RequestLease::acquire(mgr.instances.read().await["embed"].clone());
    mgr.make_way_for_tuning("big", &base, true).await.unwrap();
    assert!(left().await);
    drop(lease);
    mgr.set_pinned("embed", true).await.unwrap();
    mgr.make_way_for_tuning("big", &base, true).await.unwrap();
    assert!(left().await);
}

#[tokio::test]
async fn nothing_loads_once_the_app_is_quitting() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(dir.path(), 24 * GIB).await;
    mgr.no_more_loads();
    let err = mgr.load("chat", None, LoadOptions::default()).await.err().unwrap();
    assert_eq!(err.to_string(), "the app is quitting");
}
