//! Launch at login, and the commands behind the page's card about the desktop app.
//!
//! The system keeps the login entry (a LaunchAgent on macOS, the Run key on Windows) and is
//! asked each time, so the switch always shows what will really happen. The entry starts the
//! app with [`HIDDEN`]: the window stays in the tray and no model is loaded.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, Manager as _};
use tauri_plugin_autostart::ManagerExt;

/// Passed by the login entry.
pub const HIDDEN: &str = "--hidden";

pub fn hidden(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter().any(|a| a == HIDDEN)
}

/// Whether this process runs the gateway, which is where notifications come from.
pub struct OwnGateway(pub bool);

/// A stable code the page has a text for.
type Code = &'static str;

#[derive(Serialize)]
pub struct View {
    /// None when the system couldn't be asked.
    autostart: Option<bool>,
    /// None when this copy can start at login.
    autostart_unavailable: Option<Code>,
    notifications: bool,
}

#[tauri::command]
pub async fn desktop_state(app: AppHandle) -> View {
    View {
        autostart: app.autolaunch().is_enabled().inspect_err(|e| tracing::warn!("cannot read the login entry: {e}")).ok(),
        autostart_unavailable: program(&app).and_then(|p| unavailable(&p)),
        notifications: app.state::<OwnGateway>().0,
    }
}

/// Switches launch at login and returns what the system says afterwards.
#[tauri::command]
pub async fn desktop_autostart(app: AppHandle, on: bool) -> Result<bool, Code> {
    let failed = |e: String| {
        tracing::warn!("cannot switch launch at login: {e}");
        "failed"
    };
    if on {
        if let Some(reason) = program(&app).and_then(|p| unavailable(&p)) {
            return Err(reason);
        }
        register(&app).map_err(failed)?;
    } else {
        app.autolaunch().disable().map_err(|e| failed(e.to_string()))?;
    }
    tracing::info!("launch at login is {}", if on { "on" } else { "off" });
    app.autolaunch().is_enabled().map_err(|e| failed(e.to_string()))
}

/// Shows what a notification looks like. On macOS the first one makes the system ask.
#[tauri::command]
pub async fn desktop_try_notification(app: AppHandle) {
    crate::notify::send(&app, "通知已开启", "以后会像这样通知你。");
}

/// Whether the system is set to reduce transparency. None where the page can tell by itself: WebView2 passes
/// the Windows setting on as a media query, and WebKit on macOS has none for it.
/// Not async, so that it runs on the main thread, as AppKit wants.
#[tauri::command]
pub fn desktop_reduce_transparency() -> Option<bool> {
    #[cfg(target_os = "macos")]
    return Some(objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency());
    #[cfg(not(target_os = "macos"))]
    None
}

/// The program the login entry should start.
fn program(app: &AppHandle) -> Option<PathBuf> {
    tauri::process::current_binary(&app.env()).ok()
}

/// A mounted dmg is gone after the next login, and so is the copy macOS runs when a
/// downloaded app was never moved (App Translocation).
fn unavailable(program: &Path) -> Option<Code> {
    (program.starts_with("/Volumes") || program.to_string_lossy().contains("/AppTranslocation/")).then_some("not_installed")
}

fn register(app: &AppHandle) -> Result<(), String> {
    app.autolaunch().enable().map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    if let Some(path) = entry_file(app) {
        let plist = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if let Some(plist) = as_app(&plist) {
            std::fs::write(&path, plist).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// launchd holds back the CPU and disk use of an agent that doesn't say it is an app, and
/// the engines would inherit that. It also ends what is left in the agent's process group
/// once the agent is gone, which could be the new version after an update.
/// Returns None when the entry says so already.
#[cfg(any(target_os = "macos", test))]
fn as_app(plist: &str) -> Option<String> {
    if plist.contains("<key>ProcessType</key>") {
        return None;
    }
    let end = plist.rfind("</dict>")?;
    let keys = "<key>ProcessType</key>\n  <string>Interactive</string>\n  <key>AbandonProcessGroup</key>\n  <true/>\n  ";
    Some(format!("{}{keys}{}", &plist[..end], &plist[end..]))
}

/// The login entry, where it is a file.
#[cfg(not(windows))]
fn entry_file(app: &AppHandle) -> Option<PathBuf> {
    let name = &app.package_info().name;
    let file =
        if cfg!(target_os = "macos") { format!("Library/LaunchAgents/{name}.plist") } else { format!(".config/autostart/{name}.desktop") };
    Some(dirs::home_dir()?.join(file))
}

/// Whether the entry's text starts `program`, which is written as the entry's format writes it.
#[cfg(not(windows))]
fn starts(entry: &str, program: &str) -> bool {
    entry.match_indices(program).any(|(at, _)| {
        let before = entry[..at].chars().next_back();
        let after = entry[at + program.len()..].chars().next();
        before.is_some_and(|c| matches!(c, '>' | '=' | '"')) && after.is_none_or(|c| matches!(c, '<' | '"') || c.is_whitespace())
    })
}

/// A path as the plist writes it. Compared unescaped, an entry for a folder like "A & B" would
/// look wrong at every start, be written again, and macOS would tell the user each time.
#[cfg(any(target_os = "macos", test))]
fn in_plist(path: &str) -> String {
    path.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Points an existing login entry at this program: the app was moved or installed elsewhere.
pub fn repair_autostart(app: &AppHandle) {
    // A copy that is being tested with its own config leaves the real entry alone.
    if std::env::var_os("LMM_CONFIG_DIR").is_some() || !app.autolaunch().is_enabled().unwrap_or(false) {
        return;
    }
    let Some(program) = program(app).filter(|p| unavailable(p).is_none()) else {
        return;
    };
    // macOS tells the user about every changed entry, so an entry that is right stays as it is.
    #[cfg(not(windows))]
    {
        let path = program.to_string_lossy();
        #[cfg(target_os = "macos")]
        let path = in_plist(&path);
        if entry_file(app).and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|text| starts(&text, &path)) {
            return;
        }
    }
    match register(app) {
        Ok(()) => tracing::info!("the login entry starts {}", program.display()),
        Err(e) => tracing::warn!("cannot update the login entry: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_installed_copy_starts_at_login() {
        let why = |p: &str| unavailable(Path::new(p));
        assert_eq!(why("/Applications/X.app/Contents/MacOS/x"), None);
        assert_eq!(why("/Volumes/X/X.app/Contents/MacOS/x"), Some("not_installed"));
        assert_eq!(why("/private/var/folders/a/T/AppTranslocation/1-2/d/X.app/Contents/MacOS/x"), Some("not_installed"));
        assert_eq!(why("/VolumesBackup/x"), None);
    }

    #[test]
    fn the_hidden_argument_is_only_that_word() {
        let args = |list: &[&str]| hidden(list.iter().map(|s| s.to_string()));
        assert!(args(&["x", "--hidden"]));
        assert!(!args(&["x"]) && !args(&["x", "--hidden=no"]));
    }

    #[test]
    fn the_launch_agent_runs_like_an_app() {
        let plist = "<plist version=\"1.0\">\n  <dict>\n  <key>RunAtLoad</key>\n  <true/>\n  </dict>\n</plist>";
        let out = as_app(plist).unwrap();
        assert!(out.contains("<true/>\n  <key>ProcessType</key>\n  <string>Interactive</string>"), "{out}");
        assert!(out.ends_with("<true/>\n  </dict>\n</plist>"), "{out}");
        assert_eq!(as_app(&out), None);
        assert_eq!(as_app("not a plist"), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn an_entry_for_another_program_is_noticed() {
        let plist = "<array><string>/Applications/X.app/Contents/MacOS/x</string><string>--hidden</string></array>";
        assert!(starts(plist, "/Applications/X.app/Contents/MacOS/x"));
        assert!(!starts(plist, "/Users/me/Applications/X.app/Contents/MacOS/x"));
        assert!(!starts(plist, "/Applications/X.app/Contents/MacOS"));
        let odd = "<array><string>/Users/me/甲 &amp; 乙/X.app/Contents/MacOS/x</string></array>";
        assert!(starts(odd, &in_plist("/Users/me/甲 & 乙/X.app/Contents/MacOS/x")));
        assert!(starts("Exec=/opt/lmm --hidden\n", "/opt/lmm"));
        assert!(starts("Exec=\"/opt/my apps/lmm\" --hidden\n", "/opt/my apps/lmm"));
        assert!(!starts("Exec=/opt/lmm-old --hidden\n", "/opt/lmm"));
    }
}
