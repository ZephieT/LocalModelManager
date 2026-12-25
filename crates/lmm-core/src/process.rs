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
    /// Set once what was left of the engine's process group after it ended has been stopped.
    group_done: AtomicBool,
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
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| anyhow!("failed to start {}: {e}", spec.program.display()))?;
    // Stop the engine if this manager ends without stopping it (crash, kill, forced quit).
    crate::orphans::tie_to_manager(&child);
    let logs = LogBuffer::default();
    logs.push(format!("$ {}", spec.command_line()));
    if let Some(out) = child.stdout.take() {
        tokio::spawn(copy_lines(BufReader::new(out), logs.clone()));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(copy_lines(BufReader::new(err), logs.clone()));
    }
    Ok(Arc::new(ProcHandle { pid: child.id(), child: Mutex::new(Some(child)), logs, group_done: AtomicBool::new(false) }))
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
        // Elsewhere the job object stops the helpers; only the flag matters.
        #[cfg(not(unix))]
        let _ = already;
    }

    /// Polite stop (SIGINT, like Ctrl+C), then a hard kill after `grace`.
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
        {
            let _ = child.start_kill();
        }
        if tokio::time::timeout(grace, child.wait()).await.is_err() {
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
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
        self.group_done.store(true, Ordering::Release);
        *guard = None;
    }
}

/// How long helpers may outlive a stopped engine before they are killed.
#[cfg(unix)]
const LEFTOVER_GRACE: Duration = Duration::from_secs(3);

/// Waits until `GET health_path` returns 200, the process exits, it logs one of the
/// manifest's fatal errors, or the timeout passes.
pub async fn wait_ready(http: &reqwest::Client, spec: &LaunchSpec, proc_: &ProcHandle, timeout: Duration) -> Result<()> {
    let url = format!("http://127.0.0.1:{}{}", spec.port, spec.health_path);
    let start = Instant::now();
    let mut seen = 0;
    loop {
        if let Some(status) = proc_.exited().await {
            let tail = proc_.logs.tail(15).join("\n");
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
mod tests {
    use super::*;

    #[cfg(unix)]
    fn shell(script: &str, fatal: &[&str]) -> LaunchSpec {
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
            fatal_logs: fatal.iter().map(|s| s.to_string()).collect(),
            mapped_files: vec![],
        }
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
}
