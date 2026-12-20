# spark-dashboard → Splunk App

Rebuild of the spark-dashboard web UI as a **Splunk Dashboard Studio 3.0**
dashboard ("Spark Dashboard") with the **Absolute — full layout control**
layout mode, reproducing the original one-screen live monitor as closely as
possible: NVIDIA dark theme (`#08080a` page, `#76B900` accent, `#111115`
cards), engine tiles (PREFILL / DECODE / LATENCY / REQUESTS / CACHE & SPEC
DECODE), six 10-minute trend charts, GPU/CPU/memory/disk/network hardware
cards with gauges, and a 24 h GPU-events console.

`ui-map.md` is the panel-by-panel structural map of the original React UI
(class names, hex values, thresholds, data flow); `ui-screenshot-ds3.png` is
the resulting Splunk dashboard; `ui-screenshot-2026-08-19.png` is the
original web UI for comparison.

## Two dashboards, two exporter modes

The app ships **Spark Dashboard (Events)** as the default view — plain JSON
events (one per sample) in an ordinary index (`ai-perf-events`), searched with
`stats` — and **Spark Dashboard (Metrics)** for an exporter configured with
`export.hec.metrics_mode = "metrics"` (Splunk's multi-metric format into
`ai-perf`, where `mstats` is the right tool). Both dashboards carry the same
**Inference engine** and **Model** dropdowns: option lists come from a plain
`stats count by inference_engine` / `… by model` over the last 7 days, so the
menus show exactly the engines the exporter currently detects (`infernix`,
`strata`, `llamacpp`, `vllm`, …), and both default to *All* (`*`). The Model
list narrows with the selected engine. The twin is *generated*, not maintained
by hand:

```bash
node tools/to-events-mode.js            # EVENTS_INDEX=other-index node tools/to-events-mode.js
```

It rewrites only the eight sources that name a metric (`| mstats …` bases →
`| search index=… sourcetype=spark_dashboard …
| bin _time span=10s | stats avg(gpu0_utilization_pct) AS util, … by _time`),
preserving every `AS` alias and the `$engine$`/`$model$` dropdown tokens, so
the 16 chains, 84 visualizations and the absolute layout are copied
byte-for-byte. The flattened field names are the
exporter's contract (`src/hec.rs::event_field_name`). An `mstats` source the
tool does not know makes it **fail** rather than emit a panel that silently
renders nothing — so after adding a data source, extend the tool and re-run it.

The tool also re-emits **both** installable views
(`views/spark_dashboard.xml` from the untouched canonical JSON, and
`views/spark_dashboard_events.xml` from the twin), so the app tree and
`spark_dashboard.tgz` cannot drift from the two JSONs by hand.

Before rewriting anything it asserts that every field named in a chain's leading
`| fields` list is an `AS` alias its base actually emits. That guard exists
because four chains (`ds_ch_mem`, `ds_ch_disk`, `ds_ch_gpu_mem`, `ds_ch_cache`)
had been carrying the pre-`optimize-data-sources.js` names — `used`/`avail`,
`r`/`w`, `mem`, `prefix` instead of `mem_used`/`mem_avail`, `disk_r`/`disk_w`,
`gpu_mem_used`, `prefix_hit` — and those four panels had been rendering empty in
**both** dashboards since the 2026-08-22 perf rewrite. Fixed 2026-10-30; re-run
the tool after editing any chain.

## Contents

```
Splunk-App/
├── app/spark_dashboard/          # the installable Splunk app (standard local-app layout)
│   ├── app.conf
│   ├── default/data/ui/nav/default.xml
│   ├── default/data/ui/views/spark_dashboard.xml   # the dashboard (definition JSON in CDATA)
│   └── default/data/ui/views/spark_dashboard_events.xml  # plain-events twin (stats, not mstats)
├── dashboards/spark-dashboard.json                 # same definition, canonical JSON (source of truth — kept OUTSIDE the app; a non-standard folder inside the app would not bootstrap)
├── dashboards/spark-dashboard-events.json          # plain-events twin, generated — do not hand-edit
├── spark_dashboard.tgz           # app package for Settings → Manage Apps → Install from file
├── tools/
│   ├── generate-dashboard.js     # PRE-optimization scaffold (27 sources, 1560×1000); refuses to clobber the canonical JSON unless FORCE=1
│   ├── optimize-data-sources.js  # one-shot: rewrites the data layer into base+chain (run on the baseline JSON)
│   ├── to-events-mode.js         # generates the plain-events twin + re-emits both installable views from the canonical JSON (EVENTS_INDEX env, default main)
│   ├── apply-dashboard.js        # re-apply the JSON to a live instance via the web UI (Playwright; VIEW_NAME/DISPLAY_NAME/FORCE_EXISTS env)
│   ├── render-check.js           # headless render check: no-results scan + pill values + screenshot
│   ├── verify-dashboard.js       # headless render check: error scan + screenshot
│   ├── dump-dashboard-text.js    # headless render check: dump visible canvas text
│   └── promote.sh                # copy the optimized definition to production (UI save + app tree + tgz + admin copy)
├── perf/
│   ├── REPORT.md                 # SPL/DS3 performance tuning report (2026-08-22)
│   ├── test-results.md           # per-iteration perf numbers
│   ├── measure.js                # synthetic per-query harness (mgmt job stats)
│   ├── live-capture.js           # live job-list polling during a render (short TTL work-around)
│   ├── capture-jobs.js           # after-the-fact job list snapshot (only works <2 min after)
│   ├── queries-baseline.json     # the 27 original queries
│   ├── queries-optimized.json    # 2 bases + 16 chain emulations + 3 standalones
│   ├── spark-dashboard.baseline.json  # pre-optimization snapshot (rollback)
│   └── results/                  # per-run JSON artifacts
├── ui-map.md                     # original UI structural map
├── ui-screenshot-2026-08-19.png  # original web UI
└── ui-screenshot-ds3.png         # Splunk Dashboard Studio rebuild
```

## Data requirements

The live HEC exporter (`src/hec.rs` in the main project) must be running.
Events mode (the default here) posts one plain JSON event per sample to index
`ai-perf-events` (`sourcetype=spark_dashboard`); metrics mode posts Splunk
metric events to `ai-perf` (`event:"metric"` + `metric_name:*`). GPU events go
to the configured events index either way
(`sourcetype=spark_dashboard_gpu_event`).

Metrics used (all `avg()` over a rolling window):

| Group | Metrics |
|---|---|
| GPU `i` | `gpu{i}.utilization_pct`, `gpu{i}.temperature_celsius`, `gpu{i}.power_watts`, `gpu{i}.memory_used_bytes`, `gpu{i}.memory_total_bytes` |
| System | `cpu.utilization_pct`, `memory.used_bytes`, `memory.available_bytes`, `disk.read_bytes_per_sec`, `disk.write_bytes_per_sec`, `network.rx_bytes_per_sec`, `network.tx_bytes_per_sec` |
| Engine (any detected engine: vllm, sglang, ollama, llamacpp, strata, infernix, basalt) | `inference_engine`/`model` identity fields, bare names: `{prompt_tokens_per_sec, avg_prompt_tokens_per_sec, per_request_prompt_tps, total_prompt_tokens, tokens_per_sec, avg_tokens_per_sec, per_request_tps, total_generation_tokens, ttft_ms, e2e_latency_ms, queue_time_ms, inter_token_latency_ms, avg_batch_size, req_running, req_waiting, total_requests, swapped_requests, preemptions_total, kv_cache_percent, prefix_cache_hit_rate, prefix_cache_queries_total, spec_decode_acceptance_rate, spec_decode_accepted_tokens_total, spec_decode_draft_tokens_total}`, plus the `model` field (the served model; the launch alias when the operator set one). The inter-token tile reads `inter_token_latency_ms`, **not** `tpot_ms` — only vLLM's adapter ever fills `tpot_ms`, while every engine fills `inter_token_latency_ms` |
| Liveness | `count(tokens_per_sec)` on the selected engine (feed pill, 3 m); HEC pill = `avg(spark_dashboard.connectivity.test)` (5 m) — shows **"unconfigured"** while no recent value exists; that metric is only emitted on the manual "Test" click in the web UI, so a rolling "live" is impossible with it |

## Install

Standard local-app layout: `app.conf` at the app root, views bundled in the
app's **default** context (`default/data/ui/views/`).

1. Copy the app into place (or upload `Splunk-App/spark_dashboard.tgz` via
   Settings → Manage Apps → Install app from file — required on
   supervisor-managed / node-arch builds, where apps dropped into
   `$SPLUNK/etc/apps/` do not self-register even after a restart):

   ```sh
   cp -r Splunk-App/app/spark_dashboard $SPLUNK/etc/apps/
   ```

2. Reload so splunkd registers the app + its view:

   ```sh
   $SPLUNK/bin/splunk restart   # conf reload is not sufficient on this 10.4 node-arch build
   ```

3. Open the app in the web UI: **spark_dashboard** app in the app switcher →
   **Spark Dashboard** (default view). Direct URL:
   `/en-US/app/spark_dashboard/spark_dashboard`.

> On this host the dashboard was also saved in the `claude` user context
> (`/opt/splunk/etc/users/claude/search/local/data/ui/views/spark_dashboard.xml`)
> via the web UI, which is the copy that renders today:
> `/en-US/app/search/spark_dashboard`.

## Definition

- 83 visualizations: 34 single-value, 3 radial gauges, 14 line charts,
  16 markdown labels, 15 rectangles, 1 table.
- **24 data sources in the base+chain layout** (perf-tuned 2026-08-22, see
  `perf/REPORT.md`): 2 `ds.search` bases — `ds_base_engine` (24 bare engine
  columns, filtered by the dropdown tokens `inference_engine=$engine$ AND
  model=$model$`) and `ds_base_hw` (12 hardware columns), each
  `mstats ... span=10s where index=ai-perf earliest=-10m`, `refresh: 5s` — plus
  **16 `ds.chain` sources** (`options.extend` → a base; 14 chart chains
  `| fields _time, <cols>` + the chart's original eval/fields tail, 2 single-value
  chains `| stats avg(...)`), 2 dropdown option-list sources (`ds_input_engines`,
  `ds_input_models` — plain searches, identical in both modes apart from the
  index), and 3 standalone `ds.search` (events, feed
  3 m, HEC 5 m). Chains inherit the base refresh and run in-process (0 extra
  search jobs): the server executes **5 jobs per 5 s cycle** instead of 27
  (−81 % jobs, −70 % server time, −87 % scanned buckets, measured live).
- Layout: absolute, 2500×1400 canvas, `backgroundColor #08080a` (the user's
  2026-08-22 cosmetic revision; `perf/spark-dashboard.baseline.json` holds the
  pre-perf-tuning copy).
- Global time input defaults to **Last 15 minutes** — a superset of the
  per-panel rolling windows (10 m bases for single-values and charts) embedded
  in each base query.
- Two `input.dropdown` inputs (`input_engine` → token `engine`, `input_model`
  → token `model`) sit in `layout.globalInputs`; both default to *All* (`*`,
  a static entry). The engine base and the engine-scoped standalones carry
  `$engine$`/`$model$` in their WHERE/search filters; the hardware base does
  not, because the exporter repeats the host fields in every engine event, so
  `avg()` is identical regardless of which engine is selected.

### Query patterns (verified live on Splunk 10.4)

```spl
# BASE search (ds.search, refresh 5s) — one wide mstats per domain
| mstats avg(prompt_tokens_per_sec) AS prompt_live, avg(tokens_per_sec) AS decode_live, ... span=10s where index=ai-perf AND inference_engine=$engine$ AND model=$model$ earliest=-10m

# CHAIN (ds.chain, options.extend = the base; NO refresh of its own)
| fields _time, prompt_live, prompt_avg, prompt_perreq

# single-value chain (one row, 10 m averages; round() decimals must be an INTEGER)
# + stale-feed gate: base appends | eval ref_time=now(); the chain zeroes
# instantaneous fields when data is >120 s old (counters keep last value)
| stats avg(util) AS util, ..., latest(_time) AS last_seen, max(ref_time) AS ref_time
| eval mem_used_gb=round(mem_used/1073741824,1), ...
       stale=if(isnull(last_seen) OR ref_time-last_seen>120, 1, 0), util=if(stale=1, 0, util), ...
| fields - last_seen, stale, ref_time

# events console (standalone, other index)
| search index=main sourcetype=spark_dashboard_gpu_event earliest=-24h | head 15
```

Gotchas that were hit and fixed (do not regress):

1. **mstats names the metric directly** — `avg(gpu0.utilization_pct)`, not
   `avg(metric_name:...)` and not `avg(value)`.
2. **The time window goes in the `where` search string**
   (`where index=ai-perf earliest=-5m`). Inline `earliest=` in the mstats
   option slot fails with `Option 'earliest=-5m' is invalid`.
3. **Single-value field selection**: a literal `majorValueField` does not
   override the default first-numeric-field pick. Use the dynamic form (same
   as the shipped example dashboards):
   `majorValue: "> primary | seriesByName('field') | lastPoint()"`.
4. **`round(field, 0.01)` returns null** (2nd arg is integer decimals) →
   charts render NaN.
5. **Panel titles**: the current base uses parentheses in titles (e.g.
   `Prefill Throughput (tok/s)`) and they render fine in DS3 — earlier UI
   surfaces rejected them, so if a surface errors on `(`, switch to `·`.
   Field/column names may always keep parentheses.
6. **View changes must go through the web UI save path** (source editor →
   Apply → Save, i.e. `tools/apply-dashboard.js`) — on this 10.4 node-arch
   build the file watcher does not pick up directly-written view files, so
   the served definition stays stale until a conf reload/restart.
7. **DS3 10.4 chaining is `type: "ds.chain"` + `options.extend`** — there is no
   `inputSet`/`inputMapping`; chains must not set `refresh`/`queryParameters`;
   max 10 chains per base, 2 levels. Full mechanics: `perf/REPORT.md` +
   `~/.pi/agent/skills/splunk-viz/references/dashboard-studio-3-dashboards.md`.
8. **Freshness gotchas**: fields cannot be assigned boolean results (`stale=true`
   fails — use 0/1); `if()` needs expression conditions (`if(stale=1, 0, x)`, not
   `if(stale, ...)`); `mstats` rejects `_time` aggregations (use `latest(_time)`
   in the following `stats`); and `now()` in an in-process chain is NOT the base
   fetch time — carry `ref_time=now()` from the base (see `perf/REPORT.md`).

## Performance

SPL/DS3 tuning run of 2026-08-22 (base search + chained searches):
`perf/REPORT.md` (findings + DS3 mechanics) and `perf/test-results.md`
(per-iteration numbers, live A/B capture: 27 → 5 jobs per 5 s refresh cycle).
Tools: `perf/measure.js` (synthetic), `perf/live-capture.js` (live job polling —
required, because job listings expire in <2 min on this build),
`tools/promote.sh` (ship a tested definition to production).

## Maintenance

```sh
# source of truth is the on-disk Splunk-App/dashboards/spark-dashboard.json
# (user layout + optimized base+chain data layer). The generator is the
# pre-optimization scaffold and refuses to overwrite it without FORCE=1.
node Splunk-App/tools/generate-dashboard.js

# one-shot perf tuning: rewrite the data layer into base+chain (restore
# perf/spark-dashboard.baseline.json first if the JSON is already optimized)
node Splunk-App/tools/optimize-data-sources.js

# re-apply the JSON to the live instance (VIEW_NAME + DISPLAY_NAME env for other
# views, FORCE_EXISTS=1 to skip the hub check, DEF_PATH for the events twin)
SPLUNK_PASSWORD='…' node Splunk-App/tools/apply-dashboard.js

# ship a tested definition to production (UI save + app tree + tgz + admin copy)
bash Splunk-App/tools/promote.sh

# the four headless tools (apply-dashboard, render-check, verify-dashboard,
# dump-dashboard-text) log in as SPLUNK_USER (default claude) and now take the
# password from SPLUNK_PASSWORD — it used to be hardcoded in each of them, which
# is why they refuse to start without it.

# render checks
node Splunk-App/tools/render-check.js [view=spark_dashboard] [waitMs=45000]  # no-results + pills + screenshot
node Splunk-App/tools/verify-dashboard.js        # screenshots → tools/out/
node Splunk-App/tools/dump-dashboard-text.js     # canvas text → tools/out/view-text.txt

# perf
node Splunk-App/perf/measure.js <queries.json> <label>
node Splunk-App/perf/live-capture.js <label> [seconds=90]   # run while a dashboard renders
```

## Fidelity notes (Splunk vs original)

- 5 s poll instead of 1 s push; per-panel rolling windows (10 m bases)
  instead of the original 300 s chart window at 1 Hz (3× the points).
- Engine "current value" tiles show 10 m averages (chained over the 10-min
  base); the original shows the latest sample.
- Hardware cards: the original renders 4 GPU cards; this instance exports 1
  GPU, so the dashboard shows GPU 0 (the generator is trivially extendable to
  `gpu1`–`gpu3`).
- GPU-events table shows the raw exported fields (JSON `detail` string), not
  the original's parsed rendering.
- Dark theme via the view's `theme="dark"` + explicit hex colors matching the
  React theme; the Splunk chrome (header/nav) stays light.
