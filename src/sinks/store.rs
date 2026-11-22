//! The SQLite store: one day of raw metric samples, read back bucketed.
//!
//! Two tables, deliberately boring:
//!
//! ```text
//! series(id, metric, scope)          -- the vocabulary, one row per (metric, device)
//! samples(series_id, ts, value)       -- one row per sample, 1 s cadence
//! ```
//!
//! `metric` is the name the HEC wire carries with its `metric_name:` prefix
//! removed (`gpu.utilization_pct`, `tokens_per_sec`); engine series keep a
//! store-local `engine.` prefix the wire does not use (`engine.tokens_per_sec`),
//! and `scope` says *which* device reported it: empty for a host figure, `gpu0`
//! for one card, the endpoint URL for one engine — the wire event carries the
//! engine's `inference_engine`/`model` fields but no endpoint, and two engines can
//! serve the same model, so the endpoint stays the store's own key. The names
//! themselves are never restated here: [`series_for_snapshot`] reads them out of
//! [`crate::hec::build_metric_events`], so there is one list of exported fields
//! in this crate and a store that cannot drift from it.
//!
//! Samples are stored raw at the collector's cadence and bucketed **at read
//! time** (ADR 0007). Downsampling tiers were rejected: with a 24-hour horizon,
//! avg/min/max/median are arithmetic over rows we already have, and a tier is a
//! property of data already written — an operator-visible knob that would leave
//! every chart mixing two resolutions.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Limits;
use crate::hec::{self, MetricMode};
use crate::metrics::MetricsSnapshot;

/// How the operator wants a bucket summarised. Median is in because the rows are
/// raw: SQLite has no median function and a window-function median over an
/// 86,400-row scan is worse than sorting one bucket's worth of samples, so all
/// four are computed in the same pass, in Rust, over the values that bucketing
/// already read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agg {
    Min,
    Max,
    #[default]
    Avg,
    Median,
}

impl Agg {
    fn label(self) -> &'static str {
        match self {
            Agg::Min => "min",
            Agg::Max => "max",
            Agg::Avg => "avg",
            Agg::Median => "median",
        }
    }

    fn apply(self, values: &mut [f64]) -> Option<f64> {
        match values.first() {
            None => None,
            Some(_) if values.len() == 1 => values.first().copied(),
            Some(_) => match self {
                Agg::Min => values.iter().cloned().fold(f64::INFINITY, f64::min).into(),
                Agg::Max => values
                    .iter()
                    .cloned()
                    .fold(f64::NEG_INFINITY, f64::max)
                    .into(),
                Agg::Avg => {
                    let sum: f64 = values.iter().sum();
                    Some(sum / values.len() as f64)
                }
                // The even-count median is the mean of the two middle values —
                // the definition every other tool in this space uses, so the
                // panel and a `sqlite3` query agree.
                Agg::Median => {
                    values.sort_by(f64::total_cmp);
                    let mid = values.len() / 2;
                    Some(if values.len() % 2 == 1 {
                        values[mid]
                    } else {
                        (values[mid - 1] + values[mid]) / 2.0
                    })
                }
            },
        }
    }
}

/// One sample, as the store receives it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub metric: String,
    /// `""` for a host figure, `gpu0` for one card, an endpoint URL for one engine.
    pub scope: String,
    pub value: f64,
}

/// The series a snapshot contributes, derived from the HEC flattening.
///
/// Disk I/O and network throughput are excluded by operator decision (ADR 0007):
/// the store answers "what was GPU 2 doing at 03:00", and a saturated NIC stays
/// a question for Splunk.
pub fn series_for_snapshot(snapshot: &MetricsSnapshot) -> Vec<Sample> {
    let mut out = Vec::new();

    let host_only = MetricsSnapshot {
        engines: Vec::new(),
        ..snapshot.clone()
    };
    // No engines: exactly the host event, whose metric names are the
    // host-level part of the wire's single exported field list.
    let host_event = hec::build_metric_events(&host_only, "", "", MetricMode::Metrics)
        .into_iter()
        .next()
        .expect("a host-only snapshot yields the host event");
    let host_names: HashSet<String> = event_fields(&host_event)
        .iter()
        .map(|(metric, _)| metric.clone())
        .collect();
    for (metric, value) in event_fields(&host_event) {
        if metric.starts_with("disk.") || metric.starts_with("network.") {
            continue;
        }
        let (metric, scope) = split_gpu_scope(&metric);
        out.push(Sample {
            metric,
            scope,
            value,
        });
    }

    for engine in &snapshot.engines {
        // One engine at a time so the endpoint — which the wire event does not
        // carry {EMD} can become the scope. The field names still come from the
        // exporter.
        let one_engine = MetricsSnapshot {
            engines: vec![engine.clone()],
            ..snapshot.clone()
        };
        let Some(event) = hec::build_metric_events(&one_engine, "", "", MetricMode::Metrics)
            .into_iter()
            .find(|event| event["fields"]["inference_engine"].is_string())
        else {
            continue; // the engine reports no metrics
        };
        for (metric, value) in event_fields(&event) {
            // The host figures repeat in every engine event, and they belong
            // to the host, not to whichever endpoint was iterated: without
            // this filter `cpu.utilization_pct` grows a series per engine
            // and the panel's picker fills with duplicates.
            if host_names.contains(&metric) {
                continue;
            }
            out.push(Sample {
                // The wire carries the engine in the `inference_engine`
                // field; the store keeps its own `engine.` prefix so
                // existing series vocabulary does not fragment.
                metric: format!("engine.{metric}"),
                scope: engine.endpoint.clone(),
                value,
            });
        }
    }

    out
}

/// The wire's `metric_name:*` fields of one event, unprefixed. The engine
/// identity fields (`inference_engine`, `model`) are plain strings and drop
/// out of the `metric_name:` filter.
fn event_fields(event: &Value) -> Vec<(String, f64)> {
    let Some(fields) = event.get("fields").and_then(|f| f.as_object()) else {
        return Vec::new();
    };
    fields
        .iter()
        .filter_map(|(key, value)| {
            let name = key.strip_prefix("metric_name:")?.to_string();
            Some((name, value.as_f64()?))
        })
        .collect()
}

/// `gpu0.utilization_pct` → (`gpu.utilization_pct`, `gpu0`). Only the GPU family
/// carries its device inside the name; host figures get an empty scope.
fn split_gpu_scope(metric: &str) -> (String, String) {
    let Some((device, rest)) = metric.split_once('.') else {
        return (metric.to_string(), String::new());
    };
    if device.starts_with("gpu")
        && device.len() > 3
        && device[3..].bytes().all(|b| b.is_ascii_digit())
    {
        (format!("gpu.{rest}"), device.to_string())
    } else {
        (metric.to_string(), String::new())
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

pub struct Store {
    conn: Connection,
    path: PathBuf,
    /// `(metric, scope)` → row id, so a tick does not re-query its own vocabulary.
    ids: HashMap<(String, String), i64>,
    /// Rows in the store, incremented per write and recounted exactly by every
    /// retention pass. Counting 3 M rows every second to fill a status field
    /// would cost more than the export it reports; a running tally is free and a
    /// replayed tick over-counting by a few rows is not worth a query.
    rows: i64,
}

impl Store {
    /// Opens (creating on first use) the database at `path`. Called lazily by
    /// the sink task, so a deployment that never enables the store never sees a
    /// database file.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS series(
               id     INTEGER PRIMARY KEY,
               metric TEXT NOT NULL,
               scope  TEXT NOT NULL DEFAULT '',
               UNIQUE(metric, scope)
             );
             CREATE TABLE IF NOT EXISTS samples(
               series_id INTEGER NOT NULL,
               ts        INTEGER NOT NULL,
               value     REAL NOT NULL,
               PRIMARY KEY(series_id, ts)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS samples_ts ON samples(ts);",
        )?;
        let mut store = Self {
            conn,
            path: path.to_path_buf(),
            ids: HashMap::new(),
            rows: 0,
        };
        store.load_ids()?;
        store.rows = store.count_rows()?;
        Ok(store)
    }

    fn load_ids(&mut self) -> rusqlite::Result<()> {
        let mut statement = self.conn.prepare("SELECT id, metric, scope FROM series")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let metric: String = row.get(1)?;
            let scope: String = row.get(2)?;
            self.ids.insert((metric, scope), id);
        }
        Ok(())
    }

    /// One transaction per tick: register any new series, then insert samples.
    /// `INSERT OR REPLACE` because a replayed or lagged tick must not fail the
    /// whole write; the second sample for a timestamp wins, which is the same
    /// rule the broadcast already applies to a lagged UI subscriber.
    pub fn write_snapshot(&mut self, snapshot: &MetricsSnapshot) -> rusqlite::Result<()> {
        let samples = series_for_snapshot(snapshot);
        if samples.is_empty() {
            return Ok(());
        }
        let ts = snapshot.timestamp_ms as i64;
        let transaction = self.conn.transaction()?;
        for sample in samples {
            let key = (sample.metric.clone(), sample.scope.clone());
            let id = match self.ids.get(&key) {
                Some(id) => *id,
                None => {
                    transaction.execute(
                        "INSERT OR IGNORE INTO series(metric, scope) VALUES(?1, ?2)",
                        params![key.0, key.1],
                    )?;
                    let id: i64 = match transaction.last_insert_rowid() {
                        0 => transaction.query_row(
                            "SELECT id FROM series WHERE metric=?1 AND scope=?2",
                            params![key.0, key.1],
                            |row| row.get(0),
                        )?,
                        inserted => inserted,
                    };
                    self.ids.insert(key, id);
                    id
                }
            };
            transaction.execute(
                "INSERT OR REPLACE INTO samples(series_id, ts, value) VALUES(?1, ?2, ?3)",
                params![id, ts, sample.value],
            )?;
            // Running tally so the status line is true the second the store is
            // enabled. A replayed tick over-counts by the samples it replaced;
            // the next retention pass recounts exactly. Counting here instead of
            // in `stats` is what keeps a status field off the hot path.
            self.rows += 1;
        }
        transaction.commit()
    }

    /// Drop what is older than the horizon, then trim the oldest samples until
    /// the file is under the cap. Whichever limit bites first wins, which is the
    /// operator's answer to "how much disk may this take".
    ///
    /// Note what the cap cannot do: SQLite does not return freed pages to the
    /// operating system, so the file keeps its high-water mark until a `VACUUM`.
    /// The cap therefore bounds what the store may grow *to*, not what it
    /// shrinks back to — and the dialog says so rather than letting an operator
    /// discover it during a disk-full.
    pub fn prune(
        &mut self,
        now_ms: u64,
        retention_ms: u64,
        limits: &Limits,
    ) -> rusqlite::Result<()> {
        let cutoff = now_ms.saturating_sub(retention_ms) as i64;
        self.conn
            .execute("DELETE FROM samples WHERE ts < ?1", params![cutoff])?;

        if limits.store_max_bytes > 0 {
            // Deleting a minute of samples per pass keeps each statement a short
            // range scan instead of one giant delete, and 120 passes is an hour
            // of samples — far more than the cap can plausibly overshoot.
            for _ in 0..120 {
                if self.file_bytes() <= limits.store_max_bytes {
                    break;
                }
                let Some(oldest) = self.oldest_ts()? else {
                    break;
                };
                let Some(newest) = self.newest_ts()? else {
                    break;
                };
                // Never delete the newest sample: a store that trims itself empty
                // is worse than one that is temporarily over its cap.
                if newest - oldest <= 60_000 {
                    break;
                }
                self.conn.execute(
                    "DELETE FROM samples WHERE ts < ?1",
                    params![oldest + 60_000],
                )?;
            }
        }

        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        self.rows = self.count_rows()?;
        Ok(())
    }

    /// `(rows, bytes)`. The byte figure is the database plus its WAL sidecars —
    /// what the volume actually lost, not the logical page count.
    pub fn stats(&self) -> (i64, u64) {
        (self.rows, self.file_bytes())
    }

    fn count_rows(&self) -> rusqlite::Result<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM samples", [], |row| row.get(0))
    }

    fn file_bytes(&self) -> u64 {
        ["", "-wal", "-shm"]
            .iter()
            .map(|suffix| {
                let path = format!("{}{suffix}", self.path.display());
                std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
            })
            .sum()
    }

    fn oldest_ts(&self) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row("SELECT MIN(ts) FROM samples", [], |row| {
                row.get::<_, Option<i64>>(0)
            })
    }

    fn newest_ts(&self) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row("SELECT MAX(ts) FROM samples", [], |row| {
                row.get::<_, Option<i64>>(0)
            })
    }
}

// ---------------------------------------------------------------------------
// Reading — off the async pool, on its own read-only connection
// ---------------------------------------------------------------------------

/// One metric the store holds series for, with how many.
#[derive(Clone, Debug, Serialize)]
pub struct MetricCount {
    pub metric: String,
    pub series: i64,
}

/// Every metric with stored series. The panel's picker is built from this rather
/// than from a hard-coded list, so an engine that reports nothing contributes
/// nothing and a new adapter appears without a frontend change.
pub fn read_metrics(path: &Path) -> Vec<MetricCount> {
    let Ok(conn) = open_read_only(path) else {
        return Vec::new();
    };
    let Ok(mut statement) =
        conn.prepare("SELECT metric, COUNT(*) FROM series GROUP BY metric ORDER BY metric")
    else {
        return Vec::new();
    };
    let rows = statement.query_map([], |row| {
        Ok(MetricCount {
            metric: row.get(0)?,
            series: row.get(1)?,
        })
    });
    match rows {
        Ok(rows) => rows.filter_map(Result::ok).collect(),
        Err(_) => Vec::new(),
    }
}

/// What the panel asks for: one metric, one range, one aggregation.
#[derive(Clone, Debug, Deserialize)]
pub struct HistoryRequest {
    pub metric: String,
    /// Seconds of history ending now. Clamped into 1 minute..=7 days.
    pub range_seconds: i64,
    /// 0 means "choose one that yields a readable number of points".
    #[serde(default)]
    pub bucket_seconds: i64,
    #[serde(default)]
    pub agg: Agg,
    /// Restrict to these scopes (one GPU, one engine). Empty means every scope
    /// that has stored series — which is how "one line per GPU" happens.
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl Default for HistoryRequest {
    fn default() -> Self {
        Self {
            metric: String::new(),
            range_seconds: 3_600,
            bucket_seconds: 0,
            agg: Agg::default(),
            scopes: Vec::new(),
        }
    }
}

/// One stored series, bucketed.
#[derive(Clone, Debug, Serialize)]
pub struct HistorySeries {
    pub scope: String,
    pub points: Vec<HistoryPoint>,
}

/// A bucket: its start (epoch ms) and the aggregated value.
#[derive(Clone, Debug, Serialize)]
pub struct HistoryPoint {
    pub t: i64,
    pub v: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryReply {
    pub metric: String,
    /// What was actually drawn, so the panel can label it. An unlabelled 1-minute
    /// average across a 24-hour axis is how a power-cap excursion disappears.
    pub bucket_seconds: i64,
    pub agg: &'static str,
    pub series: Vec<HistorySeries>,
}

/// Bucket boundaries the auto-selector may pick, ascending. Snapped to values a
/// human reads on an axis rather than to range ÷ 600.
const BUCKETS: [i64; 8] = [10, 30, 60, 300, 900, 1_800, 3_600, 10_800];

/// What the panel asks for: one metric, one range, one aggregation, plus the
/// store to ask. The pair travels together so the handler can hand the whole
/// thing to `spawn_blocking` and the path never appears in a query string.
#[derive(Clone, Debug, Default)]
pub struct HistoryQuery {
    pub request: HistoryRequest,
    pub store: PathBuf,
}

impl HistoryQuery {
    pub fn new(store: PathBuf, request: HistoryRequest) -> Self {
        Self { request, store }
    }

    /// Run the query. Call it off the async pool: a 24-hour read touches
    /// 86,400 rows per series and a median sorts inside each bucket.
    pub fn run(self) -> HistoryReply {
        let empty = HistoryReply {
            metric: self.request.metric.clone(),
            agg: self.request.agg.label(),
            ..Default::default()
        };
        if self.request.metric.is_empty() {
            return empty;
        }
        match open_read_only(&self.store) {
            Ok(conn) => read_history_with(&conn, self.request).unwrap_or(empty),
            Err(_) => empty,
        }
    }
}

/// A read-only connection per query. The store task owns the writer, a
/// `Connection` is neither `Sync` nor worth multiplexing behind a mutex, and WAL
/// lets an independent reader see committed samples without blocking it. A panel
/// refresh is a query every few seconds, not every tick — this is the cheap
/// shape, and it is why the history route cannot stall the writer.
fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    use rusqlite::OpenFlags;
    // An absent database is "nothing stored yet", not an error worth reporting.
    if !path.exists() {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            None,
        ));
    }
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

fn read_history_with(conn: &Connection, request: HistoryRequest) -> rusqlite::Result<HistoryReply> {
    let range = request.range_seconds.clamp(60, 604_800);
    let bucket = if request.bucket_seconds > 0 {
        request.bucket_seconds.clamp(1, 86_400)
    } else {
        auto_bucket(range)
    };
    let bucket_ms = bucket * 1_000;
    let now = epoch_ms() as i64;
    let since = now - range * 1_000;

    let mut statement =
        conn.prepare("SELECT id, scope FROM series WHERE metric=?1 ORDER BY scope")?;
    let rows = statement.query_map(params![request.metric], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    let matched: Vec<(i64, String)> = rows
        .filter_map(Result::ok)
        .filter(|(_, scope)| request.scopes.is_empty() || request.scopes.iter().any(|s| s == scope))
        .collect();
    drop(statement);

    let mut series = Vec::with_capacity(matched.len());
    for (id, scope) in matched {
        let samples: Vec<(i64, f64)> = {
            let mut statement = conn.prepare(
                "SELECT ts, value FROM samples WHERE series_id=?1 AND ts>=?2 ORDER BY ts",
            )?;
            let rows =
                statement.query_map(params![id, since], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.filter_map(Result::ok).collect()
        };
        if samples.is_empty() {
            continue;
        }
        let mut points = Vec::new();
        let mut index = 0usize;
        while index < samples.len() {
            let start = samples[index].0 - samples[index].0.rem_euclid(bucket_ms);
            let end = start + bucket_ms;
            let mut values = Vec::new();
            while index < samples.len() && samples[index].0 < end {
                values.push(samples[index].1);
                index += 1;
            }
            if let Some(value) = request.agg.apply(&mut values) {
                points.push(HistoryPoint { t: start, v: value });
            }
        }
        if !points.is_empty() {
            series.push(HistorySeries { scope, points });
        }
    }

    Ok(HistoryReply {
        metric: request.metric,
        bucket_seconds: bucket,
        agg: request.agg.label(),
        series,
    })
}

/// Roughly 600 points at the widest, never coarser than a minute over an hour.
fn auto_bucket(range_seconds: i64) -> i64 {
    let wanted = (range_seconds / 600).max(1);
    *BUCKETS
        .iter()
        .find(|bucket| **bucket >= wanted)
        .unwrap_or(BUCKETS.last().expect("non-empty"))
}

fn epoch_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
