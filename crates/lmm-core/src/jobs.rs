//! Background jobs that measure a model (speed tests and tuning): structured
//! progress, cancelling, and one at a time. The plain job functions (`new_job`,
//! `job_progress`, `job_finish`) are in `manager.rs`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};
use tokio::sync::{watch, Mutex};

use crate::events::Draft;
use crate::manager::{job_kind, Job, Manager};

/// Set once when the user cancels a job; the job checks it between steps and
/// waits on it during long ones.
#[derive(Debug, Clone)]
pub struct CancelFlag(Arc<watch::Sender<bool>>);

impl Default for CancelFlag {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }
}

impl CancelFlag {
    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once the flag is set (at once when it already is).
    pub async fn cancelled(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|c| *c).await;
    }
}

/// How a measuring job ended, when it didn't fail.
pub enum Ended {
    Done(Value),
    /// Stopped by the user, with what was measured until then.
    Cancelled(Value),
}

/// Why a cancel request did nothing.
#[derive(Debug, PartialEq)]
pub enum CancelError {
    Unknown,
    NotRunning,
    /// This kind of job can't be cancelled.
    Unsupported,
}

const MEASURING: [&str; 2] = ["bench", "autotune"];

/// Held while checking for a running job and creating the next one.
static STARTING: Mutex<()> = Mutex::const_new(());

impl Manager {
    /// Starts a speed test or tuning job, or returns the one that is already running:
    /// two at once would slow each other down and both results would be wrong.
    pub async fn start_measuring<F, Fut>(self: &Arc<Self>, kind: &str, model_id: &str, work: F) -> std::result::Result<String, Box<Job>>
    where
        F: FnOnce(Arc<Manager>, String, CancelFlag) -> Fut,
        Fut: Future<Output = Result<Ended>> + Send + 'static,
    {
        let flag = CancelFlag::default();
        let job = {
            let _guard = STARTING.lock().await;
            let running = self.jobs.read().await.values().find(|j| j.status == "running" && MEASURING.contains(&j.kind.as_str())).cloned();
            if let Some(j) = running {
                return Err(Box::new(j));
            }
            self.add_job(kind, model_id, Some(flag.clone())).await
        };
        let work = tokio::spawn(work(self.clone(), job.clone(), flag));
        let (mgr, id) = (self.clone(), job.clone());
        tokio::spawn(async move {
            // A panic ends the job too; otherwise it would block every later one.
            match work.await {
                Ok(Ok(Ended::Done(v))) => mgr.job_finish(&id, Ok(v)).await,
                Ok(Ok(Ended::Cancelled(v))) => mgr.job_cancelled(&id, v).await,
                Ok(Err(e)) => mgr.job_finish(&id, Err(e)).await,
                Err(e) => mgr.job_finish(&id, Err(anyhow::anyhow!("the job stopped unexpectedly: {e}"))).await,
            }
        });
        Ok(job)
    }

    /// Replaces the job's structured state and tells event clients that it moved on.
    /// `step` is the small part of it that goes into the event.
    pub async fn job_update(&self, id: &str, message: impl Into<String>, detail: Value, step: Value) {
        let Some((kind, model)) = self.jobs.write().await.get_mut(id).map(|j| {
            j.detail = Some(detail);
            (j.kind.clone(), j.model_id.clone())
        }) else {
            return;
        };
        self.events.emit(Draft::new("job_progress", message).model(model).job(id).reason(job_kind(&kind)).data(step));
    }

    async fn job_cancelled(&self, id: &str, result: Value) {
        let Some((kind, model)) = self.jobs.write().await.get_mut(id).map(|j| {
            j.status = "cancelled".into();
            j.result = Some(result);
            (j.kind.clone(), j.model_id.clone())
        }) else {
            return;
        };
        self.events.emit(
            Draft::new("job_finished", format!("{kind} cancelled for {model}"))
                .model(model)
                .job(id)
                .reason(job_kind(&kind))
                .data(json!({"status": "cancelled"})),
        );
    }

    /// Cancels a running speed test or tuning when the app quits, and waits until its
    /// engine has stopped and its results are saved.
    pub(crate) async fn stop_measuring(&self, limit: Duration) {
        for j in self.jobs.read().await.values().filter(|j| j.status == "running") {
            if let Some(cancel) = &j.cancel {
                cancel.set();
            }
        }
        let ended = async {
            while self.jobs.read().await.values().any(|j| j.status == "running" && j.cancel.is_some()) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let _ = tokio::time::timeout(limit, ended).await;
    }

    /// Asks a running job to stop. It ends shortly after, once its engine has stopped.
    pub async fn cancel_job(&self, id: &str) -> std::result::Result<(), CancelError> {
        let jobs = self.jobs.read().await;
        let job = jobs.get(id).ok_or(CancelError::Unknown)?;
        if job.status != "running" {
            return Err(CancelError::NotRunning);
        }
        job.cancel.as_ref().ok_or(CancelError::Unsupported)?.set();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn status(mgr: &Manager, id: &str) -> String {
        for _ in 0..100 {
            let s = mgr.jobs.read().await[id].status.clone();
            if s != "running" {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        "running".into()
    }

    #[tokio::test]
    async fn one_measuring_job_at_a_time_and_cancel_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(dir.path(), 32 << 30);
        let wait = |_: Arc<Manager>, _: String, c: CancelFlag| async move {
            c.cancelled().await;
            Ok(Ended::Cancelled(json!({"kept": 1})))
        };
        let first = mgr.start_measuring("autotune", "big", wait).await.unwrap();
        let busy = mgr.start_measuring("bench", "other", wait).await.unwrap_err();
        assert_eq!((busy.id.as_str(), busy.model_id.as_str()), (first.as_str(), "big"));
        assert_eq!(mgr.cancel_job("nope").await, Err(CancelError::Unknown));
        mgr.cancel_job(&first).await.unwrap();
        assert_eq!(status(&mgr, &first).await, "cancelled");
        assert_eq!(mgr.jobs.read().await[&first].result, Some(json!({"kept": 1})));
        assert_eq!(mgr.cancel_job(&first).await, Err(CancelError::NotRunning));
        let last = mgr.events.recent().last().unwrap().clone();
        assert_eq!((last.code, last.data.as_ref().unwrap()["status"].as_str()), ("job_finished", Some("cancelled")));

        // Quitting ends what is being measured, but doesn't wait for other jobs.
        let last = mgr.start_measuring("bench", "big", wait).await.unwrap();

        // An engine test has no cancel flag.
        let test = mgr.new_job("engine-test", "").await;
        assert_eq!(mgr.cancel_job(&test).await, Err(CancelError::Unsupported));
        mgr.unload_all().await;
        assert_eq!(mgr.jobs.read().await[&last].status, "cancelled");
    }

    #[tokio::test]
    async fn a_job_that_panics_fails_and_frees_the_slot() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = crate::manager::tests::test_manager(dir.path(), 32 << 30);
        let job = mgr.start_measuring("bench", "big", |_, _, _| async { panic!("boom") }).await.unwrap();
        assert_eq!(status(&mgr, &job).await, "failed");
        assert!(mgr.start_measuring("bench", "big", |_, _, _| async { Ok(Ended::Done(Value::Null)) }).await.is_ok());
    }
}
