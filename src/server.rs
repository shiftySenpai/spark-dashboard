use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRef, Query, State};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use rust_embed::Embed;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;

use crate::config_store::{ConfigStore, MAX_DOCUMENT_BYTES};
use crate::engines::keys::{self, SharedEngineKeys};
use crate::hec::{self, SharedExportStatus, SharedHecConfig};
use crate::sinks::{self, SharedLocalStatus, SharedSinksConfig, SinkPaths};

#[derive(Embed)]
#[folder = "frontend/dist"]
struct FrontendAssets;

/// Reports that the dashboard configuration cannot be saved, so the client can
/// show its read-only banner *before* the operator arranges panels and tries.
/// Sent on every configuration response; the document itself has to come back
/// byte-identical, so the status cannot ride along in the body.
const READ_ONLY_HEADER: &str = "x-spark-dashboard-read-only";

/// Everything the router's handlers need. The metrics sender was previously the
/// whole state; it is reachable through [`FromRef`] so existing handlers keep
/// extracting `State<broadcast::Sender<String>>` unchanged.
#[derive(Clone)]
pub struct AppState {
    pub metrics_tx: broadcast::Sender<String>,
    pub config: Arc<ConfigStore>,
    /// Live `export.hec` section of the stored document, kept warm so the
    /// exporter and the status endpoint do not re-read the file per tick.
    /// Updated by the dashboard write paths, which are the only writers.
    pub hec_config: SharedHecConfig,
    /// Live engine API keys (`endpoint` → token), kept warm so the collector and
    /// the read path do not re-read the file per tick. Updated by the dashboard
    /// write paths, which are the only writers.
    pub engine_keys: SharedEngineKeys,
    /// Path to the host-wide engine key file — the sibling of `hec_path`, and
    /// the only place those tokens are stored.
    pub engine_keys_path: PathBuf,
    /// Path to the shared HEC configuration file. Every instance on the host
    /// reads and writes this same file, so the HEC target is configured once,
    /// independent of each instance's per-instance dashboard document.
    pub hec_path: PathBuf,
    /// Accept a self-signed / invalid TLS cert for the HEC endpoint (opt-in,
    /// `curl -k` behaviour); the default verifies the cert.
    pub hec_insecure: bool,
    /// What the exporter is doing right now, published by the exporter task.
    pub export_status: SharedExportStatus,
    /// Which local sinks the operator enabled (ADR 0007). The mirror of
    /// `<state-dir>/sinks.json`, refreshed by the write paths and by the sink
    /// task re-reading the file, so a save takes effect on the next tick.
    pub sinks_config: SharedSinksConfig,
    /// Where the local sinks write: the config file, the store, the event file.
    pub sink_paths: SinkPaths,
    /// What the local sinks are doing right now, published by the sink task and
    /// served as the `local` block of `/api/export-status`.
    pub local_status: SharedLocalStatus,
    /// Hostname stamped into HEC events, so `_host` identifies this machine
    /// rather than the receiving Splunk host.
    pub hostname: String,
}

impl FromRef<AppState> for broadcast::Sender<String> {
    fn from_ref(state: &AppState) -> Self {
        state.metrics_tx.clone()
    }
}

pub fn create_router(state: AppState) -> Router {
    let api = Router::new()
        .route(
            "/dashboard",
            get(get_dashboard)
                .put(put_dashboard)
                .delete(delete_dashboard),
        )
        // Export status: polled by the settings dialog (5 s while open) and
        // the header status dot (10 s). A dedicated route on purpose — the
        // WebSocket channel is the metrics firehose and is not overloaded
        // with control-plane messages (ADR 0001).
        .route("/export-status", get(get_export_status))
        .route("/export/test", post(test_export))
        // Local history (ADR 0007): stored samples, bucketed at read time, and
        // the metric list the panel's picker offers. HTTP rather than the
        // WebSocket — this is a request the operator makes by changing a
        // control, not a firehose (ADR 0001).
        .route("/history", get(get_history))
        .route("/history/metrics", get(get_history_metrics))
        // Engine key verification: one probe per click, never on a timer.
        .route("/engine-key/test", post(test_engine_key))
        // Read once by the header badge. Plain text, like `/healthz` —
        // the version is the whole response.
        .route("/version", get(get_version))
        // One cap, enforced twice at the same threshold: the layer stops the
        // server buffering anything larger, and the handler rejects a body that
        // is exactly one byte over so the limit is ours rather than a tower
        // default that could drift.
        .layer(DefaultBodyLimit::max(MAX_DOCUMENT_BYTES + 1))
        // Without this, the SPA fallback below would answer a typo'd or
        // unregistered API path with the app shell and status 200 — a client bug
        // would look like success.
        .fallback(api_not_found);

    // `mut` is only exercised by the Linux-gated log-viewer block below.
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut router = Router::new()
        .route("/ws", get(crate::ws::ws_handler))
        // Liveness probe for container HEALTHCHECK / orchestrators. Intentionally
        // dependency-free: it reports that the HTTP server is up, not that any
        // engine/GPU is healthy (that's surfaced over /ws).
        .route("/healthz", get(healthz))
        .nest("/api", api)
        .fallback(static_handler)
        .with_state(state)
        .layer(CorsLayer::permissive());

    // Conditionally register the experimental log viewer endpoint.
    // Gated behind --enable-log-viewer so deployments can opt out of
    // exposing unauthenticated container logs.
    #[cfg(target_os = "linux")]
    if crate::logs::is_log_viewer_enabled() {
        router = router.route("/ws/logs", get(crate::logs::ws_logs_handler));
    }

    router
}

async fn healthz() -> &'static str {
    "ok"
}

/// The version of the running binary, straight from the crate so the CLI's
/// `--version` and the header badge can never drift apart.
async fn get_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Returns the stored document, or `204 No Content` when nothing has been
/// stored. Absence is not an error — it is what a fresh install and a reset
/// both look like, and the client renders the default preset for it.
///
/// One deliberate exception to "stored verbatim": the `export.hec` section is
/// projected from the shared HEC file (token masked, `…abcd`), not from the
/// stored bytes. The token is write-only through the API — the client cannot
/// read it back, and a save that sends an empty token keeps the stored one
/// (see [`put_dashboard`]).
async fn get_dashboard(State(state): State<AppState>) -> impl IntoResponse {
    match state.config.load().await {
        Ok(Some(document)) => {
            // The HEC section is served from the shared file, not the stored
            // bytes: project the warm shared target (token masked) into the
            // document so the settings dialog — which reads `export.hec` out
            // of the served document — keeps working unchanged. With no shared
            // target, strip any stale `export.hec` so the dialog reports the
            // disabled state.
            let shared = state.hec_config.read().await.clone();
            let body = match shared {
                Some(target) => {
                    hec::project_hec_into_document(&document, &target).unwrap_or(document)
                }
                None => hec::strip_hec_from_document(&document).unwrap_or(document),
            };
            // Same treatment for the engine API keys: the settings dialog sees
            // which endpoints hold a key, masked, and can never read one back.
            let engine_keys = state.engine_keys.read().await.clone();
            let body = keys::project_keys_into_document(&body, &engine_keys).unwrap_or(body);
            // And a third time for the local sinks: which are on and how long
            // they keep data, projected from `sinks.json`. Nothing to mask here,
            // and the caps are deliberately absent — they are flags, not
            // document content, and the dialog reads them from the status.
            let sinks = state.sinks_config.read().await.clone();
            let body = sinks::project_sinks_into_document(&body, &sinks).unwrap_or(body);
            (
                axum::http::StatusCode::OK,
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        // The server does not parse the document; this describes the
                        // media type the resource is defined to carry, not a claim
                        // that these particular bytes were validated.
                        "application/json".to_string(),
                    ),
                    (
                        axum::http::HeaderName::from_static(READ_ONLY_HEADER),
                        state.config.is_read_only().to_string(),
                    ),
                ],
                body,
            )
                .into_response()
        }
        Ok(None) => no_content(&state),
        Err(err) => {
            tracing::error!("reading the dashboard configuration failed: {err}");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                read_only_headers(&state),
                "Failed to read the dashboard configuration",
            )
                .into_response()
        }
    }
}

/// Replaces the document wholesale. The `export.hec` section is routed to the
/// shared HEC file (not stored with the document): the dialog's token is filled
/// from the shared file when re-sent empty, the resulting target is written to
/// the shared file, and the stored document keeps layout only. A save that drops
/// the section clears the shared credential. Everything else stays opaque bytes.
async fn put_dashboard(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    if body.len() > MAX_DOCUMENT_BYTES {
        return (
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            read_only_headers(&state),
            "Dashboard configuration exceeds the size limit",
        )
            .into_response();
    }

    if state.config.is_read_only() {
        return read_only_response(&state);
    }

    // The HEC target is shared, not per-instance: fill the document's
    // `export.hec` token from the shared file when the dialog re-sends it
    // empty (its "keep the stored token" encoding), extract the resulting
    // target, and persist it to the shared file. The stored document keeps
    // layout only — `export.hec` is stripped so the shared file is the single
    // source of truth for the credential.
    let stored = state.hec_config.read().await.clone();
    let filled = match &stored {
        Some(stored_target) => hec::retain_token_in_document(&body, &stored_target.token)
            .unwrap_or_else(|| body.to_vec()),
        None => body.to_vec(),
    };
    match hec::hec_target_from_document(&filled) {
        Some(target) if !target.token.is_empty() => {
            if let Err(err) = hec::save_shared_hec(&state.hec_path, &target).await {
                tracing::warn!(
                    "writing the shared HEC file {} failed: {err}",
                    state.hec_path.display()
                );
            }
            // Keep the warm view in sync — the exporter and the test route
            // read this, not the file.
            *state.hec_config.write().await = Some(target);
        }
        _ => {
            // No section, or a section without a usable token: the HEC is
            // disabled. A token-less target cannot authenticate, so it is
            // treated as off rather than stored.
            let _ = hec::clear_shared_hec(&state.hec_path).await;
            *state.hec_config.write().await = None;
        }
    }

    // Engine API keys follow the same rule as the HEC token: the credential
    // lives in its own host-wide file and the document only carries it, so what
    // gets stored is layout. An entry whose key is empty or still masked means
    // "keep the stored one" (the client cannot re-send what it cannot see), and
    // an entry that disappears — like a document with no `engines` section at
    // all — revokes it.
    let stored_keys = state.engine_keys.read().await.clone();
    let with_keys =
        keys::retain_keys_in_document(&filled, &stored_keys).unwrap_or_else(|| filled.clone());
    let new_keys = keys::keys_from_document(&with_keys).unwrap_or_default();
    if new_keys != stored_keys {
        let written = if new_keys.is_empty() {
            keys::clear_shared_keys(&state.engine_keys_path).await
        } else {
            keys::save_shared_keys(&state.engine_keys_path, &new_keys).await
        };
        if let Err(err) = written {
            tracing::warn!(
                "writing the engine key file {} failed: {err}",
                state.engine_keys_path.display()
            );
        }
        // The collector resolves keys from this view every detection tick, so
        // a save takes effect within seconds without a restart.
        *state.engine_keys.write().await = new_keys;
    }

    // The local sinks are the third instance of the same rule: the document
    // carries the section, `sinks.json` stores it, and what lands on disk is
    // layout. Absent means both sinks off — which is what a dialog that turned
    // both off sends, and the state every instance starts in.
    let sinks = sinks::sinks_from_document(&with_keys).unwrap_or_default();
    if let Err(err) = sinks::save_sinks_config(&state.sink_paths.config, &sinks).await {
        tracing::warn!(
            "writing the local sink configuration {} failed: {err}",
            state.sink_paths.config.display()
        );
    }
    // The sink task re-reads the file too, but only on a tick — and an idle
    // host has no ticks, so a save reaches it immediately through this view.
    *state.sinks_config.write().await = sinks;

    let without_hec = hec::strip_hec_from_document(&with_keys).unwrap_or_else(|| with_keys.clone());
    let bytes = keys::strip_keys_from_document(&without_hec).unwrap_or(without_hec);
    let bytes = sinks::strip_sinks_from_document(&bytes).unwrap_or(bytes);

    match state.config.store(&bytes).await {
        Ok(()) => no_content(&state),
        Err(err) => {
            tracing::error!("writing the dashboard configuration failed: {err}");
            write_failed_response(&state)
        }
    }
}

/// Removes the document, which is how a reset works: "the default preset" *is*
/// "the file does not exist".
async fn delete_dashboard(State(state): State<AppState>) -> impl IntoResponse {
    if state.config.is_read_only() {
        return read_only_response(&state);
    }

    match state.config.delete().await {
        Ok(()) => {
            // Resetting the layout does not clear the shared HEC target — it is
            // a host-wide setting, not part of this instance's document. Re-read
            // the shared file so the warm view stays accurate.
            *state.hec_config.write().await = hec::load_shared_hec(&state.hec_path).await;
            // Engine keys are host-wide for the same reason, so a reset of this
            // instance's layout keeps them; re-read the file either way to keep
            // the warm view honest.
            if let Some(loaded) = keys::load_shared_keys(&state.engine_keys_path).await {
                *state.engine_keys.write().await = loaded;
            }
            no_content(&state)
        }
        Err(err) => {
            tracing::error!("deleting the dashboard configuration failed: {err}");
            write_failed_response(&state)
        }
    }
}

/// What the exporter is doing right now: `state`, reachability, last success,
/// last error (a short machine-readable code — the UI owns the operator
/// copy) and the dropped-snapshot counter.
async fn get_export_status(State(state): State<AppState>) -> impl IntoResponse {
    let status = state.export_status.lock().await.clone();
    // The local sinks ride along as one block rather than a second endpoint:
    // the settings dialog already polls this route, and an operator comparing
    // "is Splunk getting it" with "is the disk getting it" should be reading one
    // answer, not reconciling two.
    let local = state
        .local_status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match serde_json::to_value(status) {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                match serde_json::to_value(local) {
                    Ok(local) => object.insert("local".to_string(), local),
                    Err(_) => None,
                };
            }
            axum::Json(value).into_response()
        }
        Err(_) => axum::Json(serde_json::Value::Null).into_response(),
    }
}

/// The metric names the local store holds series for. With the store off the
/// list is empty, which is the panel's cue to say "enable local storage" rather
/// than to draw an empty chart.
async fn get_history_metrics(State(state): State<AppState>) -> impl IntoResponse {
    let metrics = sinks::stored_metrics(&state.sink_paths.store).await;
    axum::Json(serde_json::json!({ "metrics": metrics })).into_response()
}

/// `GET /api/history` — one metric over one range, bucketed.
///
/// Answers `200` with no series when there is nothing stored, including when the
/// store is switched off: "no history yet" is the honest state of a fresh
/// instance, and a 404 would make a disabled feature look like a broken panel.
async fn get_history(
    State(state): State<AppState>,
    Query(params): Query<HistoryParams>,
) -> impl IntoResponse {
    let request = sinks::store::HistoryRequest {
        metric: params.metric.unwrap_or_default(),
        range_seconds: params.range.and_then(|v| v.parse().ok()).unwrap_or(3_600),
        bucket_seconds: params.bucket.and_then(|v| v.parse().ok()).unwrap_or(0),
        agg: match params.agg.as_deref() {
            Some("min") => sinks::store::Agg::Min,
            Some("max") => sinks::store::Agg::Max,
            Some("median") => sinks::store::Agg::Median,
            _ => sinks::store::Agg::Avg,
        },
        scopes: params
            .scope
            .map(|list| {
                list.split(',')
                    .map(str::trim)
                    .filter(|scope| !scope.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    };
    let reply = sinks::query_history(sinks::store::HistoryQuery::new(
        state.sink_paths.store.clone(),
        request,
    ))
    .await;
    axum::Json(reply).into_response()
}

/// Everything arrives as strings, and every one of them is optional: a panel
/// that has never been configured asks for the default hour of averages, which
/// is a real answer rather than a validation failure.
#[derive(serde::Deserialize, Default)]
struct HistoryParams {
    metric: Option<String>,
    range: Option<String>,
    bucket: Option<String>,
    agg: Option<String>,
    scope: Option<String>,
}

/// Posts the connectivity test event (in the configured metric mode)
/// and reports a fine-grained outcome the settings dialog maps to its
/// dedicated copy. A misconfigured or absent section is a normal answer, not
/// an HTTP error — the dialog needs a distinct line for it.
///
/// The body carries an optional override (`{url, token, index, events_index,
/// metrics_mode}`) so the dialog can test an edit before saving it — an empty
/// body (or one that fails to parse) tests the stored target unchanged, which
/// is also what a pre-toggle client still sends.
async fn test_export(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    let override_ = serde_json::from_slice(&body).unwrap_or_default();
    let stored = state.hec_config.read().await.clone();
    let target = hec::resolve_test_target(override_, stored.as_ref()).filter(|t| t.usable());
    let Some(target) = target else {
        return axum::Json(serde_json::json!({
            "outcome": "misconfigured",
            "index": null,
        }))
        .into_response();
    };

    let client = hec::hec_client(state.hec_insecure);
    let outcome = hec::run_test(&client, &target, &state.hostname).await;
    axum::Json(serde_json::json!({
        "outcome": serde_json::to_value(outcome).expect("outcome serializes"),
        // Where the sample actually landed, which is the events index in
        // events mode — naming `index` there would report an index the
        // operator never wrote to.
        "index": target.sample_index(),
    }))
    .into_response()
}

async fn api_not_found() -> impl IntoResponse {
    not_found()
}

/// Asks an engine whether `api_key` is its bearer token, and whether the same
/// key reaches `/metrics` — the two facts the settings dialog reports.
///
/// The browser cannot ask an engine directly: every one of them answers on its
/// own origin and sends no CORS headers, so a cross-origin probe fails
/// identically for a working key and a wrong one. An empty or still-masked field
/// means "test what is stored", the same rule a save follows, and the stored
/// token goes only to the endpoint it is stored for.
async fn test_engine_key(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    #[derive(serde::Deserialize)]
    struct Request {
        endpoint: String,
        #[serde(default)]
        api_key: String,
    }

    let Ok(request) = serde_json::from_slice::<Request>(&body) else {
        // Not a verdict about any key — the request itself was unusable.
        return (
            axum::http::StatusCode::BAD_REQUEST,
            "expected {endpoint, api_key}",
        )
            .into_response();
    };
    let endpoint = request.endpoint.trim();
    let typed = request.api_key.trim();
    if endpoint.is_empty() {
        return (axum::http::StatusCode::BAD_REQUEST, "no endpoint to test").into_response();
    }

    // Owned, and the read guard goes back with the statement that takes it: a
    // probe that waits three seconds must not hold the key map against a save.
    let key = if keys::is_placeholder(typed) {
        state.engine_keys.read().await.get(endpoint).cloned()
    } else {
        Some(typed.to_string())
    };

    // A touch longer than the poller's 2 s: an operator clicked this and is
    // watching, and a slow-to-answer engine is worth waiting a second for.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap_or_default();

    axum::Json(keys::run_test(&client, endpoint, key.as_deref()).await).into_response()
}

fn not_found() -> axum::response::Response {
    (axum::http::StatusCode::NOT_FOUND, "Not Found").into_response()
}

fn no_content(state: &AppState) -> axum::response::Response {
    (axum::http::StatusCode::NO_CONTENT, read_only_headers(state)).into_response()
}

/// This instance cannot save at all, and no retry will change that.
fn read_only_response(state: &AppState) -> axum::response::Response {
    (
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        read_only_headers(state),
        "Dashboard configuration storage is read-only",
    )
        .into_response()
}

/// The state directory was writable at startup but this write still failed — a
/// full or failing disk, say. Deliberately *not* the read-only response: that
/// one promises a permanent condition the client should surface as a banner,
/// and the read-only header would contradict it.
fn write_failed_response(state: &AppState) -> axum::response::Response {
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        read_only_headers(state),
        "Failed to save the dashboard configuration",
    )
        .into_response()
}

fn read_only_headers(state: &AppState) -> [(axum::http::HeaderName, String); 1] {
    [(
        axum::http::HeaderName::from_static(READ_ONLY_HEADER),
        state.config.is_read_only().to_string(),
    )]
}

async fn static_handler(uri: axum::http::Uri) -> impl IntoResponse {
    let mut path = uri.path().trim_start_matches('/');

    // The nested API router's own fallback catches most unmatched API paths, but
    // not the bare prefix (`/api`, `/api/`), which never routes into the nest.
    // Those must not answer with the app shell either.
    if path == "api" || path.starts_with("api/") {
        return not_found();
    }

    if path.is_empty() {
        path = "index.html";
    }

    // Try exact file match first
    if let Some(file) = FrontendAssets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return (
            axum::http::StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, mime.as_ref().to_string())],
            file.data.into_owned(),
        )
            .into_response();
    }

    // SPA fallback: serve index.html for any unmatched route
    if let Some(index) = FrontendAssets::get("index.html") {
        return (
            axum::http::StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/html".to_string())],
            index.data.into_owned(),
        )
            .into_response();
    }

    (axum::http::StatusCode::NOT_FOUND, "Not Found").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::keys::EngineKeys;
    use crate::hec::ExportStatus;
    use tokio::sync::{Mutex, RwLock};

    /// Spawns the server over a fresh state directory and returns its address
    /// alongside the directory guard, which must stay alive for the test.
    async fn spawn(state_dir: &std::path::Path) -> String {
        let (tx, _rx) = broadcast::channel::<String>(16);
        let state = AppState {
            metrics_tx: tx,
            config: Arc::new(ConfigStore::new(state_dir).await),
            hec_config: Arc::new(RwLock::new(None)),
            engine_keys: Arc::new(RwLock::new(EngineKeys::new())),
            engine_keys_path: state_dir.join("engine-keys.json"),
            hec_path: state_dir.join("hec.json"),
            hec_insecure: false,
            export_status: Arc::new(Mutex::new(ExportStatus::disabled())),
            sinks_config: Arc::new(RwLock::new(sinks::SinksConfig::default())),
            sink_paths: SinkPaths::in_state_dir(state_dir),
            local_status: Arc::new(std::sync::Mutex::new(sinks::LocalStatus::default())),
            hostname: "test-host".into(),
        };
        let app = create_router(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        format!("http://{addr}")
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let resp = reqwest::get(format!("{base}/healthz"))
            .await
            .expect("request to /healthz");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn version_endpoint_reports_the_package_version() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let resp = reqwest::get(format!("{base}/api/version")).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn reading_with_no_document_reports_absent() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();

        assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);
        assert_eq!(resp.text().await.unwrap(), "");
    }

    #[tokio::test]
    async fn write_then_read_returns_the_document_byte_identically() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let document = r#"{"schemaVersion":1,"pages":[{"name":"Overview"}]}"#;

        let put = reqwest::Client::new()
            .put(format!("{base}/api/dashboard"))
            .body(document)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::NO_CONTENT);

        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), document);
    }

    #[tokio::test]
    async fn a_document_the_server_cannot_interpret_round_trips_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        // Deliberately not JSON: the server must store bytes, not documents.
        let opaque: Vec<u8> = vec![0xff, 0xfe, 0x00, b'{', b'n', b'o', b'p', b'e'];

        let put = reqwest::Client::new()
            .put(format!("{base}/api/dashboard"))
            .body(opaque.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::NO_CONTENT);

        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.bytes().await.unwrap().to_vec(), opaque);
    }

    #[tokio::test]
    async fn a_write_over_the_size_cap_is_rejected_and_leaves_the_document_alone() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();

        client
            .put(format!("{base}/api/dashboard"))
            .body("original")
            .send()
            .await
            .unwrap();

        let oversized = vec![b'x'; MAX_DOCUMENT_BYTES + 1];
        let put = client
            .put(format!("{base}/api/dashboard"))
            .body(oversized)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        assert_eq!(resp.text().await.unwrap(), "original");
    }

    #[tokio::test]
    async fn delete_removes_the_document_and_a_later_read_reports_absent() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();

        client
            .put(format!("{base}/api/dashboard"))
            .body("{}")
            .send()
            .await
            .unwrap();

        let deleted = client
            .delete(format!("{base}/api/dashboard"))
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);

        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn a_writable_instance_reports_that_it_is_not_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();

        assert_eq!(
            resp.headers().get(READ_ONLY_HEADER).unwrap(),
            "false",
            "read-only status must be discoverable from the read"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unwritable_state_directory_serves_reads_and_refuses_writes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        tokio::fs::create_dir(&state_dir).await.unwrap();
        tokio::fs::write(state_dir.join("dashboards.json"), b"{\"seeded\":true}")
            .await
            .unwrap();
        tokio::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o555))
            .await
            .unwrap();

        // Root ignores directory permissions; CI runs unprivileged, where this
        // exercises the real read-only path.
        let probe = state_dir.join(".privilege-check");
        if tokio::fs::write(&probe, b"").await.is_ok() {
            let _ = tokio::fs::remove_file(&probe).await;
            tokio::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
            eprintln!("skipping: running privileged, directory permissions do not apply");
            return;
        }

        let base = spawn(&state_dir).await;

        // The server came up rather than refusing to start.
        let health = reqwest::get(format!("{base}/healthz")).await.unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::OK);

        let read = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        assert_eq!(read.status(), reqwest::StatusCode::OK);
        assert_eq!(read.headers().get(READ_ONLY_HEADER).unwrap(), "true");
        assert_eq!(read.text().await.unwrap(), "{\"seeded\":true}");

        let client = reqwest::Client::new();
        let write = client
            .put(format!("{base}/api/dashboard"))
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(write.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            write.headers().get(READ_ONLY_HEADER).unwrap(),
            "true",
            "the refusal must agree with the read-only header it carries"
        );

        let deleted = client
            .delete(format!("{base}/api/dashboard"))
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(deleted.headers().get(READ_ONLY_HEADER).unwrap(), "true");

        tokio::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
    }

    /// A directory that was writable at startup but is not any more. This is a
    /// plain failure, not the permanent read-only condition — reporting it as
    /// read-only would contradict the header, which still says `false`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_write_that_fails_after_startup_is_not_reported_as_read_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        tokio::fs::create_dir(&state_dir).await.unwrap();

        let base = spawn(&state_dir).await;
        let client = reqwest::Client::new();

        // Writable at startup, so the store probed clean.
        let first = client
            .put(format!("{base}/api/dashboard"))
            .body("original")
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), reqwest::StatusCode::NO_CONTENT);

        tokio::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o555))
            .await
            .unwrap();

        let probe = state_dir.join(".privilege-check");
        if tokio::fs::write(&probe, b"").await.is_ok() {
            let _ = tokio::fs::remove_file(&probe).await;
            tokio::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
            eprintln!("skipping: running privileged, directory permissions do not apply");
            return;
        }

        let failed = client
            .put(format!("{base}/api/dashboard"))
            .body("replacement")
            .send()
            .await
            .unwrap();
        assert_eq!(failed.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            failed.headers().get(READ_ONLY_HEADER).unwrap(),
            "false",
            "the instance is not read-only; this write just failed"
        );

        tokio::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();

        // The failed write left the previous document untouched.
        let resp = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        assert_eq!(resp.text().await.unwrap(), "original");
    }

    #[tokio::test]
    async fn an_unmatched_api_path_returns_404_rather_than_the_app_shell() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        for path in ["/api/nope", "/api/dashboard/extra", "/api/", "/api"] {
            let resp = reqwest::get(format!("{base}{path}")).await.unwrap();
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::NOT_FOUND,
                "{path} should 404"
            );
        }
    }

    #[tokio::test]
    async fn a_legacy_document_without_the_export_section_loads_as_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(
            state_dir.join("dashboards.json"),
            r#"{"version":1,"pages":[{"id":"p1","name":"Overview","panels":[]}]}"#,
        )
        .unwrap();

        let base = spawn(&state_dir).await;

        let read = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .expect("read the document");
        assert_eq!(read.status(), reqwest::StatusCode::OK);

        let status: serde_json::Value = reqwest::get(format!("{base}/api/export-status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["state"], "disabled");
        assert_eq!(status["reachable"], false);
    }

    #[tokio::test]
    async fn export_status_reports_the_disabled_shape_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let status: serde_json::Value = reqwest::get(format!("{base}/api/export-status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            status,
            serde_json::json!({
                "state": "disabled",
                "reachable": false,
                "last_ok_ms": null,
                "last_error": null,
                "dropped_count": 0,
                // The local sinks report through the same route (ADR 0007), so
                // "is Splunk getting it" and "is the disk getting it" are one
                // answer. Both off is the default shape, and it is asserted in
                // full because this object is the contract the dialog renders.
                "local": {
                    "store_enabled": false,
                    "events_enabled": false,
                    "store_rows": 0,
                    "store_bytes": 0,
                    "events_bytes": 0,
                    "retention_hours": 24,
                    "store_max_bytes": 0,
                    "store_min_free_bytes": 0,
                    "error": null,
                },
            })
        );
    }

    /// The same secret contract for an engine API key: masked on read, kept on
    /// an empty save, revoked when its entry disappears, and — the bit a unit
    /// test cannot prove — never written into the stored document, only into
    /// the key file, while the HEC surgery on the same request still works.
    #[tokio::test]
    async fn a_stored_engine_key_is_masked_kept_revoked_and_never_in_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();
        let key_file = dir.path().join("engine-keys.json");

        let with_key = r#"{"version":3,"pages":[],"engines":{"endpoints":[{"endpoint":"http://127.0.0.1:18500","api_key":"super-secret-key-abc"}]}}"#;
        let put = client
            .put(format!("{base}/api/dashboard"))
            .body(with_key)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::NO_CONTENT);

        // Read back masked; the real key is in the key file and nowhere else.
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["engines"]["endpoints"][0]["api_key"], "…-abc");
        assert_eq!(
            value["engines"]["endpoints"][0]["endpoint"],
            "http://127.0.0.1:18500"
        );
        let stored_on_disk = std::fs::read_to_string(dir.path().join("dashboards.json")).unwrap();
        assert!(
            !stored_on_disk.contains("super-secret-key-abc"),
            "{stored_on_disk}"
        );
        assert!(!stored_on_disk.contains("engines"), "{stored_on_disk}");
        let key_file_body = std::fs::read_to_string(&key_file).unwrap();
        assert!(
            key_file_body.contains("super-secret-key-abc"),
            "{key_file_body}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o600,
                "a token file must not be world-readable"
            );
        }

        // Re-sending what the UI was served (the mask) keeps the stored key —
        // and the mask must never become the credential the engine is polled
        // with.
        let masked_save = r#"{"version":3,"pages":[],"engines":{"endpoints":[{"endpoint":"http://127.0.0.1:18500","api_key":"…-abc"}]}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(masked_save)
            .send()
            .await
            .unwrap();
        let body = std::fs::read_to_string(&key_file).unwrap();
        assert!(body.contains("super-secret-key-abc"), "{body}");
        assert!(
            !body.contains("…-abc"),
            "the mask was stored as a key: {body}"
        );

        // A typed key replaces it, and a key for a second endpoint accumulates
        // rather than replacing the whole set.
        let second = r#"{"version":3,"pages":[],"engines":{"endpoints":[{"endpoint":"http://127.0.0.1:18500","api_key":"rotated-key-999"},{"endpoint":"http://127.0.0.1:8000","api_key":"vllm-key-777"}]}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(second)
            .send()
            .await
            .unwrap();
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let keys = value["engines"]["endpoints"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0]["api_key"], "…-999");
        assert_eq!(keys[1]["api_key"], "…-777");

        // Both secret sections survive the same request.
        let both = r#"{"version":3,"pages":[],"export":{"hec":{"url":"https://splunk.example:8088/services/collector","token":"hec-token-555","index":"metrics","events_index":"main"}},"engines":{"endpoints":[{"endpoint":"http://127.0.0.1:18500","api_key":"engine-key-111"}]}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(both)
            .send()
            .await
            .unwrap();
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["export"]["hec"]["token"], "…-555");
        assert_eq!(value["engines"]["endpoints"][0]["api_key"], "…-111");
        let stored_on_disk = std::fs::read_to_string(dir.path().join("dashboards.json")).unwrap();
        assert!(
            !stored_on_disk.contains("engine-key-111"),
            "{stored_on_disk}"
        );
        assert!(
            !stored_on_disk.contains("hec-token-555"),
            "{stored_on_disk}"
        );

        // Dropping the entry revokes it: the file goes, and a later masked
        // save cannot resurrect it.
        client
            .put(format!("{base}/api/dashboard"))
            .body(r#"{"version":3,"pages":[]}"#)
            .send()
            .await
            .unwrap();
        assert!(
            !key_file.exists(),
            "the key file outlived the section that owns it"
        );
        client
            .put(format!("{base}/api/dashboard"))
            .body(masked_save)
            .send()
            .await
            .unwrap();
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            value["engines"].is_null(),
            "a masked re-save after a revoke must not invent a key: {value}"
        );
    }

    /// Adopting an endpoint is the same document transport carrying a second

    #[tokio::test]
    async fn the_stored_hec_token_is_masked_on_read_and_kept_on_empty_save() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();

        let with_token = r#"{"version":1,"pages":[],"export":{"hec":{"url":"https://splunk.example:8088/services/collector","token":"super-secret-token-abc","index":"metrics","events_index":"main"}}}"#;
        let put = client
            .put(format!("{base}/api/dashboard"))
            .body(with_token)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::NO_CONTENT);

        // Read: the token comes back masked, nothing else changes.
        let read = reqwest::get(format!("{base}/api/dashboard")).await.unwrap();
        let value: serde_json::Value = read.json().await.unwrap();
        assert_eq!(value["export"]["hec"]["token"], "…-abc");
        assert_eq!(
            value["export"]["hec"]["url"],
            "https://splunk.example:8088/services/collector"
        );

        // Save with the empty token keeps the stored one — the client never
        // re-sends what it cannot see.
        let empty_token = r#"{"version":1,"pages":[],"export":{"hec":{"url":"https://splunk.example:8088/services/collector","token":"","index":"metrics","events_index":"main"}}}"#;
        let put = client
            .put(format!("{base}/api/dashboard"))
            .body(empty_token)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::NO_CONTENT);
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            value["export"]["hec"]["token"], "…-abc",
            "empty save must keep the stored token"
        );

        // A fresh token replaces it.
        let fresh_token = r#"{"version":1,"pages":[],"export":{"hec":{"url":"https://splunk.example:8088/services/collector","token":"brand-new-token-xyz","index":"metrics","events_index":"main"}}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(fresh_token)
            .send()
            .await
            .unwrap();
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["export"]["hec"]["token"], "…-xyz");

        // Dropping the section disables the export and forgets the token: a
        // later save with an empty token must not resurrect it.
        client
            .put(format!("{base}/api/dashboard"))
            .body(r#"{"version":1,"pages":[]}"#)
            .send()
            .await
            .unwrap();
        client
            .put(format!("{base}/api/dashboard"))
            .body(empty_token)
            .send()
            .await
            .unwrap();
        let value: serde_json::Value = reqwest::get(format!("{base}/api/dashboard"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            value["export"].get("hec").is_none(),
            "the HEC section is gone for good (a token-less target is disabled, not saved)"
        );
    }

    #[tokio::test]
    async fn the_connectivity_test_reports_misconfigured_without_a_section() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let body: serde_json::Value = reqwest::Client::new()
            .post(format!("{base}/api/export/test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["outcome"], "misconfigured");
    }

    #[tokio::test]
    async fn the_connectivity_test_reports_unreachable_for_a_refused_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();

        // Port 1 on loopback is refused by any sensible machine.
        let doc = r#"{"version":1,"pages":[],"export":{"hec":{"url":"http://127.0.0.1:1/collector","token":"t","index":"metrics","events_index":"main"}}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(doc)
            .send()
            .await
            .unwrap();

        let body: serde_json::Value = client
            .post(format!("{base}/api/export/test"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["outcome"], "unreachable");
        assert_eq!(body["index"], "metrics");
    }

    #[tokio::test]
    async fn the_key_test_reports_nothing_to_test_when_no_credential_exists() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let body: serde_json::Value = reqwest::Client::new()
            .post(format!("{base}/api/engine-key/test"))
            .json(&serde_json::json!({"endpoint": "http://127.0.0.1:1", "api_key": ""}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["auth"], "no-key");
        assert_eq!(body["metrics"], "skipped");
    }

    #[tokio::test]
    async fn a_masked_field_tests_the_stored_key_rather_than_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();
        client
            .put(format!("{base}/api/dashboard"))
            .body(r#"{"version":3,"pages":[],"engines":{"endpoints":[{"endpoint":"http://127.0.0.1:1","api_key":"stored-key"}]}}"#)
            .send()
            .await
            .unwrap();

        // The dialog cannot see what it saved, so it sends the mask back.
        // `unreachable` rather than `no-key` is the proof: the closed port was
        // asked with the stored credential.
        let body: serde_json::Value = client
            .post(format!("{base}/api/engine-key/test"))
            .json(&serde_json::json!({"endpoint": "http://127.0.0.1:1", "api_key": "…-key"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["auth"], "unreachable");
        assert_eq!(body["metrics"], "skipped");
    }

    #[tokio::test]
    async fn the_key_test_refuses_to_probe_without_an_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let resp = reqwest::Client::new()
            .post(format!("{base}/api/engine-key/test"))
            .json(&serde_json::json!({"api_key": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn the_connectivity_test_uses_an_unsaved_override_instead_of_the_stored_target() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();

        // Stored target points at a refused port; the dialog is mid-edit with
        // a *different* (also refused, but distinguishably so) URL that was
        // never saved.
        let doc = r#"{"version":1,"pages":[],"export":{"hec":{"url":"http://127.0.0.1:1/collector","token":"stored-token","index":"metrics","events_index":"main"}}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(doc)
            .send()
            .await
            .unwrap();

        let override_body =
            r#"{"url":"http://127.0.0.1:2/collector","token":"typed-token","index":"typed-index"}"#;
        let body: serde_json::Value = client
            .post(format!("{base}/api/export/test"))
            .body(override_body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // Both ports are refused, so the outcome is the same either way — the
        // index in the response is what actually proves the override (not the
        // stored config) was tested.
        assert_eq!(body["outcome"], "unreachable");
        assert_eq!(body["index"], "typed-index");
    }

    #[tokio::test]
    async fn the_connectivity_test_falls_back_to_the_stored_token_for_a_masked_override() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;
        let client = reqwest::Client::new();

        let doc = r#"{"version":1,"pages":[],"export":{"hec":{"url":"http://127.0.0.1:1/collector","token":"stored-token","index":"metrics","events_index":"main"}}}"#;
        client
            .put(format!("{base}/api/dashboard"))
            .body(doc)
            .send()
            .await
            .unwrap();

        // The dialog reseeds its token field with the masked value on open;
        // testing without touching it must not send that placeholder as a
        // literal token.
        let override_body = r#"{"url":"http://127.0.0.1:1/collector","token":"…oken"}"#;
        let body: serde_json::Value = client
            .post(format!("{base}/api/export/test"))
            .body(override_body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["outcome"], "unreachable");
        assert_eq!(
            body["index"], "metrics",
            "falls back to the stored index too"
        );
    }

    #[tokio::test]
    async fn an_unsupported_method_on_the_config_route_is_not_the_app_shell() {
        let dir = tempfile::tempdir().unwrap();
        let base = spawn(dir.path()).await;

        let resp = reqwest::Client::new()
            .post(format!("{base}/api/dashboard"))
            .body("{}")
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);
    }
}
