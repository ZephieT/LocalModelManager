use super::super::tests::{loaded, test_manager};
use super::super::LoadOptions;
use super::*;
use crate::config::ModelProfile;

const GIB: u64 = 1 << 30;

fn device(id: &str) -> Caller {
    Caller::Remote(id.into())
}

fn model(secs: u64) -> Option<Limit> {
    Some(Limit { secs, source: "model" })
}

fn default(secs: u64) -> Option<Limit> {
    Some(Limit { secs, source: "default" })
}

fn request(secs: u64) -> Option<Limit> {
    Some(Limit { secs, source: "request" })
}

#[test]
fn keep_alive_reads_what_ollama_and_lm_studio_send() {
    let keep = |v: Value| Keep::parse(&v);
    assert_eq!(keep(json!(300)), Some(Keep::Secs(300)));
    assert_eq!(keep(json!(0)), Some(Keep::Secs(0)));
    assert_eq!(keep(json!("0")), Some(Keep::Secs(0)));
    assert_eq!(keep(json!("5m")), Some(Keep::Secs(300)));
    assert_eq!(keep(json!("1h30m")), Some(Keep::Secs(5400)));
    assert_eq!(keep(json!("1.5h")), Some(Keep::Secs(5400)));
    assert_eq!(keep(json!("250ms")), Some(Keep::Secs(1)));
    for forever in [json!(-1), json!("-1"), json!("-1m")] {
        assert_eq!(keep(forever), Some(Keep::Forever));
    }
    for bad in [json!(null), json!(true), json!(""), json!("-"), json!("5 minutes"), json!("m"), json!("inf"), json!("NaN"), json!([5])] {
        assert_eq!(keep(bad.clone()), None, "{bad}");
    }
}

#[test]
fn a_model_loaded_by_hand_only_follows_its_own_limit() {
    let r = Residency::default();
    r.claim_by_user();
    r.used_by(&Caller::Local);
    r.set_keep(&Caller::Local, Keep::Secs(1));
    r.used_by(&device("a"));
    r.set_keep(&device("a"), Keep::Secs(1));
    assert_eq!(r.origin(), "user");
    assert_eq!(r.limit(None, 30), None);
    assert_eq!(r.limit(Some(5), 30), model(300));
}

#[test]
fn a_local_client_may_pass_the_default_but_not_the_models_limit() {
    let r = Residency::default();
    r.used_by(&Caller::Local);
    assert_eq!(r.limit(None, 0), None);
    assert_eq!(r.limit(None, 30), default(1800));
    assert_eq!(r.limit(Some(5), 30), model(300));
    assert_eq!(r.limit(Some(0), 30), None, "0 is never for this model");
    r.set_keep(&Caller::Local, Keep::Secs(300));
    assert_eq!(r.limit(Some(0), 30), None, "whatever a request asks");
    r.0.lock().unwrap().keep = None;

    r.set_keep(&Caller::Local, Keep::Secs(3600));
    assert_eq!(r.limit(None, 0), request(3600));
    assert_eq!(r.limit(None, 30), request(3600));
    assert_eq!(r.limit(Some(5), 30), model(300));
    r.set_keep(&Caller::Local, Keep::Secs(60));
    assert_eq!(r.limit(Some(5), 30), request(60));
    r.set_keep(&Caller::Local, Keep::Forever);
    assert_eq!(r.limit(None, 30), None);
    assert_eq!(r.limit(Some(5), 30), model(300));

    // Pressing Load takes the client's limit away.
    r.claim_by_user();
    assert_eq!(r.limit(None, 30), None);
}

#[test]
fn a_shared_device_can_only_shorten_the_load_it_alone_uses() {
    let (a, b) = (device("a"), device("b"));
    let r = Residency::default();
    r.used_by(&a);
    assert_eq!(r.origin(), "remote");
    r.set_keep(&a, Keep::Secs(3600));
    assert_eq!(r.limit(None, 30), default(1800), "never past the global limit");
    r.set_keep(&a, Keep::Forever);
    assert_eq!(r.limit(None, 30), default(1800), "can't keep it for good");
    r.set_keep(&a, Keep::Secs(60));
    assert_eq!(r.limit(None, 30), request(60));

    // Another device didn't load it, and once it uses the model neither has a say.
    r.set_keep(&b, Keep::Secs(1));
    assert_eq!(r.limit(None, 30), request(60));
    r.used_by(&b);
    assert_eq!(r.limit(None, 30), default(1800));
    r.set_keep(&a, Keep::Secs(1));
    r.set_keep(&b, Keep::Secs(1));
    assert_eq!(r.limit(None, 30), default(1800));
    assert!(!r.owned_by("a") && !r.owned_by("b"));

    // A client on this computer takes it over.
    r.used_by(&Caller::Local);
    assert_eq!(r.origin(), "client");
    r.used_by(&a);
    r.set_keep(&a, Keep::Secs(1));
    assert_eq!(r.limit(None, 30), default(1800));
}

/// A manager with one loaded model per id. Each was last used `idle` seconds ago.
async fn with_loaded(dir: &std::path::Path, ids: &[(&str, u64)]) -> Arc<Manager> {
    let mgr = test_manager(dir, 64 * GIB);
    for (id, idle) in ids {
        let mut entry = mgr.catalog.read().await[0].clone();
        entry.id = id.to_string();
        mgr.catalog.write().await.push(entry);
        mgr.instances.write().await.insert(id.to_string(), loaded(id, GIB, now() - idle, GIB, 0));
    }
    mgr
}

async fn instance(mgr: &Manager, id: &str) -> Arc<Instance> {
    mgr.instances.read().await[id].clone()
}

async fn loaded_ids(mgr: &Manager) -> Vec<String> {
    let mut ids: Vec<String> = mgr.instances.read().await.keys().cloned().collect();
    ids.sort();
    ids
}

fn unloads(mgr: &Manager) -> Vec<(String, &'static str, Value)> {
    let events = mgr.events.recent();
    let unloaded = events.iter().filter(|e| e.code == "model_unloaded");
    unloaded.map(|e| (e.model_id.clone().unwrap(), e.reason.unwrap(), e.data.clone().unwrap_or_default())).collect()
}

#[tokio::test]
async fn the_sweep_unloads_what_is_due_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[("byhand", 9000), ("client", 9000), ("fresh", 10), ("pinned", 9000), ("busy", 9000)]).await;
    for id in ["client", "fresh", "pinned", "busy"] {
        mgr.used_by(&*instance(&mgr, id).await, &Caller::Local);
    }
    mgr.loaded_by_user(&*instance(&mgr, "byhand").await);
    // Nothing is unloaded by default.
    mgr.sweep_idle().await;
    assert_eq!(loaded_ids(&mgr).await.len(), 5);

    mgr.config.write().await.residency.idle_unload_minutes = 30;
    mgr.config.write().await.residency.pinned.insert("pinned".into());
    let lease = RequestLease::acquire(instance(&mgr, "busy").await);
    assert_eq!(mgr.residency_view(&lease).await.unwrap().unload_at, None);
    mgr.sweep_idle().await;
    assert_eq!(loaded_ids(&mgr).await, ["busy", "byhand", "fresh", "pinned"]);
    let data = json!({"idle_limit": {"secs": 1800, "source": "default"}, "loaded_by": "client"});
    assert_eq!(unloads(&mgr), vec![("client".to_string(), "idle", data)]);

    // The idle time of the busy one starts when its answer ends.
    drop(lease);
    mgr.sweep_idle().await;
    assert!(loaded_ids(&mgr).await.contains(&"busy".to_string()));

    // A client's own time gives its own reason.
    let fresh = RequestLease::acquire(instance(&mgr, "fresh").await);
    mgr.keep_for(&fresh, &Caller::Local, Some(Keep::Secs(0)));
    drop(fresh);
    mgr.sweep_idle().await;
    assert_eq!(loaded_ids(&mgr).await, ["busy", "byhand", "pinned"]);
    assert_eq!(unloads(&mgr)[1].1, "keep_alive");

    // The limit set for the model also applies to one loaded by hand, from when it was set.
    let limit = ModelProfile { idle_unload_minutes: Some(5), ..Default::default() };
    mgr.set_profile("byhand", limit).await.unwrap();
    mgr.sweep_idle().await;
    assert!(loaded_ids(&mgr).await.contains(&"byhand".to_string()));
    let view = mgr.residency_view(&*instance(&mgr, "byhand").await).await.unwrap();
    assert!((now() + 295..=now() + 300).contains(&view.unload_at.unwrap()), "{view:?}");
}

#[tokio::test]
async fn pins_are_saved_and_survive_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = test_manager(dir.path(), 64 * GIB);
    assert!(mgr.set_pinned("missing", true).await.is_err());
    mgr.set_pinned("big", true).await.unwrap();
    assert!(mgr.is_pinned("big").await);
    assert!(config::load_config(dir.path()).unwrap().residency.pinned.contains("big"));
    // The id is published, so the next scan keeps it on this file.
    let mut catalog = mgr.catalog.read().await.clone();
    let settled = mgr.settle_ids(&mut catalog).await;
    mgr.commit_ids(settled).await;
    mgr.ids.lock().unwrap().aliases.insert("older-name".into(), "big".into());
    mgr.set_pinned("older-name", false).await.unwrap();
    assert!(!mgr.is_pinned("big").await);
    let codes: Vec<_> = mgr.events.recent().iter().map(|e| e.code).collect();
    assert_eq!(codes, ["model_pinned", "model_unpinned"]);
}

#[tokio::test]
async fn a_pinned_model_is_replaced_only_when_the_user_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[("a", 100), ("b", 50)]).await;
    mgr.config.write().await.max_loaded_models = 2;
    mgr.set_pinned("a", true).await.unwrap();
    // The pinned one is older, but the other one goes.
    assert_eq!(mgr.switch_victims("big").await, ["b"]);
    mgr.config.write().await.max_loaded_models = 1;
    let refused = mgr.load("big", None, LoadOptions::default()).await.err().unwrap();
    assert_eq!(refused.downcast_ref::<ModelPinned>().unwrap().models, ["a"]);
    // A client's request doesn't wait for it either.
    let start = Instant::now();
    let refused = mgr.instance_for("big", false).await.err().unwrap();
    assert!(refused.is::<ModelPinned>() && start.elapsed() < Duration::from_secs(1));
    let event = mgr.events.recent().last().unwrap().clone();
    assert_eq!((event.code, event.reason, event.model_id.as_deref()), ("switch_refused", Some("pinned"), Some("big")));
    assert_eq!(loaded_ids(&mgr).await, ["a", "b"]);
    // Once confirmed, the load goes on, up to the engine this test doesn't have.
    let confirmed = LoadOptions { replace_pinned: true, ..Default::default() };
    let err = mgr.load("big", None, confirmed).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
}

#[tokio::test]
async fn a_crashed_pinned_model_is_in_nobodys_way() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[("dead", 50), ("alive", 100)]).await;
    mgr.set_pinned("dead", true).await.unwrap();
    instance(&mgr, "dead").await.failed.store(true, Ordering::Relaxed);
    // It goes before a model that still answers, although it is pinned and newer.
    mgr.config.write().await.max_loaded_models = 2;
    assert_eq!(mgr.switch_victims("big").await, ["dead"]);
    let err = mgr.instance_for("big", false).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
}

#[tokio::test]
async fn a_switch_waits_for_the_answer_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[("a", 0)]).await;
    mgr.config.write().await.residency.switch_wait_secs = 1;
    let lease = RequestLease::acquire(instance(&mgr, "a").await);
    let start = Instant::now();
    let refused = mgr.instance_for("big", false).await.err().unwrap();
    assert!(refused.is::<ModelBusy>(), "{refused}");
    assert!((Duration::from_secs(1)..Duration::from_secs(3)).contains(&start.elapsed()));
    assert_eq!(mgr.events.recent().last().unwrap().reason, Some("busy"));

    mgr.config.write().await.residency.switch_wait_secs = 20;
    let start = Instant::now();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        drop(lease);
    });
    // The switch goes on as soon as the answer ends, up to the engine this test doesn't have.
    let err = mgr.instance_for("big", false).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
    assert!((Duration::from_millis(300)..Duration::from_secs(5)).contains(&start.elapsed()));

    // 0 refuses at once, as before 1.2.
    mgr.config.write().await.residency.switch_wait_secs = 0;
    let _lease = RequestLease::acquire(instance(&mgr, "a").await);
    let start = Instant::now();
    assert!(mgr.instance_for("big", false).await.err().unwrap().is::<ModelBusy>());
    assert!(start.elapsed() < Duration::from_millis(500));
}

/// The client of the request that switches models goes away while the old engine is still
/// ending. The old model must not stay "stopping" and refuse every request from then on.
#[cfg(unix)]
#[tokio::test]
async fn a_switch_whose_client_leaves_still_finishes_the_unload() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[]).await;
    let spec = crate::process::tests::shell("trap 'sleep 1; exit 0' INT; echo up; while :; do sleep 0.1; done", &[]);
    let engine = crate::process::spawn(&spec).unwrap();
    let mut old = Arc::try_unwrap(loaded("a", GIB, 0, GIB, 0)).ok().unwrap();
    old.proc_ = Some(engine.clone());
    mgr.instances.write().await.insert("a".into(), Arc::new(old));
    while !engine.logs.tail(5).iter().any(|l| l == "up") {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let gone = tokio::time::timeout(Duration::from_millis(300), mgr.unload("a")).await;
    assert!(gone.is_err(), "the engine takes a second to end");
    assert_eq!(*instance(&mgr, "a").await.state.read().await, InstanceState::Stopping);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(loaded_ids(&mgr).await, [] as [&str; 0]);
    assert_eq!(unloads(&mgr).len(), 1);
}

/// A request for the model that is still ending starts it again instead of failing.
#[tokio::test]
async fn a_request_for_a_model_that_is_stopping_loads_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[("big", 0)]).await;
    *instance(&mgr, "big").await.state.write().await = InstanceState::Stopping;
    // As far as the engine this test doesn't have.
    let err = mgr.instance_for("big", false).await.err().unwrap();
    assert!(err.to_string().contains("engine executable is missing"), "{err}");
}

#[tokio::test]
async fn an_ollama_unload_request_respects_pins_and_running_answers() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = with_loaded(dir.path(), &[("a", 0)]).await;
    mgr.release("big", &Caller::Local).await.unwrap();
    assert!(mgr.release("missing", &Caller::Local).await.unwrap_err().is::<ModelUnavailable>());
    // Outside a shared device's request there is nobody to approve.
    assert!(mgr.release("a", &device("x")).await.unwrap_err().is::<ModelUnavailable>());
    let lease = RequestLease::acquire(instance(&mgr, "a").await);
    assert!(mgr.release("a", &Caller::Local).await.unwrap_err().is::<ModelBusy>());
    drop(lease);
    mgr.set_pinned("a", true).await.unwrap();
    assert!(mgr.release("a", &Caller::Local).await.unwrap_err().is::<NotYours>());
    mgr.set_pinned("a", false).await.unwrap();
    // Also by the name the engine reports, which local clients may use.
    *instance(&mgr, "a").await.upstream_model.write().await = "engine-name".into();
    mgr.release("engine-name", &Caller::Local).await.unwrap();
    assert!(loaded_ids(&mgr).await.is_empty());
    assert_eq!(unloads(&mgr)[0].1, "client_request");
}
