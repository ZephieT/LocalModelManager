//! Engines must never outlive the manager that started them.
//!
//! Three layers:
//! 1. While running, each engine is tied to the manager: on macOS and Linux a small
//!    watcher process stops the engine's process group as soon as the manager is gone
//!    (even after a crash or `kill -9`); on Windows every engine is in a job object
//!    that the system closes, killing the engine, when the manager exits.
//! 2. `running.json` in the config folder lists the engines this manager started.
//!    When a manager starts and finds engines left by one that is no longer running,
//!    it stops them before doing anything else.
//! 3. Engine processes that nobody manages (their parent is gone) are reported as a
//!    warning, with their memory, so the user can stop them with one press.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// One engine this manager started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunningRecord {
    pub pid: u32,
    pub model_id: String,
    pub engine_id: String,
    #[serde(default)]
    pub port: Option<u16>,
    pub program: PathBuf,
    /// When the engine process started, seconds since 1970 as the OS reports it (0 if unknown).
    #[serde(default)]
    pub started: u64,
    pub manager_pid: u32,
    /// When the manager process started (0 if unknown).
    #[serde(default)]
    pub manager_started: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RunningFile {
    #[serde(default)]
    engines: Vec<RunningRecord>,
}

pub fn record_path(config_dir: &Path) -> PathBuf {
    config_dir.join("running.json")
}

pub fn load_records(config_dir: &Path) -> Vec<RunningRecord> {
    std::fs::read_to_string(record_path(config_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<RunningFile>(&t).ok())
        .map(|f| f.engines)
        .unwrap_or_default()
}

pub fn save_records(config_dir: &Path, engines: &[RunningRecord]) -> std::io::Result<()> {
    let path = record_path(config_dir);
    if engines.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(config_dir)?;
    let tmp = config_dir.join("running.json.tmp");
    let text = serde_json::to_string_pretty(&RunningFile { engines: engines.to_vec() }).unwrap_or_default();
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)
}

/// What the OS says about one process.
#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub cmd: Vec<String>,
    pub start: u64,
    pub parent: Option<u32>,
    pub memory: u64,
}

fn snapshot(pids: Option<&[u32]>) -> Vec<ProcInfo> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut sys = System::new();
    let kind = ProcessRefreshKind::nothing().with_memory().with_exe(UpdateKind::Always).with_cmd(UpdateKind::Always);
    let list: Vec<Pid>;
    let which = match pids {
        Some(p) => {
            list = p.iter().map(|&x| Pid::from_u32(x)).collect();
            ProcessesToUpdate::Some(&list)
        }
        None => ProcessesToUpdate::All,
    };
    sys.refresh_processes_specifics(which, true, kind);
    sys.processes()
        .values()
        // A zombie has already ended; it only waits for its parent to collect it.
        .filter(|p| p.status() != sysinfo::ProcessStatus::Zombie)
        .map(|p| ProcInfo {
            pid: p.pid().as_u32(),
            name: p.name().to_string_lossy().to_string(),
            exe: p.exe().map(Path::to_path_buf),
            cmd: p.cmd().iter().map(|a| a.to_string_lossy().to_string()).collect(),
            start: p.start_time(),
            parent: p.parent().map(|x| x.as_u32()),
            memory: p.memory(),
        })
        .collect()
}

pub fn process_info(pid: u32) -> Option<ProcInfo> {
    snapshot(Some(&[pid])).into_iter().find(|p| p.pid == pid)
}

pub fn all_processes() -> Vec<ProcInfo> {
    snapshot(None)
}

/// When this process started, as the OS reports it.
pub fn own_start() -> u64 {
    process_info(std::process::id()).map(|p| p.start).unwrap_or(0)
}

fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Start times match if they are within a few seconds (the OS and our clock may round differently).
fn close(a: u64, b: u64) -> bool {
    a == 0 || b == 0 || a.abs_diff(b) <= 5
}

/// Is this running process still the engine the record describes (and not a new
/// process that was given the same pid)?
pub fn record_matches(r: &RunningRecord, p: &ProcInfo) -> bool {
    if p.pid != r.pid || !close(r.started, p.start) {
        return false;
    }
    let prog = file_name(&r.program);
    let by_exe = p.exe.as_deref().is_some_and(|e| same_file(e, &r.program) || file_name(e) == prog);
    // A script engine started through its #! line shows the interpreter first and the script second.
    let by_cmd = p.cmd.iter().take(2).any(|c| Path::new(c) == r.program || file_name(Path::new(c)) == prog);
    let by_name = !prog.is_empty() && (p.name.to_lowercase() == prog || prog.starts_with(&p.name.to_lowercase()));
    by_exe || by_cmd || by_name
}

/// Is the manager that wrote this record still running?
fn manager_alive(r: &RunningRecord) -> bool {
    if r.manager_pid == std::process::id() {
        return true;
    }
    process_info(r.manager_pid).is_some_and(|p| close(r.manager_started, p.start))
}

/// Stops a process group the way the manager stops engines: Ctrl+C first, then a hard kill.
pub fn stop_pid(pid: u32, grace: Duration) {
    #[cfg(unix)]
    {
        let group = unsafe { libc::getpgid(pid as libc::pid_t) } == pid as libc::pid_t;
        let send = |sig| unsafe {
            if group {
                libc::kill(-(pid as libc::pid_t), sig);
            } else {
                libc::kill(pid as libc::pid_t, sig);
            }
        };
        let gone = || unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 || process_info(pid).is_none();
        // Ctrl+C first (engines save nothing, but exit cleanly on it); a process started
        // in the background may ignore Ctrl+C, so ask again with SIGTERM after 3 seconds.
        send(libc::SIGINT);
        let start = std::time::Instant::now();
        let mut termed = false;
        while start.elapsed() < grace {
            std::thread::sleep(Duration::from_millis(200));
            if gone() {
                return;
            }
            if !termed && start.elapsed() >= Duration::from_secs(3) {
                termed = true;
                send(libc::SIGTERM);
            }
        }
        send(libc::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = grace;
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true, ProcessRefreshKind::nothing());
        if let Some(p) = sys.process(Pid::from_u32(pid)) {
            p.kill();
        }
    }
}

/// Engines a previous manager started and left running (it crashed, was killed, or
/// exited before it finished stopping them). Stops each one that is still the same
/// process and whose manager is gone; keeps records of managers that still run.
/// Returns what was stopped.
pub fn clean_stale(config_dir: &Path) -> Vec<RunningRecord> {
    let records = load_records(config_dir);
    if records.is_empty() {
        return vec![];
    }
    let mut keep = Vec::new();
    let mut stopped = Vec::new();
    for r in records {
        if manager_alive(&r) && r.manager_pid != std::process::id() {
            keep.push(r);
            continue;
        }
        match process_info(r.pid) {
            Some(p) if record_matches(&r, &p) => {
                tracing::warn!(
                    "stopping {} (pid {}, port {:?}) left running by an earlier manager (pid {})",
                    r.model_id,
                    r.pid,
                    r.port,
                    r.manager_pid
                );
                stop_pid(r.pid, Duration::from_secs(10));
                stopped.push(r);
            }
            _ => {}
        }
    }
    if let Err(e) = save_records(config_dir, &keep) {
        tracing::warn!("can't update {}: {e}", record_path(config_dir).display());
    }
    stopped
}

/// An engine process that nobody manages: its parent is gone.
#[derive(Debug, Clone, Serialize)]
pub struct Stray {
    pub pid: u32,
    pub engine_id: String,
    pub engine_name: String,
    pub memory_bytes: u64,
    pub command_line: String,
    /// The model it serves, when a model file is on its command line.
    pub model_file: Option<String>,
}

/// An engine program as installed: what a stray of it looks like.
pub struct EngineProgram {
    pub id: String,
    pub name: String,
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
}

pub fn is_engine_process(p: &ProcInfo, e: &EngineProgram) -> bool {
    let prog = file_name(&e.program);
    let exe_match = p.exe.as_deref().is_some_and(|x| same_file(x, &e.program))
        || p.cmd.iter().take(2).any(|c| Path::new(c) == e.program)
        // A copy of the same engine elsewhere (another llama.cpp build), if it has a distinctive name.
        || (e.prefix_args.is_empty()
            && !prog.is_empty()
            && !is_generic(&prog)
            && (p.exe.as_deref().is_some_and(|x| file_name(x) == prog) || p.cmd.iter().take(2).any(|c| file_name(Path::new(c)) == prog)));
    if !exe_match {
        return false;
    }
    // A shared interpreter (python3) only counts with the engine's launcher on its command line.
    e.prefix_args.first().is_none_or(|a| p.cmd.iter().any(|c| c == a))
}

pub(crate) fn is_generic(name: &str) -> bool {
    let n = name.trim_end_matches(".exe");
    ["python", "python3", "node", "bash", "sh", "zsh", "env", "uv"].iter().any(|g| n == *g || n.starts_with("python3."))
}

/// A process with no parent left: the manager that started it is gone.
pub fn orphaned(p: &ProcInfo, by_pid: &std::collections::HashMap<u32, &ProcInfo>) -> bool {
    match p.parent {
        None | Some(0) | Some(1) => true,
        Some(pp) => !by_pid.contains_key(&pp),
    }
}

/// Engine processes not started by this manager whose parent is gone.
/// `ours` are the pids of engines this manager runs (their children are skipped too).
pub fn find_strays(engines: &[EngineProgram], ours: &[u32], our_files: &[PathBuf]) -> Vec<Stray> {
    let procs = all_processes();
    let by_pid: std::collections::HashMap<u32, &ProcInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let me = std::process::id();
    let mut out = Vec::new();
    for p in &procs {
        if p.pid == me || ours.contains(&p.pid) || p.parent.is_some_and(|pp| ours.contains(&pp) || pp == me) {
            continue;
        }
        let Some(e) = engines.iter().find(|e| is_engine_process(p, e)) else { continue };
        if !orphaned(p, &by_pid) {
            continue;
        }
        let (mut mem, mapped) = crate::monitor::process_memory(p.pid, p.memory);
        let files = crate::engine::mapped_model_files(&p.cmd);
        // Pages of a model file count once: skip files our own engines map too.
        let in_memory: u64 = files
            .iter()
            .filter(|f| !our_files.iter().any(|o| same_file(o, f)))
            .filter_map(|f| crate::monitor::file_bytes_in_memory(f))
            .sum();
        if in_memory > mapped {
            mem = mem - mapped + in_memory;
        }
        out.push(Stray {
            pid: p.pid,
            engine_id: e.id.clone(),
            engine_name: e.name.clone(),
            memory_bytes: mem,
            command_line: p.cmd.join(" "),
            model_file: files.first().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().to_string()),
        });
    }
    out
}

/// Ties an engine to this manager so it stops when the manager does, however the
/// manager ends.
pub fn tie_to_manager(child: &tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        spawn_watcher(pid);
    }
    #[cfg(windows)]
    windows_job::assign(child);
    #[cfg(not(any(unix, windows)))]
    let _ = child;
}

/// The watcher: a shell loop in its own process group that ignores Ctrl+C and hangups.
/// While the engine runs, it checks once a second that the manager is still there;
/// when the manager is gone it stops the engine's group (Ctrl+C, then a hard kill after
/// 10 seconds) and exits. It also exits by itself once the engine has ended.
#[cfg(unix)]
pub const WATCHER_SCRIPT: &str = r#"trap '' INT HUP TERM
m=$1; e=$2
while kill -0 "$e" 2>/dev/null; do
  if ! kill -0 "$m" 2>/dev/null; then
    kill -INT -- "-$e" 2>/dev/null || kill -INT "$e" 2>/dev/null
    i=0
    while kill -0 "$e" 2>/dev/null && [ "$i" -lt 10 ]; do sleep 1; i=$((i+1)); done
    kill -KILL -- "-$e" 2>/dev/null || kill -KILL "$e" 2>/dev/null
    exit 0
  fi
  sleep 1
done
"#;

#[cfg(unix)]
fn spawn_watcher(engine_pid: u32) {
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(WATCHER_SCRIPT)
        .arg("lmm-engine-watcher")
        .arg(std::process::id().to_string())
        .arg(engine_pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(false)
        .process_group(0);
    match cmd.spawn() {
        // Reap it when it ends, so it doesn't stay as a zombie.
        Ok(mut child) => {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
        Err(e) => tracing::warn!("can't start the watcher for engine pid {engine_pid}: {e}"),
    }
}

#[cfg(windows)]
mod windows_job {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct Job(HANDLE);
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    /// One job for every engine. The handle is never closed while the manager runs;
    /// when the manager exits, Windows closes it and kills every process in the job.
    fn job() -> Option<&'static Job> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                windows_sys::Win32::Foundation::CloseHandle(h);
                return None;
            }
            Some(Job(h))
        })
        .as_ref()
    }

    pub fn assign(child: &tokio::process::Child) {
        let (Some(job), Some(h)) = (job(), child.raw_handle()) else { return };
        if unsafe { AssignProcessToJobObject(job.0, h as HANDLE) } == 0 {
            tracing::warn!("can't tie the engine to the manager (job object)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(pid: u32, program: &str, started: u64) -> RunningRecord {
        RunningRecord {
            pid,
            model_id: "m".into(),
            engine_id: "llamacpp".into(),
            port: Some(18100),
            program: program.into(),
            started,
            manager_pid: 999_999_999,
            manager_started: 1,
        }
    }

    fn info(pid: u32, exe: &str, start: u64) -> ProcInfo {
        ProcInfo { pid, name: file_name(Path::new(exe)), exe: Some(exe.into()), cmd: vec![exe.into()], start, parent: Some(1), memory: 0 }
    }

    #[test]
    fn records_round_trip_and_empty_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let r = vec![rec(42, "/opt/llama/llama-server", 1000)];
        save_records(dir.path(), &r).unwrap();
        assert_eq!(load_records(dir.path()), r);
        save_records(dir.path(), &[]).unwrap();
        assert!(!record_path(dir.path()).exists());
        assert!(load_records(dir.path()).is_empty());
    }

    #[test]
    fn a_reused_pid_is_not_the_old_engine() {
        let r = rec(42, "/opt/llama/llama-server", 1000);
        assert!(record_matches(&r, &info(42, "/opt/llama/llama-server", 1002)));
        // Same pid, started much later: a different process now has that pid.
        assert!(!record_matches(&r, &info(42, "/opt/llama/llama-server", 5000)));
        // Same pid and time, another program.
        assert!(!record_matches(&r, &info(42, "/usr/bin/vim", 1000)));
    }

    #[test]
    fn a_shared_interpreter_needs_the_launcher() {
        let e = EngineProgram {
            id: "splash".into(),
            name: "splash".into(),
            program: "/rt/python/bin/python3".into(),
            prefix_args: vec!["/rt/splash.py".into()],
        };
        let mut p = info(7, "/rt/python/bin/python3", 1);
        assert!(!is_engine_process(&p, &e));
        p.cmd = vec!["/rt/python/bin/python3".into(), "/rt/splash.py".into(), "serve".into()];
        assert!(is_engine_process(&p, &e));
        // Any other python3 is never mistaken for an engine.
        let other = info(8, "/usr/bin/python3", 1);
        assert!(!is_engine_process(&other, &e));
    }

    #[test]
    fn another_build_of_a_named_engine_counts() {
        let e = EngineProgram { id: "llamacpp".into(), name: "llama.cpp".into(), program: "/a/llama-server".into(), prefix_args: vec![] };
        assert!(is_engine_process(&info(9, "/b/llama-server", 1), &e));
        assert!(!is_engine_process(&info(9, "/b/llama-cli", 1), &e));
    }

    #[test]
    fn orphans_have_no_parent_left() {
        let a = info(10, "/a/x", 1);
        let mut b = info(11, "/a/x", 1);
        b.parent = Some(10);
        let mut c = info(12, "/a/x", 1);
        c.parent = Some(4242);
        let all = [a.clone(), b.clone(), c.clone()];
        let map: std::collections::HashMap<u32, &ProcInfo> = all.iter().map(|p| (p.pid, p)).collect();
        assert!(orphaned(&a, &map));
        assert!(!orphaned(&b, &map));
        assert!(orphaned(&c, &map));
    }

    /// The watcher stops the engine's group once the "manager" is gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn watcher_stops_the_engine_when_the_manager_dies() {
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        // A stand-in manager and a stand-in engine in its own group.
        let mut manager = Command::new("sleep").arg("60").spawn().unwrap();
        let mut engine = Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
        let mut watcher = Command::new("/bin/sh")
            .arg("-c")
            .arg(WATCHER_SCRIPT)
            .arg("w")
            .arg(manager.id().to_string())
            .arg(engine.id().to_string())
            .process_group(0)
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(engine.try_wait().unwrap().is_none(), "engine runs while the manager runs");
        manager.kill().unwrap();
        manager.wait().unwrap();
        let start = std::time::Instant::now();
        while engine.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(8), "engine was not stopped");
            std::thread::sleep(Duration::from_millis(100));
        }
        let st = watcher.wait().unwrap();
        assert!(st.success());
    }

    #[cfg(unix)]
    #[test]
    fn stale_engines_of_a_dead_manager_are_stopped() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let mut engine = std::process::Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
        let p = process_info(engine.id()).unwrap();
        let r = RunningRecord {
            pid: engine.id(),
            model_id: "m".into(),
            engine_id: "fake".into(),
            port: None,
            program: p.exe.clone().unwrap_or_else(|| "sleep".into()),
            started: p.start,
            manager_pid: 999_999_999, // no such process
            manager_started: 1,
        };
        save_records(dir.path(), std::slice::from_ref(&r)).unwrap();
        let stopped = clean_stale(dir.path());
        assert_eq!(stopped.len(), 1);
        let start = std::time::Instant::now();
        while engine.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(5), "engine was not stopped");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(load_records(dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn engines_of_a_running_manager_are_left_alone() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let mut other_manager = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let mut engine = std::process::Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
        let p = process_info(engine.id()).unwrap();
        let m = process_info(other_manager.id()).unwrap();
        let r = RunningRecord {
            pid: engine.id(),
            model_id: "m".into(),
            engine_id: "fake".into(),
            port: None,
            program: p.exe.clone().unwrap_or_else(|| "sleep".into()),
            started: p.start,
            manager_pid: other_manager.id(),
            manager_started: m.start,
        };
        save_records(dir.path(), std::slice::from_ref(&r)).unwrap();
        assert!(clean_stale(dir.path()).is_empty());
        assert!(engine.try_wait().unwrap().is_none());
        assert_eq!(load_records(dir.path()), vec![r]);
        engine.kill().unwrap();
        other_manager.kill().unwrap();
        let _ = engine.wait();
        let _ = other_manager.wait();
    }
}
