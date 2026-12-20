#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod amd_smi;
pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod gpu_sim;
pub mod memory;
pub mod network;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod xpu_smi;

use crate::engines::EngineSnapshot;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

/// A complete snapshot of all hardware metrics at a point in time.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct MetricsSnapshot {
    pub timestamp_ms: u64,
    /// Backwards-compatible primary GPU metric. Mirrors the first entry in
    /// `gpus`, or an empty metric when no GPU is available.
    pub gpu: GpuMetrics,
    /// Metrics for every monitored GPU. Empty when NVML is unavailable or the
    /// requested `--gpu-index` filter is out of range.
    pub gpus: Vec<GpuMetrics>,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub disk: DiskMetrics,
    pub network: NetworkMetrics,
    pub engines: Vec<EngineSnapshot>,
    pub gpu_events: Vec<gpu::GpuEvent>,
}

/// Runs the metrics collection loop, broadcasting JSON snapshots to all subscribers.
///
/// This function is intended to be spawned as a background tokio task. It maintains
/// persistent sysinfo instances for accurate delta-based metrics (CPU, network) and a
/// `DiskIoSampler` that reads `/proc/diskstats` itself for disk I/O rates.
#[cfg(target_os = "linux")]
pub async fn metrics_collector(
    tx: broadcast::Sender<String>,
    poll_interval_ms: u64,
    gpu_index: Option<u32>,
    simulate_gpus: u32,
    engine_state: std::sync::Arc<tokio::sync::RwLock<Vec<EngineSnapshot>>>,
    gpu_disabled: crate::gpus::SharedGpuDisabled,
    gpu_inventory: crate::gpus::SharedGpuInventory,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(poll_interval_ms));

    // Persistent sysinfo instances for delta-based metrics
    let mut sys = sysinfo::System::new();
    let mut networks = sysinfo::Networks::new_with_refreshed_list();
    let mut disks = sysinfo::Disks::new_with_refreshed_list();
    let mut disk_io = disk::DiskIoSampler::new();
    // Throttle reasons NVML asserted on the previous tick, for edge-triggering
    // the repeating events (`gpu::dedup_repeating`).
    let mut active_gpu_events: Vec<(Option<u32>, String, String)> = Vec::new();
    // The Settings dialog's tool readout, re-probed every minute — a tool
    // installed while the dashboard runs shows up within that window.
    let mut gpu_tools: Vec<crate::gpus::GpuToolStatus> = Vec::new();
    let mut tick: u64 = 0;

    // Initialize NVML (gracefully handle absence)
    let nvml = nvml_wrapper::Nvml::init().ok();
    let devices = match nvml.as_ref() {
        Some(n) => {
            let count = n.device_count().unwrap_or(0);
            tracing::info!("NVML initialized: {} GPU(s) available", count);
            let indexes: Vec<u32> = match gpu_index {
                Some(index) if index >= count => {
                    tracing::warn!(
                        "--gpu-index {} is out of range (found {} GPU(s)); GPU metrics disabled",
                        index,
                        count
                    );
                    Vec::new()
                }
                Some(index) => vec![index],
                None => (0..count).collect(),
            };

            indexes
                .into_iter()
                .filter_map(|index| match n.device_by_index(index) {
                    Ok(device) => Some((index, device)),
                    Err(e) => {
                        tracing::warn!(
                            "Failed to open GPU at index {}: {} - skipping device",
                            index,
                            e
                        );
                        None
                    }
                })
                .collect()
        }
        None => {
            tracing::warn!("NVML not available -- GPU metrics will be empty");
            Vec::new()
        }
    };
    let primary_device = devices.first().map(|(_, device)| device);

    // Fictive GPUs slot in after every real device — NVML's and AMD's — so
    // their indices can never collide with real hardware. The AMD count can
    // change between ticks (a driver reload), so the base is recomputed there.
    let nvml_device_count = nvml
        .as_ref()
        .and_then(|n| n.device_count().ok())
        .unwrap_or(0);
    if simulate_gpus > 0 {
        tracing::info!(
            "Simulating {} fictive GPU(s) at index {nvml_device_count} and up (--simulate-gpus)",
            simulate_gpus,
        );
    }

    // Initial CPU refresh (first reading will be 0%, second will be accurate)
    sys.refresh_cpu_usage();

    let mut memory_logged = false;

    loop {
        interval.tick().await;
        tick += 1;
        if tick == 1 || tick.is_multiple_of(60) {
            gpu_tools = crate::gpus::probe_tools().await;
        }

        // Refresh sysinfo state (MUST use same instances for deltas)
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        networks.refresh(true);
        disks.refresh(true);

        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // AMD and Intel cards are not NVML's to report; number them on after
        // NVML's and let the fictive GPUs continue after all of them. The
        // vendor CLIs (amd-smi, xpu-smi) are only forked when sysfs saw a
        // card of theirs — an NVIDIA-only host never pays a subprocess — and
        // each card keeps its sysfs baseline when the tool is missing.
        let mut amd_gpus = gpu::collect_amd_metrics(nvml_device_count);
        let mut intel_gpus = gpu::collect_intel_cards(nvml_device_count + amd_gpus.len() as u32);
        if !amd_gpus.is_empty() {
            let entries = amd_smi::fetch_metric_entries().await;
            for (position, card) in amd_gpus.iter_mut().enumerate() {
                amd_smi::apply(entries.get(position), card);
            }
        }
        if !intel_gpus.is_empty() {
            let cards = xpu_smi::fetch().await;
            for (position, card) in intel_gpus.iter_mut().enumerate() {
                xpu_smi::apply(cards.get(position), card);
            }
        }
        let simulated_base_index =
            nvml_device_count + amd_gpus.len() as u32 + intel_gpus.len() as u32;

        // Read latest engine snapshots (non-blocking read from shared state)
        // and stamp each with the GPU(s) its PIDs are observed on. Computed
        // here rather than in the engine collector because this loop owns the
        // NVML device handles.
        let mut engines = engine_state.read().await.clone();
        let device_pids = gpu::collect_device_pids(&devices);
        for engine in &mut engines {
            engine.gpu_indexes = gpu::gpu_indexes_for_pids(&engine.pids, &device_pids);
        }

        let mut gpu_events = gpu::detect_gpu_events(&devices, timestamp_ms);
        gpu_events.extend(gpu_sim::simulated_gpu_events(
            simulate_gpus,
            simulated_base_index,
            timestamp_ms,
        ));
        gpu_events = gpu::dedup_repeating(gpu_events, &mut active_gpu_events);

        let memory_metrics = memory::collect_memory_metrics(primary_device);
        if !memory_logged {
            tracing::info!(
                kernel_total_bytes = memory_metrics.total_bytes,
                nvml_total_bytes = ?memory_metrics.gpu_memory_total_bytes,
                display_total_bytes = memory_metrics.display_total_bytes,
                is_unified = memory_metrics.is_unified,
                "memory topology detected"
            );
            memory_logged = true;
        }

        let mut gpus = gpu::collect_gpu_metrics(&devices);
        gpus.extend(amd_gpus);
        gpus.extend(intel_gpus);
        gpus.extend(gpu_sim::simulated_gpus(
            simulate_gpus,
            simulated_base_index,
            timestamp_ms,
        ));

        // Publish the full detected set (before the operator's selection
        // hides any of it) for the Settings dialog, then apply that
        // selection: a switched-off card leaves the snapshot, the history
        // feed, and the GPU events — survivors keep their indices.
        let gpu_disabled_now = gpu_disabled.read().await.clone();
        {
            let entries = gpus
                .iter()
                .map(|card| crate::gpus::GpuInventoryEntry {
                    index: card.index.unwrap_or(u32::MAX),
                    name: card.name.clone(),
                    vendor: card.vendor.clone(),
                    enabled: !card
                        .index
                        .is_some_and(|index| gpu_disabled_now.contains(&index)),
                })
                .collect();
            *gpu_inventory.write().await = crate::gpus::GpuInventory {
                gpus: entries,
                tools: gpu_tools.clone(),
            };
        }
        crate::gpus::filter_disabled(&mut gpus, &gpu_disabled_now);
        gpu_events.retain(|event| {
            !event
                .gpu_index
                .is_some_and(|index| gpu_disabled_now.contains(&index))
        });

        let gpu = gpus.first().cloned().unwrap_or_else(gpu::empty_gpu_metrics);

        let snapshot = MetricsSnapshot {
            timestamp_ms,
            gpu,
            gpus,
            cpu: cpu::collect_cpu_metrics(&sys),
            memory: memory_metrics,
            disk: disk::collect_disk_metrics(&disks, &mut disk_io),
            network: network::collect_network_metrics(&networks),
            engines,
            gpu_events,
        };

        match serde_json::to_string(&snapshot) {
            Ok(json) => {
                // Ignore error -- means no receivers connected (normal during startup)
                let _ = tx.send(json);
            }
            Err(e) => {
                tracing::error!("Failed to serialize metrics: {}", e);
            }
        }
    }
}

/// Non-Linux metrics collector stub for development.
#[cfg(not(target_os = "linux"))]
pub async fn metrics_collector(
    tx: broadcast::Sender<String>,
    poll_interval_ms: u64,
    _gpu_index: Option<u32>,
    simulate_gpus: u32,
    engine_state: std::sync::Arc<tokio::sync::RwLock<Vec<EngineSnapshot>>>,
    gpu_disabled: crate::gpus::SharedGpuDisabled,
    gpu_inventory: crate::gpus::SharedGpuInventory,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(poll_interval_ms));

    // Persistent sysinfo instances for delta-based metrics
    let mut sys = sysinfo::System::new();
    let mut networks = sysinfo::Networks::new_with_refreshed_list();
    let mut disks = sysinfo::Disks::new_with_refreshed_list();
    let mut disk_io = disk::DiskIoSampler::new();
    // See the Linux collector: repeating throttle events are edge-triggered.
    let mut active_gpu_events: Vec<(Option<u32>, String, String)> = Vec::new();
    let mut gpu_tools: Vec<crate::gpus::GpuToolStatus> = Vec::new();
    let mut tick: u64 = 0;

    tracing::warn!("Running on non-Linux platform -- GPU metrics will be stubs");

    // Initial CPU refresh
    sys.refresh_cpu_usage();

    loop {
        interval.tick().await;

        sys.refresh_cpu_usage();
        sys.refresh_memory();
        networks.refresh(true);
        disks.refresh(true);

        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // Read latest engine snapshots (non-blocking read from shared state)
        let engines = engine_state.read().await.clone();

        // The non-Linux stub always exposes one fake primary GPU at index 0,
        // so fictive GPUs start at index 1.
        let mut gpu_events = gpu::detect_gpu_events(timestamp_ms);
        gpu_events.extend(gpu_sim::simulated_gpu_events(
            simulate_gpus,
            1,
            timestamp_ms,
        ));
        gpu_events = gpu::dedup_repeating(gpu_events, &mut active_gpu_events);

        let gpu = gpu::collect_gpu_metrics();
        let mut gpus = vec![gpu.clone()];
        gpus.extend(gpu_sim::simulated_gpus(simulate_gpus, 1, timestamp_ms));
        // The same inventory + selection as the Linux loop, so the Settings
        // dialog behaves identically in development. The tool probe costs a
        // spawn per minute and the stubs answer "absent" on macOS.
        if tick == 0 || tick.is_multiple_of(60) {
            gpu_tools = crate::gpus::probe_tools().await;
        }
        tick += 1;
        let gpu_disabled_now = gpu_disabled.read().await.clone();
        {
            let entries = gpus
                .iter()
                .map(|card| crate::gpus::GpuInventoryEntry {
                    index: card.index.unwrap_or(u32::MAX),
                    name: card.name.clone(),
                    vendor: card.vendor.clone(),
                    enabled: !card
                        .index
                        .is_some_and(|index| gpu_disabled_now.contains(&index)),
                })
                .collect();
            *gpu_inventory.write().await = crate::gpus::GpuInventory {
                gpus: entries,
                tools: gpu_tools.clone(),
            };
        }
        crate::gpus::filter_disabled(&mut gpus, &gpu_disabled_now);
        let snapshot = MetricsSnapshot {
            timestamp_ms,
            gpu: gpus.first().cloned().unwrap_or(gpu),
            gpus,
            cpu: cpu::collect_cpu_metrics(&sys),
            memory: memory::collect_memory_metrics(&sys),
            disk: disk::collect_disk_metrics(&disks, &mut disk_io),
            network: network::collect_network_metrics(&networks),
            engines,
            gpu_events,
        };

        match serde_json::to_string(&snapshot) {
            Ok(json) => {
                let _ = tx.send(json);
            }
            Err(e) => {
                tracing::error!("Failed to serialize metrics: {}", e);
            }
        }
    }
}

/// GPU metrics from one card (NVML for NVIDIA, amdgpu sysfs for AMD).
/// Fields are `Option` because some queries may return `NotSupported` depending on the GPU.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct GpuMetrics {
    pub index: Option<u32>,
    pub name: Option<String>,
    /// Who made the card: `"nvidia"`, `"amd"`, `"intel"` — the frontend paints
    /// the name with the vendor's own colour and mark. `None` when the card
    /// reports no identity (simulated GPUs) or an unknown vendor.
    pub vendor: Option<String>,
    pub utilization_percent: Option<u32>,
    pub memory_total_bytes: Option<u64>,
    pub memory_used_bytes: Option<u64>,
    pub temperature_celsius: Option<u32>,
    pub power_watts: Option<f64>,
    pub power_limit_watts: Option<f64>,
    pub clock_graphics_mhz: Option<u32>,
    pub clock_sm_mhz: Option<u32>,
    pub clock_memory_mhz: Option<u32>,
    pub fan_speed_percent: Option<u32>,
    /// PCIe receive/transmit throughput in bytes per second — the same unit as
    /// the disk and network rates, so one formatter serves all of them.
    /// `None` on devices with no PCIe link to report (unified-memory SoCs such
    /// as the DGX Spark GB10), and always `None` for both if either is.
    pub pcie_rx_bytes_per_sec: Option<u64>,
    pub pcie_tx_bytes_per_sec: Option<u64>,
}

/// CPU metrics with aggregate and per-core breakdown.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct CpuMetrics {
    pub name: Option<String>,
    pub aggregate_percent: f32,
    pub per_core: Vec<CoreMetrics>,
}

/// Per-core CPU usage.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct CoreMetrics {
    pub id: usize,
    pub usage_percent: f32,
}

/// Memory metrics. `is_unified` flags unified-memory systems (e.g. DGX Spark GB10,
/// GH200) where CPU and GPU share one pool; on discrete-GPU systems GPU VRAM is
/// reported separately via `gpu_memory_total_bytes` / `gpu_memory_used_bytes`.
///
/// `display_total_bytes` is the value the UI should show as the headline pool
/// size: on unified systems the kernel reserves a few GiB for firmware/GPU
/// carve-outs, so `total_bytes` (from `/proc/meminfo`) under-reports the
/// marketed capacity. NVML reports the full hardware-addressable unified pool,
/// so we prefer it when available. Used/available stay sourced from the kernel
/// view to keep utilisation percentages honest.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub display_total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub cached_bytes: u64,
    pub gpu_estimated_bytes: Option<u64>,
    pub gpu_memory_total_bytes: Option<u64>,
    pub gpu_memory_used_bytes: Option<u64>,
    pub is_unified: bool,
}

/// Disk I/O throughput rates.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct DiskMetrics {
    pub name: Option<String>,
    pub read_bytes_per_sec: u64,
    pub write_bytes_per_sec: u64,
}

/// Network I/O throughput rates.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct NetworkMetrics {
    pub name: Option<String>,
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
}
