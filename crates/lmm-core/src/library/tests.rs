use super::*;
use crate::config::{LoadParams, ModelProfile};
use crate::detect::gguf::GgufInfo;
use crate::events::Draft;
use crate::manager::tests::{loaded, test_manager};
use crate::monitor::RequestRecord;
use crate::requests::{Entry, Kind};
use serde_json::Value;

const GB: u64 = 1 << 30;

/// About 0.5 MiB of KV cache per token at f16: 4 GiB for 8192 tokens.
fn layout() -> GgufInfo {
    GgufInfo {
        architecture: Some("demo".into()),
        context_length: Some(32768),
        block_count: Some(32),
        embedding_length: Some(4096),
        head_count: Some(32),
        head_count_kv: Some(32),
        ..Default::default()
    }
}

/// A manager whose one model, "big", is a real file and has a known layout.
async fn library_of(dir: &Path, total: u64, size: u64) -> Arc<Manager> {
    let mgr = test_manager(dir, total);
    std::fs::write(dir.join("big.gguf"), "x").unwrap();
    let mut catalog = mgr.catalog.write().await;
    catalog[0].size_bytes = size;
    catalog[0].gguf = Some(layout());
    drop(catalog);
    mgr
}

async fn row(mgr: &Arc<Manager>, id: &str) -> Value {
    let all = read(mgr).await;
    all["models"].as_array().unwrap().iter().find(|m| m["id"] == id).cloned().unwrap_or_else(|| panic!("{id} in {all}"))
}

async fn code(mgr: &Arc<Manager>, id: &str) -> String {
    let fit = row(mgr, id).await["fit"].clone();
    assert_eq!(fit["level"] == "fits", fit["code"] == "fits", "{fit}");
    fit["code"].as_str().unwrap().to_owned()
}

async fn save(mgr: &Manager, values: Value) {
    let load = LoadParams { values: serde_json::from_value(values).unwrap(), ..Default::default() };
    mgr.set_profile("big", ModelProfile { load, ..Default::default() }).await.unwrap();
}

#[tokio::test]
async fn fits_is_the_plan_of_a_load_with_the_saved_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    let budget = mgr.memory_budget().await;
    let fit = row(&mgr, "big").await["fit"].clone();
    let params = mgr.effective_params("big", None).await;
    let (spec, ..) = mgr.plan_launch("big", &params, 1).await.unwrap();
    assert_eq!(
        fit,
        json!({"level": "fits", "code": "fits", "needed_bytes": spec.required_bytes(), "limit_bytes": budget, "ctx_size": spec.context})
    );

    // A saved context counts. 131072 tokens take 64 GiB by themselves.
    save(&mgr, json!({"ctx_size": 4096})).await;
    let small = row(&mgr, "big").await["fit"].clone();
    assert_eq!(small["ctx_size"], 4096);
    save(&mgr, json!({"ctx_size": 131072})).await;
    let large = row(&mgr, "big").await["fit"].clone();
    assert_eq!((large["level"].as_str(), large["code"].as_str()), (Some("uncertain"), Some("over_budget")));
    assert!(large["needed_bytes"].as_u64().unwrap() > budget);
    assert!(small["needed_bytes"].as_u64().unwrap() < budget);
}

#[tokio::test]
async fn a_model_close_to_the_limit_is_not_promised() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    // Without a prompt cache, which would shrink with the limit.
    save(&mgr, json!({"ctx_size": 4096, "cache_ram": 0})).await;
    let needed = row(&mgr, "big").await["fit"]["needed_bytes"].as_u64().unwrap();
    let limit_to = |bytes: u64| {
        let mgr = mgr.clone();
        async move { mgr.config.write().await.memory_budget_fraction = bytes as f64 / (64 * GB) as f64 }
    };
    limit_to(needed + GB / 2).await;
    assert_eq!(code(&mgr, "big").await, "tight");
    limit_to(needed + GB + GB / 100).await;
    assert_eq!(code(&mgr, "big").await, "fits");
    limit_to(needed - GB / 100).await;
    assert_eq!(code(&mgr, "big").await, "over_budget");
}

#[tokio::test]
async fn an_automatic_context_that_was_shortened_to_fit_counts_as_fitting() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 24 * GB, 10 * GB).await;
    let fit = row(&mgr, "big").await["fit"].clone();
    assert_eq!(fit["code"], "fits");
    assert!(fit["ctx_size"].as_u64().unwrap() < 32768, "{fit}");
}

#[tokio::test]
async fn loaded_models_do_not_count_but_other_programs_do() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    let budget = mgr.memory_budget().await;
    mgr.instances.write().await.insert("other".into(), loaded("other", 30 * GB, 1, 30 * GB, 0));
    assert_eq!(row(&mgr, "big").await["fit"]["limit_bytes"], budget);
    mgr.set_other_programs(&[("Ollama", 5 * GB)]).await;
    assert_eq!(row(&mgr, "big").await["fit"]["limit_bytes"], budget - 5 * GB);
    mgr.config.write().await.count_other_programs = false;
    assert_eq!(row(&mgr, "big").await["fit"]["limit_bytes"], budget);
}

#[tokio::test]
async fn what_cannot_be_estimated_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    save(&mgr, json!({"ubatch_size": "many"})).await;
    let failed = row(&mgr, "big").await["fit"].clone();
    assert_eq!(
        failed,
        json!({"level": "uncertain", "code": "estimate_failed", "needed_bytes": null, "limit_bytes": null, "ctx_size": null})
    );
    save(&mgr, json!({})).await;

    mgr.catalog.write().await[0].gguf = None;
    assert_eq!(code(&mgr, "big").await, "no_metadata");
    // The file alone is larger than the limit, so the layout doesn't matter.
    mgr.catalog.write().await[0].size_bytes = 100 * GB;
    assert_eq!(code(&mgr, "big").await, "over_budget");

    std::fs::remove_file(dir.path().join("big.gguf")).unwrap();
    assert_eq!(code(&mgr, "big").await, "file_missing");
    let engines = std::mem::take(&mut *mgr.engines.write().await);
    let gone = row(&mgr, "big").await;
    assert_eq!((gone["fit"]["code"].as_str(), gone["runnable"].as_bool()), (Some("no_engine"), Some(false)));
    *mgr.engines.write().await = engines;
    let mut catalog = mgr.catalog.write().await;
    let mut hosted = catalog[0].clone();
    hosted.id = "hosted".into();
    hosted.path = None;
    hosted.model_ref = Some("owner/repo".into());
    let mut draft = catalog[0].clone();
    draft.id = "small-draft".into();
    draft.is_draft = true;
    draft.size_bytes = GB;
    catalog.extend([hosted, draft]);
    drop(catalog);
    assert_eq!(code(&mgr, "hosted").await, "remote_reference");
    let draft = row(&mgr, "small-draft").await;
    assert_eq!((draft["fit"].is_null(), draft["runnable"].as_bool()), (true, Some(false)));
}

/// Plans "big" with a changed manifest and judges it the way `fit_of` does.
async fn judged(mgr: &Manager, change: impl Fn(&mut EngineManifest), limit: u64, card: Option<Card>) -> Fit {
    change(&mut mgr.engines.write().await[0].manifest);
    let params = mgr.effective_params("big", None).await;
    let spec = mgr.plan_within("big", &params, limit).await.unwrap();
    let manifest = mgr.engines.read().await[0].manifest.clone();
    judge(&mgr.entry("big").await.unwrap(), &spec, &manifest, limit, card.as_ref())
}

#[tokio::test]
async fn an_engine_that_picks_the_context_needs_a_cap_to_fit() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    let no_context = |m: &mut EngineManifest| m.params.retain(|p| p.key != "ctx_size");
    let fit = judged(&mgr, no_context, 40 * GB, None).await;
    assert_eq!((fit.code, fit.ctx_size), ("context_unknown", None));

    // With a cap the engine stays inside it, but only a cap above the estimate is comfortable.
    let splash = engine::BUILTIN.iter().find(|(n, _)| *n == "splash.toml").unwrap().1;
    let capped = |m: &mut EngineManifest| {
        *m = toml::from_str(splash).unwrap();
        m.params.iter_mut().for_each(|p| p.requires = None);
    };
    let fit = judged(&mgr, capped, 40 * GB, None).await;
    assert_eq!((fit.code, fit.limit_bytes), ("fits", Some(40 * GB)));
    assert!(fit.needed_bytes.unwrap() < 40 * GB, "the model's need, not the cap");
    save(&mgr, json!({"max_memory": "12G"})).await;
    let fit = judged(&mgr, capped, 40 * GB, None).await;
    assert_eq!((fit.code, fit.limit_bytes), ("memory_capped", Some(12 * GB)));
    save(&mgr, json!({"max_memory": "50G"})).await;
    let fit = judged(&mgr, capped, 40 * GB, None).await;
    assert_eq!((fit.code, fit.needed_bytes), ("over_budget", Some(50 * GB)));
}

#[tokio::test]
async fn a_model_too_large_for_the_graphics_card_is_uncertain() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    save(&mgr, json!({"ctx_size": 4096})).await;
    let card = |gb: u64, other: Option<u64>| Some(Card { adapter: Adapter::for_tests(gb * GB), other_used: other.map(|n| n * GB) });
    let same = |_: &mut EngineManifest| {};
    assert_eq!(judged(&mgr, same, 60 * GB, card(16, None)).await.code, "fits");
    let partial = judged(&mgr, same, 60 * GB, card(8, None)).await;
    assert_eq!((partial.code, partial.limit_bytes), ("gpu_partial", Some(8 * GB)));
    // What other programs hold on the card is gone.
    let partial = judged(&mgr, same, 60 * GB, card(16, Some(8))).await;
    assert_eq!((partial.code, partial.limit_bytes), ("gpu_partial", Some(8 * GB)));
    // Not on the card at all, by the user's choice.
    save(&mgr, json!({"ctx_size": 4096, "gpu_layers": "0"})).await;
    assert_eq!(judged(&mgr, same, 60 * GB, card(8, None)).await.code, "fits");
}

#[tokio::test]
async fn last_use_follows_a_renamed_model_and_leaves_tuning_out() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    assert!(row(&mgr, "big").await["last_used_ms"].is_null());
    let base = crate::monitor::now_ms();
    let add = |kind, id: &str, at: u64| {
        let record = RequestRecord { started_ms: base - at, status: 200, ..Default::default() };
        mgr.requests.add(Entry::new(kind, None, id, "llamacpp", record));
    };
    add(Kind::Request, "older-name", 1000);
    add(Kind::Request, "big", 5000);
    add(Kind::Tune, "big", 10);
    assert_eq!(row(&mgr, "big").await["last_used_ms"], base - 5000);
    mgr.ids.lock().unwrap().aliases.insert("older-name".into(), "big".into());
    assert_eq!(row(&mgr, "big").await["last_used_ms"], base - 1000);
}

#[tokio::test]
async fn one_file_counts_once_and_reading_emits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    let mut custom = mgr.catalog.read().await[0].clone();
    custom.id = "mine".into();
    custom.format = ModelFormat::Remote;
    custom.path = None;
    custom.model_ref = Some(dir.path().join("big.gguf").display().to_string());
    mgr.catalog.write().await.push(custom);
    mgr.events.emit(Draft::new("models_changed", "marker"));
    let before = mgr.events.recent().len();
    // Held by a load that takes its time: the library answers all the same.
    let _loading = mgr.load_lock.lock().await;
    let all = tokio::time::timeout(Duration::from_secs(20), read(&mgr)).await.unwrap();
    assert_eq!(all["total_bytes"], 10 * GB);
    assert_eq!(all["models"][1]["path"], all["models"][0]["path"]);
    assert_eq!(mgr.events.recent().len(), before);
}

#[tokio::test]
async fn only_a_known_file_can_be_revealed() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = library_of(dir.path(), 64 * GB, 10 * GB).await;
    let answer = |id: &str| {
        let mgr = mgr.clone();
        let id = id.to_owned();
        async move {
            let r = reveal(State(mgr), UrlPath(id)).await;
            let status = r.status();
            let body = axum::body::to_bytes(r.into_body(), 1 << 16).await.unwrap();
            (status.as_u16(), serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"].as_str().unwrap_or("").to_owned())
        }
    };
    assert_eq!(answer("../../etc").await, (404, "unknown_model".into()));
    std::fs::remove_file(dir.path().join("big.gguf")).unwrap();
    assert_eq!(answer("big").await, (404, "file_missing".into()));
    let mut catalog = mgr.catalog.write().await;
    catalog[0].path = None;
    catalog[0].model_ref = Some("owner/repo".into());
    drop(catalog);
    assert_eq!(answer("big").await, (409, "no_local_file".into()));
}

#[test]
fn the_path_stays_one_argument() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a b;$(x) & -c.gguf");
    std::fs::write(&file, "x").unwrap();
    let command = reveal_command(&file);
    let args: Vec<_> = command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    if cfg!(target_os = "macos") {
        assert_eq!(args, ["-R".to_owned(), file.display().to_string()]);
    } else if !cfg!(windows) {
        assert_eq!(args, [dir.path().display().to_string()]);
    }
}
