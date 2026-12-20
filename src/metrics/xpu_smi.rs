//! Intel GPU metrics through Intel's own `xpu-smi` CLI (XPU Manager).
//!
//! Intel's driver exposes almost nothing through sysfs, so — unlike AMD,
//! where sysfs is a complete baseline — an Intel card is a name and a colour
//! on the dashboard until XPU Manager is installed (package `xpumanager`,
//! <https://intel.github.io/xpumanager/>). The Intel tile then carries what
//! `xpu-smi stats -j` reports; without the tool the card still appears, it
//! simply has no numbers to chart.
//!
//! Best effort by design: XPU Manager 2.0 documents its statistics by table,
//! not by JSON key, so the keys below are the paths its examples and the
//! 1.x→2.0 rename trail point at, matched by candidate list. The first
//! successful poll logs the device object's actual keys at `info` so a host
//! that reports different names tells you what to add — an unmapped key costs
//! an absent metric, never a wrong one.

use serde_json::Value;

use crate::metrics::GpuMetrics;

/// One Intel GPU as XPU Manager sees it: identity from `discovery -j`,
/// statistics from `stats -j`, joined by `device_id`.
pub struct IntelSmi {
    pub name: Option<String>,
    stats: Option<Value>,
}

/// One `xpu-smi stats -j` + `xpu-smi discovery -j` round. Empty when the tool
/// is absent or failing; each call has its own timeout so a wedged daemon
/// costs one tick, not the poll loop.
pub async fn fetch() -> Vec<IntelSmi> {
    let stats = match run(&["stats", "-j"]).await {
        Some(parsed) => unwrap_devices(&parsed),
        None => return Vec::new(),
    };
    let discovery = run(&["discovery", "-j"])
        .await
        .map(|parsed| unwrap_devices(&parsed))
        .unwrap_or_default();
    fn by_id(entries: &[Value]) -> std::collections::HashMap<u64, &Value> {
        entries
            .iter()
            .filter_map(|e| e.get("device_id").and_then(Value::as_u64).map(|id| (id, e)))
            .collect()
    }
    let discovered = by_id(&discovery);
    // Prefer the stats device order (the tool's own), fall back to discovery
    // for a card whose stats were withheld.
    let ids: Vec<u64> = stats
        .iter()
        .filter_map(|e| e.get("device_id").and_then(Value::as_u64))
        .collect();
    let ids = if ids.is_empty() {
        discovered.keys().copied().collect()
    } else {
        ids
    };
    use std::sync::Once;
    static KEY_LOG: Once = Once::new();
    KEY_LOG.call_once(|| {
        if let Some(first) = stats.first() {
            let mut keys: Vec<String> = first
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            keys.sort();
            tracing::info!("xpu-smi stats device keys: {}", keys.join(", "));
        }
    });
    ids.into_iter()
        .map(|id| IntelSmi {
            name: discovered
                .get(&id)
                .and_then(|e| e.get("device_name"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            stats: by_id(&stats).get(&id).map(|v| (*v).clone()),
        })
        .collect()
}

/// `{"device_list": [...]}`, a single device object, or the 1.x
/// `{"device_stats": [...]}` shape (one device, no per-device wrapper).
fn unwrap_devices(parsed: &Value) -> Vec<Value> {
    if let Some(list) = parsed.get("device_list").and_then(Value::as_array) {
        return list.clone();
    }
    if parsed.is_object() {
        return vec![parsed.clone()];
    }
    parsed.as_array().cloned().unwrap_or_default()
}

/// Fill what XPU Manager reports into the sysfs-seeded Intel card. Positions
/// pair cards with entries the same way `amd_smi::apply` does — see its
/// `shortcut:` note.
pub fn apply(smi: Option<&IntelSmi>, gpu: &mut GpuMetrics) {
    let Some(smi) = smi else { return };
    let Some(stats) = smi.stats.as_ref() else {
        return;
    };
    let pick = |paths: &[&[&str]]| paths.iter().find_map(|path| number(dig(stats, path)));
    if let Some(name) = &smi.name {
        gpu.name = Some(name.clone());
    }
    if let Some(busy) = pick(&[
        &["utilization", "gpu"],
        &["utilization", "gpu_utilization"],
        &["utilization", "avg_engine_utilization_pct"],
    ])
    .filter(|v| (0.0..=100.0).contains(v))
    {
        gpu.utilization_percent = Some(busy as u32);
    }
    if let Some(w) = pick(&[&["power", "draw"], &["power", "draw", "gpu"]]).filter(|v| *v > 0.0) {
        gpu.power_watts = Some(w);
    }
    if let Some(mhz) =
        pick(&[&["frequency", "gpu"], &["frequency", "gpu_frequency_mhz"]]).filter(|v| *v > 0.0)
    {
        gpu.clock_graphics_mhz = Some(mhz as u32);
        gpu.clock_sm_mhz = Some(mhz as u32);
    }
    if let Some(c) =
        pick(&[&["temperature", "gpu"], &["temperature", "gpu_core"]]).filter(|v| *v > 0.0)
    {
        gpu.temperature_celsius = Some(c as u32);
    }
    // The stats table reports memory used in MiB.
    if let Some(mib) = pick(&[
        &["memory", "used_mib"],
        &["memory", "gpu_memory_used_mib"],
        &["memory", "used"],
    ])
    .filter(|v| *v >= 0.0)
    {
        gpu.memory_used_bytes = Some((mib * 1_048_576.0) as u64);
    }
}

async fn run(args: &[&str]) -> Option<Value> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("xpu-smi").args(args).output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(parsed) => Some(parsed),
        Err(e) => {
            tracing::debug!("xpu-smi {} -j was not valid JSON: {e}", args[0]);
            None
        }
    }
}

fn dig<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut node = root;
    for part in path {
        node = node.get(*part)?;
    }
    Some(node)
}

/// A number, bare or unwrapping the two wrappers XPU Manager uses: the
/// `{"value": N}` shape and the sampled `{avg, min, max, current}` shape —
/// `current` first, as the dashboard charts now.
fn number(node: Option<&Value>) -> Option<f64> {
    let node = node?;
    if let Some(n) = node.as_f64() {
        return Some(n);
    }
    let map = node.as_object()?;
    for key in ["current", "value", "avg"] {
        if let Some(n) = map.get(key).and_then(Value::as_f64) {
            return Some(n);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline() -> GpuMetrics {
        GpuMetrics {
            index: Some(0),
            name: Some("Intel GPU (PCI 0x56a0)".into()),
            vendor: Some("intel".into()),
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
    fn device_list_and_single_object_both_unwrap() {
        let list: Value =
            serde_json::from_str(r#"{"device_list": [{"device_id": 0}, {"device_id": 4}]}"#)
                .unwrap();
        assert_eq!(unwrap_devices(&list).len(), 2);
        let single: Value = serde_json::from_str(r#"{"device_stats": []}"#).unwrap();
        assert_eq!(unwrap_devices(&single).len(), 1);
    }

    /// XPU Manager's sampled stats arrive as {avg,min,max,current}; the
    /// dashboard wants `current`, and the discovery name replaces the
    /// sysfs PCI fallback.
    #[test]
    fn applies_sampled_stats_and_the_discovery_name() {
        let parsed: Value = serde_json::from_str(
            r#"{"device_list": [{"device_id": 0,
                  "device_name": "Intel(R) Arc(TM) A770 Graphics",
                  "utilization": {"gpu": {"avg": 12.0, "current": 30.0}},
                  "power": {"draw": {"current": 41.0}},
                  "frequency": {"gpu": {"current": 2400}},
                  "temperature": {"gpu": {"current": 57}},
                  "memory": {"used_mib": {"current": 3072}}}]}"#,
        )
        .unwrap();
        let entries = unwrap_devices(&parsed);
        let mut gpu = baseline();
        apply(
            Some(&IntelSmi {
                name: entries[0]
                    .get("device_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                stats: Some(entries[0].clone()),
            }),
            &mut gpu,
        );
        assert_eq!(gpu.name.as_deref(), Some("Intel(R) Arc(TM) A770 Graphics"));
        assert_eq!(gpu.utilization_percent, Some(30));
        assert_eq!(gpu.power_watts, Some(41.0));
        assert_eq!(gpu.clock_graphics_mhz, Some(2400));
        assert_eq!(gpu.temperature_celsius, Some(57));
        assert_eq!(gpu.memory_used_bytes, Some(3072 * 1_048_576));
    }

    #[test]
    fn unknown_keys_leave_metrics_absent() {
        let parsed: Value =
            serde_json::from_str(r#"{"device_list": [{"device_id": 0, "whatever": 1}]}"#).unwrap();
        let mut gpu = baseline();
        apply(
            Some(&IntelSmi {
                name: None,
                stats: unwrap_devices(&parsed).first().cloned(),
            }),
            &mut gpu,
        );
        assert_eq!(gpu.utilization_percent, None);
        assert_eq!(gpu.name.as_deref(), Some("Intel GPU (PCI 0x56a0)"));
    }
}
