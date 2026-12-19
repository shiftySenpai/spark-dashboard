//! Strata inference engine adapter.
//!
//! Strata's front (`serve/server.py`) exposes a purpose-built JSON `/metrics`
//! — lifetime totals, live per-job rates, and speculative-decode counters —
//! alongside llama.cpp-style `/health` and an OpenAI-style `/v1/models`. The
//! adapter is nearly all mapping. The one derivation is the decode rate from
//! the generation-token counter (see `get_metrics`): Strata's own live rates
//! exist only while a request is generating, so prefill and idle would read as
//! no throughput at all rather than as zero.
//!
//! Two engine-side facts carried in the mapping:
//! * `totals` settle at request completion (the front settles a request's
//!   history and totals on the fifo), so the in-flight task's
//!   `live.generated` / `live.prompt_read` are added to the lifetime totals —
//!   the same live-token treatment the llama.cpp adapter gives via `/slots`
//!   deltas. `live.state` is read before the addition: an idle `live` block
//!   carries the last job's values, which are already inside `totals`.
//! * `live.state` is one engine-wide state string ("idle", "reading",
//!   "generating", …), so `active_requests` is 0/1 — Strata generates one
//!   job at a time and reports the backlog in `live.queued`.
//!
//! rustingstrata — Strata's Rust server — is the same engine on a different
//! metrics wire: its `/metrics` is Prometheus text and its JSON lives at
//! `/api/stats`, with the same totals, live job, and history FIFO under its
//! own field names. `poll_reply` tells the two apart once — the first
//! `/metrics` that answers but does not parse is rustingstrata — and polls
//! the right door from then on. Two figures have no HTTP source on that
//! wire: the lifetime `prompt_ms`/`decode_ms` sums (so the lifetime TPOT,
//! TTFT and E2E means read blank — the per-request rows carry their own
//! measurements) and the draft counters.

use super::common::CounterRate;
use super::{
    EngineAdapter, EngineMetrics, EngineStatus, EngineType, MetricGroup, ModelInfo,
    ModelMetadataError, ModelResolution, RecentRequest,
};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct StrataAdapter {
    client: reqwest::Client,
    endpoint: String,
    /// Optional bearer token. Strata's front serves with an API key by default
    /// now (`--api-key` / `STRATA_API_KEY` / `"api_key"` in its config), and
    /// when it does **every** API path — `/metrics` included — answers 401
    /// while `/health` stays open. Without the token the engine therefore reads
    /// as Running with no metrics at all. Applied harmlessly when unset.
    api_key: Option<String>,
    /// Model identity recovered from the launch command line. Strata's
    /// `/v1/models` answers openly unless it is key-gated, so this is
    /// primarily a fallback.
    served_model: Option<String>,
    /// Finished requests seen by the last `/metrics` poll but not yet handed
    /// to the poll loop. Strata re-reports its last 12 requests every poll,
    /// so `last_time` marks what was already emitted; a newest `time` below
    /// it means the engine restarted and its history is new again.
    pending: Mutex<StrataPending>,
    /// Decode tokens/s and its running mean, from the generated-token counter's
    /// delta between polls — what fills the live and average rates when Strata's
    /// own per-job rates are `null` (see `get_metrics`).
    gen_rate: Mutex<CounterRate>,
    /// Whether this endpoint is rustingstrata: its `/metrics` answers
    /// Prometheus text, so its JSON is polled at `/api/stats` instead.
    /// Set once, by `poll_reply`, when a `/metrics` that answered failed to
    /// parse and `/api/stats` did.
    stats_wire: AtomicBool,
}

#[derive(Default)]
struct StrataPending {
    last_time: f64,
    rows: Vec<RecentRequest>,
}

impl StrataAdapter {
    pub fn new(
        client: reqwest::Client,
        endpoint: String,
        served_model: Option<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            client,
            endpoint,
            api_key,
            served_model,
            pending: Mutex::new(StrataPending::default()),
            gen_rate: Mutex::default(),
            stats_wire: AtomicBool::new(false),
        }
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => rb.bearer_auth(key),
            None => rb,
        }
    }

    /// Poll whichever metrics wire this server speaks: the front's JSON
    /// `/metrics`, or — once a `/metrics` that answered failed to parse
    /// proves it rustingstrata — `/api/stats`. One discovery per engine, not
    /// one per poll; a front that serves no `/api/stats` (404) keeps
    /// failing loudly on the JSON wire instead of switching.
    async fn poll_reply(&self) -> Option<StrataMetricsReply> {
        if self.stats_wire.load(Ordering::Relaxed) {
            return self.poll_stats().await;
        }
        let resp = self
            .auth(self.client.get(format!("{}/metrics", self.endpoint)))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        match resp.json::<StrataMetricsReply>().await {
            Ok(reply) => Some(reply),
            Err(_) => {
                let reply = self.poll_stats().await?;
                self.stats_wire.store(true, Ordering::Relaxed);
                Some(reply)
            }
        }
    }

    async fn poll_stats(&self) -> Option<StrataMetricsReply> {
        let resp = self
            .auth(self.client.get(format!("{}/api/stats", self.endpoint)))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let stats: RustingStats = resp.json().await.ok()?;
        Some(stats.into())
    }
}

// ---------------------------------------------------------------------------
// /metrics reply shape (trimmed to the fields the dashboard reads)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct StrataMetricsReply {
    totals: StrataTotals,
    live: StrataLive,
    /// The engine's history FIFO: the last 12 finished requests (all kept
    /// ones with `?requests=all`). This is what the engine's own "Recent
    /// requests" panel reads.
    #[serde(default)]
    requests: Vec<StrataRequestRecord>,
}

/// One finished request from Strata's history FIFO. `time` is the request's
/// start (epoch seconds); the rest are the engine's own per-request
/// measurements from the DONE line.
#[derive(Deserialize)]
struct StrataRequestRecord {
    time: f64,
    #[serde(default)]
    duration_s: f64,
    #[serde(default)]
    finish: String,
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    prompt_ms: Option<f64>,
    #[serde(default)]
    decode_tok_s: Option<f64>,
    #[serde(default)]
    hit_rate: Option<f64>,
}

/// Map history records onto `RecentRequest`s, keeping only those newer than
/// `last_time` (see `StrataAdapter::pending`). Returns the new rows and the
/// newest time to remember.
fn map_requests(records: &[StrataRequestRecord], last_time: f64) -> (Vec<RecentRequest>, f64) {
    let newest = records.iter().map(|r| r.time).fold(0.0_f64, f64::max);
    // Engine restarted: its clock's newest request is older than what we
    // already emitted, so the whole (short) history is new again.
    let since = if newest < last_time { 0.0 } else { last_time };
    let rows = records
        .iter()
        .filter(|r| r.time > since)
        .map(|r| RecentRequest {
            start_ms: (r.time * 1000.0) as u64,
            end_ms: ((r.time + r.duration_s) * 1000.0) as u64,
            tokens_per_sec: r.decode_tok_s,
            ttft_ms: r.prompt_ms,
            prompt_tokens: Some(r.prompt_tokens),
            output_tokens: Some(r.output_tokens),
            finish: (!r.finish.is_empty()).then(|| r.finish.clone()),
            prefix_cache_hit_rate: r.hit_rate,
            source: "engine".to_string(),
        })
        .collect();
    (rows, newest.max(last_time))
}

/// Lifetime totals, settled per request at completion.
#[derive(Deserialize)]
struct StrataTotals {
    requests: u64,
    prompt_tokens: u64,
    /// Prompt tokens served from the prefix/prompt cache.
    reused: u64,
    output_tokens: u64,
    prompt_ms: f64,
    decode_ms: f64,
    drafts_offered: u64,
    drafts_accepted: u64,
}

/// The in-flight job (or the last one, while idle).
///
/// Every per-job field is `null` while the engine is idle — the key is present
/// with a null value, which `#[serde(default)]` does not absorb (defaults cover
/// absent keys only). So each one is an `Option`: getting this wrong drops the
/// whole reply and Strata shows up as a Running engine with no metrics at all.
#[derive(Deserialize)]
struct StrataLive {
    state: String,
    #[serde(default)]
    queued: u64,
    #[serde(default)]
    generated: Option<i64>,
    #[serde(default)]
    prompt_read: Option<i64>,
    #[serde(default)]
    tok_s: Option<f64>,
    #[serde(default)]
    tok_s_mean: Option<f64>,
    #[serde(default)]
    prefill_tok_s_mean: Option<f64>,
}

// ---------------------------------------------------------------------------
// rustingstrata's `/api/stats` reply — the same figures, its own field names
// ---------------------------------------------------------------------------

/// The subset of rustingstrata's `/api/stats` that maps onto
/// [`StrataMetricsReply`]; anything else in the reply (`system`, `vram`,
/// chat-page plumbing) is ignored like the front's extras are.
#[derive(Deserialize)]
struct RustingStats {
    #[serde(default)]
    requests: u64,
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    /// Prompt tokens served from the prefix cache, as `totals.reused` is on
    /// the front's wire.
    #[serde(default)]
    cached_tokens: u64,
    #[serde(default)]
    state: String,
    #[serde(default)]
    live_tokens: i64,
    #[serde(default)]
    live_prompt_read: i64,
    #[serde(default)]
    decode_tok_s: Option<f64>,
    #[serde(default)]
    prefill_tok_s: Option<f64>,
    #[serde(default)]
    live_prefill_tok_s: Option<f64>,
    #[serde(default)]
    recent: Vec<RustingRequestRecord>,
}

/// One finished request from rustingstrata's history — the same FIFO the
/// front's `requests` array carries, with the measurements per row instead
/// of derived ones.
#[derive(Deserialize)]
struct RustingRequestRecord {
    /// Request start, epoch seconds (the front's `time`).
    at: f64,
    #[serde(default)]
    prefill_ms: f64,
    #[serde(default)]
    decode_ms: f64,
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    cached_tokens: u64,
    #[serde(default)]
    finish: String,
}

impl From<RustingRequestRecord> for StrataRequestRecord {
    fn from(r: RustingRequestRecord) -> Self {
        Self {
            time: r.at,
            duration_s: (r.prefill_ms + r.decode_ms) / 1000.0,
            finish: r.finish,
            prompt_tokens: r.prompt_tokens,
            output_tokens: r.completion_tokens,
            prompt_ms: (r.prefill_ms > 0.0).then_some(r.prefill_ms),
            decode_tok_s: (r.decode_ms > 0.0 && r.completion_tokens > 0)
                .then(|| r.completion_tokens as f64 * 1000.0 / r.decode_ms),
            hit_rate: (r.prompt_tokens > 0)
                .then(|| r.cached_tokens as f64 * 100.0 / r.prompt_tokens as f64),
        }
    }
}

impl From<RustingStats> for StrataMetricsReply {
    fn from(s: RustingStats) -> Self {
        Self {
            totals: StrataTotals {
                requests: s.requests,
                prompt_tokens: s.prompt_tokens,
                reused: s.cached_tokens,
                output_tokens: s.completion_tokens,
                // No lifetime ms sums or draft counters over HTTP — the
                // means they feed read blank, and the recent rows carry
                // their own measurements. (Draft counters arrive once
                // rustingstrata names them; there is no field to read yet.)
                prompt_ms: 0.0,
                decode_ms: 0.0,
                drafts_offered: 0,
                drafts_accepted: 0,
            },
            live: StrataLive {
                state: if s.state.is_empty() {
                    "idle".to_string()
                } else {
                    s.state
                },
                // `/api/stats` names no backlog (`/health` does, and the
                // health check reads it); the depth stays zero. 0.0 rates
                // while idle are the same claim as the front's nulls.
                queued: 0,
                generated: Some(s.live_tokens),
                prompt_read: Some(s.live_prompt_read),
                tok_s: s.decode_tok_s.filter(|v| *v > 0.0),
                tok_s_mean: None,
                prefill_tok_s_mean: s.prefill_tok_s.or(s.live_prefill_tok_s),
            },
            requests: s
                .recent
                .into_iter()
                .map(StrataRequestRecord::from)
                .collect(),
        }
    }
}

/// Fall back to the counter-derived decode rates where Strata's own live rates
/// are absent, so the panel reads 0.0 tok/s through a prefill instead of a
/// dash, and its average holds the last value that measured throughput while
/// nothing decodes. A negative delta means the engine dropped in-flight tokens
/// it had already counted (a cancelled request), so it is not shown.
fn fill_decode_rates(metrics: &mut EngineMetrics, rate: Option<f64>, mean: Option<f64>) {
    if metrics.tokens_per_sec.is_none() {
        metrics.tokens_per_sec = rate.filter(|rate| *rate >= 0.0);
    }
    if metrics.avg_tokens_per_sec.is_none() {
        metrics.avg_tokens_per_sec = mean;
    }
}

/// Map the JSON reply onto the shared `EngineMetrics` shape. Fields Strata
/// has no source for (KV usage, histograms, queue time, preemptions, batch
/// size) stay `None` so the UI hides them.
fn map_metrics(reply: StrataMetricsReply) -> EngineMetrics {
    let t = &reply.totals;
    let l = &reply.live;
    let busy = l.state != "idle";

    // In-flight progress on top of the completion-settled totals; ignored
    // while idle, where `live` repeats the last job already counted.
    let inflight_generated = if busy {
        l.generated.unwrap_or(0).max(0)
    } else {
        0
    };
    let inflight_prompt = if busy {
        l.prompt_read.unwrap_or(0).max(0)
    } else {
        0
    };

    let per_request_tps =
        (t.decode_ms > 0.0).then(|| t.output_tokens as f64 / (t.decode_ms / 1000.0));
    let per_request_prompt_tps =
        (t.prompt_ms > 0.0).then(|| t.prompt_tokens as f64 / (t.prompt_ms / 1000.0));
    // A zero ms sum means the wire carries no lifetime measurement at all
    // (rustingstrata's `/api/stats`), not a confident zero duration — the
    // means read blank. A front that has settled a request has nonzero sums.
    let tpot_ms =
        (t.output_tokens > 0 && t.decode_ms > 0.0).then(|| t.decode_ms / t.output_tokens as f64);
    let ttft_ms = (t.requests > 0 && t.prompt_ms > 0.0).then(|| t.prompt_ms / t.requests as f64);
    let e2e_latency_ms = (t.requests > 0 && t.prompt_ms + t.decode_ms > 0.0)
        .then(|| (t.prompt_ms + t.decode_ms) / t.requests as f64);
    let prefix_cache_hit_rate =
        (t.prompt_tokens > 0).then(|| (t.reused as f64 / t.prompt_tokens as f64) * 100.0);
    let spec_decode_acceptance_rate = (t.drafts_offered > 0)
        .then(|| (t.drafts_accepted as f64 / t.drafts_offered as f64) * 100.0);

    EngineMetrics {
        // Live rates come straight from the engine's own per-job measurement;
        // `tok_s` is null while prefilling, which reads as a dash — honest,
        // since no decode tokens have landed yet.
        tokens_per_sec: l.tok_s,
        avg_tokens_per_sec: l.tok_s_mean,
        per_request_tps,
        ttft_ms,
        active_requests: Some(u64::from(busy)),
        queued_requests: Some(l.queued),
        kv_cache_percent: None,
        kv_cache_is_estimated: false,
        total_requests: Some(t.requests),
        e2e_latency_ms,
        // Strata reports only the mean prefill rate, not an instantaneous
        // one, so both the live and average prompt-rate fields carry it.
        prompt_tokens_per_sec: l.prefill_tok_s_mean.filter(|v| *v > 0.0),
        avg_prompt_tokens_per_sec: l.prefill_tok_s_mean.filter(|v| *v > 0.0),
        per_request_prompt_tps,
        swapped_requests: None,
        prefix_cache_hit_rate,
        queue_time_ms: None,
        inter_token_latency_ms: tpot_ms,
        preemptions_total: None,
        total_prompt_tokens: Some((t.prompt_tokens as i64 + inflight_prompt).max(0) as u64),
        total_generation_tokens: Some((t.output_tokens as i64 + inflight_generated).max(0) as u64),
        prefix_cache_queries_total: Some(t.prompt_tokens),
        avg_batch_size: None,
        // No histograms engine-side yet — distribution fields stay hidden.
        ttft_percentiles: None,
        itl_percentiles: None,
        e2e_percentiles: None,
        ttft_goodput_pct: None,
        itl_goodput_pct: None,
        e2e_goodput_pct: None,
        ttft_buckets: None,
        itl_buckets: None,
        e2e_buckets: None,
        tpot_ms,
        tpot_percentiles: None,
        tpot_goodput_pct: None,
        tpot_buckets: None,
        spec_decode_draft_tokens_total: Some(t.drafts_offered),
        spec_decode_accepted_tokens_total: Some(t.drafts_accepted),
        // Strata counts offered/accepted draft tokens, not draft attempts —
        // acceptance length has no denominator.
        spec_decode_drafts_total: None,
        spec_decode_acceptance_rate,
        spec_decode_acceptance_rate_live: None,
        spec_decode_mean_acceptance_length: None,
        warming_up: t.requests < 1,
    }
}

#[async_trait]
impl EngineAdapter for StrataAdapter {
    fn engine_type(&self) -> EngineType {
        EngineType::Strata
    }

    /// What the front does not fill, stated in the contract's own vocabulary
    /// (ADR-0004) instead of the fork's frontend capability table: no KV-usage
    /// gauge, no queue *wait* (it exposes a depth), and no latency histograms —
    /// which is what upstream's percentile groups carry, goodput included.
    ///
    /// `BatchSize` and `Preemptions` are not in the old capability table at
    /// all; upstream added them later. The front fills neither field, so
    /// claiming the group would leave a tile reading "warming up" forever,
    /// which is the exact failure ADR-0004 exists to prevent.
    ///
    /// `TpotMean` is claimed: the front does fill it — `decode_ms / output_tokens`
    /// from the lifetime totals, the same number `inter_token_latency_ms` carries
    /// — and its group is also what carries `per_request_tps`, the per-request
    /// decode throughput. Leaving it out dashed that tile mid-decode.
    fn metric_groups(&self) -> BTreeSet<MetricGroup> {
        let mut groups = MetricGroup::all();
        for group in [
            MetricGroup::KvCache,
            MetricGroup::QueueTime,
            MetricGroup::BatchSize,
            MetricGroup::Preemptions,
            MetricGroup::E2eMean,
            MetricGroup::TtftPercentiles,
            MetricGroup::E2ePercentiles,
            MetricGroup::ItlPercentiles,
            MetricGroup::TpotPercentiles,
        ] {
            groups.remove(&group);
        }
        groups
    }

    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    async fn health_check(&self) -> EngineStatus {
        match self
            .auth(self.client.get(format!("{}/health", self.endpoint)))
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => EngineStatus::Running,
            Ok(r) => EngineStatus::Error(format!("HTTP {}", r.status())),
            Err(e) => EngineStatus::Error(e.to_string()),
        }
    }

    async fn get_model_info(&self) -> ModelResolution {
        // OpenAI-shaped `{"data":[{"id":…}]}`, like vLLM's. Strata serves it
        // open (no auth gate in the front), so a non-success is a genuine
        // unavailability; the command-line hint is only a fallback.
        let reply = match self
            .auth(self.client.get(format!("{}/v1/models", self.endpoint)))
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<OpenAIModelsReply>().await {
                    Ok(m) => m.data.first().map(|m| m.id.clone()),
                    Err(_) => None,
                }
            }
            Ok(resp) => {
                tracing::debug!(
                    endpoint = %self.endpoint,
                    status = %resp.status(),
                    "/v1/models returned non-success",
                );
                return ModelResolution {
                    model: self.served_model.as_deref().map(display_model),
                    // 401/403 is the key-gated front: actionable (configure the
                    // engine's API key), so it is not reported as generic
                    // unavailability. Same rule as the vLLM adapter.
                    metadata_error: Some(match resp.status().as_u16() {
                        401 | 403 => ModelMetadataError::AuthRequired,
                        _ => ModelMetadataError::Unavailable,
                    }),
                };
            }
            Err(e) => {
                tracing::debug!(endpoint = %self.endpoint, error = %e, "/v1/models request failed");
                return ModelResolution {
                    model: self.served_model.as_deref().map(display_model),
                    metadata_error: Some(ModelMetadataError::Unavailable),
                };
            }
        };

        match reply.or_else(|| self.served_model.clone()) {
            Some(name) => ModelResolution {
                model: Some(display_model(&name)),
                metadata_error: None,
            },
            None => ModelResolution {
                model: None,
                metadata_error: Some(ModelMetadataError::Unavailable),
            },
        }
    }

    async fn get_metrics(&self) -> Option<EngineMetrics> {
        let reply = self.poll_reply().await?;
        // Cache the per-request history for `get_recent_requests`; the FIFO
        // arrives with the same poll, no extra request needed.
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (rows, newest) = map_requests(&reply.requests, pending.last_time);
            pending.rows = rows;
            pending.last_time = newest;
        }

        let mut metrics = map_metrics(reply);
        // The counter is the same figure the Tokens panel wears — settled totals
        // plus the in-flight job — so it moves token by token and its delta is a
        // real rate. Without this the Decode Throughput panel is dashed for the
        // whole of a long prefill: a 30K-token prompt reads for tens of seconds
        // but generates for a couple, and both states report `tok_s: null`.
        let (rate, mean) = self
            .gen_rate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .observe(
                metrics.total_generation_tokens.map(|v| v as f64),
                Instant::now(),
            );
        fill_decode_rates(&mut metrics, rate, mean);
        Some(metrics)
    }

    async fn get_recent_requests(&self) -> Vec<RecentRequest> {
        std::mem::take(
            &mut self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .rows,
        )
    }
}

/// `/v1/models` reply shape (OpenAI list, same as vLLM's).
#[derive(Deserialize)]
struct OpenAIModelsReply {
    #[serde(default)]
    data: Vec<OpenAIModel>,
}

#[derive(Deserialize)]
struct OpenAIModel {
    id: String,
}

/// Reduce a model id to a display `ModelInfo`. Strata's id is already a short
/// name (`qwen3.8-flash-next-iq3_s`); a command-line hint may be a path, so
/// the basename rule from the llama.cpp adapter applies too. Params/quant
/// enrichment is N/A — no HF repo for a local pack.
fn display_model(name: &str) -> ModelInfo {
    let display = name
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
        .to_string();
    ModelInfo {
        name: display,
        parameter_size: None,
        quantization: None,
        precision: None,
        tensor_type: None,
        model_type: None,
        pipeline_tag: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `/metrics` reply in the shape captured from the live front
    /// (mid-prefill: `state=reading`, `tok_s=null`).
    fn reply(json: &str) -> StrataMetricsReply {
        serde_json::from_str(json).expect("parse")
    }

    const BASE: &str = r#"{
        "totals": {"since": 1791290241.78, "requests": 366, "prompt_tokens": 40581991,
                   "reused": 31125942, "output_tokens": 219360, "prompt_ms": 1600630.0,
                   "decode_ms": 1266767.0, "drafts_offered": 188641, "drafts_accepted": 135115},
        "live": {"state": "generating", "queued": 1, "generated": 42, "prompt_read": null,
                 "tok_s": 160.7, "tok_s_mean": 158.2, "prefill_tok_s_mean": 0.0}
    }"#;

    #[test]
    fn maps_totals_rates_and_spec() {
        let m = map_metrics(reply(BASE));
        assert!(!m.warming_up);
        assert_eq!(m.total_requests, Some(366));
        // 219360 settled + 42 in-flight generated tokens.
        assert_eq!(m.total_generation_tokens, Some(219402));
        assert_eq!(m.total_prompt_tokens, Some(40581991));
        assert_eq!(m.active_requests, Some(1));
        assert_eq!(m.queued_requests, Some(1));
        assert_eq!(m.tokens_per_sec, Some(160.7));
        assert_eq!(m.avg_tokens_per_sec, Some(158.2));
        // prefill_tok_s_mean = 0 → blanked, not a confident zero.
        assert_eq!(m.prompt_tokens_per_sec, None);
        let close = |a: Option<f64>, b: f64| a.is_some_and(|v| (v - b).abs() < 0.01);
        assert!(close(m.tpot_ms, 1266767.0 / 219360.0));
        assert!(close(m.inter_token_latency_ms, 1266767.0 / 219360.0));
        assert!(close(m.ttft_ms, 1600630.0 / 366.0));
        assert!(close(m.e2e_latency_ms, (1600630.0 + 1266767.0) / 366.0));
        assert!(close(m.per_request_tps, 219360.0 / (1266767.0 / 1000.0)));
        assert!(close(
            m.prefix_cache_hit_rate,
            31125942.0 / 40581991.0 * 100.0
        ));
        assert!(close(
            m.spec_decode_acceptance_rate,
            135115.0 / 188641.0 * 100.0
        ));
        assert_eq!(m.spec_decode_draft_tokens_total, Some(188641));
        assert_eq!(m.spec_decode_accepted_tokens_total, Some(135115));
        assert_eq!(m.spec_decode_drafts_total, None);
        // No histogram/KV/queue sources — hidden, not zeroed.
        assert_eq!(m.kv_cache_percent, None);
        assert!(m.ttft_percentiles.is_none());
        assert_eq!(m.queue_time_ms, None);
        assert_eq!(m.preemptions_total, None);
    }

    #[test]
    fn idle_live_block_does_not_double_count_totals() {
        // Idle `live` carries the last job's values — already inside `totals`.
        let m = map_metrics(reply(
            r#"{"totals": {"requests": 2, "prompt_tokens": 100, "reused": 0,
                           "output_tokens": 50, "prompt_ms": 10.0, "decode_ms": 20.0,
                           "drafts_offered": 0, "drafts_accepted": 0},
                 "live": {"state": "idle", "queued": 0, "generated": 50,
                          "prompt_read": 100, "tok_s": null, "tok_s_mean": null,
                          "prefill_tok_s_mean": null}}"#,
        ));
        assert_eq!(m.total_generation_tokens, Some(50));
        assert_eq!(m.total_prompt_tokens, Some(100));
        assert_eq!(m.active_requests, Some(0));
    }

    /// The shape a running Strata actually answers with while idle: every
    /// per-job key is **present with a null value**, which `#[serde(default)]`
    /// does not absorb — a non-`Option` field here drops the whole reply, and
    /// the engine then shows up as Running with no metrics whatsoever. This is
    /// the regression the trimmed fixtures used to hide.
    #[test]
    fn idle_reply_reports_null_per_job_fields() {
        let m = map_metrics(reply(
            r#"{"totals": {"since": 1791572955.54, "requests": 33, "prompt_tokens": 3573686,
                           "reused": 3049823, "output_tokens": 14915, "prompt_ms": 109100.5,
                           "decode_ms": 73921.4, "drafts_offered": 12352, "drafts_accepted": 8876},
                 "live": {"state": "idle", "queued": 0, "phase": null,
                          "prompt_tokens": null, "prompt_read": null, "prompt_total": null,
                          "generated": null, "max_tokens": null, "elapsed_s": null,
                          "tok_s": null, "tok_s_mean": null, "prefill_tok_s_mean": null,
                          "tok_s_window_s": null, "parallel": 4, "running": 0},
                 "requests": [{"projection": null, "time": 1791575812.66, "duration_s": 1.8,
                               "finish": "stop", "prompt_tokens": 82493, "reused": 80985,
                               "output_tokens": 302, "prompt_ms": 599.3, "decode_ms": 1181.5,
                               "decode_tok_s": 255.6, "hit_rate": null, "pcie_share": null}]}"#,
        ));

        assert_eq!(m.total_requests, Some(33));
        // Nothing in flight, so the totals pass through untouched.
        assert_eq!(m.total_generation_tokens, Some(14915));
        assert_eq!(m.total_prompt_tokens, Some(3573686));
        assert_eq!(m.active_requests, Some(0));
        assert_eq!(m.queued_requests, Some(0));
        assert_eq!(m.tokens_per_sec, None);
        assert_eq!(m.avg_tokens_per_sec, None);
        assert!(!m.warming_up);
    }

    #[test]
    fn prefill_progress_adds_prompt_tokens_live() {
        let m = map_metrics(reply(
            r#"{"totals": {"requests": 1, "prompt_tokens": 100, "reused": 0,
                           "output_tokens": 10, "prompt_ms": 10.0, "decode_ms": 5.0,
                           "drafts_offered": 0, "drafts_accepted": 0},
                 "live": {"state": "reading", "queued": 0, "generated": 0,
                          "prompt_read": 4000, "tok_s": null, "tok_s_mean": null,
                          "prefill_tok_s_mean": 2100.0}}"#,
        ));
        assert_eq!(m.total_prompt_tokens, Some(4100));
        assert_eq!(m.total_generation_tokens, Some(10));
        assert_eq!(m.tokens_per_sec, None);
        assert_eq!(m.prompt_tokens_per_sec, Some(2100.0));
    }

    #[test]
    fn no_requests_yet_is_warming() {
        let m = map_metrics(reply(
            r#"{"totals": {"requests": 0, "prompt_tokens": 0, "reused": 0,
                           "output_tokens": 0, "prompt_ms": 0.0, "decode_ms": 0.0,
                           "drafts_offered": 0, "drafts_accepted": 0},
                 "live": {"state": "idle", "queued": 0, "generated": 0,
                          "prompt_read": null, "tok_s": null, "tok_s_mean": null,
                          "prefill_tok_s_mean": null}}"#,
        ));
        assert!(m.warming_up);
        assert_eq!(m.ttft_ms, None);
        assert_eq!(m.per_request_tps, None);
        assert_eq!(m.total_requests, Some(0));
    }

    /// End-to-end through the HTTP surface, against the gate a key-configured
    /// Strata front actually runs: `/health` open, `/metrics` and `/v1/models`
    /// 401 without the bearer token. This is the regression the mapping tests
    /// cannot see — a Strata front that answers 401 to everything but
    /// `/health` used to show up as a Running engine with no metrics at all.
    #[tokio::test]
    async fn key_gated_front_needs_the_bearer_token() {
        use axum::routing::get;
        use axum::{http::HeaderMap, http::StatusCode, Router};

        const KEY: &str = "test-key";
        fn authorized(h: &HeaderMap) -> bool {
            h.get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == format!("Bearer {KEY}"))
        }
        async fn metrics(headers: HeaderMap) -> Result<String, StatusCode> {
            if !authorized(&headers) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(BASE.to_string())
        }
        async fn models(headers: HeaderMap) -> Result<&'static str, StatusCode> {
            if !authorized(&headers) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(r#"{"data":[{"id":"qwen3.8-flash-next-nvfp4-nvfp4"}]}"#)
        }
        async fn health() -> &'static str {
            r#"{"status":"ok","api_key":true}"#
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .route("/health", get(health))
                    .route("/metrics", get(metrics))
                    .route("/v1/models", get(models)),
            )
            .await
            .unwrap();
        });
        let endpoint = format!("http://{addr}");

        let gated = StrataAdapter::new(
            reqwest::Client::new(),
            endpoint.clone(),
            None,
            Some(KEY.to_string()),
        );
        assert!(matches!(gated.health_check().await, EngineStatus::Running));
        assert_eq!(
            gated.get_metrics().await.map(|m| m.total_requests),
            Some(Some(366))
        );
        let model = gated.get_model_info().await;
        assert_eq!(
            model.model.as_ref().map(|m| m.name.as_str()),
            Some("qwen3.8-flash-next-nvfp4-nvfp4")
        );
        assert_eq!(model.metadata_error, None);

        // Without the key: still "Running" (health is open — this is exactly
        // the misleading state an operator sees), but no metrics, and the model
        // gap is reported as the actionable auth error.
        let blind = StrataAdapter::new(reqwest::Client::new(), endpoint, None, None);
        assert!(matches!(blind.health_check().await, EngineStatus::Running));
        assert_eq!(blind.get_metrics().await.map(|m| m.total_requests), None);
        assert_eq!(
            blind.get_model_info().await.metadata_error,
            Some(ModelMetadataError::AuthRequired)
        );
    }

    /// rustingstrata's `/api/stats`, captured from a live server after one
    /// 11-prompt/5-token request (the `system` block rides along to prove
    /// unknown fields are ignored like the front's extras).
    const RUSTING_ONE_REQUEST: &str = r#"{
        "busy": 0, "cached_tokens": 0, "completion_tokens": 5, "ctx": 4096,
        "draft_kind": null, "drafts": null, "experts": null,
        "live_prefill_tok_s": 0.0, "live_prompt": 0, "live_prompt_read": 0,
        "live_tokens": 0, "loading": false, "model": "Qwen3.5-4B-Q8_0",
        "prompt_tokens": 11, "ram_cap": 64403992576,
        "recent": [{"at": 1797628685, "cached_tokens": 0, "completion_tokens": 5,
                    "decode_ms": 2406.301845, "finish": "length",
                    "model": "Qwen3.5-4B-Q8_0", "prefill_ms": 3120.57604,
                    "prompt_tokens": 11, "system_tokens": 0}],
        "requests": 1, "slots": 1, "state": "idle",
        "system": {"cpu": "AMD Ryzen 7 9700X", "cpu_pct": 5.7, "threads": 16},
        "unloaded": false, "uptime_s": 7, "vram": null
    }"#;

    /// The stats wire maps through the front's own tables: totals and the
    /// recent row survive; the figures with no HTTP source (lifetime means,
    /// drafts) stay blank instead of lying.
    #[test]
    fn rusting_stats_reply_maps_like_the_fronts() {
        let stats: RustingStats = serde_json::from_str(RUSTING_ONE_REQUEST).unwrap();
        let reply: StrataMetricsReply = stats.into();

        let (rows, newest) = map_requests(&reply.requests, 0.0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].start_ms, 1797628685000);
        assert_eq!(rows[0].prompt_tokens, Some(11));
        assert_eq!(rows[0].output_tokens, Some(5));
        assert_eq!(rows[0].ttft_ms, Some(3120.57604));
        assert_eq!(rows[0].finish.as_deref(), Some("length"));
        let close = |a: Option<f64>, b: f64| a.is_some_and(|v| (v - b).abs() < 0.01);
        assert!(close(rows[0].tokens_per_sec, 5.0 * 1000.0 / 2406.301845));
        assert!(newest > 0.0);

        let m = map_metrics(reply);
        assert_eq!(m.total_requests, Some(1));
        assert_eq!(m.total_prompt_tokens, Some(11));
        assert_eq!(m.total_generation_tokens, Some(5));
        assert!(!m.warming_up);
        // Idle: no decode rate claimed, and no lifetime ms source to derive
        // the means from.
        assert_eq!(m.tokens_per_sec, None);
        assert_eq!(m.ttft_ms, None);
        assert_eq!(m.tpot_ms, None);
    }

    /// rustingstrata answers `/metrics` as Prometheus text and keeps its
    /// JSON at `/api/stats`: the adapter discovers that on the first poll
    /// and skips `/metrics` entirely afterwards. A server that answers
    /// neither in JSON never switches wires — it just keeps failing loudly.
    #[tokio::test]
    async fn rustingstrata_wire_is_found_once_and_kept() {
        use axum::extract::State;
        use axum::http::StatusCode;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let stats_hits = hits.clone();
        async fn metrics_text() -> (StatusCode, &'static str) {
            (
                StatusCode::OK,
                "# HELP strata_up 1 when a model is loaded.\nstrata_up 1\n",
            )
        }
        async fn stats(State(hits): State<Arc<AtomicUsize>>) -> String {
            hits.fetch_add(1, Ordering::Relaxed);
            RUSTING_ONE_REQUEST.to_string()
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .route("/metrics", get(metrics_text))
                    .route("/api/stats", get(stats).with_state(stats_hits)),
            )
            .await
            .unwrap();
        });

        let adapter =
            StrataAdapter::new(reqwest::Client::new(), format!("http://{addr}"), None, None);
        let m = adapter.get_metrics().await.expect("first poll");
        assert_eq!(m.total_requests, Some(1));
        assert_eq!(
            hits.load(Ordering::Relaxed),
            1,
            "the stats endpoint was asked"
        );
        assert_eq!(
            adapter
                .get_recent_requests()
                .await
                .iter()
                .filter(|r| r.finish.as_deref() == Some("length"))
                .count(),
            1
        );
        // Second poll: straight to `/api/stats`, `/metrics` no longer asked.
        let m = adapter.get_metrics().await.expect("second poll");
        assert_eq!(m.total_requests, Some(1));
        assert_eq!(hits.load(Ordering::Relaxed), 2, "and it stays on that door");

        // A front whose `/metrics` is not JSON and that serves no
        // `/api/stats`: no metrics, and no wire switch.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/metrics", get(metrics_text)))
                .await
                .unwrap();
        });
        let lost = StrataAdapter::new(
            reqwest::Client::new(),
            format!("http://{front_addr}"),
            None,
            None,
        );
        assert_eq!(lost.get_metrics().await.map(|m| m.total_requests), None);
    }

    #[test]
    fn display_model_reduces_paths_to_basename() {
        assert_eq!(
            display_model("qwen3.8-flash-next-iq3_s").name,
            "qwen3.8-flash-next-iq3_s"
        );
        assert_eq!(display_model("/x/packs/iq3_s").name, "iq3_s");
    }

    fn record(time: f64) -> StrataRequestRecord {
        StrataRequestRecord {
            time,
            duration_s: 1.0,
            finish: "stop".to_string(),
            prompt_tokens: 10,
            output_tokens: 5,
            prompt_ms: Some(100.0),
            decode_tok_s: Some(50.0),
            hit_rate: Some(1.0),
        }
    }

    #[test]
    fn request_history_is_a_delta_and_survives_a_restart() {
        let (rows, last) = map_requests(&[record(100.0), record(101.0)], 0.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(last, 101.0);
        assert_eq!(rows[0].source, "engine");
        assert_eq!(rows[0].end_ms - rows[0].start_ms, 1000);
        assert_eq!(rows[0].finish.as_deref(), Some("stop"));
        // The same FIFO re-reported on the next poll yields nothing new.
        let (rows, last) = map_requests(&[record(100.0), record(101.0)], last);
        assert!(rows.is_empty());
        assert_eq!(last, 101.0);
        // Engine restarted: a newer-looking history with older times is new.
        let (rows, _) = map_requests(&[record(50.0)], last);
        assert_eq!(rows.len(), 1);
    }

    /// ADR-0004: the declaration is the adapter's, not a frontend table's. The
    /// final assert is the tripwire — a new `MetricGroup` variant has to be
    /// judged for this engine here, not silently claimed by `all()`.
    #[test]
    fn declares_the_groups_its_front_fills() {
        let adapter = StrataAdapter::new(
            reqwest::Client::new(),
            "http://127.0.0.1:9".into(),
            None,
            None,
        );
        let groups = adapter.metric_groups();
        for absent in [
            MetricGroup::KvCache,
            MetricGroup::QueueTime,
            MetricGroup::BatchSize,
            MetricGroup::Preemptions,
            MetricGroup::E2eMean,
            MetricGroup::TtftPercentiles,
            MetricGroup::E2ePercentiles,
            MetricGroup::ItlPercentiles,
            MetricGroup::TpotPercentiles,
        ] {
            assert!(!groups.contains(&absent), "no field feeds {absent:?}");
        }
        for present in [
            MetricGroup::Throughput,
            MetricGroup::ActiveRequests,
            MetricGroup::RequestTotal,
            MetricGroup::PrefixCache,
            MetricGroup::SpeculativeDecoding,
            MetricGroup::TtftMean,
            MetricGroup::ItlMean,
            // `tpot_ms` and the `per_request_tps` derived from it — the Decode
            // Throughput panel's per-request tile.
            MetricGroup::TpotMean,
        ] {
            assert!(
                groups.contains(&present),
                "metrics are computed for {present:?}"
            );
        }
        assert_eq!(groups.len() + 9, MetricGroup::ALL.len());
    }

    /// A Strata mid-prefill: it reports no live decode rate at all, and that
    /// was the whole story, so the Decode Throughput panel dashed through the
    /// tens of seconds a long prompt takes to read.
    fn prefill_metrics() -> EngineMetrics {
        map_metrics(reply(
            r#"{"totals": {"requests": 4, "prompt_tokens": 30000, "reused": 0,
                           "output_tokens": 800, "prompt_ms": 9000.0, "decode_ms": 4000.0,
                           "drafts_offered": 0, "drafts_accepted": 0},
                 "live": {"state": "reading", "queued": 0, "generated": 0,
                          "prompt_read": 12000, "tok_s": null, "tok_s_mean": null,
                          "prefill_tok_s_mean": 1300.0}}"#,
        ))
    }

    #[test]
    fn counter_delta_fills_a_blank_decode_rate() {
        let mut m = prefill_metrics();
        assert_eq!(m.tokens_per_sec, None);
        assert_eq!(m.avg_tokens_per_sec, None);
        // A prefill moves no output tokens, so the live figure is a zero that
        // reads as zero; the mean keeps the last rate that measured throughput.
        fill_decode_rates(&mut m, Some(0.0), Some(112.5));
        assert_eq!(m.tokens_per_sec, Some(0.0));
        assert_eq!(m.avg_tokens_per_sec, Some(112.5));
    }

    #[test]
    fn strata_own_live_rate_wins_over_the_delta() {
        let mut m = map_metrics(reply(BASE));
        fill_decode_rates(&mut m, Some(0.0), Some(10.0));
        assert_eq!(m.tokens_per_sec, Some(160.7));
        assert_eq!(m.avg_tokens_per_sec, Some(158.2));
    }

    #[test]
    fn a_dropped_inflight_count_is_not_reported_as_negative_throughput() {
        let mut m = prefill_metrics();
        fill_decode_rates(&mut m, Some(-40.0), None);
        assert_eq!(m.tokens_per_sec, None);
        assert_eq!(m.avg_tokens_per_sec, None);
    }

    /// The operator's bug, end to end: a Strata that spends most of its time
    /// prefilling showed no decode throughput whatsoever, because the only
    /// source was `live.tok_s` and that is `null` outside generation. Two
    /// scrapes whose generation counter moved have to put a figure on the panel
    /// even while the engine itself reports nothing.
    #[tokio::test]
    async fn prefill_between_scrapes_still_reports_decode_throughput() {
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SETTLED: AtomicU64 = AtomicU64::new(1000);
        async fn metrics() -> String {
            let output = SETTLED.fetch_add(50, Ordering::SeqCst);
            format!(
                r#"{{"totals": {{"requests": 4, "prompt_tokens": 30000, "reused": 0,
                       "output_tokens": {output}, "prompt_ms": 9000.0, "decode_ms": 4000.0,
                       "drafts_offered": 0, "drafts_accepted": 0}},
                      "live": {{"state": "reading", "queued": 0, "generated": 0,
                               "prompt_read": 12000, "tok_s": null, "tok_s_mean": null,
                               "prefill_tok_s_mean": 1300.0}}}}"#
            )
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/metrics", get(metrics)))
                .await
                .unwrap();
        });
        let adapter =
            StrataAdapter::new(reqwest::Client::new(), format!("http://{addr}"), None, None);

        // The first scrape has nothing to difference against; the second sees
        // 50 more generated tokens while `tok_s` stays null.
        assert_eq!(adapter.get_metrics().await.unwrap().tokens_per_sec, None);
        let second = adapter.get_metrics().await.unwrap();
        assert!(
            second.tokens_per_sec.is_some_and(|v| v > 0.0),
            "a moving counter must read as throughput, not a dash"
        );
        assert!(second.avg_tokens_per_sec.is_some_and(|v| v > 0.0));
    }
}
