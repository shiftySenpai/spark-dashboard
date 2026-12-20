//! AMD GPU metrics through AMD's own `amd-smi` CLI.
//!
//! The baseline collector (`gpu.rs`) reads the amdgpu sysfs tree, which the
//! kernel driver always exposes. This module is the documented richer path:
//! `amd-smi` ships with ROCm (>= 6.1, package `amd-smi`) and carries the
//! numbers AMD's own tooling reports. An AMD host without it still gets the
//! sysfs baseline — this only upgrades what is already a working tile.
//!
//! Two JSON layouts exist in the wild and both are accepted (the layouts
//! rocm-tests' own `amd_smi.py` tracks): releases up to ROCm 6.x print a bare
//! array per GPU, ROCm 7.1 / amd-smi 26+ wrap it in `{"gpu_data": [...]}`.
//! Values arrive either bare or as `{"value": N, "unit": "…"}`, and newer
//! builds renamed the VRAM group (`vram.vram_total` → `mem_usage.total_vram`).

use serde_json::Value;

use crate::metrics::GpuMetrics;

/// One `amd-smi metric --json` poll, one entry per AMD GPU.
/// Empty on any failure: a missing or broken CLI degrades to the sysfs
/// baseline rather than hiding the card.
pub async fn fetch_metric_entries() -> Vec<Value> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("amd-smi")
            .args(["metric", "--json"])
            .output(),
    )
    .await;
    match output {
        Ok(Ok(output)) if output.status.success() => {
            match serde_json::from_slice::<Value>(&output.stdout) {
                Ok(parsed) => {
                    let mut entries = unwrap_entries(&parsed);
                    // Position pairing needs one order; amd-smi's own index
                    // is the closest thing to the DRM card order.
                    entries.sort_by_key(|entry| {
                        entry.get("gpu").and_then(Value::as_u64).unwrap_or(u64::MAX)
                    });
                    entries
                }
                Err(e) => {
                    tracing::debug!("amd-smi metric --json was not valid JSON: {e}");
                    Vec::new()
                }
            }
        }
        Ok(Ok(output)) => {
            tracing::debug!(
                "amd-smi metric failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
            Vec::new()
        }
        Ok(Err(e)) => {
            // NotFound every second is the host saying "no ROCm here" — say
            // it once, then let the sysfs baseline work quietly.
            use std::sync::Once;
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    "amd-smi unavailable ({e}); AMD cards report the amdgpu sysfs baseline"
                )
            });
            Vec::new()
        }
        Err(_) => {
            tracing::debug!("amd-smi metric timed out this tick");
            Vec::new()
        }
    }
}

/// Both layouts: the `gpu_data` wrapper of ROCm 7.1+ and the bare array of
/// older releases.
fn unwrap_entries(parsed: &Value) -> Vec<Value> {
    if let Some(entries) = parsed.get("gpu_data").and_then(Value::as_array) {
        return entries.clone();
    }
    parsed.as_array().cloned().unwrap_or_default()
}

/// Upgrade one sysfs-collected AMD card with what amd-smi read. amd-smi wins
/// wherever it reported a number; sysfs fills every gap, and the fields
/// amd-smi's metrics table has no peer for (PCIe, fan percentage) stay as
/// sysfs left them.
///
/// `shortcut:` entries pair with cards by position in AMD order, not PCI
/// address — amd-smi's `gpu` index has no documented tie to a DRM card
/// number. Identical layouts (one dGPU, or IGPs the dashboard hides) cannot
/// mismatch; a host with several AMD cards where the driver and the CLI
/// disagree on order would need the breadcrumb PCI match.
pub fn apply(entry: Option<&Value>, gpu: &mut GpuMetrics) {
    let Some(entry) = entry else { return };
    if let Some(busy) = number(dig(entry, &["activity", "gfx_activity"]))
        .or_else(|| number(dig(entry, &["usage", "gfx_activity"])))
        .filter(|v| (0.0..=100.0).contains(v))
    {
        gpu.utilization_percent = Some(busy as u32);
    }
    // amd-smi reports VRAM in MB; the wire carries bytes like every other
    // size, and the binary MB is what the frontend's formatter assumes.
    for (paths, slot) in [
        (
            &[
                &["vram", "vram_total"][..],
                &["mem_usage", "total_vram"][..],
            ] as &[&[&str]],
            &mut gpu.memory_total_bytes,
        ),
        (
            &[&["vram", "vram_used"][..], &["mem_usage", "used_vram"][..]] as &[&[&str]],
            &mut gpu.memory_used_bytes,
        ),
    ] {
        for path in paths {
            if let Some(mb) = number(dig(entry, path)) {
                *slot = Some((mb * 1_048_576.0) as u64);
                break;
            }
        }
    }
    for path in [
        &["temperature", "edge_temperature"][..],
        &["temperature", "edge"][..],
        &["temperature", "hotspot_temperature"][..],
        &["temperature", "hotspot"][..],
    ] {
        if let Some(t) = number(dig(entry, path)).filter(|v| *v > 0.0) {
            gpu.temperature_celsius = Some(t as u32);
            break;
        }
    }
    for path in [
        &["power", "average_power"][..],
        &["power", "current_socket_power"][..],
    ] {
        // amd-smi's power group is milliwatts.
        if let Some(mw) = number(dig(entry, path)).filter(|v| *v > 0.0) {
            gpu.power_watts = Some(mw / 1_000.0);
            break;
        }
    }
    if let Some(mhz) = number(dig(entry, &["clock", "current_sclk"])) {
        gpu.clock_graphics_mhz = Some(mhz as u32);
        gpu.clock_sm_mhz = Some(mhz as u32);
    }
    if let Some(mhz) = number(dig(entry, &["clock", "current_mclk"])) {
        gpu.clock_memory_mhz = Some(mhz as u32);
    }
}

/// Walk a JSON path, tolerating the `{"value": N, "unit": U}` wrapper at any
/// node.
fn dig<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut node = root;
    for part in path {
        node = node.get(*part)?;
        if let Some(inner) = node.get("value") {
            node = inner;
        }
    }
    Some(node)
}

/// A JSON number, bare or wrapped. `"N/A"` and non-numbers are absent values.
fn number(node: Option<&Value>) -> Option<f64> {
    match node? {
        Value::Number(n) => n.as_f64(),
        Value::Object(map) => map.get("value").and_then(Value::as_f64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline() -> GpuMetrics {
        GpuMetrics {
            index: Some(0),
            name: Some("AMD Radeon RX 7900 XTX".into()),
            vendor: Some("amd".into()),
            utilization_percent: None,
            memory_total_bytes: None,
            memory_used_bytes: None,
            temperature_celsius: None,
            power_watts: None,
            power_limit_watts: None,
            clock_graphics_mhz: None,
            clock_sm_mhz: None,
            clock_memory_mhz: None,
            fan_speed_percent: None,
            pcie_rx_bytes_per_sec: None,
            pcie_tx_bytes_per_sec: None,
        }
    }

    #[test]
    fn both_layouts_unwrap_to_entries() {
        let wrapped: Value =
            serde_json::from_str(r#"{"gpu_data": [{"gpu": 0}, {"gpu": 1}]}"#).unwrap();
        assert_eq!(unwrap_entries(&wrapped).len(), 2);
        let bare: Value = serde_json::from_str(r#"[{"gpu": 0}]"#).unwrap();
        assert_eq!(unwrap_entries(&bare).len(), 1);
    }

    /// The modern layout: `gpu_data`, value/unit wrappers, renamed VRAM group.
    #[test]
    fn applies_the_rocm_7_layout() {
        let parsed: Value = serde_json::from_str(
            r#"{"gpu_data": [{"gpu": 0,
                  "activity": {"gfx_activity": {"value": 42.5, "unit": "percent"}},
                  "mem_usage": {"total_vram": {"value": 16384, "unit": "MB"},
                                 "used_vram": {"value": 2048, "unit": "MB"}},
                  "temperature": {"hotspot_temperature": {"value": 61, "unit": "celsius"}},
                  "power": {"average_power": {"value": 123400, "unit": "mW"}},
                  "clock": {"current_sclk": {"value": 2100, "unit": "MHZ"},
                             "current_mclk": {"value": 2500, "unit": "MHZ"}}}]}"#,
        )
        .unwrap();
        let entries = unwrap_entries(&parsed);
        let mut gpu = baseline();
        apply(entries.first(), &mut gpu);
        assert_eq!(gpu.utilization_percent, Some(42));
        assert_eq!(gpu.memory_total_bytes, Some(16384 * 1_048_576));
        assert_eq!(gpu.memory_used_bytes, Some(2048 * 1_048_576));
        assert_eq!(gpu.temperature_celsius, Some(61));
        assert_eq!(gpu.power_watts, Some(123.4));
        assert_eq!(gpu.clock_graphics_mhz, Some(2100));
        assert_eq!(gpu.clock_sm_mhz, Some(2100));
        assert_eq!(gpu.clock_memory_mhz, Some(2500));
    }

    /// The older layout: bare array, plain numbers, `vram.*` names. Values
    /// amd-smi does not report (fan percent, PCIe) must stay whatever they
    /// were — absent from the CLI means no change, not zero.
    #[test]
    fn applies_the_legacy_layout_without_clobbering_gaps() {
        let parsed: Value = serde_json::from_str(
            r#"[{"gpu": 0, "usage": {"gfx_activity": 10},
                 "vram": {"vram_total": 8192, "vram_used": 4096},
                 "temperature": {"edge": 55, "fan_speed_rpm": "N/A"},
                 "power": {"average_power": 88000}}]"#,
        )
        .unwrap();
        let mut gpu = baseline();
        gpu.fan_speed_percent = Some(20);
        apply(unwrap_entries(&parsed).first(), &mut gpu);
        assert_eq!(gpu.utilization_percent, Some(10));
        assert_eq!(gpu.memory_total_bytes, Some(8192 * 1_048_576));
        assert_eq!(gpu.temperature_celsius, Some(55));
        assert_eq!(gpu.power_watts, Some(88.0));
        assert_eq!(gpu.clock_graphics_mhz, None);
        assert_eq!(
            gpu.fan_speed_percent,
            Some(20),
            "absent from the CLI keeps sysfs' value"
        );
    }

    #[test]
    fn no_entry_changes_nothing() {
        let mut gpu = baseline();
        gpu.utilization_percent = Some(7);
        apply(None, &mut gpu);
        assert_eq!(gpu.utilization_percent, Some(7));
    }
}
