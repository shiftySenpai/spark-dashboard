//! Local sinks — a JSONL event file and a 24-hour SQLite metrics store
//! (ADR 0007).
//!
//! Both sinks are **off by default**, which is upstream's behaviour: nothing is
//! opened, nothing is written, no database file appears. Each is enabled from
//! the Settings dialog, and they are independent of each other and of the Splunk
//! HEC exporter — an operator who turns on both gets the same samples twice
//! through two paths, each with its own retention. There is deliberately no
//! coordination between them: the store is not an outage buffer, the exporter's
//! "drop while down" rule (ADR 0005) is untouched, and the queue semantics a
//! shared buffer would need (a shipped marker, an expired-unshipped counter, a
//! license spike at the hour Splunk returns) are what this module refuses to
//! carry.
//!
//! Storage and caps are split the way the HEC token and the engine keys are:
//! what the operator *wants* (which sinks are on, how long to keep data) is
//! editable in the browser and lives in `<state-dir>/sinks.json`; what protects
//! the disk (byte caps, the free-space floor, file paths) is flags and
//! environment only, because `PUT /api/dashboard` is unauthenticated (ADR 0003)
//! and a cap the caller controls is not a cap.
//!
//! Like `hec.rs` and `engines/keys.rs`, this module performs one named surgery
//! on one named path of the otherwise-opaque document (ADR 0002): the `logging`
//! section is the transport the settings dialog reads and writes, and this file
//! is where it actually lands.

pub mod events;
pub mod store;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, RwLock};

use crate::metrics::MetricsSnapshot;

/// Default history horizon: one day of raw samples.
pub const DEFAULT_RETENTION_HOURS: u32 = 24;
/// The dialog will not accept a horizon outside this band. Below the floor a
/// panel would be drawing from a store that forgets faster than it fills; above
/// the ceiling the byte cap, not the horizon, is doing the work anyway.
pub const MIN_RETENTION_HOURS: u32 = 1;
pub const MAX_RETENTION_HOURS: u32 = 168;

/// Default ceiling on the SQLite file: 1 GB.
pub const DEFAULT_STORE_MAX_BYTES: u64 = 1_073_741_824;
/// Default free-space floor: writing stops below 5 GB free on the volume
/// holding the state directory.
pub const DEFAULT_STORE_MIN_FREE_BYTES: u64 = 5_368_709_120;
/// Default size at which the event file rotates.
pub const DEFAULT_EVENTS_MAX_BYTES: u64 = 52_428_800;

/// How often retention runs. Pruning is a range delete over a table that holds
/// millions of rows; doing it every second would be the expensive part of the
/// tick, and a horizon measured in hours does not need it.
const RETENTION_INTERVAL: Duration = Duration::from_secs(60);

/// What the operator edits, in `<state-dir>/sinks.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinksConfig {
    /// Append every event to `<state-dir>/events.jsonl`.
    #[serde(default)]
    pub events_file: bool,
    /// Keep raw metric samples in `<state-dir>/history.sqlite`.
    #[serde(default)]
    pub metrics_store: bool,
    /// How long the store keeps samples, clamped into
    /// [`MIN_RETENTION_HOURS`]..=[`MAX_RETENTION_HOURS`] on read.
    #[serde(default = "default_retention_hours")]
    pub retention_hours: u32,
}

fn default_retention_hours() -> u32 {
    DEFAULT_RETENTION_HOURS
}

impl Default for SinksConfig {
    /// Both sinks off, keeping the default age.
    ///
    /// Written out rather than derived, because a derived default is
    /// `retention_hours: 0` and `clamped` turns that into the one-hour floor: an
    /// instance with no `sinks.json` would report "keeps 1 h" in the dialog, and
    /// a sink switched on by a document that named no age would prune a day of
    /// samples as though the operator had asked for an hour.
    fn default() -> Self {
        Self {
            events_file: false,
            metrics_store: false,
            retention_hours: DEFAULT_RETENTION_HOURS,
        }
    }
}

impl SinksConfig {
    pub fn retention_ms(&self) -> u64 {
        u64::from(self.retention_hours) * 3_600_000
    }

    pub fn any_enabled(&self) -> bool {
        self.events_file || self.metrics_store
    }

    fn clamped(mut self) -> Self {
        self.retention_hours = self
            .retention_hours
            .clamp(MIN_RETENTION_HOURS, MAX_RETENTION_HOURS);
        self
    }
}

pub type SharedSinksConfig = Arc<RwLock<SinksConfig>>;

/// The limits that are **not** editable in the browser. Flags and environment
/// only, for the reason in the module header.
#[derive(Clone, Debug)]
pub struct Limits {
    pub store_max_bytes: u64,
    pub store_min_free_bytes: u64,
    pub events_max_bytes: u64,
    /// Rotated, gzipped generations kept after the live event file.
    pub events_generations: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            store_max_bytes: DEFAULT_STORE_MAX_BYTES,
            store_min_free_bytes: DEFAULT_STORE_MIN_FREE_BYTES,
            events_max_bytes: DEFAULT_EVENTS_MAX_BYTES,
            events_generations: 5,
        }
    }
}

/// What the sinks are doing right now, merged into `GET /api/export-status` as
/// its `local` block. Short machine-readable codes, like the exporter's — the UI
/// owns the operator-facing copy.
#[derive(Clone, Debug, Serialize)]
pub struct LocalStatus {
    pub store_enabled: bool,
    pub events_enabled: bool,
    /// Rows in the store right now, after the last retention pass.
    pub store_rows: i64,
    /// Bytes the store file occupies. This holds its **high-water mark**:
    /// SQLite reuses freed pages instead of returning them, so pruning rows
    /// does not shrink the file and `store_max_bytes` reads as the ceiling it
    /// is rather than as free space the operator should get back.
    pub store_bytes: u64,
    /// Bytes the live event file occupies.
    pub events_bytes: u64,
    pub retention_hours: u32,
    pub store_max_bytes: u64,
    pub store_min_free_bytes: u64,
    /// `"disk-space"`, `"write-failed"`, `"store-unavailable"`,
    /// `"events-unavailable"`.
    pub error: Option<String>,
}

/// A standard `Mutex`, not a tokio one: the sink task publishes this between
/// ticks without holding a `Connection` (which is neither `Send` nor `Sync`)
/// across an await point, and the status handler only ever takes it to copy it.
pub type SharedLocalStatus = Arc<StdMutex<LocalStatus>>;

impl Default for LocalStatus {
    /// The shape a dialog sees in the second before the first tick publishes:
    /// everything off, and the retention an operator would be offered if they
    /// switched a sink on now. Zero here would read as "keeps nothing".
    fn default() -> Self {
        Self {
            store_enabled: false,
            events_enabled: false,
            store_rows: 0,
            store_bytes: 0,
            events_bytes: 0,
            retention_hours: DEFAULT_RETENTION_HOURS,
            store_max_bytes: 0,
            store_min_free_bytes: 0,
            error: None,
        }
    }
}

// ---------------------------------------------------------------------------
// The config file, and the document surgery that carries it
// ---------------------------------------------------------------------------

/// Reads `sinks.json`. Absent or unparseable is "both sinks off", which is
/// upstream's behaviour and the state every deployment starts in.
pub async fn load_sinks_config(path: &Path) -> SinksConfig {
    tokio::fs::read(path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SinksConfig>(&bytes).ok())
        .unwrap_or_default()
        .clamped()
}

/// Writes `sinks.json` — same ceremony as the HEC file and the key file: create
/// the parent, mode `0600`, write a uniquely named temporary file in the same
/// directory, sync it, rename over the target. A crash mid-write then leaves
/// either the old file or the new one, never a half-written configuration.
pub async fn save_sinks_config(path: &Path, config: &SinksConfig) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }

    let mut bytes = serde_json::to_vec_pretty(config).unwrap_or_else(|_| b"{}".to_vec());
    bytes.push(b'\n');

    let temp = temp_path(path);
    let mut file = tokio::fs::File::create(&temp).await?;
    file.write_all(&bytes).await?;
    file.flush().await?;
    restrict_owner(&temp).await;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&temp, path).await
}

/// `sinks.json` carries no secret, but it joins its siblings at `0600` so the
/// state directory reads uniformly to anyone auditing it.
#[cfg(unix)]
async fn restrict_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    if let Ok(metadata) = tokio::fs::metadata(path).await {
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        let _ = tokio::fs::set_permissions(path, permissions).await;
    }
}

#[cfg(not(unix))]
async fn restrict_owner(_path: &Path) {}

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sinks.json");
    path.with_file_name(format!(".{name}.{}.tmp", unique_suffix()))
}

/// Enough entropy to keep two writers in one state directory from colliding on
/// a temporary name. Not a UUID — nothing here needs one; the point is only that
/// a concurrent save must not rename over someone else's half-written file.
fn unique_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}", nanos, std::process::id())
}

/// Parses the document's `logging` section. `None` when it is absent or carries
/// nothing usable, which means "both sinks off".
pub fn sinks_from_document(document: &[u8]) -> Option<SinksConfig> {
    let value: Value = serde_json::from_slice(document).ok()?;
    let section = value.get("logging")?.as_object()?;
    let config: SinksConfig = serde_json::from_value(Value::Object(section.clone())).ok()?;
    Some(config.clamped())
}

/// Projects the stored config into the served document — there is no secret to
/// mask here — so the settings dialog reads it back through the one document
/// transport. `None` when the document is not parseable JSON.
///
/// With both sinks off the section is *removed* rather than filled with `false`:
/// absence is the disabled spelling (the same rule `export.hec` follows), and an
/// all-false section would break the guarantee that a document reads back byte
/// identically for the overwhelmingly common instance that logs nothing.
pub fn project_sinks_into_document(document: &[u8], config: &SinksConfig) -> Option<Vec<u8>> {
    if !config.any_enabled() {
        return Some(strip_sinks_from_document(document).unwrap_or_else(|| document.to_vec()));
    }
    let mut value: Value = serde_json::from_slice(document).ok()?;
    value["logging"] = json!({
        "events_file": config.events_file,
        "metrics_store": config.metrics_store,
        "retention_hours": config.retention_hours,
    });
    serde_json::to_vec(&value).ok()
}

/// Removes the `logging` section so the stored document holds layout only and
/// `sinks.json` is the single source of truth. `None` when there is nothing to
/// strip.
pub fn strip_sinks_from_document(document: &[u8]) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(document).ok()?;
    let removed = value.as_object_mut()?.remove("logging").is_some();
    if !removed {
        return None;
    }
    serde_json::to_vec(&value).ok()
}

// ---------------------------------------------------------------------------
// The sink task
// ---------------------------------------------------------------------------

/// Subscribes to the metrics broadcast as one more consumer — the same shape as
/// the HEC exporter and the WebSocket handler — and writes whatever the config
/// says to write. With both sinks off the task parks on `recv` and opens
/// nothing, which is what "off by default" has to mean for the disk.
///
/// Switching a sink off stops the writes; it does not close the file. What is
/// already stored stays there and the status keeps reporting its real size — a
/// handle that went away would report `0 samples`, which an operator reads as
/// "my history is gone" rather than "the sink is off".
pub async fn run_sinks(
    mut rx: broadcast::Receiver<String>,
    config: SharedSinksConfig,
    paths: SinkPaths,
    limits: Limits,
    status: SharedLocalStatus,
    host: String,
) {
    let mut store: Option<store::Store> = None;
    let mut events: Option<events::EventsFile> = None;
    let mut last_retention = Instant::now();
    // The last failure, kept between ticks so a sink that paused once still
    // says so on a tick where nothing happened.
    let mut error: Option<String> = None;

    loop {
        let json = match rx.recv().await {
            Ok(json) => json,
            // Lagging means the host produced faster than we consumed. Dropping
            // ticks is correct: the store is a window, not a queue, and a
            // visible gap is honest where a rewritten timestamp would be a lie.
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "local sinks lagged behind the metrics broadcast");
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        };

        // Re-read the file each tick, like the HEC target: another instance
        // sharing this state directory may have changed it, and an operator who
        // enables a sink should see it working within a second, not on restart.
        if !paths.config.as_os_str().is_empty() {
            *config.write().await = load_sinks_config(&paths.config).await;
        }
        let wanted = config.read().await.clone();

        if wanted.any_enabled() {
            let Ok(snapshot) = serde_json::from_str::<MetricsSnapshot>(&json) else {
                continue;
            };
            if wanted.metrics_store {
                write_to_store(
                    &mut store,
                    &mut last_retention,
                    &mut error,
                    &snapshot,
                    &paths.store,
                    &limits,
                    wanted.retention_ms(),
                );
            }
            if wanted.events_file {
                write_to_events(
                    &mut events,
                    &mut error,
                    &snapshot,
                    &paths.events,
                    &limits,
                    &host,
                );
            }
        }

        publish(&status, &wanted, &limits, &store, &events, error.clone());
    }
}

/// Paths the sink task owns. An empty `config` means "no file": the warm view is
/// then maintained by the dashboard handlers, which is how the tests drive it.
#[derive(Clone, Debug)]
pub struct SinkPaths {
    pub config: PathBuf,
    pub store: PathBuf,
    pub events: PathBuf,
}

impl SinkPaths {
    /// The siblings inside a state directory.
    pub fn in_state_dir(state_dir: &Path) -> Self {
        Self {
            config: state_dir.join("sinks.json"),
            store: state_dir.join("history.sqlite"),
            events: state_dir.join("events.jsonl"),
        }
    }
}

fn write_to_store(
    store: &mut Option<store::Store>,
    last_retention: &mut Instant,
    error: &mut Option<String>,
    snapshot: &MetricsSnapshot,
    path: &Path,
    limits: &Limits,
    retention_ms: u64,
) {
    if !free_space_ok(path, limits.store_min_free_bytes) {
        // Deliberately not fatal: the sink pauses, the dashboard keeps running,
        // and the status says which one stopped and why.
        tracing::warn!(
            "Local metric store paused: under {} bytes free",
            limits.store_min_free_bytes
        );
        *error = Some("disk-space".to_string());
        return;
    }

    if store.is_none() {
        match store::Store::open(path) {
            Ok(opened) => {
                tracing::info!("Local metric store enabled at {}", path.display());
                *store = Some(opened);
            }
            Err(err) => {
                tracing::warn!(
                    "Cannot open the local metric store at {}: {err}",
                    path.display()
                );
                *error = Some("store-unavailable".to_string());
                return;
            }
        }
    }

    let Some(existing) = store.as_mut() else {
        return;
    };
    match existing.write_snapshot(snapshot) {
        Ok(()) => {
            if matches!(
                error.as_deref(),
                Some("store-unavailable") | Some("write-failed")
            ) {
                *error = None;
            }
        }
        Err(err) => {
            tracing::warn!("Local metric store write failed: {err}");
            *error = Some("write-failed".to_string());
            // Drop the handle so the next tick retries with a fresh connection.
            *store = None;
            return;
        }
    }
    if last_retention.elapsed() >= RETENTION_INTERVAL {
        *last_retention = Instant::now();
        if let Err(err) = existing.prune(snapshot.timestamp_ms, retention_ms, limits) {
            tracing::warn!("Local metric store retention failed: {err}");
        }
    }
}

fn write_to_events(
    events: &mut Option<events::EventsFile>,
    error: &mut Option<String>,
    snapshot: &MetricsSnapshot,
    path: &Path,
    limits: &Limits,
    host: &str,
) {
    if events.is_none() {
        match events::EventsFile::open(path, limits.events_max_bytes, limits.events_generations) {
            Ok(opened) => {
                tracing::info!("Local event file enabled at {}", path.display());
                *events = Some(opened);
            }
            Err(err) => {
                tracing::warn!(
                    "Cannot open the local event file at {}: {err}",
                    path.display()
                );
                *error = Some("events-unavailable".to_string());
                return;
            }
        }
    }
    let Some(existing) = events.as_mut() else {
        return;
    };
    match existing.write_snapshot(snapshot, host) {
        Ok(()) => {
            if matches!(
                error.as_deref(),
                Some("events-unavailable") | Some("write-failed")
            ) {
                *error = None;
            }
        }
        Err(err) => {
            tracing::warn!("Local event file write failed: {err}");
            *error = Some("write-failed".to_string());
        }
    }
}

fn publish(
    status: &SharedLocalStatus,
    config: &SinksConfig,
    limits: &Limits,
    store: &Option<store::Store>,
    events: &Option<events::EventsFile>,
    error: Option<String>,
) {
    let mut next = LocalStatus {
        store_enabled: config.metrics_store,
        events_enabled: config.events_file,
        retention_hours: config.retention_hours,
        store_max_bytes: limits.store_max_bytes,
        store_min_free_bytes: limits.store_min_free_bytes,
        error,
        ..Default::default()
    };
    if let Some(store) = store {
        let (rows, bytes) = store.stats();
        next.store_rows = rows;
        next.store_bytes = bytes;
    }
    if let Some(events) = events {
        next.events_bytes = events.bytes();
    }
    // A poisoned lock means a earlier panic inside this task; the value is still
    // the last one written, so publish it rather than silencing the status.
    let mut guard = status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = next;
}

/// Whether the volume holding `path` still has room to write. The floor exists
/// because this app shares its host with the models: filling the disk while
/// exporting telemetry is a worse failure than not exporting.
fn free_space_ok(path: &Path, min_free_bytes: u64) -> bool {
    if min_free_bytes == 0 {
        return true;
    }
    let Some(directory) = path.parent() else {
        return true;
    };
    let wanted = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    sysinfo::Disks::new_with_refreshed_list()
        .iter()
        // Longest mount point that is a prefix of the state directory — the
        // mount it actually lives on, not the largest disk.
        .filter(|disk| wanted.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
        .map(|disk| disk.available_space() >= min_free_bytes)
        // No matching mount (a path that does not exist yet): let the write
        // itself fail and be reported rather than guessing here.
        .unwrap_or(true)
}

/// The metric names the store holds, with the number of series behind each.
/// Backs the history panel's picker, which cannot invent names it has never
/// seen: an engine that reports nothing contributes nothing, and a new adapter
/// appears without a frontend change.
pub async fn stored_metrics(store_path: &Path) -> Vec<store::MetricCount> {
    let path = store_path.to_path_buf();
    tokio::task::spawn_blocking(move || store::read_metrics(&path))
        .await
        .unwrap_or_default()
}

/// Runs a history query off the async pool. A 24-hour read touches 86,400 rows
/// per series and a median sorts inside every bucket, which is not work for the
/// thread that also serves `/healthz`.
pub async fn query_history(query: store::HistoryQuery) -> store::HistoryReply {
    tokio::task::spawn_blocking(move || query.run())
        .await
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
