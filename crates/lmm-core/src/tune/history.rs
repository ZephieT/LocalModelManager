//! Past speed tests and tuning runs, kept per model in `tune-history.json`.
//!
//! Everything else goes through [`append`] and [`list`], so the records can move
//! into the request log's store later without touching the callers. Records are
//! keyed by the stable model id; a renamed model finds its old ones through its aliases.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Goal, Measurement, Trial};
use crate::config::{self, LoadParams};

pub(crate) const FILE: &str = "tune-history.json";
/// Records kept per model; the oldest go first.
const KEEP: usize = 30;

/// The engine a measurement ran on. Results of different versions aren't comparable.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineInfo {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub id: String,
    /// "bench" or "autotune", as in the job.
    pub kind: String,
    /// The model's id when it was measured.
    pub model_id: String,
    /// When it ended (Unix seconds).
    pub at: u64,
    /// "done", "cancelled" by the user, or "interrupted" (see `interrupted_by`).
    pub status: String,
    /// "loaded": a client loaded the model meanwhile. "memory": another model or program
    /// took the memory the tuning started with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupted_by: Option<String>,
    pub engine: EngineInfo,
    pub app_version: String,
    /// Speed test: the parameters the model was loaded with, and the result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<LoadParams>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bench: Option<Measurement>,
    /// Tuning: what was optimised, the starting and the best parameters, and every trial.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<Goal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<LoadParams>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best: Option<LoadParams>,
    /// Position of the best trial in `trials`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_index: Option<usize>,
    /// How much better the best trial is than the starting parameters, by the goal
    /// (1.12 = 12% better).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<f64>,
    /// Context goal: the context length the starting parameters give.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_context: Option<u64>,
    pub trials: Vec<Trial>,
    /// False when the trial limit or a cancel left some values untried.
    pub complete: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    /// Records stay as they are in the file: one this version can't read is left out
    /// of the list but kept, with every field a newer version wrote.
    models: BTreeMap<String, Vec<Value>>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

/// Covers the whole read, change and write of the file.
static LOCK: Mutex<()> = Mutex::new(());

/// `Ok(None)` means the file is there but damaged.
fn load(dir: &Path) -> Result<Option<Store>> {
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(Store::default())),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn append(dir: &Path, record: Record) -> Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = dir.join(FILE);
    let mut store = match load(dir)? {
        Some(s) => s,
        // Old results aren't worth stopping new ones for: put the damaged file aside.
        None => {
            tracing::warn!("{FILE} is damaged, starting a new one");
            std::fs::rename(&path, path.with_extension(format!("json.damaged-{}", uuid::Uuid::new_v4())))?;
            Store::default()
        }
    };
    let list = store.models.entry(record.model_id.clone()).or_default();
    list.push(serde_json::to_value(record)?);
    let extra = list.len().saturating_sub(KEEP);
    list.drain(..extra);
    // Compact: a tuning run has dozens of measurements.
    config::atomic_write(&path, &serde_json::to_vec(&store)?)
}

/// Records saved under any of these ids, newest first, as many as are kept for one model.
pub(crate) fn list(dir: &Path, ids: &[String]) -> Vec<Record> {
    let mut store = load(dir).ok().flatten().unwrap_or_default();
    let saved = ids.iter().filter_map(|id| store.models.remove(id)).flatten();
    let mut out: Vec<Record> = saved.filter_map(|v| serde_json::from_value(v).ok()).collect();
    // Same second: the one saved later first.
    out.reverse();
    out.sort_by_key(|r| std::cmp::Reverse(r.at));
    out.truncate(KEEP);
    out
}

/// Models with records. Their ids stay with their files, so the records stay reachable.
pub(crate) fn model_ids(dir: &Path) -> Vec<String> {
    load(dir).ok().flatten().unwrap_or_default().models.into_keys().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(model: &str, at: u64) -> Record {
        Record { id: format!("{model}-{at}"), model_id: model.into(), at, kind: "bench".into(), ..Default::default() }
    }

    fn ids(v: &[Record]) -> Vec<&str> {
        v.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn keeps_the_newest_records_and_finds_old_ids() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list(dir.path(), &["a".into()]).is_empty());
        for at in 1..=KEEP as u64 + 5 {
            append(dir.path(), record("a", at)).unwrap();
        }
        append(dir.path(), record("old-a", 3)).unwrap();
        append(dir.path(), record("old-a", 1000)).unwrap();
        let got = list(dir.path(), &["a".into(), "old-a".into()]);
        assert_eq!(got.len(), KEEP);
        assert_eq!(ids(&got)[..2], ["old-a-1000", "a-35"]);
        assert!(!ids(&got).contains(&"old-a-3"), "too old by now");
        assert_eq!(model_ids(dir.path()), ["a", "old-a"]);
    }

    #[test]
    fn a_damaged_file_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "{ broken").unwrap();
        assert!(list(dir.path(), &["a".into()]).is_empty());
        append(dir.path(), record("a", 1)).unwrap();
        assert_eq!(list(dir.path(), &["a".into()]).len(), 1);
        let aside = std::fs::read_dir(dir.path()).unwrap().flatten().find(|f| f.file_name().to_string_lossy().contains("damaged"));
        assert_eq!(std::fs::read_to_string(aside.unwrap().path()).unwrap(), "{ broken");
    }

    #[test]
    fn records_of_a_newer_version_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"future":1,"models":{"a":[{"id":"x","at":5,"tokens_per_watt":2},{"id":"y","at":5,"goal":"greenest"}]}}"#;
        std::fs::write(dir.path().join(FILE), text).unwrap();
        append(dir.path(), record("a", 6)).unwrap();
        // The goal this version doesn't know hides one record, not the others.
        assert_eq!(ids(&list(dir.path(), &["a".into()])), ["a-6", "x"]);
        let v: Value = serde_json::from_slice(&std::fs::read(dir.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(v["future"], 1);
        assert_eq!(v["models"]["a"][0]["tokens_per_watt"], 2);
        assert_eq!(v["models"]["a"][1]["goal"], "greenest");
    }
}
