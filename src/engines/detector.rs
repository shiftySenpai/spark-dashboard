use super::{DeploymentMode, EngineType};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

/// A candidate engine discovered by the detection layers.
#[derive(Clone)]
pub struct DetectedEngine {
    pub engine_type: EngineType,
    pub endpoint: String,
    pub deployment_mode: DeploymentMode,
    /// Model identity recovered from the launch command line (e.g. `vllm serve
    /// unsloth/Llama-3.2-1B-Instruct` or `--model Qwen/Qwen2.5-3B`). Used as a
    /// fallback when `/v1/models` returns a bare slug without the HF-style
    /// `Provider/` prefix that the operator actually started the server with.
    pub served_model: Option<String>,
    /// Host-namespace PIDs belonging to this engine: the detected process and
    /// its descendants (native scan), or every process `docker top` reports
    /// for the container. Matched against NVML's per-device compute-process
    /// lists to attribute the engine to the GPU(s) it runs on.
    pub pids: Vec<u32>,
    /// Docker container id (full) when discovered via the Docker scan layer;
    /// `None` for natively-detected engines. Used by the log viewer to stream
    /// the same container the dashboard is showing metrics for, rather than
    /// re-scanning and potentially picking a different one.
    pub container_id: Option<String>,
    /// Log file the engine was told to write (`llama-server -f <path>`), when
    /// the launch command line carries one. Feeds the per-request log tail for
    /// natively-detected engines, which have no container logs to read.
    pub log_file: Option<String>,
    /// Bearer token discovered from the engine's own launch (command line or
    /// the config file it points at) — used only when the operator configured
    /// no key for this endpoint. `None` for engines that publish no key this
    /// way, and for an engine that serves without one.
    pub api_key: Option<String>,
}

// Manual Debug so a discovered token cannot reach a log line through `{:?}`
// (same rule as `EngineOverride`).
impl std::fmt::Debug for DetectedEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetectedEngine")
            .field("engine_type", &self.engine_type)
            .field("endpoint", &self.endpoint)
            .field("deployment_mode", &self.deployment_mode)
            .field("served_model", &self.served_model)
            .field("pids", &self.pids)
            .field("container_id", &self.container_id)
            .field("log_file", &self.log_file)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The value that follows `flag` (or that follows `flag=`) on a command line.
fn flag_value(args: &[OsString], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    let mut next = false;
    for arg in args {
        let Some(arg) = arg.to_str() else { continue };
        if next && !arg.starts_with('-') {
            return Some(arg.to_string());
        }
        next = arg == flag;
        if let Some(val) = arg.strip_prefix(&prefix) {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// The bearer token an engine was told to serve with, read from its own launch.
///
/// Strata's desktop app starts its front with `--api-key` or — the case that
/// matters — with `--config <instance.json>` carrying the key. `/health` stays
/// open while every API path (`/metrics` included) answers 401 without it, so
/// an engine found this way would otherwise sit at Running-without-metrics
/// forever. That config is the engine's own file, owned by the same user as the
/// dashboard, so reading it asks for no more trust than reading the command
/// line we already parsed — and the value is never logged.
///
/// `"none"` is Strata's explicit serve-without-a-key choice, never a key.
fn parse_api_key_from_args(args: &[OsString], pid: u32) -> Option<String> {
    let from_value = |value: &str| {
        let value = value.trim();
        (!value.is_empty() && !value.eq_ignore_ascii_case("none")).then(|| value.to_string())
    };
    if let Some(key) = flag_value(args, "--api-key")
        .as_deref()
        .and_then(from_value)
    {
        return Some(key);
    }
    let config = flag_value(args, "--config")?;
    // A relative `--config` belongs to the engine's cwd, not ours.
    let raw = std::fs::read_to_string(resolve_config_path(&config, pid)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    match value.get("api_key")? {
        serde_json::Value::String(key) => from_value(key),
        // A key list is Strata's multi-key form; any one of them authenticates.
        serde_json::Value::Array(keys) => keys
            .iter()
            .filter_map(serde_json::Value::as_str)
            .find_map(from_value),
        _ => None,
    }
}

/// Known engine binaries and their default ports.
const ENGINE_BINARIES: &[(&str, EngineType, &str)] = &[
    ("vllm", EngineType::Vllm, "http://localhost:8000"),
    (
        "llama-server",
        EngineType::LlamaCpp,
        "http://localhost:8080",
    ),
    ("strata", EngineType::Strata, "http://localhost:8095"),
    // Basalt (a Strata fork) defaults to 8080 — llama-server's and Infernix's
    // port too, so three engines cannot share defaults. As with Infernix, the
    // binary name decides the type, which is why the shared port is not
    // ambiguous here.
    ("basalt", EngineType::Basalt, "http://localhost:8080"),
    // Infernix defaults to 8080 — the same port llama-server defaults to, so two
    // engines on defaults cannot coexist; whichever binds second fails. The
    // binary name decides the type, so a shared default port is not ambiguous.
    (
        "infernix-serve",
        EngineType::Infernix,
        "http://localhost:8080",
    ),
];

/// The port vLLM serves on when it is not told otherwise. Used wherever a
/// candidate is found but its port cannot be read off the command line.
const VLLM_DEFAULT_PORT: u16 = 8000;

// ---------------------------------------------------------------------------
// Public detection entry point
// ---------------------------------------------------------------------------

/// Run three-layer detection: process scan, Docker query, API health probe.
///
/// Returns only engines whose API health probe succeeded (ready to serve).
pub async fn detect_engines(
    sys: &sysinfo::System,
    client: &reqwest::Client,
) -> Vec<DetectedEngine> {
    // Layer 1: process scan
    let mut candidates = detect_by_process(sys);

    // Layer 2: Docker scan (Linux-only)
    let docker_candidates = detect_docker_engines().await;
    merge_docker_candidates(&mut candidates, docker_candidates);

    // Layer 3: API health probe -- verify each candidate is actually reachable
    let mut verified = Vec::new();
    for candidate in candidates {
        if probe_engine(client, &candidate).await {
            verified.push(candidate);
        }
    }

    verified
}

/// Merge Docker results into the process-scan candidates. Key by
/// (engine_type, endpoint) so multiple instances of the same engine on
/// different ports are preserved as distinct entries. When a Docker candidate
/// matches an existing process-scan entry by exact endpoint, upgrade its
/// deployment_mode to Docker (Docker detection is authoritative for container
/// metadata) and union the PID sets — `docker top` and the host process scan
/// may each see processes the other missed.
fn merge_docker_candidates(
    candidates: &mut Vec<DetectedEngine>,
    docker_candidates: Vec<DetectedEngine>,
) {
    let mut seen: HashSet<(EngineType, String)> = candidates
        .iter()
        .map(|c| (c.engine_type.clone(), c.endpoint.clone()))
        .collect();

    for dc in docker_candidates {
        let key = (dc.engine_type.clone(), dc.endpoint.clone());
        if seen.contains(&key) {
            if let Some(existing) = candidates
                .iter_mut()
                .find(|c| c.engine_type == dc.engine_type && c.endpoint == dc.endpoint)
            {
                existing.deployment_mode = dc.deployment_mode;
                // Prefer a non-None served_model hint: Docker discovery often
                // sees the `--model` arg the operator launched with, while
                // native process scanning may not (e.g. when vLLM is launched
                // inside a container with host networking).
                if existing.served_model.is_none() && dc.served_model.is_some() {
                    existing.served_model = dc.served_model.clone();
                }
                for pid in &dc.pids {
                    if !existing.pids.contains(pid) {
                        existing.pids.push(*pid);
                    }
                }
                existing.pids.sort_unstable();
                // Docker discovery is authoritative for container identity.
                if existing.container_id.is_none() && dc.container_id.is_some() {
                    existing.container_id = dc.container_id.clone();
                }
            }
        } else {
            seen.insert(key);
            candidates.push(dc);
        }
    }
}

/// Whether a process command line is a vLLM server rather than something that
/// merely mentions it.
///
/// Matches the entrypoint forms the process scanner already recognizes, so a
/// container is judged by the same evidence a host process is: the binary being
/// run, not a name somebody chose.
fn is_vllm_process(command: &str) -> bool {
    command
        .split_whitespace()
        .any(|arg| arg == "vllm" || arg.ends_with("/vllm") || arg.contains("vllm.entrypoints"))
}

/// Whether a single command-line argument identifies `engine_type`. Used by the
/// process-scan fallback that covers engines whose process name is not the
/// binary name (vLLM run as `python -m vllm...`) and as a safety net for
/// llama.cpp.
fn cmdline_matches_engine(arg: &str, engine_type: &EngineType) -> bool {
    match engine_type {
        EngineType::Vllm => {
            arg == "vllm" || arg.ends_with("/vllm") || arg.contains("vllm.entrypoints")
        }
        EngineType::LlamaCpp => arg == "llama-server" || arg.ends_with("/llama-server"),
        // The native engine binary (`.../engine/strata`) and the front's
        // `--engine strata` flag both identify Strata.
        EngineType::Strata => arg == "strata" || arg.ends_with("/strata"),
        // Basalt runs the same pair: its native binary's argv[0] and the
        // front's `--engine-bin …/bin/basalt`. A `.basalt` model path or a
        // `basalt_config.json` matches neither form, so only the binary does.
        EngineType::Basalt => arg == "basalt" || arg.ends_with("/basalt"),
        // Infernix is one native binary; it is not a llama.cpp or GGUF engine
        // (it descends from NInfer and reads `.infernix`/`.ninfer` artifacts),
        // so only its own name identifies it.
        EngineType::Infernix => arg == "infernix-serve" || arg.ends_with("/infernix-serve"),
    }
}

/// The endpoint to probe a container's vLLM on, and whether the port had to be
/// assumed.
///
/// No port anywhere — no published binding, no `--port` in the command, none in
/// the container's process list — means vLLM is on its own default. That is the
/// normal shape of a host-networked container: it publishes nothing, because it
/// is already on the host's ports.
///
/// Assuming is safe and dropping the container is not. The health probe rejects
/// a candidate whose `/health` does not answer, so a wrong assumption costs one
/// request and corrects itself — while a container dropped for having no
/// readable port is invisible to the dashboard for good, engine, metrics and
/// logs alike.
fn docker_endpoint(port: Option<&str>) -> (String, bool) {
    match port {
        Some(p) => (format!("http://localhost:{}", p), false),
        None => (format!("http://localhost:{}", VLLM_DEFAULT_PORT), true),
    }
}

/// True for a spark-dashboard process — this one or another instance — so an
/// engine scan never reports the monitor as an engine. `--engine strata
/// --port 8080` is itself a command line that reads as a Strata engine, and a
/// dashboard endpoint answers `/health` with 200, so a false positive here
/// shows up as exactly the state an operator cannot explain: a Running engine
/// whose metrics never arrive.
///
/// `std::process::id()` alone is not enough: sysinfo enumerates every thread as
/// its own process view carrying the parent's argv, so the worker threads still
/// match. `argv[0]` is compared as a file instead, which covers the main
/// process and all of its thread views, plus a second instance started from a
/// different build (a dev run next to the packaged service). The basename check
/// first keeps path resolution off every unrelated process on the host.
fn is_dashboard_process(cmd: &[OsString]) -> bool {
    static SELF_EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let self_exe = SELF_EXE.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok())
    });
    let Some(argv0) = cmd.first() else {
        return false;
    };
    let path = std::path::Path::new(argv0.as_os_str());
    let name = path.file_name();
    if name == Some(OsStr::new(env!("CARGO_PKG_NAME"))) {
        return true;
    }
    let Some(self_exe) = self_exe.as_deref() else {
        return false;
    };
    if name != self_exe.file_name() {
        return false;
    }
    // A relative `argv[0]` resolves against *our* cwd, which is only the right
    // cwd when the candidate really is us; anything else just fails to resolve
    // and is kept as a candidate.
    path.canonicalize().is_ok_and(|p| p == self_exe)
}

// ---------------------------------------------------------------------------
// Layer 1: Process scan
// ---------------------------------------------------------------------------

fn detect_by_process(sys: &sysinfo::System) -> Vec<DetectedEngine> {
    let mut detected: Vec<DetectedEngine> = Vec::new();

    for &(binary, ref engine_type, default_endpoint) in ENGINE_BINARIES {
        // Direct binary match (e.g. process named "vllm")
        let mut procs: Vec<_> = sys.processes_by_name(OsStr::new(binary)).collect();

        // Also check all processes for the engine in their command-line args.
        // For vLLM this covers `python -m vllm.entrypoints...` (Docker
        // host-networking) where the process name is `python`, not `vllm`.
        // For llama.cpp the binary is natively named `llama-server`, so the
        // direct name match above usually suffices — this is a safety net.
        //
        // Strata runs as two processes: the native engine (name-matched, but
        // it carries no `--port` — the HTTP front is its parent) and the
        // Python front (cmdline-matched via `--engine strata`, carrying the
        // port). Both scans must run for Strata so the front's endpoint and
        // the engine's PID tree land on the same candidate; the endpoint
        // merge and the health probe sort out the rest. Basalt is the same
        // shape (native `bin/basalt` plus a `serve.server` front carrying the
        // process match), so both scans must run for it too.
        if procs.is_empty() || matches!(engine_type, EngineType::Strata | EngineType::Basalt) {
            let matched: Vec<_> = sys
                .processes()
                .values()
                .filter(|p| {
                    // Never match a dashboard process: its own
                    // `--engine strata` override flags read as an engine.
                    !is_dashboard_process(p.cmd())
                        && p.cmd().iter().any(|arg| {
                            arg.to_str()
                                .map(|s| cmdline_matches_engine(s, engine_type))
                                .unwrap_or(false)
                        })
                })
                .collect();
            // Union, not replace: for Strata both scans hit different
            // processes (name → the native engine, cmdline → the front), and
            // both are needed — the front carries the port, the engine the
            // GPU PIDs; the endpoint merge and PID-tree expansion tie them
            // together.
            procs.extend(matched);
        }

        // Emit one DetectedEngine per distinct endpoint. Multi-instance native
        // setups (three `vllm serve --port 8000/8001/8002` processes) need each
        // port to surface as its own engine rather than collapsing to the first.
        let mut seen_endpoints: HashMap<String, usize> = HashMap::new();
        for p in &procs {
            // sysinfo can report a live process with an empty command line —
            // on some kernel/sysinfo combos every vllm entry (thread views
            // included) comes back cmd-less even though /proc/<pid>/cmdline is
            // readable. Re-read the file directly before giving up, otherwise
            // a name-matched vLLM server is silently dropped and the engine
            // only ever appears via a manual override.
            let cmd = if p.cmd().is_empty() {
                read_proc_cmdline(p.pid().as_u32()).unwrap_or_default()
            } else {
                p.cmd().to_vec()
            };
            if cmd.is_empty() {
                continue;
            }
            let endpoint = basalt_config_endpoint(engine_type, &cmd, p.pid().as_u32())
                .or_else(|| parse_endpoint_from_args(&cmd, default_endpoint))
                .unwrap_or_else(|| default_endpoint.to_string());
            let served_model = match engine_type {
                EngineType::Vllm => parse_model_from_args(&cmd),
                EngineType::LlamaCpp => parse_model_from_args_llama(&cmd),
                // Strata's model comes from a config JSON, not a command-line
                // model flag; its `/v1/models` answers openly.
                EngineType::Strata => None,
                // Basalt's native engine is launched with `--model FILE.basalt`,
                // so the name-matched process carries it; the alias an operator
                // configures comes from `/v1/models`.
                EngineType::Basalt => parse_model_from_args(&cmd),
                // Infernix takes the artifact path positionally, not a model id;
                // `--model-id` only renames what `/v1/models` already reports.
                EngineType::Infernix => None,
            };
            let pid = p.pid().as_u32();
            // The bearer token an engine serves with lives in whichever process
            // carries the launch flags — for Strata that is the Python front,
            // which is not necessarily the first process to establish this
            // endpoint (its helpers share the cmdline shape without the config
            // path), so a slot that already has a key keeps it and one that
            // does not takes the first one found.
            let api_key = parse_api_key_from_args(&cmd, pid);
            match seen_endpoints.get(&endpoint) {
                Some(&slot) => {
                    detected[slot].pids.push(pid);
                    if detected[slot].api_key.is_none() {
                        detected[slot].api_key = api_key;
                    }
                }
                None => {
                    seen_endpoints.insert(endpoint.clone(), detected.len());
                    detected.push(DetectedEngine {
                        engine_type: engine_type.clone(),
                        endpoint,
                        deployment_mode: DeploymentMode::Native,
                        served_model,
                        pids: vec![pid],
                        container_id: None,
                        log_file: parse_log_file_from_args(&cmd),
                        api_key,
                    });
                }
            }
        }
    }

    // vLLM's API-server process rarely holds the CUDA context itself — the
    // engine-core / tensor-parallel worker child processes do — so NVML's
    // compute-process list must be matched against the whole process tree,
    // not just the detected root PID.
    if !detected.is_empty() {
        let processes: Vec<(u32, Option<u32>)> = sys
            .processes()
            .iter()
            .map(|(pid, proc_)| (pid.as_u32(), proc_.parent().map(|pp| pp.as_u32())))
            .collect();
        for d in &mut detected {
            d.pids = expand_pid_tree(&d.pids, &processes);
        }
    }

    detected
}

/// Expand root PIDs to the full set including every descendant process,
/// given `(pid, parent_pid)` pairs for all processes on the host. Returned
/// sorted and deduplicated; cycles in the parent data are tolerated.
fn expand_pid_tree(roots: &[u32], processes: &[(u32, Option<u32>)]) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for &(pid, parent) in processes {
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(pid);
        }
    }

    let mut seen: HashSet<u32> = HashSet::new();
    let mut queue: Vec<u32> = roots.iter().copied().filter(|&p| seen.insert(p)).collect();
    let mut result = queue.clone();
    while let Some(pid) = queue.pop() {
        for &child in children.get(&pid).map(Vec::as_slice).unwrap_or_default() {
            if seen.insert(child) {
                result.push(child);
                queue.push(child);
            }
        }
    }
    result.sort_unstable();
    result
}

/// Split raw `/proc/<pid>/cmdline` bytes (NUL-separated) into arguments.
/// Lossy UTF-8: command lines in practice are ASCII (paths, flags, model ids);
/// a non-UTF-8 byte only ever degrades the model *hint*, never the endpoint.
fn cmdline_bytes_to_args(raw: &[u8]) -> Vec<OsString> {
    raw.split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| OsString::from(String::from_utf8_lossy(a).into_owned()))
        .collect()
}

/// Fallback command-line read straight from `/proc/<pid>/cmdline` for a
/// process whose sysinfo entry carries no command line. `None` when the file
/// is missing or empty (thread views, kernel threads, gone processes).
#[cfg(target_os = "linux")]
fn read_proc_cmdline(pid: u32) -> Option<Vec<OsString>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args = cmdline_bytes_to_args(&raw);
    (!args.is_empty()).then_some(args)
}

#[cfg(not(target_os = "linux"))]
fn read_proc_cmdline(_pid: u32) -> Option<Vec<OsString>> {
    None
}

/// Parse `--port` and `--host` from a process's command-line arguments.
/// Returns a constructed endpoint if at least `--port` is found, otherwise
/// falls back to the default.
/// The endpoint a Basalt front was configured to serve on, read from the
/// `--config` JSON it was launched with.
///
/// `basalt serve --config FILE` keeps the port in the file (`{"server":
/// {"port": 8080}}`; `serve/config.py` accepts only a `server` and an `engine`
/// section) instead of passing `--port`, so the command line carries no port at
/// all and every such engine lands on the default — silently the wrong endpoint,
/// since Basalt's default is llama-server's 8080. Same trust model as
/// `parse_api_key_from_args`: the engine's own file, readable by the same user
/// that owns the command line we already parsed, and a wrong guess costs one
/// failed health probe.
///
/// `None` for any other engine, for a launch that names `--port`/`--host` (the
/// command line outranks the file), and for a config that does not read — a
/// config with no `server.port` is the normal case for the other engines.
fn basalt_config_endpoint(engine_type: &EngineType, args: &[OsString], pid: u32) -> Option<String> {
    if !matches!(engine_type, EngineType::Basalt) {
        return None;
    }
    let explicit = args.iter().any(|a| {
        let a = a.to_str().unwrap_or_default();
        a == "--port" || a == "--host" || a.starts_with("--port=") || a.starts_with("--host=")
    });
    if explicit {
        return None;
    }
    let raw =
        std::fs::read_to_string(resolve_config_path(&flag_value(args, "--config")?, pid)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let server = value.get("server")?;
    let port = server.get("port").and_then(|p| {
        p.as_u64()
            .or_else(|| p.as_str().and_then(|s| s.trim().parse().ok()))
    })?;
    // `0.0.0.0` is a bind address, not a probe target; `parse_endpoint_from_args`
    // maps it to localhost for the same reason.
    let host = server
        .get("host")
        .and_then(serde_json::Value::as_str)
        .filter(|h| !h.is_empty() && *h != "0.0.0.0")
        .unwrap_or("localhost");
    Some(format!("http://{}:{}", host, port))
}

/// Where a `--config` path points: as given when absolute, otherwise relative
/// to the engine's own cwd rather than ours.
fn resolve_config_path(config: &str, pid: u32) -> PathBuf {
    let path = std::path::Path::new(config);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::path::Path::new("/proc")
        .join(pid.to_string())
        .join("cwd")
        .join(path)
}

fn parse_endpoint_from_args(args: &[OsString], default_endpoint: &str) -> Option<String> {
    let args: Vec<String> = args
        .iter()
        .filter_map(|a| a.to_str().map(String::from))
        .collect();

    let mut host: Option<&str> = None;
    let mut port: Option<&str> = None;

    let mut i = 0;
    while i < args.len() {
        if args[i] == "--port" {
            if let Some(val) = args.get(i + 1) {
                port = Some(val.as_str());
                i += 2;
                continue;
            }
        } else if let Some(val) = args[i].strip_prefix("--port=") {
            port = Some(val);
        } else if args[i] == "--host" {
            if let Some(val) = args.get(i + 1) {
                host = Some(val.as_str());
                i += 2;
                continue;
            }
        } else if let Some(val) = args[i].strip_prefix("--host=") {
            host = Some(val);
        }
        i += 1;
    }

    // Only build a custom endpoint if we found at least one flag
    if port.is_some() || host.is_some() {
        let h = host.unwrap_or("localhost");
        // Treat 0.0.0.0 as localhost for probing purposes
        let h = if h == "0.0.0.0" { "localhost" } else { h };
        let p = port.unwrap_or("8000");
        Some(format!("http://{}:{}", h, p))
    } else {
        Some(default_endpoint.to_string())
    }
}

/// Parse the served model id from a vLLM process's command-line arguments.
///
/// Recognizes:
///   * `--model <id>` / `--model=<id>` (canonical vLLM flag)
///   * Positional `serve <id>` (matches `vllm serve unsloth/Llama-3.2-1B-Instruct`
///     and `python -m vllm.entrypoints.openai.api_server serve <id>`)
///
/// The `--model` flag is preferred when both forms appear — it is what vLLM
/// itself treats as authoritative.
fn parse_model_from_args(args: &[OsString]) -> Option<String> {
    let args: Vec<String> = args
        .iter()
        .filter_map(|a| a.to_str().map(String::from))
        .collect();

    // First pass: explicit --model flag.
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--model" {
            if let Some(val) = args.get(i + 1) {
                if !val.is_empty() && !val.starts_with('-') {
                    return Some(val.clone());
                }
            }
        } else if let Some(val) = args[i].strip_prefix("--model=") {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
        i += 1;
    }

    // Second pass: positional `serve <id>` after a vllm entrypoint token.
    for (idx, arg) in args.iter().enumerate() {
        let is_vllm_entry =
            arg == "vllm" || arg.ends_with("/vllm") || arg.contains("vllm.entrypoints");
        if !is_vllm_entry {
            continue;
        }
        // Find the `serve` subcommand after the entrypoint token.
        if let Some(serve_idx) = args.iter().enumerate().skip(idx + 1).find_map(|(j, a)| {
            if a == "serve" {
                Some(j)
            } else {
                None
            }
        }) {
            if let Some(val) = args.get(serve_idx + 1) {
                if !val.is_empty() && !val.starts_with('-') {
                    return Some(val.clone());
                }
            }
        }
    }

    None
}

/// Parse the served model id from a pre-joined command string (used by Docker
/// `container.command` and `docker top` output rows). Accepts the same shapes
/// as [`parse_model_from_args`].
///
/// Only reachable from the Linux Docker path in normal builds, but the unit
/// tests exercise it on every platform — hence the `test` cfg.
#[cfg(any(target_os = "linux", test))]
fn parse_model_from_command_str(cmd: &str) -> Option<String> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();

    // First pass: explicit --model flag.
    for (i, part) in parts.iter().enumerate() {
        if *part == "--model" {
            if let Some(val) = parts.get(i + 1) {
                if !val.is_empty() && !val.starts_with('-') {
                    return Some((*val).to_string());
                }
            }
        } else if let Some(val) = part.strip_prefix("--model=") {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }

    // Second pass: positional `serve <id>` after a vllm entrypoint token.
    for (idx, part) in parts.iter().enumerate() {
        let is_vllm_entry =
            *part == "vllm" || part.ends_with("/vllm") || part.contains("vllm.entrypoints");
        if !is_vllm_entry {
            continue;
        }
        if let Some(serve_idx) = parts.iter().enumerate().skip(idx + 1).find_map(|(j, a)| {
            if *a == "serve" {
                Some(j)
            } else {
                None
            }
        }) {
            if let Some(val) = parts.get(serve_idx + 1) {
                if !val.is_empty() && !val.starts_with('-') {
                    return Some((*val).to_string());
                }
            }
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Layer 2: Docker scan
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub async fn detect_docker_engines() -> Vec<DetectedEngine> {
    use bollard::query_parameters::{ListContainersOptions, TopOptionsBuilder};
    use bollard::Docker;

    let docker = match Docker::connect_with_local_defaults() {
        Ok(d) => d,
        Err(e) => {
            // Elevated to info: if multi-instance containerized vLLM isn't being
            // picked up, the operator needs to know Docker discovery failed.
            // Common cause: spark-dashboard user not in `docker` group, or the
            // service was started before that group change took effect
            // (`sudo systemctl restart spark-dashboard` usually fixes it).
            tracing::info!(
                "Docker detection unavailable (is spark-dashboard in the `docker` group \
                 and is the socket at /var/run/docker.sock?): {}",
                e
            );
            return vec![];
        }
    };

    let opts = ListContainersOptions {
        all: false, // only running containers
        ..Default::default()
    };

    let containers = match docker.list_containers(Some(opts)).await {
        Ok(c) => c,
        Err(e) => {
            tracing::info!(
                "Failed to list Docker containers (permission/socket issue?): {}",
                e
            );
            return vec![];
        }
    };

    let mut detected = Vec::new();

    for container in &containers {
        let image = container
            .image
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        let command = container
            .command
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();

        // The image and the container's entrypoint are trustworthy signals on
        // their own. A container *name* is not: names are operator-chosen and
        // commonly include an engine name for unrelated sidecars (a reverse
        // proxy called "vllm-proxy"), so a name match is only a candidate —
        // confirmed below by finding an actual engine process inside it.
        //
        // The name has to count for something, though: a container built from a
        // private image, started with `sleep infinity` and given an engine by
        // hand is otherwise invisible to the dashboard entirely.
        let names = container.names.as_deref().unwrap_or_default();
        let (engine_type, trusted) = match container_engine_type(&image, &command, names) {
            Some(v) => v,
            None => continue,
        };

        // 1. Try port from Docker port mappings (works for -p / port-forwarding)
        let mapped_port = container
            .ports
            .as_ref()
            .and_then(|ports| ports.iter().find_map(|p| p.public_port));

        // 2. Try port + model from the container's own command string
        let container_cmd = container.command.as_deref().unwrap_or_default();
        let cmd_port = parse_port_from_command_str(container_cmd);
        let cmd_model = parse_model_from_command_str_engine(container_cmd, &engine_type);

        let port = mapped_port.map(|p| p.to_string()).or(cmd_port);

        // 3. Inspect the actual processes running inside the container via
        //    `docker top`. Always queried when a container id is known: its rows
        //    carry the *host-namespace* PIDs (the namespace NVML reports) used
        //    for GPU association, and double as the fallback source for the port
        //    (host networking + `sleep infinity` containers) and the model
        //    argument, since `container.command` is just the container's
        //    *entrypoint* and often omits the child vllm-serve args.
        let mut pids: Vec<u32> = Vec::new();
        let mut saw_engine_process = false;
        let (port, served_model) = {
            let container_id = container.id.as_deref().unwrap_or_default();
            if container_id.is_empty() {
                (port, cmd_model)
            } else {
                let top_opts = TopOptionsBuilder::default().ps_args("-eo pid,args").build();
                match docker.top_processes(container_id, Some(top_opts)).await {
                    Ok(top) => {
                        let mut found_port = port;
                        let mut found_model = cmd_model;
                        if let Some(procs) = top.processes.as_ref() {
                            for row in procs {
                                if let Some(pid) = parse_pid_from_top_row(row) {
                                    pids.push(pid);
                                }
                                let line = row.join(" ");
                                if is_engine_process(&line, &engine_type) {
                                    saw_engine_process = true;
                                }
                                if found_port.is_none() {
                                    if let Some(p) = parse_port_from_command_str(&line) {
                                        tracing::debug!(
                                            "Docker top: found port {} in: {}",
                                            p,
                                            line
                                        );
                                        found_port = Some(p);
                                    }
                                }
                                if found_model.is_none() {
                                    if let Some(m) =
                                        parse_model_from_command_str_engine(&line, &engine_type)
                                    {
                                        tracing::debug!(
                                            "Docker top: found model {} in: {}",
                                            m,
                                            line
                                        );
                                        found_model = Some(m);
                                    }
                                }
                            }
                        }
                        (found_port, found_model)
                    }
                    Err(e) => {
                        tracing::debug!("docker top failed for {}: {}", container_id, e);
                        (port, cmd_model)
                    }
                }
            }
        };
        pids.sort_unstable();
        pids.dedup();

        // A container that only matched by name has to prove itself. Nothing
        // that merely calls itself an engine name becomes an engine.
        if !trusted && !saw_engine_process {
            tracing::debug!(
                "Container named like {} (image={}) runs no engine process; skipping",
                engine_type,
                container.image.as_deref().unwrap_or("?"),
            );
            continue;
        }

        // No port anywhere — no published binding, no `--port` in the command,
        // none in the container's process list — means vLLM is on its own
        // default. That is the normal shape of a host-networked container: it
        // publishes nothing, because it is already on the host's ports.
        //
        // Guessing is safe here and dropping the container is not. The health
        // probe below rejects a candidate whose `/health` does not answer, so a
        // wrong guess costs one request and corrects itself, while a container
        // dropped for having no port is invisible to the dashboard for good —
        // engine, metrics and logs alike.
        let (endpoint, guessed) = docker_endpoint(port.as_deref());
        tracing::debug!(
            "Docker {} candidate: image={}, endpoint={}{}, model={:?}",
            engine_type,
            container.image.as_deref().unwrap_or("?"),
            endpoint,
            if guessed { " (default port)" } else { "" },
            served_model,
        );
        detected.push(DetectedEngine {
            engine_type,
            endpoint,
            deployment_mode: DeploymentMode::Docker,
            served_model,
            pids,
            container_id: container.id.clone(),
            log_file: None,
            api_key: None,
        });
    }

    detected
}

/// Parse the host-namespace PID from a `docker top` row produced with
/// `ps_args("-eo pid,args")` — the PID is the first column. Returns `None`
/// for the header row ("PID") or malformed rows.
///
/// Only reachable from the Linux Docker path in normal builds, but the unit
/// tests exercise it on every platform — hence the `test` cfg.
/// Which engine (if any) a container is most likely running, from its image and
/// command (trusted signals) and name (weak signal). Returns `(EngineType,
/// trusted)` where `trusted` is true when the image/command matched (strong)
/// and false when only the container name matched (the caller must then prove
/// it via an engine process match).
#[cfg(any(target_os = "linux", test))]
fn container_engine_type(
    image: &str,
    command: &str,
    names: &[String],
) -> Option<(EngineType, bool)> {
    let named_vllm = names.iter().any(|n| n.to_lowercase().contains("vllm"));
    let named_llama = names.iter().any(|n| n.to_lowercase().contains("llama"));
    let named_strata = names.iter().any(|n| n.to_lowercase().contains("strata"));
    let named_infernix = names.iter().any(|n| n.to_lowercase().contains("infernix"));
    let named_basalt = names.iter().any(|n| n.to_lowercase().contains("basalt"));
    let is_vllm = image.contains("vllm") || command.contains("vllm");
    let is_llama = image.contains("llama.cpp") || command.contains("llama-server");
    let is_strata = image.contains("strata") || command.contains("strata");
    let is_infernix = image.contains("infernix") || command.contains("infernix-serve");
    let is_basalt = image.contains("basalt") || command.contains("basalt");
    if is_vllm {
        Some((EngineType::Vllm, true))
    } else if is_llama {
        Some((EngineType::LlamaCpp, true))
    } else if is_basalt {
        // Before Strata: Basalt descends from it, so a Basalt image can carry
        // Strata paths, and the fork is the more specific claim.
        Some((EngineType::Basalt, true))
    } else if is_strata {
        Some((EngineType::Strata, true))
    } else if is_infernix {
        Some((EngineType::Infernix, true))
    } else if named_vllm {
        Some((EngineType::Vllm, false))
    } else if named_llama {
        Some((EngineType::LlamaCpp, false))
    } else if named_basalt {
        Some((EngineType::Basalt, false))
    } else if named_strata {
        Some((EngineType::Strata, false))
    } else if named_infernix {
        Some((EngineType::Infernix, false))
    } else {
        None
    }
}

/// Whether a `docker top` row's command line is a process for `engine_type`.
#[cfg(any(target_os = "linux", test))]
fn is_engine_process(line: &str, engine_type: &EngineType) -> bool {
    match engine_type {
        EngineType::Vllm => is_vllm_process(line),
        EngineType::LlamaCpp => line
            .split_whitespace()
            .any(|arg| arg == "llama-server" || arg.ends_with("/llama-server")),
        EngineType::Strata => line.split_whitespace().any(|arg| {
            arg == "strata" || arg.ends_with("/strata") || arg.ends_with("serve/server.py")
        }),
        EngineType::Basalt => line
            .split_whitespace()
            .any(|arg| arg == "basalt" || arg.ends_with("/basalt")),
        EngineType::Infernix => line
            .split_whitespace()
            .any(|arg| arg == "infernix-serve" || arg.ends_with("/infernix-serve")),
    }
}

/// Parse the model identifier from a pre-joined command string for `engine_type`
/// (the vLLM parser for vLLM, the llama.cpp parser for llama.cpp).
#[cfg(any(target_os = "linux", test))]
fn parse_model_from_command_str_engine(cmd: &str, engine_type: &EngineType) -> Option<String> {
    match engine_type {
        EngineType::Vllm => parse_model_from_command_str(cmd),
        EngineType::Strata => None,
        // Basalt names its artifact with `--model`, the flag that parser reads.
        EngineType::Basalt => parse_model_from_command_str(cmd),
        EngineType::Infernix => None,
        EngineType::LlamaCpp => {
            let parts: Vec<&str> = cmd.split_whitespace().collect();
            for (i, p) in parts.iter().enumerate() {
                if *p == "-m" || *p == "-hf" {
                    if let Some(val) = parts.get(i + 1) {
                        if !val.is_empty() && !val.starts_with('-') {
                            return Some(val.to_string());
                        }
                    }
                }
            }
            None
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_pid_from_top_row(row: &[String]) -> Option<u32> {
    row.first().and_then(|cell| cell.trim().parse::<u32>().ok())
}

/// Parse the model identifier from a **llama.cpp** `llama-server` command line.
/// llama.cpp takes the model via `-m`/`--model <path>` (a local GGUF file) or
/// `-hf <repo>` (an Hugging Face repo id); `-m` is preferred. Returns the raw
/// value — the adapter reduces it to a display name.
fn parse_model_from_args_llama(args: &[OsString]) -> Option<String> {
    let args: Vec<String> = args
        .iter()
        .filter_map(|a| a.to_str().map(String::from))
        .collect();
    for (idx, arg) in args.iter().enumerate() {
        // Space form: `-m <path>`, `-hf <repo>`.
        if (arg == "-m" || arg == "-hf") && idx + 1 < args.len() {
            let val = &args[idx + 1];
            if !val.is_empty() && !val.starts_with('-') {
                return Some(val.clone());
            }
        }
        // Equals form: `-m=<path>`, `--model=<path>`, `-hf=<repo>`.
        for flag in ["-m=", "--model=", "-hf="] {
            if let Some(val) = arg.strip_prefix(flag) {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Parse the log-file path from a `llama-server` command line: `-f`/`--log-file
/// <path>` (server.cpp's log flag — the model flag is `-m`, so `-f` is free
/// for logs here). Other engines have no such flag; `None` means no native
/// log source.
fn parse_log_file_from_args(args: &[OsString]) -> Option<String> {
    let args: Vec<String> = args
        .iter()
        .filter_map(|a| a.to_str().map(String::from))
        .collect();
    for (idx, arg) in args.iter().enumerate() {
        if (arg == "-f" || arg == "--log-file") && idx + 1 < args.len() {
            let val = &args[idx + 1];
            if !val.is_empty() && !val.starts_with('-') {
                return Some(val.clone());
            }
        }
        for flag in ["-f=", "--log-file="] {
            if let Some(val) = arg.strip_prefix(flag) {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Parse `--model` value from a command string (space-separated).
#[cfg(target_os = "linux")]
fn parse_port_from_command_str(cmd: &str) -> Option<String> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    for (i, part) in parts.iter().enumerate() {
        if *part == "--port" {
            if let Some(val) = parts.get(i + 1) {
                if val.parse::<u16>().is_ok() {
                    return Some(val.to_string());
                }
            }
        } else if let Some(val) = part.strip_prefix("--port=") {
            if val.parse::<u16>().is_ok() {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub async fn detect_docker_engines() -> Vec<DetectedEngine> {
    tracing::debug!("Docker engine detection stubbed on non-Linux");
    vec![]
}

// ---------------------------------------------------------------------------
// Layer 3: API health probe
// ---------------------------------------------------------------------------

/// Verify that a candidate engine's API is actually responding.
async fn probe_engine(client: &reqwest::Client, candidate: &DetectedEngine) -> bool {
    let timeout = Duration::from_secs(2);

    match candidate.engine_type {
        // All engines expose the same liveness endpoint.
        EngineType::Vllm | EngineType::LlamaCpp | EngineType::Infernix => {
            // GET /health -- 200 = healthy
            client
                .get(format!("{}/health", candidate.endpoint))
                .timeout(timeout)
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false)
        }
        // Strata and its fork Basalt answer `/health` the same way and name
        // themselves in the reply, and they have to be told apart: their
        // `/metrics` payloads differ (only Strata ships lifetime totals), so a
        // candidate typed as the wrong one reads as a Running engine with no
        // metrics at all — the failure mode both adapters document. The name in
        // the body is the one signal an image tag or a command line cannot
        // fake, and it is readable even when an API key gates everything else.
        EngineType::Strata | EngineType::Basalt => {
            let expected = match candidate.engine_type {
                EngineType::Basalt => "basalt",
                _ => "strata",
            };
            let resp = match client
                .get(format!("{}/health", candidate.endpoint))
                .timeout(timeout)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r,
                _ => return false,
            };
            let found = resp.json::<serde_json::Value>().await.ok().and_then(|v| {
                v.get("service")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
            service_matches(found.as_deref(), expected)
        }
    }
}

/// Whether a `/health` reply's `service` name is compatible with `expected`.
///
/// A missing or non-string name passes: a front old enough not to label itself
/// must not be dropped, because the cost of dropping is an engine the operator
/// cannot see, while a wrong type still fails the metrics poll loudly. Only a
/// name that contradicts the candidate rejects it.
fn service_matches(found: Option<&str>, expected: &str) -> bool {
    match found {
        Some(name) => name.eq_ignore_ascii_case(expected),
        None => true,
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn to_args(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn cmdline_bytes_split_on_nuls_and_drop_trailing_separator() {
        let raw = b"/app/venv/bin/python3.12\x00/app/venv/bin/vllm\x00serve\x00--port\x008080\x00";
        let args = cmdline_bytes_to_args(raw);
        assert_eq!(
            args.iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec![
                "/app/venv/bin/python3.12",
                "/app/venv/bin/vllm",
                "serve",
                "--port",
                "8080"
            ],
        );
    }

    #[test]
    fn cmdline_bytes_empty_or_blank_are_no_args() {
        assert!(cmdline_bytes_to_args(b"").is_empty());
        assert!(cmdline_bytes_to_args(b"\x00").is_empty());
    }

    #[test]
    fn parsed_cmdline_fallback_args_yield_endpoint_model_and_vllm_match() {
        let raw = b"/app/venv/bin/python3.12\x00/app/venv/bin/vllm\x00serve\x00--host\x000.0.0.0\x00--port\x008080\x00--model\x00Qwen/Qwen3-8B\x00";
        let args = cmdline_bytes_to_args(raw);
        assert_eq!(
            parse_endpoint_from_args(&args, "http://localhost:8000").as_deref(),
            Some("http://localhost:8080"),
        );
        assert_eq!(
            parse_model_from_args(&args).as_deref(),
            Some("Qwen/Qwen3-8B"),
        );
        assert!(is_vllm_process(
            &args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }

    #[test]
    fn parses_positional_serve_arg() {
        let args = to_args(&["vllm", "serve", "unsloth/Llama-3.2-1B-Instruct"]);
        assert_eq!(
            parse_model_from_args(&args).as_deref(),
            Some("unsloth/Llama-3.2-1B-Instruct"),
        );
    }

    #[test]
    fn parses_explicit_model_flag() {
        let args = to_args(&[
            "python",
            "-m",
            "vllm.entrypoints.openai.api_server",
            "--model",
            "Qwen/Qwen2.5-3B-Instruct",
        ]);
        assert_eq!(
            parse_model_from_args(&args).as_deref(),
            Some("Qwen/Qwen2.5-3B-Instruct"),
        );
    }

    #[test]
    fn prefers_model_flag_over_positional_and_handles_equals_form() {
        // `--model=` wins and the trailing `--port` is not misread as a value.
        let args = to_args(&[
            "vllm",
            "serve",
            "--model=mistralai/Mistral-7B",
            "--port",
            "8001",
        ]);
        assert_eq!(
            parse_model_from_args(&args).as_deref(),
            Some("mistralai/Mistral-7B"),
        );
    }

    #[test]
    fn returns_none_when_serve_has_no_positional() {
        let args = to_args(&["vllm", "serve"]);
        assert_eq!(parse_model_from_args(&args), None);
    }

    #[test]
    fn command_str_parses_positional_serve() {
        assert_eq!(
            parse_model_from_command_str("vllm serve google/gemma-2-2b-it --port 8002").as_deref(),
            Some("google/gemma-2-2b-it"),
        );
    }

    #[test]
    fn command_str_parses_explicit_model_equals_flag() {
        assert_eq!(
            parse_model_from_command_str(
                "python -m vllm.entrypoints.openai.api_server --model=meta-llama/Llama-3.1-8B-Instruct",
            )
            .as_deref(),
            Some("meta-llama/Llama-3.1-8B-Instruct"),
        );
    }

    #[test]
    fn command_str_returns_none_for_unrelated_command() {
        assert_eq!(parse_model_from_command_str("sleep infinity"), None);
    }

    fn to_row(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn top_row_pid_is_parsed_from_first_column() {
        assert_eq!(
            parse_pid_from_top_row(&to_row(&["4242", "vllm serve --port 8000"])),
            Some(4242),
        );
    }

    #[test]
    fn top_row_header_and_malformed_rows_yield_none() {
        assert_eq!(parse_pid_from_top_row(&to_row(&["PID", "COMMAND"])), None);
        assert_eq!(parse_pid_from_top_row(&[]), None);
    }

    #[test]
    fn pid_tree_includes_children_and_grandchildren() {
        // 100 (root) -> 101 -> 102, plus unrelated 200 -> 201.
        let processes = vec![
            (100, Some(1)),
            (101, Some(100)),
            (102, Some(101)),
            (200, Some(1)),
            (201, Some(200)),
        ];
        assert_eq!(expand_pid_tree(&[100], &processes), vec![100, 101, 102]);
    }

    #[test]
    fn pid_tree_without_children_returns_only_roots() {
        let processes = vec![(100, Some(1)), (200, Some(1))];
        assert_eq!(expand_pid_tree(&[100], &processes), vec![100]);
    }

    #[test]
    fn pid_tree_tolerates_parent_cycles() {
        // Degenerate parent data forming a cycle must not loop forever.
        let processes = vec![(100, Some(101)), (101, Some(100))];
        assert_eq!(expand_pid_tree(&[100], &processes), vec![100, 101]);
    }

    fn candidate(endpoint: &str, mode: DeploymentMode, pids: &[u32]) -> DetectedEngine {
        DetectedEngine {
            engine_type: EngineType::Vllm,
            endpoint: endpoint.to_string(),
            deployment_mode: mode,
            served_model: None,
            pids: pids.to_vec(),
            container_id: None,
            log_file: None,
            api_key: None,
        }
    }

    #[test]
    fn a_vllm_server_process_is_recognized_in_its_several_launch_forms() {
        assert!(is_vllm_process(
            "/usr/bin/python3 /usr/local/bin/vllm serve Qwen/Qwen3-8B"
        ));
        assert!(is_vllm_process("vllm serve mistralai/Mistral-7B"));
        assert!(is_vllm_process(
            "python -m vllm.entrypoints.openai.api_server --port 8001"
        ));
    }

    #[test]
    fn a_process_that_merely_mentions_vllm_is_not_a_server() {
        // What the container-name signal has to be protected against: a proxy
        // or a shell that has the word in its arguments but serves nothing.
        assert!(!is_vllm_process("nginx: master process /usr/sbin/nginx"));
        assert!(!is_vllm_process("sleep infinity"));
        assert!(!is_vllm_process("/bin/sh -c echo starting vllm-proxy"));
        assert!(!is_vllm_process("tail -f /var/log/vllm.log"));
    }

    #[test]
    fn docker_endpoint_uses_the_port_detection_found() {
        assert_eq!(
            docker_endpoint(Some("8001")),
            ("http://localhost:8001".to_string(), false)
        );
    }

    #[test]
    fn docker_endpoint_assumes_vllms_default_when_no_port_is_readable() {
        // The host-networked container: it publishes no ports because it is
        // already on the host's, and it was started without an explicit
        // --port. Before this it was dropped from detection entirely, which
        // took its metrics and its logs with it.
        assert_eq!(
            docker_endpoint(None),
            ("http://localhost:8000".to_string(), true)
        );
    }

    #[test]
    fn docker_merge_unions_pids_and_upgrades_mode() {
        let mut candidates = vec![candidate(
            "http://localhost:8000",
            DeploymentMode::Native,
            &[100, 101],
        )];
        let docker = vec![candidate(
            "http://localhost:8000",
            DeploymentMode::Docker,
            &[101, 102],
        )];
        merge_docker_candidates(&mut candidates, docker);

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].deployment_mode, DeploymentMode::Docker);
        assert_eq!(candidates[0].pids, vec![100, 101, 102]);
    }

    #[test]
    fn docker_merge_keeps_distinct_endpoints_separate() {
        let mut candidates = vec![candidate(
            "http://localhost:8000",
            DeploymentMode::Native,
            &[100],
        )];
        let docker = vec![candidate(
            "http://localhost:8001",
            DeploymentMode::Docker,
            &[200],
        )];
        merge_docker_candidates(&mut candidates, docker);

        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].pids, vec![100]);
        assert_eq!(candidates[1].pids, vec![200]);
    }

    #[test]
    fn llama_model_from_args_parses_m_and_hf_flags() {
        // `-m <path>` (local GGUF), `-hf <repo>`, and the `-m=<path>` form.
        assert_eq!(
            parse_model_from_args_llama(&to_args(&[
                "llama-server",
                "-m",
                "/models/Qwen3-27B-IQ3_S.gguf",
                "-ngl",
                "99",
            ]))
            .as_deref(),
            Some("/models/Qwen3-27B-IQ3_S.gguf"),
        );
        assert_eq!(
            parse_model_from_args_llama(&to_args(&["llama-server", "-m=/m/model.gguf"])).as_deref(),
            Some("/m/model.gguf"),
        );
        // A path with spaces is a single argv element and is returned whole.
        assert_eq!(
            parse_model_from_args_llama(&to_args(&["llama-server", "-m", "/a/b c/d.gguf",]))
                .as_deref(),
            Some("/a/b c/d.gguf"),
        );
    }

    #[test]
    fn llama_model_from_args_none_when_absent() {
        assert_eq!(
            parse_model_from_args_llama(&to_args(&["llama-server", "--port", "8080"])),
            None
        );
    }

    /// The dashboard must never appear as an engine — not this process, and not
    /// a second instance. sysinfo reports each thread as its own process view
    /// carrying the same argv, so a PID comparison alone leaves them behind, and
    /// a `--engine strata` launch then surfaces a dashboard as a Running engine
    /// on its own port.
    #[test]
    fn dashboard_processes_are_never_engines() {
        let exe = std::env::current_exe().unwrap();
        assert!(is_dashboard_process(&[exe.clone().into_os_string()]));
        // same file, spelled relative to cwd (how a `target/debug/...` launch
        // arrives in argv[0])
        let relative = std::path::absolute(&exe)
            .unwrap()
            .strip_prefix(std::env::current_dir().unwrap())
            .expect("test binary under cwd")
            .to_path_buf();
        assert!(is_dashboard_process(&[
            relative.into_os_string(),
            "--engine".into(),
            "strata".into(),
        ]));
        assert!(is_dashboard_process(&[
            exe.clone().into_os_string(),
            "--port".into(),
            "8080".into()
        ]));
        // a different build of the dashboard (the packaged service next to a
        // dev run) is still not an engine
        assert!(is_dashboard_process(&[
            "/usr/local/bin/spark-dashboard".into(),
            "--engine".into(),
            "strata".into()
        ]));
        // an engine launch, and a binary that merely looks like ours
        assert!(!is_dashboard_process(&[
            "/home/splunk/.strata/engine/strata".into(),
            "--serve".into()
        ]));
        assert!(!is_dashboard_process(&["spark-dashboard-not-us".into()]));
        assert!(!is_dashboard_process(&[]));
    }

    #[test]
    fn cmdline_matches_engine_is_engine_specific() {
        assert!(cmdline_matches_engine(
            "/x/bin/llama-server",
            &EngineType::LlamaCpp
        ));
        assert!(cmdline_matches_engine(
            "llama-server",
            &EngineType::LlamaCpp
        ));
        assert!(!cmdline_matches_engine("llama-server", &EngineType::Vllm));
        assert!(cmdline_matches_engine("vllm", &EngineType::Vllm));
    }

    /// The key a key-gated Strata front serves with is in the `--config` file
    /// it was started with, and `/metrics` 401s without it — so this is what
    /// turns “detected, no metrics” into a working engine.
    #[test]
    fn api_key_comes_from_the_launch_flag_or_the_config_it_points_at() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            path
        };
        let single = write("one.json", r#"{"port": 18500, "api_key": "secret-abc"}"#);
        let multi = write("multi.json", r#"{"api_key": ["none", "k2"]}"#);
        let open = write("open.json", r#"{"api_key": "none"}"#);
        let front = |path: &std::path::Path| {
            to_args(&[
                "python3.12",
                "-m",
                "serve.server",
                "--engine",
                "strata",
                "--host",
                "127.0.0.1",
                "--port",
                "18500",
                "--config",
                path.to_str().unwrap(),
            ])
        };

        assert_eq!(
            parse_api_key_from_args(&front(&single), std::process::id()).as_deref(),
            Some("secret-abc")
        );
        // multi-key form: the first entry that is a key, not "none"
        assert_eq!(
            parse_api_key_from_args(&front(&multi), std::process::id()).as_deref(),
            Some("k2")
        );
        // an owner who chose to serve without a key stays keyless
        assert_eq!(
            parse_api_key_from_args(&front(&open), std::process::id()),
            None
        );
        // --api-key on the command line wins and needs no file read
        assert_eq!(
            parse_api_key_from_args(
                &to_args(&["serve.server", "--engine", "strata", "--api-key", "direct"]),
                std::process::id()
            )
            .as_deref(),
            Some("direct")
        );
        // no config flag, an unreadable config, and a config with no key are
        // all “nothing discovered”, not an error
        assert_eq!(
            parse_api_key_from_args(&to_args(&["serve.server", "--port", "18500"]), 1),
            None
        );
        assert_eq!(
            parse_api_key_from_args(
                &to_args(&["serve.server", "--config", "/nonexistent/x.json"]),
                1
            ),
            None
        );
        assert_eq!(
            parse_api_key_from_args(&front(&write("nokey.json", r#"{"port": 18500}"#)), 1),
            None
        );
    }

    /// A discovered token must not be reachable through `{:?}` — the detection
    /// layer's candidates end up in log lines.
    #[test]
    fn detected_engine_debug_redacts_the_api_key() {
        let mut d = candidate("http://127.0.0.1:18500", DeploymentMode::Native, &[1]);
        d.api_key = Some("secret-abc".to_string());
        let rendered = format!("{d:?}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(!rendered.contains("secret-abc"), "{rendered}");
    }

    #[test]
    fn cmdline_matches_strata_front_and_engine() {
        // The front carries `--engine strata`; the native engine's argv[0]
        // ends with `/strata`. Neither form matches the other engines.
        assert!(cmdline_matches_engine("strata", &EngineType::Strata));
        assert!(cmdline_matches_engine(
            "/home/x/Strata/engine/strata",
            &EngineType::Strata
        ));
        assert!(!cmdline_matches_engine(
            "/home/x/Strata/engine/strata-vision",
            &EngineType::Strata
        ));
        assert!(!cmdline_matches_engine("strata", &EngineType::LlamaCpp));
    }

    #[test]
    fn strata_front_cmdline_yields_its_port() {
        let args = to_args(&[
            "/home/x/Strata/.venv/bin/python",
            "/home/x/Strata/serve/server.py",
            "--engine",
            "strata",
            "--config",
            "/home/x/Strata/strata-iq3_s.json",
            "--port",
            "8080",
        ]);
        assert_eq!(
            parse_endpoint_from_args(&args, "http://localhost:8095").as_deref(),
            Some("http://localhost:8080"),
        );
        // The native engine process carries no port — it falls to the default.
        let native = to_args(&[
            "/home/x/Strata/engine/strata",
            "--serve",
            "--pack",
            "/x/iq3_s",
        ]);
        assert_eq!(
            parse_endpoint_from_args(&native, "http://localhost:8095").as_deref(),
            Some("http://localhost:8095"),
        );
    }

    #[test]
    fn container_engine_type_recognizes_strata() {
        let named = |n: &str| vec![n.to_string()];
        assert_eq!(
            container_engine_type("strata/serve:latest", "", &[]),
            Some((EngineType::Strata, true))
        );
        assert_eq!(
            container_engine_type("img", "/app/serve/server.py --engine strata", &[]),
            Some((EngineType::Strata, true))
        );
        assert_eq!(
            container_engine_type("img", "sleep infinity", &named("strata-front")),
            Some((EngineType::Strata, false))
        );
    }

    #[test]
    fn docker_top_rows_match_strata() {
        assert!(is_engine_process(
            "1030072 /home/x/Strata/.venv/bin/python /home/x/Strata/serve/server.py --engine strata --port 8080",
            &EngineType::Strata
        ));
        assert!(is_engine_process(
            "1030213 /home/x/Strata/engine/strata --serve --pack /x/iq3_s",
            &EngineType::Strata
        ));
        assert!(!is_engine_process(
            "1 root sleep infinity",
            &EngineType::Strata
        ));
        assert!(!cmdline_matches_engine("vllm", &EngineType::LlamaCpp));
    }

    #[test]
    fn cmdline_matches_infernix_by_its_binary_alone() {
        // Infernix descends from NInfer, not llama.cpp, and reads `.infernix`
        // / `.ninfer` artifacts rather than GGUF — so nothing about a llama.cpp
        // or Strata process may claim it, and vice versa.
        assert!(cmdline_matches_engine(
            "infernix-serve",
            &EngineType::Infernix
        ));
        assert!(cmdline_matches_engine(
            "/home/x/Infernix/build/apps/infernix-serve",
            &EngineType::Infernix
        ));
        assert!(!cmdline_matches_engine(
            "infernix-serve",
            &EngineType::LlamaCpp
        ));
        assert!(!cmdline_matches_engine(
            "infernix-serve",
            &EngineType::Strata
        ));
        assert!(!cmdline_matches_engine(
            "llama-server",
            &EngineType::Infernix
        ));
    }

    /// Infernix takes the artifact path positionally and its port with the same
    /// `--port` flag the shared argument parser already understands.
    #[test]
    fn infernix_cmdline_yields_its_port() {
        let args = to_args(&[
            "/home/x/Infernix/build/apps/infernix-serve",
            "/models/qwen38.infernix",
            "--port",
            "8123",
            "--max-context",
            "262144",
        ]);
        assert_eq!(
            parse_endpoint_from_args(&args, "http://localhost:8080").as_deref(),
            Some("http://localhost:8123")
        );
        // No `--port` at all means Infernix's own default, not the fallback's.
        let no_port = to_args(&["/home/x/infernix-serve", "/models/qwen38.infernix"]);
        assert_eq!(
            parse_endpoint_from_args(&no_port, "http://localhost:8080").as_deref(),
            Some("http://localhost:8080")
        );
    }

    #[test]
    fn container_engine_type_recognizes_infernix() {
        let named = |n: &str| vec![n.to_string()];
        assert_eq!(
            container_engine_type("infernix/serve:latest", "", &[]),
            Some((EngineType::Infernix, true))
        );
        assert_eq!(
            container_engine_type("img", "/usr/local/bin/infernix-serve qwen.infernix", &[]),
            Some((EngineType::Infernix, true))
        );
        assert_eq!(
            container_engine_type("img", "sleep infinity", &named("infernix-box")),
            Some((EngineType::Infernix, false))
        );
    }

    #[test]
    fn docker_top_rows_match_infernix() {
        assert!(is_engine_process(
            "1030072 /usr/local/bin/infernix-serve /models/qwen38.infernix --port 8123",
            &EngineType::Infernix
        ));
        assert!(!is_engine_process(
            "1 root sleep infinity",
            &EngineType::Infernix
        ));
    }

    #[test]
    fn container_engine_type_prefers_image_and_command_over_name() {
        // Image signal → trusted vLLM.
        assert_eq!(
            container_engine_type("vllm/vllm-openai", "serve", &[]),
            Some((EngineType::Vllm, true))
        );
        // Command signal → trusted llama.cpp.
        assert_eq!(
            container_engine_type("ghcr.io/llama.cpp", "llama-server -m m.gguf", &[]),
            Some((EngineType::LlamaCpp, true))
        );
        // Name-only → untrusted candidate.
        let names: Vec<String> = vec!["my-llama-box".to_string()];
        assert_eq!(
            container_engine_type("busybox", "sleep infinity", &names),
            Some((EngineType::LlamaCpp, false))
        );
        // No signal at all.
        assert_eq!(container_engine_type("nginx", "nginx", &[]), None);
    }

    #[test]
    fn is_engine_process_recognizes_llama_server_rows() {
        assert!(is_engine_process(
            "1234 /usr/local/bin/llama-server -m m.gguf",
            &EngineType::LlamaCpp
        ));
        assert!(!is_engine_process(
            "1234 sleep infinity",
            &EngineType::LlamaCpp
        ));
        assert!(!is_engine_process(
            "1234 /usr/local/bin/llama-server -m m.gguf",
            &EngineType::Vllm
        ));
    }

    #[test]
    fn command_str_engine_parses_llama_model_from_docker_top_line() {
        assert_eq!(
            parse_model_from_command_str_engine(
                "llama-server -m /models/Qwen3-27B.gguf --port 8080",
                &EngineType::LlamaCpp,
            )
            .as_deref(),
            Some("/models/Qwen3-27B.gguf"),
        );
    }

    /// Basalt is a Strata fork that runs the same two-process shape, so the
    /// fork has to be claimed by its own binary and never by Strata's rule (or
    /// the Strata adapter is pointed at a reply it cannot parse).
    #[test]
    fn cmdline_matches_basalt_engine_and_front() {
        // The native engine's argv[0], and the front's `--engine-bin` value.
        assert!(cmdline_matches_engine("basalt", &EngineType::Basalt));
        assert!(cmdline_matches_engine(
            "/home/x/basalt/bin/basalt",
            &EngineType::Basalt
        ));
        // Neither the model artifact nor the config file names the binary.
        assert!(!cmdline_matches_engine(
            "/home/x/basalt/models/Qwen3.8-FN-NVFP4.basalt",
            &EngineType::Basalt
        ));
        assert!(!cmdline_matches_engine(
            "/home/x/basalt/basalt_config.json",
            &EngineType::Basalt
        ));
        assert!(!cmdline_matches_engine("basalt", &EngineType::Strata));
        assert!(!cmdline_matches_engine(
            "/home/x/basalt/bin/basalt",
            &EngineType::LlamaCpp
        ));
        assert!(!cmdline_matches_engine(
            "/home/x/Strata/engine/strata",
            &EngineType::Basalt
        ));
    }

    /// The front process is `python`, matched only by the `--engine-bin` value
    /// it carries; the native engine is matched by its name.
    #[test]
    fn docker_top_rows_match_basalt() {
        assert!(is_engine_process(
            "2717376 /home/x/basalt/.venv/bin/python -m serve.server --engine-bin /home/x/basalt/bin/basalt --config /home/x/basalt/basalt_config.json",
            &EngineType::Basalt
        ));
        assert!(is_engine_process(
            "2717603 /home/x/basalt/bin/basalt --serve --model /home/x/basalt/models/Qwen3.8-FN-NVFP4.basalt --gpu 0",
            &EngineType::Basalt
        ));
        assert!(!is_engine_process(
            "1 root sleep infinity",
            &EngineType::Basalt
        ));
        // The fork's rows must not read as the parent's.
        assert!(!is_engine_process(
            "2717603 /home/x/basalt/bin/basalt --serve --model /m/Qwen.basalt",
            &EngineType::Strata
        ));
    }

    #[test]
    fn container_engine_type_recognizes_basalt() {
        let named = |n: &str| vec![n.to_string()];
        assert_eq!(
            container_engine_type("basalt/serve:latest", "", &[]),
            Some((EngineType::Basalt, true))
        );
        assert_eq!(
            container_engine_type(
                "img",
                "python -m serve.server --engine-bin /app/bin/basalt",
                &[]
            ),
            Some((EngineType::Basalt, true))
        );
        assert_eq!(
            container_engine_type("img", "sleep infinity", &named("basalt-front")),
            Some((EngineType::Basalt, false))
        );
        // A Basalt image built on a Strata layer claims the fork, not the
        // parent, or the Strata adapter gets a totals-less reply.
        assert_eq!(
            container_engine_type(
                "basalt/from-strata:1",
                "serve.server --engine-bin /app/bin/basalt",
                &[]
            ),
            Some((EngineType::Basalt, true))
        );
    }

    /// `basalt serve --config FILE` keeps the port in the JSON, so the command
    /// line alone would leave the engine on the wrong (llama-server's) default.
    #[test]
    fn basalt_port_comes_from_its_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("basalt_config.json");
        std::fs::write(
            &config,
            r#"{"server": {"model": "models/q.basalt", "host": "0.0.0.0", "port": 8123},
                "engine": {"max-context": 262144}}"#,
        )
        .unwrap();
        let args = to_args(&[
            "/home/x/basalt/.venv/bin/python",
            "-m",
            "serve.server",
            "--engine-bin",
            "/home/x/basalt/bin/basalt",
            "--config",
            config.to_str().unwrap(),
        ]);

        assert_eq!(
            basalt_config_endpoint(&EngineType::Basalt, &args, std::process::id()).as_deref(),
            Some("http://localhost:8123"),
        );
        // Only for Basalt — Strata's config has a different shape entirely.
        assert_eq!(
            basalt_config_endpoint(&EngineType::Strata, &args, std::process::id()),
            None
        );

        // A `--port` on the command line outranks the file.
        let mut with_port = args.clone();
        with_port.push("--port".into());
        with_port.push("9001".into());
        assert_eq!(
            basalt_config_endpoint(&EngineType::Basalt, &with_port, std::process::id()),
            None
        );
        assert_eq!(
            parse_endpoint_from_args(&with_port, "http://localhost:8080").as_deref(),
            Some("http://localhost:9001"),
        );

        // A config without a `server` section is not an error, just no answer.
        std::fs::write(&config, r#"{"server": {"model": "models/q.basalt"}}"#).unwrap();
        assert_eq!(
            basalt_config_endpoint(&EngineType::Basalt, &args, std::process::id()),
            None
        );
    }

    /// The fork-vs-parent check the health probe runs. An unlabelled front is
    /// never rejected for the missing label — dropping an engine the operator
    /// can see is worse than a metrics poll that fails loudly.
    #[test]
    fn health_service_label_separates_the_forks() {
        assert!(service_matches(Some("basalt"), "basalt"));
        assert!(service_matches(Some("Basalt"), "basalt"));
        assert!(service_matches(Some("strata"), "strata"));
        assert!(!service_matches(Some("strata"), "basalt"));
        assert!(!service_matches(Some("basalt"), "strata"));
        assert!(service_matches(None, "basalt"));
        assert!(service_matches(None, "strata"));
    }
}
