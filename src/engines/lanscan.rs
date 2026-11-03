//! Opt-in discovery of inference engines on networks this host is attached to.
//!
//! Everything the dashboard knows about engines today it knows locally: process
//! tables, the Docker socket, and health probes of endpoints already named on
//! the command line. An engine on another machine is invisible until the
//! operator types its URL — which is [`super::endpoints`]'s adopted-endpoint
//! path, and that path is what this module feeds. Discovery proposes; it never
//! adopts. The write that makes an engine monitored still goes through the same
//! save the Settings dialog already performs.
//!
//! Four rules, each of which exists because breaking it is expensive:
//!
//! - **Nothing is scanned until an operator enables it and names a target.** No
//!   default CIDR, no "your local subnet" guess. Scanning a network you were not
//!   asked to scan is the kind of thing an agent must not do on speculation, and
//!   this dashboard has no authentication (see `CorsLayer::permissive()` in
//!   `src/server.rs`), so anyone who can reach it could otherwise turn a
//!   monitoring box into a scanner. The warning beside the toggle says that out
//!   loud rather than pretending the control is access-controlled.
//! - **GET only, and only routes that answer without side effects.** No
//!   `/v1/completions`, no `/generate`: a POST to an inference server runs real
//!   inference, bills tokens, and moves the very counters this app reports.
//!   `/health`, `/v1/models`, `/metrics`, `/model_info`, `/api/version` are all
//!   read-only and cheap.
//! - **Bodies are capped and response bodies are not stored.** Some engines
//!   answer `/health` with configuration that includes upstream credentials, and
//!   `/metrics` on a busy vLLM is tens of kilobytes. A finding keeps the route
//!   that identified the engine and nothing else.
//! - **A sweep is bounded.** Address count, probe count, per-request timeout and
//!   concurrency are all capped, so a mistyped `/8` in a target field cannot
//!   park this process on someone's network for an hour.
//!
//! ## What the probe ladder can and cannot prove
//!
//! Detection on the local host has process command lines and image tags to work
//! with. Over HTTP there is much less: vLLM, Infernix and a bare OpenAI-compatible
//! server all answer `GET /health` with `200`, and llama.cpp, Strata and Basalt
//! are told apart by a header or a body field that a fork is free to change. So
//! the ladder reports a type only where a route is specific to one family, and
//! otherwise returns an *unnamed* finding — "something answers here; the operator
//! picks the type" — which is the honest answer and the same one the Settings
//! pane already gives for a hand-typed URL.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, RwLock};

use super::common::EngineHttp;
use super::EngineType;

/// Ports an inference engine is commonly served on. vLLM and SGLang default to
/// `8000`, vLLM's Streamlit demo to `8080`, SGLang's documented alternative to
/// `30000`, llama.cpp's `llama-server` to `8080`, Ollama to `11434`, and
/// `8095` is the port this project's own compose files publish. Deliberately
/// short: every extra port multiplies the probe count of every target, and a
/// server on a port that is not here is one the operator can name exactly.
pub const KNOWN_PORTS: [u16; 6] = [8000, 30000, 9931, 8080, 11434, 8095];

/// Addresses one CIDR target may expand to. `/22` fits, `/21` does not — so the
/// widest single sweep this accepts is a thousand machines, which at the probe
/// timeout and concurrency below is tens of seconds, not a background job.
pub const MAX_TARGET_ADDRESSES: u32 = 1024;

/// Probes in one sweep, after expansion and de-duplication. Anything past this
/// is dropped, and the log says so: a silent truncation would read as "nothing
/// else is out there".
pub const MAX_PROBES: usize = 4096;

/// Concurrent probes. High enough that a /24 finishes in seconds, low enough to
/// be a modest client rather than a flood on a network with real traffic.
pub const PROBE_CONCURRENCY: usize = 32;

/// Per-request timeout. An engine that answers does so in milliseconds; anything
/// else is a host that is not there, and the difference is only how long the
/// sweep takes.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(700);

/// How often a sweep runs while discovery is enabled. Slow on purpose: engines
/// do not appear and disappear on the scale the 5-second collector works on, and
/// every sweep is traffic on someone else's network.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Most bytes read from `/metrics` while identifying an engine. A vLLM instance
/// under load serves ~60 KB here; a host that is not an engine could serve far
/// more, and the namespace check needs only the head of the file.
const METRICS_READ_LIMIT: usize = 64 * 1024;

/// What the operator switched on, and what they told it to look at.
///
/// `targets` is the whole safety story of this module: it is never populated by
/// a guess at the local subnet, only by what an operator typed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub targets: Vec<String>,
}

/// One engine-ish thing found on the network, and what proved it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    /// What the dashboard would dial: `http://host:port`.
    pub endpoint: String,
    /// The engine family the routes proved, or `None` when something answers
    /// like an OpenAI-compatible server but no route says which.
    pub engine_type: Option<EngineType>,
    /// Whether `engine_type` rests on a route specific to that family. A `false`
    /// here means the type is a guess worth checking, and the UI says so.
    pub confident: bool,
    /// The read-only evidence, in the operator's words: `GET /metrics (vllm:*)`.
    pub evidence: String,
    /// The endpoint refuses without a credential, so adopting it needs a key too.
    pub needs_key: bool,
}

/// The live discovery state: config, last sweep's findings, and whether a sweep
/// is running. Mirrors the shared-state pattern of the key and endpoint files —
/// one `Arc<RwLock<_>>` read by the HTTP handlers and the sweep task.
pub struct DiscoveryState {
    pub config: RwLock<DiscoveryConfig>,
    pub findings: RwLock<Vec<Finding>>,
    /// Path to `<state-dir>/engine-discovery.json`; holds no credential, but it
    /// is an internal host list, so it is written 0600 like the others.
    pub config_path: std::path::PathBuf,
    /// Set by `POST /api/discovery/scan` to cut the sweep task's wait short.
    scan_requested: Notify,
    scanning: AtomicBool,
    last_scan_ms: AtomicU64,
}

impl DiscoveryState {
    pub fn new(config: DiscoveryConfig, config_path: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            config: RwLock::new(config),
            findings: RwLock::new(Vec::new()),
            config_path,
            scan_requested: Notify::new(),
            scanning: AtomicBool::new(false),
            last_scan_ms: AtomicU64::new(0),
        })
    }

    /// Ask for a sweep now instead of at the end of the interval.
    pub fn request_scan(self: &Arc<Self>) {
        self.scan_requested.notify_one();
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning.load(Ordering::Relaxed)
    }

    /// When the last sweep finished, as unix milliseconds; `0` when none has.
    pub fn last_scan_ms(&self) -> u64 {
        self.last_scan_ms.load(Ordering::Relaxed)
    }

    /// What `GET /api/discovery` answers: the config an operator can round-trip
    /// plus what the last sweep saw.
    pub async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.config.read().await.enabled,
            "targets": self.config.read().await.targets,
            "findings": *self.findings.read().await,
            "scanning": self.is_scanning(),
            "last_scan_ms": self.last_scan_ms(),
            "ports": KNOWN_PORTS,
            "max_target_addresses": MAX_TARGET_ADDRESSES,
        })
    }
}

// ---------------------------------------------------------------------------
// Targets
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetError {
    /// Nothing to dial.
    Empty,
    /// A CIDR wider than [`MAX_TARGET_ADDRESSES`], which is refused rather than
    /// quietly truncated: an operator who types `/8` meant something other than
    /// "the first thousand addresses".
    TooWide { addresses: u64 },
    /// Not an address, a range, or a host we can put in a URL.
    Unparsable,
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TargetError::Empty => write!(f, "target is empty"),
            TargetError::TooWide { addresses } => write!(
                f,
                "target covers {addresses} addresses; the limit is {MAX_TARGET_ADDRESSES} \
                 — name a narrower range or the hosts themselves"
            ),
            TargetError::Unparsable => write!(
                f,
                "expected a host, host:port, URL, or an IPv4 CIDR like 192.168.1.0/24"
            ),
        }
    }
}

impl std::error::Error for TargetError {}

/// Split a leading `http://` / `https://` off a target. The scheme is honoured
/// rather than probed for: guessing "try https too" doubles every probe count,
/// and an operator who serves TLS knows it.
fn split_scheme(target: &str) -> (String, &str) {
    for scheme in ["http://", "https://"] {
        if let Some(rest) = target.strip_prefix(scheme) {
            return (scheme.to_string(), rest.trim_end_matches('/'));
        }
    }
    ("http://".to_string(), target.trim_end_matches('/'))
}

/// Split `host:port`, minding that an IPv6 address contains colons of its own
/// and is therefore bracketed in a URL. Returns the authority without the port,
/// so `[::1]:8080` and `[::1]` both keep `::1` addressable.
fn split_port(authority: &str) -> (&str, Option<u16>) {
    if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return (authority, None);
        };
        let host = &authority[..=end];
        return match authority.get(end + 1..) {
            Some(rest) if rest.starts_with(':') => {
                (host, rest[1..].parse::<u16>().ok().filter(|p| *p > 0))
            }
            _ => (host, None),
        };
    }
    // One colon only: `a.b:80:extra` is not a target anyone typed on purpose,
    // and an unbracketed IPv6 (`::1`) contains colons that are part of the
    // address, so only a colon in a host without one is read as a port.
    let Some((host, port)) = authority.rsplit_once(':') else {
        return (authority, None);
    };
    if host.is_empty()
        || host.contains(':')
        || port.is_empty()
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return (authority, None);
    }
    (host, port.parse::<u16>().ok().filter(|p| *p > 0))
}

/// Expand one operator-written target into the endpoint URLs to probe.
///
/// A named host with a port is one probe; a named host alone is one probe per
/// [`KNOWN_PORTS`]; a CIDR is that again per address. Names are not resolved
/// here — reqwest resolves them, and resolving a /24 to prove it exists would
/// generate the very traffic this function is meant to bound.
pub fn expand_target(target: &str) -> Result<Vec<String>, TargetError> {
    let target = target.trim();
    if target.is_empty() {
        return Err(TargetError::Empty);
    }
    let (scheme, rest) = split_scheme(target);

    // A range, and only a range whose network half is an address. The scheme is
    // stripped first because `http://host` also contains a slash, and reading
    // that as a CIDR made every pasted URL an unparsable target.
    if let Some((network, prefix)) = rest.split_once('/') {
        if let Ok(address) = network.parse::<IpAddr>() {
            // IPv4 arithmetic only. The same math works on 128 bits, but an IPv6
            // range invites exactly the sweep size this module exists to bound;
            // named IPv6 hosts still work.
            let IpAddr::V4(base) = address else {
                return Err(TargetError::Unparsable);
            };
            let Ok(prefix) = prefix.trim().parse::<u8>() else {
                return Err(TargetError::Unparsable);
            };
            if prefix > 32 {
                return Err(TargetError::Unparsable);
            }
            let addresses = 1u64 << (32 - prefix);
            if addresses > MAX_TARGET_ADDRESSES as u64 {
                return Err(TargetError::TooWide { addresses });
            }
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            let first = base.to_bits() & mask;
            // Every address in the range, network and broadcast included. Two of
            // them will never answer, and that is cheaper than a rule that hides
            // a host an operator is looking for at either end.
            return Ok((0..addresses as u32)
                .flat_map(|offset| {
                    let host = Ipv4Addr::from(first + offset).to_string();
                    KNOWN_PORTS
                        .into_iter()
                        .map(move |port| format!("http://{host}:{port}"))
                })
                .collect());
        }
        // Anything else with a slash is a pasted URL with a path — the probe
        // target is still that host and port, and the path is dropped.
    }
    let rest = match rest.find('/') {
        Some(at) => &rest[..at],
        None => rest,
    };

    let (host, explicit_port) = split_port(rest);
    // A hostname, an address, or nothing. Without this check `not a target`
    // would expand into six probes of a host with a space in it — requests that
    // fail, and look exactly like a network with nothing on it.
    if host.is_empty()
        || !host.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'_')
        })
    {
        return Err(TargetError::Unparsable);
    }
    // Re-dial the bracketed form for a bare IPv6: `http://::1:8080` is not a URL.
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let ports: Vec<u16> = match explicit_port {
        Some(port) => vec![port],
        None => KNOWN_PORTS.to_vec(),
    };
    Ok(ports
        .into_iter()
        .map(move |port| format!("{scheme}{authority}:{port}"))
        .collect())
}

/// Expand every target, keeping the first form of each endpoint and reporting
/// the targets that could not be read at all. The errors come back to the
/// operator rather than landing only in a log, because a target that fails to
/// parse looks exactly like a network with nothing on it.
pub fn expand_targets(targets: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let mut seen = BTreeSet::new();
    let mut errors = Vec::new();
    for target in targets {
        match expand_target(target) {
            Ok(endpoints) => {
                seen.extend(endpoints);
            }
            Err(err) => errors.push((target.clone(), err.to_string())),
        }
    }
    let mut endpoints: Vec<String> = seen.into_iter().collect();
    if endpoints.len() > MAX_PROBES {
        tracing::warn!(
            kept = MAX_PROBES,
            dropped = endpoints.len() - MAX_PROBES,
            "discovery sweep truncated at the probe limit"
        );
        endpoints.truncate(MAX_PROBES);
    }
    (endpoints, errors)
}

// ---------------------------------------------------------------------------
// The probe ladder
// ---------------------------------------------------------------------------

/// Read at most [`METRICS_READ_LIMIT`] bytes of a response body.
///
/// Chunked on purpose: `response.text()` would buffer whatever the server sends,
/// and the server here is a machine nobody told us to trust.
async fn read_capped(mut response: reqwest::Response) -> Option<String> {
    let mut body = String::new();
    // `chunk`, not `text()`: the whole body of a machine nobody told us to trust
    // would otherwise land in memory, and the namespace check needs the head.
    while let Ok(Some(bytes)) = response.chunk().await {
        // Lossy on purpose: the namespace check is substring matching on ASCII
        // metric names, and a body that is not UTF-8 is not an engine's
        // Prometheus file either way.
        body.push_str(&String::from_utf8_lossy(&bytes));
        if body.len() >= METRICS_READ_LIMIT {
            return Some(body);
        }
    }
    Some(body)
}

fn server_header(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(reqwest::header::SERVER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// What a `/health` body's `service` field names, when it has one. Strata and
/// Basalt answer this route identically and name themselves in it, which is the
/// only signal a fork cannot forge by copying a Docker image label.
fn service_name(body: &serde_json::Value) -> Option<String> {
    body.get("service")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.to_ascii_lowercase())
}

/// Whether the route the dashboard actually polls demands a credential.
///
/// A `/health` that answers in the open says nothing about `/metrics`: the live
/// Strata front serves one anonymously and gates the other behind a bearer
/// token, so an operator who monitors what this reports gets an engine that
/// reads as serving with no metrics forever — and asks for a key only after the
/// panel is already green and empty. Only `401`/`403` count: a `404` (llama.cpp
/// serves no `/metrics`) or an unreachable route is not a credential question.
async fn metrics_need_key(http: &EngineHttp) -> bool {
    match http.get("/metrics").send().await {
        Ok(response) => matches!(response.status().as_u16(), 401 | 403),
        Err(_) => false,
    }
}

/// Identify whatever answers at `endpoint`, using read-only routes only.
///
/// `None` means nothing answered at all. Otherwise a [`Finding`] whose
/// `engine_type` is set only where a route belongs to one family — see the
/// module comment for why a bare `/health` earns `None` rather than `Vllm`.
pub async fn classify(http: &EngineHttp) -> Option<Finding> {
    let endpoint = http.endpoint().to_string();
    let get = |path: &'static str| async move { http.get(path).send().await.ok() };

    // 1. `/health` first: every family in this app serves it, so it decides
    //    whether there is any point probing further. Read once and keep what
    //    the ladder needs from it — a response body can only be taken once.
    let mut health_status = None;
    let mut server = String::new();
    let mut service = None;
    if let Some(response) = get("/health").await {
        health_status = Some(response.status());
        server = server_header(&response);
        if response.status().is_success() {
            // Bounded, because a `/health` that serves configuration is a known
            // way for an engine to leak an upstream credential into a log.
            if let Some(text) = read_capped(response).await {
                service = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|body| service_name(&body));
            }
        }
    }

    if let Some(service) = service {
        for (needle, engine_type) in [
            ("basalt", EngineType::Basalt),
            ("strata", EngineType::Strata),
        ] {
            if service.contains(needle) {
                let needs_key = metrics_need_key(http).await;
                return Some(Finding {
                    endpoint,
                    engine_type: Some(engine_type),
                    confident: true,
                    evidence: match needs_key {
                        true => {
                            format!("GET /health names itself {service}; GET /metrics needs a key")
                        }
                        false => format!("GET /health names itself {service}"),
                    },
                    needs_key,
                });
            }
        }
    }

    // llama.cpp stamps every reply with `Server: llama.cpp/<version>`, which is
    // how `llamacpp::identify` recognises it locally too.
    if server.contains("llama.cpp") || server.contains("llama-server") {
        let needs_key = metrics_need_key(http).await;
        let server = server.trim();
        return Some(Finding {
            endpoint,
            engine_type: Some(EngineType::LlamaCpp),
            confident: true,
            evidence: match needs_key {
                true => format!("GET /health replies Server: {server}; GET /metrics needs a key"),
                false => format!("GET /health replies Server: {server}"),
            },
            needs_key,
        });
    }

    // 2. Routes that belong to exactly one family.
    if let Some(response) = get("/model_info").await {
        // SGLang's own route (vLLM serves no `/model_info`). 2xx only: a server
        // that gates everything answers *every* path with 401, including the
        // paths that do not exist, so a 401 here proves the port is guarded, not
        // which engine sits behind it. Key-gated engines come back unnamed and
        // `needs_key`, which is the honest answer and what the operator needs.
        if response.status().is_success() {
            return Some(Finding {
                endpoint,
                engine_type: Some(EngineType::Sglang),
                confident: true,
                evidence: "GET /model_info answered".to_string(),
                needs_key: false,
            });
        }
    }

    if let Some(response) = get("/api/version").await {
        if response.status().is_success() {
            return Some(Finding {
                endpoint,
                engine_type: Some(EngineType::Ollama),
                confident: true,
                evidence: "GET /api/version answered".to_string(),
                needs_key: false,
            });
        }
    }

    // 3. The metrics namespace, which is the strongest signal available for
    //    vLLM: its counters are all `vllm:*`, and no other family ships that
    //    prefix. This is what separates a vLLM from Infernix, which answers
    //    `/health` exactly like it.
    if let Some(response) = get("/metrics").await {
        if response.status().is_success() {
            if let Some(body) = read_capped(response).await {
                for (needle, engine_type) in [
                    ("vllm:", EngineType::Vllm),
                    ("sglang:", EngineType::Sglang),
                    ("ollama:", EngineType::Ollama),
                    ("infernix:", EngineType::Infernix),
                ] {
                    if body.contains(needle) {
                        return Some(Finding {
                            endpoint: endpoint.clone(),
                            engine_type: Some(engine_type.clone()),
                            confident: true,
                            evidence: format!("GET /metrics reports {needle}* counters"),
                            needs_key: false,
                        });
                    }
                }
                if !body.is_empty() {
                    // Something serves Prometheus metrics that is not one of
                    // these. Worth showing; not worth guessing a type for.
                    return Some(Finding {
                        endpoint,
                        engine_type: None,
                        confident: false,
                        evidence: "GET /metrics answers with an unrecognised namespace".to_string(),
                        needs_key: false,
                    });
                }
            }
        }
    }

    // 4. The OpenAI surface: proves there is an API, not which engine serves it.
    if let Some(response) = get("/v1/models").await {
        let status = response.status();
        if status.is_success() {
            return Some(Finding {
                endpoint,
                engine_type: None,
                confident: false,
                evidence: "GET /v1/models answers an OpenAI-compatible model list".to_string(),
                needs_key: false,
            });
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Some(Finding {
                endpoint,
                engine_type: None,
                confident: false,
                evidence: format!("GET /v1/models → {status}; a key is required"),
                needs_key: true,
            });
        }
    }

    // 5. Nothing specific, but something HTTP answered. Say what was seen and
    //    let the operator decide; a 404 to /health is a server, not an engine.
    //    Reaching here means no specific route replied — a refused `/health`
    //    while `/v1/models` answered was handled above.
    health_status.map(|status| Finding {
        endpoint,
        engine_type: None,
        confident: false,
        evidence: if status.is_success() {
            "GET /health → 200; no engine signature in the reply".to_string()
        } else {
            format!("something answers HTTP here (GET /health → {status})")
        },
        needs_key: false,
    })
}

// ---------------------------------------------------------------------------
// The sweep
// ---------------------------------------------------------------------------

/// Probe every expanded endpoint and publish what answered.
///
/// Findings replace the previous list rather than accumulate: an engine that has
/// gone quiet should leave the proposal list on the next sweep instead of
/// sitting there forever, and dismissal is deliberately a UI-side concern (see
/// the component comment) so this task holds no extra state file.
pub async fn scan_once(state: &Arc<DiscoveryState>) {
    if state.scanning.swap(true, Ordering::SeqCst) {
        return; // one sweep at a time; a queued request is already satisfied
    }
    let config = state.config.read().await.clone();
    let (endpoints, errors) = expand_targets(&config.targets);
    for (target, error) in &errors {
        tracing::warn!(target, %error, "discovery target could not be read");
    }

    let client = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .connect_timeout(PROBE_TIMEOUT)
        // A discovery sweep is a burst of requests to many hosts; redirect
        // following could send read-only probes somewhere the operator did not
        // name, and engines do not redirect their own routes.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("a client with only timeouts configured");

    let found: Vec<Finding> = futures_util::stream::iter(endpoints)
        .map(|endpoint| {
            let client = client.clone();
            async move {
                let http = EngineHttp::new(client.clone(), endpoint.clone(), None);
                match classify(&http).await {
                    Some(mut finding) => {
                        finding.endpoint = endpoint;
                        Some(finding)
                    }
                    None => None,
                }
            }
        })
        .buffer_unordered(PROBE_CONCURRENCY)
        .filter_map(|finding| async move { finding })
        .collect::<Vec<Finding>>()
        .await;

    let mut found = found;
    found.sort_by(|a, b| a.endpoint.cmp(&b.endpoint));
    tracing::info!(
        findings = found.len(),
        invalid_targets = errors.len(),
        "discovery sweep finished"
    );

    *state.findings.write().await = found;
    state.last_scan_ms.store(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        Ordering::Relaxed,
    );
    state.scanning.store(false, Ordering::Relaxed);
}

/// The sweep task. Waits for the interval or a `Scan now` click, and does
/// nothing while discovery is disabled — which is why the task can exist from
/// startup: an unenabled discovery has no sockets open and no packets out.
pub async fn run_discovery(state: Arc<DiscoveryState>) {
    loop {
        tokio::select! {
            _ = state.scan_requested.notified() => {}
            _ = tokio::time::sleep(SWEEP_INTERVAL) => {}
        }
        if !state.config.read().await.enabled {
            continue;
        }
        scan_once(&state).await;
    }
}

/// Read `<state-dir>/engine-discovery.json`. `None` when absent or unparseable,
/// which is the same as "discovery off, no targets".
pub async fn load_config(path: &std::path::Path) -> DiscoveryConfig {
    tokio::fs::read(path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Write it. Same 0600, atomic-rename shape as the key and endpoint files —
/// which internal hosts an operator is looking at is not public information.
pub async fn save_config(path: &std::path::Path, config: &DiscoveryConfig) -> std::io::Result<()> {
    super::endpoints::write_private_json(path, config).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::test_server::TestServer;

    fn http(endpoint: &str) -> EngineHttp {
        EngineHttp::new(
            reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
            endpoint.to_string(),
            None,
        )
    }

    // --- targets -----------------------------------------------------------

    #[test]
    fn a_named_port_is_one_probe_and_a_bare_host_is_the_known_set() {
        assert_eq!(
            expand_target("192.168.1.202:8080").unwrap(),
            vec!["http://192.168.1.202:8080".to_string()]
        );
        let all = expand_target("mcraft.local").unwrap();
        assert_eq!(all.len(), KNOWN_PORTS.len());
        assert!(all.contains(&"http://mcraft.local:11434".to_string()));
    }

    #[test]
    fn an_explicit_scheme_and_a_pasted_path_survive_and_are_respected() {
        assert_eq!(
            expand_target("https://llm.internal:8443").unwrap(),
            vec!["https://llm.internal:8443".to_string()]
        );
        // The operator pointed at a docs page; the probe target is still that host.
        assert_eq!(
            expand_target("http://host:8000/docs").unwrap(),
            vec!["http://host:8000".to_string()]
        );
    }

    #[test]
    fn ipv6_keeps_its_brackets_with_and_without_a_port() {
        assert_eq!(
            expand_target("[::1]:8080").unwrap(),
            vec!["http://[::1]:8080".to_string()]
        );
        let probes = expand_target("::1").unwrap();
        assert_eq!(probes.len(), KNOWN_PORTS.len());
        assert!(
            probes.iter().all(|p| p.starts_with("http://[::1]:")),
            "{probes:?}"
        );
    }

    #[test]
    fn a_cidr_expands_to_every_address_times_the_known_ports() {
        let endpoints = expand_target("192.168.1.8/30").unwrap();
        // 4 addresses × 6 ports, and the range is aligned down to /30.
        assert_eq!(endpoints.len(), 4 * KNOWN_PORTS.len());
        assert!(endpoints.contains(&"http://192.168.1.8:8000".to_string()));
        assert!(endpoints.contains(&"http://192.168.1.11:11434".to_string()));
    }

    #[test]
    fn a_wide_cidr_is_refused_not_truncated() {
        // /16 is 65 536 addresses. Truncating it would scan a thousand hosts the
        // operator never picked and report the rest as absent.
        let err = expand_target("10.0.0.0/16").unwrap_err();
        assert_eq!(err, TargetError::TooWide { addresses: 65536 });
        assert!(expand_target("10.0.0.0/22").is_ok());
    }

    #[test]
    fn an_ipv6_range_is_refused_where_a_named_host_is_fine() {
        assert_eq!(
            expand_target("fe80::/64").unwrap_err(),
            TargetError::Unparsable
        );
        assert!(expand_target("fe80::15").is_ok());
    }

    #[test]
    fn junk_targets_are_named_as_errors_instead_of_reading_as_an_empty_network() {
        let (endpoints, errors) = expand_targets(&[
            "192.168.1.202:8080".to_string(),
            "  ".to_string(),
            "http://".to_string(),
        ]);
        assert_eq!(endpoints, vec!["http://192.168.1.202:8080".to_string()]);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].0, "  ");
    }

    #[test]
    fn overlapping_targets_probe_once() {
        let (endpoints, _) = expand_targets(&[
            "192.168.1.5".to_string(),
            "192.168.1.5:8000".to_string(),
            "http://192.168.1.5:8000".to_string(),
        ]);
        assert_eq!(
            endpoints
                .iter()
                .filter(|e| *e == "http://192.168.1.5:8000")
                .count(),
            1
        );
    }

    // --- the ladder --------------------------------------------------------

    #[tokio::test]
    async fn a_vllm_is_named_by_its_metric_namespace_not_by_health() {
        // vLLM, Infernix and any OpenAI-compatible box all answer /health with a
        // 200. The `vllm:*` counters are the thing that proves which one this is.
        let server = TestServer::start(|request| match request.path.as_str() {
            "/health" => (200, "{}".to_string()),
            "/metrics" => (200, "vllm:num_requests_running 3\n".to_string()),
            _ => (404, String::new()),
        })
        .await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert_eq!(finding.engine_type, Some(EngineType::Vllm));
        assert!(finding.confident);
        assert!(finding.evidence.contains("vllm:"));
    }

    #[tokio::test]
    async fn strata_and_basalt_are_told_apart_by_the_name_in_their_own_reply() {
        for (service, expected) in [
            ("strata", EngineType::Strata),
            ("basalt", EngineType::Basalt),
        ] {
            let server = TestServer::start(move |request| match request.path.as_str() {
                "/health" => (200, format!(r#"{{"service":"{service}"}}"#)),
                _ => (404, String::new()),
            })
            .await;
            let finding = classify(&http(&server.url)).await.expect("a finding");
            assert_eq!(finding.engine_type, Some(expected));
            assert!(finding.confident);
        }
    }

    #[tokio::test]
    async fn llama_cpp_is_read_from_the_server_it_sends() {
        let server = TestServer::start_with_headers(|request| match request.path.as_str() {
            "/health" => (
                200,
                "{}".to_string(),
                vec![("Server", "llama.cpp/1443-b7a17323b".to_string())],
            ),
            _ => (404, String::new(), Vec::new()),
        })
        .await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert_eq!(finding.engine_type, Some(EngineType::LlamaCpp));
    }

    #[tokio::test]
    async fn a_public_health_over_a_guarded_metrics_route_still_asks_for_a_key() {
        // The shape the live Strata front actually has: `/health` answers in the
        // open and names itself, `/metrics` is 401. Identification came from a
        // route that carries no data, so it says nothing about the one the
        // dashboard polls — and `needs_key: false` here sends the operator to
        // Monitor a server that then reads as serving with no metrics forever.
        let server = TestServer::start(|request| match request.path.as_str() {
            "/health" => (200, r#"{"status":"ok","service":"strata"}"#.to_string()),
            _ => (401, r#"{"detail":"Unauthorized"}"#.to_string()),
        })
        .await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert_eq!(finding.engine_type, Some(EngineType::Strata));
        assert!(
            finding.needs_key,
            "an open /health proves nothing about /metrics: {}",
            finding.evidence
        );
        assert!(
            finding.evidence.contains("/metrics"),
            "the evidence must name the route that needs the key: {}",
            finding.evidence
        );
    }

    #[tokio::test]
    async fn a_health_and_metrics_pair_that_are_both_open_needs_no_key() {
        // The other half: a 404 on `/metrics` (llama.cpp serves none) is not a
        // credential question, and asking for a key the server would reject is
        // its own kind of wrong.
        let server = TestServer::start_with_headers(|request| match request.path.as_str() {
            "/health" => (
                200,
                "{}".to_string(),
                vec![("Server", "llama.cpp/1443-b7a17323b".to_string())],
            ),
            _ => (404, String::new(), Vec::new()),
        })
        .await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert_eq!(finding.engine_type, Some(EngineType::LlamaCpp));
        assert!(!finding.needs_key, "{}", finding.evidence);
    }

    #[tokio::test]
    async fn sglang_is_named_by_the_route_only_it_serves() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/model_info" => (200, "{}".to_string()),
            _ => (404, String::new()),
        })
        .await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert_eq!(finding.engine_type, Some(EngineType::Sglang));
        assert!(finding.confident);
    }

    #[tokio::test]
    async fn ollama_is_the_only_family_with_api_version() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/api/version" => (200, r#"{"version":"0.9.0"}"#.to_string()),
            _ => (404, String::new()),
        })
        .await;
        assert_eq!(
            classify(&http(&server.url)).await.unwrap().engine_type,
            Some(EngineType::Ollama)
        );
    }

    #[tokio::test]
    async fn an_openai_compatible_server_that_shows_no_signature_is_reported_without_a_type() {
        // Guessing "vLLM" here would adopt the wrong adapter and produce a
        // Running engine with no metrics. The operator names it instead.
        let server = TestServer::start(|request| match request.path.as_str() {
            "/v1/models" => (
                200,
                r#"{"data":[{"id":"x","owned_by":"someone"}]}"#.to_string(),
            ),
            _ => (404, String::new()),
        })
        .await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert_eq!(finding.engine_type, None);
        assert!(!finding.confident);
        assert!(!finding.needs_key);
    }

    #[tokio::test]
    async fn a_server_that_guards_every_route_says_a_key_is_needed_and_names_nothing() {
        // The trap this avoids: a guarded server replies 401 to `/model_info`,
        // `/api/version` and every other path, so reading a 401 as "this route
        // exists and therefore this is that family" reports every guarded server
        // as SGLang. Type unknown, key needed — and the operator names it.
        let server = TestServer::start(|_| (401, r#"{"detail":"Unauthorized"}"#.to_string())).await;
        let finding = classify(&http(&server.url)).await.expect("a finding");
        assert!(finding.needs_key);
        assert_eq!(finding.engine_type, None);
        assert!(!finding.confident);
    }

    #[tokio::test]
    async fn nothing_answering_is_nothing_found() {
        // A closed port on someone's laptop is not a proposal.
        let finding = classify(&http("http://127.0.0.1:1")).await;
        assert!(finding.is_none());
    }

    #[tokio::test]
    async fn the_ladder_never_posts_a_prompt() {
        // The one rule that cannot slip: a completion request would run real
        // inference on a machine nobody authorised this process to use.
        let server = TestServer::start(|_| (200, "{}".to_string())).await;
        classify(&http(&server.url)).await;
        let asked = server.requests();
        assert!(
            asked
                .iter()
                .all(|request| request.path.starts_with('/') && !request.path.contains("complet")),
            "probe paths: {asked:?}"
        );
    }

    // --- the sweep ---------------------------------------------------------

    #[tokio::test]
    async fn a_sweep_reports_only_what_answered_and_names_the_targets_it_could_not_read() {
        let live = TestServer::start(|request| match request.path.as_str() {
            "/health" => (200, r#"{"service":"strata"}"#.to_string()),
            _ => (404, String::new()),
        })
        .await;
        let dir = std::env::temp_dir().join(format!("spark-discovery-{}", std::process::id()));
        let state = DiscoveryState::new(
            DiscoveryConfig {
                enabled: true,
                targets: vec![
                    live.url.clone(),
                    "127.0.0.1:1".to_string(),
                    "not a target".to_string(),
                ],
            },
            dir.join("engine-discovery.json"),
        );

        scan_once(&state).await;

        let findings = state.findings.read().await;
        assert_eq!(findings.len(), 1, "only the live server is a finding");
        assert_eq!(findings[0].endpoint, live.url);
        assert_eq!(findings[0].engine_type, Some(EngineType::Strata));
        drop(findings);
        assert_ne!(state.last_scan_ms(), 0);
        assert!(!state.is_scanning());
    }

    #[tokio::test]
    async fn a_sweep_replaces_the_last_one_rather_than_accumulating() {
        let server = TestServer::start(|_| (200, "vllm:requests 1\n".to_string())).await;
        let state = DiscoveryState::new(
            DiscoveryConfig {
                enabled: true,
                targets: vec![server.url.clone()],
            },
            std::env::temp_dir().join("spark-discovery-roundtrip.json"),
        );
        scan_once(&state).await;
        assert_eq!(state.findings.read().await.len(), 1);

        // The engine goes away; the proposal list follows it on the next sweep.
        state.config.write().await.targets = vec!["127.0.0.1:1".to_string()];
        scan_once(&state).await;
        assert!(state.findings.read().await.is_empty());
    }

    #[tokio::test]
    async fn the_config_round_trips_through_the_host_file() {
        let dir = std::env::temp_dir().join(format!("spark-discovery-cfg-{}", std::process::id()));
        let path = dir.join("engine-discovery.json");
        let config = DiscoveryConfig {
            enabled: true,
            targets: vec!["192.168.1.0/24".to_string()],
        };
        save_config(&path, &config).await.unwrap();
        assert_eq!(load_config(&path).await, config);

        // Absent is off, not an error: a fresh install has no such file.
        let missing = dir.join("nope.json");
        assert_eq!(
            load_config(&missing).await,
            DiscoveryConfig::default(),
            "no file means discovery off"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the target list is not world-readable");
        }
    }
}
