# Spark Dashboard

Real-time hardware and LLM inference monitoring for Linux systems with NVIDIA,
AMD, or Intel GPUs. Developed and tested on the NVIDIA DGX Spark, but works on
any Linux host with NVIDIA drivers — discrete-GPU workstations, DGX boxes,
cloud VMs — and sees AMD (amdgpu) and Intel (xe/i915) cards too, each rendered
with its vendor's mark and colour (see [Supported GPU vendors](#supported-gpu-vendors)).
A Rust backend collects GPU, CPU, memory, disk, and network metrics alongside
statistics from seven inference engines — vLLM, SGLang, llama.cpp, Strata, its
fork Basalt, Infernix and Ollama — and streams them over WebSocket to a React
frontend. The same snapshots export to Splunk over HEC, and the repo ships a
Splunk app with two Dashboard Studio dashboards built for that data
([`Splunk-App/`](./Splunk-App/README.md)).

![Stack](https://img.shields.io/badge/Rust-Axum-orange) ![Stack](https://img.shields.io/badge/React_19-TypeScript-blue) ![Stack](https://img.shields.io/badge/Tailwind_CSS_4-06B6D4) ![Stack](https://img.shields.io/badge/Vite_8-646CFF) ![License](https://img.shields.io/badge/license-MIT-green)

![Spark Dashboard](./docs/spark-dashboard-demo-0-14-0.gif)

## Quick Start

### Install on your Linux host

Always from a clone of this repo — there is no crates.io crate, and the
`spark-dashboard` name there belongs to a different project (requires Rust
1.95+, a C compiler, Node 20+, and NVIDIA drivers):

```bash
git clone https://github.com/shiftySenpai/spark-dashboard.git
cd spark-dashboard
./deploy/host/install.sh   # builds frontend + binary, then installs the systemd service
systemctl status spark-dashboard
```

The dashboard is now served on port 3000 (override
with `SPARK_DASHBOARD_PORT` or `--port`). See [Install on your Linux host](#install-on-your-linux-host-1)
for the full guide, config overrides, and uninstall.

### Run with Docker

Prefer containers? No prebuilt image is published, so build it from the
checkout (needs the
[NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html)):

```bash
git clone https://github.com/shiftySenpai/spark-dashboard.git
cd spark-dashboard
cp deploy/docker/.env.docker.example .env
# set DOCKER_GID to your host's docker group: getent group docker | cut -d: -f3
docker compose -f deploy/docker/docker-compose.yml up -d --build
```

Compose wires host networking, GPU passthrough, the Docker socket mount, and a
named volume for saved dashboards. With plain `docker run` you wire those
yourself:

```bash
docker build -f deploy/docker/Dockerfile -t spark-dashboard:local .
docker run --rm --gpus all --pid=host --network host \
  -v /var/run/docker.sock:/var/run/docker.sock:ro \
  -v spark-dashboard-state:/var/lib/spark-dashboard \
  --group-add "$(getent group docker | cut -d: -f3)" \
  spark-dashboard:local
```

`--group-add` puts the container in the host's `docker` group so it can read the
mounted socket and discover vLLM **containers**. Skip it (or get the GID wrong)
and engine discovery silently falls back to host processes only — containerized
engines won't appear. The named volume keeps saved dashboards across container
replacement; without it they die with the container.

See [`deploy/docker/docker.md`](./deploy/docker/docker.md) for networking modes, GPU
passthrough, env vars, and troubleshooting.

### Develop locally

```bash
git clone https://github.com/shiftySenpai/spark-dashboard.git
cd spark-dashboard
cp dev/.env.example .env           # edit with your remote host's user/host
./dev/dev.sh
```

Open `http://localhost:5173` in your browser. See [`dev/README.md`](./dev/README.md)
for details on what each script does.

## Features

**Hardware Monitoring** (1s polling via NVML, amdgpu sysfs, sysinfo, procfs)
- GPU utilization, temperature, power draw, clock frequencies, fan speed, PCIe throughput
- GPU event detection — thermal throttling, hardware slowdown, power brake
- CPU aggregate and per-core utilization with heatmap
- Memory breakdown — CPU RAM and GPU VRAM separately on discrete-GPU hosts,
  or a single unified pool on systems where CPU and GPU share memory
  (e.g. DGX Spark GB10, GH200)
- Disk and network I/O throughput

**LLM Engine Monitoring** (vLLM, SGLang, llama.cpp and Infernix from their
Prometheus `/metrics`; Strata and its fork Basalt from their own JSON
`/metrics`, and rustingstrata — Strata's Rust server — from its `/api/stats`;
Ollama status and loaded models only) — what each engine needs
to emit metrics is in [Supported inference engines](#supported-inference-engines)
- Tokens per second (generation + prompt)
- Time to first token, inter-token latency, end-to-end latency, queue time
- Active/queued requests, batch size
- KV cache utilization, prefix cache hit rate
- Automatic engine discovery via process scan and Docker API
- Engines that require a bearer token (`--api-key`) are monitored too: the key
  is read off the engine's own launch, or typed into the Settings dialog, and
  never shown back — see [Engine API keys](#engine-api-keys)
- SLO Goodput

**Ollama** is detected and shown, but has no metric panels: it exposes no
server-side metrics, so there is nothing to chart and no flag that adds any.
An Ollama engine shows its status, the models it has loaded right now (name,
parameter size, quantization, size) and its GPU; every metric panel bound to it
says "not reported". An Ollama server is one engine however many models come
and go, and one with nothing loaded is running and idle.

**Multi-Engine Support**
- Run and monitor any number of inference engines side by side — each
  engine process or container is detected automatically
- Engines on **other hosts** can be adopted by endpoint URL from Settings →
  Engines, no restart; opt-in LAN discovery finds them from an
  operator-listed set of targets
- A stopped engine leaves on its own: a local engine goes about 30 seconds
  after its process or container does, even if the port it held is now
  answered by a different engine. An adopted endpoint instead reports
  "stopped" until it answers again — and one still dead ten minutes later
  is un-adopted and forgotten (its saved API key stays until you delete it)
- Every engine panel follows the page's engine selection by default, so one
  layout works whether the host runs one engine or four
- Pin a panel to a specific engine to watch two of them at once; a pinned
  panel whose engine is gone says so and keeps its place rather than
  silently showing a different one
- With several engines on a host, each panel names the one it is showing and
  marks the provider of the model it is serving

**Splunk HEC Export** (opt-in)
- Pushes each active snapshot to a HEC endpoint as Splunk metric events or as
  plain JSON events — the mode is your choice per sample; GPU events are
  buffered and flushed on recovery
- Header status indicator with honest failure reasons, plus a test-connection
  probe against the in-progress (unsaved) edit
- The repo's Splunk app ships **Spark Dashboard** (`mstats`) and **Spark
  Dashboard (Events)** (`stats`) over the exported data — see
  [Set up Splunk to receive the data](#set-up-splunk-to-receive-the-data)

**Local logging** (opt-in, independent of HEC)
- Keeps events in a JSONL file on this host and metric history in a local
  SQLite store, each switched on separately and pruned by one age
- The **History** panel reads that store back: any metric over 15 min – 24 h,
  aggregated min / max / avg / median, one line per GPU or per engine

**Dashboard** (arranged by you, stored on the server)

Not a fixed layout with a few toggles: every metric is a panel you place, and a
page is whatever set of panels you choose to put on it.

- **Edit mode** — *Edit layout* to drag, resize, add and remove; live motion
  freezes while you work, and *Save layout* or *Discard* ends the session.
  Outside it panels are fully interactive and never move
- **A palette of every metric** — click a type and it lands in the first free
  slot; in edit mode, click a panel's frame to take it off the page again
- **Named pages, each with its own URL** — a training view and an idle health
  view kept side by side rather than one compromise. Point a wall display at a
  page's URL and it returns to that page after a reboot
- **The Legacy layout** — start a new page from the pre-0.14 fixed dashboard's
  arrangement instead of an empty one, then rearrange it like any other page.
  See [Dashboard pages and kiosk URLs](#dashboard-pages-and-kiosk-urls)
- **Per-page model selection** — a page can show one engine, every engine
  combined, or whatever the host happens to be serving. See
  [Configuring what a page shows](#configuring-what-a-page-shows)
- **Engine rotation for wall displays** — a browser can step a page's engine
  panels through all models and each running engine every 3–20 s, without
  changing what anyone else sees. See
  [Rotating between engines](#rotating-between-engines)
- **Per-panel settings** — retitle it, choose its time window (5m / 10m / 15m),
  or pin it to a specific GPU or engine instead of following the page
- **Fits the viewport** on desktop with no scrolling; stacks into one column on
  a phone, derived from your desktop arrangement rather than authored twice
- **Saved on the server**, shared by everyone who opens the instance, and
  outliving restarts, upgrades and container replacement
- 15-minute rolling history with circular buffers, arc gauges, time-series
  charts, per-core heatmap
- Connection status badge, staleness detection, auto-reconnect

Every panel the palette offers:

| Group | Binds to | Panels |
| --- | --- | --- |
| Per-GPU hardware | One GPU, by NVML index | GPU Utilization, GPU Temp, GPU Power, GPU Clock, GPU Memory, GPU Fan, GPU PCIe, GPU Events |
| Host-wide hardware | Nothing | CPU, CPU Cores, Memory, Disk I/O, Network |
| Engines | One engine, by endpoint | Engine, Prefill Throughput, Decode Throughput, Latency, SLO Goodput, Requests, Cache, Speculative Decoding, Inference Requests, Logs |
| Engines | Nothing — every engine at once | All Engines |

## Supported GPU vendors

Every card under `/sys/class/drm` whose PCI vendor ID is AMD or Intel is
detected without any extra software, and NVIDIA cards come from NVML as ever;
GPU names wear their vendor's official mark and colour (NVIDIA `#76B900`,
AMD `#ED1C24`, Intel `#00C7F2`). How much each tile can *chart* depends on
whose driver and tools the host has:

| Vendor | Detection | Metrics source | Requirement |
|---|---|---|---|
| NVIDIA | NVML | NVML | NVIDIA drivers (as before); events from NVML throttle reasons |
| AMD | PCI ID `0x1002` under `/sys/class/drm` | `amdgpu` sysfs baseline (util, VRAM, temp, power, clocks via `pp_dpm_*`, fan) | none — the `amdgpu` kernel driver is enough |
| AMD (richer) | — | `amd-smi metric --json` upgrades the same card (its ROCm readings win; sysfs fills the gaps) | **`amd-smi`** must be installed — it ships with ROCm ≥ 6.1 (package `amd-smi`). Without it the tile keeps the sysfs baseline, nothing breaks |
| Intel | PCI ID `0x8086` | name and colour always; utilization, power, frequency, temperature and memory used from `xpu-smi stats -j` | **`xpu-smi`** (Intel XPU Manager, <https://intel.github.io/xpumanager/>) must be installed for any numbers — Intel's driver exposes no usable sysfs metrics. Without it the Intel tile shows the card, uncoloured data |

The two vendor CLIs are only invoked when a matching card exists, so an
NVIDIA-only host never pays a subprocess, and every failure mode — missing
binary, unsupported GPU, a JSON layout this table predates — degrades to
absent metrics, never a wrong number or a hidden card. `amd-smi` layouts for
both the ROCm 6.x (bare array) and ROCm 7.1+ (`gpu_data`) JSON shapes are
handled; XPU Manager 2.0 documents its stats table but not its JSON keys, so
the first successful `xpu-smi stats -j` logs the device keys it saw — if an
Intel host shows name-only tiles, that log line is what tells us which key
names to add.

**Choosing which GPUs to read.** Settings → **GPUs** lists every detected card
(including integrated graphics on an AMD CPU, which is usually not what you
watched this dashboard for) with a toggle per card: switch one off and it
leaves the panels, the history, and the HEC export on the next tick — no
restart. The selection lives in `<state-dir>/gpu-monitor.json`, host-wide like
the engine files, and the same pane shows whether `nvidia-smi`, `amd-smi` and
`xpu-smi` are installed on this host (the API is `GET/PUT /api/gpus*`).

## Supported inference engines

Seven engine types are supported — rustingstrata is Strata on a different
server, so the dashboard watches it as Strata. On the local host detection needs no
configuration — a matching process or container is found and confirmed
against the engine's own API — and `--engine <type> --engine-url <url>`
overrides when it doesn't (comma-separated values are paired by position;
the same values go in `/etc/spark-dashboard/config.env` under systemd).

| Engine | Metrics source | Default endpoint | What it takes to emit metrics |
| --- | --- | --- | --- |
| **vLLM** | Prometheus `/metrics` | `:8000` | Nothing to set — `/metrics` is served by default |
| **SGLang** | Prometheus `/metrics` | `:30000` | Start with `--enable-metrics`. Without it the engine still shows running (status, model, GPU) and every metric panel names the flag instead of guessing |
| **llama.cpp** (`llama-server`) | Prometheus `/metrics`, plus `/slots` for live per-request rows | `:9931` from llama.cpp v0.7.0; `:8080` on earlier releases and in the official image (the dashboard tries both when it can't read `--port`/`LLAMA_ARG_PORT`) | Start with `--metrics`. Without it `/metrics` answers `501` and the panels report metrics off. A server started with `--api-key` gates `/metrics` too — the dashboard needs the key. Time to first token, end-to-end latency, queue time and the caches stay "not reported": llama.cpp doesn't expose them |
| **Strata** | its own JSON `/metrics` (totals + live per-job rates) | `:8095` | Nothing to set — the front (`serve/server.py`) always serves it. `strata serve --api-key` gates every route but `/health`; give the dashboard the key (it may already read it off the engine's own config — see [Engine API keys](#engine-api-keys)) |
| **rustingstrata** (Strata's Rust server — shown as Strata) | its JSON `/api/stats`; its `/metrics` is Prometheus text, and the dashboard switches to the stats wire on its own | `:8080`, or the port in `serve --addr` | Nothing to set. `serve --api-key` gates every route but `/health` — and since its key defaults to the `STRATA_API_KEY` environment, the dashboard reads that off the server's own launch. Lifetime TPOT/TTFT/E2E and the speculative-decode figures have no HTTP source on that server, so those read "not reported" |
| **Basalt** (Strata fork) | its own JSON `/metrics` (last-12 request FIFO, counters accumulated monitor-side) | `:8080`, or the port in the JSON file named by `--config` | Nothing to set, like Strata; same `--api-key` behavior. Because the front keeps no lifetime totals, token/duration counters cover only what the dashboard watched complete |
| **Infernix** (`infernix-serve`) | Prometheus `/metrics` (`infernix_*` prefix, real latency histograms) | `:8080` | Nothing to set — `/metrics` is served by default |
| **Ollama** | none — it exposes no server-side metrics | `:11434` (or where `OLLAMA_HOST` binds it) | Nothing can be enabled; there is nothing to chart. The engine shows its status, the models loaded right now (name, parameter size, quantization, size) and their GPU; every metric panel bound to it says "not reported" |

Engines report different metric groups by type and version, and the
dashboard gates each panel on what the wire actually carried — an
unreported metric reads **"not reported"** rather than a stand-in value
([ADR-0004](./docs/adr/0004-engines-declare-what-they-report.md)).

**Engines on other hosts.** Settings → **Engines** accepts an endpoint URL;
the dashboard starts watching it on the next poll, no restart. A remote
engine contributes inference statistics **only** — GPU, CPU and host panels
always describe this machine, so a remote host's GPUs need the dashboard
installed there ([ADR-0008](./docs/adr/0008-remote-engines-inference-only-and-opt-in-discovery.md)).
Settings → **LAN discovery** sweeps an operator-named target list (GETs of
the engines' own read-only routes, capped addresses and concurrency) and
**proposes** findings — monitoring a finding is the same save as typing the
URL by hand.

**API keys.** An auth-gated engine (`vLLM --api-key`, `llama-server
--api-key`, `strata serve --api-key`) is still detected and shows as
Running; to get its metrics, give the dashboard the key — `--engine-api-key`
(index-paired with `--engine-url`), `SPARK_DASHBOARD_PROVIDER_API_KEY` as a
fallback, the key off the engine's own launch, or the Settings → Engines
pane. Which routes need the key differs by engine — llama.cpp gates
`/metrics` but not `/v1/models`, vLLM the opposite — so the per-engine
matrix is in [docs/engine-api-keys.md](docs/engine-api-keys.md).

## Architecture

```
┌──────────────────────┐         WebSocket (JSON)         ┌────────────────────┐
│     Rust Backend     │ ──────────────────────────────▶  │  React Frontend    │
│                      │                                  │                    │
│  Tokio tasks:        │                                  │  useMetrics hook   │
│  ├─ metrics_collector│  broadcast channel (capacity 16) │  ├─ WebSocket conn │
│  │  (GPU/CPU/mem/…) ─┼──▶ tx ──▶ ws_handler ──▶ client  │  ├─ batch flush 2s │
│  └─ engine_collector │                                  │  └─ circular bufs  │
│     (vLLM/Docker)    │                                  │                    │
│                      │  Static files (rust-embed)       │  Recharts, Tailwind│
│  Axum router         │ ◀──── production only ─────────  │  shadcn/ui         │
└──────────────────────┘                                  └────────────────────┘
  Linux host (e.g. DGX Spark)                                  Browser
```

Two independent Tokio tasks run in parallel — one for hardware metrics (NVML,
sysinfo, procfs) and one for engine detection/polling. Both feed into a
broadcast channel that fans out to all connected WebSocket clients. In
production the frontend is embedded in the binary via `rust-embed`; in
development, Vite serves the frontend locally and proxies API/WebSocket
traffic to the remote backend.

## Configuration

All operator config lives in a repo-root `.env` file. Copy the template and
edit:

```bash
cp dev/.env.example .env
```

| Variable           | Purpose                                                                              |
| ------------------ | ------------------------------------------------------------------------------------ |
| `DEPLOY_USER`      | SSH user on the remote host (required)                                               |
| `DEPLOY_HOST`      | Hostname or IP of the remote host (required)                                         |
| `DEPLOY_DIR`       | Project path on the remote host, relative to remote home (default `spark-dashboard`) |
| `VITE_BACKEND_URL` | Where Vite proxies `/ws` and `/api` (default `http://localhost:3000`)                |

Legacy `SPARK_USER` / `SPARK_HOST` / `SPARK_DIR` are still accepted as a
fallback when `DEPLOY_*` are unset — `dev.sh` prints a one-line deprecation
note. The scripts in `dev/` source this file; Vite picks up `VITE_*` variables
automatically. `.env` is gitignored — never commit it.

## Install on your Linux host

The dashboard runs as a supervised `systemd` service, built from source on the
host. There is deliberately **no crates.io crate** — the `spark-dashboard`
crate name belongs to a different project — so install always runs from a
clone of this repo, never `cargo install spark-dashboard`.

```bash
# On the host, as your normal user. Requires Rust 1.95+, a C compiler (the
# bundled SQLite needs `cc`), Node 20+/npm, and NVIDIA drivers. The script
# escalates to sudo only for the systemd wiring step (one password prompt).
git clone https://github.com/shiftySenpai/spark-dashboard.git
cd spark-dashboard
./deploy/host/install.sh
```

`install.sh` builds the frontend (`npm run build`), builds the Rust binary
(`cargo build --release`), then runs the binary's own `service install`: it
copies the binary to `/usr/local/bin`, creates a locked-down `spark-dashboard`
system user (added to `video`, `render`, `docker` groups for NVML and Docker
access), writes the systemd unit, and enables it. If you already have a built
binary, that step stands alone:

```bash
sudo ./target/release/spark-dashboard service install
```

### Managing the service

```bash
sudo systemctl {start|stop|restart} spark-dashboard
journalctl -u spark-dashboard -f          # follow logs
sudo spark-dashboard service status       # same as `systemctl status`
```

Optional overrides live in `/etc/spark-dashboard/config.env` — set
`SPARK_DASHBOARD_PORT`, `SPARK_DASHBOARD_BIND`, `SPARK_DASHBOARD_POLL_INTERVAL`,
`SPARK_DASHBOARD_GPU_INDEX`, `SPARK_DASHBOARD_STATE_DIR`,
`SPARK_DASHBOARD_PROVIDER_API_KEY`, `SPARK_DASHBOARD_HEC` (path to the shared
HEC config file), `SPARK_DASHBOARD_HEC_INSECURE`, or `RUST_LOG`, then
`sudo systemctl restart spark-dashboard`.

To change the port default itself (currently `3000`), edit `default_value_t`
in `src/main.rs` — the `run` and `healthcheck` subcommands each carry one —
or keep the default and override per deployment via `SPARK_DASHBOARD_PORT`
(host: `/etc/spark-dashboard/config.env`, Docker: the compose `.env`).

### Upgrade

```bash
cd spark-dashboard && git pull && ./deploy/host/install.sh
```

Re-running `service install` is idempotent: it stops the service, swaps the
binary, and starts it again, preserving `/etc/spark-dashboard/config.env`.
Iterating on this checkout on the host that serves it, `./deploy-local.sh` is
the short loop: it builds frontend + release binary, swaps
`/usr/local/bin/spark-dashboard` (keeping the replaced binary as
`spark-dashboard.previous` for rollback), restarts the service, and prints a
health check.

### Uninstall

```bash
sudo spark-dashboard service uninstall         # keep /etc/spark-dashboard
sudo spark-dashboard service uninstall --purge # also remove /etc/spark-dashboard
```

Neither form touches `/var/lib/spark-dashboard`, so saved dashboards survive an
uninstall/reinstall cycle. Remove that directory by hand to start clean.

### CLI options

```
spark-dashboard [OPTIONS]                 run the server (default)
spark-dashboard service install [--prefix /usr/local]
spark-dashboard service uninstall [--purge]
spark-dashboard service status

  -p, --port <PORT>           Listen port [default: 3000] [env: SPARK_DASHBOARD_PORT]
  -b, --bind <BIND>           Bind address [default: 0.0.0.0] [env: SPARK_DASHBOARD_BIND]
      --poll-interval <MS>    Polling interval ms [default: 1000] [env: SPARK_DASHBOARD_POLL_INTERVAL]
      --state-dir <DIR>       Directory for saved state [default: /var/lib/spark-dashboard] [env: SPARK_DASHBOARD_STATE_DIR]
      --hec-config <FILE>     Shared HEC config file [default: /var/lib/spark-dashboard/hec.json] [env: SPARK_DASHBOARD_HEC]
      --hec-insecure          Accept a self-signed cert from the HEC endpoint [env: SPARK_DASHBOARD_HEC_INSECURE]
      --store-max-bytes <N>   Ceiling on the local metric store [default: 1073741824] [env: SPARK_DASHBOARD_STORE_MAX_BYTES]
      --store-min-free-bytes <N>  Stop writing the local store below this many bytes free [default: 5368709120] [env: SPARK_DASHBOARD_STORE_MIN_FREE_BYTES]
      --events-file-max-mb <MB>   Rotate the local events file at this size [default: 50] [env: SPARK_DASHBOARD_EVENTS_FILE_MAX_MB]
      --gpu-index <IDX>       Optional NVML GPU index to monitor [env: SPARK_DASHBOARD_GPU_INDEX]
      --simulate-gpus <N>     Append N fictive GPUs with simulated data (dev aid) [env: SPARK_DASHBOARD_SIMULATE_GPUS]
      --engine <TYPE>         Manual engine type: vllm, sglang, llamacpp, ollama, strata, infernix or basalt [env: SPARK_DASHBOARD_ENGINE]
      --engine-url <URL>      Manual engine endpoint (requires --engine) [env: SPARK_DASHBOARD_ENGINE_URL]
      --engine-api-key <KEY>  API key for an endpoint, paired by index with --engine-url [env: SPARK_DASHBOARD_ENGINE_API_KEY]
      --provider-api-key <KEY> Fallback API key for any endpoint [env: SPARK_DASHBOARD_PROVIDER_API_KEY]
      --enable-log-viewer     Stream engine container logs at /ws/logs (Linux only, off by default) [env: SPARK_DASHBOARD_ENABLE_LOG_VIEWER]
```

On multi-GPU hosts, Spark Dashboard monitors all available NVIDIA GPUs by
default. Use `--gpu-index` to focus on one device. Engines are auto-detected via
process scan and Docker API (vLLM, SGLang, llama.cpp and Ollama on their
default ports 8000, 30000, 9931 — 8080 before llama.cpp v0.7.0 — and 11434;
Strata, its fork Basalt, and Infernix by their own binary and front process,
Basalt reading its `--config` JSON for the port it serves).
Use `--engine` and `--engine-url` to override when auto-detection doesn't work. For a host-systemd installation, put the same
values in `/etc/spark-dashboard/config.env` as `SPARK_DASHBOARD_ENGINE` and
`SPARK_DASHBOARD_ENGINE_URL`; comma-separated engine and URL values are paired
by position. What each engine needs in order to emit metrics (flags, ports,
API keys) is tabulated in [Supported inference engines](#supported-inference-engines).

SGLang publishes its metrics endpoint only when started with `--enable-metrics`;
without it the dashboard still shows the engine's status, model and GPU, and
every metric panel names the flag instead of guessing. SGLang reports the
metric groups its version exposes — acceptance rate and length for speculative
decoding are gauges there, so vLLM's draft/accepted token counters stay "not
reported" on an SGLang engine.

llama.cpp (`llama-server`) is detected with no configuration: a host process or
a container running `llama-server` is found and confirmed as llama.cpp by its
own API. It listens on its `--port` or `LLAMA_ARG_PORT`, otherwise on its
default: 9931 from llama.cpp v0.7.0, 8080 on earlier releases and in the
official Docker image; when the dashboard can't read which, it tries both. A
container is reached on the host network or on the host port that publishes its
listening port; one that publishes nothing is out of reach from the host. To
point at one by hand, pass `--engine llamacpp` (`llama.cpp` and `llama-cpp` are
accepted too) with `--engine-url`. It reports throughput, running and queued
requests, mean inter-token latency and speculative decoding; everything else
(time to first token, end-to-end latency, queue time, KV and prefix cache,
percentiles) reads "not reported" rather than a stand-in value. Like SGLang, it
publishes metrics only when started with `--metrics`; without it every metric
panel says metrics are off and names the flag. If the server was started with
`--api-key`, its metrics endpoint needs the dashboard's key too: pass it with
`--engine-api-key`, or with `--provider-api-key` (`SPARK_DASHBOARD_PROVIDER_API_KEY`)
for an auto-detected server; otherwise the panels say authentication is
required. The model processes behind Ollama, and the
children of a llama.cpp router, never show up as engines of their own; a router
(started with no model) shows as running with nothing reported. The dashboard's
polling does not keep a server from sleeping under `--sleep-idle-seconds`: it
reads `/slots` only while requests are running.

Ollama has no metric panels, and unlike SGLang no flag changes that: it exposes
no server-side metrics at all. The dashboard still shows the engine's status,
the models it has loaded now (name, parameter size, quantization, size) and its
GPU, and every metric panel bound to it says "not reported". Detection needs no
configuration: a host process running `ollama serve` or a container from the
`ollama/ollama` image is found and confirmed as Ollama by its own API
(`/api/version` and `/api/ps`), on port 11434 or where `OLLAMA_HOST` binds it
when the dashboard can read the server's environment. A native Ollama usually
runs as its own user, so its environment is unreadable; if it listens anywhere
but the default, pass `--engine ollama --engine-url http://<host>:<port>`.

For auth-gated deployments — vLLM started with `--api-key`, a llama.cpp server
with `--api-key`, or [`strata serve --engine strata --api-key`](#engine-api-keys)
— pass `--engine-api-key` (index-paired with `--engine-url`) for a specific
endpoint, or set `SPARK_DASHBOARD_PROVIDER_API_KEY` as a fallback for endpoints
nothing else covers. Keys are matched by endpoint URL, so a mixed host (one
gated engine, two open ones, each reading a different token) works; see
[Engine API keys](#engine-api-keys) for the order they are tried in, including
the key a gated engine was started with and saving one from the Settings dialog.
Model info is resolved from `/v1/models` once and cached — re-resolved only on
engine restart or every 10 minutes — so an auth-gated engine is no longer hit on
every poll tick.

### Dashboard configuration API

The dashboard configuration is a single document shared by everyone who opens
the instance, stored at `<state-dir>/dashboards.json`. The server keeps it as
opaque bytes — it never parses or validates the contents, and enforces only a
1 MiB size cap. Writes are atomic, and last write wins.

Anything host-scoped or secret is the exception: it is lifted out of the
document on write into its own `0600` file — engine API keys
(`<state-dir>/engine-keys.json`), adopted engine endpoints
(`<state-dir>/engine-endpoints.json`), and the whole HEC target (the shared
`/var/lib/spark-dashboard/hec.json`; see
[Splunk HEC export](#splunk-hec-export-opt-in)) — and secrets are served back
masked, so the shared layout file a browser round-trips never carries a
credential. A second instance on the host shares the same keys, endpoints and
HEC target regardless of its own `--state-dir`.

Both deployments arrange for `<state-dir>` to be `/var/lib/spark-dashboard`, the
binary's default:

| Deployment | Where it lives                    | Provided by                                        |
| ---------- | --------------------------------- | -------------------------------------------------- |
| systemd    | `/var/lib/spark-dashboard`        | the unit's `StateDirectory=` grant, created and chowned to the service user on start |
| Docker     | the `spark-dashboard-state` volume | the Compose named volume; survives everything short of `down -v` |

The document therefore outlives restarts, upgrades and container replacement.
Override the location with `--state-dir` / `SPARK_DASHBOARD_STATE_DIR` — under
systemd that also needs a unit override, since `ProtectSystem=strict` leaves the
granted state directory the only writable path.

**Backing it up is copying the file.** There is deliberately no import/export
feature; the location is documented instead, so an operator can copy a
configuration to another host or keep a snapshot before experimenting:

```bash
# systemd
sudo cp /var/lib/spark-dashboard/dashboards.json ~/dashboards.backup.json
sudo systemctl stop spark-dashboard                                   # restore
sudo install -o spark-dashboard -g spark-dashboard -m 644 \
  ~/dashboards.backup.json /var/lib/spark-dashboard/dashboards.json
sudo systemctl start spark-dashboard

# Docker — see deploy/docker/docker.md for the volume commands
```

Stop the service first so the copy cannot land under a write, and **reload any
open dashboard afterwards**: a browser still holding the pre-restore document
would put it straight back on its next save.

> **The document's format is internal and subject to change.** It is the
> frontend's own versioned state, not a stable contract
> ([ADR-0002](./docs/adr/0002-configuration-is-an-opaque-document.md)) — copy the
> file whole, don't generate or hand-edit it. A document written by a newer build
> is refused by an older one, which falls back to the default preset with a
> banner rather than failing.

```
GET    /api/dashboard   the document, or 204 when none is stored
PUT    /api/dashboard   replaces it wholesale (204 on success)
DELETE /api/dashboard   removes it, resetting to the default preset (204)
```

`204` on read means "nothing saved" rather than an error — a fresh install and
a reset look identical, and the dashboard renders its default preset for both.
A write over the cap is rejected with `413`, leaving the stored document
untouched.

Every response carries `x-spark-dashboard-read-only`. It is `true` when the
state directory was not writable at startup, in which case reads still work,
writes are refused with `503`, and the dashboard shows a read-only banner
instead of pretending a save succeeded. A write that fails for some other
reason — a full disk, say — returns `500` and leaves the header `false`.

```bash
curl -i localhost:3000/api/dashboard                       # read
curl -X PUT localhost:3000/api/dashboard -d '{"pages":[]}' # save
curl -X DELETE localhost:3000/api/dashboard                # reset
```

Unmatched paths under `/api` return `404` rather than the app shell.

### Customizing dashboard panels

The dashboard is not a fixed layout with toggles: every metric is a panel you
place, and a page is whatever set of panels you put on it. Everything here is
done in the browser and saved on the server for everyone who opens the
instance (storage and backup: [Dashboard configuration
API](#dashboard-configuration-api)).

1. **Enter edit mode** with *Edit layout* in the header. Live motion freezes
   while you work, so a panel never jumps mid-drag; outside edit mode panels
   are fully interactive and never move.
2. **Add a panel** from the palette: click a metric type and it lands in the
   first free slot. The palette offers every per-GPU metric (utilization,
   temperature, power, clock, memory, fan, PCIe, events), every host metric
   (CPU, per-core heatmap, memory, disk I/O, network), every engine metric
   (engine identity, prefill and decode throughput, latency, SLO goodput,
   requests, cache, speculative decoding, inference requests, logs) and the
   All-Engines overview.
3. **Drag, resize, remove.** In edit mode drag a panel to move it, grab its
   edge to resize it, click its frame to take it off the page.
4. **Per-panel settings** (the panel's gear): retitle it, choose its time
   window (5m / 10m / 15m), or **pin** it to a specific GPU or engine
   instead of following the page. A pinned panel whose engine is gone says
   so and keeps its place rather than silently showing a different one.
5. **End the session** with *Save layout* or *Discard* — an unsaved session
   can't leave silently (there's a guard on navigation).

The saved page fits the viewport on desktop with no scrolling and stacks to
one column on a phone, derived from the desktop arrangement rather than
authored twice.

Panels are not the only dial: **Pages** keeps named arrangements side by
side, each with its own kiosk URL; **Page config** chooses what a page's
following panels show (one model / all models / automatic); **Rotate**
steps a wall display through the engines on its own. They are documented in
the three sections below.

### Dashboard pages and kiosk URLs

A configuration holds any number of named **pages** — separate arrangements of
panels, kept side by side rather than one being chosen permanently. They are
created, renamed and deleted from the **Pages** menu in the header, and switched
between from the tabs beside it; tabs that do not fit the header move into an
overflow menu rather than pushing it out of shape.

**New page** offers two starting points: an empty page to fill from the palette,
or the **Legacy layout** — the fixed dashboard from before 0.14, in its reading
order. The engine's identity runs across the top; under it are prefill and
decode throughput, latency, SLO goodput, requests, and cache with speculative
decoding beneath it; then the GPU row (utilization, temperature, power, clock);
then the host row (CPU, CPU cores, memory, disk I/O, network). Every panel
follows the page, and there is no log panel — the log viewer is off by default,
so place one yourself if you turned it on. The page is called *Legacy*
(*Legacy 2* if that name is taken) and from then on is a page like any other, to
rearrange, rename or delete. Nothing else changes: existing pages stay as they
are, and a fresh install still opens on the default preset.

Each page has its own URL, built from a stable id plus a readable slug:

```
/pages/<id>            e.g. /pages/overview
/pages/<id>/<slug>     e.g. /pages/overview/wall-display
```

The id is fixed when the page is created and never changes again; the slug is
whatever the page is called now, and is omitted when it would only repeat the
id. The second example above is the page created as *Overview* and since
renamed to *Wall Display*.

**Only the id is matched** — the slug is decoration. Renaming a page rewrites
the slug and leaves the id alone, so a kiosk browser or a bookmark pointed at
the old URL still lands on the same page. Pointing a wall display at one page's
URL is what makes it come back to that page after a reboot with no interaction.

Resetting is two-tiered: deleting a single page from the Pages menu takes that
page only, while **Reset everything** asks for confirmation and then removes the
stored document outright — which is the same `DELETE /api/dashboard` above, and
leaves the dashboard rendering its default preset. The dashboard always keeps at
least one page, so the last one cannot be deleted; resetting is the way to start
over.

### Configuring what a page shows

Panels do not each carry their own engine. A panel is created **following** the
page, and the page answers what it follows — which is what lets one saved
arrangement be correct on a laptop running a single engine and on a server
running four.

You choose that answer from **Page config**, beside *Edit layout* in the header:

| Choice | What following panels show |
| --- | --- |
| **Automatic** | Whatever the host is serving — the first running engine. What every page starts as, and what the shipped preset uses |
| **One model** | That engine, named by its endpoint, for as long as the page exists — a *Qwen page* that opens on Qwen for every colleague and every kiosk |
| **All models** | Every engine at once, combined: throughput and counters sum, latencies are request-weighted means. A panel rendering the combination says so, since a combined figure wearing one engine's name would misread |

Two things this is not:

- **Not part of an edit session.** Choosing what a page shows is a deliberate,
  named request like renaming a page, so it is written the moment you choose it
  — no *Save layout* required, and no need to open a session first.
- **Not binding on pinned panels.** A panel pinned to a specific engine goes on
  showing that engine whatever the page says. Pin one panel and leave the rest
  following, and a page shows a chosen engine beside the aggregate.

Per-engine things never aggregate: logs, engine identity, and anything pinned
address one engine by endpoint. An engine that has gone away is still offered as
a choice and marked as absent rather than hidden — hiding it is how a page
silently ends up showing something else — and a pinned panel whose engine is
gone keeps its slot and says the target is missing.

### Rotating between engines

A wall display nobody is standing at can cycle through the engines on its own.
**Rotate**, beside *Page config* above the panels, offers *Off*, *3 s*, *5 s*,
*10 s* and *20 s*. While it runs, every following engine panel on the page steps
through **all models**, then each running engine in turn, then all models again.
The control reads *Rotating*, with a bar counting down to the next step, and each
panel names the engine (or *All models*) it is showing.

- **Per browser, not per instance.** The setting lives in this browser's storage:
  set it once on a kiosk and it survives reloads and reboots, on every page that
  browser opens. It is never written to the dashboard configuration, so nobody
  else's screen starts moving.
- **Off by default**, and only offered while two or more engines are running.
  Engines that start or stop are picked up on the next step.
- **Only following engine panels move.** Pinned panels, GPU panels and host
  panels stay where they are. Rotation overrides the page's model selection
  while it runs, starting from whatever the page shows; turning it off returns
  the page to it.
- **It pauses while you edit a layout** and starts a fresh countdown after
  *Save layout* or *Discard*.

### Log viewer (`--enable-log-viewer`, Linux only, opt-in)

`--enable-log-viewer` (or the `SPARK_DASHBOARD_ENABLE_LOG_VIEWER=1` env var)
registers an extra `/ws/logs` WebSocket endpoint that streams the tracked
engine container's Docker logs directly to the dashboard, using the bollard
Docker API (no `docker` CLI or shell required — works in distroless images).

- **Off by default.** Nothing is exposed unless the flag is passed.
- **`/ws/logs` is unauthenticated.** The dashboard binds `0.0.0.0` by default
  and the WebSocket has no auth layer, so anyone who can reach the port can
  read the stream.
- **Engine logs can contain sensitive data.** Inference-engine logs commonly
  include prompts, request payloads, and API keys passed on the command line.
  Treat the endpoint as equivalent to `docker logs` access.
- **Recommendation: only enable on trusted networks.** Put the dashboard behind
  a reverse proxy with auth, bind to `127.0.0.1`/`--bind 127.0.0.1`, or
  restrict the port with a firewall. Do not enable on a public-facing host.

Logs are a **panel**, added from the palette and bound to an engine like any
other engine panel — following the page's selection, or pinned to one engine so
two log panels can watch two engines side by side. The default preset places
none; add one when you want it. (Before 0.14.0 this was a fixed drawer at the
bottom of the page that followed the selected engine tab.)

The panel passes its resolved engine's endpoint as `/ws/logs?engine=<endpoint>`,
which is validated against the tracked engine state — only containers the
dashboard knows as engines can be streamed. Per container, one background Docker
log stream fans out to every panel watching it (same pattern as metrics) and
stops when the last viewer disconnects. stdout and stderr are line-buffered so
split frames don't produce partial lines.

When [Splunk HEC export](#splunk-hec-export-opt-in) is configured, the same
container logs are also forwarded to the `export.hec` target's
`events_index` as JSON events (sourcetype `spark_dashboard_engine_log` with a
`container` field) — never to the metrics index. Unlike the viewer, the
forwarding keeps running with no viewers connected, so the index stays
continuous; lines are batched once per second into a bounded buffer (oldest
dropped).

### Engine API keys

Some engines answer `/health` to anyone and require `Authorization: Bearer
<key>` for everything else — `strata serve --api-key` is one, vLLM started with
`--api-key` is another. Without the key such an engine is detected and shows as
**Running**, with no metrics and the model name read off its command line: the
401 is the engine's own protection working as designed, so the dashboard labels
the engine "requires authentication" instead of guessing.

Which route needs a key differs by engine — llama.cpp gates `/metrics` but not
`/v1/models`, vLLM does the opposite — so see
[docs/engine-api-keys.md](docs/engine-api-keys.md) for the per-engine matrix and
what each panel shows when no key is available.

The **gear icon → Engines** pane is where a key goes. Keys are matched by
endpoint URL, and the first one found for that endpoint wins:

1. a key saved in the dialog (stored on the host at `<state-dir>/engine-keys.json`, mode `0600`),
2. `--engine-api-key` / `SPARK_DASHBOARD_ENGINE_API_KEY` for that endpoint, or `SPARK_DASHBOARD_PROVIDER_API_KEY` as the fallback,
3. the key the engine was started with — its `--api-key` flag, or the config file named by `--config`, when that key matches the `api_key` the engine's own `/health` reports.

The third is why a correctly started Strata server needs nothing typed: the
dashboard already runs as the user that owns `~/.strata/`, so it can read the
same file the engine reads. It is labelled in the dialog — *"Read from the
engine's own configuration"* — rather than presented as a key you configured,
and it is only used when the engine itself says that is the token it expects.
Anything else in that config file is ignored.

- **The key never comes back over HTTP.** `GET /api/dashboard` answers a stored
  key masked (`…abc`); saving that mask back means "keep it"; Remove drops the
  endpoint from the saved set, which revokes it. The dashboard document on disk
  holds no keys at all — only `<state-dir>/engine-keys.json` does, so that file
  is what to back up and what to delete to revoke everything.
- **A key is sent to one endpoint only:** the URL it is stored under.
- **A new or changed key takes effect on the next poll**, not on the next restart.

### Splunk HEC export (opt-in)

The dashboard can push its metrics into a Splunk HTTP Event Collector. The
target — HEC URL, token, metrics index, event index, and how samples are
encoded — is configured in the **Splunk HEC** tab of the gear-icon Settings
dialog and stored in one host-wide file (`/var/lib/spark-dashboard/hec.json`
by default, mode `0600`; path overridable with `--hec-config` /
`SPARK_DASHBOARD_HEC`), not in the shared dashboard document. Every instance
on the host therefore shares one target regardless of its `--state-dir`, and
the layout document never carries the token.

- **Off by default.** The exporter only runs when the shared file carries a
  usable target; a fresh install exports nothing.
- **You choose how the samples are sent** (**Metric samples** in the dialog;
  `metrics_mode` in the shared file). Each sample is one event per reporting engine —
  the engine's metrics plus the host metrics repeated in each event — never
  one event per metric:
  - **Metric events** (default) — Splunk's multiple-measurement format,
    `event: "metric"` with `metric_name:*` fields under `fields`, into the
    **Metrics index**, which must be a metrics-type index (`datatype = metric`).
    The engine names itself in `inference_engine` and `model` fields, which a
    metrics index indexes as searchable dimensions: `mstats
    avg(tokens_per_sec) WHERE index=ai-perf AND inference_engine=vllm`.
    Compact, and what the shipped Splunk dashboards query with `mstats`. A
    standard index accepts these and indexes nothing.
  - **Plain events** — one JSON event per engine into the **Events index**,
    with flat field names (`gpu0_utilization_pct`, `tokens_per_sec`) and the
    identity fields `inference_engine` / `model` in the event itself, so an
    ordinary search finds them: `sourcetype=spark_dashboard inference_engine=vllm | stats avg(tokens_per_sec) by model`.
    No `mstats`, no `metric_name`, which is what people typing SPL by hand
    — and LLMs writing it — need. Costs more index storage than metric
    events, and the host metrics now repeat in every engine event; the
    ~180 MB/day figure measured on a 3-GPU + 2-engine host at a 1 s cadence
    predates that split and is a lower bound.

  GPU faults, engine-model records and the startup record are plain events in
  the Events index in **both** modes.
- **Drop while down.** Once the endpoint is unreachable, new snapshots are
  dropped immediately — no unbounded memory growth during an outage, and the
  gap in the index is the outage. GPU events are the exception: they are the
  page-worthy data, buffered (cap 1000, oldest dropped) and flushed on
  recovery.
- **Idle hosts export nothing.** The silent gap is the record of idleness;
  GPU events are never idle-gated.
- **The version is in Splunk too — once per start.** On the first successful
  contact after startup the exporter writes one `spark_dashboard_startup`
  event to the events index carrying `spark_dashboard_version`, `hostname` and
  `ip_address`. It is queued once per process, not repeated on every heartbeat,
  so the index stays clean and a search answers "which hosts run which build":

  ```
  sourcetype=spark_dashboard_startup spark_dashboard_version=0.18.0
  ```
- **Engine container logs** (when the log viewer is enabled) are also
  forwarded to the events index as JSON events — see
  [Log viewer](#log-viewer---enable-log-viewer-linux-only-opt-in).
- **The status indicator reports the truth.** The header's "HEC Connection"
  badge is green while reachable and ingesting, red when the endpoint is down
  *or* rejecting data (the tooltip carries the reason — bad token, an index
  the token cannot write, rate limit), and gray when not configured. A
  rejected probe is not a success: it does not clear the last error or stamp
  a last-ok time.
- **Test without saving.** "Test connection" fires a one-off test event at
  the dialog's current URL/token/indexes/mode — in the format and into the
  index the unsaved choice implies, since that pair is what is being proved. A
  field left blank falls back to the stored value, and the masked token
  placeholder never leaves the browser — the server keeps the stored token
  instead.

```
curl -s localhost:3000/api/export-status              # exporter state
curl -s -X POST localhost:3000/api/export/test \
  -H 'Content-Type: application/json' -d '{}'         # one-off connectivity event
```

#### Set up Splunk to receive the data

The Splunk side needs one enabled HEC endpoint, one token, and one or two
indexes. (For the network path — public DNS, TLS, and the reverse-proxy
topology for reaching HEC from outside the LAN — see
[docs/splunk-hec-setup.md](docs/splunk-hec-setup.md).)

1. **Enable HEC** — *Settings → Data Inputs → HTTP Event Collector → Global
   Settings*: enabled, port **8088**, SSL on. Then prove the path before
   debugging tokens:

   ```bash
   curl -sk https://<splunk>:8088/services/collector/health
   # → {"text":"HEC is healthy","code":17}   (no token needed on /health)
   ```

   Never send HEC to the 8089 management port — a `401 XML "call not properly
   authenticated"` there is the signature of the *wrong port*, not a bad token.
2. **Mint a token** — *New HTTP Event Collector*, source type
   `spark_dashboard`, no indexed acknowledgements, and grant it write access
   to both indexes below, in the app context your dashboards will live in.
3. **Create the indexes.**
   - **Metric events** mode needs a metrics-type index (`datatype = metric`
     in `indexes.conf`) — the shipped dashboards query `ai-perf`. A standard
     index *accepts* metric events and indexes nothing: `mstats` over it
     silently returns empty.
   - **Plain events** mode needs only an ordinary index. HEC auto-extracts
     the flat field names (`gpu0_utilization_pct`, `tokens_per_sec`) from a
     JSON-object event — no `props.conf` entry is required.
   - The **Events index** (default `main`) also carries GPU fault events
     (`sourcetype=spark_dashboard_gpu_event`), engine-model records
     (`spark_dashboard_engine_model`), the once-per-start build record
     (`spark_dashboard_startup`), and engine container logs when the log
     viewer is on (`spark_dashboard_engine_log`) — in both modes.
4. **TLS.** Splunk's 8088 answers with its self-signed certificate. Either
   front it with a real cert (the proxy setup in the doc above) or tell the
   dashboard to accept it: `--hec-insecure` / `SPARK_DASHBOARD_HEC_INSECURE=1`.
5. **Point the dashboard at it** — gear icon → **Splunk HEC**: URL
   `https://<host>:8088/services/collector`, the token, the Metrics index,
   the Events index, and the **Metric samples** mode. *Test connection*
   fires one event in the exact format and into the index the *unsaved*
   choice implies, so you prove the pair before saving it.
6. **Verify in Splunk:**

   ```
   sourcetype=spark_dashboard_startup                          # build stamp landed
   | mstats avg(tokens_per_sec) WHERE index=ai-perf AND inference_engine=vllm
   sourcetype=spark_dashboard | stats avg(tokens_per_sec) by model    # plain-events mode
   ```

   `curl -s localhost:3000/api/export-status` answers from the exporter side;
   the header's HEC badge reports the same truth.

**The shipped Splunk app.** `Splunk-App/` is an installable app with two
Dashboard Studio 3.0 dashboards over this data: **Spark Dashboard** — a
rebuild of the web UI (`mstats` over the metrics index) — and **Spark
Dashboard (Events)** (`stats` over plain events), the twin *generated* from
the canonical definition by `Splunk-App/tools/to-events-mode.js` so the two
cannot drift. Install:

```bash
cp -r Splunk-App/app/spark_dashboard $SPLUNK/etc/apps/
# or upload Splunk-App/spark_dashboard.tgz via Settings → Manage Apps →
# Install app from file — required on supervisor/node-arch builds, where
# apps dropped into etc/apps/ do not self-register
$SPLUNK/bin/splunk restart   # conf reload is not sufficient on 10.4 node-arch
```

Full notes, generators, and the perf history:
[`Splunk-App/README.md`](./Splunk-App/README.md).

### Local logging (opt-in)

Splunk is not the only place this data can go. Two **local** sinks write to this
host's state directory instead, and each is switched on separately — the
**Local logging** tab of the same Settings dialog. Nothing is written until a
sink is switched on: a fresh instance creates no files at all.

- **Events file** — `events.jsonl`, one JSON object per line, in the same
  envelope HEC gets (minus the index, since it is not routed anywhere):
  the startup record, GPU throttle / power-cap events, and each engine's model
  identity. Rotates at `--events-file-max-mb` (default 50) into five gzipped
  generations, mode `0600`.
- **Metric store** — `history.sqlite`, the host and per-engine samples at the
  dashboard's own 1 s cadence, so "what was GPU 2 doing at 03:00" is answerable
  after the browser tab that saw it is closed. Disk and network throughput are
  deliberately absent: they are per-second rates, and averaging one alongside
  gauges invites a comparison that means nothing.
- **Retention** — one age for both sinks, default 24 h, editable 1–168 h in the
  dialog. It is pruned by whichever limit bites first: that age, or
  `--store-max-bytes` (default 1 GB). Below `--store-min-free-bytes` (default
  5 GB) free space the store stops writing and the status says why — filling the
  disk while collecting telemetry is a worse failure than not collecting it.
- **Switching off stops the writes and keeps the data.** The status keeps
  reporting the real size of what is stored, so "off" never reads as "gone".
- **The store is history, not a delivery queue.** It never buffers anything for
  HEC and replays nothing to it; the two sinks fail and recover independently.

Sizes and paths are flags or environment, never browser-editable: the dashboard
write endpoint is unauthenticated, so a disk limit a caller can choose is not a
limit.

```
spark-dashboard --store-max-bytes 5368709120 --store-min-free-bytes 10737418240
SPARK_DASHBOARD_EVENTS_FILE_MAX_MB=200          # rotate the event file sooner

curl -s 'localhost:3000/api/history/metrics'                          # what is stored
curl -s 'localhost:3000/api/history?metric=gpu.utilization_pct&range=86400&agg=median'
curl -s localhost:3000/api/export-status | jq .local                  # rows, bytes, why it stopped
```

The History panel labels the bucket it drew (`median · 1 min`), because an
unlabelled one-minute average across a 24-hour axis is how a power-cap excursion
disappears while the chart still looks authoritative. Design and the rejected
alternatives are in [docs/adr/0007-local-sinks-jsonl-and-sqlite.md](docs/adr/0007-local-sinks-jsonl-and-sqlite.md).

## Development

### Prerequisites

- **Local machine** (macOS or Linux): Node.js 20+, npm, rsync, ssh, and a C
  compiler (`gcc`/`clang`) — the local metric store uses `rusqlite` with
  `bundled`, which compiles SQLite from source
- **Remote host**: Linux + NVIDIA drivers, Rust 1.95+, SSH access with key-based auth (no password prompts)
- Optional: `brew install fswatch` for instant file-change detection (the
  watcher falls back to 2s polling without it)

### Running the dev environment

```bash
./dev/dev.sh
```

The script handles everything:

1. **Syncs** the full project to the remote host via rsync
2. **Builds** the Rust backend on the remote host (`cargo build --release`)
3. **Starts** the backend on the remote host (port 3000)
4. **Starts** the Vite dev server locally (port 5173)
5. **Watches** `src/` and `Cargo.toml` for Rust changes — auto-syncs and rebuilds on the remote host

| What you edit                        | What happens                                                             |
| ------------------------------------ | ------------------------------------------------------------------------ |
| Frontend files (`frontend/src/`)     | Vite hot-reloads instantly in the browser                                |
| Backend files (`src/`, `Cargo.toml`) | Auto-detected → rsync to remote host → rebuild → restart (~compile time) |

Useful while `dev.sh` is running:

```bash
# Watch backend logs in another terminal
ssh "${DEPLOY_USER}@${DEPLOY_HOST}" tail -f /tmp/spark-dashboard.log

# Press Ctrl+C in the dev.sh terminal to stop everything (cleans up the remote process too)
```

### How the proxy works

By default, Vite proxies `/ws` and `/api` to `localhost:3000` — this works out
of the box with any SSH tunnel that maps the remote host's port 3000 to your
local machine.

```
Browser → localhost:5173/ws  → Vite proxy → localhost:3000/ws (forwarded to remote)
Browser → localhost:5173/api → Vite proxy → localhost:3000/api (forwarded to remote)
```

To connect directly over the network instead, set in `.env`:

```bash
VITE_BACKEND_URL=http://${DEPLOY_HOST}:3000
```

The frontend connects to the WebSocket using `window.location.host`, so the
proxy is transparent — no code changes between dev and production.

## Releases

Releases are cut by hand from `main` — there is no release automation and
**no crates.io publish**. Conventional-commit types decide the number
(`feat` minor, `fix` patch, `feat!:` / `BREAKING CHANGE:` minor; the project
stays on `0.x`, so a minor bump promises nothing and breaking changes are
spelled out in the release notes' BREAKING CHANGES section instead).
A `chore(release): <version>` commit moves every version field in step, the
tag is `spark-dashboard-vX.Y.Z`, and the
[GitHub Releases](https://github.com/shiftySenpai/spark-dashboard/releases)
are the changelog. [CHANGELOG.md](./CHANGELOG.md) is the historical record
from the release-please era up to 0.16.0. Deploying a release to the serving
host is `./deploy-local.sh`.

## Testing

```bash
# Frontend (jsdom)
cd frontend && npm test

# Frontend layout-dependent specs (headless chromium)
cd frontend && npx playwright install chromium && npm run test:browser

# Backend (on Linux)
cargo test
```

Backend tests include platform-aware stubs — GPU and memory tests validate
real NVML/procfs parsing on Linux, with compile-time stubs on other platforms.

## Project Structure

```
├── src/
│   ├── main.rs                 CLI args, task spawning, server startup
│   ├── server.rs               Axum router, static file serving
│   ├── ws.rs                   WebSocket handler
│   ├── metrics/
│   │   ├── mod.rs              MetricsSnapshot, collector loop
│   │   ├── gpu.rs              NVML GPU metrics + event detection
│   │   ├── cpu.rs              CPU aggregate + per-core
│   │   ├── memory.rs           System RAM + GPU VRAM + unified-memory detection
│   │   ├── disk.rs             Disk I/O rates
│   │   └── network.rs          Network I/O rates
│   └── engines/
│       ├── mod.rs              Engine trait, state machine, collector
│       ├── detector.rs         Process scan + Docker discovery
│       ├── vllm.rs             vLLM adapter (Prometheus parsing)
│       ├── sglang.rs           SGLang adapter (Prometheus parsing)
│       ├── llamacpp.rs         llama.cpp adapter (/metrics + /slots)
│       ├── ollama.rs           Ollama (status + loaded models, no metrics)
│       ├── common.rs           Shared adapter plumbing (auth, rates, spec decode)
│       ├── model_info.rs       Model identity, incl. HF metadata
│       ├── strata.rs           Strata adapter (JSON /metrics)
│       ├── infernix.rs         Infernix adapter (Prometheus parsing)
│       ├── basalt.rs           Basalt adapter (JSON /metrics, no engine totals)
│       ├── request_log.rs      Per-request rows scraped from engine logs
│       ├── warmup.rs           First-request outlier exclusion
│       └── prometheus.rs       Prometheus text-format parser
├── frontend/
│   └── src/
│       ├── hooks/              useMetrics, metrics store, configuration
│       ├── components/
│       │   ├── grid/           GridPage, palette, panel settings
│       │   │   └── panels/     One component per panel type
│       │   ├── pages/          Header page tabs and page settings
│       │   ├── engines/        Engine tiles, gauges and per-panel controls
│       │   ├── charts/         TimeSeriesChart, CoreHeatmap
│       │   └── gauges/         ArcGauge, HBar
│       ├── types/              TypeScript type definitions
│       └── lib/
│           ├── dashboard/      Schema, migrations, preset, starting layouts, grid, routes
│           └── …               Circular buffer, formatting, theme
├── deploy/                     Deployment & install artifacts, by type
│   ├── docker/                 Container install
│   │   ├── Dockerfile          Multi-stage container build
│   │   ├── docker-compose.yml  Host-network compose (+ bridge override)
│   │   ├── .env.docker.example Compose configuration template
│   │   └── docker.md           Container deployment guide
│   └── host/                   Cargo + systemd source install
│       ├── install.sh          Source-build + systemd installer
│       ├── systemd/            spark-dashboard.service unit
│       └── config.env.example  /etc/spark-dashboard/config.env template
├── dev/
│   ├── dev.sh                  Dev loop (local frontend + remote backend)
│   ├── docker-dev.sh           Containerized build/deploy harness
│   ├── .env.example            Dev configuration template
│   └── README.md               Operator docs
├── docs/
│   ├── adr/                    Architecture decision records
│   ├── agents/                 Agent-facing workflow docs
│   ├── splunk-hec-setup.md     HEC endpoint, token, index, TLS & proxy guide
│   └── engine-api-keys.md      Per-engine matrix of which routes need a key
├── Splunk-App/                 Installable Splunk app: the two Dashboard
│                               Studio dashboards + generators that keep the
│                               events twin, views and .tgz in step
├── CONTEXT.md                  Domain glossary, and what is out of scope
├── LICENSE                     MIT
├── CONTRIBUTING.md
└── Cargo.toml
```

## Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md).

## License

MIT — see [LICENSE](./LICENSE).
