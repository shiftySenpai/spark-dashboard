pub mod basalt;
pub mod detector;
pub mod histogram;
pub mod infernix;
pub mod keys;
pub mod llama_cpp;
pub mod prometheus;
pub mod request_log;
pub mod strata;
pub mod vllm;
pub mod warmup;

pub use keys::SharedEngineKeys;

use async_trait::async_trait;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq, Hash)]
pub enum EngineType {
    Vllm,
    LlamaCpp,
    Strata,
    Infernix,
    Basalt,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq, Hash)]
pub enum DeploymentMode {
    Docker,
    Native,
}

impl std::fmt::Display for EngineType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineType::Vllm => write!(f, "vLLM"),
            EngineType::LlamaCpp => write!(f, "llama.cpp"),
            EngineType::Strata => write!(f, "Strata"),
            EngineType::Infernix => write!(f, "Infernix"),
            EngineType::Basalt => write!(f, "Basalt"),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(tag = "type", content = "message")]
pub enum EngineStatus {
    Running,
    Loading,
    Stopped,
    Error(String),
}

/// A set of engine metrics an engine reports together or not at all
/// (ADR-0004). Each engine states on the metrics contract which groups it
/// reports; a panel whose group is not reported says so rather than showing
/// a zero, which a `null` field cannot carry — `null` already means "warming
/// up", "not emitted yet" and "feature not configured".
///
/// The variant names are the wire format, mirrored by `METRIC_GROUPS` in
/// `frontend/src/types/metrics.ts`. Adding or splitting a group is a
/// metrics-contract change.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum MetricGroup {
    /// Prefill and decode token rates and the lifetime token counters behind
    /// them, plus tokens per engine step (`avg_batch_size`).
    Throughput,
    /// Running, queued and lifetime request counts, and the swap/preemption
    /// counters.
    Requests,
    /// Mean TTFT, end-to-end latency, inter-token latency and time per output
    /// token.
    LatencyMeans,
    /// p50/p95/p99 of those latencies and the histogram buckets SLO goodput
    /// is computed from.
    LatencyPercentiles,
    /// Mean time a request waits in the queue before it is scheduled.
    QueueTime,
    /// KV cache utilization.
    KvCache,
    /// Prefix cache hit rate and query volume.
    PrefixCache,
    /// Draft/accepted token counters and the acceptance figures derived from
    /// them. Reported by an engine that *can* speculate; whether this one is
    /// configured to is what the counters themselves say.
    SpeculativeDecoding,
}

impl MetricGroup {
    /// Every metric group, in wire order.
    pub const ALL: [MetricGroup; 8] = [
        MetricGroup::Throughput,
        MetricGroup::Requests,
        MetricGroup::LatencyMeans,
        MetricGroup::LatencyPercentiles,
        MetricGroup::QueueTime,
        MetricGroup::KvCache,
        MetricGroup::PrefixCache,
        MetricGroup::SpeculativeDecoding,
    ];

    /// The set of every group — what an engine reporting everything declares.
    pub fn all() -> BTreeSet<MetricGroup> {
        Self::ALL.into_iter().collect()
    }
}

/// Why model metadata could not be read from the engine's `/v1/models`
/// endpoint. Travels on the wire next to `model` so the frontend can say
/// *why* a name is missing (or provisional) instead of silently showing the
/// command-line fallback. `None` on the snapshot means metadata resolved
/// normally.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModelMetadataError {
    /// `/v1/models` rejected the request as unauthorized (401/403) — the
    /// dashboard lacks the engine's API key. Actionable: configure a
    /// provider API key.
    AuthRequired,
    /// `/v1/models` could not be used for any non-auth reason: unreachable,
    /// non-auth error status, unparseable body, or an empty model list.
    Unavailable,
}

/// The outcome of a model-info fetch: what resolved (possibly from the
/// command-line fallback) and why the engine's own answer is missing, if it
/// is. Both can be populated at once — a fallback name accompanied by the
/// reason it is only a fallback.
#[derive(Clone, Debug, Default)]
pub struct ModelResolution {
    pub model: Option<ModelInfo>,
    pub metadata_error: Option<ModelMetadataError>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModelInfo {
    pub name: String,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
    pub precision: Option<String>,
    pub tensor_type: Option<String>,
    pub model_type: Option<String>,
    pub pipeline_tag: Option<String>,
}

/// Tail-latency percentiles in milliseconds, derived from a Prometheus
/// histogram. Any quantile may be `None` if the histogram has not yet
/// observed enough data to interpolate.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, Default)]
pub struct LatencyPercentiles {
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
}

/// SLO threshold for time-to-first-token (ms). Requests slower than this
/// are considered to have missed the SLO when computing goodput.
pub const TTFT_SLO_MS: f64 = 500.0;
/// SLO threshold for inter-token latency during decode (ms).
pub const ITL_SLO_MS: f64 = 50.0;
/// SLO threshold for end-to-end request latency (ms).
pub const E2E_SLO_MS: f64 = 5000.0;
/// SLO threshold for time per output token during decode (ms). A token
/// every 50ms is roughly 20 tok/s; mirrors the related `ITL_SLO_MS`.
pub const TPOT_SLO_MS: f64 = 50.0;

/// One Prometheus histogram bucket for transport to the frontend.
///
/// `le_seconds` is the upper bound (`le` label) for the bucket and
/// `cumulative_count` is the cumulative observation count Prometheus
/// emits. The frontend uses these to recompute goodput at custom
/// SLO thresholds without a backend roundtrip.
///
/// `+Inf` is replaced by `f64::MAX` before serialization — `serde_json`
/// emits non-finite floats as `null`/errors which would break the
/// frontend's `JSON.parse`. The interpolation logic treats values
/// at or beyond `f64::MAX` as the "overflow" bucket, matching the
/// Rust `fraction_le` semantics.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HistogramBucket {
    pub le_seconds: f64,
    pub cumulative_count: f64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, Default)]
pub struct EngineMetrics {
    pub tokens_per_sec: Option<f64>,
    pub avg_tokens_per_sec: Option<f64>,
    pub per_request_tps: Option<f64>,
    pub ttft_ms: Option<f64>,
    pub active_requests: Option<u64>,
    pub queued_requests: Option<u64>,
    pub kv_cache_percent: Option<f64>,
    pub kv_cache_is_estimated: bool,
    pub total_requests: Option<u64>,
    // --- New metrics ---
    /// Average end-to-end request latency in milliseconds.
    pub e2e_latency_ms: Option<f64>,
    /// Prompt (prefill) token throughput (tokens/sec), computed as rate from counter.
    pub prompt_tokens_per_sec: Option<f64>,
    /// Running average of prompt (prefill) token throughput (tokens/sec).
    pub avg_prompt_tokens_per_sec: Option<f64>,
    /// Per-request average prompt throughput: prompt_tokens / prefill_time (tokens/sec).
    pub per_request_prompt_tps: Option<f64>,
    /// Number of requests swapped to CPU memory (0 = healthy, >0 = memory pressure).
    pub swapped_requests: Option<u64>,
    /// GPU prefix cache hit rate as percentage (0-100).
    pub prefix_cache_hit_rate: Option<f64>,
    /// Average time a request spends waiting in the queue (ms).
    pub queue_time_ms: Option<f64>,
    /// Average inter-token latency during decode in milliseconds
    /// (gap between successive generated tokens).
    pub inter_token_latency_ms: Option<f64>,
    /// Cumulative count of scheduling preemptions.
    pub preemptions_total: Option<u64>,
    /// Cumulative prompt (prefill) tokens processed since engine start.
    /// Raw lifetime counter, not warmup-adjusted.
    pub total_prompt_tokens: Option<u64>,
    /// Cumulative generation (decode) tokens produced since engine start.
    /// Raw lifetime counter, not warmup-adjusted.
    pub total_generation_tokens: Option<u64>,
    /// Cumulative count of prefix-cache token queries since engine start.
    /// Raw lifetime counter, not warmup-adjusted.
    pub prefix_cache_queries_total: Option<u64>,
    /// Average tokens processed per engine iteration step (batch size proxy).
    pub avg_batch_size: Option<f64>,
    /// Tail latency percentiles for time-to-first-token (ms).
    pub ttft_percentiles: Option<LatencyPercentiles>,
    /// Tail latency percentiles for inter-token latency during decode (ms).
    pub itl_percentiles: Option<LatencyPercentiles>,
    /// Tail latency percentiles for end-to-end request latency (ms).
    pub e2e_percentiles: Option<LatencyPercentiles>,
    /// Goodput: percentage (0-100) of TTFT observations meeting `TTFT_SLO_MS`.
    pub ttft_goodput_pct: Option<f64>,
    /// Goodput: percentage (0-100) of ITL observations meeting `ITL_SLO_MS`.
    pub itl_goodput_pct: Option<f64>,
    /// Goodput: percentage (0-100) of E2E observations meeting `E2E_SLO_MS`.
    pub e2e_goodput_pct: Option<f64>,
    /// Raw TTFT histogram buckets (cumulative). Frontend uses these to
    /// recompute goodput at user-customized SLO thresholds.
    pub ttft_buckets: Option<Vec<HistogramBucket>>,
    /// Raw ITL histogram buckets (cumulative).
    pub itl_buckets: Option<Vec<HistogramBucket>>,
    /// Raw E2E histogram buckets (cumulative).
    pub e2e_buckets: Option<Vec<HistogramBucket>>,
    /// Average time per output token during decode in milliseconds — the
    /// gap between generating each subsequent token, excluding TTFT.
    pub tpot_ms: Option<f64>,
    /// Tail latency percentiles for time per output token (ms).
    pub tpot_percentiles: Option<LatencyPercentiles>,
    /// Goodput: percentage (0-100) of TPOT observations meeting `TPOT_SLO_MS`.
    pub tpot_goodput_pct: Option<f64>,
    /// Raw TPOT histogram buckets (cumulative).
    pub tpot_buckets: Option<Vec<HistogramBucket>>,
    // --- Speculative decoding ---
    // These are populated only when the served model has speculative decoding
    // configured (vLLM emits `vllm:spec_decode_*` only in that case). When the
    // metrics are absent all six fields are `None`, which the frontend uses to
    // hide the speculative-decoding section entirely.
    /// Cumulative speculatively-generated (draft) tokens. Raw lifetime counter,
    /// not warmup-adjusted, so it counts up continuously across the engine's life.
    pub spec_decode_draft_tokens_total: Option<u64>,
    /// Cumulative draft tokens that passed verification. Raw lifetime counter.
    pub spec_decode_accepted_tokens_total: Option<u64>,
    /// Cumulative number of speculative-decode draft attempts. Raw lifetime counter.
    pub spec_decode_drafts_total: Option<u64>,
    /// Lifetime token acceptance rate (TAR) as a percentage: accepted/draft*100.
    pub spec_decode_acceptance_rate: Option<f64>,
    /// Live (windowed) TAR from per-poll deltas: Δaccepted/Δdraft*100. Fluctuates
    /// with recent traffic; `None` during warmup and on the first reading.
    pub spec_decode_acceptance_rate_live: Option<f64>,
    /// Mean accepted tokens per draft attempt: accepted/drafts (acceptance length).
    pub spec_decode_mean_acceptance_length: Option<f64>,
    /// True while the engine is still in warmup — histogram-derived fields
    /// (averages, percentiles, goodput, rates) are intentionally `None` so the
    /// first slow inference does not pollute steady-state metrics. See
    /// `engines::warmup` for the state machine.
    pub warming_up: bool,
}

/// A per-request inference metric record.
///
/// `EngineSnapshot::recent_requests` carries the requests that finished
/// **since the previous snapshot** — a delta, not a window: the frontend
/// history store accumulates them across snapshots, and the HEC idle gate
/// only reads the newest one. Delta semantics keep the wire small for
/// engines (Strata) that re-report the same finished requests every poll.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct RecentRequest {
    pub start_ms: u64,
    pub end_ms: u64,
    /// Decode throughput for this request. `None` when the source cannot see
    /// token counts (vLLM's uvicorn access lines carry none).
    #[serde(default)]
    pub tokens_per_sec: Option<f64>,
    #[serde(default)]
    pub ttft_ms: Option<f64>,
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    /// Engine-reported finish reason ("stop", "length", "cancel", …).
    #[serde(default)]
    pub finish: Option<String>,
    /// Per-request prefix-cache hit rate (0.0-1.0), engine-reported.
    #[serde(default)]
    pub prefix_cache_hit_rate: Option<f64>,
    /// Provenance: "engine" = the engine reported the request itself
    /// (Strata's `/metrics` history); "log" = parsed from the engine's own
    /// log output, where start/end are arrival-time approximations.
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EngineSnapshot {
    pub engine_type: EngineType,
    pub endpoint: String,
    pub status: EngineStatus,
    pub model: Option<ModelInfo>,
    /// Why `model` is missing or only a command-line fallback. `None` when
    /// metadata resolved normally (or has not been attempted yet).
    pub model_metadata_error: Option<ModelMetadataError>,
    /// The metric groups this engine reports, as its adapter declares them.
    /// Always serialized — an empty set is an engine that reports nothing,
    /// which is not the same as a snapshot from a backend that predates the
    /// field (the frontend reads that as "every group", which is what such a
    /// backend reported).
    pub metric_groups: BTreeSet<MetricGroup>,
    pub metrics: Option<EngineMetrics>,
    /// True when the engine is up and serving but its `/metrics` endpoint is
    /// disabled (llama.cpp started without `--metrics`, which returns 501). Lets
    /// the UI say *why* there are no metrics instead of a generic "waiting".
    /// `false` for engines whose metrics are always available.
    #[serde(default)]
    pub metrics_disabled: bool,
    pub recent_requests: Vec<RecentRequest>,
    pub deployment_mode: DeploymentMode,
    /// Where the bearer token this engine is polled with came from, or `None`
    /// when it is polled unauthenticated. The token itself never crosses the
    /// wire; this lets the Settings dialog say “auto-detected from the engine”
    /// rather than implying the operator configured a key.
    #[serde(default)]
    pub api_key_source: Option<ApiKeySource>,
    /// Indexes of the GPU(s) this engine was observed running on, derived by
    /// matching `pids` against NVML's per-device compute-process lists.
    /// Empty = unknown (NVML unavailable, empty process lists, engine not on
    /// a GPU yet) — the UI shows nothing rather than a wrong guess. Filled in
    /// by the metrics collector at snapshot-assembly time (it owns the NVML
    /// device handles), so the copy in the shared engine state is always empty.
    pub gpu_indexes: Vec<u32>,
    /// Host-namespace PIDs belonging to the engine, used to compute
    /// `gpu_indexes`. Internal plumbing between the collector loops — not
    /// part of the wire format.
    #[serde(skip_serializing, default)]
    pub pids: Vec<u32>,
    /// Full Docker container id when the engine is running in a container
    /// discovered via the Docker scan layer. Internal-only: not serialized to
    /// the frontend (the dashboard has no use for it), but read by the log
    /// viewer to stream the exact container the dashboard is showing.
    #[serde(skip)]
    pub container_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

#[async_trait]
pub trait EngineAdapter: Send + Sync {
    fn engine_type(&self) -> EngineType;
    fn endpoint(&self) -> &str;
    /// Which metric groups this engine reports. The adapter decides, per
    /// engine rather than per type — what an engine exposes can depend on its
    /// version and on how it was launched, and only the adapter sees the
    /// scrape. A group listed here whose fields are momentarily `None` is
    /// "not yet"; a group left out is "not reported", and its panels say so.
    fn metric_groups(&self) -> BTreeSet<MetricGroup>;
    async fn health_check(&self) -> EngineStatus;
    async fn get_model_info(&self) -> ModelResolution;
    async fn get_metrics(&self) -> Option<EngineMetrics>;
    /// Whether the engine's `/metrics` endpoint is known to be disabled (as
    /// opposed to merely not-ready or transiently unreachable). Default false;
    /// llama.cpp reports true when it sees HTTP 501 (started without
    /// `--metrics`).
    fn metrics_disabled(&self) -> bool {
        false
    }
    /// Requests that finished since the previous call to this method. The
    /// poll loop calls it once per tick and merges the result with the
    /// engine's log-tail rows into `EngineSnapshot::recent_requests`.
    /// Default empty for engines with no per-request source of their own.
    async fn get_recent_requests(&self) -> Vec<RecentRequest> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Grace period state machine (D-09, D-10)
// ---------------------------------------------------------------------------

/// Safety-net refresh interval for cached model info. Model identity is static
/// for a running engine, so re-resolving `/v1/models` this rarely is enough to
/// pick up an out-of-band model swap while dropping ~99.8% of the traffic.
const MODEL_REFRESH_INTERVAL: Duration = Duration::from_secs(600);

/// Retry cooldown when nothing resolved yet (e.g. auth-gated `/v1/models` with
/// no key and no command-line hint). Prevents a 1-second hot loop while still
/// recovering a still-starting engine reasonably quickly.
const MODEL_UNRESOLVED_RETRY: Duration = Duration::from_secs(30);

/// Where the bearer token an engine is polled with came from. Serialized on the
/// snapshot (`lowercase`) so the UI can name the source; the token itself is
/// never serialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiKeySource {
    /// `--engine-api-key` / `--provider-api-key` (or their env vars).
    Operator,
    /// Typed into the Settings dialog and stored in the dashboard's key file.
    Document,
    /// Read from the engine's own launch — Strata's front keeps its `/metrics`
    /// behind the key in the config file it was started with.
    Discovered,
}

pub struct EngineState {
    pub adapter: Box<dyn EngineAdapter>,
    /// The bearer token the current adapter authenticates with. Internal only —
    /// never serialized; the *source* is what travels to the UI.
    pub api_key: Option<String>,
    /// Where that token came from, so the UI can label an auto-detected key
    /// instead of implying the operator configured it.
    pub api_key_source: Option<ApiKeySource>,
    /// A token this engine refused as unauthorized.
    ///
    /// Priority says a saved key outranks a discovered one, which is the right
    /// rule until the saved key is *wrong*: it then outranks the working key
    /// forever, and silently, because the ladder never looks at what the engine
    /// answered. One stale paste in the Settings dialog is all it takes — and
    /// `--config` discovery keeps finding the real key the whole time. This is
    /// the one piece of the engine's answer that reaches the ladder.
    pub rejected_key: Option<String>,
    /// Model identity from the launch command line, kept so an adapter rebuilt
    /// after a key change still has the same fallback it started with.
    pub model_hint: Option<String>,
    pub consecutive_failures: u32,
    pub last_seen: Instant,
    pub status: EngineStatus,
    pub stopped_at: Option<Instant>,
    pub deployment_mode: DeploymentMode,
    /// Last successfully resolved model info. Reused every poll tick instead of
    /// re-hitting `/v1/models`; invalidated on engine restart.
    pub cached_model: Option<ModelInfo>,
    /// Why the last fetch could not read metadata from the engine itself
    /// (`cached_model` is then absent or a command-line fallback). Cleared by
    /// the next fetch that resolves without error.
    pub model_metadata_error: Option<ModelMetadataError>,
    /// When `cached_model` was last populated — drives the 10-minute refresh.
    pub model_fetched_at: Option<Instant>,
    /// When a fetch was last attempted (success or unresolved) — drives the
    /// unresolved-retry cooldown.
    pub model_attempted_at: Option<Instant>,
    /// Host-namespace PIDs from the most recent detection tick. Empty for
    /// manual overrides until process/Docker detection also finds the engine.
    pub pids: Vec<u32>,
    /// Docker container id captured at detection time (Linux Docker scan only).
    /// Forwarded into each `EngineSnapshot` for the log viewer to consume.
    pub container_id: Option<String>,
    /// Per-engine log tail feeding `recent_requests` for engines without a
    /// native per-request API (vLLM, llama.cpp). Attached by `request_log::
    /// ensure` once a log source (container id or `-f` log file) is known.
    pub request_log: Option<request_log::RequestLog>,
}

impl EngineState {
    pub fn new(adapter: Box<dyn EngineAdapter>, deployment_mode: DeploymentMode) -> Self {
        Self {
            adapter,
            api_key: None,
            api_key_source: None,
            rejected_key: None,
            model_hint: None,
            consecutive_failures: 0,
            last_seen: Instant::now(),
            status: EngineStatus::Running,
            stopped_at: None,
            deployment_mode,
            cached_model: None,
            model_metadata_error: None,
            model_fetched_at: None,
            model_attempted_at: None,
            pids: Vec::new(),
            container_id: None,
            request_log: None,
        }
    }

    /// Whether `/v1/models` should be hit on this poll tick. Returns `true`
    /// only when there is no cleanly resolved model and the unresolved
    /// cooldown has elapsed, or when the cached model is older than the
    /// refresh interval. A resolution that carried a metadata error is
    /// provisional even when it produced a name (the command-line fallback),
    /// so it retries on the short cooldown rather than being trusted for the
    /// full refresh interval — an operator who fixes the API key sees the
    /// warning clear within the cooldown, not after ten minutes.
    pub fn should_fetch_model(&self) -> bool {
        if self.model_metadata_error.is_some() {
            return match self.model_attempted_at {
                None => true,
                Some(attempted) => attempted.elapsed() >= MODEL_UNRESOLVED_RETRY,
            };
        }
        match (&self.cached_model, self.model_fetched_at) {
            (Some(_), Some(fetched)) => fetched.elapsed() >= MODEL_REFRESH_INTERVAL,
            (Some(_), None) => true,
            (None, _) => match self.model_attempted_at {
                None => true,
                Some(attempted) => attempted.elapsed() >= MODEL_UNRESOLVED_RETRY,
            },
        }
    }

    /// Record the outcome of a model-info fetch. Always stamps the attempt
    /// and the metadata error (so a clean fetch clears a stale warning);
    /// only updates the cache + refresh clock when something resolved. An
    /// errored fetch that produced no name keeps the last-known model
    /// visible, with the fresh error explaining why it may be stale.
    pub fn cache_model(&mut self, resolution: ModelResolution) {
        let now = Instant::now();
        self.model_attempted_at = Some(now);
        self.model_metadata_error = resolution.metadata_error;
        // A refusal is about the credential, not about model metadata, so it is
        // recorded here only as the token that got refused.
        //
        // Deliberately never cleared by a later success: that would hand the
        // place back to the refused key on the next tick and start the 401 again,
        // every tick, forever. It falls out of use instead — a key the operator
        // edits or deletes no longer matches what is remembered, and an engine
        // that goes away loses the verdict with the rest of its state.
        if resolution.metadata_error == Some(ModelMetadataError::AuthRequired) {
            self.rejected_key = self.api_key.clone();
        }
        if resolution.model.is_some() {
            self.cached_model = resolution.model;
            self.model_fetched_at = Some(now);
        }
    }

    /// Drop the cached model so the next successful probe re-resolves it.
    fn invalidate_model_cache(&mut self) {
        self.cached_model = None;
        self.model_metadata_error = None;
        self.model_fetched_at = None;
        self.model_attempted_at = None;
    }

    /// Update state based on the result of a health probe.
    ///
    /// On success: reset failure counter, update last_seen, set Running.
    /// On failure: increment counter. If >= 3, transition to Stopped and
    /// record the moment we entered Stopped (only if not already stopped).
    pub fn record_probe_result(&mut self, success: bool) {
        if success {
            self.consecutive_failures = 0;
            self.last_seen = Instant::now();
            self.status = EngineStatus::Running;
            self.stopped_at = None;
        } else {
            self.consecutive_failures += 1;
            if self.consecutive_failures >= 3 {
                if self.stopped_at.is_none() {
                    self.stopped_at = Some(Instant::now());
                    // Engine left Running — treat a later recovery as a
                    // restart and re-resolve the model exactly once.
                    self.invalidate_model_cache();
                }
                self.status = EngineStatus::Stopped;
            }
        }
    }

    /// The snapshot this engine contributes to a poll tick. What it reports is
    /// whatever its adapter declares — the snapshot never decides that itself.
    fn snapshot(
        &self,
        status: EngineStatus,
        model: Option<ModelInfo>,
        metrics: Option<EngineMetrics>,
    ) -> EngineSnapshot {
        EngineSnapshot {
            engine_type: self.adapter.engine_type(),
            endpoint: self.adapter.endpoint().to_string(),
            status,
            model,
            model_metadata_error: self.model_metadata_error,
            metric_groups: self.adapter.metric_groups(),
            metrics,
            // The fork's own field: the collector loop knows whether the engine
            // is up, and the adapter is only asked when it is. Overwritten by
            // the caller, which is why `snapshot` never reads it here.
            metrics_disabled: false,
            recent_requests: Vec::new(),
            deployment_mode: self.deployment_mode.clone(),
            api_key_source: self.api_key_source,
            gpu_indexes: Vec::new(),
            pids: self.pids.clone(),
            container_id: self.container_id.clone(),
        }
    }

    /// Returns true when the engine has been in Stopped state for longer than
    /// 30 seconds, meaning it should be removed from the active engine list.
    pub fn should_remove(&self) -> bool {
        if let Some(stopped) = self.stopped_at {
            self.status == EngineStatus::Stopped && stopped.elapsed() > Duration::from_secs(30)
        } else {
            false
        }
    }
}

/// Clear the PID set of every engine the current detection pass did not see.
/// Their snapshots keep being emitted through the grace period, but matching
/// stale PIDs against NVML risks a wrong GPU badge once the OS recycles a PID.
fn clear_stale_pids(
    engine_map: &mut HashMap<(EngineType, String), EngineState>,
    detected_keys: &std::collections::HashSet<(EngineType, String)>,
) {
    for (key, state) in engine_map.iter_mut() {
        if !detected_keys.contains(key) {
            state.pids.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// Manual override (D-11, D-12)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct EngineOverride {
    pub engine_type: EngineType,
    pub endpoint: String,
    /// Optional bearer token for an auth-gated endpoint. Never printed. Kept
    /// for the startup log only — the collector resolves the key to use per
    /// endpoint itself (Settings dialog, then these flags, then the engine's
    /// own launch), so it never reads this back.
    pub api_key: Option<String>,
}

// Manual Debug so the API key is never leaked into logs (the override list is
// logged with `{:?}` at startup).
impl std::fmt::Debug for EngineOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOverride")
            .field("engine_type", &self.engine_type)
            .field("endpoint", &self.endpoint)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

// ---------------------------------------------------------------------------
// API key resolution
// ---------------------------------------------------------------------------

/// Resolves the bearer token for an engine endpoint: an explicit per-endpoint
/// key wins, otherwise the global fallback (env / `--provider-api-key`).
#[derive(Clone, Default)]
pub struct ApiKeyResolver {
    per_endpoint: HashMap<String, String>,
    global: Option<String>,
}

impl ApiKeyResolver {
    /// Build from index-paired `--engine-url` / `--engine-api-key` vectors plus
    /// a global fallback. Extra keys (no matching URL) and empty keys are
    /// ignored.
    pub fn from_pairs(
        engine_urls: &[String],
        engine_api_keys: &[String],
        global: Option<String>,
    ) -> Self {
        let per_endpoint = engine_urls
            .iter()
            .zip(engine_api_keys.iter())
            .filter(|(_, k)| !k.is_empty())
            .map(|(url, key)| (url.clone(), key.clone()))
            .collect();
        Self {
            per_endpoint,
            global: global.filter(|g| !g.is_empty()),
        }
    }

    /// The key to use for `endpoint`, if any.
    pub fn resolve(&self, endpoint: &str) -> Option<String> {
        self.per_endpoint
            .get(endpoint)
            .cloned()
            .or_else(|| self.global.clone())
    }
}

// ---------------------------------------------------------------------------
// Adapter factory
// ---------------------------------------------------------------------------

/// Where the bearer token to poll `endpoint` with comes from.
///
/// Newest intent first: a key typed into the Settings dialog beats a launch
/// flag, which beats a key read off the engine's own command line. The last one
/// is a convenience for a local engine the dashboard has no other relationship
/// with, so anything the operator states explicitly outranks it.
pub async fn resolve_api_key(
    document_keys: &SharedEngineKeys,
    operator_keys: &ApiKeyResolver,
    endpoint: &str,
    discovered: Option<&str>,
    rejected: Option<&str>,
) -> (Option<String>, Option<ApiKeySource>) {
    let candidates = [
        document_keys
            .read()
            .await
            .get(endpoint)
            .cloned()
            .map(|key| (key, ApiKeySource::Document)),
        operator_keys
            .resolve(endpoint)
            .map(|key| (key, ApiKeySource::Operator)),
        discovered.map(|key| (key.to_string(), ApiKeySource::Discovered)),
    ];

    // Priority is intent, so it still decides the order — with one exception the
    // order alone cannot express: a credential the engine has already refused
    // does not get to keep its place ahead of a candidate that works.
    let mut refused = None;
    for (key, source) in candidates.into_iter().flatten() {
        if rejected == Some(key.as_str()) {
            // Kept as the last resort so a lone wrong key is still reported as
            // "Saved here": polling it unauthenticated would tell the operator
            // no key is configured, which is the more misleading of the two.
            refused = Some((key, source));
            continue;
        }
        return (Some(key), Some(source));
    }
    match refused {
        Some((key, source)) => (Some(key), Some(source)),
        None => (None, None),
    }
}

pub fn create_adapter(
    engine_type: EngineType,
    endpoint: String,
    client: reqwest::Client,
    model_hint: Option<String>,
    api_key: Option<String>,
) -> Box<dyn EngineAdapter> {
    match engine_type {
        EngineType::Vllm => Box::new(vllm::VllmAdapter::new(
            client, endpoint, model_hint, api_key,
        )),
        EngineType::LlamaCpp => Box::new(llama_cpp::LlamaCppAdapter::new(
            client, endpoint, model_hint, api_key,
        )),
        EngineType::Strata => Box::new(strata::StrataAdapter::new(
            client, endpoint, model_hint, api_key,
        )),
        EngineType::Infernix => Box::new(infernix::InfernixAdapter::new(
            client, endpoint, model_hint, api_key,
        )),
        EngineType::Basalt => Box::new(basalt::BasaltAdapter::new(
            client, endpoint, model_hint, api_key,
        )),
    }
}

// ---------------------------------------------------------------------------
// Engine collector loop
// ---------------------------------------------------------------------------

/// Attaches a newly discovered container to an engine that had none, reporting
/// whether it changed anything.
///
/// The engine map assigns `container_id` only for a key it is inserting for the
/// first time, and an engine can exist before its container is known: one
/// configured with `--engine-url` is seeded before any detection has run at
/// all, and a containerized one can be found by its host process before the
/// Docker scan reaches it. Without this back-fill such an engine keeps
/// `container_id: None` for its whole life, and the log viewer — which resolves
/// an endpoint to a container through exactly this field — can never stream it.
///
/// An engine that already has a container keeps it: re-pointing a live log
/// stream at a different container mid-session is not something a detection
/// tick should do quietly.
fn adopt_container(state: &mut EngineState, container_id: Option<&str>) -> bool {
    if state.container_id.is_some() {
        return false;
    }
    let Some(id) = container_id else {
        return false;
    };

    state.container_id = Some(id.to_string());
    // Learning the container also settles where the engine runs — a manual
    // override is seeded as Native because nothing knew any better yet.
    state.deployment_mode = DeploymentMode::Docker;
    true
}

/// Runs the engine detection and metrics collection loop.
///
/// This function is spawned as a background tokio task. It:
/// 1. Detects engines every 5 seconds via process scan + Docker + API probe
/// 2. Polls each active engine every 1 second for health + metrics
/// 3. Resolves model info from `/v1/models` only on first success, then reuses
///    the cached value — re-resolving on engine restart or every 10 minutes
///    as a safety net (model identity is static for a running engine)
/// 4. Maintains grace period state (3 failures -> Stopped, 30s -> removed)
/// 5. Writes current snapshots into the shared `Arc<RwLock<Vec<EngineSnapshot>>>`
pub async fn engine_collector_loop(
    shared_snapshots: Arc<RwLock<Vec<EngineSnapshot>>>,
    overrides: Vec<EngineOverride>,
    api_keys: ApiKeyResolver,
    document_keys: SharedEngineKeys,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap_or_default();

    // `System::new()` refreshes no process fields at all — notably not
    // `cmd()`, which stays empty for every process. The cmdline fallback scan
    // below (and with it `python -m vllm...` and the Strata front) needs it,
    // so request it explicitly; the `read_proc_cmdline` path stays as the
    // safety net for entries sysinfo still reports cmd-less. The detection
    // tick has to ask for `cmd()` too — see the comment there.
    let mut sys =
        sysinfo::System::new_with_specifics(sysinfo::RefreshKind::nothing().with_processes(
            sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::OnlyIfNotSet),
        ));
    let mut engine_map: HashMap<(EngineType, String), EngineState> = HashMap::new();

    // Seed manual overrides into the engine map at startup (D-12)
    for ov in &overrides {
        let (api_key, api_key_source) =
            resolve_api_key(&document_keys, &api_keys, &ov.endpoint, None, None).await;
        let adapter = create_adapter(
            ov.engine_type.clone(),
            ov.endpoint.clone(),
            client.clone(),
            None,
            api_key.clone(),
        );
        let key = (ov.engine_type.clone(), ov.endpoint.clone());
        let mut state = EngineState::new(adapter, DeploymentMode::Native);
        state.api_key = api_key;
        state.api_key_source = api_key_source;
        engine_map.insert(key, state);
        tracing::info!(
            "Manual engine override registered: {} at {}",
            ov.engine_type,
            ov.endpoint
        );
    }

    let mut detection_interval = tokio::time::interval(Duration::from_secs(5));
    let mut poll_interval = tokio::time::interval(Duration::from_secs(1));
    // What each engine's own launch revealed about its key, kept across ticks:
    // a detection pass that comes back cmd-less (or an engine whose config file
    // is briefly unreadable) must not drop a working key and silently blind the
    // panel.
    let mut discovered_keys: HashMap<String, String> = HashMap::new();

    loop {
        tokio::select! {
            _ = detection_interval.tick() => {
                // Refresh process list for scanning. Deliberately
                // `_specifics`: `System::refresh_processes` ignores the kind
                // given to `new_with_specifics` and hardcodes one without
                // `with_cmd`, so every process that started after the
                // collector began would come back cmd-less and the cmdline
                // scan could never match it — Strata's Python front
                // (`serve/server.py --engine strata --port …`, process name
                // `python`) and `python -m vllm…` would be invisible until a
                // dashboard restart. Other fields match what
                // `refresh_processes` would have requested so PID-tree
                // expansion (and with it GPU attribution) is unchanged.
                sys.refresh_processes_specifics(
                    sysinfo::ProcessesToUpdate::All,
                    true,
                    sysinfo::ProcessRefreshKind::nothing()
                        .with_memory()
                        .with_cpu()
                        .with_disk_usage()
                        .with_exe(sysinfo::UpdateKind::OnlyIfNotSet)
                        .with_tasks()
                        .with_cmd(sysinfo::UpdateKind::OnlyIfNotSet),
                );

                let detected = detector::detect_engines(&sys, &client).await;

                for d in &detected {
                    if let Some(key) = &d.api_key {
                        discovered_keys.insert(d.endpoint.clone(), key.clone());
                    }
                }

                // Add newly detected engines
                for d in &detected {
                    let key = (d.engine_type.clone(), d.endpoint.clone());
                    let state = engine_map.entry(key).or_insert_with(|| {
                        let adapter = create_adapter(
                            d.engine_type.clone(),
                            d.endpoint.clone(),
                            client.clone(),
                            d.served_model.clone(),
                            // The key is assigned by the reconcile pass below,
                            // which every engine goes through — including one
                            // that appears before its key is discoverable.
                            None,
                        );
                        tracing::info!(
                            "Detected engine: {} at {} (model={:?})",
                            d.engine_type,
                            d.endpoint,
                            d.served_model,
                        );
                        let mut state =
                            EngineState::new(adapter, d.deployment_mode.clone());
                        state.container_id = d.container_id.clone();
                        state.model_hint = d.served_model.clone();
                        state
                    });
                    // Refresh the PID set every detection tick — engines
                    // restart and fork workers over their lifetime.
                    state.pids = d.pids.clone();

                    if adopt_container(state, d.container_id.as_deref()) {
                        tracing::info!(
                            "Engine at {} resolved to container {:?}",
                            d.endpoint,
                            d.container_id,
                        );
                    }
                    // Attach (or re-attach after a container change) the log
                    // tail that feeds per-request rows for vLLM/llama.cpp.
                    request_log::ensure(
                        &mut state.request_log,
                        &d.engine_type,
                        d.container_id.as_deref(),
                        d.log_file.as_deref(),
                    );
                }

                // Give every known engine the key it should be polled with
                // today, and rebuild an adapter whose key changed. The Settings
                // dialog can add, change or revoke a key at any time, and an
                // adapter built with the old one would otherwise keep 401-ing
                // (or keep authenticating after a revoke) until the dashboard
                // restarted. An adapter carries no counters of its own worth
                // keeping — llama.cpp's deltas and Strata's history cursor
                // rebuild from the next two polls.
                for ((_type, endpoint), state) in engine_map.iter_mut() {
                    let (api_key, api_key_source) = resolve_api_key(
                        &document_keys,
                        &api_keys,
                        endpoint,
                        discovered_keys.get(endpoint).map(String::as_str),
                        state.rejected_key.as_deref(),
                    )
                    .await;
                    // Both halves decide, not just the token: revoking a saved
                    // key that happens to equal the discovered one changes no
                    // byte of the credential, and an adapter compared on the
                    // token alone would go on claiming "saved here" for a key
                    // the operator just deleted.
                    if state.api_key == api_key && state.api_key_source == api_key_source {
                        continue;
                    }
                    // A new credential invalidates what the old one proved:
                    // `/v1/models` is cached for 10 minutes, so without this a
                    // key that was just changed — or demoted — is never
                    // re-presented to the engine, and the refusal that would
                    // name it stays invisible for the whole cache window.
                    state.invalidate_model_cache();
                    // A demotion is the one change the row cannot show on its
                    // own — it reads as a key that came from somewhere else —
                    // so it says so in the log, once per change rather than
                    // every tick.
                    if state.rejected_key.is_some() && api_key != state.rejected_key {
                        tracing::warn!(
                            "Engine at {} refused the API key it was saved with; polling with {:?} instead",
                            endpoint,
                            api_key_source
                        );
                    }
                    let (engine_type, model_hint) =
                        (state.adapter.engine_type(), state.model_hint.clone());
                    state.adapter = create_adapter(
                        engine_type,
                        endpoint.clone(),
                        client.clone(),
                        model_hint,
                        api_key.clone(),
                    );
                    state.api_key = api_key;
                    state.api_key_source = api_key_source;
                }

                // Engines absent from this pass (stopped, restarting, probe
                // blip) keep emitting snapshots through the grace period, but
                // their PIDs are stale — the OS may recycle one onto an
                // unrelated GPU process, turning the badge into a confident
                // wrong guess. Clear them: empty = unknown = no badge.
                let detected_keys: std::collections::HashSet<_> = detected
                    .iter()
                    .map(|d| (d.engine_type.clone(), d.endpoint.clone()))
                    .collect();
                clear_stale_pids(&mut engine_map, &detected_keys);
            }

            _ = poll_interval.tick() => {
                // Poll each active engine for health + metrics
                let mut snapshots = Vec::new();

                // Collect keys first to avoid borrow issues
                let keys: Vec<_> = engine_map.keys().cloned().collect();

                for key in &keys {
                    if let Some(state) = engine_map.get_mut(key) {
                        let health = state.adapter.health_check().await;
                        let success = matches!(health, EngineStatus::Running | EngineStatus::Loading);
                        state.record_probe_result(success);

                        // Use the health-check returned status for the snapshot
                        // (may be more specific, e.g. Loading vs Running)
                        let status = if success { health } else { state.status.clone() };

                        // Model identity is static for a running engine, so
                        // only re-resolve /v1/models on first success, after a
                        // restart, or on the 10-minute safety net. During a
                        // transient blip keep the last-known model visible.
                        let model = if success {
                            if state.should_fetch_model() {
                                let fetched = state.adapter.get_model_info().await;
                                state.cache_model(fetched);
                            }
                            state.cached_model.clone()
                        } else {
                            state.cached_model.clone()
                        };

                        let metrics = if success {
                            state.adapter.get_metrics().await
                        } else {
                            None
                        };
                        // Only meaningful while running (get_metrics is what saw
                        // the 501); a stopped engine has nothing to report.
                        let metrics_disabled = if success {
                            state.adapter.metrics_disabled()
                        } else {
                            false
                        };

                        // Per-request rows: adapter-native (Strata) plus
                        // anything the log tail parsed since the last tick.
                        let mut recent_requests = state.adapter.get_recent_requests().await;
                        if let Some(log) = state.request_log.as_mut() {
                            recent_requests.extend(log.poll().await);
                        }

                        // Upstream's shared constructor, then the two fork-only
                        // fields it cannot know about — kept out of the
                        // constructor so upstream's own `snapshot` and its tests
                        // stay untouched for the next sync.
                        let mut snapshot = state.snapshot(status, model, metrics);
                        snapshot.metrics_disabled = metrics_disabled;
                        snapshot.recent_requests = recent_requests;
                        snapshots.push(snapshot);
                    }
                }

                // Remove engines that have exceeded the 30-second grace period
                engine_map.retain(|_key, state| !state.should_remove());

                // Write updated snapshots to shared state
                let mut lock = shared_snapshots.write().await;
                *lock = snapshots;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal adapter so `EngineState` can be constructed in tests. Only the
    /// identity and the declared metric groups are read; the probes are never
    /// exercised — the cache logic under test is pure.
    struct StubAdapter {
        groups: BTreeSet<MetricGroup>,
    }

    #[async_trait]
    impl EngineAdapter for StubAdapter {
        fn engine_type(&self) -> EngineType {
            EngineType::Vllm
        }
        fn endpoint(&self) -> &str {
            "http://stub:8000"
        }
        fn metric_groups(&self) -> BTreeSet<MetricGroup> {
            self.groups.clone()
        }
        async fn health_check(&self) -> EngineStatus {
            EngineStatus::Running
        }
        async fn get_model_info(&self) -> ModelResolution {
            ModelResolution::default()
        }
        async fn get_metrics(&self) -> Option<EngineMetrics> {
            None
        }
    }

    fn state() -> EngineState {
        state_reporting(MetricGroup::all())
    }

    /// An engine whose adapter declares exactly `groups`.
    fn state_reporting(groups: BTreeSet<MetricGroup>) -> EngineState {
        EngineState::new(Box::new(StubAdapter { groups }), DeploymentMode::Native)
    }

    fn model(name: &str) -> ModelInfo {
        ModelInfo {
            name: name.to_string(),
            parameter_size: None,
            quantization: None,
            precision: None,
            tensor_type: None,
            model_type: None,
            pipeline_tag: None,
        }
    }

    /// A fetch that resolved cleanly from the engine's own endpoint.
    fn resolved(name: &str) -> ModelResolution {
        ModelResolution {
            model: Some(model(name)),
            metadata_error: None,
        }
    }

    /// A fetch that fell back to the command-line hint (or nothing) because
    /// `/v1/models` could not be read.
    fn errored(name: Option<&str>, error: ModelMetadataError) -> ModelResolution {
        ModelResolution {
            model: name.map(model),
            metadata_error: Some(error),
        }
    }

    /// Back-date an instant by `d`; relies on CI monotonic-clock uptime.
    fn ago(d: Duration) -> Instant {
        Instant::now()
            .checked_sub(d)
            .expect("monotonic clock has enough uptime for test")
    }

    #[test]
    fn fresh_state_fetches_model() {
        assert!(state().should_fetch_model());
    }

    #[test]
    fn cached_model_is_not_refetched_within_interval() {
        let mut s = state();
        s.cache_model(resolved("a/b"));
        assert!(!s.should_fetch_model());
    }

    #[test]
    fn cached_model_refetched_after_refresh_interval() {
        let mut s = state();
        s.cache_model(resolved("a/b"));
        s.model_fetched_at = Some(ago(MODEL_REFRESH_INTERVAL + Duration::from_secs(1)));
        assert!(s.should_fetch_model());
    }

    #[test]
    fn unresolved_model_respects_retry_cooldown() {
        let mut s = state();
        s.cache_model(ModelResolution::default());
        assert!(!s.should_fetch_model(), "within cooldown");
        s.model_attempted_at = Some(ago(MODEL_UNRESOLVED_RETRY + Duration::from_secs(1)));
        assert!(s.should_fetch_model(), "cooldown elapsed");
    }

    /// A fallback name that arrived with a metadata error is provisional: it
    /// must retry on the short unresolved cooldown, not sit on the 10-minute
    /// refresh interval — otherwise a fixed API key would leave the auth
    /// warning standing for up to ten minutes.
    #[test]
    fn errored_resolution_retries_on_unresolved_cooldown() {
        let mut s = state();
        s.cache_model(errored(Some("a/b"), ModelMetadataError::AuthRequired));
        assert_eq!(
            s.model_metadata_error,
            Some(ModelMetadataError::AuthRequired)
        );
        assert!(!s.should_fetch_model(), "within cooldown");
        s.model_attempted_at = Some(ago(MODEL_UNRESOLVED_RETRY + Duration::from_secs(1)));
        assert!(
            s.should_fetch_model(),
            "cooldown elapsed despite cached name"
        );
    }

    /// The warning clears as soon as a fetch resolves cleanly — a cached
    /// success must not keep showing a stale auth warning.
    #[test]
    fn clean_fetch_clears_metadata_error() {
        let mut s = state();
        s.cache_model(errored(Some("a/b"), ModelMetadataError::AuthRequired));
        s.cache_model(resolved("a/b"));
        assert_eq!(s.model_metadata_error, None);
        assert!(!s.should_fetch_model(), "clean result trusted again");
    }

    /// An errored fetch that produced no name (no command-line hint) keeps
    /// the last-known model visible; the fresh error explains why it may be
    /// stale.
    #[test]
    fn errored_fetch_without_name_keeps_last_known_model() {
        let mut s = state();
        s.cache_model(resolved("a/b"));
        s.cache_model(errored(None, ModelMetadataError::Unavailable));
        assert_eq!(
            s.cached_model.as_ref().map(|m| m.name.as_str()),
            Some("a/b")
        );
        assert_eq!(
            s.model_metadata_error,
            Some(ModelMetadataError::Unavailable)
        );
    }

    /// A restart invalidation drops the error along with the cached model —
    /// the re-resolved engine starts from a clean slate.
    #[test]
    fn restart_clears_metadata_error() {
        let mut s = state();
        s.cache_model(errored(Some("a/b"), ModelMetadataError::AuthRequired));
        s.record_probe_result(false);
        s.record_probe_result(false);
        s.record_probe_result(false);
        assert_eq!(s.model_metadata_error, None);
    }

    #[test]
    fn restart_invalidates_cached_model() {
        let mut s = state();
        s.cache_model(resolved("a/b"));
        assert!(!s.should_fetch_model());

        // 3 consecutive failures => Stopped => cache cleared once.
        s.record_probe_result(false);
        s.record_probe_result(false);
        s.record_probe_result(false);

        assert_eq!(s.status, EngineStatus::Stopped);
        assert!(s.cached_model.is_none());
        assert!(s.should_fetch_model());
    }

    #[test]
    fn successful_probe_keeps_model_cache() {
        let mut s = state();
        s.cache_model(resolved("a/b"));
        s.record_probe_result(true);
        assert!(s.cached_model.is_some());
        assert!(!s.should_fetch_model());
    }

    #[test]
    fn per_endpoint_key_wins_over_global() {
        let r = ApiKeyResolver::from_pairs(
            &["http://a:8000".into(), "http://b:8001".into()],
            &["key-a".into(), "key-b".into()],
            Some("global".into()),
        );
        assert_eq!(r.resolve("http://a:8000"), Some("key-a".into()));
        assert_eq!(r.resolve("http://b:8001"), Some("key-b".into()));
    }

    #[test]
    fn global_key_used_when_endpoint_unpaired() {
        let r = ApiKeyResolver::from_pairs(
            &["http://a:8000".into()],
            &["key-a".into()],
            Some("global".into()),
        );
        assert_eq!(r.resolve("http://detected:9000"), Some("global".into()));
    }

    #[test]
    fn no_key_resolves_to_none() {
        let r = ApiKeyResolver::from_pairs(&[], &[], None);
        assert_eq!(r.resolve("http://a:8000"), None);
    }

    #[test]
    fn empty_keys_are_ignored() {
        let r =
            ApiKeyResolver::from_pairs(&["http://a:8000".into()], &["".into()], Some("".into()));
        assert_eq!(r.resolve("http://a:8000"), None);
    }

    #[test]
    fn a_container_is_adopted_by_an_engine_that_had_none() {
        // The manual-override case: an engine configured with --engine-url is
        // seeded before detection has run, so it starts with no container and
        // its logs cannot be resolved until one is attached.
        let mut s = state();
        assert_eq!(s.container_id, None);
        assert_eq!(s.deployment_mode, DeploymentMode::Native);

        assert!(adopt_container(&mut s, Some("abc123")));

        assert_eq!(s.container_id.as_deref(), Some("abc123"));
        // Learning the container settles where the engine runs, too.
        assert_eq!(s.deployment_mode, DeploymentMode::Docker);
    }

    #[test]
    fn an_engine_keeps_the_container_it_already_has() {
        // Re-pointing a live log stream at another container mid-session is not
        // something a detection tick should do quietly.
        let mut s = state();
        adopt_container(&mut s, Some("first"));

        assert!(!adopt_container(&mut s, Some("second")));
        assert_eq!(s.container_id.as_deref(), Some("first"));
    }

    #[test]
    fn a_native_engine_is_left_alone_when_detection_reports_no_container() {
        let mut s = state();

        assert!(!adopt_container(&mut s, None));

        assert_eq!(s.container_id, None);
        assert_eq!(s.deployment_mode, DeploymentMode::Native);
    }

    #[test]
    fn stale_pids_cleared_for_engines_absent_from_detection() {
        let mut map: HashMap<(EngineType, String), EngineState> = HashMap::new();
        let seen_key = (EngineType::Vllm, "http://a:8000".to_string());
        let stale_key = (EngineType::Vllm, "http://b:8001".to_string());
        let mut seen = state();
        seen.pids = vec![100];
        let mut stale = state();
        stale.pids = vec![200];
        map.insert(seen_key.clone(), seen);
        map.insert(stale_key.clone(), stale);

        let detected_keys = std::collections::HashSet::from([seen_key.clone()]);
        clear_stale_pids(&mut map, &detected_keys);

        assert_eq!(map[&seen_key].pids, vec![100], "detected engine keeps PIDs");
        assert!(map[&stale_key].pids.is_empty(), "undetected engine cleared");
    }

    /// The detection tick has to ask for `cmd()` by name. `System::refresh_processes`
    /// ignores the kind handed to `new_with_specifics` and uses a hardcoded one
    /// without `with_cmd`, so a process that started after the collector built its
    /// `System` came back cmd-less forever — and the cmdline fallback scan, which
    /// is how Strata's Python front and `python -m vllm…` are found, matches on
    /// `cmd()`. This is the behaviour the tick relies on, pinned here.
    #[cfg(target_os = "linux")]
    #[test]
    fn specifics_refresh_populates_cmd_for_a_process_seen_for_the_first_time() {
        // A System built the way the collector builds one, refreshed after the
        // process to look at already exists — the collector's own PID stands in
        // for an engine started after the dashboard.
        let mut sys = sysinfo::System::new_with_specifics(sysinfo::RefreshKind::nothing());
        let pid = sysinfo::Pid::from_u32(std::process::id());

        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]),
            true,
            sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
        );

        let cmd = sys
            .process(pid)
            .expect("this test's own process")
            .cmd()
            .to_vec();
        assert!(
            !cmd.is_empty(),
            "a `_specifics` refresh that asks for with_cmd must fill cmd() for a process \
             that was not in the System when it was built"
        );
    }

    #[test]
    fn create_adapter_accepts_optional_key() {
        let client = reqwest::Client::new();
        let _with = create_adapter(
            EngineType::Vllm,
            "http://a:8000".into(),
            client.clone(),
            None,
            Some("k".into()),
        );
        let _without = create_adapter(EngineType::Vllm, "http://a:8000".into(), client, None, None);
    }

    /// The wire name of each group. Exhaustive on purpose: a new group does not
    /// compile here until it is given the name `METRIC_GROUPS` in
    /// `frontend/src/types/metrics.ts` mirrors.
    fn wire_name(group: MetricGroup) -> &'static str {
        match group {
            MetricGroup::Throughput => "Throughput",
            MetricGroup::Requests => "Requests",
            MetricGroup::LatencyMeans => "LatencyMeans",
            MetricGroup::LatencyPercentiles => "LatencyPercentiles",
            MetricGroup::QueueTime => "QueueTime",
            MetricGroup::KvCache => "KvCache",
            MetricGroup::PrefixCache => "PrefixCache",
            MetricGroup::SpeculativeDecoding => "SpeculativeDecoding",
        }
    }

    #[test]
    fn metric_groups_travel_under_the_names_the_frontend_mirrors() {
        for group in MetricGroup::ALL {
            assert_eq!(
                serde_json::to_value(group).unwrap(),
                serde_json::json!(wire_name(group)),
            );
        }
        assert_eq!(
            MetricGroup::all().len(),
            MetricGroup::ALL.len(),
            "ALL names each group exactly once",
        );
    }

    #[test]
    fn a_snapshot_carries_the_groups_its_adapter_declares() {
        let partial = BTreeSet::from([MetricGroup::LatencyMeans, MetricGroup::Throughput]);
        let snapshot = state_reporting(partial.clone()).snapshot(EngineStatus::Running, None, None);

        assert_eq!(snapshot.metric_groups, partial);
        // On the wire as a list in declaration order, whatever order the
        // adapter built its set in — the frontend reads it as a set either way.
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(
            json["metric_groups"],
            serde_json::json!(["Throughput", "LatencyMeans"])
        );
    }

    #[test]
    fn an_engine_reporting_nothing_says_so_rather_than_omitting_the_field() {
        // An absent field means "a backend older than metric groups", which the
        // frontend reads as every group; an engine with no metrics at all must
        // not be mistaken for that.
        let snapshot = state_reporting(BTreeSet::new()).snapshot(EngineStatus::Running, None, None);
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["metric_groups"], serde_json::json!([]));
    }

    fn saved_keys(pairs: &[(&str, &str)]) -> SharedEngineKeys {
        let mut map = keys::EngineKeys::new();
        for (endpoint, key) in pairs {
            map.insert((*endpoint).to_string(), (*key).to_string());
        }
        Arc::new(RwLock::new(map))
    }

    #[tokio::test]
    async fn a_key_the_engine_refused_does_not_keep_its_place() {
        // The failure this exists for: a key pasted into the Settings dialog
        // outranked the working one read from the engine's own launch, and
        // nothing in the ladder could see that the engine disagreed — so a
        // engine stayed Running-without-metrics until the operator found the
        // stale entry by hand.
        let keys = saved_keys(&[("http://e:18500", "stale-paste")]);
        let (key, source) = resolve_api_key(
            &keys,
            &ApiKeyResolver::from_pairs(&[], &[], None),
            "http://e:18500",
            Some("from-config"),
            Some("stale-paste"),
        )
        .await;
        assert_eq!(key.as_deref(), Some("from-config"));
        assert_eq!(source, Some(ApiKeySource::Discovered));
    }

    #[tokio::test]
    async fn an_operator_flag_still_outranks_discovery_when_only_the_saved_key_failed() {
        let keys = saved_keys(&[("http://e:18500", "stale-paste")]);
        let operator = ApiKeyResolver::from_pairs(
            &["http://e:18500".to_string()],
            &["from-flag".to_string()],
            None,
        );
        let (key, source) = resolve_api_key(
            &keys,
            &operator,
            "http://e:18500",
            Some("from-config"),
            Some("stale-paste"),
        )
        .await;
        assert_eq!(key.as_deref(), Some("from-flag"));
        assert_eq!(source, Some(ApiKeySource::Operator));
    }

    #[tokio::test]
    async fn a_refused_key_is_still_the_key_when_it_is_the_only_one() {
        // Demoting to nothing would poll unauthenticated and label the row as
        // having no key at all, which is the more misleading of the two answers.
        let keys = saved_keys(&[("http://e:18500", "stale-paste")]);
        let (key, source) = resolve_api_key(
            &keys,
            &ApiKeyResolver::from_pairs(&[], &[], None),
            "http://e:18500",
            None,
            Some("stale-paste"),
        )
        .await;
        assert_eq!(key.as_deref(), Some("stale-paste"));
        assert_eq!(source, Some(ApiKeySource::Document));
    }

    #[tokio::test]
    async fn priority_is_untouched_until_the_engine_objects() {
        let keys = saved_keys(&[("http://e:18500", "saved")]);
        let (key, source) = resolve_api_key(
            &keys,
            &ApiKeyResolver::from_pairs(&[], &[], None),
            "http://e:18500",
            Some("discovered"),
            None,
        )
        .await;
        assert_eq!(key.as_deref(), Some("saved"));
        assert_eq!(source, Some(ApiKeySource::Document));
    }

    #[test]
    fn a_refused_model_fetch_remembers_which_token_was_refused() {
        let mut state = EngineState::new(
            Box::new(StubAdapter {
                groups: BTreeSet::new(),
            }),
            DeploymentMode::Native,
        );
        state.api_key = Some("stale-paste".into());
        state.cache_model(errored(None, ModelMetadataError::AuthRequired));
        assert_eq!(state.rejected_key.as_deref(), Some("stale-paste"));

        // A metadata failure that is not about the key names no one.
        let mut state = EngineState::new(
            Box::new(StubAdapter {
                groups: BTreeSet::new(),
            }),
            DeploymentMode::Native,
        );
        state.api_key = Some("k".into());
        state.cache_model(errored(None, ModelMetadataError::Unavailable));
        assert_eq!(state.rejected_key, None);
    }
}
