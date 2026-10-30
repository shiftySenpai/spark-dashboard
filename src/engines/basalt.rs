//! Basalt inference engine adapter.
//!
//! Basalt is a Strata fork: the same Python front (`serve/server.py`) with the
//! same llama.cpp-style `/health`, OpenAI-style `/v1/models` and a JSON
//! `/metrics`, so the transport, the auth gate and most of the reply shape are
//! shared. The mapping is not, and that is the whole reason this is a separate
//! adapter instead of a flag on `StrataAdapter`:
//!
//! * **There is no `totals` block.** Strata's front keeps lifetime counters and
//!   hands them over on every poll; Basalt's keeps only the last 12 finished
//!   requests (`serve/service.py:REQUESTS_SHOWN`) and a lifetime *request
//!   count* it never puts in `/metrics`. So the counters here are accumulated
//!   monitor-side from the request FIFO. Dedupe is by the engine's own dense
//!   request id (`r_0001`, `r_0002`, … — `serve/service.py` stamps it from
//!   `requests_done`), which is both the de-duplication key and the authoritative
//!   lifetime request count.
//!   shortcut: token/duration counters cover only what this monitor watched
//!   complete (and a burst of >12 finishes between two polls would drop rows);
//!   upgrade when Basalt's front exposes lifetime totals like Strata's.
//! * **`live.state` is six-valued** (`idle`, `reading`, `generating`, `loading`,
//!   `unloaded`, `asleep`), not Strata's idle-vs-busy, so busy is an explicit
//!   match rather than `!= "idle"`.
//! * **`live.slots.active` counts the requests decoding together**, which is
//!   `active_requests`; Strata's single-job model reports 0/1.

use super::{
    EngineAdapter, EngineMetrics, EngineStatus, EngineType, MetricGroup, ModelInfo,
    ModelMetadataError, ModelResolution, RecentRequest,
};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

pub struct BasaltAdapter {
    client: reqwest::Client,
    endpoint: String,
    /// Bearer token. Basalt's front accepts a key only on its command line
    /// (`serve/config.py` refuses one in the config file), and when it has one
    /// every API path but `/health` answers 401 — so without the token the
    /// engine reads as Running with no metrics at all.
    api_key: Option<String>,
    /// Model identity recovered from the launch command line, as a fallback for
    /// a key-gated `/v1/models`.
    served_model: Option<String>,
    /// What has been counted so far. Basalt re-reports its request FIFO every
    /// poll, so `seen` marks the highest request id already folded into
    /// `totals`.
    seen: Mutex<BasaltSeen>,
}

#[derive(Default)]
struct BasaltSeen {
    /// Highest engine request id already accumulated (see the module note).
    last_id: u64,
    /// Lifetime request count as the engine counts it — the newest id seen.
    requests: u64,
    totals: BasaltAccumulated,
    rows: Vec<RecentRequest>,
}

/// Everything Basalt's `/metrics` leaves us to derive: sums over the requests
/// this monitor has watched complete.
#[derive(Default)]
struct BasaltAccumulated {
    prompt_tokens: u64,
    output_tokens: u64,
    reused: u64,
    prompt_ms: f64,
    decode_ms: f64,
    duration_ms: f64,
    drafts_offered: u64,
    drafts_accepted: u64,
    /// Requests behind `totals` — the denominator for the means, and how the
    /// gap against `BasaltSeen::requests` is visible.
    counted: u64,
}

// ---------------------------------------------------------------------------
// /metrics reply shape (trimmed to the fields the dashboard reads)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct BasaltMetricsReply {
    live: BasaltLive,
    #[serde(default)]
    requests: Vec<BasaltRequestRecord>,
}

/// One finished request from the FIFO. `time` is the request's start (epoch
/// seconds); `duration_s` spans queue wait and prefill too, so decode time is
/// the remainder after `prompt_ms` — Basalt reports no separate decode total.
#[derive(Deserialize)]
struct BasaltRequestRecord {
    #[serde(default)]
    id: String,
    time: f64,
    #[serde(default)]
    duration_s: f64,
    #[serde(default)]
    finish: String,
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    /// Prompt tokens served from the prefix cache.
    #[serde(default)]
    reused: u64,
    #[serde(default)]
    prompt_ms: Option<f64>,
    #[serde(default)]
    decode_tok_s: Option<f64>,
    #[serde(default)]
    drafts_offered: u64,
    #[serde(default)]
    drafts_accepted: u64,
}

/// Slot counters (`Service.slot_stats()`).
#[derive(Default, Deserialize)]
struct BasaltSlots {
    #[serde(default)]
    active: u64,
}

/// The in-flight job, or the last one's neighbours while idle.
///
/// Basalt nulls every per-job field when nothing is running — the key is
/// present with a null value, which `#[serde(default)]` does not absorb
/// (defaults cover absent keys only). So each is an `Option`: getting it wrong
/// drops the whole reply and the engine shows as Running with no metrics.
#[derive(Deserialize)]
struct BasaltLive {
    state: String,
    #[serde(default)]
    queued: u64,
    #[serde(default)]
    generated: Option<i64>,
    #[serde(default)]
    prompt_tokens: Option<i64>,
    #[serde(default)]
    tok_s: Option<f64>,
    #[serde(default)]
    prefill_tok_s_mean: Option<f64>,
    #[serde(default)]
    slots: BasaltSlots,
}

/// `r_0042` → `42`. The id is Basalt's own completion counter, so a row whose
/// id does not parse contributes its data but never advances `last_id`.
fn request_id(id: &str) -> Option<u64> {
    id.rsplit('_').next()?.parse().ok()
}

/// Fold the requests newer than `last_id` into the running sums and produce the
/// per-request rows for the timeline. Returns the rows and the newest id.
///
/// Ids, not timestamps, are the cursor: two requests can share a start second,
/// while an id is issued once per finished request.
fn absorb(records: &[BasaltRequestRecord], seen: &mut BasaltSeen) {
    let mut newest = seen.last_id;
    let mut rows: Vec<RecentRequest> = Vec::new();
    for r in records {
        let id = request_id(&r.id);
        if id.is_some_and(|id| id <= seen.last_id) {
            continue;
        }
        let prompt_ms = r.prompt_ms.unwrap_or(0.0);
        let duration_ms = r.duration_s * 1000.0;
        let t = &mut seen.totals;
        t.prompt_tokens += r.prompt_tokens;
        t.output_tokens += r.output_tokens;
        t.reused += r.reused;
        t.prompt_ms += prompt_ms;
        t.decode_ms += (duration_ms - prompt_ms).max(0.0);
        t.duration_ms += duration_ms;
        t.drafts_offered += r.drafts_offered;
        t.drafts_accepted += r.drafts_accepted;
        t.counted += 1;
        rows.push(RecentRequest {
            start_ms: (r.time * 1000.0) as u64,
            end_ms: ((r.time + r.duration_s) * 1000.0) as u64,
            tokens_per_sec: r.decode_tok_s,
            ttft_ms: r.prompt_ms,
            prompt_tokens: Some(r.prompt_tokens),
            output_tokens: Some(r.output_tokens),
            finish: (!r.finish.is_empty()).then(|| r.finish.clone()),
            prefix_cache_hit_rate: None,
            source: "engine".to_string(),
        });
        newest = newest.max(id.unwrap_or(newest));
    }
    if rows.is_empty() {
        return;
    }
    rows.sort_by_key(|row| row.start_ms);
    seen.rows.extend(rows);
    seen.last_id = newest;
    seen.requests = seen.requests.max(newest);
}

/// Map the reply onto the shared `EngineMetrics` shape. Basalt has no source
/// for KV usage, histograms, queue time or preemptions, so those stay `None`.
fn map_metrics(reply: BasaltMetricsReply, seen: &BasaltSeen) -> EngineMetrics {
    let l = &reply.live;
    let busy = matches!(l.state.as_str(), "reading" | "generating");
    let t = &seen.totals;

    // In-flight progress on top of the completion-settled sums; ignored while
    // idle, where a null per-job block already says so.
    let inflight_generated = if busy {
        l.generated.unwrap_or(0).max(0)
    } else {
        0
    };
    let inflight_prompt = if busy {
        l.prompt_tokens.unwrap_or(0).max(0)
    } else {
        0
    };

    let per_request_tps =
        (t.decode_ms > 0.0).then(|| t.output_tokens as f64 / (t.decode_ms / 1000.0));
    let per_request_prompt_tps =
        (t.prompt_ms > 0.0).then(|| t.prompt_tokens as f64 / (t.prompt_ms / 1000.0));
    let tpot_ms = (t.output_tokens > 0).then(|| t.decode_ms / t.output_tokens as f64);
    let ttft_ms = (t.counted > 0).then(|| t.prompt_ms / t.counted as f64);
    let e2e_latency_ms = (t.counted > 0).then(|| t.duration_ms / t.counted as f64);
    let prefix_cache_hit_rate =
        (t.prompt_tokens > 0).then(|| (t.reused as f64 / t.prompt_tokens as f64) * 100.0);
    let spec_decode_acceptance_rate = (t.drafts_offered > 0)
        .then(|| (t.drafts_accepted as f64 / t.drafts_offered as f64) * 100.0);

    EngineMetrics {
        tokens_per_sec: l.tok_s,
        // Basalt's live block has no mean decode rate (only a prefill one), and
        // its `history.tok_s` samples have no documented window, so the tile
        // dashes instead of guessing.
        avg_tokens_per_sec: None,
        per_request_tps,
        ttft_ms,
        // Basalt serves several requests at once, and says how many are in a
        // slot; the state string alone would read a parallel batch as one.
        active_requests: Some(if busy { l.slots.active.max(1) } else { 0 }),
        queued_requests: Some(l.queued),
        kv_cache_percent: None,
        kv_cache_is_estimated: false,
        total_requests: Some(seen.requests),
        e2e_latency_ms,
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
        // Basalt counts draft *tokens*, not attempts — no acceptance length.
        spec_decode_drafts_total: None,
        spec_decode_acceptance_rate,
        spec_decode_acceptance_rate_live: None,
        spec_decode_mean_acceptance_length: None,
        warming_up: seen.requests < 1,
    }
}

#[async_trait]
impl EngineAdapter for BasaltAdapter {
    fn engine_type(&self) -> EngineType {
        EngineType::Basalt
    }

    /// Basalt inherits every gap its front has from the front it forked, so the
    /// declaration is Strata's: no KV-usage gauge, no queue *wait* (a depth, not
    /// a wait), and no latency histograms — which is what upstream's percentile
    /// groups carry, goodput included. See `StrataAdapter::metric_groups`.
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
            MetricGroup::TpotMean,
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
        // OpenAI-shaped `{"data":[{"id":…}]}`, like Strata's and vLLM's.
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
                    // 401/403 is the key-gated front: actionable, so it is not
                    // reported as generic unavailability.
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
        let resp = self
            .auth(self.client.get(format!("{}/metrics", self.endpoint)))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let reply: BasaltMetricsReply = resp.json().await.ok()?;
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        absorb(&reply.requests, &mut seen);
        Some(map_metrics(reply, &seen))
    }

    async fn get_recent_requests(&self) -> Vec<RecentRequest> {
        std::mem::take(
            &mut self
                .seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .rows,
        )
    }
}

impl BasaltAdapter {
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
            seen: Mutex::new(BasaltSeen::default()),
        }
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => rb.bearer_auth(key),
            None => rb,
        }
    }
}

/// `/v1/models` reply shape (OpenAI list, same as Strata's and vLLM's).
#[derive(Deserialize)]
struct OpenAIModelsReply {
    #[serde(default)]
    data: Vec<OpenAIModel>,
}

#[derive(Deserialize)]
struct OpenAIModel {
    id: String,
}

/// The model name to show: Basalt's alias, or the launched artifact path
/// reduced to its stem (`…/Qwen3.8-FN-NVFP4.basalt` → `Qwen3.8-FN-NVFP4`,
/// since the `.basalt` suffix is the file format, not part of the name).
fn display_model(name: &str) -> ModelInfo {
    let display = name
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
        .trim_end_matches(".basalt")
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

    fn reply(json: &str) -> BasaltMetricsReply {
        serde_json::from_str(json).expect("fixture must parse")
    }

    fn seen_with(records: &[&str]) -> BasaltSeen {
        let mut seen = BasaltSeen::default();
        for record in records {
            let parsed = reply(record);
            absorb(&parsed.requests, &mut seen);
        }
        seen
    }

    const IDLE: &str = r#"{
        "live": {"state": "idle", "load": null, "queued": 0,
                 "slots": {"total": 1, "active": 0, "queue_depth": 0}, "queue": [],
                 "prompt_tokens": null, "generated": null, "elapsed_s": null,
                 "tok_s": null, "prefill_tok_s_mean": null},
        "requests": [
          {"id": "r_0041", "time": 1793324500.0, "duration_s": 4.0, "finish": "stop",
           "prompt_tokens": 1000, "output_tokens": 200, "reused": 400, "prompt_ms": 250.0,
           "decode_tok_s": 400.0, "drafts_offered": 100, "drafts_accepted": 60},
          {"id": "r_0042", "time": 1793324580.0, "duration_s": 2.0, "finish": "stop",
           "prompt_tokens": 500, "output_tokens": 100, "reused": 0, "prompt_ms": 100.0,
           "decode_tok_s": 200.0, "drafts_offered": 50, "drafts_accepted": 10}
        ]
    }"#;

    /// Strata hands over `totals`; Basalt does not, so the counters are the
    /// sums over the request FIFO — with the engine's own request count (its
    /// ids are a dense completion counter) as the lifetime number.
    #[test]
    fn derives_totals_rates_and_counts_from_the_request_fifo() {
        let seen = seen_with(&[IDLE]);
        let metrics = map_metrics(reply(IDLE), &seen);

        assert_eq!(seen.totals.prompt_tokens, 1500);
        assert_eq!(seen.totals.output_tokens, 300);
        // 1400 ms of decode is what is left of 6000 ms after 350 ms of prefill.
        assert_eq!(seen.totals.decode_ms, 5650.0);
        assert_eq!(metrics.total_requests, Some(42));
        assert_eq!(metrics.total_prompt_tokens, Some(1500));
        assert_eq!(metrics.total_generation_tokens, Some(300));
        assert_eq!(metrics.ttft_ms, Some(350.0 / 2.0));
        assert_eq!(metrics.e2e_latency_ms, Some(3000.0));
        assert_eq!(metrics.prefix_cache_hit_rate, Some(400.0 / 1500.0 * 100.0));
        assert_eq!(
            metrics.spec_decode_acceptance_rate,
            Some(70.0 / 150.0 * 100.0)
        );
        assert_eq!(metrics.spec_decode_draft_tokens_total, Some(150));
        assert!(!metrics.warming_up);
        assert_eq!(metrics.tokens_per_sec, None);
        assert_eq!(metrics.active_requests, Some(0));
    }

    /// The FIFO is re-reported every poll. Counting a row twice would inflate
    /// every counter, so a second identical poll must change nothing.
    #[test]
    fn a_repeated_fifo_is_counted_once() {
        let seen = seen_with(&[IDLE, IDLE, IDLE]);
        assert_eq!(seen.totals.counted, 2);
        assert_eq!(seen.totals.prompt_tokens, 1500);
        assert_eq!(seen.last_id, 42);
    }

    /// Poll 2 shows a longer window: only the rows past the cursor are new.
    #[test]
    fn only_requests_past_the_cursor_are_added() {
        let mut seen = BasaltSeen::default();
        let first: BasaltMetricsReply = reply(IDLE);
        absorb(&first.requests, &mut seen);
        let later = r#"{
            "live": {"state": "idle", "queued": 0, "slots": {"total": 1, "active": 0, "queue_depth": 0}},
            "requests": [
              {"id": "r_0042", "time": 1793324580.0, "duration_s": 2.0, "prompt_tokens": 500,
               "output_tokens": 100, "prompt_ms": 100.0},
              {"id": "r_0043", "time": 1793324600.0, "duration_s": 1.0, "prompt_tokens": 10,
               "output_tokens": 5, "prompt_ms": 5.0}
            ]
        }"#;
        let parsed = reply(later);
        absorb(&parsed.requests, &mut seen);
        assert_eq!(seen.totals.counted, 3);
        assert_eq!(seen.totals.prompt_tokens, 1510);
        assert_eq!(seen.requests, 43);
    }

    /// An idle `live` block carries nulls, and the last job's tokens are already
    /// inside the accumulated sums — adding them again would double-count.
    #[test]
    fn idle_live_block_does_not_double_count_totals() {
        let seen = seen_with(&[IDLE]);
        let metrics = map_metrics(reply(IDLE), &seen);
        assert_eq!(metrics.total_prompt_tokens, Some(1500));
        assert_eq!(metrics.total_generation_tokens, Some(300));
        assert_eq!(metrics.active_requests, Some(0));
    }

    /// A parallel batch is several active requests, and its in-flight tokens
    /// belong to the counters before the rows settle.
    #[test]
    fn a_generating_batch_counts_slots_and_inflight_tokens() {
        let busy = r#"{
            "live": {"state": "generating", "queued": 2,
                     "slots": {"total": 4, "active": 3, "queue_depth": 2},
                     "prompt_tokens": 30, "generated": 7, "tok_s": 210.0,
                     "prefill_tok_s_mean": 9000.0},
            "requests": []
        }"#;
        let seen = seen_with(&[IDLE]);
        let metrics = map_metrics(reply(busy), &seen);
        assert_eq!(metrics.active_requests, Some(3));
        assert_eq!(metrics.queued_requests, Some(2));
        assert_eq!(metrics.tokens_per_sec, Some(210.0));
        assert_eq!(metrics.prompt_tokens_per_sec, Some(9000.0));
        assert_eq!(metrics.total_prompt_tokens, Some(1530));
        assert_eq!(metrics.total_generation_tokens, Some(307));
    }

    /// Loading, unloaded and asleep are not busy: the engine is up and working,
    /// with nothing in flight.
    #[test]
    fn loading_and_asleep_states_are_not_busy() {
        for state in ["loading", "unloaded", "asleep"] {
            let json = format!(
                r#"{{"live": {{"state": "{state}", "queued": 0, "generated": 12,
                              "slots": {{"total": 1, "active": 1}}}}, "requests": []}}"#
            );
            let metrics = map_metrics(reply(&json), &BasaltSeen::default());
            assert_eq!(metrics.active_requests, Some(0), "{state} read as busy");
            assert_eq!(metrics.total_generation_tokens, Some(0));
            assert!(metrics.warming_up);
        }
    }

    /// A `/metrics` reply from a front that has served nothing yet: counters at
    /// zero, and the engine marked warming rather than shown as a zero.
    #[test]
    fn no_requests_yet_is_warming() {
        let json = r#"{"live": {"state": "idle", "queued": 0, "slots": {"total": 1, "active": 0}},
                       "requests": []}"#;
        let seen = seen_with(&[json]);
        let metrics = map_metrics(reply(json), &seen);
        assert!(metrics.warming_up);
        assert_eq!(metrics.total_requests, Some(0));
        assert_eq!(metrics.ttft_ms, None);
        assert_eq!(metrics.tpot_ms, None);
        assert_eq!(metrics.prefix_cache_hit_rate, None);
    }

    /// A row with no usable id still belongs in the timeline; it just cannot
    /// advance the cursor, so it is counted once per poll at worst — and the
    /// reply must never fail to parse because of it.
    #[test]
    fn an_unidentified_row_is_counted_and_survives() {
        let json = r#"{"live": {"state": "idle", "queued": 0, "slots": {"total": 1, "active": 0}},
                       "requests": [{"id": "", "time": 1.0, "duration_s": 1.0,
                                     "prompt_tokens": 3, "output_tokens": 1}]}"#;
        let mut seen = BasaltSeen::default();
        let parsed = reply(json);
        absorb(&parsed.requests, &mut seen);
        assert_eq!(seen.totals.counted, 1);
        assert_eq!(seen.last_id, 0);
        assert_eq!(seen.rows.len(), 1);
    }

    /// Basalt's front answers 401 on everything but `/health` once it serves
    /// with a key; the token has to ride on `/metrics` and `/v1/models`.
    #[tokio::test]
    async fn key_gated_front_needs_the_bearer_token() {
        use axum::routing::get;
        use axum::{http::HeaderMap, http::StatusCode, Router};

        const KEY: &str = "test-key";
        const METRICS: &str = r#"{"live": {"state": "idle", "queued": 0,
                                          "slots": {"total": 1, "active": 0}},
                                  "requests": [{"id": "r_0001", "time": 1.0,
                                                "duration_s": 1.0, "prompt_tokens": 7,
                                                "output_tokens": 2}]}"#;

        fn authorized(h: &HeaderMap) -> bool {
            h.get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == format!("Bearer {KEY}"))
        }
        async fn metrics(headers: HeaderMap) -> Result<&'static str, StatusCode> {
            if !authorized(&headers) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(METRICS)
        }
        async fn models(headers: HeaderMap) -> Result<&'static str, StatusCode> {
            if !authorized(&headers) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(r#"{"data":[{"id":"Qwen3.8-FN-NVFP4-BASALT"}]}"#)
        }
        async fn health() -> &'static str {
            r#"{"status":"ok","api_key":true,"service":"basalt"}"#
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

        let gated = BasaltAdapter::new(
            reqwest::Client::new(),
            endpoint.clone(),
            None,
            Some(KEY.to_string()),
        );
        assert!(matches!(gated.health_check().await, EngineStatus::Running));
        assert_eq!(
            gated.get_metrics().await.map(|m| m.total_prompt_tokens),
            Some(Some(7))
        );
        let model = gated.get_model_info().await;
        assert_eq!(
            model.model.as_ref().map(|m| m.name.as_str()),
            Some("Qwen3.8-FN-NVFP4-BASALT")
        );
        assert_eq!(model.metadata_error, None);

        // No key: still "Running" because `/health` is open — the misleading
        // state an operator sees — with no metrics and an actionable model gap.
        let blind = BasaltAdapter::new(reqwest::Client::new(), endpoint, None, None);
        assert!(matches!(blind.health_check().await, EngineStatus::Running));
        assert!(blind.get_metrics().await.is_none());
        assert_eq!(
            blind.get_model_info().await.metadata_error,
            Some(ModelMetadataError::AuthRequired)
        );
    }

    #[test]
    fn display_model_strips_the_basalt_artifact_suffix() {
        assert_eq!(
            display_model("/x/models/Qwen3.8-FN-NVFP4.basalt").name,
            "Qwen3.8-FN-NVFP4"
        );
        assert_eq!(
            display_model("Qwen3.8-FN-NVFP4-BASALT").name,
            "Qwen3.8-FN-NVFP4-BASALT"
        );
    }

    /// ADR-0004: the declaration is the adapter's, not a frontend table's. The
    /// final assert is the tripwire — a new `MetricGroup` variant has to be
    /// judged for this engine here, not silently claimed by `all()`.
    #[test]
    fn declares_the_groups_its_front_fills() {
        let adapter = BasaltAdapter::new(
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
            MetricGroup::TpotMean,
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
        ] {
            assert!(
                groups.contains(&present),
                "metrics are computed for {present:?}"
            );
        }
        assert_eq!(groups.len() + 10, MetricGroup::ALL.len());
    }
}
