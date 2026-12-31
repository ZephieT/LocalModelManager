//! Event stream: what the manager did and why, for the built-in UI and the desktop
//! app's tray menu and notifications.
//!
//! Every event has an id that grows by one, a stable `code` clients can match on
//! and an English `message`. The last [`KEEP`] events stay in memory so a client
//! that reconnects with `Last-Event-ID` gets what it missed. When it missed more
//! than that, or the manager restarted in between, it gets one `resync` event
//! instead and should read the whole state again.
//!
//! Inside the process, [`Events::subscribe`] gives a broadcast receiver; HTTP
//! clients read `GET /lmm/events` (see `server.rs`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

/// Events kept for clients that reconnect.
pub const KEEP: usize = 512;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Event {
    /// `{boot}-{seq}`: the same string a client sends back in `Last-Event-ID`.
    pub id: String,
    #[serde(skip)]
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Why the manager did it, for codes that can happen for several reasons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// An event before it gets its id and time.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub code: &'static str,
    pub message: String,
    pub model_id: Option<String>,
    pub reason: Option<&'static str>,
    pub job_id: Option<String>,
    pub data: Option<Value>,
}

impl Draft {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), ..Default::default() }
    }

    /// Sets the model; an empty id (a job not tied to a model) leaves it out.
    pub fn model(mut self, id: impl Into<String>) -> Self {
        self.model_id = Some(id.into()).filter(|s: &String| !s.is_empty());
        self
    }

    pub fn reason(mut self, reason: &'static str) -> Self {
        self.reason = Some(reason);
        self
    }

    pub fn job(mut self, id: impl Into<String>) -> Self {
        self.job_id = Some(id.into());
        self
    }

    pub fn data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// What a reconnecting client gets before live events.
#[derive(Debug)]
pub enum Replay {
    /// Events after the client's last id, oldest first (may be empty).
    Missed(Vec<Arc<Event>>),
    /// The client's id is from another run or older than the kept events.
    Resync,
}

pub struct Events {
    boot: String,
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Arc<Event>>,
    /// Set when the app quits, so open streams end and don't hold up shutdown.
    closing: tokio::sync::watch::Sender<bool>,
}

struct Inner {
    next: u64,
    recent: VecDeque<Arc<Event>>,
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

impl Events {
    pub fn new() -> Self {
        let mut b = [0u8; 4];
        let _ = getrandom::fill(&mut b);
        Self::with_boot(b.iter().map(|x| format!("{x:02x}")).collect())
    }

    fn with_boot(boot: String) -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            boot,
            inner: Mutex::new(Inner { next: 1, recent: VecDeque::with_capacity(KEEP) }),
            tx,
            closing: tokio::sync::watch::Sender::new(false),
        }
    }

    /// Identifies this run, so ids from an earlier run aren't taken for this one's.
    pub fn boot(&self) -> &str {
        &self.boot
    }

    /// The id of the newest event, or `{boot}-0` before the first.
    pub fn last_id(&self) -> String {
        let inner = self.inner.lock().unwrap();
        format!("{}-{}", self.boot, inner.next - 1)
    }

    /// Records an event and sends it to every subscriber.
    pub fn emit(&self, d: Draft) -> Arc<Event> {
        let mut inner = self.inner.lock().unwrap();
        let seq = inner.next;
        inner.next += 1;
        let ev = Arc::new(Event {
            id: format!("{}-{seq}", self.boot),
            seq,
            at_ms: now_ms(),
            code: d.code,
            message: d.message,
            model_id: d.model_id,
            reason: d.reason,
            job_id: d.job_id,
            data: d.data,
        });
        if inner.recent.len() == KEEP {
            inner.recent.pop_front();
        }
        inner.recent.push_back(ev.clone());
        // Sent under the lock, so a client that subscribes in `resume` sees each
        // event exactly once: either in its replay or on the channel.
        let _ = self.tx.send(ev.clone());
        ev
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }

    /// Subscribes and works out what a client that last saw `last_id` missed.
    /// `None` means a new client: nothing to replay. Also returns the newest id
    /// at the moment of subscribing; later events arrive on the receiver.
    pub fn resume(&self, last_id: Option<&str>) -> (Replay, broadcast::Receiver<Arc<Event>>, String) {
        let inner = self.inner.lock().unwrap();
        let rx = self.tx.subscribe();
        let newest = inner.next - 1;
        let newest_id = format!("{}-{newest}", self.boot);
        let Some(last) = last_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return (Replay::Missed(vec![]), rx, newest_id);
        };
        let seq = last.rsplit_once('-').filter(|(boot, _)| *boot == self.boot).and_then(|(_, n)| n.parse::<u64>().ok());
        let Some(seq) = seq.filter(|s| *s <= newest) else {
            return (Replay::Resync, rx, newest_id);
        };
        let oldest = inner.recent.front().map_or(inner.next, |e| e.seq);
        if seq + 1 < oldest {
            return (Replay::Resync, rx, newest_id);
        }
        (Replay::Missed(inner.recent.iter().filter(|e| e.seq > seq).cloned().collect()), rx, newest_id)
    }

    /// Ends every open event stream (the app is quitting). Later events still
    /// reach in-process subscribers.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Resolves once `close` was called.
    pub async fn closed(&self) {
        let mut rx = self.closing.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }

    /// The kept events, oldest first.
    pub fn recent(&self) -> Vec<Arc<Event>> {
        self.inner.lock().unwrap().recent.iter().cloned().collect()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(r: &Replay) -> Vec<u64> {
        match r {
            Replay::Missed(v) => v.iter().map(|e| e.seq).collect(),
            Replay::Resync => panic!("expected a replay"),
        }
    }

    #[test]
    fn ids_grow_by_one_and_carry_the_boot() {
        let ev = Events::with_boot("ab12".into());
        assert_eq!(ev.last_id(), "ab12-0");
        let a = ev.emit(Draft::new("model_loading", "x is loading").model("x"));
        let b = ev.emit(Draft::new("model_ready", "x is ready").model("x"));
        assert_eq!((a.id.as_str(), b.id.as_str()), ("ab12-1", "ab12-2"));
        assert_eq!(ev.last_id(), "ab12-2");
        let json = serde_json::to_value(&*a).unwrap();
        assert_eq!(json["code"], "model_loading");
        assert_eq!(json["model_id"], "x");
        assert!(json.get("seq").is_none() && json.get("reason").is_none());
    }

    #[test]
    fn reconnect_replays_only_what_was_missed() {
        let ev = Events::with_boot("b".into());
        for i in 0..5 {
            ev.emit(Draft::new("settings_changed", format!("{i}")));
        }
        assert_eq!(ids(&ev.resume(Some("b-2")).0), vec![3, 4, 5]);
        assert_eq!(ids(&ev.resume(Some("b-5")).0), Vec::<u64>::new());
        assert_eq!(ids(&ev.resume(Some("b-0")).0), vec![1, 2, 3, 4, 5]);
        assert_eq!(ids(&ev.resume(None).0), Vec::<u64>::new());
    }

    #[test]
    fn ids_from_another_run_or_the_future_ask_for_a_resync() {
        let ev = Events::with_boot("b".into());
        ev.emit(Draft::new("settings_changed", ""));
        for bad in ["c-1", "b-9", "b-x", "garbage"] {
            assert!(matches!(ev.resume(Some(bad)).0, Replay::Resync), "{bad}");
        }
    }

    #[test]
    fn too_old_an_id_asks_for_a_resync() {
        let ev = Events::with_boot("b".into());
        for _ in 0..KEEP + 10 {
            ev.emit(Draft::new("job_progress", ""));
        }
        // Kept: 11 ..= KEEP + 10. A client at 10 missed nothing that was dropped.
        assert_eq!(ids(&ev.resume(Some("b-10")).0).len(), KEEP);
        assert!(matches!(ev.resume(Some("b-9")).0, Replay::Resync));
        assert_eq!(ev.recent().len(), KEEP);
    }

    #[tokio::test]
    async fn live_events_follow_the_replay_without_gaps() {
        let ev = Events::with_boot("b".into());
        ev.emit(Draft::new("settings_changed", "1"));
        let (replay, mut rx, newest) = ev.resume(Some("b-0"));
        assert_eq!(newest, "b-1");
        assert_eq!(ids(&replay), vec![1]);
        ev.emit(Draft::new("settings_changed", "2"));
        assert_eq!(rx.recv().await.unwrap().seq, 2);
    }

    #[tokio::test]
    async fn close_ends_waiters_now_and_later() {
        let ev = Arc::new(Events::with_boot("b".into()));
        let waiter = tokio::spawn({
            let ev = ev.clone();
            async move { ev.closed().await }
        });
        ev.close();
        let second = std::time::Duration::from_secs(1);
        assert!(tokio::time::timeout(second, waiter).await.is_ok());
        assert!(tokio::time::timeout(second, ev.closed()).await.is_ok());
    }
}
