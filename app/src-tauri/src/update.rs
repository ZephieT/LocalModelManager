//! In-app updates. The page asks for each step: check, download, install.
//!
//! `lmm_core::updates` finds the release and its channel; its `latest.json` lists the
//! signed packages. tauri-plugin-updater downloads one, checks it against the public key
//! in tauri.conf.json and puts it in place. Before anything restarts, new requests are
//! refused and running answers finish; then the models stop.
//!
//! While `plugins.updater.pubkey` is empty the page only links to the release.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Manager as _, State};
use tauri_plugin_updater::{Error, Update, UpdaterExt};
use tokio::sync::Notify;

/// How long an install waits for running answers before it gives up and asks again.
const WAIT_FOR_ANSWERS: Duration = Duration::from_secs(120);

/// Which version an install was meant to bring, read on the next start.
const ATTEMPT: &str = "update.json";

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Downloading {
        version: String,
        received: u64,
        total: Option<u64>,
    },
    Ready(Arc<Package>),
    Waiting(Arc<Package>),
    Installing(Arc<Package>),
}

struct Package {
    update: Update,
    bytes: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Attempt {
    from: String,
    to: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct LastUpdate {
    version: String,
    installed: bool,
}

pub struct Updates {
    /// The gateway this process runs. None when the window uses another process's.
    gateway: Option<Arc<lmm_core::Manager>>,
    phase: Mutex<Phase>,
    last: Option<LastUpdate>,
    /// The user cancelled the download or the wait.
    cancel: Notify,
    /// The user doesn't want to wait for running answers.
    now: Notify,
}

/// A stable code the page has a text for.
type Code = &'static str;

#[derive(Serialize)]
pub struct View {
    /// None when this copy can install updates itself.
    unavailable: Option<Code>,
    phase: &'static str,
    version: Option<String>,
    received: u64,
    total: Option<u64>,
    /// Requests still being answered.
    active: usize,
    last: Option<LastUpdate>,
}

#[derive(Serialize)]
pub struct Found {
    version: String,
    url: String,
    in_app: bool,
}

impl Updates {
    pub fn new(gateway: Option<Arc<lmm_core::Manager>>, config_dir: &Path, version: &str) -> Self {
        Self { gateway, phase: Mutex::default(), last: take_attempt(config_dir, version), cancel: Notify::new(), now: Notify::new() }
    }

    /// Whether this start follows an update, installed or not.
    pub fn just_tried(&self) -> bool {
        self.last.is_some()
    }

    /// Ends a download or a wait that is under way.
    pub fn call_off(&self) {
        self.cancel.notify_waiters();
    }

    fn set(&self, phase: Phase) {
        *self.phase.lock().unwrap() = phase;
    }

    /// Claims a step that may only run once at a time.
    fn begin(&self, next: impl FnOnce(&Phase) -> Option<Phase>) -> Result<(), Code> {
        let mut phase = self.phase.lock().unwrap();
        *phase = next(&phase).ok_or("busy")?;
        Ok(())
    }
}

/// Reads and removes the note the last install left.
fn take_attempt(config_dir: &Path, version: &str) -> Option<LastUpdate> {
    let path = config_dir.join(ATTEMPT);
    let attempt: Attempt = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let _ = std::fs::remove_file(&path);
    let installed = attempt.to == version;
    tracing::info!("the update from {} to {} {}", attempt.from, attempt.to, if installed { "is installed" } else { "was not installed" });
    // Something else was installed by hand in between.
    (installed || attempt.from == version).then_some(LastUpdate { version: attempt.to, installed })
}

fn config(app: &AppHandle) -> tauri_plugin_updater::Config {
    app.config().plugins.0.get("updater").and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default()
}

/// Why this copy can't install updates itself.
fn unavailable(app: &AppHandle, updates: &Updates) -> Option<Code> {
    if config(app).pubkey.trim().is_empty() {
        return Some("no_key");
    }
    if updates.gateway.is_none() {
        return Some("external_gateway");
    }
    let exe = tauri::utils::platform::current_exe().ok()?;
    let installed = match tauri::utils::platform::bundle_type() {
        Some(BundleType::App) => bundle_root(&exe).is_some(),
        Some(BundleType::Nsis) => true,
        // Development builds: the updater replaces the file APPIMAGE names.
        _ => cfg!(target_os = "linux") && app.env().appimage_path().is_some(),
    };
    if !installed {
        return Some("standalone");
    }
    bundle_root(&exe).is_some_and(|root| read_only(&root)).then_some("read_only")
}

/// The `.app` folder of `…/X.app/Contents/MacOS/x`.
fn bundle_root(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent().filter(|p| p.ends_with("Contents/MacOS"))?;
    macos.parent()?.parent().filter(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
}

/// A dmg is mounted read-only, and so is the copy macOS runs when a downloaded app was
/// never moved (App Translocation). Neither can be replaced.
#[cfg(target_os = "macos")]
fn read_only(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `fs` has room for the result, read only on success.
    unsafe { libc::statfs(path.as_ptr(), fs.as_mut_ptr()) == 0 && fs.assume_init().f_flags & libc::MNT_RDONLY as u32 != 0 }
}

#[cfg(not(target_os = "macos"))]
fn read_only(_: &Path) -> bool {
    false
}

trait AppImage {
    fn appimage_path(&self) -> Option<PathBuf>;
}

impl AppImage for tauri::Env {
    #[cfg(target_os = "linux")]
    fn appimage_path(&self) -> Option<PathBuf> {
        self.appimage.as_ref().map(PathBuf::from)
    }
    #[cfg(not(target_os = "linux"))]
    fn appimage_path(&self) -> Option<PathBuf> {
        None
    }
}

fn code_of(e: &Error) -> Code {
    match e {
        Error::TargetNotFound(_) | Error::TargetsNotFound(_) => "no_package",
        Error::ReleaseNotFound => "no_manifest",
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => "bad_signature",
        Error::Reqwest(_) | Error::Network(_) => "network",
        _ => "failed",
    }
}

fn report(step: &str, e: Error) -> Code {
    tracing::warn!("update: {step}: {e}");
    code_of(&e)
}

/// Reads the manifest at `endpoints`.
async fn read_manifest(app: &AppHandle, endpoints: Vec<tauri::Url>) -> Result<Option<Update>, Error> {
    app.updater_builder()
        .endpoints(endpoints)?
        .timeout(Duration::from_secs(30))
        // A stalled download ends; a slow one doesn't.
        .configure_client(|c| c.connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(60)))
        .build()?
        .check()
        .await
}

/// The newest release for this channel, with its manifest when the app can install it.
/// `plugins.updater.endpoints` replaces GitHub, for trying an update with a test key.
async fn find(app: &AppHandle) -> Result<Option<(Found, Option<Update>)>, Code> {
    let fixed = config(app).endpoints;
    if !fixed.is_empty() {
        let update = read_manifest(app, fixed).await.map_err(|e| report("reading the test manifest", e))?;
        return Ok(update.map(|u| (Found { version: u.version.clone(), url: String::new(), in_app: true }, Some(u))));
    }
    let release = tokio::time::timeout(Duration::from_secs(15), lmm_core::updates::check()).await;
    let release = release.map_err(|_| "network")?.map_err(|e| {
        tracing::warn!("update: checking GitHub: {e:#}");
        "network"
    })?;
    let Some(release) = release else {
        return Ok(None);
    };
    let found = Found { version: release.version.clone(), url: release.url, in_app: release.in_app };
    if !release.in_app {
        return Ok(Some((found, None)));
    }
    let endpoint = release.manifest_url.parse().map_err(|_| "no_manifest")?;
    let update = read_manifest(app, vec![endpoint]).await.map_err(|e| report("reading latest.json", e))?;
    // The release and its manifest must name the same version.
    let update = update.filter(|u| u.version == release.version).ok_or("bad_manifest")?;
    Ok(Some((found, Some(update))))
}

#[tauri::command]
pub fn update_state(app: AppHandle, updates: State<'_, Updates>) -> View {
    let (phase, version, received, total) = match &*updates.phase.lock().unwrap() {
        Phase::Idle => ("idle", None, 0, None),
        Phase::Downloading { version, received, total } => ("downloading", Some(version.clone()), *received, *total),
        Phase::Ready(p) => ("ready", Some(p.update.version.clone()), 0, None),
        Phase::Waiting(p) => ("waiting", Some(p.update.version.clone()), 0, None),
        Phase::Installing(p) => ("installing", Some(p.update.version.clone()), 0, None),
    };
    View {
        unavailable: unavailable(&app, &updates),
        phase,
        version,
        received,
        total,
        active: updates.gateway.as_ref().map_or(0, |g| g.gate.active()),
        last: updates.last.clone(),
    }
}

#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<Option<Found>, Code> {
    match find(&app).await {
        Ok(found) => Ok(found.map(|(found, _)| found)),
        Err(e) => Err(e),
    }
}

/// Downloads the newest version and checks its signature. Nothing is installed yet.
#[tauri::command]
pub async fn update_download(app: AppHandle, updates: State<'_, Updates>) -> Result<(), Code> {
    if let Some(reason) = unavailable(&app, &updates) {
        return Err(reason);
    }
    updates.begin(|p| {
        matches!(p, Phase::Idle | Phase::Ready(_)).then(|| Phase::Downloading { version: String::new(), received: 0, total: None })
    })?;
    let download = async {
        let update = find(&app).await?.ok_or("no_update")?.1.ok_or("no_manifest")?;
        let mut done = 0;
        let version = update.version.clone();
        updates.set(Phase::Downloading { version: version.clone(), received: 0, total: None });
        let on_chunk = |len: usize, total| {
            done += len as u64;
            updates.set(Phase::Downloading { version: version.clone(), received: done, total });
        };
        let bytes = update.download(on_chunk, || {}).await.map_err(|e| report("downloading", e))?;
        Ok(Arc::new(Package { update, bytes }))
    };
    let result = tokio::select! {
        r = download => r,
        () = updates.cancel.notified() => Err("cancelled"),
    };
    match result {
        Ok(package) => {
            tracing::info!("update {} downloaded, signature checked", package.update.version);
            updates.set(Phase::Ready(package));
            Ok(())
        }
        Err(e) => {
            updates.set(Phase::Idle);
            Err(e)
        }
    }
}

/// Stops the download, or goes back to work while waiting for running answers.
#[tauri::command]
pub fn update_cancel(updates: State<'_, Updates>) {
    if matches!(*updates.phase.lock().unwrap(), Phase::Downloading { .. } | Phase::Waiting(_)) {
        updates.cancel.notify_waiters();
    }
}

/// Stops waiting for running answers and installs; they are cut off.
#[tauri::command]
pub fn update_now(updates: State<'_, Updates>) {
    updates.now.notify_waiters();
}

/// Waits for running answers, stops the models, installs the downloaded version and
/// restarts. Returns only when that didn't happen: `still_answering`, `cancelled` or
/// what went wrong. The gateway is then back at work and the download is kept.
#[tauri::command]
pub async fn update_install(app: AppHandle, updates: State<'_, Updates>) -> Result<(), Code> {
    let gateway = updates.gateway.clone().ok_or("external_gateway")?;
    let mut package = None;
    updates.begin(|p| match p {
        Phase::Ready(p) => {
            package = Some(p.clone());
            Some(Phase::Waiting(p.clone()))
        }
        _ => None,
    })?;
    let package = package.expect("set together with the phase");

    gateway.gate.close();
    let stopped = tokio::select! {
        idle = gateway.gate.idle(WAIT_FOR_ANSWERS) => (!idle).then_some("still_answering"),
        () = updates.now.notified() => None,
        () = updates.cancel.notified() => Some("cancelled"),
    };
    // Quitting ends the answers too, which must not look like the moment to install.
    let stopped = if crate::quitting(&app) { Some("cancelled") } else { stopped };
    let failed = match stopped {
        Some(code) => code,
        None => {
            updates.set(Phase::Installing(package.clone()));
            let attempt = Attempt { from: app.package_info().version.to_string(), to: package.update.version.clone() };
            let note = gateway.config_dir.join(ATTEMPT);
            if let Err(e) = serde_json::to_vec(&attempt).map_err(Into::into).and_then(|text| std::fs::write(&note, text)) {
                tracing::warn!("cannot write {}: {e}", note.display());
            }
            tracing::info!("installing update {}", package.update.version);
            install(&app, package.clone(), &note).await
        }
    };
    gateway.gate.open();
    updates.set(Phase::Ready(package));
    Err(failed)
}

/// Returns why it failed; ends the process when it worked.
async fn install(app: &AppHandle, package: Arc<Package>, note: &Path) -> Code {
    // The Windows installer replaces files this process and the engines use, and the
    // plugin ends the process as soon as the installer runs. So the models stop first.
    if cfg!(windows) {
        crate::stop_gateway(app).await;
        if crate::quitting(app) {
            let _ = std::fs::remove_file(note);
            return "cancelled";
        }
    }
    let result = tauri::async_runtime::spawn_blocking(move || package.update.install(&package.bytes)).await;
    let failure = match result {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(e) => Some(e.to_string()),
    };
    if let Some(e) = &failure {
        tracing::error!("cannot install the update: {e}");
        if !cfg!(windows) {
            // Nothing was replaced and the gateway still runs.
            let _ = std::fs::remove_file(note);
            return "install_failed";
        }
        // Without a gateway the window is of no use: start this version again, which
        // finds the note and says the update wasn't installed.
    }
    crate::stop_gateway(app).await;
    // Quit in the meantime: the new version starts when the user opens the app again.
    if !crate::quitting(app) {
        app.request_restart();
    }
    // The event loop ends the process; nothing may run in between.
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_start_knows_whether_the_update_took() {
        let dir = tempfile::tempdir().unwrap();
        let note = || std::fs::write(dir.path().join(ATTEMPT), r#"{"from":"1.2.0-beta.1","to":"1.2.0-beta.2"}"#).unwrap();
        assert_eq!(take_attempt(dir.path(), "1.2.0-beta.1"), None, "no update was tried");
        note();
        let last = |installed| Some(LastUpdate { version: "1.2.0-beta.2".into(), installed });
        assert_eq!(take_attempt(dir.path(), "1.2.0-beta.2"), last(true));
        assert_eq!(take_attempt(dir.path(), "1.2.0-beta.2"), None, "said once");
        note();
        assert_eq!(take_attempt(dir.path(), "1.2.0-beta.1"), last(false));
        note();
        assert_eq!(take_attempt(dir.path(), "1.2.0"), None, "another version was installed by hand");
    }

    #[test]
    fn only_an_app_bundle_has_a_root() {
        let root = |p: &str| bundle_root(Path::new(p));
        assert_eq!(root("/Applications/X.app/Contents/MacOS/x"), Some("/Applications/X.app".into()));
        assert_eq!(root("/src/target/debug/x"), None);
        assert_eq!(root("/tmp/Contents/MacOS/x"), None);
    }

    /// A signature must name the version it was made for, so an old package can't be
    /// offered as a new one. An empty key must stay readable: it means updates are off.
    #[test]
    fn the_shipped_config_is_strict_and_readable() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater: tauri_plugin_updater::Config = serde_json::from_value(conf["plugins"]["updater"].clone()).unwrap();
        assert!(updater.require_signed_version);
        assert!(!updater.allow_downgrades && !updater.dangerous_insecure_transport_protocol);
        assert!(updater.endpoints.is_empty(), "releases are looked up on GitHub");
        assert_eq!(conf["identifier"], "dev.localmodelmanager.desktop");
    }
}
