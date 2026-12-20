mod cli;
mod config_store;
/// Test-only: asserts the deployment files agree with [`DEFAULT_STATE_DIR`].
#[cfg(test)]
mod deploy_files;
mod engines;
mod gpus;
mod hec;
mod metrics;
mod server;
mod sinks;
mod ws;

#[cfg(target_os = "linux")]
mod logs;

use clap::{Args, Parser, Subcommand};
use cli::service::ServiceCommand;
use engines::{ApiKeyResolver, EngineOverride, EngineType};
use std::process::ExitCode;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex, RwLock};

/// Default directory for mutable state.
///
/// Both deployments are arranged to hand the service exactly this path, so the
/// binary needs no deployment-specific default: the systemd unit's
/// `StateDirectory=spark-dashboard` grant resolves here, and the container image
/// creates it owned by its non-root user for a named volume to be mounted over.
/// `src/deploy_files.rs` holds the tests that keep those files and this constant
/// in agreement.
const DEFAULT_STATE_DIR: &str = "/var/lib/spark-dashboard";

/// Default shared HEC configuration file.
///
/// Unlike [`DEFAULT_STATE_DIR`], this is a fixed host-wide path, not a
/// per-instance one: every dashboard on the host reads and writes the same
/// file, so the Splunk HEC target is configured once and shared by all
/// instances regardless of their state directory. Override with
/// `SPARK_DASHBOARD_HEC` / `--hec-config` (e.g. a throwaway test instance in
/// /tmp).
const DEFAULT_HEC_CONFIG: &str = "/var/lib/spark-dashboard/hec.json";

/// Spark Dashboard — Real-time hardware and LLM monitoring for Linux hosts with NVIDIA GPUs.
#[derive(Parser, Debug)]
#[command(name = "spark-dashboard", version, about)]
struct Cli {
    #[command(flatten)]
    run: RunArgs,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Manage the systemd service (install, uninstall, status).
    #[command(subcommand)]
    Service(ServiceCommand),
    /// Probe the local /healthz endpoint and exit 0 (healthy) or 1.
    ///
    /// Used as the container HEALTHCHECK: the distroless runtime has no shell or
    /// `wget`, so the image execs the binary itself to check liveness.
    Healthcheck(HealthcheckArgs),
}

#[derive(Args, Debug)]
struct HealthcheckArgs {
    /// Port the server listens on (probed over 127.0.0.1).
    #[arg(
        short = 'p',
        long,
        env = "SPARK_DASHBOARD_PORT",
        default_value_t = 3000
    )]
    port: u16,
}

#[derive(Args, Debug)]
struct RunArgs {
    /// Port to listen on
    #[arg(
        short = 'p',
        long,
        env = "SPARK_DASHBOARD_PORT",
        default_value_t = 3000
    )]
    port: u16,

    /// Address to bind to
    #[arg(
        short = 'b',
        long,
        env = "SPARK_DASHBOARD_BIND",
        default_value = "0.0.0.0"
    )]
    bind: String,

    /// Metrics polling interval in milliseconds
    #[arg(long, env = "SPARK_DASHBOARD_POLL_INTERVAL", default_value_t = 1000)]
    poll_interval: u64,

    /// Directory holding mutable state, currently the dashboard configuration
    /// document (`<state-dir>/dashboards.json`). The default is the path the
    /// unit's `StateDirectory=` grant yields; the container image points it at
    /// the same path, backed by a named volume.
    /// An unwritable directory is not fatal — the dashboard runs read-only.
    #[arg(
        long,
        value_name = "DIR",
        env = "SPARK_DASHBOARD_STATE_DIR",
        default_value = DEFAULT_STATE_DIR
    )]
    state_dir: String,

    /// Shared Splunk HEC configuration file. All dashboard instances on the
    /// host read and write this same file, so the HEC target is configured
    /// once and shared regardless of each instance's `--state-dir`. The
    /// default is a fixed host-wide path; override it (e.g. a throwaway test
    /// instance) with `SPARK_DASHBOARD_HEC` or `--hec-config`.
    #[arg(
        long,
        value_name = "FILE",
        env = "SPARK_DASHBOARD_HEC",
        default_value = DEFAULT_HEC_CONFIG
    )]
    hec_config: String,

    /// Accept a self-signed or otherwise invalid TLS certificate from the HEC
    /// endpoint (the `curl -k` behaviour) for local Splunk deployments that
    /// present one. Off by default — the HEC certificate is verified against
    /// the system trust store.
    #[arg(
        long,
        env = "SPARK_DASHBOARD_HEC_INSECURE",
        // BoolishValueParser accepts 1/0, yes/no, on/off besides true/false,
        // matching the =1 convention of the other SPARK_DASHBOARD_* env vars.
        value_parser = clap::builder::BoolishValueParser::new(),
        num_args = 0..=1,
        default_value_t = false,
        default_missing_value = "true"
    )]
    hec_insecure: bool,

    /// Ceiling on the local metric store (ADR 0007), in bytes. Whichever of
    /// this and the retention age (which the operator sets in the browser)
    /// bites first prunes the store.
    ///
    /// Byte caps are flags and environment only, never browser-editable: the
    /// dashboard's write endpoint is unauthenticated, so a cap a caller can set
    /// is not a cap.
    #[arg(
        long,
        value_name = "BYTES",
        env = "SPARK_DASHBOARD_STORE_MAX_BYTES",
        default_value_t = sinks::DEFAULT_STORE_MAX_BYTES
    )]
    store_max_bytes: u64,

    /// Stop writing the local store when the volume holding the state directory
    /// drops below this many bytes free. Filling the disk while exporting
    /// telemetry is a worse failure than not exporting it.
    #[arg(
        long,
        value_name = "BYTES",
        env = "SPARK_DASHBOARD_STORE_MIN_FREE_BYTES",
        default_value_t = sinks::DEFAULT_STORE_MIN_FREE_BYTES
    )]
    store_min_free_bytes: u64,

    /// Size in megabytes at which the local event file rotates. The rotated
    /// generations are gzipped and the oldest five are kept.
    #[arg(
        long,
        value_name = "MB",
        env = "SPARK_DASHBOARD_EVENTS_FILE_MAX_MB",
        default_value_t = sinks::DEFAULT_EVENTS_MAX_BYTES / 1_048_576
    )]
    events_file_max_mb: u64,

    /// Optional NVML GPU index to monitor. By default, all available NVIDIA GPUs
    /// are monitored; set this to keep the dashboard focused on one device.
    /// Out-of-range values log a warning and fall back to empty GPU metrics.
    #[arg(long, env = "SPARK_DASHBOARD_GPU_INDEX")]
    gpu_index: Option<u32>,

    /// Number of fictive GPUs to append after the real ones (development aid).
    /// Each emits plausible oscillating metrics and occasional thermal events
    /// through the normal snapshot pipeline, so multi-GPU UI paths can be
    /// exercised on single-GPU (or GPU-less) hosts.
    #[arg(long, env = "SPARK_DASHBOARD_SIMULATE_GPUS", default_value_t = 0)]
    simulate_gpus: u32,

    /// Manually specify engine type: vllm, sglang, llamacpp, ollama, strata,
    /// infernix or basalt (use with --engine-url).
    ///
    /// llama.cpp's llama-server is also accepted as llama.cpp or llama-cpp.
    /// It serves metrics only when started with --metrics; without it the
    /// metric panels say so and name the flag.
    ///
    /// Ollama has no metric panels: it exposes no server-side metrics, so the
    /// dashboard shows only whether its server is up and which models it has
    /// loaded, and every metric panel bound to it says "not reported".
    #[arg(
        long,
        value_name = "TYPE",
        env = "SPARK_DASHBOARD_ENGINE",
        value_delimiter = ','
    )]
    engine: Vec<String>,

    /// Manually specify engine endpoint URL (use with --engine)
    ///
    /// Detection finds an Ollama server where its OLLAMA_HOST binds it when
    /// it can read the server's environment, and otherwise — Ollama usually
    /// runs as its own user — probes Ollama's default, 127.0.0.1:11434. An
    /// Ollama bound elsewhere is configured here: --engine ollama
    /// --engine-url http://<host>:<port>.
    #[arg(
        long,
        value_name = "URL",
        env = "SPARK_DASHBOARD_ENGINE_URL",
        value_delimiter = ','
    )]
    engine_url: Vec<String>,

    /// API key for an engine endpoint, paired by index with --engine-url.
    /// For auth-gated deployments (e.g. vLLM started with --api-key) this
    /// lets the initial /v1/models lookup succeed instead of 401-spamming.
    #[arg(
        long,
        value_name = "KEY",
        env = "SPARK_DASHBOARD_ENGINE_API_KEY",
        value_delimiter = ','
    )]
    engine_api_key: Vec<String>,

    /// Fallback API key applied to any engine endpoint without an explicit
    /// --engine-api-key (also covers auto-detected engines).
    #[arg(long, env = "SPARK_DASHBOARD_PROVIDER_API_KEY")]
    provider_api_key: Option<String>,

    /// Enable the experimental log viewer at /ws/logs (Linux only).
    ///
    /// When set, the dashboard streams container logs from the Docker daemon
    /// using the bollard API. This is opt-in because engine logs can contain
    /// prompts and request payloads; the dashboard binds 0.0.0.0 by default
    /// and /ws/logs is unauthenticated.
    #[cfg(target_os = "linux")]
    #[arg(
        long,
        env = "SPARK_DASHBOARD_ENABLE_LOG_VIEWER",
        // BoolishValueParser accepts 1/0, yes/no, on/off besides true/false,
        // matching the =1 convention of the other SPARK_DASHBOARD_* env vars.
        value_parser = clap::builder::BoolishValueParser::new(),
        num_args = 0..=1,
        default_value_t = false,
        default_missing_value = "true"
    )]
    enable_log_viewer: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        Some(Command::Service(cmd)) => cli::service::dispatch(cmd),
        Some(Command::Healthcheck(args)) => return cli::healthcheck::run(args.port),
        None => run_server(cli.run),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

/// The engines configured by hand: each `--engine` paired by position with
/// its `--engine-url`. An unknown type is logged and left out.
fn engine_overrides(args: &RunArgs, api_keys: &ApiKeyResolver) -> Vec<EngineOverride> {
    args.engine
        .iter()
        .zip(args.engine_url.iter())
        .filter_map(|(engine_str, url)| {
            let engine_type = match parse_engine_type(engine_str) {
                Some(engine_type) => engine_type,
                None => {
                    tracing::warn!("Unknown engine type '{}', ignoring override", engine_str);
                    return None;
                }
            };
            Some(EngineOverride {
                engine_type,
                endpoint: url.clone(),
                api_key: api_keys.resolve(url),
            })
        })
        .collect()
}

fn run_server(args: RunArgs) -> Result<(), Box<dyn std::error::Error>> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async move { run_server_inner(args).await })
}

async fn run_server_inner(args: RunArgs) -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Parse manual engine overrides: --engine ollama --engine-url http://localhost:11434    // Both vectors must have the same length. Each pair creates an EngineOverride.
    let api_keys = ApiKeyResolver::from_pairs(
        &args.engine_url,
        &args.engine_api_key,
        args.provider_api_key.clone(),
    );

    // Keys saved from the Settings dialog. Host-wide like the HEC target, and
    // shared with the HTTP server so a save reaches the collector on its next
    // detection tick instead of needing a restart.
    let engine_keys_path = std::path::PathBuf::from(&args.state_dir).join("engine-keys.json");
    let engine_keys: engines::SharedEngineKeys = Arc::new(RwLock::new(
        engines::keys::load_shared_keys(&engine_keys_path)
            .await
            .unwrap_or_default(),
    ));
    {
        let count = engine_keys.read().await.len();
        if count > 0 {
            tracing::info!(
                "Loaded {count} saved engine API key(s) from {}",
                engine_keys_path.display()
            );
        }
    }

    let overrides = engine_overrides(&args, &api_keys);

    // Endpoints the operator adopted from the Settings dialog: the same
    // registration `--engine-url` performs, without the restart. Host-wide like
    // the key file, so every instance on the box watches the same engines, and
    // read by the collector every detection tick, so a save needs no restart
    // either.
    let engine_endpoints_path =
        std::path::PathBuf::from(&args.state_dir).join("engine-endpoints.json");
    let engine_endpoints: engines::SharedAdoptedEndpoints = Arc::new(RwLock::new(
        engines::endpoints::load_adopted(&engine_endpoints_path)
            .await
            .unwrap_or_default(),
    ));
    {
        let count = engine_endpoints.read().await.len();
        if count > 0 {
            tracing::info!(
                "Loaded {count} adopted engine endpoint(s) from {}",
                engine_endpoints_path.display()
            );
        }
    }

    // Opt-in LAN discovery. Loaded from the host-wide file, and the sweep task
    // starts regardless: while the switch is off it holds no sockets and sends
    // no packets, so an unenabled discovery costs nothing and toggling it in the
    // Settings dialog needs no restart. When it *is* enabled, say so at startup —
    // this process is about to send requests to machines the operator named, and
    // that belongs in the log, not only in a browser tab.
    let discovery_config_path =
        std::path::PathBuf::from(&args.state_dir).join("engine-discovery.json");
    let discovery_config = engines::lanscan::load_config(&discovery_config_path).await;
    if discovery_config.enabled {
        tracing::info!(
            targets = ?discovery_config.targets,
            "LAN discovery is enabled; sweeping the targets above every {}s",
            engines::lanscan::SWEEP_INTERVAL.as_secs()
        );
    }
    let discovery = engines::lanscan::DiscoveryState::new(discovery_config, discovery_config_path);
    tokio::spawn(engines::lanscan::run_discovery(discovery.clone()));

    if !overrides.is_empty() {
        tracing::info!("Manual engine overrides: {:?}", overrides);
    }

    let (tx, _rx) = broadcast::channel::<String>(16);

    // Shared engine state: engine collector writes, metrics collector reads
    let engine_state: Arc<RwLock<Vec<engines::EngineSnapshot>>> = Arc::new(RwLock::new(Vec::new()));

    // Spawn engine collector loop as separate tokio task (Research Pitfall 7:
    // separate task so slow engine API calls don't block hardware metrics)
    tokio::spawn(engines::engine_collector_loop(
        engine_state.clone(),
        overrides,
        api_keys,
        engine_keys.clone(),
        engine_endpoints.clone(),
        // The collector un-adopts dead endpoints itself (auto-forget), and
        // that has to reach the same host-wide file the HTTP server writes.
        engine_endpoints_path.clone(),
    ));

    // Pass engine_state to metrics collector so it includes engines in snapshots
    // The GPU monitor selection is host-wide like the engine files: which
    // cards an operator switched off survives restarts, and the collector
    // applies it live, one tick after a toggle.
    let gpu_monitor_path = std::path::PathBuf::from(&args.state_dir).join("gpu-monitor.json");
    let gpu_disabled: gpus::SharedGpuDisabled =
        Arc::new(RwLock::new(gpus::load_disabled(&gpu_monitor_path).await));
    let gpu_inventory: gpus::SharedGpuInventory =
        Arc::new(RwLock::new(gpus::GpuInventory::default()));
    tokio::spawn(metrics::metrics_collector(
        tx.clone(),
        args.poll_interval,
        args.gpu_index,
        args.simulate_gpus,
        engine_state.clone(),
        gpu_disabled.clone(),
        gpu_inventory.clone(),
    ));

    // Enable the log viewer if the opt-in flag was passed (Linux only).
    // This registers /ws/logs in the router; nothing is exposed by default.
    #[cfg(target_os = "linux")]
    if args.enable_log_viewer {
        logs::enable_log_viewer(engine_state.clone());
        tracing::info!(
            "Log viewer enabled at /ws/logs - unauthenticated, container logs are exposed"
        );
    }

    // Persistence is always on: writing one small document is not the kind of
    // capability the opt-in flags gate (a Docker socket, an unbounded database).
    let config =
        Arc::new(config_store::ConfigStore::new(std::path::Path::new(&args.state_dir)).await);
    tracing::info!(
        "Dashboard configuration state directory: {}",
        args.state_dir
    );

    // Splunk HEC export: the exporter subscribes to the metrics broadcast as a
    // second consumer and sends to the target in the shared HEC file. All
    // instances on the host share that file, so the HEC target is configured
    // once, independent of each instance's dashboard document. Absent file =
    // disabled; nothing is sent, nothing is polled. The UI broadcast keeps
    // running at full rate regardless (ADR 0001).
    //
    // One-time migration: a document that still carries `export.hec` (from
    // before the HEC moved to the shared file) seeds the shared file, then
    // loses its own copy so the shared file is the single source of truth.
    let hec_path = std::path::PathBuf::from(&args.hec_config);
    tracing::info!("Shared HEC configuration file: {}", hec_path.display());
    let mut hec_target = hec::load_shared_hec(&hec_path).await;
    if hec_target.is_none() {
        if let Some(document) = config.load().await.ok().flatten() {
            if let Some(target) = hec::hec_target_from_document(&document) {
                if hec::save_shared_hec(&hec_path, &target).await.is_ok() {
                    // Drop the document's now-redundant copy so the shared
                    // file is the single source of truth for the credential.
                    if let Some(stripped) = hec::strip_hec_from_document(&document) {
                        let _ = config.store(&stripped).await;
                    }
                    tracing::info!(
                        "Migrated the dashboard document's HEC target to the shared file {}",
                        hec_path.display()
                    );
                    hec_target = Some(target);
                }
            }
        }
    }
    let hec_config: hec::SharedHecConfig = Arc::new(RwLock::new(hec_target));
    if hec_config.read().await.is_some() {
        tracing::info!("Splunk HEC export enabled from the shared HEC configuration");
    }
    let export_status: hec::SharedExportStatus =
        Arc::new(Mutex::new(hec::ExportStatus::disabled()));
    let hec_rx = tx.subscribe();
    let hostname = sysinfo::System::host_name().unwrap_or_else(|| "unknown".to_string());
    tokio::spawn(hec::run_exporter(
        hec_rx,
        hec_config.clone(),
        hec_path.clone(),
        args.hec_insecure,
        export_status.clone(),
        hostname.clone(),
        hec::PROBE_INTERVAL,
    ));

    // Engine container logs → HEC: only when the log viewer flag is set
    // (Linux only). The document's `export.hec` target is read live per
    // tick, so the same enable/disable path as the metrics exporter applies.
    #[cfg(target_os = "linux")]
    if args.enable_log_viewer {
        tokio::spawn(logs::run_log_exporter(
            hec_config.clone(),
            hostname.clone(),
            args.hec_insecure,
        ));
    }

    // Local sinks (ADR 0007): one more subscriber to the same broadcast, writing
    // a JSONL event file and a 24-hour SQLite store. Both are off until the
    // operator turns one on in the Settings dialog, which is why nothing here is
    // opened eagerly: an unenabled store has no database file, no WAL sidecars,
    // and no write per second on the state volume.
    let sink_paths = sinks::SinkPaths::in_state_dir(std::path::Path::new(&args.state_dir));
    let sinks_config: sinks::SharedSinksConfig = Arc::new(RwLock::new(
        sinks::load_sinks_config(&sink_paths.config).await,
    ));
    let sink_limits = sinks::Limits {
        store_max_bytes: args.store_max_bytes,
        store_min_free_bytes: args.store_min_free_bytes,
        events_max_bytes: args.events_file_max_mb.saturating_mul(1_048_576).max(1),
        ..Default::default()
    };
    let local_status: sinks::SharedLocalStatus =
        Arc::new(std::sync::Mutex::new(sinks::LocalStatus::default()));
    {
        let enabled = sinks_config.read().await;
        if enabled.any_enabled() {
            tracing::info!(
                "Local sinks enabled from {} (events_file={}, metrics_store={}, retention {} h)",
                sink_paths.config.display(),
                enabled.events_file,
                enabled.metrics_store,
                enabled.retention_hours
            );
        }
    }
    let sinks_rx = tx.subscribe();
    {
        let (config, paths, limits, status) = (
            sinks_config.clone(),
            sink_paths.clone(),
            sink_limits.clone(),
            local_status.clone(),
        );
        let host = hostname.clone();
        tokio::spawn(sinks::run_sinks(
            sinks_rx, config, paths, limits, status, host,
        ));
    }

    let app = server::create_router(server::AppState {
        metrics_tx: tx,
        config,
        hec_config,
        engine_keys,
        engine_keys_path,
        engine_endpoints,
        engine_endpoints_path,
        discovery,
        gpu_inventory,
        gpu_disabled,
        gpu_monitor_path,
        hec_path,
        hec_insecure: args.hec_insecure,
        export_status,
        sinks_config,
        sink_paths,
        local_status,
        hostname,
    });

    let addr = format!("{}:{}", args.bind, args.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("Spark Dashboard running at http://{}", addr);

    axum::serve(listener, app).await?;

    Ok(())
}

/// Map a `--engine` value to an engine type. Case-insensitive, and tolerant of
/// the ways llama.cpp gets written on a command line, because an override this
/// parser drops leaves the operator staring at an engine the dashboard claims
/// it cannot see.
fn parse_engine_type(value: &str) -> Option<EngineType> {
    match value.trim().to_lowercase().as_str() {
        "vllm" => Some(EngineType::Vllm),
        "sglang" => Some(EngineType::Sglang),
        "ollama" => Some(EngineType::Ollama),
        "llama.cpp" | "llama-cpp" | "llamacpp" | "llama" => Some(EngineType::LlamaCpp),
        "strata" => Some(EngineType::Strata),
        "infernix" => Some(EngineType::Infernix),
        "basalt" => Some(EngineType::Basalt),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    /// Clap reads the environment on every parse, so any test in this module
    /// could observe the SPARK_DASHBOARD_* variables another test set.
    /// Every test takes this lock; env-setting tests clean up before releasing.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn parse(args: &[&str]) -> RunArgs {
        Cli::try_parse_from(std::iter::once("spark-dashboard").chain(args.iter().copied()))
            .expect("args should parse")
            .run
    }

    fn with_env_vars(vars: &[(&str, &str)], f: impl FnOnce()) {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved: Vec<_> = vars
            .iter()
            .map(|(key, value)| {
                let prior = std::env::var_os(key);
                std::env::set_var(key, value);
                (*key, prior)
            })
            .collect();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        for (key, prior) in saved {
            match prior {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    /// Every engine type has to be nameable from `--engine`, or a manual
    /// override is the one thing that cannot reach it.
    #[test]
    fn engine_override_names_cover_every_engine_type() {
        assert_eq!(parse_engine_type("vllm"), Some(EngineType::Vllm));
        assert_eq!(parse_engine_type("Strata"), Some(EngineType::Strata));
        assert_eq!(parse_engine_type("INFERnix"), Some(EngineType::Infernix));
        assert_eq!(parse_engine_type("Basalt"), Some(EngineType::Basalt));
        assert_eq!(parse_engine_type("llama.cpp"), Some(EngineType::LlamaCpp));
        assert_eq!(parse_engine_type("llamacpp"), Some(EngineType::LlamaCpp));
        assert_eq!(parse_engine_type("SGLang"), Some(EngineType::Sglang));
        // Trimming is deliberate: a shell line continuation leaves a space.
        assert_eq!(parse_engine_type(" ollama "), Some(EngineType::Ollama));
        assert_eq!(parse_engine_type("vllm2"), None);
    }

    #[test]
    fn engine_flags_split_on_commas_and_pair_by_position() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let args = parse(&[
            "--engine",
            "vllm,vllm",
            "--engine-url",
            "http://127.0.0.1:8000,http://127.0.0.1:8001",
            "--engine-api-key",
            "key-a,key-b",
        ]);
        assert_eq!(args.engine, vec!["vllm", "vllm"]);
        assert_eq!(
            args.engine_url,
            vec!["http://127.0.0.1:8000", "http://127.0.0.1:8001"]
        );
        assert_eq!(args.engine_api_key, vec!["key-a", "key-b"]);
    }

    #[test]
    fn repeated_engine_flags_accumulate_in_order() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let args = parse(&[
            "--engine",
            "vllm",
            "--engine-url",
            "http://127.0.0.1:8000",
            "--engine",
            "vllm",
            "--engine-url",
            "http://127.0.0.1:8001",
        ]);
        assert_eq!(args.engine, vec!["vllm", "vllm"]);
        assert_eq!(
            args.engine_url,
            vec!["http://127.0.0.1:8000", "http://127.0.0.1:8001"]
        );
        assert!(args.engine_api_key.is_empty());
    }

    #[test]
    fn engine_env_vars_split_on_commas_and_pair_by_position() {
        with_env_vars(
            &[
                ("SPARK_DASHBOARD_ENGINE", "vllm,vllm"),
                (
                    "SPARK_DASHBOARD_ENGINE_URL",
                    "http://127.0.0.1:8000,http://127.0.0.1:8001",
                ),
                ("SPARK_DASHBOARD_ENGINE_API_KEY", "key-a,key-b"),
            ],
            || {
                let args = parse(&[]);
                assert_eq!(args.engine, vec!["vllm", "vllm"]);
                assert_eq!(
                    args.engine_url,
                    vec!["http://127.0.0.1:8000", "http://127.0.0.1:8001"]
                );
                assert_eq!(args.engine_api_key, vec!["key-a", "key-b"]);
            },
        );
    }

    /// Each engine type is configured by its CLI name, in any case; an
    /// unknown one is left out rather than guessed.
    #[test]
    fn engine_flags_name_each_engine_type() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let args = parse(&[
            "--engine",
            "vllm,SGLang,ollama,llamacpp,llama.cpp,Llama-CPP,llamafile",
            "--engine-url",
            "http://127.0.0.1:8000,http://127.0.0.1:30000,http://127.0.0.1:11434,\
             http://127.0.0.1:9931,http://127.0.0.1:8080,http://127.0.0.1:8081,\
             http://127.0.0.1:8082",
        ]);
        let overrides: Vec<_> = engine_overrides(&args, &ApiKeyResolver::default())
            .into_iter()
            .map(|o| (o.engine_type, o.endpoint))
            .collect();
        assert_eq!(
            overrides,
            [
                (EngineType::Vllm, "http://127.0.0.1:8000".to_string()),
                (EngineType::Sglang, "http://127.0.0.1:30000".to_string()),
                (EngineType::Ollama, "http://127.0.0.1:11434".to_string()),
                // llama.cpp under each of its three spellings.
                (EngineType::LlamaCpp, "http://127.0.0.1:9931".to_string()),
                (EngineType::LlamaCpp, "http://127.0.0.1:8080".to_string()),
                (EngineType::LlamaCpp, "http://127.0.0.1:8081".to_string()),
            ]
        );
    }

    #[test]
    fn state_dir_defaults_to_the_systemd_state_directory() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(parse(&[]).state_dir, "/var/lib/spark-dashboard");
    }

    #[test]
    fn state_dir_reads_its_env_var() {
        with_env_vars(&[("SPARK_DASHBOARD_STATE_DIR", "/srv/spark/state")], || {
            assert_eq!(parse(&[]).state_dir, "/srv/spark/state");
        });
    }

    #[test]
    fn state_dir_flag_takes_precedence_over_its_env_var() {
        with_env_vars(&[("SPARK_DASHBOARD_STATE_DIR", "/srv/spark/state")], || {
            let args = parse(&["--state-dir", "/tmp/override"]);
            assert_eq!(args.state_dir, "/tmp/override");
        });
    }

    #[test]
    fn engine_flags_take_precedence_over_env_vars() {
        with_env_vars(
            &[
                ("SPARK_DASHBOARD_ENGINE", "vllm"),
                ("SPARK_DASHBOARD_ENGINE_URL", "http://127.0.0.1:8000"),
            ],
            || {
                let args = parse(&["--engine-url", "http://127.0.0.1:9000"]);
                assert_eq!(args.engine, vec!["vllm"]);
                assert_eq!(args.engine_url, vec!["http://127.0.0.1:9000"]);
            },
        );
    }
}
