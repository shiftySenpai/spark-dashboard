//! Tests for the local sinks (ADR 0007).
//!
//! The load-bearing promises here are the ones the design rests on: nothing is
//! written until an operator enables a sink, `sinks.json` rather than the stored
//! document is what survives a save, retention bounds growth from both ends, and
//! the four aggregations are right — a median that quietly becomes a mean is a
//! wrong number on an operator's chart, not a failed assertion.

use super::*;
use crate::engines::{EngineMetrics, EngineSnapshot, EngineStatus, EngineType, MetricGroup};
use crate::metrics::{
    CpuMetrics, DiskMetrics, GpuMetrics, MemoryMetrics, MetricsSnapshot, NetworkMetrics,
};
use crate::sinks::store::Store;

// -- fixtures ---------------------------------------------------------------

fn gpu(index: u32, utilization: u32) -> GpuMetrics {
    GpuMetrics {
        index: Some(index),
        name: Some("GB10".into()),
        vendor: Some("nvidia".into()),
        utilization_percent: Some(utilization),
        memory_total_bytes: Some(96 << 30),
        memory_used_bytes: Some(10 << 30),
        temperature_celsius: Some(42),
        power_watts: Some(142.5),
        power_limit_watts: None,
        clock_graphics_mhz: None,
        clock_sm_mhz: None,
        clock_memory_mhz: None,
        fan_speed_percent: None,
        pcie_rx_bytes_per_sec: Some(1_000),
        pcie_tx_bytes_per_sec: Some(2_000),
    }
}

fn engine(endpoint: &str, model: Option<&str>, running: Option<u64>) -> EngineSnapshot {
    EngineSnapshot {
        api_key_source: None,
        metric_groups: MetricGroup::all(),
        engine_type: EngineType::Vllm,
        endpoint: endpoint.into(),
        status: EngineStatus::Running,
        model: model.map(crate::engines::ModelInfo::named),
        model_metadata_error: None,
        metrics: Some(EngineMetrics {
            active_requests: running,
            ..EngineMetrics::default()
        }),
        metrics_disabled: false,
        metrics_off: None,
        metrics_error: None,
        loaded_models: None,
        recent_requests: vec![],
        deployment_mode: crate::engines::DeploymentMode::Native,
        gpu_indexes: vec![],
        pids: vec![],
        container_id: None,
    }
}

/// A snapshot at an explicit instant, which is what makes bucket tests exact:
/// the store keys on `timestamp_ms`, not on the wall clock.
fn snapshot_at(timestamp_ms: u64, gpus: Vec<GpuMetrics>) -> MetricsSnapshot {
    MetricsSnapshot {
        timestamp_ms,
        gpu: gpus.first().cloned().unwrap_or_else(|| gpu(0, 0)),
        gpus,
        cpu: CpuMetrics {
            name: None,
            aggregate_percent: 25.0,
            per_core: vec![],
        },
        memory: MemoryMetrics {
            total_bytes: 100,
            display_total_bytes: 100,
            used_bytes: 40,
            available_bytes: 60,
            cached_bytes: 0,
            gpu_estimated_bytes: None,
            gpu_memory_total_bytes: None,
            gpu_memory_used_bytes: None,
            is_unified: false,
        },
        disk: DiskMetrics {
            name: None,
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
        },
        network: NetworkMetrics {
            name: None,
            rx_bytes_per_sec: 3,
            tx_bytes_per_sec: 4,
        },
        engines: vec![],
        gpu_events: vec![],
    }
}

/// The wall clock, because the history read path measures its range back from
/// now. Samples have to be near it to be inside any range at all.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

// -- the off-by-default promise ---------------------------------------------

#[tokio::test]
async fn an_instance_with_no_sinks_file_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = SinkPaths::in_state_dir(dir.path());

    let config = load_sinks_config(&paths.config).await;
    assert!(
        !config.any_enabled(),
        "a fresh instance must match upstream: both sinks off"
    );
    // Not "empty" — absent. A disabled feature leaves no database, no WAL
    // sidecars and no line in a directory listing.
    assert!(!paths.store.exists());
    assert!(!paths.events.exists());
    assert!(!paths.config.exists());
}

#[test]
fn an_absent_config_keeps_the_default_age_not_the_floor() {
    // The file's absence is the common case, and `clamped` runs on it too: a
    // derived Default (0 hours) would be clamped to the one-hour floor, so every
    // fresh instance would tell its operator it keeps an hour of history.
    let default = SinksConfig::default();
    assert_eq!(default.retention_hours, DEFAULT_RETENTION_HOURS);
    assert_eq!(
        default.retention_ms(),
        DEFAULT_RETENTION_HOURS as u64 * 3_600_000
    );
    assert_eq!(default.clone().clamped(), default);
    assert!(!default.any_enabled());
}

#[tokio::test]
async fn retention_is_clamped_where_it_is_read() {
    // A document edited by hand, or an older dialog, must not be able to ask for
    // a store that outlives the disk.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sinks.json");
    tokio::fs::write(
        &path,
        br#"{"events_file":true,"metrics_store":true,"retention_hours":99999}"#,
    )
    .await
    .unwrap();

    let config = load_sinks_config(&path).await;
    assert_eq!(config.retention_hours, MAX_RETENTION_HOURS);
    assert!(config.events_file && config.metrics_store);

    // The other end: a zero-hour retention would prune everything it writes.
    tokio::fs::write(&path, br#"{"retention_hours":0}"#)
        .await
        .unwrap();
    assert_eq!(
        load_sinks_config(&path).await.retention_hours,
        MIN_RETENTION_HOURS
    );
}

#[tokio::test]
async fn the_config_file_round_trips_and_is_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sinks.json");
    let config = SinksConfig {
        events_file: true,
        metrics_store: true,
        retention_hours: 6,
    };

    save_sinks_config(&path, &config).await.unwrap();
    assert_eq!(load_sinks_config(&path).await, config);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Same as hec.json and engine-keys.json, so the state directory audits
        // uniformly even though this file holds no secret.
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Saving over an existing file is the disable path: the dialog writes both
    // flags false rather than deleting the file, so there is always a file that
    // says what is on and for how long.
    save_sinks_config(&path, &SinksConfig::default())
        .await
        .unwrap();
    assert!(!load_sinks_config(&path).await.any_enabled());
}

// -- document surgery -------------------------------------------------------

#[test]
fn the_stored_document_keeps_no_sink_settings() {
    let document = r#"{"version":4,"pages":[{"id":"p1"}]}"#;

    let config = SinksConfig {
        events_file: true,
        metrics_store: false,
        retention_hours: 12,
    };
    let served = project_sinks_into_document(document.as_bytes(), &config).unwrap();
    assert_eq!(sinks_from_document(&served).unwrap(), config);

    // What lands on disk is the layout alone — the mirror of the HEC rule, so a
    // state-directory backup is not a second copy of an operator's choices.
    // Compared as parsed JSON because the surgery re-serializes through a
    // `serde_json::Map`, whose key order is not the input's.
    let stored = strip_sinks_from_document(&served).unwrap();
    let round: Value = serde_json::from_slice(&stored).unwrap();
    let original: Value = serde_json::from_str(document).unwrap();
    assert_eq!(round, original);

    // Absent section is "no opinion", not "both off", at parse time: the caller
    // decides, and the server treats it as both off.
    assert!(sinks_from_document(document.as_bytes()).is_none());
    assert_eq!(
        strip_sinks_from_document(document.as_bytes()),
        None,
        "nothing to strip must not rewrite the document"
    );
}

#[test]
fn a_disabled_sink_leaves_the_served_document_alone() {
    // The instance that logs nothing is the common one, and for it the served
    // document must stay byte-identical to the stored one: "absent" is the
    // disabled spelling, exactly as `export.hec` is absent when there is no
    // target. A section of `false`s would break the round-trip guarantee.
    let document = br#"{"version":4,"pages":[{"id":"p1"}]}"#;
    let served = project_sinks_into_document(document, &SinksConfig::default()).unwrap();
    assert_eq!(served, document.to_vec());

    // And a stale section from an older save is removed once the operator turns
    // both sinks off, so the dialog cannot show a sink as on that is not.
    let stale =
        br#"{"logging":{"events_file":true,"metrics_store":true,"retention_hours":3},"version":4}"#;
    let served = project_sinks_into_document(stale, &SinksConfig::default()).unwrap();
    assert!(sinks_from_document(&served).is_none());
}

#[test]
fn a_malformed_section_is_refused_rather_than_guessed() {
    assert!(sinks_from_document(br#"{"logging":"on"}"#).is_none());
    assert!(sinks_from_document(b"not json").is_none());
}

// -- the store --------------------------------------------------------------

#[tokio::test]
async fn samples_are_stored_per_gpu_and_per_engine_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("history.sqlite")).unwrap();

    let mut snapshot = snapshot_at(now_ms(), vec![gpu(0, 10), gpu(1, 20)]);
    snapshot.engines = vec![engine("http://127.0.0.1:8000", Some("llama"), Some(3))];
    store.write_snapshot(&snapshot).unwrap();

    let metrics = store::read_metrics(&dir.path().join("history.sqlite"));
    let find = |name: &str| metrics.iter().find(|m| m.metric == name).map(|m| m.series);

    // One line per card, one line per endpoint — the grouping the panel offers.
    assert_eq!(find("gpu.utilization_pct"), Some(2));
    assert_eq!(find("engine.req_running"), Some(1));
    assert_eq!(find("cpu.utilization_pct"), Some(1));
    // The host figures ride on every flattened snapshot, so the engine pass has
    // to leave them out. Without that filter `cpu.utilization_pct` gains a
    // series per endpoint and the panel draws the same line three times.
    assert_eq!(
        metrics
            .iter()
            .filter(|m| m.metric == "cpu.utilization_pct")
            .count(),
        1,
        "host metrics duplicated under engine scopes: {metrics:?}"
    );
}

#[tokio::test]
async fn rates_never_reach_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();
    store
        .write_snapshot(&snapshot_at(now_ms(), vec![gpu(0, 5)]))
        .unwrap();

    // The exclusion is a decision, not an oversight: a per-second rate averaged
    // next to gauges invites a comparison that means nothing (ADR 0007).
    let names: Vec<String> = store::read_metrics(&path)
        .into_iter()
        .map(|m| m.metric)
        .collect();
    assert!(
        names
            .iter()
            .all(|m| !m.starts_with("disk.") && !m.starts_with("network.")),
        "excluded rates turned up: {names:?}"
    );
    assert!(
        names.iter().all(|m| !m.contains("bytes_per_sec")),
        "PCIe rates are rates too: {names:?}"
    );
}

#[tokio::test]
async fn retention_prunes_by_age() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();

    let now = now_ms();
    let hour_ms = 3_600_000;
    for age in 0..6u64 {
        let snapshot = snapshot_at(now - age * hour_ms, vec![gpu(0, 10 + age as u32)]);
        store.write_snapshot(&snapshot).unwrap();
    }
    // Six ticks, each contributing the same number of samples.
    let written = store.stats().0;
    assert_eq!(written % 6, 0, "six ticks wrote equal samples: {written}");

    // Keep 90 minutes: the ticks at now and now-1h survive, the four older ones
    // go. Ninety rather than 120 because the horizon is inclusive — a sample
    // exactly on the cutoff is kept — and that boundary is its own test.
    store.prune(now, 90 * 60_000, &Limits::default()).unwrap();
    assert_eq!(store.stats().0, written / 3, "prune kept the wrong span");

    // A recount agrees, which is what makes the running tally safe.
    assert_eq!(Store::open(&path).unwrap().stats().0, written / 3);
}

#[tokio::test]
async fn the_byte_cap_bites_inside_retention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();

    let now = now_ms();
    for second in 0..30u64 {
        // Ten seconds apart: the cap sheds a minute at a time and refuses to
        // empty the store, so samples crammed into one minute could not shrink.
        store
            .write_snapshot(&snapshot_at(
                now - second * 10_000,
                vec![gpu(0, second as u32)],
            ))
            .unwrap();
    }
    let before = store.stats().0;
    assert!(before >= 30);

    // A cap below the file's size must shed rows rather than grow past it.
    let limits = Limits {
        store_max_bytes: 1,
        ..Limits::default()
    };
    store.prune(now, 24 * 3_600_000, &limits).unwrap();
    let after = store.stats().0;
    assert!(after < before, "the cap pruned nothing");
    assert!(after > 0, "the cap emptied the store: {after}");
}

#[tokio::test]
async fn history_answers_min_max_and_avg_per_bucket() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();

    // One minute of samples on the hour, values 1..=4 then a 100 spike.
    let now = now_ms();
    let base = now - 40_000;
    for (step, value) in [1.0, 2.0, 3.0, 4.0, 100.0].into_iter().enumerate() {
        let mut metrics = gpu(0, 0);
        metrics.utilization_percent = None;
        let mut snapshot = snapshot_at(base + (step as u64) * 1_000, vec![metrics]);
        snapshot.cpu.aggregate_percent = value;
        store.write_snapshot(&snapshot).unwrap();
    }

    let ask = |agg: store::Agg| {
        store::HistoryQuery::new(
            path.clone(),
            store::HistoryRequest {
                metric: "cpu.utilization_pct".into(),
                range_seconds: 3_600,
                bucket_seconds: 3_600,
                agg,
                ..Default::default()
            },
        )
        .run()
    };

    let one_point = |agg: store::Agg| {
        let reply = ask(agg);
        assert_eq!(reply.series.len(), 1, "one scope, one line");
        assert_eq!(reply.series[0].points.len(), 1, "one bucket");
        reply.series[0].points[0].v
    };

    assert_eq!(one_point(store::Agg::Min), 1.0);
    assert_eq!(one_point(store::Agg::Max), 100.0);
    assert_eq!(one_point(store::Agg::Avg), 22.0);
    // (1,2,3,4,100) → the middle value, not the mean: the spike stops dragging
    // the whole hour, which is the reason median is on the picker.
    assert_eq!(one_point(store::Agg::Median), 3.0);
    assert_eq!(ask(store::Agg::Median).agg, "median");
    assert_eq!(ask(store::Agg::Median).bucket_seconds, 3_600);
}

#[tokio::test]
async fn the_median_of_an_even_bucket_is_the_mean_of_the_middle_two() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();

    let base = now_ms() - 30_000;
    for (step, value) in [10.0, 20.0, 30.0, 90.0].into_iter().enumerate() {
        let mut snapshot = snapshot_at(base + (step as u64) * 1_000, vec![gpu(0, 0)]);
        snapshot.cpu.aggregate_percent = value;
        store.write_snapshot(&snapshot).unwrap();
    }

    let reply = store::HistoryQuery::new(
        path,
        store::HistoryRequest {
            metric: "cpu.utilization_pct".into(),
            range_seconds: 3_600,
            bucket_seconds: 3_600,
            agg: store::Agg::Median,
            ..Default::default()
        },
    )
    .run();

    // SQLite has no median, so this is the arithmetic the read path does itself.
    assert_eq!(reply.series[0].points[0].v, 25.0);
}

#[tokio::test]
async fn a_bucket_holds_only_its_own_samples_and_a_lone_sample_survives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();

    // Two one-minute buckets, aligned to the minute so the boundary is explicit:
    // 59s and 0s of the next minute are different buckets, and a bucket with a
    // single sample must plot that sample rather than vanish.
    let now = now_ms();
    let minute_ms = 60_000;
    let aligned = now - now.rem_euclid(minute_ms);
    for (index, ts) in [aligned - 1_000, aligned, aligned + 20_000]
        .into_iter()
        .enumerate()
    {
        let mut snapshot = snapshot_at(ts, vec![gpu(0, 0)]);
        snapshot.cpu.aggregate_percent = 10.0 + index as f32;
        store.write_snapshot(&snapshot).unwrap();
    }

    let reply = store::HistoryQuery::new(
        path,
        store::HistoryRequest {
            metric: "cpu.utilization_pct".into(),
            range_seconds: 3_600,
            bucket_seconds: 60,
            agg: store::Agg::Avg,
            ..Default::default()
        },
    )
    .run();

    let points = &reply.series[0].points;
    assert_eq!(points.len(), 2, "the boundary split the samples");
    assert_eq!(
        points[0].v, 10.0,
        "the lone sample at :59 is its own bucket"
    );
    assert_eq!(
        points[1].v, 11.5,
        "the two samples after :00 average together"
    );
    assert_eq!(points[0].t, aligned as i64 - minute_ms as i64);
}

#[tokio::test]
async fn a_range_with_nothing_in_it_answers_with_no_series() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");

    // No store file at all: the panel's empty state, not a 404 and not a panic.
    let reply = store::HistoryQuery::new(
        path.clone(),
        store::HistoryRequest {
            metric: "gpu.utilization_pct".into(),
            ..Default::default()
        },
    )
    .run();
    assert!(reply.series.is_empty());

    let mut store = Store::open(&path).unwrap();
    store
        .write_snapshot(&snapshot_at(now_ms() - 8 * 3_600_000, vec![gpu(0, 55)]))
        .unwrap();
    let reply = store::HistoryQuery::new(
        path,
        store::HistoryRequest {
            metric: "gpu.utilization_pct".into(),
            range_seconds: 900,
            ..Default::default()
        },
    )
    .run();
    assert!(
        reply.series.is_empty(),
        "samples outside the range leaked in"
    );
}

#[tokio::test]
async fn scopes_pick_one_card_or_one_engine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let mut store = Store::open(&path).unwrap();

    let now = now_ms();
    let mut snapshot = snapshot_at(now, vec![gpu(0, 11), gpu(1, 22)]);
    snapshot.engines = vec![
        engine("http://127.0.0.1:8000", Some("alpha"), Some(1)),
        engine("http://127.0.0.1:8001", Some("beta"), Some(2)),
    ];
    store.write_snapshot(&snapshot).unwrap();

    let scopes = |metric: &str, wanted: &[&str]| {
        store::HistoryQuery::new(
            path.clone(),
            store::HistoryRequest {
                metric: metric.into(),
                range_seconds: 3_600,
                scopes: wanted.iter().map(|s| (*s).to_string()).collect(),
                ..Default::default()
            },
        )
        .run()
        .series
        .into_iter()
        .map(|series| series.scope)
        .collect::<Vec<_>>()
    };

    assert_eq!(scopes("gpu.utilization_pct", &["gpu1"]), ["gpu1"]);
    assert_eq!(
        scopes("engine.req_running", &[]),
        [
            "http://127.0.0.1:8000".to_string(),
            "http://127.0.0.1:8001".to_string()
        ],
        "two engines of one type are two series, not one averaged together"
    );
    assert!(scopes("engine.req_running", &["gpu0"]).is_empty());
}

// -- the event file ---------------------------------------------------------

#[tokio::test]
async fn the_event_file_records_a_startup_and_a_model_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut events = events::EventsFile::open(&path, 1 << 20, 5).unwrap();

    let mut first = snapshot_at(now_ms(), vec![]);
    first.engines = vec![engine("http://127.0.0.1:8000", Some("llama-3"), Some(0))];
    events.write_snapshot(&first, "host-a").unwrap();
    // Five more ticks of the identical state: startup and identity are one-off
    // facts, so repeating them once per second would be pure noise.
    for second in 1..6 {
        events
            .write_snapshot(&snapshot_at(now_ms() + second * 1_000, vec![]), "host-a")
            .unwrap();
    }

    let lines = read_lines(&path);
    assert_eq!(
        lines.len(),
        2,
        "startup + model identity, then silence: {lines:?}"
    );
    assert_eq!(events.bytes(), std::fs::metadata(&path).unwrap().len());
    // The file mirrors HEC's envelope minus routing: no index, because nothing
    // here is delivered anywhere.
    for line in &lines {
        assert!(line.get("index").is_none());
        assert_eq!(line["host"], "host-a");
    }
    assert_eq!(lines[0]["sourcetype"], "spark_dashboard_startup");
    assert_eq!(lines[1]["sourcetype"], "spark_dashboard_engine_model");
    assert_eq!(lines[1]["event"]["model_id"], "llama-3");

    // A model swap is a new fact and must be written.
    let mut swapped = snapshot_at(now_ms() + 6_000, vec![]);
    swapped.engines = vec![engine("http://127.0.0.1:8000", Some("qwen"), Some(0))];
    events.write_snapshot(&swapped, "host-a").unwrap();
    assert_eq!(read_lines(&path).len(), 3);
}

#[tokio::test]
async fn an_idle_tick_appends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut events = events::EventsFile::open(&path, 1 << 20, 5).unwrap();

    events.write_snapshot(&snapshot_at(1, vec![]), "h").unwrap();
    let bytes = std::fs::metadata(&path).unwrap().len();
    events.write_snapshot(&snapshot_at(2, vec![]), "h").unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes);
}

#[tokio::test]
async fn gpu_events_are_written_once_while_a_throttle_holds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut events = events::EventsFile::open(&path, 1 << 20, 5).unwrap();

    let throttle = |timestamp_ms: u64| {
        let mut snapshot = snapshot_at(timestamp_ms, vec![gpu(0, 99)]);
        snapshot.gpu_events = vec![crate::metrics::gpu::GpuEvent {
            timestamp_ms,
            gpu_index: Some(0),
            event_type: "throttle".into(),
            detail: "power".into(),
        }];
        snapshot
    };

    // The producer edge-triggers repeats (gpu::dedup_repeating), which is what
    // the sink relies on: a card pinned at its power cap must not add a line a
    // second. Here the collector has already dropped the repeats.
    let mut active = Vec::new();
    for second in 0..30 {
        let ts = now_ms() + second * 1_000;
        let mut candidate = throttle(ts);
        candidate.gpu_events = crate::metrics::gpu::dedup_repeating(
            std::mem::take(&mut candidate.gpu_events),
            &mut active,
        );
        events.write_snapshot(&candidate, "h").unwrap();
    }

    let lines = read_lines(&path);
    // startup, then exactly one throttle line for thirty asserted ticks.
    assert_eq!(lines.len(), 2, "repeating throttle leaked: {lines:?}");
    assert_eq!(lines[1]["event"]["event_type"], "throttle");
}

#[tokio::test]
async fn rotation_gzips_the_previous_generation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    // A cap small enough that the first meaningful write rotates.
    let mut events = events::EventsFile::open(&path, 120, 3).unwrap();

    let mut snapshot = snapshot_at(now_ms(), vec![]);
    snapshot.gpu_events = vec![crate::metrics::gpu::GpuEvent {
        timestamp_ms: now_ms(),
        gpu_index: Some(0),
        event_type: "throttle".into(),
        detail: "thermal slow-down".into(),
    }];
    events.write_snapshot(&snapshot, "h").unwrap();

    let rotated = path.with_extension("jsonl.1.gz");
    assert!(rotated.exists(), "no gzip generation after rotation");
    let lines = read_gzipped_lines(&rotated);
    assert!(
        lines
            .iter()
            .any(|l| l["event"]["detail"] == "thermal slow-down"),
        "rotation lost the event: {lines:?}"
    );
    // The live file restarts; the rotated bytes are what the cap is about.
    assert!(events.bytes() < 120);
}

// -- helpers ----------------------------------------------------------------

fn read_lines(path: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
        .collect()
}

fn read_gzipped_lines(path: &Path) -> Vec<serde_json::Value> {
    use flate2::read::GzDecoder;
    use std::io::Read as _;

    let mut decoder = GzDecoder::new(std::fs::File::open(path).unwrap());
    let mut text = String::new();
    decoder.read_to_string(&mut text).unwrap();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("gzip holds the same JSONL"))
        .collect()
}

// -- the free-space floor ---------------------------------------------------

#[test]
fn a_zero_floor_disables_the_check() {
    // The floor is opt-out, and an unparseable path must not block writes — the
    // write itself reports the real failure.
    assert!(free_space_ok(Path::new("/nonexistent/state/dir"), 0));
    assert!(free_space_ok(Path::new("/nonexistent/state/dir"), 1));
}
