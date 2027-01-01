//! Spawning, health-checking and stopping engine processes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::engine::LaunchSpec;

const LOG_LINES: usize = 2000;

#[derive(Clone, Default)]
pub struct LogBuffer(Arc<std::sync::Mutex<(VecDeque<String>, u64)>>);

impl LogBuffer {
    pub fn push(&self, line: String) {
        let mut g = self.0.lock().unwrap();
        let (q, total) = &mut *g;
        if q.len() >= LOG_LINES {
            q.pop_front();
        }
        q.push_back(line);
        *total += 1;
    }
    /// Lines pushed after the first `since` lines (as many as are still kept), and the new total.
    pub fn since(&self, since: u64) -> (Vec<String>, u64) {
        let g = self.0.lock().unwrap();
        let (q, total) = &*g;
        let new = total.saturating_sub(since).min(q.len() as u64) as usize;
        (q.iter().skip(q.len() - new).cloned().collect(), *total)
    }
    /// Lines pushed so far.
    pub fn total(&self) -> u64 {
        self.0.lock().unwrap().1
    }
    pub fn tail(&self, n: usize) -> Vec<String> {
        let g = self.0.lock().unwrap();
        let q = &g.0;
        q.iter().skip(q.len().saturating_sub(n)).cloned().collect()
    }
}

pub struct ProcHandle {
    pub pid: Option<u32>,
    pub child: Mutex<Option<Child>>,
    pub logs: LogBuffer,
    /// Address that makes the engine exit by itself, if it has one (see `LaunchSpec::stop_path`).
    #[cfg(not(unix))]
    stop_url: Option<String>,
    /// Holds everything the engine starts; dropping it ends them. None if Windows refused.
    #[cfg(windows)]
    job: Option<crate::job::Job>,
    /// Set once what was left of the engine's process group (Windows: its job) after it ended has been stopped.
    group_done: AtomicBool,
    /// The tasks that copy the engine's output into `logs`; they end with the output.
    readers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// Copies an engine's output into the log, one line at a time. Bytes that aren't
/// UTF-8 are replaced instead of ending the copy: a reader that stopped would close
/// the pipe, and the engine's next write would fail or kill it.
async fn copy_lines(out: impl AsyncBufRead + Unpin, logs: LogBuffer) {
    let mut out = out;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match out.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                logs.push(line.trim_end_matches(['\n', '\r']).to_string());
            }
        }
    }
}

pub fn spawn(spec: &LaunchSpec) -> Result<Arc<ProcHandle>> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // Own process group, so stopping also reaches helper processes the engine starts.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        // Held back until it is in its job, so nothing it starts can be left out.
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }
    let mut child = cmd.spawn().map_err(|e| anyhow!("failed to start {}: {e}", spec.program.display()))?;
    // Stop the engine if this manager ends without stopping it (crash, kill, forced quit).
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        crate::orphans::spawn_watcher(pid);
    }
    // On error the child is dropped here, which ends it (kill_on_drop).
    #[cfg(windows)]
    let job = start_in_job(&child).map_err(|e| anyhow!("failed to start {}: {e}", spec.program.display()))?;
    let logs = LogBuffer::default();
    logs.push(format!("$ {}", spec.command_line()));
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(tokio::spawn(copy_lines(BufReader::new(out), logs.clone())));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(tokio::spawn(copy_lines(BufReader::new(err), logs.clone())));
    }
    Ok(Arc::new(ProcHandle {
        pid: child.id(),
        child: Mutex::new(Some(child)),
        logs,
        #[cfg(not(unix))]
        stop_url: spec.stop_path.as_ref().map(|path| format!("http://127.0.0.1:{}{path}", spec.port)),
        #[cfg(windows)]
        job,
        group_done: AtomicBool::new(false),
        readers: Mutex::new(readers),
    }))
}

/// Puts a suspended engine in a job of its own and lets it run. Without a job the engine
/// still runs, but only it, not what it starts, is sure to stop with the manager.
#[cfg(windows)]
fn start_in_job(child: &Child) -> std::io::Result<Option<crate::job::Job>> {
    let (Some(handle), Some(pid)) = (child.raw_handle(), child.id()) else {
        return Err(std::io::Error::other("it ended at once"));
    };
    let job = crate::job::Job::new().and_then(|job| job.assign(handle.cast()).map(|()| job));
    let job = job.inspect_err(|e| tracing::warn!("can't put the engine in a job object: {e}")).ok();
    crate::job::resume(pid)?;
    Ok(job)
}

/// Sends an engine its exit request; true if it accepted.
#[cfg(any(not(unix), test))]
async fn ask_to_exit(url: &str) -> bool {
    let Ok(http) = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build() else { return false };
    match http.post(url).json(&serde_json::json!({})).send().await {
        Ok(r) => r.status().is_success(),
        // An engine that exits before it has answered did what it was asked.
        Err(e) => !e.is_connect() && !e.is_timeout() && !e.is_builder(),
    }
}

impl ProcHandle {
    /// Returns the exit status if the process has ended.
    pub async fn exited(&self) -> Option<String> {
        let mut guard = self.child.lock().await;
        match guard.as_mut() {
            None => Some("stopped".into()),
            Some(c) => match c.try_wait() {
                Ok(Some(st)) => {
                    self.stop_leftovers();
                    Some(st.to_string())
                }
                _ => None,
            },
        }
    }

    /// The last lines of an engine that has ended. Its end can be noticed before its output
    /// has been read, and the reason it gave would be missing. Something it started that
    /// still holds the output open is not waited for long.
    pub async fn last_lines(&self, n: usize) -> String {
        let readers = std::mem::take(&mut *self.readers.lock().await);
        let _ = tokio::time::timeout(Duration::from_secs(1), futures_util::future::join_all(readers)).await;
        self.logs.tail(n).join("\n")
    }

    /// The engine ended by itself: stop helper processes it left in its group, once,
    /// right after it was collected (later the number could belong to someone else).
    fn stop_leftovers(&self) {
        let already = self.group_done.swap(true, Ordering::AcqRel);
        #[cfg(unix)]
        if let (false, Some(pid)) = (already, self.pid) {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if let (false, Some(job)) = (already, &self.job) {
            let _ = job.terminate();
        }
        #[cfg(not(any(unix, windows)))]
        let _ = already;
    }

    /// Polite stop, then a hard kill after `grace`. Polite is SIGINT, like Ctrl+C, on
    /// Unix. Windows can't send Ctrl+C to an engine without a console, so there only an
    /// engine with an exit request gets time; the others are ended at once.
    pub async fn stop(&self, grace: Duration) {
        let mut guard = self.child.lock().await;
        let Some(child) = guard.as_mut() else { return };
        if matches!(child.try_wait(), Ok(Some(_))) {
            // Already ended; signalling its old number now could reach another process.
            self.stop_leftovers();
            *guard = None;
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGINT);
            }
        }
        #[cfg(not(unix))]
        let asked = match &self.stop_url {
            Some(url) => ask_to_exit(url).await,
            None => false,
        };
        #[cfg(not(unix))]
        if !asked {
            self.end_all(child);
        }
        // An engine that ignores its exit request shouldn't hold up a switch for long.
        #[cfg(not(unix))]
        let grace = grace.min(HTTP_GRACE);
        if tokio::time::timeout(grace, child.wait()).await.is_err() {
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            #[cfg(not(unix))]
            self.end_all(child);
            let _ = child.kill().await;
        }
        // The engine can exit on Ctrl+C before helpers it started (a launcher's server
        // process). They share its process group, which keeps its number while any of
        // them runs, so give them a moment and then stop what is left.
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            let start = Instant::now();
            while unsafe { libc::kill(-(pid as i32), 0) } == 0 {
                if start.elapsed() >= LEFTOVER_GRACE {
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        // The same on Windows, where the job knows what still runs. Then wait until the
        // rest has really ended: its memory and port are needed for the next model.
        #[cfg(windows)]
        if let Some(job) = &self.job {
            if !job.wait_empty(LEFTOVER_GRACE).await {
                let _ = job.terminate();
                if !job.wait_empty(LEFTOVER_GRACE).await {
                    tracing::warn!("processes started by engine pid {:?} are still ending", self.pid);
                }
            }
        }
        self.group_done.store(true, Ordering::Release);
        *guard = None;
    }

    /// Ends the engine and everything it started, without waiting.
    #[cfg(not(unix))]
    fn end_all(&self, child: &mut Child) {
        #[cfg(windows)]
        if self.job.as_ref().is_some_and(|job| job.terminate().is_ok()) {
            return;
        }
        let _ = child.start_kill();
    }
}

/// How long helpers may outlive a stopped engine before they are killed.
#[cfg(any(unix, windows))]
const LEFTOVER_GRACE: Duration = Duration::from_secs(3);

/// Longest wait for an engine that accepted its exit request.
#[cfg(not(unix))]
const HTTP_GRACE: Duration = Duration::from_secs(8);

/// Waits until `GET health_path` returns 200, the process exits, it logs one of the
/// manifest's fatal errors, or the timeout passes.
pub async fn wait_ready(http: &reqwest::Client, spec: &LaunchSpec, proc_: &ProcHandle, timeout: Duration) -> Result<()> {
    let url = format!("http://127.0.0.1:{}{}", spec.port, spec.health_path);
    let start = Instant::now();
    let mut seen = 0;
    loop {
        if let Some(status) = proc_.exited().await {
            let tail = proc_.last_lines(15).await;
            bail!("engine exited ({status}) before it was ready:\n{tail}");
        }
        // An engine that stays up after a fatal error would otherwise hold the load
        // until the timeout (ten minutes by default).
        let (fatal, next) = find_fatal(&proc_.logs, &spec.fatal_logs, seen);
        seen = next;
        if let Some(line) = fatal {
            bail!("engine reported an error: {line}");
        }
        if let Ok(r) = http.get(&url).timeout(Duration::from_secs(3)).send().await {
            if r.status().is_success() {
                return Ok(());
            }
        }
        if start.elapsed() > timeout {
            bail!("engine was not ready after {}s", timeout.as_secs());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// First log line (after the first `since` lines) that contains one of `patterns`,
/// and the number of lines seen so far.
pub fn find_fatal(logs: &LogBuffer, patterns: &[String], since: u64) -> (Option<String>, u64) {
    let (lines, total) = logs.since(since);
    if patterns.is_empty() {
        return (None, total);
    }
    // Warnings can quote the same words as a real failure (splash warns "not enough free
    // memory to start" about extra lanes after it is ready), so they never count as fatal.
    let hit = lines.into_iter().find(|l| !is_warning(l) && patterns.iter().any(|p| l.contains(p.as_str())));
    (hit.map(|l| l.chars().take(400).collect()), total)
}

fn is_warning(line: &str) -> bool {
    let head: String = line.chars().take(80).collect::<String>().to_lowercase();
    head.contains("warning") || head.contains("[warn") || head.contains(" warn ") || head.starts_with("warn")
}

/// Asks a ready server which model name it serves.
pub async fn upstream_model_name(http: &reqwest::Client, base_url: &str) -> Option<String> {
    let v: serde_json::Value =
        http.get(format!("{base_url}/models")).timeout(Duration::from_secs(5)).send().await.ok()?.json().await.ok()?;
    v["data"][0]["id"].as_str().map(str::to_string)
}

/// Finds a free local port starting at `start`, skipping `taken`.
pub fn free_port(start: u16, taken: &[u16]) -> Result<u16> {
    for p in start..start.saturating_add(500) {
        if taken.contains(&p) {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return Ok(p);
        }
    }
    bail!("no free port found from {start}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(unix)]
    pub(crate) fn shell(script: &str, fatal: &[&str]) -> LaunchSpec {
        LaunchSpec {
            shared_model: None,
            engine_id: "test".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            port: free_port(19500, &[]).unwrap(),
            health_path: "/health".into(),
            context: None,
            context_source: "engine",
            memory_limit: None,
            uncapped_bytes: 0,
            kv_bytes: None,
            prompt_cache: None,
            projector_bytes: 0,
            weights_bytes: 0,
            fatal_logs: fatal.iter().map(|s| s.to_string()).collect(),
            mapped_files: vec![],
            stop_path: None,
            embedding: false,
            efforts: Vec::new(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_ends_at_once_still_says_why() {
        let spec = shell("echo loading; echo 'no such model' >&2; exit 3", &[]);
        let p = spawn(&spec).unwrap();
        // Blocks this test's only thread, so nothing has read the output yet.
        std::thread::sleep(Duration::from_millis(300));
        let e = wait_ready(&reqwest::Client::new(), &spec, &p, Duration::from_secs(5)).await.unwrap_err().to_string();
        assert!(e.contains("exit status: 3") && e.lines().any(|l| l == "no such model"), "{e}");
    }

    #[cfg(unix)]
    async fn wait_for_log(logs: &LogBuffer, text: &str) -> bool {
        for _ in 0..100 {
            // The first line is the command itself, which quotes the script.
            if logs.tail(LOG_LINES).iter().skip(1).any(|l| l.starts_with(text)) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_that_is_not_utf8_keeps_the_log_going() {
        let p = spawn(&shell("printf 'bad \\377\\376 bytes\\n'; echo after; sleep 5", &[])).unwrap();
        assert!(wait_for_log(&p.logs, "after").await, "{:?}", p.logs.tail(10));
        assert!(p.logs.tail(10).iter().any(|l| l.starts_with("bad ") && l.ends_with(" bytes")));
        p.stop(Duration::from_secs(2)).await;
    }

    /// A launcher that exits on Ctrl+C before the server it started (which ignores it).
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_also_stops_helpers_left_in_the_group() {
        let p = spawn(&shell("trap 'exit 0' INT; sleep 60 & echo helper=$!; wait", &[])).unwrap();
        assert!(wait_for_log(&p.logs, "helper=").await);
        let line = p.logs.tail(10).into_iter().find(|l| l.starts_with("helper=")).unwrap();
        let helper: i32 = line["helper=".len()..].trim().parse().unwrap();
        // Still running (not a zombie) before the stop.
        let state =
            |pid: i32| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.split(' ').nth(2).map(str::to_string));
        if cfg!(target_os = "linux") {
            assert_ne!(state(helper).as_deref(), Some("Z"));
        }
        p.stop(Duration::from_secs(5)).await;
        // A killed process takes a moment to end; an orphan may stay a zombie here.
        let gone = || unsafe { libc::kill(helper, 0) } != 0 || (cfg!(target_os = "linux") && state(helper).as_deref() == Some("Z"));
        let mut tries = 0;
        while !gone() && tries < 40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            tries += 1;
        }
        assert!(gone(), "helper {helper} still runs: {:?}", state(helper));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_fatal_log_line_ends_the_wait_before_the_timeout() {
        let spec = shell("echo 'Error: not enough free memory to start the model'; sleep 60", &["not enough free memory to start"]);
        let p = spawn(&spec).unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let started = Instant::now();
        let err = wait_ready(&http, &spec, &p, Duration::from_secs(30)).await.unwrap_err();
        assert!(err.to_string().contains("engine reported an error"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
        p.stop(Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn an_exit_request_counts_only_when_the_engine_takes_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn answer(reply: &'static str) -> (bool, String) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/exit", listener.local_addr().unwrap());
            let engine = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                socket.write_all(reply.as_bytes()).await.unwrap();
                String::from_utf8_lossy(&buf[..n]).into_owned()
            });
            (ask_to_exit(&url).await, engine.await.unwrap())
        }
        let (ok, request) = answer("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await;
        assert!(ok && request.starts_with("POST /exit "), "{request}");
        assert!(!answer("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await.0);
        // It closed the connection without an answer: it is on its way out.
        assert!(answer("").await.0);
        // Nothing listens: the engine isn't up yet or is stuck.
        let free = free_port(19400, &[]).unwrap();
        assert!(!ask_to_exit(&format!("http://127.0.0.1:{free}/exit")).await);
    }

    #[test]
    fn fatal_lines_are_found_once() {
        let logs = LogBuffer::default();
        logs.push("load_tensors: offloaded 31/31 layers".into());
        logs.push("E error: Insufficient Memory (00000008:kIOGPUCommandBufferCallbackErrorOutOfMemory)".into());
        let pats = vec!["kIOGPUCommandBufferCallbackErrorOutOfMemory".to_string()];
        let (hit, seen) = find_fatal(&logs, &pats, 0);
        assert!(hit.unwrap().contains("Insufficient Memory"));
        assert_eq!(seen, 2);
        let (hit, seen) = find_fatal(&logs, &pats, seen);
        assert!(hit.is_none());
        logs.push("srv  update_slots: all slots are idle".into());
        assert_eq!(find_fatal(&logs, &pats, seen), (None, 3));
    }

    #[test]
    fn warnings_quoting_a_fatal_phrase_are_not_fatal() {
        let logs = LogBuffer::default();
        logs.push("Ready \u{00b7} serving local/qwen on port 8000".into());
        logs.push("Warning \u{00b7} The decode pipelines of 4 lanes were not created at the start: not enough free memory to start (1978 MiB reclaimable, 2048 MiB protected for macOS)".into());
        let pats = vec!["not enough free memory to start".to_string()];
        assert_eq!(find_fatal(&logs, &pats, 0).0, None);
        logs.push("Error \u{00b7} not enough free memory to start the model".into());
        assert!(find_fatal(&logs, &pats, 0).0.is_some());
    }

    /// The engines here are this test program, started again to run one of the `engine_*`
    /// or `helper` functions, so the tests need nothing installed.
    #[cfg(windows)]
    mod windows {
        use super::*;
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};

        const MARK: &str = "--skip=lmm-test-engine";

        fn role_args(role: &str) -> Vec<String> {
            let test = format!("process::tests::windows::{role}");
            [test.as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1", MARK].map(String::from).to_vec()
        }

        /// False in an ordinary `cargo test -- --ignored`, which should skip these.
        fn started_as_engine() -> bool {
            std::env::args().any(|a| a == MARK)
        }

        fn port_arg() -> u16 {
            std::env::args().find_map(|a| a.strip_prefix("--skip=port-")?.parse().ok()).unwrap()
        }

        fn engine(role: &str, stop_path: Option<&str>) -> LaunchSpec {
            let port = free_port(19600, &[]).unwrap();
            let mut args = role_args(role);
            args.push(format!("--skip=port-{port}"));
            LaunchSpec {
                shared_model: None,
                engine_id: "test".into(),
                program: std::env::current_exe().unwrap(),
                args,
                port,
                health_path: "/health".into(),
                context: None,
                context_source: "engine",
                memory_limit: None,
                uncapped_bytes: 0,
                kv_bytes: None,
                projector_bytes: 0,
                weights_bytes: 0,
                prompt_cache: None,
                fatal_logs: vec![],
                mapped_files: vec![],
                stop_path: stop_path.map(String::from),
                embedding: false,
                efforts: Vec::new(),
            }
        }

        // Left running on purpose, as an engine might.
        #[allow(clippy::zombie_processes)]
        fn start_helper() {
            // Not a pipe of ours: a helper that outlives its engine must not keep a test waiting.
            let helper = Command::new(std::env::current_exe().unwrap())
                .args(role_args("helper"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            println!("\nhelper={}", helper.id());
        }

        #[test]
        #[ignore = "started by the tests below"]
        fn helper() {
            if started_as_engine() {
                std::thread::sleep(Duration::from_secs(60));
            }
        }

        #[test]
        #[ignore = "started by the tests below"]
        fn engine_runs() {
            if started_as_engine() {
                start_helper();
                std::thread::sleep(Duration::from_secs(60));
            }
        }

        #[test]
        #[ignore = "started by the tests below"]
        fn engine_crashes() {
            if started_as_engine() {
                start_helper();
                std::thread::sleep(Duration::from_millis(500));
                std::process::exit(3);
            }
        }

        /// Exits by itself on `POST /exit`, after saying so in its log.
        #[test]
        #[ignore = "started by the tests below"]
        fn engine_exits_on_request() {
            if started_as_engine() {
                let listener = std::net::TcpListener::bind(("127.0.0.1", port_arg())).unwrap();
                start_helper();
                let (mut socket, _) = listener.accept().unwrap();
                let mut buf = [0; 4096];
                let n = socket.read(&mut buf).unwrap();
                assert!(buf[..n].starts_with(b"POST /exit "));
                socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").unwrap();
                println!("saved and leaving");
                std::process::exit(0);
            }
        }

        /// Stands in for the manager: starts an engine and waits to be killed.
        #[test]
        #[ignore = "started by the tests below"]
        fn engine_manager() {
            if started_as_engine() {
                tokio::runtime::Runtime::new().unwrap().block_on(async {
                    let p = spawn(&engine("engine_runs", None)).unwrap();
                    let helper = pid_in(&p.logs, "helper=").await;
                    println!("\nengine={}\nhelper={helper}", p.pid.unwrap());
                    tokio::time::sleep(Duration::from_secs(60)).await;
                });
            }
        }

        async fn pid_in(logs: &LogBuffer, label: &str) -> u32 {
            for _ in 0..400 {
                if let Some(pid) = logs.tail(LOG_LINES).iter().find_map(|l| l.strip_prefix(label)?.trim().parse().ok()) {
                    return pid;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("no {label} in {:?}", logs.tail(20));
        }

        fn runs(pid: u32) -> bool {
            crate::orphans::process_info(pid).is_some()
        }

        async fn gone(pid: u32) -> bool {
            for _ in 0..100 {
                if !runs(pid) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        }

        #[tokio::test]
        async fn stopping_ends_the_whole_tree() {
            let p = spawn(&engine("engine_runs", None)).unwrap();
            let (engine, helper) = (p.pid.unwrap(), pid_in(&p.logs, "helper=").await);
            assert!(runs(engine) && runs(helper));
            assert!(p.job.as_ref().unwrap().running().unwrap() >= 2);
            let start = Instant::now();
            p.stop(Duration::from_secs(15)).await;
            assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
            // Both are gone by the time stop returns, not some time later.
            assert_eq!(p.job.as_ref().unwrap().running(), Some(0));
            assert!(gone(engine).await && gone(helper).await);
            assert_eq!(p.exited().await.as_deref(), Some("stopped"));
        }

        #[tokio::test]
        async fn a_crash_ends_the_helpers_it_left() {
            let p = spawn(&engine("engine_crashes", None)).unwrap();
            let helper = pid_in(&p.logs, "helper=").await;
            assert!(runs(helper));
            let mut status = None;
            for _ in 0..200 {
                status = p.exited().await;
                if status.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(status.unwrap().contains('3'));
            assert!(gone(helper).await, "helper {helper} still runs");
        }

        #[tokio::test]
        async fn one_engine_can_stop_while_another_keeps_running() {
            let (a, b) = (spawn(&engine("engine_runs", None)).unwrap(), spawn(&engine("engine_runs", None)).unwrap());
            let (first, second) = (pid_in(&a.logs, "helper=").await, pid_in(&b.logs, "helper=").await);
            a.stop(Duration::from_secs(5)).await;
            assert!(gone(first).await);
            assert!(runs(second) && b.exited().await.is_none(), "the other engine stopped too");
            b.stop(Duration::from_secs(5)).await;
            assert!(gone(second).await);
        }

        #[tokio::test]
        async fn an_engine_with_an_exit_request_leaves_by_itself() {
            let p = spawn(&engine("engine_exits_on_request", Some("/exit"))).unwrap();
            let helper = pid_in(&p.logs, "helper=").await;
            p.stop(Duration::from_secs(15)).await;
            assert!(p.logs.tail(20).iter().any(|l| l.contains("saved and leaving")), "{:?}", p.logs.tail(20));
            // Its helper gets a moment, then goes too.
            assert!(gone(helper).await, "helper {helper} still runs");
        }

        #[tokio::test]
        async fn a_dead_manager_takes_its_engines_along() {
            let mut manager =
                Command::new(std::env::current_exe().unwrap()).args(role_args("engine_manager")).stdout(Stdio::piped()).spawn().unwrap();
            let logs = LogBuffer::default();
            let out = tokio::process::ChildStdout::from_std(manager.stdout.take().unwrap()).unwrap();
            tokio::spawn(copy_lines(BufReader::new(out), logs.clone()));
            let (engine, helper) = (pid_in(&logs, "engine=").await, pid_in(&logs, "helper=").await);
            assert!(runs(engine) && runs(helper));
            manager.kill().unwrap();
            manager.wait().unwrap();
            assert!(gone(engine).await, "engine {engine} still runs");
            assert!(gone(helper).await, "helper {helper} still runs");
        }

        #[tokio::test]
        async fn a_stray_engine_is_stopped_with_what_it_started() {
            // Started without a job, like an engine of a manager that is gone.
            let mut stray =
                Command::new(std::env::current_exe().unwrap()).args(role_args("engine_runs")).stdout(Stdio::piped()).spawn().unwrap();
            let logs = LogBuffer::default();
            let out = tokio::process::ChildStdout::from_std(stray.stdout.take().unwrap()).unwrap();
            tokio::spawn(copy_lines(BufReader::new(out), logs.clone()));
            let (pid, helper) = (stray.id(), pid_in(&logs, "helper=").await);
            tokio::task::spawn_blocking(move || crate::orphans::stop_pid(pid, Duration::from_secs(5))).await.unwrap();
            assert!(stray.wait().unwrap().code().is_some());
            assert!(gone(helper).await, "helper {helper} still runs");
        }
    }
}
