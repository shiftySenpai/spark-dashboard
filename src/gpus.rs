//! Which GPUs the operator has switched off, and which collector tools this
//! host actually has.
//!
//! Like the engine endpoints and discovery files, the selection is host-wide
//! state in the state-dir, not dashboard-document state: which cards exist is
//! a fact about the machine, not about a page layout. The Settings dialog
//! reads it through `GET /api/gpus` and rewrites it through
//! `PUT /api/gpus/config`; the collector reads the in-memory copy every tick,
//! so toggling a GPU takes effect on the next snapshot — no restart.
//!
//! GPUs are keyed by index, the same handle every panel and series already
//! uses. A hardware change that reorders cards therefore also moves toggles —
//! in exchange, nothing new has to ride the wire to identify a card.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::metrics::GpuMetrics;

/// One card as the Settings dialog sees it — enabled or not. This is the
/// full detected set, deliberately wider than the snapshot's GPU list, which
/// only carries enabled cards; a switched-off card has to stay visible here
/// or the toggle that hides it can never be reached again.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct GpuInventoryEntry {
    pub index: u32,
    pub name: Option<String>,
    pub vendor: Option<String>,
    pub enabled: bool,
}

/// One collector tool's availability: whether the binary could be spawned at
/// all, and its `--version` first line when that printed one. An absent
/// `amd-smi`/`xpu-smi` is a documented state, not an error (see the README's
/// "Supported GPU vendors" table) — the tile just falls back.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct GpuToolStatus {
    pub name: String,
    pub found: bool,
    pub version: Option<String>,
}

/// Everything `GET /api/gpus` answers. Published by the collector every tick
/// (cheap: a handful of rows); the tool probe is re-run every minute.
#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct GpuInventory {
    pub gpus: Vec<GpuInventoryEntry>,
    pub tools: Vec<GpuToolStatus>,
}

pub type SharedGpuInventory = Arc<RwLock<GpuInventory>>;
/// The disabled GPU indices. Written by the PUT handler, read by the
/// collector; `<state-dir>/gpu-monitor.json` mirrors it across restarts.
pub type SharedGpuDisabled = Arc<RwLock<Vec<u32>>>;

#[derive(Serialize, Deserialize, Default)]
struct DisabledFile {
    #[serde(default)]
    disabled: Vec<u32>,
}

/// Load the selection; an absent or unreadable file means "all GPUs on".
pub async fn load_disabled(path: &Path) -> Vec<u32> {
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice::<DisabledFile>(&bytes)
            .map(|file| file.disabled)
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Persist the selection through the same private, atomic write the engine
/// files use — sorted and deduped so a re-write is idempotent.
pub async fn save_disabled(path: &Path, disabled: &[u32]) -> std::io::Result<()> {
    let mut sorted: Vec<u32> = disabled
        .iter()
        .copied()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    sorted.sort_unstable();
    crate::engines::endpoints::write_private_json(path, &DisabledFile { disabled: sorted }).await
}

/// Drop the cards the operator switched off. Survivors keep their indices —
/// panels, series, and the engines' NVML-stamped `gpu_indexes` all speak
/// index, so the list may grow holes but never renumbers under them.
pub fn filter_disabled(gpus: &mut Vec<GpuMetrics>, disabled: &[u32]) {
    gpus.retain(|gpu| !gpu.index.is_some_and(|index| disabled.contains(&index)));
}

/// The tools the Settings dialog reports on. The user names NVIDIA's tool,
/// and NVML itself is what we collect through; `nvidia-smi`'s presence is
/// still what an operator checks, so it is probed like the other two.
pub async fn probe_tools() -> Vec<GpuToolStatus> {
    let mut tools = Vec::with_capacity(3);
    for name in ["nvidia-smi", "amd-smi", "xpu-smi"] {
        tools.push(probe_tool(name).await);
    }
    tools
}

async fn probe_tool(name: &str) -> GpuToolStatus {
    let version = match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::process::Command::new(name)
            .arg("--version")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output(),
    )
    .await
    {
        Ok(Ok(output)) => {
            // `found` is decided by the spawn, not the exit: a tool that
            // rejects `--version` is still installed. The version line is a
            // courtesy, first non-empty line of either stream, bounded.
            let text = String::from_utf8_lossy(&output.stdout)
                .lines()
                .chain(String::from_utf8_lossy(&output.stderr).lines())
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(120).collect());
            (true, text)
        }
        // Spawn failed (not on PATH) or timed out — the tool is unusable here.
        _ => (false, None),
    };
    GpuToolStatus {
        name: name.to_string(),
        found: version.0,
        version: version.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(index: Option<u32>) -> GpuMetrics {
        serde_json::from_value(serde_json::json!({
            "index": index,
            "name": null,
            "utilization_percent": null,
            "temperature_celsius": null,
            "power_watts": null,
            "power_limit_watts": null,
            "clock_graphics_mhz": null,
            "clock_sm_mhz": null,
            "clock_memory_mhz": null,
            "fan_speed_percent": null,
            "pcie_rx_bytes_per_sec": null,
            "pcie_tx_bytes_per_sec": null,
        }))
        .unwrap()
    }

    #[test]
    fn filtering_holes_the_list_without_renumbering_survivors() {
        let mut gpus = vec![gpu(Some(0)), gpu(Some(1)), gpu(Some(2))];
        filter_disabled(&mut gpus, &[1]);
        let indices: Vec<_> = gpus.iter().map(|gpu| gpu.index).collect();
        // Index 2 keeps its number — series and engine stamps speak index.
        assert_eq!(indices, vec![Some(0), Some(2)]);
    }

    #[test]
    fn gpus_without_an_index_survive_any_selection() {
        let mut gpus = vec![gpu(None)];
        filter_disabled(&mut gpus, &[0]);
        assert_eq!(gpus.len(), 1);
    }

    #[tokio::test]
    async fn selection_round_trips_sorted_and_deduped() {
        let dir = std::env::temp_dir().join(format!("gpu-monitor-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("gpu-monitor.json");
        save_disabled(&path, &[3, 1, 3]).await.unwrap();
        assert_eq!(load_disabled(&path).await, vec![1, 3]);
        // An absent file is "everything on", not an error.
        assert_eq!(
            load_disabled(&dir.join("nope.json")).await,
            Vec::<u32>::new()
        );
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn a_missing_binary_reports_absent_not_broken() {
        let status = probe_tool("definitely-not-a-real-tool-spark").await;
        assert!(!status.found);
        assert!(status.version.is_none());
    }
}
