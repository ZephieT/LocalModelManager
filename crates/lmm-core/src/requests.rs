//! The request log: one table behind usage and monitoring, with a row for every
//! speed test and tuning trial as well.
//!
//! A row says which device asked which model, how many tokens went in and out, how
//! fast it was and how it ended. Prompts, answers and the engine's error texts are
//! never written to disk; the newest error texts stay in memory for the monitor.
//!
//! The table lives in `requests.db` (SQLite) in the config directory. One thread owns
//! the connection and takes its work from a queue, so recording a request never waits
//! for the disk, and a read sees everything recorded before it.
//!
//! Rows are written by `monitor::Tracker` when a gateway request ends. Speed tests and
//! tuning trials add theirs with [`RequestLog::add`] and a [`Kind`] and `run_id` of
//! their own; usage and the monitor leave them out.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::{anyhow, Result};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::monitor::{now_ms, PromptAnatomy, RequestRecord};
use crate::Manager;

pub const FILE: &str = "requests.db";
/// Days a request is kept unless the user picks another period.
pub const DEFAULT_DAYS: u32 = 90;
pub const MAX_DAYS: u32 = 3650;
/// Oldest requests go first beyond this many, whatever their age (about 20 MB).
const MAX_ROWS: u64 = 100_000;
/// Speed tests and tuning trials don't age; only the newest this many are kept.
const MAX_RUN_ROWS: u64 = 5_000;
/// Error texts kept in memory.
const ERRORS: usize = 200;
const DAY_MS: u64 = 86_400_000;
const PRUNE_MS: u64 = DAY_MS / 4;

/// Each entry upgrades the file by one version (SQLite's `user_version`). Only add
/// entries, and only add tables or columns with a default: an older version of the app
/// must still be able to use the file.
const MIGRATIONS: &[&str] = &[
    "
CREATE TABLE requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL DEFAULT 'request',
    run_id TEXT,
    model_id TEXT NOT NULL,
    engine_id TEXT NOT NULL DEFAULT '',
    origin TEXT NOT NULL DEFAULT 'local',
    device_id TEXT,
    device TEXT,
    started_ms INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    api TEXT NOT NULL DEFAULT '',
    path TEXT NOT NULL DEFAULT '',
    stream INTEGER NOT NULL DEFAULT 0,
    status INTEGER NOT NULL DEFAULT 0,
    result TEXT NOT NULL DEFAULT 'done',
    prompt_tokens INTEGER,
    cached_tokens INTEGER,
    completion_tokens INTEGER,
    approx_prompt INTEGER NOT NULL DEFAULT 0,
    approx_tokens INTEGER NOT NULL DEFAULT 0,
    ttft_ms INTEGER,
    prompt_tps REAL,
    gen_tps REAL
);
CREATE INDEX requests_by_model ON requests (model_id, id);
CREATE INDEX requests_by_time ON requests (started_ms);
CREATE INDEX requests_by_run ON requests (run_id) WHERE run_id IS NOT NULL;
CREATE TABLE log_settings (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
",
    "
ALTER TABLE requests ADD COLUMN tool_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE requests ADD COLUMN tools_tokens INTEGER;
ALTER TABLE requests ADD COLUMN system_tokens INTEGER;
ALTER TABLE requests ADD COLUMN history_tokens INTEGER;
ALTER TABLE requests ADD COLUMN image_count INTEGER NOT NULL DEFAULT 0;
",
];

/// What a row is about. Usage counts `Request` and `Test`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A client's request through the gateway.
    #[default]
    Request,
    /// The test chat in the app; `run_id` is its test id.
    Test,
    /// A speed test of a loaded model.
    Bench,
    /// One tuning trial; `run_id` names the trial or the tuning run.
    Tune,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Request => "request",
            Kind::Test => "test",
            Kind::Bench => "bench",
            Kind::Tune => "tune",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "test" => Kind::Test,
            "bench" => Kind::Bench,
            "tune" => Kind::Tune,
            _ => Kind::Request,
        }
    }
}

const USAGE_KINDS: &str = "kind IN ('request', 'test')";

/// Who sent a request.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Caller {
    /// "local" for this computer, "lan" for a shared device.
    pub origin: &'static str,
    /// The shared device's id and its name at the time. Both are missing for this
    /// computer and for devices that use the common key.
    pub device_id: Option<String>,
    pub device: Option<String>,
}

fn origin(stored: Option<&str>) -> &'static str {
    match stored {
        Some("lan") => "lan",
        _ => "local",
    }
}

impl Caller {
    pub fn local() -> Self {
        Self { origin: "local", ..Default::default() }
    }
}

/// One row of the log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// Grows with every row; 0 until it is saved.
    pub id: i64,
    pub kind: Kind,
    /// Groups rows that belong together, such as the trials of one tuning run.
    pub run_id: Option<String>,
    /// The gateway's stable model id at the time (see `ids.rs`).
    pub model_id: String,
    pub engine_id: String,
    #[serde(flatten)]
    pub caller: Caller,
    /// "done", "failed" or "stopped".
    pub result: &'static str,
    #[serde(flatten)]
    pub record: RequestRecord,
}

impl Entry {
    pub fn new(kind: Kind, run_id: Option<String>, model_id: &str, engine_id: &str, record: RequestRecord) -> Self {
        let result = record.result();
        Self { id: 0, kind, run_id, model_id: model_id.into(), engine_id: engine_id.into(), caller: Caller::local(), result, record }
    }
}

/// Which rows to read; empty fields match everything.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Any of these ids (a model's id and its old ones).
    pub models: Vec<String>,
    pub kinds: Vec<Kind>,
    pub run_id: Option<String>,
    pub origin: Option<String>,
    pub device_id: Option<String>,
    pub result: Option<String>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    /// Only rows older than this id, for the next page.
    pub before: Option<i64>,
}

impl Filter {
    fn sql(&self) -> (String, Vec<Sql>) {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<Sql> = Vec::new();
        let mut any = |column: &str, options: Vec<String>| {
            if !options.is_empty() {
                clauses.push(format!("{column} IN ({})", vec!["?"; options.len()].join(",")));
                values.extend(options.into_iter().map(Sql::Text));
            }
        };
        any("model_id", self.models.clone());
        any("kind", self.kinds.iter().map(|k| k.name().to_owned()).collect());
        any("run_id", self.run_id.iter().cloned().collect());
        any("origin", self.origin.iter().cloned().collect());
        any("device_id", self.device_id.iter().cloned().collect());
        any("result", self.result.iter().cloned().collect());
        let time = |ms: u64| i64::try_from(ms).unwrap_or(i64::MAX);
        for (clause, value) in
            [("started_ms >= ?", self.since_ms.map(time)), ("started_ms < ?", self.until_ms.map(time)), ("id < ?", self.before)]
        {
            if let Some(value) = value {
                clauses.push(clause.into());
                values.push(Sql::Integer(value));
            }
        }
        let sql = if clauses.is_empty() { "1".into() } else { clauses.join(" AND ") };
        (sql, values)
    }
}

/// Totals over a group of requests.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Sum {
    pub requests: u64,
    pub failed: u64,
    pub stopped: u64,
    pub prompt_tokens: u64,
    /// The part of `prompt_tokens` the engine took from its cache, where it says so.
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    /// Tokens per second over all the time spent generating, from the requests whose speed is known.
    pub gen_tps: Option<f64>,
    /// Average time to the first token of streamed requests.
    pub ttft_ms: Option<f64>,
    pub last_ms: Option<u64>,
    /// Tokens and seconds behind `gen_tps`, and the sum and count behind `ttft_ms`.
    #[serde(skip)]
    parts: [f64; 4],
}

const SUMS: &str = "COUNT(*), TOTAL(result = 'failed'), TOTAL(result = 'stopped'), TOTAL(prompt_tokens), TOTAL(cached_tokens),
    TOTAL(completion_tokens), MAX(started_ms), TOTAL(CASE WHEN gen_tps > 0 THEN completion_tokens END),
    TOTAL(CASE WHEN gen_tps > 0 THEN completion_tokens / gen_tps END), TOTAL(ttft_ms), COUNT(ttft_ms)";

impl Sum {
    /// Reads `SUMS` starting at column `at`.
    fn read(row: &Row, at: usize) -> rusqlite::Result<Self> {
        let n = |i: usize| row.get::<_, f64>(at + i).map(|x| x.max(0.0) as u64);
        let mut sum = Self {
            requests: row.get::<_, i64>(at)?.max(0) as u64,
            failed: n(1)?,
            stopped: n(2)?,
            prompt_tokens: n(3)?,
            cached_tokens: n(4)?,
            completion_tokens: n(5)?,
            last_ms: row.get::<_, Option<i64>>(at + 6)?.map(|x| x.max(0) as u64),
            parts: [row.get(at + 7)?, row.get(at + 8)?, row.get(at + 9)?, row.get::<_, i64>(at + 10)? as f64],
            ..Default::default()
        };
        sum.averages();
        Ok(sum)
    }

    fn averages(&mut self) {
        let [tokens, seconds, waits, waited] = self.parts;
        self.gen_tps = (tokens > 0.0 && seconds > 0.0).then_some(tokens / seconds);
        self.ttft_ms = (waited > 0.0).then_some(waits / waited);
    }

    fn add(&mut self, other: &Sum) {
        self.requests += other.requests;
        self.failed += other.failed;
        self.stopped += other.stopped;
        self.prompt_tokens += other.prompt_tokens;
        self.cached_tokens += other.cached_tokens;
        self.completion_tokens += other.completion_tokens;
        self.last_ms = self.last_ms.max(other.last_ms);
        for (a, b) in self.parts.iter_mut().zip(other.parts) {
            *a += b;
        }
        self.averages();
    }
}

#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub totals: Sum,
    /// Local days ("2026-12-25") with requests, oldest first.
    pub by_day: Vec<(String, Sum)>,
    pub by_model: Vec<(String, Sum)>,
    /// With each device's newest name.
    pub by_device: Vec<(Caller, Sum)>,
}

/// What is kept now.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Retention {
    /// 0: until the app quits.
    pub days: u32,
    pub max_rows: u64,
    pub rows: u64,
    pub oldest_ms: Option<u64>,
    /// False when the file can't be used and the log only lives in memory.
    pub saved: bool,
}

/// The connection and what goes with it; only the log's thread touches it.
struct Store {
    db: Connection,
    path: Option<PathBuf>,
    days: u32,
    saved: bool,
    /// Rows added since the last clean-up.
    added: u32,
    pruned_ms: u64,
    errors: VecDeque<(i64, String)>,
}

fn configure(db: &mut Connection) -> rusqlite::Result<()> {
    db.busy_timeout(Duration::from_secs(5))?;
    // Removed rows are overwritten, not just marked free.
    db.pragma_update(None, "secure_delete", true)?;
    let version: usize = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).map(|v| v.max(0) as usize)?;
    // A newer version's file has more tables or columns, which the queries here don't mind.
    for (i, step) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = db.transaction()?;
        tx.execute_batch(step)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    // Fails now rather than on the first request when the table isn't what we expect.
    db.query_row(&format!("SELECT {COLUMNS} FROM requests LIMIT 1"), [], |_| Ok(())).optional()?;
    Ok(())
}

fn open_file(path: &Path) -> Result<Connection> {
    // Private like the other files the app writes: it says who used what and when.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    }
    let mut db = Connection::open(path)?;
    configure(&mut db)?;
    // The query above only reads the first page. Damage further in would make every later
    // read and clean-up fail, so find it while the file can still be set aside.
    let health: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if health != "ok" {
        return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT), Some(health)).into());
    }
    Ok(db)
}

fn is_damaged(e: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    matches!(e.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()), Some(DatabaseCorrupt | NotADatabase))
}

impl Store {
    fn open(path: Option<PathBuf>) -> Self {
        let mut db = None;
        if let Some(path) = &path {
            let mut opened = open_file(path);
            if opened.as_ref().is_err_and(is_damaged) {
                let aside = path.with_extension(format!("db.damaged-{}", uuid::Uuid::new_v4()));
                tracing::warn!("{FILE} is damaged; starting a new one and keeping the old file beside it");
                if std::fs::rename(path, aside).is_ok() {
                    opened = open_file(path);
                }
            }
            match opened {
                Ok(file) => db = Some(file),
                Err(e) => tracing::warn!("Cannot use {FILE}, so requests are only kept until the app quits: {e}"),
            }
        }
        let saved = db.is_some();
        let db = db.unwrap_or_else(|| {
            let mut memory = Connection::open_in_memory().expect("SQLite in memory");
            configure(&mut memory).expect("request log schema");
            memory
        });
        // How long to keep requests is kept with them. In settings.json, a damaged file or a
        // save by an older version would bring the default back and drop older requests.
        let days = db
            .query_row("SELECT value FROM log_settings WHERE name = 'days'", [], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or(DEFAULT_DAYS);
        let mut store = Self { db, path, days, saved, added: 0, pruned_ms: 0, errors: VecDeque::new() };
        store.prune();
        store
    }

    fn add(&mut self, e: &Entry) -> rusqlite::Result<i64> {
        let r = &e.record;
        let int = |n: Option<u64>| n.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
        let a = r.anatomy.as_ref();
        self.db
            .prepare_cached(
                "INSERT INTO requests (kind, run_id, model_id, engine_id, origin, device_id, device, started_ms, duration_ms, api, path,
                 stream, status, result, prompt_tokens, cached_tokens, completion_tokens, approx_prompt, approx_tokens, ttft_ms,
                 prompt_tps, gen_tps, tool_count, tools_tokens, system_tokens, history_tokens, image_count)
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?
            .execute(params![
                e.kind.name(),
                e.run_id,
                e.model_id,
                e.engine_id,
                e.caller.origin,
                e.caller.device_id,
                e.caller.device,
                int(Some(r.started_ms)),
                int(Some(r.duration_ms)),
                r.api,
                r.path,
                r.stream,
                r.status,
                e.result,
                int(r.prompt_tokens),
                int(r.cached_tokens),
                int(r.completion_tokens),
                r.approx_prompt,
                r.approx_tokens,
                int(r.ttft_ms),
                r.prompt_tps.filter(|x| x.is_finite()),
                r.gen_tps.filter(|x| x.is_finite()),
                a.map_or(0i64, |a| i64::from(a.tool_count)),
                a.and_then(|a| int(Some(a.tools_tokens))),
                a.and_then(|a| int(Some(a.system_tokens))),
                a.and_then(|a| int(Some(a.history_tokens))),
                a.map_or(0i64, |a| i64::from(a.image_count)),
            ])?;
        Ok(self.db.last_insert_rowid())
    }

    fn add_all(&mut self, entries: Vec<Entry>) {
        let _ = self.db.execute_batch("BEGIN");
        let mut texts = Vec::new();
        for e in entries {
            match self.add(&e) {
                Ok(id) => {
                    self.added += 1;
                    texts.extend(e.record.error.map(|text| (id, text)));
                }
                Err(e) => tracing::warn!("Cannot record a request: {e}"),
            }
        }
        if let Err(e) = self.db.execute_batch("COMMIT") {
            tracing::warn!("Cannot save recorded requests: {e}");
            let _ = self.db.execute_batch("ROLLBACK");
            // The next rows get these ids again.
            texts.clear();
        }
        self.errors.extend(texts);
        self.errors.drain(..self.errors.len().saturating_sub(ERRORS));
        if self.added >= 1000 || now_ms().saturating_sub(self.pruned_ms) > PRUNE_MS {
            self.prune();
        }
    }

    /// Drops what is past the kept period or count.
    fn prune(&mut self) {
        self.added = 0;
        self.pruned_ms = now_ms();
        let run = |db: &Connection| -> rusqlite::Result<()> {
            if self.days > 0 {
                let cutoff = self.pruned_ms.saturating_sub(u64::from(self.days) * DAY_MS) as i64;
                db.execute(&format!("DELETE FROM requests WHERE {USAGE_KINDS} AND started_ms < ?"), [cutoff])?;
            }
            for (kinds, max) in [(USAGE_KINDS.to_owned(), MAX_ROWS), (format!("NOT {USAGE_KINDS}"), MAX_RUN_ROWS)] {
                db.execute(
                    &format!(
                        "DELETE FROM requests WHERE {kinds} AND id <=
                         (SELECT id FROM requests WHERE {kinds} ORDER BY id DESC LIMIT 1 OFFSET {max})"
                    ),
                    [],
                )?;
            }
            Ok(())
        };
        if let Err(e) = run(&self.db) {
            tracing::warn!("Cannot remove old requests: {e}");
        }
    }

    /// Removes every ordinary request and gives the disk space back. Tuning history stays.
    fn clear(&mut self) -> Result<()> {
        self.db.execute(&format!("DELETE FROM requests WHERE {USAGE_KINDS}"), [])?;
        self.errors.clear();
        self.db.execute_batch("VACUUM")?;
        let Some(path) = &self.path else { return Ok(()) };
        // Files set aside as damaged hold requests as well.
        for file in path.parent().map(std::fs::read_dir).transpose()?.into_iter().flatten().flatten() {
            if file.file_name().to_string_lossy().starts_with(&format!("{FILE}.damaged-")) {
                std::fs::remove_file(file.path())?;
            }
        }
        anyhow::ensure!(self.saved, "{FILE} cannot be opened, so what it holds is still there");
        Ok(())
    }

    fn set_days(&mut self, days: u32) -> Result<()> {
        self.db
            .execute("INSERT INTO log_settings (name, value) VALUES ('days', ?1) ON CONFLICT (name) DO UPDATE SET value = ?1", [days])?;
        self.days = days;
        if days == 0 {
            return self.clear();
        }
        self.prune();
        anyhow::ensure!(self.saved, "{FILE} cannot be opened, so the period only applies until the app quits");
        Ok(())
    }

    /// Clears the requests when they are only kept until the app quits.
    fn forget(&mut self) -> Result<()> {
        if self.days == 0 {
            self.clear()?;
        }
        Ok(())
    }

    fn list(&self, filter: &Filter, limit: usize) -> rusqlite::Result<Vec<Entry>> {
        let (wanted, values) = filter.sql();
        let sql = format!("SELECT {COLUMNS} FROM requests WHERE {wanted} ORDER BY id DESC LIMIT {limit}");
        let mut rows = self.db.prepare_cached(&sql)?.query_map(params_from_iter(values), read_entry)?.collect::<Result<Vec<_>, _>>()?;
        for row in rows.iter_mut().filter(|r| r.result == "failed") {
            let kept = self.errors.iter().rev().find(|(id, _)| *id == row.id).map(|(_, text)| text.clone());
            row.record.error = Some(kept.unwrap_or_else(|| match row.record.status {
                0 => "engine did not answer".into(),
                status @ 400.. => format!("HTTP {status}"),
                _ => "the answer broke off".into(),
            }));
        }
        Ok(rows)
    }

    fn usage(&self, since_ms: Option<u64>, until_ms: Option<u64>, utc_offset_min: i64) -> rusqlite::Result<Usage> {
        let filter = Filter { since_ms, until_ms, kinds: vec![Kind::Request, Kind::Test], ..Default::default() };
        let (wanted, values) = filter.sql();
        let grouped = |key: &str, order: &str, columns: usize| -> rusqlite::Result<Vec<(Vec<Option<String>>, Sum)>> {
            let sql = format!("SELECT {key}, {SUMS} FROM requests WHERE {wanted} GROUP BY {order}");
            self.db
                .prepare_cached(&sql)?
                .query_map(params_from_iter(values.iter()), |row| {
                    let key = (0..columns).map(|i| row.get::<_, Option<String>>(i)).collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok((key, Sum::read(row, columns)?))
                })?
                .collect()
        };
        let day = format!("strftime('%Y-%m-%d', started_ms / 1000 + {}, 'unixepoch')", utc_offset_min.clamp(-1440, 1440) * 60);
        let one = |rows: Vec<(Vec<Option<String>>, Sum)>| -> Vec<(String, Sum)> {
            rows.into_iter().map(|(mut key, sum)| (key.remove(0).unwrap_or_default(), sum)).collect()
        };
        let by_day = one(grouped(&day, "1 ORDER BY 1", 1)?);
        let mut totals = Sum::default();
        by_day.iter().for_each(|(_, sum)| totals.add(sum));
        // With MAX(started_ms) in the query, SQLite takes the other plain columns
        // (the device's name) from the newest row of each group.
        let by_device = grouped("origin, device_id, device", "origin, device_id", 3)?
            .into_iter()
            .map(|(mut key, sum)| {
                let (device, device_id) = (key.remove(2), key.remove(1));
                (Caller { origin: origin(key[0].as_deref()), device_id, device }, sum)
            })
            .collect();
        Ok(Usage { totals, by_day, by_model: one(grouped("model_id", "model_id", 1)?), by_device })
    }

    fn retention(&self) -> rusqlite::Result<Retention> {
        let (rows, oldest): (i64, Option<i64>) =
            self.db.query_row(&format!("SELECT COUNT(*), MIN(started_ms) FROM requests WHERE {USAGE_KINDS}"), [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        Ok(Retention {
            days: self.days,
            max_rows: MAX_ROWS,
            rows: rows.max(0) as u64,
            oldest_ms: oldest.map(|x| x.max(0) as u64),
            saved: self.saved,
        })
    }
}

const COLUMNS: &str = "id, kind, run_id, model_id, engine_id, origin, device_id, device, started_ms, duration_ms, api, path, stream,
    status, result, prompt_tokens, cached_tokens, completion_tokens, approx_prompt, approx_tokens, ttft_ms, prompt_tps, gen_tps,
    tool_count, tools_tokens, system_tokens, history_tokens, image_count";

fn read_entry(row: &Row) -> rusqlite::Result<Entry> {
    let int = |i: usize| row.get::<_, Option<i64>>(i).map(|n| n.map(|n| n.max(0) as u64));
    let kind = Kind::parse(&row.get::<_, String>(1)?);
    let run_id: Option<String> = row.get(2)?;
    let result = match row.get::<_, String>(14)?.as_str() {
        "failed" => "failed",
        "stopped" => "stopped",
        _ => "done",
    };
    let tool_count = row.get::<_, i64>(23)?.max(0) as u32;
    let tools_tokens = int(24)?;
    let system_tokens = int(25)?;
    let history_tokens = int(26)?;
    let image_count = row.get::<_, i64>(27)?.max(0) as u32;
    let anatomy = (tool_count > 0 || image_count > 0 || tools_tokens.is_some() || system_tokens.is_some() || history_tokens.is_some())
        .then_some(PromptAnatomy {
            system_tokens: system_tokens.unwrap_or(0),
            tools_tokens: tools_tokens.unwrap_or(0),
            tool_count,
            history_tokens: history_tokens.unwrap_or(0),
            message_count: 0,
            image_count,
        })
        .filter(|a| !a.is_empty());
    Ok(Entry {
        id: row.get(0)?,
        kind,
        model_id: row.get(3)?,
        engine_id: row.get(4)?,
        caller: Caller { origin: origin(Some(&row.get::<_, String>(5)?)), device_id: row.get(6)?, device: row.get(7)? },
        result,
        record: RequestRecord {
            test_id: run_id.clone().filter(|_| kind == Kind::Test),
            started_ms: int(8)?.unwrap_or(0),
            duration_ms: int(9)?.unwrap_or(0),
            api: row.get(10)?,
            path: row.get(11)?,
            stream: row.get(12)?,
            status: row.get::<_, i64>(13)?.clamp(0, 999) as u16,
            prompt_tokens: int(15)?,
            cached_tokens: int(16)?,
            completion_tokens: int(17)?,
            approx_prompt: row.get(18)?,
            approx_tokens: row.get(19)?,
            anatomy,
            ttft_ms: int(20)?,
            prompt_tps: row.get(21)?,
            gen_tps: row.get(22)?,
            error: None,
            aborted: result == "stopped",
        },
        run_id,
    })
}

type Work = Box<dyn FnOnce(&mut Store) + Send>;

enum Job {
    Add(Box<Entry>),
    Run(Work),
}

/// A handle to the log. Clones share the same thread, which ends with the last of them.
#[derive(Clone)]
pub struct RequestLog {
    jobs: mpsc::Sender<Job>,
    /// Requests under way that will add a row.
    pending: Arc<AtomicUsize>,
}

/// Held while a request that will be recorded is under way, so quitting waits for its row.
pub struct Pending(Arc<AtomicUsize>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl RequestLog {
    pub fn open(config_dir: &Path) -> Self {
        Self::start(Some(config_dir.join(FILE)))
    }

    /// Keeps nothing on disk.
    pub fn in_memory() -> Self {
        Self::start(None)
    }

    fn start(path: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("request-log".into()).spawn(move || {
            let mut store = Store::open(path);
            loop {
                let first = match rx.recv_timeout(Duration::from_millis(PRUNE_MS)) {
                    Ok(first) => first,
                    // Nothing was asked of any model, but the kept period goes on.
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        store.prune();
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let mut next = Some(first);
                while let Some(job) = next.take() {
                    match job {
                        Job::Run(work) => work(&mut store),
                        Job::Add(entry) => {
                            // Requests that ended together share one write to the disk.
                            let mut batch = vec![*entry];
                            while batch.len() < 500 {
                                match rx.try_recv() {
                                    Ok(Job::Add(entry)) => batch.push(*entry),
                                    Ok(other) => {
                                        next = Some(other);
                                        break;
                                    }
                                    Err(_) => break,
                                }
                            }
                            store.add_all(batch);
                        }
                    }
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("Cannot start the request log: {e}");
        }
        Self { jobs: tx, pending: Arc::default() }
    }

    /// Records a row. Returns at once; the log's thread writes it.
    pub fn add(&self, entry: Entry) {
        let _ = self.jobs.send(Job::Add(Box::new(entry)));
    }

    pub fn pending(&self) -> Pending {
        self.pending.fetch_add(1, Ordering::AcqRel);
        Pending(self.pending.clone())
    }

    /// Runs `work` on the log's thread, after everything added before.
    async fn run<T: Send + 'static>(&self, work: impl FnOnce(&mut Store) -> Result<T> + Send + 'static) -> Result<T> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let job: Work = Box::new(move |store| {
            let _ = tx.send(work(store));
        });
        self.jobs.send(Job::Run(job)).map_err(|_| anyhow!("the request log stopped"))?;
        rx.await.map_err(|_| anyhow!("the request log stopped"))?
    }

    /// Matching rows, newest first.
    pub async fn list(&self, filter: Filter, limit: usize) -> Result<Vec<Entry>> {
        self.run(move |s| Ok(s.list(&filter, limit)?)).await
    }

    /// Totals of ordinary requests in a period; days are split at the caller's midnight.
    pub async fn usage(&self, since_ms: Option<u64>, until_ms: Option<u64>, utc_offset_min: i64) -> Result<Usage> {
        self.run(move |s| Ok(s.usage(since_ms, until_ms, utc_offset_min)?)).await
    }

    /// Ids of every model with a row.
    pub async fn models(&self) -> Result<Vec<String>> {
        self.run(|s| {
            Ok(s.db.prepare("SELECT DISTINCT model_id FROM requests")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// When each model last had a request, by the id it had then.
    pub async fn last_used(&self) -> Result<Vec<(String, u64)>> {
        self.run(|s| {
            let sql = format!("SELECT model_id, MAX(started_ms) FROM requests WHERE {USAGE_KINDS} GROUP BY model_id");
            let mut query = s.db.prepare_cached(&sql)?;
            let rows = query.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn retention(&self) -> Result<Retention> {
        self.run(|s| Ok(s.retention()?)).await
    }

    /// Changes how long requests are kept. A shorter period applies at once, and 0
    /// (until the app quits) also removes what was kept so far.
    pub async fn set_days(&self, days: u32) -> Result<()> {
        self.run(move |s| s.set_days(days)).await
    }

    pub async fn clear(&self) -> Result<()> {
        self.run(|s| s.clear()).await
    }

    /// Called once this process serves the gateway: with 0 days, drops what an unclean
    /// exit left behind. Not done on opening the file, because a second copy of the app
    /// opens it too before it finds the first one running.
    pub async fn begin(&self) {
        let _ = self.run(Store::forget).await;
    }

    /// Waits until everything recorded so far is on disk. Called when the app quits.
    pub async fn finish(&self) {
        // Requests of shared devices only end once their engine has stopped.
        for _ in 0..40 {
            if self.pending.load(Ordering::Acquire) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.run(Store::forget)).await;
    }
}

// ---------------------------------------------------------------- management API

pub(crate) fn routes() -> Router<Arc<Manager>> {
    Router::new().route("/lmm/requests", get(list).put(keep).delete(clear)).route("/lmm/usage", get(usage))
}

fn failed(e: anyhow::Error) -> Response {
    crate::server::err(StatusCode::INTERNAL_SERVER_ERROR, format!("request log: {e}"))
}

/// A model's id with its old ones, so its history follows a rename.
fn ids_of(mgr: &Manager, id: &str) -> Vec<String> {
    let mut ids = mgr.aliases_of(id);
    ids.push(id.to_owned());
    ids
}

/// The latest requests of a model for its monitor, whichever load they ran in.
pub(crate) async fn recent(mgr: &Manager, id: &str, limit: usize) -> Vec<Entry> {
    let filter = Filter { models: ids_of(mgr, id), kinds: vec![Kind::Request, Kind::Test], ..Default::default() };
    mgr.requests.list(filter, limit).await.unwrap_or_default()
}

/// Records a request the gateway answered itself because the model couldn't serve it
/// (busy, not enough memory, failed to load), and passes the answer on.
pub(crate) async fn refused(
    mgr: &Manager,
    model: &str,
    api: &str,
    path: &str,
    stream: bool,
    started_ms: u64,
    answer: Response,
) -> Response {
    let status = answer.status().as_u16();
    // Counting tokens isn't a use of the model (see `Tracker`).
    if path.ends_with("/count_tokens") {
        return answer;
    }
    let id = mgr.resolve_id(model).await;
    // Anything the client may have made up stays out of the log.
    if status != 404 && (mgr.entry(&id).await.is_some() || mgr.instances.read().await.contains_key(&id)) {
        let record = RequestRecord {
            started_ms,
            duration_ms: now_ms().saturating_sub(started_ms),
            api: api.into(),
            path: path.into(),
            stream,
            status,
            error: Some(format!("the gateway refused the request (HTTP {status})")),
            ..Default::default()
        };
        let mut entry = Entry::new(Kind::Request, None, &id, "", record);
        entry.caller = crate::sharing::requester();
        mgr.requests.add(entry);
    }
    answer
}

#[derive(Deserialize)]
struct ListQuery {
    model: Option<String>,
    kind: Option<Kind>,
    run_id: Option<String>,
    origin: Option<String>,
    device_id: Option<String>,
    result: Option<String>,
    since_ms: Option<u64>,
    until_ms: Option<u64>,
    before: Option<i64>,
    limit: Option<usize>,
}

async fn list(State(mgr): State<Arc<Manager>>, Query(q): Query<ListQuery>) -> Response {
    let given = |s: Option<String>| s.filter(|s| !s.is_empty());
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let filter = Filter {
        models: match given(q.model) {
            Some(model) => ids_of(&mgr, &mgr.resolve_id(&model).await),
            None => vec![],
        },
        // Tuning history only when asked for.
        kinds: match (q.kind, &q.run_id) {
            (Some(kind), _) => vec![kind],
            (None, Some(_)) => vec![],
            (None, None) => vec![Kind::Request, Kind::Test],
        },
        run_id: given(q.run_id),
        origin: given(q.origin),
        device_id: given(q.device_id),
        result: given(q.result),
        since_ms: q.since_ms,
        until_ms: q.until_ms,
        before: q.before,
    };
    match mgr.requests.list(filter, limit + 1).await {
        Ok(mut rows) => {
            let more = rows.len() > limit;
            rows.truncate(limit);
            let next = rows.last().filter(|_| more).map(|r| r.id);
            Json(json!({"requests": rows, "next": next})).into_response()
        }
        Err(e) => failed(e),
    }
}

async fn clear(State(mgr): State<Arc<Manager>>) -> Response {
    match mgr.requests.clear().await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepBody {
    days: u32,
}

async fn keep(State(mgr): State<Arc<Manager>>, Json(body): Json<KeepBody>) -> Response {
    if body.days > MAX_DAYS {
        return crate::server::err(StatusCode::BAD_REQUEST, format!("days must be 0 to {MAX_DAYS}"));
    }
    let change = async {
        mgr.requests.set_days(body.days).await?;
        mgr.requests.retention().await
    };
    match change.await {
        Ok(retention) => Json(json!({"retention": retention})).into_response(),
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
struct UsageQuery {
    since_ms: Option<u64>,
    until_ms: Option<u64>,
    #[serde(default)]
    utc_offset_min: i64,
}

fn with(mut key: serde_json::Value, sum: &Sum) -> serde_json::Value {
    if let (Some(key), serde_json::Value::Object(sum)) = (key.as_object_mut(), json!(sum)) {
        key.extend(sum);
    }
    key
}

async fn usage(State(mgr): State<Arc<Manager>>, Query(q): Query<UsageQuery>) -> Response {
    let read = async { Ok((mgr.requests.usage(q.since_ms, q.until_ms, q.utc_offset_min).await?, mgr.requests.retention().await?)) };
    let (usage, retention) = match read.await {
        Ok(found) => found,
        Err(e) => return failed(e),
    };
    // A renamed model's older requests count under its present id.
    let mut models: BTreeMap<String, Sum> = BTreeMap::new();
    for (id, sum) in &usage.by_model {
        models.entry(mgr.resolve_id(id).await).or_default().add(sum);
    }
    let tokens = |s: &Sum| std::cmp::Reverse((s.prompt_tokens + s.completion_tokens, s.requests));
    let mut models: Vec<_> = models.into_iter().collect();
    models.sort_by_key(|(_, sum)| tokens(sum));
    let mut devices = usage.by_device;
    devices.sort_by_key(|(_, sum)| tokens(sum));
    Json(json!({
        "totals": usage.totals,
        "by_day": usage.by_day.iter().map(|(day, sum)| with(json!({"day": day}), sum)).collect::<Vec<_>>(),
        "by_model": models.iter().map(|(id, sum)| with(json!({"model_id": id}), sum)).collect::<Vec<_>>(),
        "by_device": devices.iter().map(|(caller, sum)| with(json!(caller), sum)).collect::<Vec<_>>(),
        "retention": retention,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(model: &str, started_ms: u64) -> Entry {
        let record = RequestRecord {
            started_ms,
            duration_ms: 3000,
            api: "openai".into(),
            path: "/v1/chat/completions".into(),
            stream: true,
            status: 200,
            prompt_tokens: Some(100),
            cached_tokens: Some(40),
            completion_tokens: Some(50),
            ttft_ms: Some(500),
            prompt_tps: Some(200.0),
            gen_tps: Some(25.0),
            ..Default::default()
        };
        Entry::new(Kind::Request, None, model, "llamacpp", record)
    }

    async fn all(log: &RequestLog) -> Vec<Entry> {
        log.list(Filter::default(), 1000).await.unwrap()
    }

    #[tokio::test]
    async fn rows_come_back_as_recorded_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let log = RequestLog::open(dir.path());
        let now = now_ms();
        let mut sent = entry("a", now);
        sent.caller = Caller { origin: "lan", device_id: Some("d1".into()), device: Some("书房".into()) };
        log.add(sent.clone());
        let mut bad = entry("a", now + 1);
        bad.record.status = 400;
        bad.record.error = Some("the engine quoted the prompt here".into());
        bad.result = bad.record.result();
        log.add(bad);
        let rows = all(&log).await;
        sent.id = rows[1].id;
        assert_eq!(rows[1], sent);
        assert_eq!((rows[0].result, rows[0].record.error.as_deref()), ("failed", Some("the engine quoted the prompt here")));
        log.finish().await;
        drop(log);

        let again = RequestLog::open(dir.path());
        let rows = all(&again).await;
        assert_eq!(rows[1], sent);
        // The engine's words are never on disk.
        assert_eq!(rows[0].record.error.as_deref(), Some("HTTP 400"));
        let file = std::fs::read(dir.path().join(FILE)).unwrap();
        assert!(!file.windows(6).any(|w| w == b"quoted"));
        assert!(again.retention().await.unwrap().saved);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.path().join(FILE)).unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[tokio::test]
    async fn usage_groups_by_day_model_and_device() {
        let log = RequestLog::in_memory();
        // 2026-12-24 23:30 and 2026-12-25 00:30 in UTC+9.
        let late = 1_798_122_600_000;
        let mut lan = entry("b", late + 3_600_000);
        lan.caller = Caller { origin: "lan", device_id: Some("d1".into()), device: Some("旧名".into()) };
        let mut renamed = entry("b", late + 3_700_000);
        renamed.caller = Caller { device: Some("新名".into()), ..lan.caller.clone() };
        renamed.record.gen_tps = None;
        renamed.record.completion_tokens = Some(1000);
        renamed.record.aborted = true;
        renamed.result = renamed.record.result();
        let mut slow = entry("a", late);
        slow.record.gen_tps = Some(5.0);
        let mut trial = entry("a", late);
        trial.kind = Kind::Tune;
        trial.run_id = Some("run-1".into());
        for e in [entry("a", late), slow, lan, renamed, trial] {
            log.add(e);
        }
        let u = log.usage(None, None, 540).await.unwrap();
        assert_eq!(u.by_day.iter().map(|(d, s)| (d.as_str(), s.requests)).collect::<Vec<_>>(), [("2026-12-24", 2), ("2026-12-25", 2)]);
        assert_eq!((u.totals.requests, u.totals.stopped, u.totals.failed), (4, 1, 0));
        assert_eq!((u.totals.prompt_tokens, u.totals.cached_tokens, u.totals.completion_tokens), (400, 160, 1150));
        // 100 tokens over 2 s + 10 s, not the mean of 25 and 5.
        let a = &u.by_model.iter().find(|(id, _)| id == "a").unwrap().1;
        assert!((a.gen_tps.unwrap() - 100.0 / 12.0).abs() < 1e-9);
        // Tokens of requests without a speed don't count toward it.
        let b = &u.by_model.iter().find(|(id, _)| id == "b").unwrap().1;
        assert_eq!((b.gen_tps, b.ttft_ms), (Some(25.0), Some(500.0)));
        let devices: Vec<_> =
            u.by_device.iter().map(|(c, s)| (c.origin, c.device_id.as_deref(), c.device.as_deref(), s.requests)).collect();
        assert_eq!(devices, [("lan", Some("d1"), Some("新名"), 2), ("local", None, None, 2)]);
        // In UTC all four fall on the 24th.
        assert_eq!(log.usage(None, None, 0).await.unwrap().by_day.len(), 1);
        assert_eq!(log.usage(Some(late + 1), Some(late + 3_700_000), 540).await.unwrap().totals.requests, 1);

        assert_eq!(log.last_used().await.unwrap().len(), log.usage(None, None, 0).await.unwrap().by_model.len());

        let run = log.list(Filter { run_id: Some("run-1".into()), ..Default::default() }, 10).await.unwrap();
        assert_eq!((run.len(), run[0].kind), (1, Kind::Tune));
    }

    #[tokio::test]
    async fn old_requests_go_and_tuning_history_stays() {
        let dir = tempfile::tempdir().unwrap();
        let log = RequestLog::open(dir.path());
        let now = now_ms();
        let mut trial = entry("m", now - 400 * DAY_MS);
        trial.kind = Kind::Tune;
        for e in [entry("m", now - 80 * DAY_MS), trial, entry("m", now - 10 * DAY_MS), entry("m", now)] {
            log.add(e);
        }
        assert_eq!(all(&log).await.len(), 4);
        assert_eq!(log.last_used().await.unwrap(), [("m".to_owned(), now)]);
        log.set_days(30).await.unwrap();
        let kept = |rows: Vec<Entry>| rows.iter().map(|e| e.kind).collect::<Vec<_>>();
        assert_eq!(kept(all(&log).await), [Kind::Request, Kind::Request, Kind::Tune]);
        assert_eq!(log.retention().await.unwrap().rows, 2);
        // The period stays with the file, whatever happens to settings.json.
        drop(log);
        let log = RequestLog::open(dir.path());
        assert_eq!(log.retention().await.unwrap().days, 30);

        // 0 days: what was kept goes now, what comes later goes on exit.
        log.set_days(0).await.unwrap();
        assert_eq!(kept(all(&log).await), [Kind::Tune]);
        log.add(entry("m", now));
        assert_eq!(all(&log).await.len(), 2);
        // An unclean exit skips `finish`; the next start cleans up.
        drop(log);
        let log = RequestLog::open(dir.path());
        assert_eq!(all(&log).await.len(), 2);
        log.begin().await;
        assert_eq!(kept(all(&log).await), [Kind::Tune]);
        log.add(entry("m", now));
        log.finish().await;
        assert_eq!(kept(all(&log).await), [Kind::Tune]);
    }

    #[test]
    fn the_row_limit_drops_the_oldest() {
        let mut store = Store::open(None);
        store
            .db
            .execute_batch(&format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})
                 INSERT INTO requests (model_id, started_ms) SELECT 'm', i FROM n;",
                MAX_ROWS + 7
            ))
            .unwrap();
        store.days = 0;
        store.prune();
        let kept = store.retention().unwrap();
        assert_eq!((kept.rows, kept.oldest_ms), (MAX_ROWS, Some(8)));
    }

    #[tokio::test]
    async fn a_damaged_file_is_set_aside_and_an_unusable_one_only_costs_the_history() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), vec![b'x'; 5000]).unwrap();
        let log = RequestLog::open(dir.path());
        log.add(entry("m", now_ms()));
        assert_eq!(all(&log).await.len(), 1);
        assert!(log.retention().await.unwrap().saved);
        assert!(dir.path().read_dir().unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("requests.db.damaged-")));
        log.clear().await.unwrap();
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);

        // Damage behind a readable first page counts too.
        let part = tempfile::tempdir().unwrap();
        let file = part.path().join(FILE);
        let log = RequestLog::open(part.path());
        for i in 0..900 {
            log.add(entry("m", now_ms() - i));
        }
        assert_eq!(all(&log).await.len(), 900);
        drop(log);
        let mut bytes = std::fs::read(&file).unwrap();
        let middle = bytes.len() / 2 / 4096 * 4096;
        bytes[middle..middle + 8 * 4096].fill(0x5a);
        std::fs::write(&file, bytes).unwrap();
        let log = RequestLog::open(part.path());
        log.add(entry("m", now_ms()));
        assert_eq!(log.usage(None, None, 0).await.unwrap().totals.requests, 1);

        let blocked = tempfile::tempdir().unwrap();
        std::fs::create_dir(blocked.path().join(FILE)).unwrap();
        let log = RequestLog::open(blocked.path());
        log.add(entry("m", now_ms()));
        assert_eq!(all(&log).await.len(), 1);
        assert!(!log.retention().await.unwrap().saved);
        // What the unusable file holds can't be cleared, and nobody is told it was.
        assert!(log.clear().await.is_err());
        assert!(log.set_days(0).await.is_err());
    }

    #[tokio::test]
    async fn a_newer_versions_file_still_works() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = open_file(&dir.path().join(FILE)).unwrap();
            db.execute_batch("ALTER TABLE requests ADD COLUMN later TEXT; PRAGMA user_version = 99;").unwrap();
        }
        let log = RequestLog::open(dir.path());
        log.add(entry("m", now_ms()));
        assert_eq!(all(&log).await.len(), 1);
        log.finish().await;
        let db = Connection::open(dir.path().join(FILE)).unwrap();
        assert_eq!(db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 99);
    }

    #[tokio::test]
    async fn pages_and_filters() {
        let log = RequestLog::in_memory();
        for i in 0..5 {
            log.add(entry(if i % 2 == 0 { "even" } else { "odd" }, 1000 + i));
        }
        // Quitting waits for a request that is still ending.
        let (ending, other) = (log.pending(), log.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            drop(ending);
        });
        other.finish().await;
        assert_eq!(log.pending.load(Ordering::Acquire), 0);
        let first = log.list(Filter::default(), 2).await.unwrap();
        assert_eq!(first.iter().map(|e| e.record.started_ms).collect::<Vec<_>>(), [1004, 1003]);
        let next = log.list(Filter { before: Some(first[1].id), ..Default::default() }, 2).await.unwrap();
        assert_eq!(next.iter().map(|e| e.record.started_ms).collect::<Vec<_>>(), [1002, 1001]);
        let filter = Filter { models: vec!["odd".into(), "gone".into()], result: Some("done".into()), ..Default::default() };
        assert_eq!(log.list(filter, 10).await.unwrap().len(), 2);
        assert_eq!(log.models().await.unwrap().len(), 2);
        log.clear().await.unwrap();
        assert!(all(&log).await.is_empty());
    }

    #[tokio::test]
    async fn migrates_v1_schema_and_roundtrips_prompt_anatomy() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let now = now_ms();
        {
            let db = Connection::open(&file).unwrap();
            db.execute_batch(MIGRATIONS[0]).unwrap();
            db.pragma_update(None, "user_version", 1i64).unwrap();
            db.execute("INSERT INTO requests (model_id, started_ms, prompt_tokens) VALUES ('old', ?1, 50)", [now as i64 - 1000]).unwrap();
        }
        let log = RequestLog::open(dir.path());
        let mut e = entry("new", now);
        e.record.anatomy = Some(PromptAnatomy {
            system_tokens: 1200,
            tools_tokens: 18500,
            tool_count: 24,
            history_tokens: 3400,
            message_count: 0,
            image_count: 2,
        });
        log.add(e);
        let rows = all(&log).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].model_id, "new");
        assert_eq!(
            rows[0].record.anatomy.as_ref().map(|a| (a.tool_count, a.tools_tokens, a.system_tokens, a.history_tokens, a.image_count)),
            Some((24, 18500, 1200, 3400, 2))
        );
        assert_eq!(rows[1].model_id, "old");
        assert_eq!(rows[1].record.anatomy, None);
    }

    /// 1.2.0-beta.1 only knows the first version of the table. After a downgrade it must
    /// still write to the file, and a later upgrade must read what it wrote.
    #[tokio::test]
    async fn an_older_version_can_go_on_with_an_upgraded_file() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_ms();
        let log = RequestLog::open(dir.path());
        log.add(entry("new", now - 1000));
        assert_eq!(all(&log).await.len(), 1);
        drop(log);
        {
            let db = Connection::open(dir.path().join(FILE)).unwrap();
            // The columns beta.1 names in its INSERT and SELECT.
            let first = "kind, run_id, model_id, engine_id, origin, device_id, device, started_ms, duration_ms, api, path, stream, status,
                 result, prompt_tokens, cached_tokens, completion_tokens, approx_prompt, approx_tokens, ttft_ms, prompt_tps, gen_tps";
            db.execute(
                &format!(
                    "INSERT INTO requests ({first}) VALUES ('request', NULL, 'older', 'llamacpp', 'local', NULL, NULL, ?1, 5, 'openai',
                     '/v1/chat/completions', 1, 200, 'done', 10, 4, 3, 0, 0, NULL, NULL, 20.0)"
                ),
                [now as i64],
            )
            .unwrap();
            let rows: i64 = db.query_row(&format!("SELECT COUNT(*) FROM (SELECT id, {first} FROM requests)"), [], |r| r.get(0)).unwrap();
            assert_eq!(rows, 2);
        }
        let rows = all(&RequestLog::open(dir.path())).await;
        assert_eq!(rows.iter().map(|e| e.model_id.as_str()).collect::<Vec<_>>(), ["older", "new"]);
        assert_eq!((rows[0].record.prompt_tokens, &rows[0].record.anatomy), (Some(10), &None));
    }
}
