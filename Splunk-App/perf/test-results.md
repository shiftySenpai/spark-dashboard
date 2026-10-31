# Spark Dashboard — SPL / DS3 performance test results

Live instance: Splunk 10.4.0 (supervisor node-arch), host `splunk-ai`, index `ai-perf`
(vLLM exporter, ~1 metric/event/s per series). All measurements = real search jobs
dispatched via the mgmt API (user `claude`) or jobs captured from the running UI.

Metric definitions:
- `runDuration` — server-side job runtime (seconds, from job properties; 10.4 field
  name; replaces the older `doneTime - dispatchTime`).
- `scanCount` — index buckets/events scanned (the I/O cost).
- `wall` — wall time of running the whole set sequentially (proxy for one full
  dashboard refresh cycle, minus concurrency).
- `emulated` — a chained search measured by concatenating base + chain into one
  SPL pipeline. This is an UPPER BOUND: in the real dashboard the base search runs
  once per 5 s refresh and chains transform its materialized output rows (~35 rows)
  without any index scan.

## Iteration 1 — baseline (27 independent `ds.search` sources)

Query set: `perf/queries-baseline.json` (the 27 data sources as deployed).

| run | file | ok | wall (s) | Σ runDuration (s) | total scanCount |
|---|---|---|---|---|---|
| baseline-r1 (agent harness variant) | `results/baseline-2026-08-22T15-37-37-113Z-replica.json` | 27/27 | 40.1 | ~0.99 (duration_ms 16–433) | 11,472* |
| **baseline-r2 (canonical, perf/measure.js)** | `results/baseline-r2-2026-08-22T15-46-07-106Z.json` | **27/27** | 14.5 | **0.744** | **5,505** |

\* r1 scanned more (different count/output params + busier window); r2 is the canonical number.

Per-query profile (baseline-r2): 14 chart `mstats span=10s 10m` ≈ 15–21 ms each
(scan ≈ 333, results ≈ 35 rows); 12 single-value `mstats 5m` ≈ 16–39 ms each (scan
≈ 71, 1 row); events 24h `head 15` ≈ 251 ms (scan 50); feed 3m count ≈ 16 ms; HEC
5m avg(`spark_dashboard.connectivity.test`) ≈ 16 ms, **0 results** (metric never
ingested → panel shows "unconfigured" — expected per the user's query).

**Per-refresh-cycle cost of the baseline dashboard:** 27 search jobs,
Σ runDuration ≈ 0.74 s, Σ scan ≈ 5,505 buckets, every 5 s.

## Iteration 2 — base + chain (`ds.chain` + `options.extend`)

Query set: `perf/queries-optimized.json` (2 bases + 16 chain emulations + 3
standalones). Design: `ds_base_engine` (24 engine.vllm columns) + `ds_base_hw`
(12 hardware columns), both `mstats ... span=10s where index=ai-perf earliest=-10m`,
refresh 5 s; 16 `ds.chain` consumers (14 charts = `| fields _time, <cols>` +
original eval/fields tail; 2 `| stats avg(...)` single-value rows) inherit the
base refresh; `ds_events` / `ds_sv_feed` / `ds_sv_hec` unchanged.

| run | file | ok | wall (s) | Σ runDuration (s) | total scanCount |
|---|---|---|---|---|---|
| **optimized-r2 (canonical)** | `results/optimized-r2-2026-08-22T15-46-33-902Z.json` | **23/23** | 12.4 | 0.923 (upper bound, emulated) | 6,470 (upper bound) |

What DS3 actually executes per refresh (from the numbers above, emulated re-scans
removed):
- 2 base mstats: Σ 0.047 s, scan ≈ 640
- 3 standalone (feed 0.05 s/scan 84, hec 0.015 s/scan 0, events 0.43 s/scan 50)
- 16 chains: transform ~35 materialized rows — no index scan, negligible runtime

**Per-refresh-cycle cost of the optimized dashboard:** ≈ 0.55 s Σ runDuration,
≈ 774 buckets scanned — i.e. **86% fewer scanned buckets** (5,505 → 774) and
**2 bases feed 18 panels** instead of 18 separate index scans. The remaining
dominant cost was the 24 h events search (≈ 0.25–0.43 s) — shrunk in
iteration 3 (user call).

### Real-render capture (A/B, live instance)

Method: `perf/live-capture.js` polls the mgmt job list every 5 s while a dashboard
renders (job listings on this build expire in <2 min, so static after-the-fact
captures return 0). Provenance tag `UI:dashboard:<view>` attributes jobs.

| dashboard | window | jobs (total) | jobs / 5 s cycle | Σ runDuration / cycle | scan / cycle | notes |
|---|---|---|---|---|---|---|
| `spark` (baseline design, user's live view, admin) | 75 s, ~12 cycles | 316 | **27** | **≈ 0.99 s** (11.57 s total) | **≈ 3,750** (43,914 total) | `results/live-baseline-live-*.json` |
| `spark_dashboard_perf` (optimized A/B) | 50 s render, ~10 cycles | 57 | **5** | **≈ 0.30 s** (2.98 s total) | **≈ 500** (4,953 total) | `results/live-ab2-*.json`; chains produced **0 jobs** |

The optimized dashboard's 5 jobs per cycle, verbatim from the capture:

1. `| mstats, avg(engine.vllm.prompt_tokens_per_sec) AS prompt_live, ... span=10s where index=ai-perf earliest=-10m` — engine base (16–37 ms)
2. `| mstats, avg(gpu0.utilization_pct) AS util, ... span=10s where index=ai-perf earliest=-10m` — hw base (20–30 ms)
3. `| mstats count(engine.vllm.tokens_per_sec) AS c where index=ai-perf earliest=-3m | eval ...` — feed pill (16–28 ms)
4. `| mstats avg(spark_dashboard.connectivity.test) ...` — HEC pill (16–32 ms, 0 results → "unconfigured")
5. `| search index=main sourcetype=spark_dashboard_gpu_event earliest=-24h | head 15` — events (79–471 ms, now the dominant cost)

The **16 chained searches produced no search jobs at all** — DS3 transforms the
bases' materialized output in-process. Real-world deltas per 5 s cycle:
**jobs −81 % (27 → 5), server time −70 % (0.99 s → 0.30 s), scanned buckets −87 %
(3,750 → 500)**. Render of the A/B: 0 "No results found", all panels live
(PREFILL 27,800 tok/s LIVE, TTFT 2,144 ms, HEC pill "unconfigured" per the user's
query semantics, feed "live").

## Iteration 3 — events window 24 h → 1 h (2026-08-23, user call)

`ds_events`: `... earliest=-24h | head 15` → `... earliest=-1h | head 15` (label
"Console · GPU Events (last 24 h…)" → "last 1 h"). Applied to the canonical JSON,
app view XML, generator scaffold, and `queries-optimized.json`; promoted to
production + A/B via the UI save path (both renders: 0 "No results found").

Measured with the same harness, same session (2026-08-23 00:09 UTC,
`results/evrate-*.json`):

| window | runDuration | scanCount | events in window |
|---|---|---|---|
| `-24h` (before) | 0.223 s | 11,481 | 11,496 |
| `-1h` (after) | 0.307 s | **2,132 (−81 %)** | 2,146 (~36/min) |

- Scanned buckets −81 % for the events job; runDuration is noise-level either way
  (small feed). The table stays well-filled: 2,146 events in the last hour, `head 15`
  shows the 15 most recent. (All events observed were inside the last hour — the 6 h
  and 24 h counts share the same `min(_time)`.)
- Per-cycle server work for the optimized dashboard drops from ≈ 0.30 s / ≈ 500
  scans toward the 2 bases + pills (≈ 0.05 s / ≈ 120 scans); the events job still
  runs on its own 30 s refresh (12×/min, now at ⅕ the scan cost).

## Iteration 4 — stale-feed gate: 0 for live metrics when the HEC feed is silent (2026-08-23)

Requirement: when no inference job is running and no new HEC events arrive, the
*instantaneous* panels (GPU/CPU usage, throughput, latency, cache %, gauges) should
read **0**; lifetime/counter panels (Processed, Generated, request totals, prefix
queries, spec-decode totals, preemptions) keep their last values.

Design: the two single-value chains carry a freshness gate. Each base appends
`| eval ref_time=now()` (a job-time anchor column, constant per fetch); the chains
add `latest(_time) AS last_seen, max(ref_time) AS ref_time` to their `stats` row and
zero instantaneous fields with `if(stale=1, 0, x)` where
`stale=if(isnull(last_seen) OR ref_time-last_seen>120, 1, 0)`. Counters are untouched.

- Threshold **120 s**: natural feed gaps measured at 15–52 s (bursty HEC batches),
  so 30 s false-positived; 120 s = 2 min of silence. The feed pill already flips
  to "down" at 3 min — consistent story (tiles 0 at 2 min, pill down at 3 min).
- Cold start / empty window: `stats` over empty input still yields one row with
  `last_seen` null → `isnull` branch → all zeros (verified: 1 row of 0s, no
  "No results found").
- Verified live: emulated stale window (data ending >110 min ago) → every
  instantaneous field "0", all 7 counters kept (prompt_total 52.2M, decode_total
  409K, total 391, prefix_q 33.1M, accepted 179K, draft 229K, preempt 0);
  live renders show real values (GPU 93 %, PREFILL 13,669 tok/s) while data is
  fresh, and 0s while the feed is silent.
- **SPL gotchas hit (10.4):** (1) fields cannot be assigned boolean results —
  `stale=true` fails; use numeric 0/1. (2) Bare field conditions in `if()`
  fail with "arguments to the 'if' function are invalid" — use expression form
  `if(stale=1, 0, x)`. (3) `mstats` rejects `_time` aggregations (`max(_time)` is
  FATAL) — use `latest(_time)` in the following `stats`. (4) `now()` in an
  in-process DS3 chain is NOT the base job's fetch time — the base must carry its
  own `ref_time` anchor; a chain-local `now()` false-positives on any page open
  >30 s (diagnosed via a temporary diagnostic chain on the A/B dashboard).
- **DS3 data-cache observation (pre-existing, not caused by the optimization):**
  with a warm cache, an open page runs the chains in-process over the cached base
  and no new base search jobs appear in the mgmt job list (the 5 jobs/cycle measured
  in iteration 1–2 is the cold-cache phase after a definition save). Base data
  advances on multi-minute cadence in that state; same behavior as the baseline
  design. If stricter 5 s cadence is ever required, that is a DS3 data-service
  tuning question, not a definition change.

Artifacts: `results/freshness-*.json`, `results/refr2-*.json`, `results/refr3-*.json`
(harness runs); A/B diagnostic rounds via `DEF_PATH` override in
`tools/apply-dashboard.js` (no production impact).

## Observations / gotchas (10.4 mgmt API)

- `POST /services/search/jobs` rejects `exec_mode` (adhoc/default/search all 400
  "Invalid exec_mode"); bare `search=` dispatch works (201).
- Response is XML unless `output_mode=json` is in the POST body; sid comes back as
  body `{"sid": "..."}`.
- Job properties (10.4): no `status`/`dispatchTime` — use `isDone`/`isFailed`,
  `runDuration`, `scanCount`, `performance` (per-command timing).
- `mstats` accepts 24–37 aggregate columns in one pass without issue; 10-min
  `span=10s` ≈ 35 buckets of data on this feed.
