# Upstream sync 2026-10 — conflicts and judgment calls

Branch `sync/upstream-2026-10`: `git merge origin/main` (through `6243f33`) into
fork `main` (`f19849c`). 41 upstream commits, 72 files. Direction: upstream's
structure wins where a mechanism is the same, and every fork feature survives.
Not pushed, and nothing goes upstream from here.

Verification at commit time:

- Rust: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`,
  `cargo test --locked` → 498 passed.
- Frontend: `npm run lint` clean, `npm run build` clean, `npx vitest run` →
  1114 passed, **16 skipped** (all 16 are the deferred conflict in §1).

---

## 1. The one real conflict: what "all models" renders

Two features were written for the same configuration and cannot both be the
default:

- **Upstream**: a page configured for all models renders **one combined figure**
  — sums over the engines that report the group, with an "N of M engines"
  coverage line. Backed by ADR-0004, `contributesGroup`,
  `groupIsReportedByAnyRunningEngine`, and 11 new integration tests.
- **Fork**: the same configuration renders **one row per engine**
  (`MultiEnginePanelBody` + `useEngineRows` + the `rows` branch in all six
  engine panels), so heterogeneous engines are read side by side instead of
  merged.

Only one can render a given panel. **The fork's row view stands** — decided by
the operator on 2026-10-29, because seeing where engines differ (prefill against
decode throughput, one engine's TPOT against another's) is the point of these
panels, and merging them into one figure hides exactly that. Upstream's aggregate
code stays and stays live elsewhere (panel identity, coverage strings, and every
panel pinned to one engine).

Consequences recorded rather than fixed:

| Deferred | Where |
| --- | --- |
| Upstream's combined-figure assertions (10 tests, one `describe`) | `frontend/src/__tests__/App.enginePanels.test.tsx` — `describe.skip('all models on engines that report different groups')` |
| Upstream's Ollama all-models "not reported" line (1 test) | same file, `it.skip` |
| Upstream's rule for **which** engine a multi-engine host should default to (5 tests) | `frontend/src/lib/dashboard/selection.test.ts` — `describe.skip('which engine a multi-engine host would prefer (deferred)')` |

The last one is the same conflict one level up: upstream names the one engine
worth looking at (running, reporting metrics), while the fork's host default on
a multi-engine host is the row view, so there is no single engine to prefer. The
preference itself is still in use everywhere it does not compete —
`defaultEngineEndpoint` drives single-engine hosts and every page configured to
name one engine.

The fix, if the combined reading is ever wanted as well: a per-panel switch
between *combined* and *per-engine rows*, which lets all 16 tests come back.
Until then those tests describe a rendering this product does not do.

Because the rows are now permanent rather than provisional, the fork's own
capability table (`engineCapabilities.ts`) was deleted with them: its three
remaining uses in `EngineLatencyPanel` and `EngineSloGoodputPanel` read the
wire's declared groups instead (`TtftPercentiles`, `QueueTime`), the same source
the single-engine panels and the cache row already used. A row's "this engine
does not report it" now comes from the adapter that would have had to fill it —
one source of truth for which engine shows what, instead of a hand-maintained
table that had already drifted from the Rust declarations.

## 2. Duplications removed (fork implementation deleted, upstream's kept)

| Fork mechanism that went away | Upstream mechanism that replaced it |
| --- | --- |
| `EngineAdapter::metrics_disabled()` + per-adapter state tracking | `metrics_off()` + `metrics_launch_flag()`; `EngineState::poll()` sets the fork's wire field `metrics_disabled` from them |
| `metric_groups: HashSet<MetricGroup>` **method** on every adapter | `metric_groups()` **trait method** returning a `BTreeSet` |
| `frontend/src/lib/engineCapabilities.ts`, deleted outright: its single-engine uses went in the merge and its last three (latency mode fallback, Queue tile, Goodput row gate) went with the row view | the wire's `metric_groups` + `reportedMetricGroups()` |
| `frontend/src/components/grid/panels/engineLabel.ts` (a wrapper over the fork's `engineLabelStore`) | upstream's richer `engineLabel` (mode, host+port, container name/id, pid, launch cmdline) |
| Fork's `EngineSnapshot.recent_requests` field ordering experiment | `recent_requests` at the end (the snapshot-key test pins the list) |
| Fork's `src/engines/llama_cpp.rs` | upstream's `src/engines/llamacpp.rs` (same adapter, plus shared-plumbing rewrite). Fork-only additions to that file are gone |

One consequence of the table going: what an Ollama row hides now follows
upstream's `ollama.rs`, which declares an empty group set, so its rows show the
counters it has and say "not reported" for the rest — including the KV tile the
table used to show.

## 3. Fork mechanisms upstream has no equivalent for (kept, side by side)

- **`EngineType::Basalt` + `basalt.rs`** — Basalt's `/metrics` has no `totals`
  block, so `BasaltAdapter` derives the token/duration counters monitor-side
  from its request FIFO, keyed by the dense request id.
- **`EngineType::Infernix` + `infernix.rs`** — upstream added no Infernix.
- **`engines/keys.rs`, `frontend/src/lib/engineKeys.ts`, the Settings → Engines
  key editor, `api_key_source`** — upstream ships no key store, so no dedupe was
  possible. Their plumbing went into upstream's `EngineHttp` (bearer + 401 →
  `AuthRequired`, upstream's single definition reused by all seven adapters) and
  into `detectors`' `api_keys: &HashMap<String, String>` parameter.
- **`engineLabelStore` + `ModelLabelEditor`** (rename an engine in the Engine
  panel) — upstream's `engineLabel` is a derived identity, not a rename store, so
  the store stays. It layers on top: the panel header shows the operator's name
  when one is set and upstream's derived identity otherwise; the tooltip keeps
  both.
- **`engines/request_log.rs`** — log-file tailing; `EngineType::Sglang` and
  `Ollama` added to the "no per-request log line" arm.
- **`GridPanel` engine selector / `EngineStatusStrip` / `MultiGpuPanelBody`
  `engineIconSrc`** — upstream renamed that helper `engineIconPath`;
  `engineIconSrc` survives as a one-line alias so the fork's GPU and strip code
  keeps its name.
- **`EngineSnapshot.api_key_source`, `metrics_disabled`, `recent_requests`** kept
  as wire fields; the snapshot-shape test now lists them next to upstream's.
- **`DASHBOARD_SCHEMA_VERSION = 3`** (fork) kept — upstream never bumped past 2,
  so the fork's documents already carry the `engines.endpoints` section.

## 4. Rust port notes (the work behind §3)

- Upstream's shared plumbing is now the only plumbing: `EngineHttp`,
  `CounterRate`, `sum_counted`, `pick_engine`, `gauge_after`,
  `latest_kv_gauge`, `scale_kvs`, spec-decode helpers, `warmup_skip_from_env`,
  `latest_request_timestamp`, `ModelResolver`, `model_info.rs`. `strata.rs`,
  `infernix.rs` and `basalt.rs` were repointed at it (they kept their own parsing,
  their own `supports_prometheus_metrics()` gate, and their own state).
- Upstream changed shapes the fork adapters read: `ParsedMetrics.gauges` is now
  label-series lists (`Infernix` sums them — its front publishes no labels, so
  summing is the identity today), `ModelInfo.metadata()` is a borrowed `Option`,
  `histogram::percentile` takes `&[f64]`.
- The fork's honest metric-group declarations were translated into upstream's 17
  groups: Strata and Basalt drop KV cache, queue time, batch size, preemptions,
  E2E mean and every percentile family; Infernix drops the ITL/TPOT families.
  Each has a tripwire test naming the dashboard tile each omission hides
  (Infernix's comment also records that its KV page carries no capacity, which
  upstream's SGLang precedent (#136) says is not a reason to drop `KvCache`).
- **`serde::Deserialize` was re-added** to `MetricGroup`, `LoadedModel` and
  `MetricsError`. Upstream dropped it (nothing server-side reads a snapshot), but
  the fork's `EngineSnapshot` derives `Deserialize` for snapshot replay, and
  `MetricGroup` travels inside it.
- `warmup.rs`: upstream's design wins — the trigger key became a
  `WarmupTrigger<'static str>` field on `WarmupTracker`, so Infernix's
  `C_TTFT_COUNT` is a `const &str`, not a `String`.
- `src/engines/detector.rs` is upstream's file with the fork's layers on top:
  per-process `api_key` + `log_file` capture merged first-writer per endpoint,
  Basalt's `--config` port read, the `is_dashboard_process` filter, the
  `/health.service` discriminator (Basalt publishes `"basalt"`, Strata
  `"strata"`, so a mis-typed fork is not filed as the wrong engine), and
  `DetectedEngine`'s hand-written redacting `Debug`. Two `SYNC-CONFLICT`
  comments record where upstream's inference deliberately differs from the
  fork's: Strata's bare `serve/server.py` argument is no longer a claiming
  signal, and engine classification follows upstream's binary-name /
  container-name inference rather than the fork's cmdline scanning.

## 5. Things a reviewer should re-check, not trust

- **Basalt totals are since-attach**, because Basalt publishes no lifetime
  counters; the request-id cursor dedupes repeats but a monitor restart resets
  them.
- `metric_groups: all()` remains on vLLM, SGLang, Ollama, llama.cpp (upstream's
  own test asserts each group appears in at least one engine's list, so
  narrowing them is not free), and on Infernix/Strata/Basalt where the fork
  could not prove a gap per scrape.
- `default_port` was added for Strata (8095), Basalt and Infernix (8080, shared
  with llama.cpp). Infernix keeps port 8080 rather than upstream's SGLang 8000
  because that is what it listens on here.
- Upstream's `test_server` test helper now covers the fork adapters' auth
  behaviour in some tests and not others; the fork's own `test_server`-shaped
  checks in `infernix.rs` / `basalt.rs` were ported, not rewritten.
- `frontend/src/types/metrics.ts` carries both `metrics_off` / `metrics_error`
  (upstream) and `metrics_disabled` / `recent_requests` / `api_key_source`
  (fork); `metric_groups` is `MetricGroup[]` and optional, which is why
  `reportedMetricGroups` falls back to all groups — a fixture that declares
  nothing is read as reporting everything, which is why
  `App.enginePanels.test.tsx`'s llama.cpp fixture now declares
  `LLAMA_CPP_GROUPS`.
