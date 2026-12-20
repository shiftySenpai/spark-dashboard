use crate::metrics::GpuMetrics;

#[cfg(target_os = "linux")]
use nvml_wrapper::error::NvmlError;
#[cfg(target_os = "linux")]
use tracing::warn;

/// A GPU event detected from NVML throttle reasons.
#[derive(Clone, serde::Serialize, serde::Deserialize, Debug)]
pub struct GpuEvent {
    pub timestamp_ms: u64,
    pub gpu_index: Option<u32>,
    pub event_type: String,
    pub detail: String,
}

/// What identifies one recurring condition: the card, the kind, and the sentence.
/// `detail` is part of the identity because two different throttle reasons share
/// `event_type: "throttle"` and an operator needs both of them.
pub type ActiveEvent = (Option<u32>, String, String);

fn identity(event: &GpuEvent) -> ActiveEvent {
    (
        event.gpu_index,
        event.event_type.clone(),
        event.detail.clone(),
    )
}

/// Edge-trigger the repeating GPU events.
///
/// NVML reports *currently asserted* throttle reasons, so a card that hits its
/// power cap and sits there produces one identical event every second. On the
/// reference host that re-assertion is roughly a tenth of everything sent to
/// Splunk, and it would be a tenth of `events.jsonl` and of the Splunk index too.
/// Deduping **here**, in the producer, is the one place that fixes all three
/// consumers at once — the UI's event list, the HEC stream, and the local file —
/// which is why it is not done in either sink.
///
/// `active` is replaced with what this tick asserted rather than accumulating,
/// so a condition that ends and starts again is a new event: the set can forget.
/// The cost of that honesty is that the file and the index no longer show how
/// long a throttle lasted — the temperature and power panels still do.
pub fn dedup_repeating(events: Vec<GpuEvent>, active: &mut Vec<ActiveEvent>) -> Vec<GpuEvent> {
    let fresh: Vec<GpuEvent> = events
        .iter()
        .filter(|event| !active.contains(&identity(event)))
        .cloned()
        .collect();
    *active = events.iter().map(identity).collect();
    fresh
}

/// Converts an NVML result into an Option, treating `NotSupported` as `None`
/// and logging a warning for other errors.
#[cfg(target_os = "linux")]
pub fn nvml_optional<T>(result: Result<T, NvmlError>) -> Option<T> {
    match result {
        Ok(val) => Some(val),
        Err(NvmlError::NotSupported) | Err(NvmlError::InvalidArg) => None,
        Err(e) => {
            warn!("NVML error: {}", e);
            None
        }
    }
}

/// Resolve the GPU power limit (in milliwatts) by trying NVML sources in order
/// of preference, returning the first supported, non-zero value.
///
/// On unified-memory SoCs like the DGX Spark GB10, `power_management_limit()`
/// returns `NotSupported` (nvidia-smi shows `Pwr:Usage/Cap` as `"4W / N/A"`), so
/// we fall through to the enforced/default/constraint limits. Some discrete GPUs
/// or future firmware expose a cap through one of these even when the primary
/// query is unsupported. Returns `None` when no source reports a usable limit.
#[cfg(target_os = "linux")]
fn resolve_power_limit_mw(device: &nvml_wrapper::Device) -> Option<u32> {
    nvml_optional(device.power_management_limit())
        .or_else(|| nvml_optional(device.enforced_power_limit()))
        .or_else(|| nvml_optional(device.power_management_limit_default()))
        .or_else(|| nvml_optional(device.power_management_limit_constraints()).map(|c| c.max_limit))
        .filter(|&mw| mw > 0)
}

/// NVML's PCIe throughput counters, from KB/s to bytes per second.
///
/// The two directions are one reading: if either is unsupported the pair is
/// absent, so the panel says the link is not there rather than charting one
/// live line beside a silent zero. Zero is a genuine reading (an idle link) and
/// is kept.
///
/// NVML does not say whether its "KB" is 1000 or 1024 bytes; 1024 is used
/// because the frontend's rate formatter is 1024-based, so a link NVML calls
/// 1 KB/s displays as 1.0 KB/s. If NVML means decimal kilobytes the reading is
/// 2.4% low, well inside what a 20 ms sample of a bursty bus resolves anyway.
///
/// Platform-neutral so the unit conversion is tested everywhere, though only
/// the Linux collector calls it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pcie_bytes_per_sec(
    rx_kb_per_sec: Option<u32>,
    tx_kb_per_sec: Option<u32>,
) -> (Option<u64>, Option<u64>) {
    match (rx_kb_per_sec, tx_kb_per_sec) {
        (Some(rx), Some(tx)) => (Some(u64::from(rx) * 1024), Some(u64::from(tx) * 1024)),
        _ => (None, None),
    }
}

/// Empty GPU metric used when NVML or a selected GPU is unavailable.
#[cfg(target_os = "linux")]
pub fn empty_gpu_metrics() -> GpuMetrics {
    GpuMetrics {
        index: None,
        name: None,
        vendor: None,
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

/// Per-device compute-process PID lists from NVML — the source of truth for
/// engine→GPU association. Devices whose process list is unsupported or
/// unavailable (e.g. unified-memory systems) contribute an empty list.
#[cfg(target_os = "linux")]
pub fn collect_device_pids(devices: &[(u32, nvml_wrapper::Device)]) -> Vec<(u32, Vec<u32>)> {
    devices
        .iter()
        .map(|(index, device)| {
            let pids = nvml_optional(device.running_compute_processes())
                .map(|procs| procs.iter().map(|p| p.pid).collect())
                .unwrap_or_default();
            (*index, pids)
        })
        .collect()
}

/// Map an engine's process IDs to the GPU indexes those processes are
/// observed running on.
///
/// `device_pids` holds, per monitored device, the PIDs from NVML's
/// compute-process list. A PID appearing on several devices (tensor
/// parallel) yields every matching index, sorted and deduplicated. No match
/// — NVML unavailable, empty process lists, engine not yet on a GPU —
/// yields an empty vec so the UI shows nothing rather than a wrong guess.
pub fn gpu_indexes_for_pids(pids: &[u32], device_pids: &[(u32, Vec<u32>)]) -> Vec<u32> {
    let mut indexes: Vec<u32> = device_pids
        .iter()
        .filter(|(_, dev_pids)| dev_pids.iter().any(|p| pids.contains(p)))
        .map(|(index, _)| *index)
        .collect();
    indexes.sort_unstable();
    indexes.dedup();
    indexes
}

/// Collect GPU metrics from all opened NVML devices.
#[cfg(target_os = "linux")]
pub fn collect_gpu_metrics(devices: &[(u32, nvml_wrapper::Device)]) -> Vec<GpuMetrics> {
    devices
        .iter()
        .map(|(index, device)| collect_gpu_metrics_for_device(*index, device))
        .collect()
}

#[cfg(target_os = "linux")]
fn collect_gpu_metrics_for_device(index: u32, device: &nvml_wrapper::Device) -> GpuMetrics {
    let name = nvml_optional(device.name());

    let utilization_percent = nvml_optional(device.utilization_rates()).map(|u| u.gpu);
    let (memory_total_bytes, memory_used_bytes) = nvml_optional(device.memory_info())
        .map(|info| (Some(info.total), Some(info.used)))
        .unwrap_or((None, None));

    let temperature_celsius = nvml_optional(
        device.temperature(nvml_wrapper::enum_wrappers::device::TemperatureSensor::Gpu),
    );

    // NVML returns milliwatts, convert to watts as f64
    let power_watts = nvml_optional(device.power_usage()).map(|mw| mw as f64 / 1000.0);
    let power_limit_watts = resolve_power_limit_mw(device).map(|mw| mw as f64 / 1000.0);

    // Each clock query wrapped individually -- memory clock may be N/A on some GPUs
    let clock_graphics_mhz =
        nvml_optional(device.clock_info(nvml_wrapper::enum_wrappers::device::Clock::Graphics));
    let clock_sm_mhz =
        nvml_optional(device.clock_info(nvml_wrapper::enum_wrappers::device::Clock::SM));
    let clock_memory_mhz =
        nvml_optional(device.clock_info(nvml_wrapper::enum_wrappers::device::Clock::Memory));

    // Fan speed may be N/A on some GPUs (e.g. chassis-managed fans)
    let fan_speed_percent = nvml_optional(device.fan_speed(0));

    // Each PCIe query samples a byte counter over 20 ms, so the pair costs
    // ~40 ms per device per poll. Read once, back to back, so both directions
    // describe the same moment.
    let (pcie_rx_bytes_per_sec, pcie_tx_bytes_per_sec) = {
        use nvml_wrapper::enum_wrappers::device::PcieUtilCounter;
        pcie_bytes_per_sec(
            nvml_optional(device.pcie_throughput(PcieUtilCounter::Receive)),
            nvml_optional(device.pcie_throughput(PcieUtilCounter::Send)),
        )
    };

    GpuMetrics {
        index: Some(index),
        name,
        vendor: Some("nvidia".to_string()),
        utilization_percent,
        memory_total_bytes,
        memory_used_bytes,
        temperature_celsius,
        power_watts,
        power_limit_watts,
        clock_graphics_mhz,
        clock_sm_mhz,
        clock_memory_mhz,
        fan_speed_percent,
        pcie_rx_bytes_per_sec,
        pcie_tx_bytes_per_sec,
    }
}

// ---------------------------------------------------------------------------
// AMD and Intel GPUs: DRM sysfs, then the vendor's own CLI
// ---------------------------------------------------------------------------
//
// NVML speaks to NVIDIA cards only, so an AMD or Intel host would otherwise
// show no GPU at all. amdgpu exposes its story under `/sys/class/drm`: every
// value below is a small file read, no new dependency, and no card is
// claimed unless its PCI vendor ID says AMD or Intel. The richer vendor
// paths — `amd_smi` and `xpu_smi` — then upgrade what sysfs started; both
// tools are documented as requirements in the README, and both are optional.

/// AMD's PCI vendor ID, as `card*/device/vendor` spells it — one of the two
/// IDs that claim a DRM card for a vendor this dashboard colours.
const PCI_VENDOR_AMD: u16 = 0x1002;
/// Intel's PCI vendor ID.
const PCI_VENDOR_INTEL: u16 = 0x8086;

/// The AMD cards on this host, numbered on after every NVML device.
#[cfg(target_os = "linux")]
pub fn collect_amd_metrics(base_index: u32) -> Vec<GpuMetrics> {
    collect_amd_metrics_from(std::path::Path::new("/sys/class/drm"), base_index)
}

/// The Intel cards on this host — the driver exposes almost no numbers,
/// so these are name-and-vendor until `xpu_smi` fills them (XPU Manager is
/// optional; see the README).
#[cfg(target_os = "linux")]
pub fn collect_intel_cards(base_index: u32) -> Vec<GpuMetrics> {
    collect_intel_cards_from(std::path::Path::new("/sys/class/drm"), base_index)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn collect_amd_metrics_from(drm_root: &std::path::Path, base_index: u32) -> Vec<GpuMetrics> {
    vendor_cards(sysfs_gpus_from(drm_root, base_index), "amd", base_index)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn collect_intel_cards_from(drm_root: &std::path::Path, base_index: u32) -> Vec<GpuMetrics> {
    vendor_cards(sysfs_gpus_from(drm_root, base_index), "intel", base_index)
}

/// Keep one vendor's cards and renumber them densely from `base_index`: the
/// two collectors are invoked with bases that assume a dense list (Intel
/// after AMD's count), and interleaved DRM card numbers must not leave a
/// gap the fictive GPUs could collide with.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn vendor_cards(cards: Vec<GpuMetrics>, vendor: &str, base_index: u32) -> Vec<GpuMetrics> {
    cards
        .into_iter()
        .filter(|gpu| gpu.vendor.as_deref() == Some(vendor))
        .enumerate()
        .map(|(position, mut gpu)| {
            gpu.index = Some(base_index + position as u32);
            gpu
        })
        .collect()
}

/// Every DRM card under `drm_root` (`/sys/class/drm` for real) whose vendor
/// this dashboard knows (NVIDIA is NVML's and not claimed here), in
/// `card<N>` order, numbered on from `base_index` so indices cannot collide
/// with the devices NVML already claimed.
///
/// Platform-neutral with a path parameter so a unit test can seed a fake DRM
/// tree; the non-Linux build keeps it only for that test, hence the
/// `dead_code` allowance — same precedent as `pcie_bytes_per_sec`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn sysfs_gpus_from(drm_root: &std::path::Path, base_index: u32) -> Vec<GpuMetrics> {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, &'static str)> = entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_str()?.to_string();
            // `card0` is a card; `card1-HDMI-A-1` is a connector of one.
            let number: u32 = name.strip_prefix("card")?.parse().ok()?;
            let vendor = match pci_vendor_id(&drm_root.join(&name).join("device")) {
                Some(PCI_VENDOR_AMD) => Some("amd"),
                Some(PCI_VENDOR_INTEL) => Some("intel"),
                _ => None,
            }?;
            Some((number, vendor))
        })
        .collect();
    cards.sort_unstable();
    cards
        .iter()
        .enumerate()
        .map(|(position, (number, vendor))| {
            card_metrics(
                &drm_root.join(format!("card{number}")),
                base_index + position as u32,
                vendor,
            )
        })
        .collect()
}

/// The PCI vendor ID a card's `device/vendor` names (`"0x1002"`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pci_vendor_id(device_dir: &std::path::Path) -> Option<u16> {
    u16::from_str_radix(
        read_sysfs(device_dir.join("vendor"))?.strip_prefix("0x")?,
        16,
    )
    .ok()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn read_sysfs(path: std::path::PathBuf) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_owned())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn sysfs_u64(dir: &std::path::Path, file: &str) -> Option<u64> {
    read_sysfs(dir.join(file))?.parse().ok()
}

/// A file's value from the card's hwmon directories, searched in sorted
/// order: some cards put the fan controller in a second hwmon device, and
/// only searching all of them finds it on those.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn hwmon_value(device_dir: &std::path::Path, file: &str) -> Option<u64> {
    let mut hwmons: Vec<_> = std::fs::read_dir(device_dir.join("hwmon"))
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    hwmons.sort();
    hwmons.into_iter().find_map(|hwmon| sysfs_u64(&hwmon, file))
}

/// One card's metrics from its sysfs tree, `vendor` naming whose card it is
/// ("amd" or "intel"). amdgpu exposes no peer for NVML's PCIe throughput
/// counters, so those stay absent; Intel's tree carries few of these files,
/// and every missing one is simply an absent metric.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn card_metrics(card_dir: &std::path::Path, index: u32, vendor: &str) -> GpuMetrics {
    let device = card_dir.join("device");
    let label = if vendor == "amd" { "AMD" } else { "Intel" };
    // The UI colours a GPU name by its vendor, so the name carries the
    // vendor even when `product_name` does not (or is absent entirely).
    let name = match read_sysfs(device.join("product_name")) {
        Some(product) if product.to_lowercase().starts_with(&format!("{label} ")) => product,
        Some(product) => format!("{label} {product}"),
        None => format!(
            "{label} GPU (PCI {})",
            read_sysfs(device.join("device")).unwrap_or_else(|| "unknown".into())
        ),
    };
    // amdgpu reports no SM clock distinct from the graphics clock, so the
    // one reading answers both questions honestly.
    let graphics_clock_mhz =
        read_sysfs(device.join("pp_dpm_sclk")).and_then(|t| parse_dpm_active(&t));
    GpuMetrics {
        index: Some(index),
        name: Some(name),
        vendor: Some(vendor.to_string()),
        utilization_percent: sysfs_u64(&device, "gpu_busy_percent").map(|v| v as u32),
        memory_total_bytes: sysfs_u64(&device, "mem_info_vram_total"),
        memory_used_bytes: sysfs_u64(&device, "mem_info_vram_used"),
        // hwmon units: millidegrees, microwatts, 0–255 PWM.
        temperature_celsius: hwmon_value(&device, "temp1_input").map(|milli| milli as u32 / 1_000),
        power_watts: hwmon_value(&device, "power1_average").map(|micro| micro as f64 / 1e6),
        // amdgpu writes a far-fetched cap (>= 1000 W) where the card has
        // none; a limit that high is the absence of one, not a limit.
        power_limit_watts: hwmon_value(&device, "power1_cap")
            .filter(|micro| *micro > 0 && *micro < 1_000_000_000)
            .map(|micro| micro as f64 / 1e6),
        clock_graphics_mhz: graphics_clock_mhz,
        clock_sm_mhz: graphics_clock_mhz,
        clock_memory_mhz: read_sysfs(device.join("pp_dpm_mclk")).and_then(|t| parse_dpm_active(&t)),
        fan_speed_percent: hwmon_value(&device, "pwm1").map(|pwm| (pwm * 100 / 255) as u32),
        pcie_rx_bytes_per_sec: None,
        pcie_tx_bytes_per_sec: None,
    }
}

/// The MHz of the active line of a `pp_dpm_sclk`/`pp_dpm_mclk` table — the
/// entry starred as current (`" 1: 1930Mhz *"`). Kernel versions differ on
/// where they put the star, so any starred line counts, and the MHz is the
/// digit run right before the unit, not the level index at the line's head.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_dpm_active(table: &str) -> Option<u32> {
    let line = table.lines().find(|line| line.contains('*'))?;
    let before_unit = line.to_ascii_lowercase().find("hz").map(|at| &line[..at])?;
    let digits: String = before_unit
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    digits.chars().rev().collect::<String>().parse().ok()
}

/// Detect GPU throttle/thermal events from NVML throttle reasons.
/// Returns empty vec if no device or no active throttle reasons.
#[cfg(target_os = "linux")]
pub fn detect_gpu_events(
    devices: &[(u32, nvml_wrapper::Device)],
    timestamp_ms: u64,
) -> Vec<GpuEvent> {
    let mut events = Vec::new();

    for (index, device) in devices {
        if let Some(reasons) = nvml_optional(device.current_throttle_reasons()) {
            use nvml_wrapper::bitmasks::device::ThrottleReasons;

            if reasons.contains(ThrottleReasons::HW_THERMAL_SLOWDOWN)
                || reasons.contains(ThrottleReasons::SW_THERMAL_SLOWDOWN)
            {
                events.push(GpuEvent {
                    timestamp_ms,
                    gpu_index: Some(*index),
                    event_type: "thermal".into(),
                    detail: "Thermal throttling active".into(),
                });
            }
            if reasons.contains(ThrottleReasons::HW_SLOWDOWN) {
                events.push(GpuEvent {
                    timestamp_ms,
                    gpu_index: Some(*index),
                    event_type: "throttle".into(),
                    detail: "Hardware slowdown engaged".into(),
                });
            }
            if reasons.contains(ThrottleReasons::HW_POWER_BRAKE_SLOWDOWN) {
                events.push(GpuEvent {
                    timestamp_ms,
                    gpu_index: Some(*index),
                    event_type: "power_brake".into(),
                    detail: "Power brake engaged".into(),
                });
            }
            if reasons.contains(ThrottleReasons::SW_POWER_CAP) {
                events.push(GpuEvent {
                    timestamp_ms,
                    gpu_index: Some(*index),
                    event_type: "throttle".into(),
                    detail: "Software power cap limiting clocks".into(),
                });
            }
        }
    }

    events
}

/// Stub GPU event detector for non-Linux platforms (development only).
#[cfg(not(target_os = "linux"))]
pub fn detect_gpu_events(timestamp_ms: u64) -> Vec<GpuEvent> {
    let _ = timestamp_ms;
    Vec::new()
}

/// Stub GPU metrics collector for non-Linux platforms (development only).
#[cfg(not(target_os = "linux"))]
pub fn collect_gpu_metrics() -> GpuMetrics {
    GpuMetrics {
        index: Some(0),
        name: Some("Stub (non-Linux)".to_string()),
        vendor: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    // --- AMD sysfs collection, against a seeded fake DRM tree ---------------

    fn write_fixture(root: &std::path::Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn fixture_root(tag: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "spark-amd-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn amd_cards_are_claimed_by_pci_vendor_and_numbered_on_from_the_base() {
        let root = fixture_root("claim");
        write_fixture(&root, "card0/device/vendor", "0x10DE\n");
        write_fixture(&root, "card1/device/vendor", "0x1002\n");
        write_fixture(&root, "card1-HDMI-A-1/device/vendor", "0x1002\n");
        write_fixture(&root, "card1/device/product_name", "Radeon RX 7900 XTX\n");
        write_fixture(&root, "card1/device/gpu_busy_percent", "37\n");
        write_fixture(&root, "card1/device/mem_info_vram_total", "17179869184\n");
        write_fixture(&root, "card1/device/mem_info_vram_used", "4294967296\n");
        write_fixture(&root, "card1/device/hwmon/hwmon0/temp1_input", "54000\n");
        write_fixture(
            &root,
            "card1/device/hwmon/hwmon0/power1_average",
            "123400000\n",
        );
        write_fixture(&root, "card1/device/hwmon/hwmon0/power1_cap", "280000000\n");
        write_fixture(&root, "card1/device/hwmon/hwmon1/pwm1", "51\n");
        write_fixture(
            &root,
            "card1/device/pp_dpm_sclk",
            " 0: 500Mhz\n 1: 1930Mhz *\n",
        );
        write_fixture(
            &root,
            "card1/device/pp_dpm_mclk",
            " 0: 96Mhz\n 1: 2000Mhz *\n",
        );
        write_fixture(&root, "card2/device/vendor", "0x1002\n");
        write_fixture(&root, "card2/device/device", "0x744C\n");
        write_fixture(&root, "card3/device/vendor", "0x8086\n");
        write_fixture(&root, "card3/device/device", "0x56A0\n");

        let gpus = collect_amd_metrics_from(&root, 2);
        let intel = collect_intel_cards_from(&root, 4);
        std::fs::remove_dir_all(&root).ok();

        assert_eq!(
            gpus.len(),
            2,
            "an NVIDIA card, a connector and an Intel card are not AMD cards"
        );
        let card = &gpus[0];
        assert_eq!(card.index, Some(2));
        assert_eq!(card.vendor.as_deref(), Some("amd"));
        assert_eq!(card.name.as_deref(), Some("AMD Radeon RX 7900 XTX"));
        assert_eq!(card.utilization_percent, Some(37));
        assert_eq!(card.memory_total_bytes, Some(17_179_869_184));
        assert_eq!(card.memory_used_bytes, Some(4_294_967_296));
        assert_eq!(card.temperature_celsius, Some(54));
        assert_eq!(card.power_watts, Some(123.4));
        assert_eq!(card.power_limit_watts, Some(280.0));
        assert_eq!(card.clock_graphics_mhz, Some(1930));
        assert_eq!(card.clock_sm_mhz, Some(1930));
        assert_eq!(card.clock_memory_mhz, Some(2000));
        assert_eq!(card.fan_speed_percent, Some(20));
        assert_eq!(card.pcie_rx_bytes_per_sec, None);

        // A bare card is still an AMD GPU; it just says so with what it has.
        assert_eq!(gpus[1].index, Some(3));
        assert_eq!(gpus[1].name.as_deref(), Some("AMD GPU (PCI 0x744C)"));
        assert_eq!(gpus[1].utilization_percent, None);
        assert_eq!(gpus[1].temperature_celsius, None);

        // The Intel card is claimed too — name, vendor and index, no numbers
        // until xpu-smi fills them.
        assert_eq!(intel.len(), 1);
        assert_eq!(intel[0].index, Some(4));
        assert_eq!(intel[0].vendor.as_deref(), Some("intel"));
        assert_eq!(intel[0].name.as_deref(), Some("Intel GPU (PCI 0x56A0)"));
        assert_eq!(intel[0].utilization_percent, None);
    }

    #[test]
    fn no_drm_tree_no_amd_cards() {
        assert!(
            collect_amd_metrics_from(std::path::Path::new("/nonexistent-drm-root"), 0).is_empty()
        );
    }

    #[test]
    fn dpm_active_reads_the_starred_clock_not_the_level() {
        assert_eq!(parse_dpm_active(" 0: 500Mhz\n 1: 1930Mhz *\n"), Some(1930));
        assert_eq!(parse_dpm_active("*0: 2500MHz\n 1: 96Mhz\n"), Some(2500));
        assert_eq!(parse_dpm_active(" 0: 500Mhz\n"), None);
    }

    #[cfg(target_os = "linux")]
    mod linux_tests {
        use super::*;
        use nvml_wrapper::error::NvmlError;

        #[test]
        fn nvml_optional_returns_some_on_ok() {
            assert_eq!(nvml_optional(Ok::<u32, NvmlError>(42)), Some(42));
        }

        #[test]
        fn nvml_optional_returns_none_on_not_supported() {
            assert_eq!(
                nvml_optional(Err::<u32, NvmlError>(NvmlError::NotSupported)),
                None
            );
        }

        #[test]
        fn collect_gpu_metrics_none_device_returns_all_none() {
            let metrics = empty_gpu_metrics();
            assert!(metrics.index.is_none());
            assert!(metrics.name.is_none());
            assert!(metrics.utilization_percent.is_none());
            assert!(metrics.memory_total_bytes.is_none());
            assert!(metrics.memory_used_bytes.is_none());
            assert!(metrics.temperature_celsius.is_none());
            assert!(metrics.power_watts.is_none());
            assert!(metrics.power_limit_watts.is_none());
            assert!(metrics.clock_graphics_mhz.is_none());
            assert!(metrics.clock_sm_mhz.is_none());
            assert!(metrics.clock_memory_mhz.is_none());
            assert!(metrics.fan_speed_percent.is_none());
            assert!(metrics.pcie_rx_bytes_per_sec.is_none());
            assert!(metrics.pcie_tx_bytes_per_sec.is_none());
        }
    }

    mod pcie_throughput_tests {
        use super::*;

        #[test]
        fn converts_nvml_kilobytes_per_sec_to_bytes_per_sec() {
            assert_eq!(
                pcie_bytes_per_sec(Some(1), Some(2_048)),
                (Some(1_024), Some(2_097_152))
            );
        }

        #[test]
        fn zero_counters_are_a_real_reading_not_absence() {
            // An idle link reads 0 KB/s in both directions; that is data.
            assert_eq!(pcie_bytes_per_sec(Some(0), Some(0)), (Some(0), Some(0)));
        }

        #[test]
        fn unsupported_pair_is_absent() {
            assert_eq!(pcie_bytes_per_sec(None, None), (None, None));
        }

        #[test]
        fn a_half_supported_pair_is_absent_as_a_whole() {
            // One direction alone would draw a panel whose other line is a
            // silent zero; the pair is only meaningful together.
            assert_eq!(pcie_bytes_per_sec(Some(5), None), (None, None));
            assert_eq!(pcie_bytes_per_sec(None, Some(5)), (None, None));
        }

        #[test]
        fn the_largest_counter_does_not_overflow() {
            let (rx, _) = pcie_bytes_per_sec(Some(u32::MAX), Some(0));
            assert_eq!(rx, Some(u64::from(u32::MAX) * 1024));
        }
    }

    #[cfg(not(target_os = "linux"))]
    mod non_linux_tests {
        use super::*;

        #[test]
        fn collect_gpu_metrics_stub_returns_stub_name() {
            let metrics = collect_gpu_metrics();
            assert_eq!(metrics.index, Some(0));
            assert_eq!(metrics.name, Some("Stub (non-Linux)".to_string()));
            assert!(metrics.utilization_percent.is_none());
            assert!(metrics.memory_total_bytes.is_none());
        }

        #[test]
        fn detect_gpu_events_stub_returns_empty() {
            let events = detect_gpu_events(1000);
            assert!(events.is_empty());
        }
    }

    mod gpu_association_tests {
        use super::*;

        #[test]
        fn engine_pinned_to_one_gpu_yields_that_index() {
            let device_pids = vec![(0, vec![999]), (1, vec![4242, 4243])];
            assert_eq!(gpu_indexes_for_pids(&[4242], &device_pids), vec![1]);
        }

        #[test]
        fn pid_on_two_devices_yields_both_indexes() {
            let device_pids = vec![(0, vec![4242]), (1, vec![4242]), (2, vec![999])];
            assert_eq!(gpu_indexes_for_pids(&[4242], &device_pids), vec![0, 1]);
        }

        #[test]
        fn unknown_pids_yield_empty() {
            let device_pids = vec![(0, vec![999]), (1, vec![998])];
            assert!(gpu_indexes_for_pids(&[4242], &device_pids).is_empty());
        }

        #[test]
        fn empty_device_process_lists_yield_empty() {
            let device_pids = vec![(0, vec![]), (1, vec![])];
            assert!(gpu_indexes_for_pids(&[4242], &device_pids).is_empty());
        }

        #[test]
        fn no_engine_pids_yield_empty() {
            let device_pids = vec![(0, vec![999])];
            assert!(gpu_indexes_for_pids(&[], &device_pids).is_empty());
        }

        #[test]
        fn multiple_engine_pids_on_one_device_dedup_to_one_index() {
            let device_pids = vec![(0, vec![10, 11])];
            assert_eq!(gpu_indexes_for_pids(&[10, 11], &device_pids), vec![0]);
        }
    }

    #[cfg(target_os = "linux")]
    mod linux_gpu_event_tests {
        use super::*;

        #[test]
        fn detect_gpu_events_no_device_returns_empty() {
            let events = detect_gpu_events(&[], 1000);
            assert!(events.is_empty());
        }
    }
}

#[cfg(test)]
mod repeating_event_tests {
    use super::*;

    fn event(detail: &str) -> GpuEvent {
        GpuEvent {
            timestamp_ms: 1_000,
            gpu_index: Some(0),
            event_type: "throttle".into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn a_condition_that_holds_is_reported_once() {
        let mut active = Vec::new();
        let tick = || vec![event("power")];

        assert_eq!(
            dedup_repeating(tick(), &mut active).len(),
            1,
            "first assertion"
        );
        for _ in 0..300 {
            assert!(
                dedup_repeating(tick(), &mut active).is_empty(),
                "a card pinned at its power cap must not repeat"
            );
        }
    }

    #[test]
    fn a_condition_that_ends_and_returns_is_reported_again() {
        let mut active = Vec::new();
        assert_eq!(dedup_repeating(vec![event("power")], &mut active).len(), 1);
        // The throttle clears: the set has to forget it, or a second excursion
        // hours later is invisible.
        assert!(dedup_repeating(Vec::new(), &mut active).is_empty());
        assert_eq!(dedup_repeating(vec![event("power")], &mut active).len(), 1);
    }

    #[test]
    fn distinct_conditions_on_the_same_card_are_distinct_events() {
        let mut active = Vec::new();
        // Both share event_type "throttle"; the sentence is what separates them.
        assert_eq!(dedup_repeating(vec![event("power")], &mut active).len(), 1);
        assert_eq!(
            dedup_repeating(vec![event("thermal")], &mut active).len(),
            1,
            "a second reason on the same card is news"
        );
    }

    #[test]
    fn the_same_condition_on_two_cards_is_two_events() {
        let mut active = Vec::new();
        let both = || {
            vec![event("power"), {
                let mut other = event("power");
                other.gpu_index = Some(1);
                other
            }]
        };
        assert_eq!(dedup_repeating(both(), &mut active).len(), 2);
        assert!(dedup_repeating(both(), &mut active).is_empty());
    }
}
