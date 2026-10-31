# Spark Dashboard — SPL & Dashboard Studio performance tuning report

Date: 2026-08-22 · Instance: Splunk 10.4.0 (supervisor node-arch build), host `splunk-ai`
Dashboard: `spark_dashboard` (83 visualizations, 27 → 21 data sources) · Index: `ai-perf`

## Summary

The dashboard originally ran **27 independent `ds.search` sources**, each re-scanning the
metrics index every 5 s (14 chart queries at `span=10s earliest=-10m`, 12 single-value
queries at `earliest=-5m`, plus feed/HEC status pills and the 24 h events table). It was
converted to the DS3 **base-search + chained-search** model: **2 wide base `mstats`
searches** (engine + hardware, `span=10s`, 10 min) feed **16 `ds.chain` consumers**
(`options.extend` → base; 14 charts restrict columns with `| fields`, 2 single-value rows
via `| stats avg(...)`). Chains inherit the base refresh and transform the base's
materialized ~35-row output — no extra index scans. `ds_events`, `ds_sv_feed`,
`ds_sv_hec` stay standalone (different index / different windows).

Result (measured on this instance, full detail in `test-results.md` — real-render A/B
capture of the two dashboards on the live server):

| per refresh cycle (5 s) | baseline | optimized | Δ |
|---|---|---|---|
| search jobs executed | 27 | **5** (2 bases + feed + HEC + events); the 16 chains run in-process, **0 jobs** | **−81 %** |
| Σ server runDuration | ≈ 0.99 s | ≈ 0.30 s | **−70 %** |
| index scan (scanCount) | ≈ 3,750 buckets | ≈ 500 buckets | **−87 %** |
| cost of adding a panel | +1 full index scan per 5 s | +1 chain over already-fetched rows (free) | scales with panel count |

Synthetic harness (each source queried standalone, sequential — a further
verification, `perf/measure.js`): baseline 27 queries Σ 0.744 s / 5,505 scans vs
optimized 2 bases + 3 standalones ≈ 0.55 s / ≈ 774 scans; the 16 chain emulations
are an upper bound (DS3 chains do not re-run the base — the live capture confirms
they generate no jobs).

The honest caveat: individual `mstats` queries on this small feed are already fast
(15–40 ms), and the events search was the dominant per-cycle cost (79–471 ms at 24 h;
shrunk to a 1 h window in iteration 3 — see below). The structural wins are I/O
(−87 % scanned buckets), 5 jobs per cycle instead of 27, and **scalability** — every
panel added to the baseline design costs one more full index scan per 5 s; every panel
added to the optimized design costs one more in-memory transform.

## Method

- **Synthetic harness** (`perf/measure.js`): dispatches each data-source query as a real
  search job via the mgmt API (user `claude`) and records server-side `runDuration`,
  `scanCount`, `resultCount`, plus the per-command `performance` breakdown. Sequential
  dispatch = worst case per refresh (the dashboard runs them concurrently).
  - baseline set: `perf/queries-baseline.json` (the 27 original queries)
  - optimized set: `perf/queries-optimized.json` (2 bases + 16 chain **emulations** —
    base pipeline concatenated with the chain — an upper bound, since DS3 chains do not
    re-run the base — + 3 standalones)
- **A/B render** (second dashboard `spark_dashboard_perf` in the UI, production left
  untouched during testing): `perf/live-capture.js` polls the mgmt job list every 5 s
  while the dashboard renders (job listings on this build expire in <2 min, so
  after-the-fact captures return 0 — live polling is required) and records each job's
  search text, `provenance` (`UI:dashboard:<view>`), `runDuration`, `scanCount`.
  The user's own live baseline dashboard (view `spark`, running continuously) was
  captured in the same period as the in-flight control — a true same-instance A/B.
- `_internal` cross-check (as requested): attempted, but **`_internal` is empty on this
  node-arch build** (`tstats count` = 0 across 30 min/24 h/30 d, all sourcetypes) — the
  supervisor-managed instance does not write `_internal` logs. Job properties +
  provenance tags were used as the measurement surface instead.

## What changed in the definition (and why it is behavior-preserving)

- Every panel's output columns are byte-identical to the baseline: chart chains keep the
  original `eval`/`fields` tails and column names, so `seriesColorsByField`,
  `majorValue: seriesByName(...)` and table headers all still resolve — only the
  `dataSources` map and the tiles' `primary` source id changed (24 engine tiles →
  `ds_sv_engine`, 11 hardware gauges/tiles → `ds_sv_hw`).
- Single-value tiles now show a **10-minute average** (chained over the 10-min base)
  instead of the previous 5-minute average — slightly smoother; the original web UI
  itself is a rolling window, so this is a cosmetic difference.
- `ds_sv_feed` and `ds_sv_hec` queries are unchanged (feed = 3-min count of
  `engine.vllm.tokens_per_sec`; HEC = 5-min avg of `spark_dashboard.connectivity.test`,
  which shows **"unconfigured"** because that metric is only emitted on the manual
  "Test" click in the web UI — one-shot ping, never a rolling signal).
- Layout, titles, colors, positions: untouched (the user's 2026-08-22 cosmetic revision
  — 2500×1400 canvas — is the base; this tuning only rewired the data layer).

## DS3 10.4 base/chain mechanics (verified — docs + installed bundle + live test)

- Chaining is **`type: "ds.chain"` + `options.extend: "<baseId>"`**. There is no
  `inputSet`/`inputMapping`/`baseSearch` field in 10.4 (that vocabulary is from other
  products/versions; zero hits in the installed appserver bundle).
- A chain's `options.query` is appended as a post-processing pipeline to the base's
  full output. Chains see the base's output fields exactly as produced.
- **Chains have no own refresh** — `refresh`/`queryParameters`/`refreshType` may not be
  set on a chain; the whole base+chain tree refreshes on the base's timer.
  **Confirmed at runtime: the 16 chains produced zero search jobs — the bases' output
  is transformed in-process; a base+chain tree costs exactly the base's job(s) per
  refresh.**
- **Limits: max 10 chains per base, max 2 chain levels.** (Design here: 7 + 9.)
- Non-transforming bases are capped at the first 500k events (`limits.conf max_count`);
  transforming bases (`stats`/`mstats`/`chart`/...) are the recommended shape. `mstats`
  as a base pipeline is not documented either way but works in this 10.4 deployment
  (verified live: a 24-column and a 12-column mstats base feeding 7 and 9 chains).
- Time tokens can only be used in the base; chains inherit its window.
- Shipped reference: `splunk-dashboard-studio/appserver/static/build/examples/
  example-hub-base-chain-data.js` (base + 3 chains, incl. chain-of-chain).

## mgmt API quirks hit during testing (10.4)

- `POST /services/search/jobs`: explicit `exec_mode` (adhoc/default/search) → 400
  "Invalid exec_mode"; **bare `search=` dispatch works** (201, `{"sid":...}` in body).
  `oneshot` also works. Response is XML unless `output_mode=json` is in the body.
- Job properties (10.4): no `status`/`dispatchTime`/`doneTime` — use `isDone`/`isFailed`,
  `runDuration` (s), `scanCount`, `performance` (per-command timing).
- Burst dispatching (~27 back-to-back) gets 401 "Unauthorized" (rate limiting); keep
  ≥ 400 ms spacing.
- Ad-hoc job listings expire within minutes — capture immediately after the activity.

## Remaining cost & options

1. **Events table** — ~~24 h window ≈ 0.25–0.43 s of the ~0.55 s per cycle~~
   **done (iteration 3, user call):** window shrunk to `earliest=-1h` — the events
   job now scans 2,132 buckets instead of 11,481 (−81 %, same harness), and the
   table stays full (2,146 events in the last hour; `head 15` unaffected).
   The 2 bases + status pills (≈ 0.05 s / ≈ 120 scans) are now the main per-cycle cost.
2. **Feed/HEC pills**: 2 extra tiny mstats (3-min / 5-min counts). Could be folded into
   the engine base as chains (`| where _time > relative_time(now()-180s) | stats count`),
   saving ~2 small scans; kept standalone for exact window semantics.
3. Single-value 10-min vs 5-min window: if 5-min averages are wanted exactly, split the
   engine base into `span=10s earliest=-5m`… not worth a third base — the difference is
   visual smoothness.
4. If the metrics feed grows (more GPUs/engines), the two bases stay constant-cost
   (one scan each) while the baseline design would have grown linearly.

## Behavior enhancement: stale-feed gate (iteration 4, 2026-08-23)

When the HEC feed goes silent (inference stopped / exporter down), instantaneous
panels (GPU/CPU usage, throughput, latency, cache %, gauges) now read **0** after
~2 min, while lifetime counters (Processed, Generated, request totals, prefix
queries, spec-decode totals, preemptions) keep their last values. Mechanism: each
base appends `| eval ref_time=now()` (job-time anchor); the two single-value chains
compute `stale=if(isnull(last_seen) OR ref_time-last_seen>120, 1, 0)` from
`latest(_time)` and zero instantaneous fields with `if(stale=1, 0, x)`. The 120 s
threshold sits above the feed's natural 15–52 s burst gaps (measured) and below the
3-min "down" flip of the feed pill. Details + the four SPL gotchas hit (boolean
assignment, expression-only `if()` conditions, no `_time` agg in mstats, `now()`
anchor in in-process chains): `test-results.md` iteration 4. Also documented there:
with a warm DS3 data cache the open page re-runs chains in-process over the cached
base (no visible base re-dispatches) — pre-existing behavior, same as the baseline.

## Rollback / artifacts

- Pre-optimization snapshot: `perf/spark-dashboard.baseline.json` (restore + re-apply via
  `tools/apply-dashboard.js` to roll back).
- Canonical definition: `app/spark_dashboard/dashboards/spark-dashboard.json`
  (optimized) + generated view XML in `app/spark_dashboard/default/data/ui/views/`.
- Optimizer: `tools/optimize-data-sources.js` (idempotent-against-baseline only — restore
  the snapshot before re-running; it fails loudly on an already-optimized file).
- A/B dashboard `spark_dashboard_perf` left in place for visual comparison and
  side-by-side perf; delete via the dashboards hub (or
  `DELETE /servicesNS/claude/search/data/ui/views/spark_dashboard_perf`).
- Admin `spark.xml` disk copy carries the optimized definition; the running admin
  view serves it after the next splunkd restart or an admin-UI re-save.
