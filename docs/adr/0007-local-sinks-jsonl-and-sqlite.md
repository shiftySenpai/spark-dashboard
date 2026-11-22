# ADR 0007: Local sinks — a 24-hour SQLite metrics store and a JSONL event file

**Status:** proposed (2026-11)

## Context

The app keeps no history. Metrics live in RAM, the HEC exporter (ADR 0005) is the
only durable path, and when HEC is unreachable samples are dropped on purpose —
`enter_down()` (`src/hec.rs:1014`) clears the in-RAM backlog, and ADR 0005 records
"the outage is a hole, by design" and lists a disk spool as a rejected alternative.

An operator of a single-box inference host wants two things that do not need a
Splunk instance: a look backwards when they were not watching ("what did GPU 2 do
at 03:00"), and a local artifact to grep or forward. Both are answerable with one
day of local data. Upstream stores nothing locally by default and this stays true:
the feature ships dark.

The design was settled by 34 questions answered 2026-10-30/11-01. The two answers
that decided the shape of this ADR were "keep this super simple — by default there
is no logging, just like the original upstream" and the removal of the HEC-versus-
local-cache question from the scope entirely.

## Decision

**Two independent sinks, both off by default: a JSONL event file and a SQLite
store holding the last 24 hours of metric samples. Both are enabled from the
Settings dialog, both keep their settings in `<state-dir>/sinks.json` (mode
`0600`), and neither one interacts with the HEC exporter.**

### 1. The two sinks do not know about each other

- The store is **not** a delivery queue. There is no `shipped` marker, no replay
  into HEC, and no backfill after an outage.
- ADR 0005 is **unamended**. `enter_down()` keeps clearing the backlog; the
  `Down` row of the state table and the README's "drops while down" wording stay.
- An operator who enables only the local sink gets 24 hours of local history and
  nothing in Splunk. One who enables both gets the same samples twice, through two
  paths, each with its own retention. That duplication is the point: the
  alternative was one mechanism carrying queue semantics — a dropped-batch marker
  for 401/403/400, an "N ticks expired unshipped" counter so a green light cannot
  lie, and a license spike at the hour Splunk returns — and its operator-visible
  failure modes were worse than storing a row twice.

### 2. What the store holds

Every metric series the dashboard already puts on the HEC wire, **except**
`disk.*_bytes_per_sec` and `network.*_bytes_per_sec`, plus every metric group
every detected engine reports.

There is deliberately no second field list. The series set is derived from the
same flattening that `build_metric_events` (`src/hec.rs`) performs, and engine
series follow ADR 0004 — an engine that starts declaring a new group adds series
here with no change to this module. One source of truth, one place to be wrong.

Schema: a `series(id INTEGER PRIMARY KEY, key TEXT UNIQUE)` dictionary plus
`samples(ts INTEGER, series_id INTEGER, value REAL, PRIMARY KEY(series_id, ts))`,
WAL mode, in the state dir next to `hec.json` and `engine-keys.json`.

Priced at 1 s cadence on the reference host (3 GPUs, 2 engines, ~35 live series):
**≈155–250 MB per day.** Six full-field engines exceed 1 GB/day; that is what the
cap in §3 is for, not a reason to exclude engine series — the history panel
(§5) groups by engine, and host-only storage cannot answer a per-engine question.

### 3. Retention — whichever limit bites first

- **Age**: default 24 h, editable 1–168 h in the dialog. A `DELETE` older than the
  horizon, run from the same tick loop the HEC exporter already lives in.
- **Size**: `--store-max-bytes` / `SPARK_DASHBOARD_STORE_MAX_BYTES`, default 1 GB.
  Oldest series-ticks deleted first until under the cap.
- **Free-disk floor**: `--store-min-free-bytes`, default 5 GB. Below it the store
  stops writing and the status says why; it never stops the dashboard.
- SQLite does **not** shrink the file on `DELETE`; it holds its high-water mark and
  reuses pages. The dialog says so — `--store-max-bytes` is the file's ceiling, and
  bytes return to the OS only on a `VACUUM`. Discovered during a disk-full instead
  of in a hint box, this looks like a leak.
- Switching a sink off **stops the writes and keeps the file open**. What is stored
  is still there, so the status keeps reporting its real row count and size; a
  handle dropped on a disable would report `0 samples`, which an operator reads as
  "my history is gone" rather than "the sink is off". The cost is one open
  descriptor and a `-wal` that survives until exit.

Byte caps and file paths are **flags/env only**. `PUT /api/dashboard` is
unauthenticated (ADR 0003), so a cap the caller can set is not a cap.

### 4. Where the settings live

`<state-dir>/sinks.json`, server-parsed, mode `0600`, atomic write — the ceremony
of `load_shared_hec` / `save_shared_hec` (`src/hec.rs:251,261`). Like the HEC token
and `engine-keys.json` (ADR 0006), the dashboard document is the **transport** and
not the storage: `GET /api/dashboard` projects the section back for the dialog,
`PUT` strips it into `sinks.json`, everything outside that one named path stays
byte-identical. That is ADR 0002's third named exception, after those two.

Two rules the implementation settled, both inherited from the HEC path:

- **Absence is the disabled spelling.** With both sinks off the served document
  carries no `logging` section at all rather than a section of `false`s, which is
  what keeps the server's byte-identical round-trip promise (`server::tests`) true
  for the overwhelmingly common instance that logs nothing. Turning both off from
  the dialog *does* write the section with both flags false — the server's write
  path reads that as an answer, where silence would leave the previous settings
  running. There is therefore no `clear_sinks_config`: disabling is a save, not a
  delete.
- **Retention defaults to 24 h even when the file is absent.** Clamping runs on
  the absent-file default too, so a derived `Default` (0 hours) would clamp to the
  one-hour floor and every fresh instance would tell its operator it keeps an hour
  of history. `SinksConfig::default()` is written out for that reason.

`DASHBOARD_SCHEMA_VERSION` goes **4 → 5** with a migration and a version test,
because the dialog gains a section and the panel type in §5. No sink *state* is
mirrored into the document — status extends `/api/export-status` (the route is
nested under `/api`, `src/server.rs:76`) with a local-sink block.

The JSONL file holds the events the HEC event path also sends: GPU throttle and
power-cap events, and the startup/model-identity events
(`build_gpu_event` / `build_startup_event` / `build_engine_model_event`,
`src/hec.rs:674,789,695`). Throttle and power-cap events re-assert every tick, so
they are **deduplicated in the producer** against the last emitted
`(gpu_index, event_type, detail)` — the one change that shrinks the local file and
the Splunk index at the same time. Engine log lines stay out of this file:
`--enable-log-viewer` and the `spark_dashboard_engine_log` HEC path are unchanged.
Rotation: `--events-file-max-mb` (default 50) × 5 generations, gzip on rotation,
mode `0600`.

### 5. The read path

`GET /api/history?metric=&scope=&range=&bucket=&agg=` (HTTP, not the WebSocket —
ADR 0001 keeps control-plane traffic off the metrics firehose), plus
`GET /api/history/metrics` for the names the store actually holds, and a new
optional **History** panel an operator adds to a page like any other panel.

The series vocabulary is the HEC flattening, not a second naming scheme:
`src/sinks/store.rs` asks `hec::build_metric_events` what a snapshot contains.
GPU metrics keep their device in the name — `gpu0.utilization_pct` becomes
metric `gpu.utilization_pct` with scope `gpu0`. Engine metrics arrive on per-engine
events as bare names with the engine in the `inference_engine` field (amended
2026-11-22 — the wire used to carry the type in the name); the store prefixes
them `engine.` (`engine.req_running`) and scopes them by endpoint, because two
engines can serve the same model and the endpoint is what distinguishes them.
`scope` is a comma list; empty means every scope that has series, which is how
"one line per GPU" and "one line per engine" are the same request. A new adapter
field becomes a stored series with no frontend change, and the store's series list
cannot drift from the exporter's.

Ranges 15 m / 1 h / 6 h / 24 h; aggregations **min / max / avg / median**; grouping
by GPU and by engine. Stored data stays raw at 1 s and bucketing happens **at read
time**, because 24 hours is 86,400 points per series and no canvas should draw
that; the panel labels the bucket size it drew, since an unlabelled 1-minute
average shown across a 24-hour axis is how a power-cap excursion disappears.

Median is affordable only because the data is raw: SQLite has no median function,
and a window-function median over an 86,400-row scan is worse than sorting. The
handler reads each bucket's values to bucket them anyway, so all four aggregations
are computed in one pass in Rust, and the sort is over one bucket's worth of
samples (60 values for a minute bucket). Two consequences:

- The median is **per bucket**, so a plotted point is "the median of its bucket",
  not "the median of the range". Those are different questions and the panel
  labels both halves of the answer together — `median · 1 min` — so a chart cannot
  be read as the other one.
- Median is the 50th percentile, so it ships; **p95/p99 do not**. The earlier
  objection to percentiles was that they cannot be rolled up from stored
  aggregates, and there are no stored aggregates here. If p95/p99 are ever wanted
  the read path already has the raw rows, so it is a picker entry rather than a
  schema change.

### 6. The build

`rusqlite` with `bundled`, **no cargo feature gate**. This is the first C toolchain
dependency in a 14-dependency pure-Rust tree, and `cargo install spark-dashboard`
is the README's first install command. It is accepted because Rust on Linux already
requires `cc` as its linker driver plus libc headers before any `cargo install`
works, because the Docker builder (`rust:1.97-slim`) and CI (`ubuntu-latest`)
already carry gcc, because the runtime base is already `distroless/cc-debian13`,
and because a `local-store` feature would mean `#[cfg]` guards through the whole
store module plus a permanent CI job compiling `--no-default-features` — machinery
that mostly protects a case that does not exist. The README gains a prerequisites
line naming the C compiler.

## Rejected alternatives

- **Tiered downsampling ladder** (1 s/1 d, 10 s/7 d, 1 min/30 d, …) and the
  aggregate contract it needs (`count/min/max/sum` per bucket, weighted rate means,
  t-digest sketches for percentiles). Deleted when the requirement became 24 hours:
  with raw retained, avg/min/max are query-time arithmetic.
- **Month-scale reports** — cannot exist under a 24 h horizon, and reading raw for
  a month costs ~8 GB against 134 MB of 1-minute aggregates.
- **Store-as-delivery-queue / spool-on-down** — see §1. Removed by operator
  decision; the ADR 0005 rejection of a disk spool stands.
- **`redb` / `sled`** (pure Rust, no C) — no SQL, so the time index, the group-bys
  and the compaction are ours to hand-write forever. That is the mini-TSDB upstream
  warned about.
- **DuckDB** — excellent at this query shape, but a C++ embed that breaks
  `cargo install` and the distroless image.
- **A `local-store` cargo feature** — see §6.
- **Storing engine series only while HEC is down** — the exporter only learns it is
  down after the first failed POST, so one second per outage is lost permanently,
  and the steady-state saving did not pay for that asymmetry.
- **A user-configurable downsample interval** — a bucket size is a property of data
  already written; changing it leaves every chart mixing two resolutions.

## Consequences

- A new state file to back up; deleting `sinks.json` turns both sinks off, and
  `<state-dir>/*.sqlite*` is where the history actually lives.
- The state directory now sees a write every second. On a box with the state dir on
  an SD card or eMMC, that is wear — the age/cap/floor settings are the mitigation
  an operator has.
- Producer-side event dedup changes HEC event volume on existing deployments
  (down, ~18 MB/day on the reference host). Anyone with a Splunk alert counting
  throttle events per minute sees a step change; it is a `fix(hec)` note, not a
  silent side effect.
- The store follows ADR 0004, so a new engine adapter needs no change here — and
  an engine that reports 35 fields costs 173–254 MB/day with no code saying so.
- Disk I/O and network series are stored by HEC but not by SQLite, forever, per
  operator decision. A question about a saturated NIC will be answered from Splunk.

## Tests

- **Rust**: `sinks.json` is `0600` and round-trips; document surgery leaves every
  other byte identical and the section never reaches disk; retention deletes by age
  and by cap independently; below the free-disk floor nothing is written and status
  says why; event dedup suppresses a repeating throttle tuple but not a changed
  `detail`; history bucketing returns correct min/max/avg/median over a synthetic
  series, including the even-count median (mean of the two middle values) and a
  one-sample bucket; a sample sitting exactly on a bucket boundary lands in one
  bucket, not two; a range with no samples returns an empty result, not a zero.
- **Frontend**: `DASHBOARD_SCHEMA_VERSION` 4 → 5 migration test; the sinks pane
  toggles each sink independently and reloads its own state; the History panel
  renders a bucketed series, labels the aggregation and the bucket size together,
  offers all four aggregations, and shows an honest empty
  state when the store is off.
