# Engine API keys: what each engine reveals with and without one

An engine's API key protects exactly one thing spark-dashboard cares about: **the
engine's own metrics payload**. Presence never needs a key, and on three of the
four supported engines the model name is available without one. The key is not a
switch that turns an engine on for the dashboard — it is per-route, per-engine,
and in one case (llama.cpp) it gates the only route the panels actually need.

This page is the reference for which route needs what, what the dashboard shows
in each case, and how a key reaches the dashboard. Design rationale for where
keys are stored lives in [ADR 0006](adr/0006-engine-api-keys.md); setup for the
Splunk side lives in [splunk-hec-setup.md](splunk-hec-setup.md).

## The three states a route can be in

| term | meaning | response without a key |
| --- | --- | --- |
| **open** | anyone asking is served | `200` |
| **gated** | needs `Authorization: Bearer <key>` it recognises | `401` (occasionally `403`) |
| **absent** | the route does not exist on this server | `404` |

Gating is decided by how the engine was **launched**, not by the dashboard:
start the same engine without `--api-key` and every route is open. "Gated"
therefore describes an endpoint on a running instance, which is why keys are
stored per endpoint URL rather than per engine type.

Real transcript from a Strata front serving with a key:

```
GET :18500/health                       → 200  {"status":"ok","max_context":262144,"model":"qwen3.8…"}   open
GET :18500/metrics                      → 401  {"error":{"type":"authentication_error",
                                                       "message":"missing or wrong API key"}}            gated
GET :18500/metrics   Authorization: Bearer <engine key>
                                      → 200  {"engine":{"model":"qwen3.8-flash-next-nvfp4-nvfp4",…}}     gated, satisfied

GET :47832/metrics   Authorization: Bearer <router token>
                                      → 404  Not found                                                  absent
```

## Per-engine matrix

"Keyed" below means the engine was launched with an API key configured.

| engine | `/health` | `/v1/models` | `/metrics` | other routes | evidence |
| --- | --- | --- | --- | --- | --- |
| **vLLM** | open | **gated** | open | `--api-key` guards only the `/v1`, `/v2`, `/inference`, `/cohere` prefixes; `/invocations`, `/tokenize`, `/metrics` answer unauthenticated | upstream docs [^vllm] |
| **llama.cpp** | open | open | **gated** | `/slots` and `/props` **gated** when a key is set | upstream [^llama] |
| **SGLang** | open | **gated** | open | `/health*`, `/ready*`, `/metrics*` always open; `--admin-api-key` protects admin routes | upstream [^sglang] |
| **Strata** (engine front) | open | **gated** | **gated** | — | **measured on this host** [^measured] |
| **Basalt** (engine front, a Strata fork) | open | **gated** | **gated** | `/props`, `/slots`, `/status`, `/v1/status` gated; no `/metrics/prometheus` | read from source on this host (`serve/handler.py`), not measured with a key |
| **rustingstrata** (Strata's Rust server) | open | **gated** | **gated** (its JSON is `/api/stats`; `/metrics` is Prometheus text) | its `--api-key` defaults to `$STRATA_API_KEY`, which the dashboard reads off the server's own launch | **measured on this host** [^measured] |
| **Infernix** | unknown — no public auth docs | — | — | — | not verified |

Two consequences worth internalising:

- **The split runs in opposite directions.** vLLM hides the name but gives the
  metrics; llama.cpp gives the name but hides the metrics; Strata hides both.
  Three engines, three different degradations from the same missing secret.
- **It is not all-or-nothing**, and the upstream trend is only partly toward it:
  [vLLM PR #59892](https://github.com/vllm-project/vllm/pull/59892) proposes
  deny-by-default with a liveness allowlist (`/health`, `/ping`, `/load`,
  `/version`), which would make `/metrics` gated on vLLM too.

### Every type the build knows

`EngineType` is `Vllm | Sglang | Ollama | LlamaCpp | Strata | Infernix | Basalt`
(`src/engines/mod.rs`). SGLang and Ollama arrived with the October upstream
sync, so every engine type the dashboard can draw is also one it can
authenticate: each adapter takes the same optional bearer token, and
`/health`-class routes stay open on every one of them. Every adapter now sends
the same `Authorization: Bearer` through the shared `EngineHttp` helper; the
fork's one deviation — llama.cpp's `x-api-key` header — went with upstream's
`llamacpp.rs`. If a llama.cpp build turns out to want only `x-api-key`, that is
a header change in `common.rs`, not per adapter.

### Strata desktop: two ports, only one is monitorable

The desktop app starts its own Node router *and* an engine front:

| | desktop router | engine front |
| --- | --- | --- |
| process | `node …/Strata/host/server/index.mjs` | `python -m serve.server --engine strata --config <uuid>.json --port <n>` |
| `/health` | **404** | 200 |
| `/metrics` | **404** (route absent) | gated, then 200 |
| `/v1/models` | its own token | engine key |

The router's token is a **client** credential for inference; it can never feed
the dashboard, because that port serves no metrics at all. The dashboard must use
the engine front — which is what process detection finds, since only the front's
argv carries `--engine strata` and `--port`.

## What the dashboard shows, with and without a key

| dashboard content | source | needs the engine key |
| --- | --- | --- |
| GPU, CPU, memory, disk, network, hostname | NVML + `/sys`, no HTTP | never |
| engine present, `Running` / `Loading` | `/health` | no — open on every supported engine |
| model name | `/v1/models`, falling back to the launch command line (vLLM also consults the HuggingFace API) | vLLM / Strata / SGLang yes · llama.cpp no. Worst case is a less precise label |
| **engine metrics** (throughput, KV cache, latency, queue, spec decode) | `/metrics` | **the only load-bearing use** · llama.cpp + Strata yes · vLLM + SGLang no |
| llama.cpp slots / per-request rows | `/slots` | yes on llama.cpp |
| engine log lines | `docker logs` / log tail | no engine key |

How each degradation appears on the row, by wire field:

| what you see | fields | means |
| --- | --- | --- |
| `Running`, metrics, model name | all populated | working |
| `Running`, no metrics, `model_metadata_error: "AuthRequired"` | `/v1/models` 401'd | the key is missing or wrong, and the engine said so |
| `Running`, no metrics, no `model_metadata_error` | `/metrics` 401'd but `/v1/models` is open | **the llama.cpp case** — the refusal is real but nothing reports it yet |
| `Running`, `metrics_disabled: true` | `/metrics` answered 501 | engine started without metrics enabled (e.g. `llama-server` without `--metrics`). No key will help |
| engine absent entirely | — | `/health` did not answer: not running, wrong port, or health itself is gated |

That last row is the structural limit: the detection gate is an **unauthenticated**
`GET /health` requiring `2xx` (`probe_engine`, `src/engines/detector.rs:1019`), so
"needs a key" and "not running" are the same event at detection time. It works
today only because every supported engine deliberately keeps `/health` open for
container probes.

## Verifying a key

`POST /api/engine-key/test` with `{"endpoint": "…", "api_key": "…"}` answers two
verdicts, because they are two facts — the Settings dialog's **Test** button
drives it, and an empty or still-masked `api_key` means "test what is stored":

```json
{ "auth": "ok", "metrics": "ok" }
```

| code | `auth` | `metrics` |
| --- | --- | --- |
| the engine took the key | `ok` | `ok` / `rejected` / `not-found` / `unreachable` |
| refused (`401`/`403`) | `rejected` | `skipped` |
| no route to test a key against | `not-found` | `skipped` |
| nothing answered | `unreachable` | `skipped` |
| nothing typed and nothing stored | `no-key` | `skipped` |

`/v1/models` is probed first; if that route is absent the key is judged on
`/metrics`, so an engine that gates only its metrics still gets a verdict.

The same probe by hand:

```bash
E=http://127.0.0.1:18500; K=<engine key>
for p in health v1/models metrics; do
  printf '%-12s anon=%s keyed=%s\n' "$p" \
    "$(curl -s -o /dev/null -w '%{http_code}' $E/$p)" \
    "$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $K" $E/$p)"
done
```

## Where a key comes from

Evaluated fresh on every detection tick, first match wins
(`resolve_api_key`, `src/engines/mod.rs`):

1. **`document`** — saved in Settings → Engines, on the host at
   `<state-dir>/engine-keys.json` (mode `0600`).
2. **`operator`** — `--engine-api-key` paired by index with `--engine-url`, or
   the global `--provider-api-key` / `SPARK_DASHBOARD_PROVIDER_API_KEY` fallback.
3. **`discovered`** — read off the engine's own launch: its `--api-key` flag, or
   the JSON named by `--config` (`api_key`, string or array, `"none"` ignored).

The source is reported on every snapshot as `api_key_source` and labelled in the
dialog ("Saved here" / "From a start-up flag" / "Read from the engine's own
configuration"), so a key the operator never typed is never implied to be theirs.

**A credential the engine has refused does not keep its place.** Priority is
intent, and intent was wrong in one case: a wrong key saved in the dialog
outranked the working key discovered from the engine's own launch, permanently
and silently — the dashboard showed `Running` with no metrics while discovery kept
finding the real key. So when `/v1/models` answers `401`, the token that got
refused is remembered and the ladder falls through to the next candidate, logging
once per change:

```
WARN spark_dashboard::engines: Engine at http://127.0.0.1:18500 refused the API
     key it was saved with; polling with Some(Discovered) instead
```

Editing or deleting the saved key is the reset; a lone wrong key is still used
(with its honest "Saved here" label) when nothing else exists. Convergence is up
to two detection ticks. **Limit:** the refusal signal is the model route, so an
engine whose `/v1/models` is open but `/metrics` gated — llama.cpp, the most
common case — does not self-heal yet; the Test button shows `ok` plus
`metrics: rejected` for it.

## Getting a key to the dashboard, per engine

| engine | with a key configured, what to do |
| --- | --- |
| **vLLM** | often nothing: `/metrics` is open, so metrics arrive keyless. Add a key only for the model name. A `--api-key` on its command line is discovered when the dashboard runs as a user that can read that process |
| **llama.cpp** | a key is required for metrics. `--api-key` on the command line is discovered; the server must also be started with `--metrics` or the row reports `metrics_disabled` |
| **Strata** | discovery reads the per-launch config JSON named by `--config`. That file is mode `0600` in the engine user's home, so **this only works when the dashboard runs as that same user**. For a service account, launch the front with `--api-key <key>` instead: `/proc/<pid>/cmdline` is world-readable, `~/.strata/**.json` is not. Both the port and the key change every launch, so a hand-saved key is stale the next time Strata starts |
| **Infernix** | `--api-key` on the command line is discovered (process path only) |
| **Basalt** | `--api-key` on the command line is discovered, and that is the **only** place it can live: Basalt's config loader refuses an api key in the JSON (`serve/config.py`), so unlike Strata there is no file to read the secret from. Its *port* is in that file (`server.port`), which detection reads separately — without it a Basalt on a non-default port lands on 8080, llama-server's default, and is simply not found |
| **SGLang** | not detected at all |

### Containers

Three known gaps, all verified in the code:

1. Docker-discovered candidates are created with `api_key: None`
   (`src/engines/detector.rs`, `detect_docker_engines`).
2. Nothing reads a container's environment — no `Config.Env` parse — so a key in
   `environment:` or `-e VLLM_API_KEY=…` in a compose file is never looked at,
   even though the detector already queries Docker.
3. `merge_docker_candidates` keys on the exact endpoint string and copies only
   deployment mode, model hint and PIDs. With host networking or matching port
   mappings the process-derived entry (which *does* carry a key found in the
   container's argv) and the Docker entry agree, and the key survives. With bridge
   networking and a rewritten port (`-p 8001:8000`) they are two entries: the
   keyed one fails its probe and is dropped, leaving the keyless one.

Use the explicit path for containers today: `--engine-url` + `--engine-api-key`,
or Settings → Engines → *add another endpoint*, which also lets you verify before
saving. For remote engines the same applies — discovery only ever sees processes
on this host.

## Security notes

- Keys never live in the dashboard document. `GET /api/dashboard` projects the
  stored key back masked (`…abcd`), saving that mask means "keep it", removing the
  entry revokes it, and the bytes on disk hold no key at all.
- A stored key is sent to exactly one URL: the endpoint it is stored under.
- `<state-dir>/engine-keys.json` is what to back up, and deleting it revokes
  everything at once.
- **The dashboard's own HTTP API is unauthenticated** (permissive CORS, no auth).
  The verify route will probe whatever endpoint a caller names, with a key that
  caller supplies — and with the stored key for that exact endpoint if they send a
  mask. Treat the port as a trusted network, as with any unauthenticated dashboard.
- Unauthenticated `/metrics` is an information leak, not a convenience: vLLM and
  SGLang expose model names, request rates and KV pressure to anyone who can
  reach the port. Worth knowing before you publish it.

## Where the docs overstate the code

Written from the current tree, and two claims in existing docs are not true of it:

- [ADR 0006](adr/0006-engine-api-keys.md) and README §"Engine API keys" both say a
  discovered key is used only "when that key matches the `api_key` the engine's
  own `/health` reports". **No such comparison exists.** `probe_engine` checks
  only `status().is_success()` and never reads the body; `parse_api_key_from_args`
  returns whatever the flag or config holds. The only `api_key` string near
  `/health` in the tree is an axum stub fixture in `src/engines/strata.rs:585`.
- ADR 0006 also promises "same user only (`symlink_metadata` first), regular
  file". **Neither check is implemented** — no `symlink_metadata` in
  `src/engines/detector.rs`. File permissions happen to provide the same effect
  today, which is not the same as the stated rule.
- README says vLLM started with `--api-key` "require[s] Bearer for everything
  else". vLLM guards only four path prefixes; `/metrics` stays open.

Each should become either an implementation or a corrected sentence.

## Sources

- [^vllm]: vLLM security and serve docs — `--api-key` guards `/v1`, `/v2`,
  `/inference`, `/cohere` only:
  <https://docs.vllm.ai/en/stable/usage/security/>,
  <https://docs.vllm.ai/en/stable/cli/serve/> (retrieved 2026-10-28).
  Deny-by-default proposal: <https://github.com/vllm-project/vllm/pull/59892>.
- [^llama]: llama.cpp public-endpoint allowlist (`/health`, `/v1/health`,
  `/models`, `/v1/models`, UI assets) —
  <https://github.com/ggml-org/llama.cpp/issues/22474>; "If an API key is set, all
  endpoints (including `/slots` and `/props`) require a correct API key. Note: Only
  `/health` and `/models` are always publicly accessible" —
  <https://github.com/ggml-org/llama.cpp/pull/9776> (retrieved 2026-10-28).
- [^sglang]: SGLang's auth middleware (`python/sglang/srt/utils/auth.py`) keeps
  `/health*`, `/ready*`, `/metrics*` and every OPTIONS request public, requires
  `api_key` for everything else, and uses a separate `--admin-api-key` for admin
  routes (repository tree as indexed 2026-10-28). An earlier report of `/health`
  401'ing behind a configured key was closed as completed:
  <https://github.com/sgl-project/sglang/issues/901>.
- [^measured]: Strata rows above measured on the host this repo is developed on
  (2026-10-28): engine front `/health` 200 anonymous, `/metrics` 401 anonymous and
  200 with the front's own key, desktop router `/metrics` 404 with any token.
  llama.cpp, vLLM, SGLang and Infernix rows are **documented, not measured here** —
  none of them is installed on that host.
