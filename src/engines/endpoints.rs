//! Endpoints the operator adopted for monitoring, and the document surgery
//! that moves them.
//!
//! Detection sees engines running as this user on this host, and `--engine-url`
//! registers one more — at startup, so it costs a restart. An engine on another
//! box is neither, so until now the only way to watch it was to restart with the
//! right flags. An *adopted* endpoint is that registration at runtime: the
//! operator names a URL and an engine type in the Settings dialog, and the
//! collector polls it from the next detection tick.
//!
//! Storage follows the engine key file (ADR 0006) rather than the document: the
//! collector needs this list and the server never parses the document it keeps
//! (ADR 0002), so the document is the transport and
//! `<state-dir>/engine-endpoints.json` is the source of truth. It is host-wide
//! for the same reason the keys are — every instance on the box watches the same
//! engines — and it is mode 0600 like them, because a list of internal hosts and
//! ports is not something a world-readable file should leak even though it holds
//! no credential.
//!
//! This module owns the whole `engines` section of the document: an entry can
//! carry a key (see [`crate::engines::keys`]), an engine type, or both. An entry
//! with no `engine_type` is only a place to hold a key, which is what every
//! entry was before adoption existed — so a document written by an older build
//! needs no migration to keep working.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::keys::EngineKeys;
use super::EngineType;
use crate::hec::mask_token;

/// Engine base URL (exactly as the dialog stored it, e.g.
/// `http://192.168.1.202:8080`) → the engine type to poll it as. A `BTreeMap` so
/// the projected section is byte-stable across saves, same as [`EngineKeys`].
pub type AdoptedEndpoints = BTreeMap<String, EngineType>;

pub type SharedAdoptedEndpoints = std::sync::Arc<tokio::sync::RwLock<AdoptedEndpoints>>;

/// One entry of the document's `engines.endpoints` section, read for adoption.
/// `api_key` is deliberately absent: credentials belong to the key file, and
/// reading them here would put a second path to a secret in the server.
#[derive(serde::Deserialize)]
struct DocumentEntry {
    endpoint: String,
    /// The wire form of [`EngineType`] — the same strings `/ws` reports, which
    /// is what the dialog already holds for a detected engine. Anything else
    /// (a hand-edited `"vllm"` for it) fails to parse and skips the entry, so a
    /// bad type never adopts a wrong engine and never loses the entry's key:
    /// keys are read by [`crate::engines::keys::keys_from_document`] on its own.
    engine_type: Option<EngineType>,
}

/// The endpoints the document asks to be monitored. `None` only when the bytes
/// are not JSON; an absent or empty section is an empty map, which is how a save
/// un-adopts everything.
pub fn endpoints_from_document(document: &[u8]) -> Option<AdoptedEndpoints> {
    let value: Value = serde_json::from_slice(document).ok()?;
    let Some(endpoints) = value.get("engines").and_then(|e| e.get("endpoints")) else {
        return Some(AdoptedEndpoints::new());
    };
    let mut adopted = AdoptedEndpoints::new();
    for entry in endpoints.as_array().into_iter().flatten() {
        let Ok(entry) = serde_json::from_value::<DocumentEntry>(entry.clone()) else {
            continue;
        };
        let Some(engine_type) = entry.engine_type else {
            continue;
        };
        let endpoint = entry.endpoint.trim();
        if endpoint.is_empty() {
            continue;
        }
        adopted.insert(endpoint.to_string(), engine_type);
    }
    Some(adopted)
}

/// Replaces the document's `engines` section with the union of `keys` and
/// `adopted`: one entry per endpoint, its token masked for display (`…abcd`) so
/// the dialog can show that a key exists without ever reading it, and its
/// `engine_type` where the operator adopted it. An empty pair removes the
/// section instead — the dialog reads absence as "nothing configured". `None`
/// when the document is not parseable JSON.
pub fn project_engines_into_document(
    document: &[u8],
    keys: &EngineKeys,
    adopted: &AdoptedEndpoints,
) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(document).ok()?;
    if keys.is_empty() && adopted.is_empty() {
        let removed = value
            .as_object_mut()
            .and_then(|o| o.remove("engines"))
            .is_some();
        return removed.then(|| serde_json::to_vec(&value).unwrap_or_default());
    }
    let endpoints: Vec<Value> = keys
        .keys()
        .chain(adopted.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|endpoint| {
            let mut entry = json!({
                "endpoint": endpoint,
                // Absent key is empty, which is the dialog's "keep the stored
                // one" encoding and — there being none stored — nothing to keep.
                "api_key": keys.get(endpoint).map(|key| mask_token(key)).unwrap_or_default(),
            });
            if let Some(engine_type) = adopted.get(endpoint) {
                entry["engine_type"] = json!(engine_type);
            }
            entry
        })
        .collect();
    value["engines"] = json!({ "endpoints": endpoints });
    serde_json::to_vec(&value).ok()
}

/// Drops the `engines` section so the stored document holds layout only and the
/// key and endpoint files stay the single source of truth for what they hold.
/// `None` when there was nothing to strip.
pub fn strip_engines_from_document(document: &[u8]) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(document).ok()?;
    let removed = value
        .as_object_mut()
        .and_then(|o| o.remove("engines"))
        .is_some();
    removed.then(|| serde_json::to_vec(&value).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Shared endpoint file
// ---------------------------------------------------------------------------

/// Reads the shared endpoint file. `None` when absent or unparseable — either is
/// "nothing adopted".
pub async fn load_adopted(path: &Path) -> Option<AdoptedEndpoints> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Writes a host-wide state file: parent directory created, mode 0600, and an
/// atomic temp-file-then-rename so a crash mid-write leaves the previous
/// contents rather than a truncated one. Shared by every file beside the state
/// directory — keys, adopted endpoints, discovery targets — because all three
/// describe internal hosts and none of them should be world-readable.
pub async fn write_private_json<T: serde::Serialize>(
    path: &Path,
    value: &T,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let bytes = serde_json::to_vec_pretty(value)?;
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

/// Writes the shared endpoint file. Same shape as [`crate::engines::keys::save_shared_keys`].
pub async fn save_adopted(path: &Path, adopted: &AdoptedEndpoints) -> std::io::Result<()> {
    write_private_json(path, adopted).await
}

/// Removes the shared endpoint file. An absent file is already the desired state.
pub async fn clear_adopted(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(endpoints: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({"version": 6, "pages": [{"title": "Spark"}], "engines": {"endpoints": endpoints}})).unwrap()
    }

    #[test]
    fn only_an_entry_naming_a_type_asks_to_be_monitored() {
        let document = doc(json!([
            // Adopted: an engine on another host, named by URL and type.
            {"endpoint": "http://10.0.0.7:8080", "api_key": "", "engine_type": "Vllm"},
            // Not adopted: a key held for an engine detection will find.
            {"endpoint": "http://127.0.0.1:18500", "api_key": "…abcd"},
            // Trimmed, because the collector dials this string.
            {"endpoint": "  http://h:11434  ", "api_key": "", "engine_type": "Ollama"},
        ]));
        let adopted = endpoints_from_document(&document).unwrap();
        assert_eq!(
            adopted,
            AdoptedEndpoints::from([
                ("http://10.0.0.7:8080".to_string(), EngineType::Vllm),
                ("http://h:11434".to_string(), EngineType::Ollama),
            ])
        );
    }

    #[test]
    fn an_unusable_entry_is_skipped_rather_than_adopting_the_wrong_engine() {
        // A hand-edited lowercase type is not the wire form, and guessing it in
        // would poll the endpoint as nothing. Skipping it costs the adoption and
        // keeps the entry's key, which the key reader parses separately.
        let document = doc(json!([
            {"endpoint": "http://a:8000", "api_key": "k", "engine_type": "vllm"},
            {"endpoint": "", "api_key": "", "engine_type": "Vllm"},
            {"endpoint": "http://b:8000", "api_key": "k"},
        ]));
        assert!(endpoints_from_document(&document).unwrap().is_empty());
        let keys = crate::engines::keys::keys_from_document(&document).unwrap();
        assert_eq!(keys.len(), 2, "the skipped entries keep their keys");
    }

    #[test]
    fn an_absent_section_is_nothing_adopted_not_an_error() {
        let bytes = serde_json::to_vec(&json!({"version": 6, "pages": []})).unwrap();
        assert!(endpoints_from_document(&bytes).unwrap().is_empty());
        assert!(endpoints_from_document(b"not json").is_none());
    }

    #[test]
    fn one_entry_per_endpoint_carries_both_the_mask_and_the_type() {
        let keys = EngineKeys::from([
            ("http://a:8000".to_string(), "supersecretabcd".to_string()),
            ("http://c:11434".to_string(), "tokabcdefghijkl".to_string()),
        ]);
        let adopted = AdoptedEndpoints::from([
            ("http://a:8000".to_string(), EngineType::Vllm),
            ("http://b:8080".to_string(), EngineType::Sglang),
        ]);
        let out: Value = serde_json::from_slice(
            &project_engines_into_document(&doc(json!([])), &keys, &adopted).unwrap(),
        )
        .unwrap();
        let endpoints = out["engines"]["endpoints"].as_array().unwrap();
        // Union, sorted by endpoint, one entry each.
        let by: Vec<(&str, &str, Option<&str>)> = endpoints
            .iter()
            .map(|e| {
                (
                    e["endpoint"].as_str().unwrap(),
                    e["api_key"].as_str().unwrap(),
                    e["engine_type"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            by,
            vec![
                ("http://a:8000", "…abcd", Some("Vllm")),
                ("http://b:8080", "", Some("Sglang")),
                ("http://c:11434", "…ijkl", None),
            ]
        );
    }

    #[test]
    fn projecting_nothing_removes_the_stale_section() {
        let bytes = doc(json!([{"endpoint": "http://h:8000", "api_key": "…abcd"}]));
        let out =
            project_engines_into_document(&bytes, &EngineKeys::new(), &AdoptedEndpoints::new())
                .unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("engines"));
        // Nothing to strip is `None`, so the caller stores the bytes verbatim.
        assert!(
            strip_engines_from_document(&serde_json::to_vec(&json!({"version": 6})).unwrap())
                .is_none()
        );
    }

    #[test]
    fn what_gets_stored_keeps_neither_the_section_nor_the_key() {
        let bytes = doc(
            json!([{"endpoint": "http://h:8000", "api_key": "leaked-in-doc", "engine_type": "Vllm"}]),
        );
        let stripped = String::from_utf8(strip_engines_from_document(&bytes).unwrap()).unwrap();
        assert!(!stripped.contains("engines"), "{stripped}");
        assert!(!stripped.contains("leaked-in-doc"), "{stripped}");
        // stored bytes keep their layout untouched
        assert!(stripped.contains("\"Spark\""), "{stripped}");
    }

    #[tokio::test]
    async fn the_file_round_trips_and_absent_is_the_empty_list() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("engine-endpoints.json");
        assert!(load_adopted(&path).await.is_none());
        let adopted = AdoptedEndpoints::from([
            ("http://10.0.0.7:8080".to_string(), EngineType::LlamaCpp),
            ("http://10.0.0.7:11434".to_string(), EngineType::Ollama),
        ]);
        save_adopted(&path, &adopted).await.unwrap();
        assert_eq!(load_adopted(&path).await.unwrap(), adopted);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "internal hosts, not a public list");
        }
        clear_adopted(&path).await.unwrap();
        assert!(load_adopted(&path).await.is_none());
        // Clearing what is already gone is the desired state, not an error.
        clear_adopted(&path).await.unwrap();
    }

    #[tokio::test]
    async fn the_file_is_written_where_it_does_not_exist_yet() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("nested").join("engine-endpoints.json");
        save_adopted(&path, &AdoptedEndpoints::new()).await.unwrap();
        assert!(path.exists(), "the parent directory is created");
    }
}
