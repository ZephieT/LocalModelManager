//! System notifications for what happens while the user isn't looking at the window: a
//! model that failed, and a speed test or tuning that ended. They come from the manager's
//! event stream and never contain the engine's own output.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lmm_core::config::DesktopPrefs;
use lmm_core::events::Event;
use lmm_core::manager::InstanceState;
use lmm_core::Manager;
use tauri::{AppHandle, Manager as _};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::error::RecvError;

use crate::{menu, tray};

/// A client that retries makes the same model fail again and again.
const QUIET: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq)]
struct Note {
    title: &'static str,
    body: String,
}

/// What to say about an event, if the user wants to hear about it.
fn note(e: &Event, prefs: &DesktopPrefs) -> Option<Note> {
    let model = tray::shorten(e.model_id.as_deref()?);
    match e.code {
        "model_failed" if prefs.failures() => Some(match e.reason {
            Some("load") => {
                Note { title: "模型没有加载成功", body: format!("{model} 没有加载成功。打开窗口可以查看原因。") }
            }
            Some("exited") => Note {
                title: "模型停止运行了",
                body: format!("{model} 的引擎意外退出了。打开窗口可以查看原因，或重新加载。"),
            },
            _ => Note {
                title: "模型出错了", body: format!("{model} 运行时出错，已经停下。打开窗口可以查看原因，或重新加载。")
            },
        }),
        "job_finished" if prefs.tuning() => {
            let what = match e.reason {
                Some("bench") => "测速",
                Some("autotune") => "自动调参",
                _ => return None,
            };
            // A cancelled job ended because the user said so.
            match (e.data.as_ref()?["status"].as_str()?, what) {
                ("done", "测速") => {
                    Some(Note { title: "测速完成", body: format!("{model} 测完了，打开窗口可以看结果。") })
                }
                ("done", _) => Some(Note {
                    title: "自动调参完成", body: format!("{model} 调完了，打开窗口可以看结果，选用合适的参数。")
                }),
                ("failed", _) => Some(Note {
                    title: "测试没有完成", body: format!("{model} 的{what}中途出错了，打开窗口可以查看原因。")
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether a load that was under way is over. Loading a model that had failed first clears
/// what is left of the earlier try, which says nothing about this one.
fn ends_load(e: &Event) -> bool {
    match e.code {
        "model_ready" | "model_failed" => true,
        "model_unloaded" => e.reason != Some("cleared"),
        _ => false,
    }
}

/// Which models' failures were just told.
#[derive(Default)]
struct Told(HashMap<String, Instant>);

impl Told {
    /// Whether this failure is news. Each one starts the quiet time again, so a client
    /// that keeps retrying causes one notification.
    fn is_news(&mut self, model: &str, now: Instant) -> bool {
        self.0.retain(|_, at| now.duration_since(*at) < QUIET);
        self.0.insert(model.into(), now).is_none()
    }
}

/// Whether the user has the window in front of them, where the page shows all of this.
fn watching(app: &AppHandle) -> bool {
    app.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
}

pub fn install(app: &AppHandle, mgr: Arc<Manager>) {
    // A click on a notification opens the window.
    let handle = app.clone();
    if let Err(e) = app.notification().on_action(move |_| crate::show_main(&handle)) {
        tracing::warn!("clicks on notifications do nothing: {e}");
    }
    tauri::async_runtime::spawn(follow(app.clone(), mgr));
}

async fn follow(app: AppHandle, mgr: Arc<Manager>) {
    let mut events = mgr.events.subscribe();
    let mut closed = std::pin::pin!(mgr.events.closed());
    let mut told = Told::default();
    loop {
        let event = tokio::select! {
            () = &mut closed => return,
            event = events.recv() => event,
        };
        let e = match event {
            Ok(e) => e,
            Err(RecvError::Lagged(n)) => {
                tracing::warn!("{n} events came too fast to look at for notifications");
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        // The engines also end when the system shuts down.
        if crate::quitting(&app) {
            return;
        }
        if let Some(id) = e.model_id.as_ref().filter(|_| ends_load(&e)) {
            // Loaded from the tray menu: the user waits for this one.
            if app.state::<menu::Clicked>().done(id) && e.code == "model_failed" {
                let why = failure(&mgr, id).await;
                menu::tell(&app, &format!("{} 没有加载成功", tray::shorten(id)), menu::reason(&why));
                continue;
            }
        }
        let prefs = mgr.config.read().await.desktop.clone();
        let Some(note) = note(&e, &prefs) else {
            continue;
        };
        if watching(&app) {
            continue;
        }
        if e.code == "model_failed" && !told.is_news(e.model_id.as_deref().unwrap_or_default(), Instant::now()) {
            continue;
        }
        send(&app, note.title, &note.body);
    }
}

/// What the engine said, only to look for a known reason in it.
async fn failure(mgr: &Manager, id: &str) -> String {
    let instance = mgr.instances.read().await.get(id).cloned();
    match instance {
        Some(i) => match &*i.state.read().await {
            InstanceState::Failed(detail) => detail.clone(),
            _ => String::new(),
        },
        None => String::new(),
    }
}

pub fn send(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        tracing::warn!("cannot show a notification: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(code: &'static str, reason: &'static str, status: Option<&str>) -> Event {
        let events = lmm_core::events::Events::new();
        let mut draft = lmm_core::events::Draft::new(code, "raw engine output").model("m").reason(reason);
        draft.data = status.map(|s| serde_json::json!({"status": s}));
        (*events.emit(draft)).clone()
    }

    #[test]
    fn failures_are_told_by_default_and_tuning_only_when_asked_for() {
        let mut prefs = DesktopPrefs::default();
        for (reason, title) in [("load", "模型没有加载成功"), ("exited", "模型停止运行了"), ("fatal_log", "模型出错了")]
        {
            let note = note(&event("model_failed", reason, None), &prefs).unwrap();
            assert_eq!(note.title, title);
            assert!(note.body.starts_with("m ") && !note.body.contains("raw"), "{note:?}");
        }
        let done = event("job_finished", "autotune", Some("done"));
        assert_eq!(note(&done, &prefs), None);
        prefs.notify_tuning = Some(true);
        prefs.notify_failures = Some(false);
        assert_eq!(note(&done, &prefs).unwrap().title, "自动调参完成");
        assert_eq!(note(&event("job_finished", "bench", Some("done")), &prefs).unwrap().title, "测速完成");
        assert!(note(&event("job_finished", "bench", Some("failed")), &prefs).unwrap().body.contains("测速中途出错"));
        assert_eq!(note(&event("job_finished", "bench", Some("cancelled")), &prefs), None);
        assert_eq!(note(&event("job_finished", "engine_test", Some("done")), &prefs), None);
        assert_eq!(note(&event("model_failed", "load", None), &prefs), None);
        assert_eq!(note(&event("model_ready", "", None), &prefs), None);
    }

    #[test]
    fn clearing_an_earlier_failure_does_not_end_the_new_load() {
        assert!(!ends_load(&event("model_unloaded", "cleared", None)));
        assert!(!ends_load(&event("model_loading", "request", None)));
        for (code, reason) in [("model_failed", "load"), ("model_ready", ""), ("model_unloaded", "user"), ("model_unloaded", "replaced")] {
            assert!(ends_load(&event(code, reason, None)), "{code} {reason}");
        }
    }

    #[test]
    fn a_model_that_keeps_failing_is_told_once() {
        let mut told = Told::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert!(told.is_news("a", at(0)));
        assert!(!told.is_news("a", at(40)));
        assert!(told.is_news("b", at(41)));
        assert!(!told.is_news("a", at(90)), "it never stopped failing");
        assert!(told.is_news("a", at(151)));
    }
}
