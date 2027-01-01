//! Desktop shell: runs the Local Model Manager core in-process and shows its web
//! UI in a native window with a translucent (vibrancy / Mica) background.

mod desktop;
mod identity;
mod menu;
mod notify;
mod tray;
mod update;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{Manager as _, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{oneshot, Mutex, Notify};

struct Shutdown {
    signal: Arc<Notify>,
    done: Mutex<Option<oneshot::Receiver<()>>>,
    /// The user or the system is ending the app, so an update must not start it again.
    quitting: AtomicBool,
}

/// Notes that the app ends and calls off an update that waits to restart it.
fn begin_quit(app: &tauri::AppHandle) {
    if let Some(s) = app.try_state::<Shutdown>() {
        s.quitting.store(true, Ordering::SeqCst);
    }
    if let Some(updates) = app.try_state::<update::Updates>() {
        updates.call_off();
    }
}

fn quitting(app: &tauri::AppHandle) -> bool {
    app.try_state::<Shutdown>().is_some_and(|s| s.quitting.load(Ordering::SeqCst))
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Stops the gateway and every model the app started.
async fn stop_gateway(app: &tauri::AppHandle) {
    let Some(s) = app.try_state::<Shutdown>() else {
        return;
    };
    s.signal.notify_one();
    // Held while waiting, so a second quit waits for the first instead of exiting early.
    let mut done = s.done.lock().await;
    if let Some(rx) = done.take() {
        // Models stop together, each with up to 15 seconds to exit politely; an
        // engine still running after this is stopped by its watcher.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(30), rx).await;
    }
}

/// Stops every model the app started, then exits.
fn quit(app: &tauri::AppHandle) {
    begin_quit(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        stop_gateway(&app).await;
        app.exit(0);
    });
}

/// On macOS the Dock's Quit and the app menu's Quit (Cmd+Q) end the app through
/// `applicationWillTerminate`, which arrives as `RunEvent::Exit` with no `ExitRequested`
/// before it, and the process ends as soon as this returns. Stop the models here first.
/// After a quit from the tray the receiver is already taken, so this does nothing.
fn stop_models_before_exit(app: &tauri::AppHandle) {
    let Some(s) = app.try_state::<Shutdown>() else {
        return;
    };
    begin_quit(app);
    // A tray quit in progress holds the lock while it waits; its own timeout covers the models.
    let Some(rx) = s.done.try_lock().ok().and_then(|mut done| done.take()) else {
        return;
    };
    tracing::info!("app is terminating; stopping models first");
    s.signal.notify_one();
    // Shorter than the tray quit's wait, because nothing is drawn while the main thread waits
    // here. An engine still running afterwards is stopped by its watcher.
    // The timeout is created inside the runtime: building it on this thread would panic.
    let _ = tauri::async_runtime::block_on(async move { tokio::time::timeout(std::time::Duration::from_secs(20), rx).await });
}

/// The log goes to the terminal and to `logs/app.log` in the config folder, so that
/// when the app ends unexpectedly the reason can be read afterwards. The previous
/// file is kept as `app.log.1` once it passes 5 MB.
fn init_logging() {
    use tracing_subscriber::fmt::writer::MakeWriterExt;
    let filter = || tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let dir = lmm_core::config::config_dir().join("logs");
    let path = dir.join("app.log");
    let file = std::fs::create_dir_all(&dir).ok().and_then(|()| {
        if std::fs::metadata(&path).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
            let _ = std::fs::rename(&path, dir.join("app.log.1"));
        }
        std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()
    });
    match file {
        Some(f) => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_writer(std::io::stderr.and(std::sync::Mutex::new(f)))
            .with_ansi(false)
            .init(),
        None => tracing_subscriber::fmt().with_env_filter(filter()).init(),
    }
    // A panic ends the app; write it to the log first.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));
    tracing::info!("app {} starting (pid {})", env!("CARGO_PKG_VERSION"), std::process::id());
}

pub fn run() {
    init_logging();

    let app = tauri::Builder::default()
        // Registered first: a second launch (a copy still in a mounted dmg, or the installed
        // app next to the standalone Windows exe) focuses this window and exits before it
        // touches the gateway, so there is one tray and one quit path that stops the models.
        // The login entry starting late must not bring up a window nobody asked for.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !desktop::hidden(args) {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_autostart::Builder::new().arg(desktop::HIDDEN).build())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            update::update_state,
            update::update_check,
            update::update_download,
            update::update_install,
            update::update_cancel,
            update::update_now,
            desktop::desktop_state,
            desktop::desktop_autostart,
            desktop::desktop_try_notification,
            desktop::desktop_reduce_transparency,
        ])
        .setup(|app| {
            // An old daemon may still expose management on every interface.
            // Never silently attach a new shell to an incompatible gateway.
            let signal = Arc::new(Notify::new());
            let (done_tx, done_rx) = oneshot::channel();
            let started = tauri::async_runtime::block_on(async {
                let mgr = lmm_core::Manager::new(lmm_core::config::config_dir()).await?;
                let (port, theme) = {
                    let config = mgr.config.read().await;
                    (config.gateway_port, config.ui.theme.clone())
                };
                let mut gateway = Some(mgr.clone());
                match lmm_core::bind(&mgr).await {
                    Ok(listener) => {
                        let sig = signal.clone();
                        tauri::async_runtime::spawn(async move {
                            let stop = async move { sig.notified().await };
                            if let Err(e) = lmm_core::serve_on(listener, mgr, stop).await {
                                tracing::error!("gateway stopped: {e:#}");
                            }
                            let _ = done_tx.send(());
                        });
                    }
                    Err(e) => {
                        tracing::warn!("{e:#}; checking the running instance");
                        if !lmm_core::compatible_gateway(&mgr).await {
                            return anyhow::Ok(None);
                        }
                        gateway = None;
                    }
                }
                anyhow::Ok(Some((port, theme, gateway)))
            })?;
            let Some((port, theme, gateway)) = started else {
                let handle = app.handle().clone();
                app.dialog()
                    .message("本机网关启动失败。请退出旧版管理器或检查端口占用后重试。")
                    .title("无法连接本地模型管理器")
                    .show(move |_| handle.exit(1));
                return Ok(());
            };
            if theme.is_none() {
                identity::carry_over_storage(&app.config().identifier);
            }
            let version = app.package_info().version.to_string();
            let updates = update::Updates::new(gateway.clone(), &lmm_core::config::config_dir(), &version);
            // An update starts the app with the arguments it had, but the user was looking at
            // the window when they pressed the button.
            let hidden = desktop::hidden(std::env::args()) && !updates.just_tried();
            app.manage(updates);
            app.manage(desktop::OwnGateway(gateway.is_some()));
            app.manage(Shutdown { signal, done: Mutex::new(Some(done_rx)), quitting: AtomicBool::new(false) });

            // `kill`, logging out or a terminal closing: stop the models before exiting,
            // the same as quitting from the tray.
            #[cfg(unix)]
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    use tokio::signal::unix::{signal, SignalKind};
                    let (Ok(mut term), Ok(mut hup), Ok(mut int)) =
                        (signal(SignalKind::terminate()), signal(SignalKind::hangup()), signal(SignalKind::interrupt()))
                    else {
                        return;
                    };
                    let name = tokio::select! {
                        _ = term.recv() => "SIGTERM",
                        _ = hup.recv() => "SIGHUP",
                        _ = int.recv() => "SIGINT",
                    };
                    tracing::info!("{name} received; stopping models and quitting");
                    quit(&handle);
                });
            }

            let url = format!("http://127.0.0.1:{port}/?shell=tauri");
            #[allow(unused_mut)]
            let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
                .title("本地模型管理器")
                .inner_size(1180.0, 780.0)
                .min_inner_size(900.0, 600.0)
                .visible(!hidden)
                // The page may call this app's commands, so nothing else opens in its window.
                .on_navigation(move |url| {
                    url.as_str() == "about:blank" || (url.host_str() == Some("127.0.0.1") && url.port_or_known_default() == Some(port))
                })
                .transparent(true);
            #[cfg(target_os = "macos")]
            {
                // The window's buttons stand on the line of the page's title, 30 points from the top, and start where the
                // side bar's symbols do. `y` counts from the top to the bottom of the title bar's room for them, which puts
                // their middle 2 points higher than it says.
                builder = builder
                    .title_bar_style(tauri::TitleBarStyle::Overlay)
                    .hidden_title(true)
                    .traffic_light_position(tauri::LogicalPosition::new(20.0, 32.0));
            }
            let window = builder.build()?;

            #[cfg(target_os = "macos")]
            {
                use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial};
                if let Err(e) = apply_vibrancy(&window, NSVisualEffectMaterial::UnderWindowBackground, None, Some(14.0)) {
                    tracing::warn!("vibrancy unavailable: {e}");
                }
            }
            #[cfg(target_os = "windows")]
            {
                if window_vibrancy::apply_mica(&window, None).is_err() {
                    let _ = window_vibrancy::apply_acrylic(&window, Some((18, 18, 18, 125)));
                }
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let _ = &window;

            menu::install(app.handle(), gateway.clone())?;
            if let Some(mgr) = gateway {
                notify::install(app.handle(), mgr);
            }
            desktop::repair_autostart(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps models running; quit from the tray icon.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to start the app");

    app.run(|handle, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            show_main(handle);
        }
        if let RunEvent::ExitRequested { api, code, .. } = &event {
            // The OS asking us to quit through the event loop: stop models first.
            if code.is_none() {
                tracing::info!("quit requested; stopping models");
                api.prevent_exit();
                quit(handle);
            }
        }
        if let RunEvent::Exit = event {
            stop_models_before_exit(handle);
        }
    });
}
