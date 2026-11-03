# ADR 0008: Remote engines report inference only, and finding them is opt-in

**Status:** accepted (2026-11)

## Context

Everything the detector knew about engines was local: process tables, the Docker
socket (`Docker::connect_with_local_defaults()`, `src/engines/detector.rs`), and
health probes of endpoints already named on the command line. An engine on
another machine was invisible until the operator restarted the dashboard with
`--engine-url`.

Two features were asked for. Monitoring engines elsewhere on the network, and
a way to find them without typing URLs. Both collide with facts this app cannot
argue with:

- GPU metrics come from NVML initialized in this process (`Nvml::init()`,
  `src/metrics/mod.rs`) and from `/proc` for host memory. There is no wire for
  them: `MetricsSnapshot` has no host concept, and `gpus[]` has no owner field.
- The server is unauthenticated and CORS-permissive (`CorsLayer::permissive()`,
  `src/server.rs`) and binds `0.0.0.0` by default. Anything reachable from a
  browser on the LAN is writable by anyone on the LAN.
- Detection over HTTP is weaker than detection locally. llama.cpp, Strata,
  Basalt and Infernix are currently separable because a process name or an image
  tag is available; over the wire, vLLM, Infernix and any OpenAI-compatible
  server all answer `GET /health` with `200`.

## Decision

**1. A remote engine contributes inference statistics and nothing else.**

No agent is shipped to remote hosts, no `/metrics` shim is exposed by this app,
and no second protocol is invented. GPU, CPU and host panels stay what they
have always been: this machine, read by this process. An operator who wants the
GPUs of another host installs the dashboard there — which is one binary and
already how the app is deployed.

The Engines pane says this in its copy rather than leaving it implied, because a
monitored remote engine otherwise looks like a local one in every other row.

**2. Endpoints can be adopted at runtime, and adoption has exactly one path.**

`src/engines/endpoints.rs` mirrors `<state-dir>/engine-endpoints.json`
(`AdoptedEndpoints`, `SharedAdoptedEndpoints`). `seed_adopted()` runs on every
detection tick in `src/engines/mod.rs` and inserts an adapter for an adopted
endpoint that local detection did not find — so a save is watched on the next
tick, with no restart, and a locally detected engine still wins over its own
adoption.

The wire representation is an optional `engine_type` on the existing
`engines.endpoints[]` entry: an entry with a type is monitored, an entry with
only a key is a parked credential. `DASHBOARD_SCHEMA_VERSION` went 5 → 6 for
that additive change with an identity migration, per the project rule that every
shape change bumps it. The section is stripped from stored documents and lives
host-wide beside `engine-keys.json`, consistent with ADR 0002 and ADR 0006.

**3. Discovery is opt-in, target-listed, GET-only, and proposes.**

`src/engines/lanscan.rs` sweeps only when an operator has switched it on **and**
named targets. There is no default CIDR, no local-subnet guess. An address cap
(`MAX_TARGET_ADDRESSES`, 1024), a probe cap, a 700 ms timeout and a
32-way concurrency bound are all constants, and a target wider than the cap is
refused by name rather than truncated. Only read-only routes are requested —
`/health`, `/metrics`, `/model_info`, `/api/version`, `/v1/models`. Response
bodies are read through a byte cap and are never stored, because some engines
answer `/health` with configuration.

Findings are proposals: `Monitoring` a finding performs the same document save
the Engines pane performs for a hand-typed URL. Nothing in the scanner writes an
adoption, and the sweep task exists from startup but sends nothing while off.

The Settings pane states the trade before the switch: because this server has no
login, "opt-in" means opt-in by whoever can reach the page. Enabling is a
two-click action that first shows what a sweep will do.

## Alternatives considered

- **A small agent, or this app in `--export-only` mode, on every GPU host.**
  Rejected: it is a second deployment story, a second trust boundary, and a
  protocol with no upstream counterpart — for a fact the operator can already
  get by installing the one-binary app they already know.
- **Have the dashboard expose `/metrics` and scrape itself remotely.**
  Rejected: it makes a monitoring box a dependency of other hosts' dashboards and
  invents an unauthenticated federation surface on a server with no auth.
- **A startup flag gating discovery, with Settings editing only the target list.**
  Not chosen: the switch is one the operator should be able to flip when they
  need it, and the target list plus the caps do the bounding. Accepted trade-off:
  an unauthenticated dashboard lets anyone on the network reach this control — so
  the copy says it out loud. Revisit this if the app ever grows authentication,
  or if a deployment is ever exposed beyond a trusted network.
- **Identify an unnamed OpenAI-compatible server as vLLM.**
  Rejected: adopting the wrong adapter produces exactly the failure ADR 0006
  documents — a Running engine with no metrics. An unproven finding is reported
  with `engine_type: null` and the operator names it.

## Consequences

- Two engines on one host and one engine on two hosts now look different in the
  UI, by design: `frontend/src/lib/engineEndpoints.ts` owns host extraction,
  loopback recognition, and the row-state vocabulary, and host labels appear only
  when `enginesSpanMultipleHosts()` says something is elsewhere.
- A stale adopted URL keeps a Stopped row until it is un-adopted: adoption is a
  permanent statement of intent, not a cache entry with a TTL.
- `MetricsSnapshot` still has no host field. If remote GPU metrics are ever
  wanted, the honest route is a real, authenticated federation protocol — decided
  afresh, not bolted onto the endpoint string.
- Discovery is off on a fresh install, and a fresh install sends no unsolicited
  requests to any host.
