//! The tray icon and its menu. The menu follows the manager's event stream, so it is only
//! rebuilt when something happened. What it contains is worked out in `tray.rs`.
//!
//! A click does what the page's buttons do and never more: what the page would ask about
//! first (a busy or pinned model, not enough memory) is explained in a dialog that offers
//! to open the window.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lmm_core::manager::{InstanceState, LoadOptions, ModelBusy, ModelPinned, NotEnoughMemory};
use lmm_core::Manager;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager as _, Wry};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

use crate::tray::{self, Action, Entry, Models, State};

/// Models being loaded from the menu. The user is waiting for these, so a failure gets a
/// dialog, also when notifications are off (see `notify.rs`).
#[derive(Default)]
pub struct Clicked(Mutex<HashSet<String>>);

impl Clicked {
    fn add(&self, id: &str) {
        self.0.lock().unwrap().insert(id.into());
    }

    /// The load ended. Returns whether it came from the menu.
    pub fn done(&self, id: &str) -> bool {
        self.0.lock().unwrap().remove(id)
    }
}

pub fn install(app: &AppHandle, gateway: Option<Arc<Manager>>) -> tauri::Result<()> {
    let menu = Menu::new(app)?;
    fill(app, &menu, &tray::menu(gateway.as_ref().map(|_| Models::default()).as_ref()))?;
    app.manage(Clicked::default());
    let mut icon = TrayIconBuilder::with_id("tray").tooltip("本地模型管理器").menu(&menu);
    // One colour, so that macOS draws it to suit the menu bar. It shows a bitmap up to 22
    // points high, so this one has the pixels for a Retina screen.
    #[cfg(target_os = "macos")]
    {
        icon = icon.icon_templated(tauri::include_image!("icons/tray-template.png"));
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(image) = app.default_window_icon() {
        icon = icon.icon(image.clone());
    }
    #[cfg(windows)]
    {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        icon = icon.show_menu_on_left_click(false).on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                crate::show_main(tray.app_handle());
            }
        });
    }
    let clicks = gateway.clone();
    icon.on_menu_event(move |app, event| {
        if let Some(action) = Action::parse(event.id.as_ref()) {
            run(app, clicks.as_ref(), action);
        }
    })
    .build(app)?;
    if let Some(mgr) = gateway {
        tauri::async_runtime::spawn(follow(app.clone(), mgr, menu));
    }
    Ok(())
}

/// Replaces what is in the menu. Runs on the main thread.
///
/// The menu itself stays: replacing it would take away one the user has open.
fn fill(app: &AppHandle, menu: &Menu<Wry>, entries: &[Entry]) -> tauri::Result<()> {
    while menu.remove_at(0)?.is_some() {}
    for entry in entries {
        match entry {
            Entry::Separator => menu.append(&PredefinedMenuItem::separator(app)?)?,
            Entry::Item { text, action } => menu.append(&native_item(app, text, action.as_ref())?)?,
            Entry::Submenu { text, entries } => {
                let submenu = Submenu::new(app, literal(text), true)?;
                for entry in entries {
                    if let Entry::Item { text, action } = entry {
                        submenu.append(&native_item(app, text, action.as_ref())?)?;
                    }
                }
                menu.append(&submenu)?;
            }
        }
    }
    Ok(())
}

fn native_item(app: &AppHandle, text: &str, action: Option<&Action>) -> tauri::Result<MenuItem<Wry>> {
    match action {
        Some(action) => MenuItem::with_id(app, action.id(), literal(text), true, None::<&str>),
        None => MenuItem::new(app, literal(text), false, None::<&str>),
    }
}

/// A single `&` would underline the next letter instead.
fn literal(text: &str) -> String {
    text.replace('&', "&&")
}

/// Keeps the menu in line with the models until the app quits.
async fn follow(app: AppHandle, mgr: Arc<Manager>, menu: Menu<Wry>) {
    let mut events = mgr.events.subscribe();
    let mut closed = std::pin::pin!(mgr.events.closed());
    let mut shown = Vec::new();
    loop {
        let entries = tray::menu(Some(&models(&mgr).await));
        if entries != shown {
            shown = entries.clone();
            let (handle, menu) = (app.clone(), menu.clone());
            let _ = app.run_on_main_thread(move || {
                if let Err(e) = fill(&handle, &menu, &entries) {
                    tracing::warn!("cannot update the tray menu: {e}");
                }
            });
        }
        loop {
            let event = tokio::select! {
                () = &mut closed => return,
                event = events.recv() => event,
            };
            match event {
                // Every event about a model or the model list starts with "model".
                Ok(e) if e.code.starts_with("model") => break,
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => break,
                Err(RecvError::Closed) => return,
            }
        }
        // A switch is several events in a row; the state read next covers all of them.
        tokio::time::sleep(Duration::from_millis(150)).await;
        while matches!(events.try_recv(), Ok(_) | Err(TryRecvError::Lagged(_))) {}
    }
}

async fn models(mgr: &Manager) -> Models {
    let instances: Vec<_> = mgr.instances.read().await.values().filter(|i| i.managed).cloned().collect();
    let mut loaded = Vec::new();
    for i in instances {
        let state = match *i.state.read().await {
            InstanceState::Loading => State::Loading,
            InstanceState::Ready => State::Running,
            InstanceState::Stopping => State::Stopping,
            // Nothing runs any more. It can be loaded again like any other model.
            InstanceState::Failed(_) => continue,
        };
        loaded.push((i.model_id.clone(), state));
    }
    loaded.sort_by(|(a, _), (b, _)| a.cmp(b));

    // Requests are remembered over a restart. A model loaded by hand that nobody has asked
    // anything yet is only known from this run's events.
    let mut seen = mgr.requests.last_used().await.unwrap_or_default();
    seen.extend(mgr.events.recent().iter().filter(|e| e.code == "model_loading").filter_map(|e| Some((e.model_id.clone()?, e.at_ms))));
    let mut used = Vec::new();
    for (id, at) in seen {
        // A renamed model keeps its requests under the old id.
        used.push((mgr.resolve_id(&id).await, at));
    }
    let catalog = mgr.catalog.read().await;
    let offered: HashSet<&str> = catalog.iter().filter(|m| !m.is_draft && !m.engines.is_empty()).map(|m| m.id.as_str()).collect();
    let recent = tray::recent(used, |id| offered.contains(id) && !loaded.iter().any(|(l, _)| l == id));
    Models { loaded, recent }
}

fn run(app: &AppHandle, gateway: Option<&Arc<Manager>>, action: Action) {
    match (action, gateway) {
        (Action::Show, _) => crate::show_main(app),
        (Action::Quit, _) => crate::quit(app),
        (Action::CopyUrl, Some(mgr)) => {
            tauri::async_runtime::spawn(copy_url(app.clone(), mgr.clone()));
        }
        (Action::UnloadAll, Some(mgr)) => {
            tauri::async_runtime::spawn(unload_all(app.clone(), mgr.clone()));
        }
        (Action::Load(id), Some(mgr)) => {
            tauri::async_runtime::spawn(load(app.clone(), mgr.clone(), id));
        }
        (Action::Unload(id), Some(mgr)) => {
            tauri::async_runtime::spawn(unload(app.clone(), mgr.clone(), vec![id]));
        }
        (_, None) => {}
    }
}

async fn copy_url(app: AppHandle, mgr: Arc<Manager>) {
    let url = mgr.config.read().await.local_openai_url();
    if let Err(e) = app.clipboard().write_text(url.clone()) {
        tracing::warn!("cannot copy the address: {e}");
        tell(&app, "没有复制成功", &format!("接口地址是 {url}"));
    }
}

/// Loads a model the way the page's button does. Whether the engine then comes up is
/// watched in `notify.rs`.
async fn load(app: AppHandle, mgr: Arc<Manager>, id: String) {
    let title = format!("没有加载 {}", tray::shorten(&id));
    // The page's button is refused as well: the model would be stopped again in a moment.
    if mgr.gate.is_closed() {
        tell(&app, &title, "应用正要重启安装更新，请稍后再试。");
        return;
    }
    if exceeds_video_memory(&mgr, &id).await {
        tell(&app, &title, "按估算，它放不进显卡的专用显存，会很慢。可以打开窗口，按那里的建议调整后再加载。");
        return;
    }
    let clicked = app.state::<Clicked>();
    clicked.add(&id);
    match mgr.load(&id, None, LoadOptions::default()).await {
        Ok(outcome) => {
            // It was loaded already, so no event will follow.
            if *outcome.instance.state.read().await == InstanceState::Ready {
                clicked.done(&id);
            }
        }
        Err(e) => {
            clicked.done(&id);
            tracing::info!("loading {id} from the tray was refused: {e}");
            tell(&app, &title, &refusal(&e));
        }
    }
}

/// On a graphics card with its own memory the page asks before it loads a model that
/// doesn't fit there. Asks the same preview.
async fn exceeds_video_memory(mgr: &Manager, id: &str) -> bool {
    if mgr.hardware.gpu.is_none() {
        return false;
    }
    let port = mgr.config.read().await.gateway_port;
    let Ok(mut url) = tauri::Url::parse(&format!("http://127.0.0.1:{port}/")) else {
        return false;
    };
    if let Ok(mut path) = url.path_segments_mut() {
        path.clear().extend(["lmm", "models", id, "preview"]);
    }
    let Ok(answer) = mgr.http.post(url.as_str()).json(&serde_json::json!({})).send().await else {
        return false;
    };
    answer.json::<serde_json::Value>().await.is_ok_and(|preview| preview["gpu"]["over_budget"] == true)
}

async fn unload_all(app: AppHandle, mgr: Arc<Manager>) {
    let ids = models(&mgr).await.loaded.into_iter().filter(|(_, state)| *state != State::Stopping).map(|(id, _)| id).collect();
    unload(app, mgr, ids).await;
}

/// Unloads models, and asks once about those that are answering.
async fn unload(app: AppHandle, mgr: Arc<Manager>, ids: Vec<String>) {
    let mut busy = Vec::new();
    for id in ids {
        match mgr.unload_with_confirmation(&id, false).await {
            Err(e) if e.is::<ModelBusy>() => busy.push(id),
            result => unloaded(&app, &mgr, &id, result).await,
        }
    }
    if busy.is_empty() {
        return;
    }
    let names: Vec<_> = busy.iter().map(|id| tray::shorten(id)).collect();
    let text = format!("{} 正在处理请求。强制卸载会中断正在生成的回复。", names.join("、"));
    if !ask(&app, "还有回答没结束", &text, "强制卸载", "取消").await {
        return;
    }
    for id in busy {
        let result = mgr.unload_with_confirmation(&id, true).await;
        unloaded(&app, &mgr, &id, result).await;
    }
}

async fn unloaded(app: &AppHandle, mgr: &Manager, id: &str, result: anyhow::Result<()>) {
    let Err(e) = result else {
        return;
    };
    // Something else unloaded it since the menu was opened, which is what the user wanted.
    if !mgr.instances.read().await.contains_key(id) {
        return;
    }
    tracing::warn!("cannot unload {id} from the tray: {e}");
    tell(app, &format!("没有卸载 {}", tray::shorten(id)), "可以打开窗口查看它的状态，再试一次。");
}

/// Why a load didn't start, without the engine's or the system's own words.
fn refusal(e: &anyhow::Error) -> String {
    let gib = |bytes: u64| format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64);
    if let Some(n) = e.downcast_ref::<NotEnoughMemory>() {
        let advice = if !n.would_unload.is_empty() {
            "可以打开窗口再加载，那里能选先卸载别的模型。"
        } else if n.reserved_bytes > 0 {
            "正在进行的调参或引擎测试占着内存，等它结束后再试。"
        } else {
            "可以打开窗口，在调参页调小上下文长度后再加载。"
        };
        return format!(
            "内存不够：需要约 {}，现在已用 {}，上限 {}。{advice}",
            gib(n.needed_bytes),
            gib(n.in_use_bytes),
            gib(n.budget_bytes)
        );
    }
    if let Some(p) = e.downcast_ref::<ModelPinned>() {
        return format!("要先卸载 {}，但它已钉住。可以打开窗口再加载，那里能选换掉它。", p.models.join("、"));
    }
    if e.is::<ModelBusy>() {
        return "要换掉的模型正在处理请求，没有打断它。等回答结束后再试。".into();
    }
    reason(&e.to_string()).into()
}

/// A plain explanation for the failures a user can do something about.
pub fn reason(message: &str) -> &'static str {
    const KNOWN: &[(&[&str], &str)] = &[
        (
            &["out of memory", "insufficient memory", "failed to allocate", "not enough memory"],
            "引擎内存不足。请缩短上下文，或关闭其他占内存的程序。",
        ),
        (&["model file is missing", "no model file found", "unknown model"], "找不到模型文件。请检查模型目录或外接磁盘。"),
        (&["not installed", "no installed engine", "engine executable is missing"], "找不到引擎。请打开窗口，到「推理引擎」检查程序路径。"),
        (&["not executable", "permission denied", "operation not permitted"], "没有访问权限。请检查模型和引擎文件的权限。"),
        (&["address already in use", "no free port"], "引擎端口被占用。请关闭冲突的程序后重试。"),
        (&["timed out", "was not ready after"], "引擎很久没有启动完成。请打开窗口查看日志。"),
    ];
    let message = message.to_lowercase();
    let known = KNOWN.iter().find(|(words, _)| words.iter().any(|w| message.contains(w)));
    known.map_or("可以打开窗口查看原因。", |(_, text)| text)
}

/// Says what didn't work and offers the window. Returns at once.
pub fn tell(app: &AppHandle, title: &str, text: &str) {
    // A load that was waiting is refused because the app ends, which the user asked for.
    if crate::quitting(app) {
        return;
    }
    let handle = app.clone();
    dialog(app, title, text, "打开窗口", "知道了").show(move |open| {
        if open {
            crate::show_main(&handle);
        }
    });
}

async fn ask(app: &AppHandle, title: &str, text: &str, yes: &str, no: &str) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel();
    dialog(app, title, text, yes, no).show(move |answer| {
        let _ = tx.send(answer);
    });
    rx.await.unwrap_or(false)
}

fn dialog(app: &AppHandle, title: &str, text: &str, ok: &str, cancel: &str) -> tauri_plugin_dialog::MessageDialogBuilder<Wry> {
    app.dialog()
        .message(text)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(ok.into(), cancel.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_load_is_explained_in_plain_words() {
        let short = |would_unload: &[&str], reserved_bytes| {
            anyhow::Error::from(NotEnoughMemory {
                model_id: "m".into(),
                needed_bytes: 20 << 30,
                in_use_bytes: 8 << 30,
                budget_bytes: 24 << 30,
                would_unload: would_unload.iter().map(|s| s.to_string()).collect(),
                reserved_bytes,
                other_programs: vec![],
            })
        };
        let text = refusal(&short(&["other"], 0));
        assert!(
            text.starts_with("内存不够：需要约 20.0 GiB，现在已用 8.0 GiB，上限 24.0 GiB。") && text.contains("先卸载别的模型"),
            "{text}"
        );
        assert!(refusal(&short(&[], 1 << 30)).contains("等它结束"));
        assert!(refusal(&short(&[], 0)).contains("调小上下文"));
        assert!(refusal(&ModelPinned { models: vec!["a".into(), "b".into()] }.into()).contains("a、b"));
        assert!(refusal(&ModelBusy.into()).contains("正在处理请求"));
        assert!(refusal(&anyhow::anyhow!("model file is missing")).contains("找不到模型文件"));
    }

    /// Only macOS uses it, where it must be black on transparent to be recoloured.
    #[test]
    fn the_menu_bar_icon_is_a_template() {
        let icon = tauri::include_image!("icons/tray-template.png");
        assert_eq!((icon.width(), icon.height()), (44, 44));
        assert!(icon.rgba().chunks(4).all(|p| p[..3] == [0, 0, 0]));
        assert!(icon.rgba().chunks(4).any(|p| p[3] == 0) && icon.rgba().chunks(4).any(|p| p[3] == 255));
    }

    #[test]
    fn an_engines_own_words_are_never_shown() {
        let text = reason("engine exited (exit status: 1) before it was ready:\nloading /home/someone/secret.gguf\nboom");
        assert_eq!(text, "可以打开窗口查看原因。");
    }
}
