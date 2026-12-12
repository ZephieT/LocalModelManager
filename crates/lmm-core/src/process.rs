//! Spawning, health-checking and stopping engine processes.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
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
        let l = logs.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                l.push(line);
            }
        });
    }
    if let Some(err) = child.stderr.take() {
        let l = logs.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                l.push(line);
            }
        });
    }
    Ok(Arc::new(ProcHandle { pid: child.id(), child: Mutex::new(Some(child)), logs }))
}

impl ProcHandle {
    /// Returns the exit status if the process has ended.
    pub async fn exited(&self) -> Option<String> {
        let mut guard = self.child.lock().await;
        match guard.as_mut() {
            None => Some("stopped".into()),
            Some(c) => match c.try_wait() {
                Ok(Some(st)) => Some(st.to_string()),
                _ => None,
            },
        }
    }

    /// Polite stop (SIGINT, like Ctrl+C), then a hard kill after `grace`.
    pub async fn stop(&self, grace: Duration) {
        let mut guard = self.child.lock().await;
        let Some(child) = guard.as_mut() else { return };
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
        *guard = None;
    }
}

/// Waits until `GET health_path` returns 200, the process exits, or the timeout passes.
pub async fn wait_ready(http: &reqwest::Client, spec: &LaunchSpec, proc_: &ProcHandle, timeout: Duration) -> Result<()> {
    let url = format!("http://127.0.0.1:{}{}", spec.port, spec.health_path);
    let start = Instant::now();
    loop {
        if let Some(status) = proc_.exited().await {
            let tail = proc_.logs.tail(15).join("\n");
            bail!("engine exited ({status}) before it was ready:\n{tail}");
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
