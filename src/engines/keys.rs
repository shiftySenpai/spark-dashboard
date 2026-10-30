//! Operator-configured engine API keys, and the document surgery that moves
//! them.
//!
//! An auth-gated engine (vLLM behind a token, Strata's front, llama.cpp behind
//! a proxy) answers `/health` openly and 401s on everything else, so without
//! the key the dashboard shows a permanently metric-less "Running" engine. Keys
//! could only come from `--engine-api-key` / `--provider-api-key`, which no
//! browser can set.
//!
//! The storage model is the one the Splunk HEC token already uses (see
//! `crate::hec`): the credential lives in its own host-wide file next to
//! `hec.json`, never in the dashboard document. The document is the transport —
//! the settings dialog reads the section out of the served document (masked)
//! and writes it back wholesale — so the API keeps one save path. Consequences,
//! all inherited from that design:
//!
//! * a key is **write-only** through the API: `GET /api/dashboard` projects it
//!   back as `…abcd`, so a stolen document or an open dashboard tab cannot
//!   leak it;
//! * saving with an empty (or still-masked) key means *keep the stored one*,
//!   because the client cannot re-send what it cannot see;
//! * deleting the entry, or the whole section, is what removes a key.

use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

use crate::hec::mask_token;

/// Endpoint base URL (as detected/configured, e.g. `http://127.0.0.1:18500`) →
/// bearer token. A `BTreeMap` so the projected section is byte-stable across
/// saves — a document that only reordered its keys should not look like an edit.
pub type EngineKeys = BTreeMap<String, String>;

pub type SharedEngineKeys = std::sync::Arc<tokio::sync::RwLock<EngineKeys>>;

/// One entry of the document's `engines.endpoints` section.
#[derive(Deserialize)]
struct DocumentEntry {
    endpoint: String,
    #[serde(default)]
    api_key: String,
}

/// A placeholder the client sends instead of a key it cannot see (the value it
/// was served, or nothing at all). Both mean "leave the stored key alone".
pub(crate) fn is_placeholder(value: &str) -> bool {
    value.is_empty() || value.starts_with('…')
}

/// The keys carried by raw dashboard-document bytes, skipping the placeholders.
/// `None` when the document is not parseable JSON; an absent or empty section
/// is an empty map ("no operator keys"), which is how a save removes them.
pub fn keys_from_document(document: &[u8]) -> Option<EngineKeys> {
    let value: Value = serde_json::from_slice(document).ok()?;
    let Some(endpoints) = value.get("engines").and_then(|e| e.get("endpoints")) else {
        return Some(EngineKeys::new());
    };
    let mut keys = EngineKeys::new();
    for entry in endpoints.as_array().into_iter().flatten() {
        let Ok(entry) = serde_json::from_value::<DocumentEntry>(entry.clone()) else {
            continue;
        };
        if entry.endpoint.trim().is_empty() || is_placeholder(&entry.api_key) {
            continue;
        }
        keys.insert(entry.endpoint.trim().to_string(), entry.api_key);
    }
    Some(keys)
}
/// Fills placeholder keys back in from `stored` so a save that only edited
/// layout does not wipe every credential. `None` when there is nothing to fill.
pub fn retain_keys_in_document(new_document: &[u8], stored: &EngineKeys) -> Option<Vec<u8>> {
    if stored.is_empty() {
        return None;
    }
    let mut value: Value = serde_json::from_slice(new_document).ok()?;
    let endpoints = value
        .get_mut("engines")?
        .get_mut("endpoints")?
        .as_array_mut()?;
    let mut filled = false;
    for entry in endpoints.iter_mut() {
        let Some(api_key) = entry.get("api_key").and_then(Value::as_str) else {
            continue;
        };
        if !is_placeholder(api_key) {
            continue;
        }
        let Some(endpoint) = entry.get("endpoint").and_then(Value::as_str) else {
            continue;
        };
        if let Some(key) = stored.get(endpoint.trim()) {
            entry["api_key"] = Value::String(key.clone());
            filled = true;
        }
    }
    filled.then(|| serde_json::to_vec(&value).unwrap_or_default())
}

/// Replaces the document's `engines` section with `keys`, each token masked for
/// display, so the settings dialog can show which endpoints have a key without
/// being able to read it. An empty map removes the section instead: the dialog
/// reads absence as "no keys configured". `None` when the document is not
/// parseable JSON.
pub fn project_keys_into_document(document: &[u8], keys: &EngineKeys) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(document).ok()?;
    if keys.is_empty() {
        let removed = value
            .as_object_mut()
            .and_then(|o| o.remove("engines"))
            .is_some();
        return removed.then(|| serde_json::to_vec(&value).unwrap_or_default());
    }
    let endpoints: Vec<Value> = keys
        .iter()
        .map(|(endpoint, key)| json!({ "endpoint": endpoint, "api_key": mask_token(key) }))
        .collect();
    value["engines"] = json!({ "endpoints": endpoints });
    serde_json::to_vec(&value).ok()
}

/// Drops the `engines` section so the stored document holds layout only and the
/// key file stays the single source of truth. `None` when there was nothing to
/// strip.
pub fn strip_keys_from_document(document: &[u8]) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(document).ok()?;
    let removed = value
        .as_object_mut()
        .and_then(|o| o.remove("engines"))
        .is_some();
    removed.then(|| serde_json::to_vec(&value).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Shared key file
// ---------------------------------------------------------------------------

/// Reads the shared key file. `None` when absent or unparseable — either is
/// "no operator keys".
pub async fn load_shared_keys(path: &Path) -> Option<EngineKeys> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Writes the shared key file: parent directory created, mode 0600 (it holds
/// tokens), and an atomic temp-file-then-rename so a crash mid-write leaves the
/// previous file rather than a truncated set of credentials. Same shape as
/// [`crate::hec::save_shared_hec`].
pub async fn save_shared_keys(path: &Path, keys: &EngineKeys) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let bytes = serde_json::to_vec_pretty(keys)?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = tokio::fs::File::create(&tmp).await?;
    file.write_all(&bytes).await?;
    file.sync_all().await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).await?;
    }
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

/// Removes the shared key file. An absent file is already the desired state.
pub async fn clear_shared_keys(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// What `POST /api/engine-key/test` reports. Two verdicts because they are two
/// facts: a key the engine's model route takes is not yet a key that reaches
/// `/metrics`, and the panels need the second one. `metrics: "skipped"` is the
/// probe saying it never got that far, so the dialog states one true thing
/// instead of the same 401 twice.
///
/// The codes are the wire contract with `frontend/src/lib/engineKeys.ts`; the
/// operator-facing sentences live there, not here.
#[derive(serde::Serialize)]
pub struct KeyTestOutcome {
    pub auth: &'static str,
    pub metrics: &'static str,
}

/// A status as a verdict about *this key*. Anything that is neither accepted nor
/// a refusal nor a missing route answers nothing an operator could act on — a 500
/// is not evidence about a credential — so it reports the code no answer gets.
fn classify(status: reqwest::StatusCode) -> &'static str {
    match status.as_u16() {
        200..=299 => "ok",
        401 | 403 => "rejected",
        404 => "not-found",
        _ => "unreachable",
    }
}

async fn probe(client: &reqwest::Client, url: &str, api_key: &str) -> &'static str {
    match client
        .get(url)
        .header("Authorization", format!("Bearer {api_key}"))
        .send()
        .await
    {
        Ok(response) => classify(response.status()),
        // Connection refused, DNS failure, timeout: nothing answered.
        Err(_) => "unreachable",
    }
}

/// Ask `endpoint` whether `api_key` is its key, then whether the same key gets
/// `/metrics` — the route the panels read, and the one an inference-only proxy
/// does not serve at all.
///
/// `/v1/models` is the authenticated route for every adapter, so it is asked
/// first; an endpoint without that route is judged on `/metrics` instead, so an
/// engine that gates only its metrics still gets a verdict rather than "no route
/// to test". A placeholder key is not a key: this is how an empty field means
/// "test what is stored", and the caller has already substituted it.
pub async fn run_test(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: Option<&str>,
) -> KeyTestOutcome {
    let Some(api_key) = api_key.filter(|key| !is_placeholder(key)) else {
        return KeyTestOutcome {
            auth: "no-key",
            metrics: "skipped",
        };
    };
    let endpoint = endpoint.trim_end_matches('/');
    let models = probe(client, &format!("{endpoint}/v1/models"), api_key).await;
    let auth = if models == "not-found" {
        probe(client, &format!("{endpoint}/metrics"), api_key).await
    } else {
        models
    };
    if auth != "ok" {
        return KeyTestOutcome {
            auth,
            metrics: "skipped",
        };
    }
    KeyTestOutcome {
        auth,
        metrics: probe(client, &format!("{endpoint}/metrics"), api_key).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// An engine stand-in: answers `/metrics` and everything else with the
    /// status it was given, whatever the request. Only the status matters to
    /// the verdicts under test.
    async fn stub_engine(models_status: u16, metrics_status: u16) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 512];
                let read = sock.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]).into_owned();
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                let status = if path.starts_with("/metrics") {
                    metrics_status
                } else {
                    models_status
                };
                let reply = format!(
                    "HTTP/1.1 {status} x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    fn client() -> reqwest::Client {
        reqwest::Client::new()
    }

    fn doc(entries: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "version": 3,
            "pages": [{"id": "p1", "title": "Spark", "panels": []}],
            "engines": { "endpoints": entries },
        }))
        .unwrap()
    }

    #[test]
    fn reads_keys_and_skips_placeholders() {
        let bytes = doc(json!([
            {"endpoint": "http://127.0.0.1:18500", "api_key": "secret"},
            {"endpoint": "http://h:8000", "api_key": ""},
            {"endpoint": "http://m:8000", "api_key": "…abcd"},
            {"endpoint": "  ", "api_key": "x"},
            "not-an-entry",
        ]));
        let keys = keys_from_document(&bytes).unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(
            keys.get("http://127.0.0.1:18500").map(String::as_str),
            Some("secret")
        );
    }

    #[test]
    fn absent_section_is_no_keys_not_an_error() {
        let bytes = serde_json::to_vec(&json!({"version": 3, "pages": []})).unwrap();
        assert_eq!(keys_from_document(&bytes).map(|k| k.len()), Some(0));
        // unparsable bytes are the only `None`
        assert!(keys_from_document(b"{").is_none());
    }

    #[test]
    fn a_save_that_only_edits_layout_keeps_every_stored_key() {
        let stored: EngineKeys =
            [("http://127.0.0.1:18500".to_string(), "secret".to_string())].into();
        let bytes = doc(json!([{"endpoint": "http://127.0.0.1:18500", "api_key": "…cret"}]));
        let filled = retain_keys_in_document(&bytes, &stored).unwrap();
        assert_eq!(
            keys_from_document(&filled)
                .unwrap()
                .get("http://127.0.0.1:18500")
                .map(String::as_str),
            Some("secret")
        );
        // a key the operator actually typed is never overwritten
        let typed = doc(json!([{"endpoint": "http://127.0.0.1:18500", "api_key": "fresh"}]));
        assert_eq!(retain_keys_in_document(&typed, &stored), None);
        // nothing stored, nothing to retain
        assert_eq!(retain_keys_in_document(&bytes, &EngineKeys::new()), None);
    }

    #[test]
    fn a_key_the_client_cannot_see_is_never_stored_as_a_real_key() {
        // The masked value comes back from GET; round-tripping it must not
        // silently turn `…cret` into a bearer token.
        let bytes = doc(json!([{"endpoint": "http://h:8000", "api_key": "…cret"}]));
        assert!(keys_from_document(&bytes).unwrap().is_empty());
    }

    #[test]
    fn projection_masks_and_strip_removes() {
        let bytes = doc(json!([{"endpoint": "http://h:8000", "api_key": "leaked-in-doc"}]));
        let stored: EngineKeys = [("http://h:8000".to_string(), "super-secret".to_string())].into();
        let projected =
            String::from_utf8(project_keys_into_document(&bytes, &stored).unwrap()).unwrap();
        assert!(projected.contains("…cret"), "{projected}");
        assert!(!projected.contains("super-secret"), "{projected}");
        // what we store never carries the section at all
        let stripped = String::from_utf8(strip_keys_from_document(&bytes).unwrap()).unwrap();
        assert!(!stripped.contains("engines"), "{stripped}");
        assert!(!stripped.contains("leaked-in-doc"), "{stripped}");
        // stored bytes keep their layout untouched
        assert!(stripped.contains("\"Spark\""), "{stripped}");
    }

    #[test]
    fn projecting_no_keys_removes_the_stale_section() {
        let bytes = doc(json!([{"endpoint": "http://h:8000", "api_key": "…abcd"}]));
        let out = project_keys_into_document(&bytes, &EngineKeys::new()).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("engines"));
        // nothing to strip is `None`, so the caller stores the bytes verbatim
        assert!(
            strip_keys_from_document(&serde_json::to_vec(&json!({"version": 3})).unwrap())
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_absent_or_masked_key_is_nothing_to_test() {
        let outcome = run_test(&client(), "http://127.0.0.1:1", None).await;
        assert_eq!((outcome.auth, outcome.metrics), ("no-key", "skipped"));
        // The dialog sends what it was served; that is not a credential either.
        let outcome = run_test(&client(), "http://127.0.0.1:1", Some("…cret")).await;
        assert_eq!((outcome.auth, outcome.metrics), ("no-key", "skipped"));
    }

    #[tokio::test]
    async fn a_key_the_model_route_takes_is_still_only_half_a_pass() {
        // The shape the panels care about: an engine that lists its models but
        // keeps /metrics shut reports green on the credential and nothing on
        // the dashboard, which is two different sentences.
        let endpoint = stub_engine(200, 401).await;
        let outcome = run_test(&client(), &endpoint, Some("k")).await;
        assert_eq!((outcome.auth, outcome.metrics), ("ok", "rejected"));
    }

    #[tokio::test]
    async fn a_refused_key_is_never_asked_for_metrics() {
        // 200 on /metrics here, and the verdict must still say it never got
        // there: reporting `skipped` is what stops the dialog blaming the
        // metrics route for a credential that failed one request earlier.
        let endpoint = stub_engine(401, 200).await;
        let outcome = run_test(&client(), &endpoint, Some("k")).await;
        assert_eq!((outcome.auth, outcome.metrics), ("rejected", "skipped"));
    }

    #[tokio::test]
    async fn an_endpoint_without_a_model_route_is_judged_on_metrics() {
        let endpoint = stub_engine(404, 200).await;
        let outcome = run_test(&client(), &endpoint, Some("k")).await;
        assert_eq!((outcome.auth, outcome.metrics), ("ok", "ok"));
    }

    #[tokio::test]
    async fn both_routes_absent_is_not_found_rather_than_a_bad_key() {
        let endpoint = stub_engine(404, 404).await;
        let outcome = run_test(&client(), &endpoint, Some("k")).await;
        assert_eq!((outcome.auth, outcome.metrics), ("not-found", "skipped"));
    }

    #[tokio::test]
    async fn nothing_answering_is_unreachable() {
        // Port 1 on loopback is refused by any sensible machine.
        let outcome = run_test(&client(), "http://127.0.0.1:1", Some("k")).await;
        assert_eq!((outcome.auth, outcome.metrics), ("unreachable", "skipped"));
    }

    #[tokio::test]
    async fn shared_file_round_trips_and_restricts_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("engine-keys.json");
        let keys: EngineKeys =
            [("http://127.0.0.1:18500".to_string(), "secret".to_string())].into();
        assert_eq!(load_shared_keys(&path).await, None);
        save_shared_keys(&path, &keys).await.unwrap();
        assert_eq!(load_shared_keys(&path).await, Some(keys));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o600,
                "a token file must not be world-readable"
            );
        }
        clear_shared_keys(&path).await.unwrap();
        assert_eq!(load_shared_keys(&path).await, None);
        // clearing an absent file is the already-disabled state, not an error
        clear_shared_keys(&path).await.unwrap();
    }
}
