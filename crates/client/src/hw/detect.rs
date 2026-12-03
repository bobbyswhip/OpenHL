//! Hardware detection (docs/design/hardware-scaling.md §2): GPU name / kind / graphics memory,
//! system memory, CPU, and the primary display, plus a fingerprint remembered in
//! `%LOCALAPPDATA%\OpenHL\hardware.ron` so the auto tier is applied at first launch and again when
//! the hardware changes, never over a player's own choice in between.
//!
//! Sources, all cross-platform and already dependencies: `sysinfo` (RAM, CPU brand, cores), wgpu
//! (adapter info; a headless instance before the window exists, or the live `RenderAdapter`),
//! the Vulkan memory heaps for device-local memory (as `render::vram` does), and Bevy's
//! `Monitor` entities for the display. Where a backend cannot report graphics memory it is
//! estimated from the card's name ([`super::tiers::vram_estimate`]) and said so.
//!
//! Test overrides: `OPENHL_VRAM_MIB` (also the VRAM guard's), `OPENHL_HW_RAM_MIB` (total RAM),
//! `OPENHL_HW_RAM_FREE_MIB` (RAM free at launch; with the total, forces the memory class, e.g.
//! `OPENHL_HW_RAM_MIB=15667 OPENHL_HW_RAM_FREE_MIB=6350` = the 1.0.2 reporter's laptop; the
//! safety watchdog still reads the real machine), `OPENHL_HW_THREADS`, `OPENHL_HW_GPU="<name>"`, `OPENHL_HW_GPU_KIND=integrated|discrete`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::tiers::{GpuKind, Specs, vram_estimate};

const MIB: f64 = 1024.0 * 1024.0;

/// What was detected, for the log, the settings screen and `openhl report`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub gpu_name: String,
    pub gpu_kind: String,
    pub backend: String,
    pub driver: String,
    /// Device-local graphics memory (MiB) and where the number came from ("vulkan heaps",
    /// "estimated from the name", "unknown").
    pub vram_mib: Option<f32>,
    pub vram_source: String,
    pub ram_mib: f32,
    pub ram_free_mib: f32,
    pub cpu_brand: String,
    pub cores: Option<usize>,
    pub threads: usize,
    /// Primary display: physical width, height, refresh rate (Hz).
    pub display: Option<(u32, u32)>,
    pub refresh_hz: Option<f32>,
}

impl HardwareProfile {
    pub fn specs(&self) -> Specs {
        Specs { gpu_name: self.gpu_name.clone(), gpu_kind: gpu_kind_parse(&self.gpu_kind), vram_mib: self.vram_mib, ram_mib: self.ram_mib, ram_free_mib: (self.ram_free_mib > 0.0).then_some(self.ram_free_mib), threads: self.threads, display: self.display }
    }

    /// What identifies the machine for "the hardware changed": GPU, its memory, RAM (to the GB),
    /// CPU threads. The display is left out (a laptop docks and undocks daily).
    pub fn fingerprint(&self) -> String {
        format!("{}|{}|{}|{}|{}", self.gpu_name.trim(), self.gpu_kind, self.vram_mib.map_or(0, |v| v.round() as i64), (self.ram_mib / 1024.0).round() as i64, self.threads)
    }

    /// One line for the settings screen and the log.
    pub fn summary(&self) -> String {
        let vram = match self.vram_mib {
            Some(v) => format!(", {:.0} GB graphics memory{}", v / 1024.0, if self.vram_source.starts_with("estimated") { " (estimated)" } else { "" }),
            None => ", graphics memory unknown".to_owned(),
        };
        let display = self.display.map_or(String::new(), |(w, h)| format!(", {w}x{h}{}", self.refresh_hz.map_or(String::new(), |hz| format!(" @ {hz:.0} Hz"))));
        format!("{}{vram}; {} threads{}; {:.0} GB RAM{display}", if self.gpu_name.is_empty() { "unknown GPU" } else { &self.gpu_name }, self.threads, self.cores.map_or(String::new(), |c| format!(" ({c} cores)")), (self.ram_mib / 1024.0).round())
    }
}

pub fn gpu_kind_parse(s: &str) -> GpuKind {
    match s.to_ascii_lowercase().as_str() {
        "discrete" | "discretegpu" => GpuKind::Discrete,
        "integrated" | "integratedgpu" => GpuKind::Integrated,
        "cpu" | "virtual" | "virtualgpu" | "other" => GpuKind::Other,
        _ => GpuKind::Unknown,
    }
}

pub fn gpu_kind_name(t: wgpu::DeviceType) -> &'static str {
    match t {
        wgpu::DeviceType::DiscreteGpu => "discrete",
        wgpu::DeviceType::IntegratedGpu => "integrated",
        wgpu::DeviceType::Cpu => "cpu",
        wgpu::DeviceType::VirtualGpu => "virtual",
        wgpu::DeviceType::Other => "other",
    }
}

fn env_f(k: &str) -> Option<f32> {
    std::env::var(k).ok().and_then(|v| v.parse().ok())
}

/// System memory and CPU (sysinfo), with the test overrides applied.
pub fn system_part(p: &mut HardwareProfile) {
    use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
    let mut sys = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()));
    // The CPU list alone (brands), no usage sampling.
    sys.refresh_cpu_list(CpuRefreshKind::nothing());
    p.ram_mib = env_f("OPENHL_HW_RAM_MIB").unwrap_or((sys.total_memory() as f64 / MIB) as f32);
    p.ram_free_mib = env_f("OPENHL_HW_RAM_FREE_MIB").unwrap_or((sys.available_memory() as f64 / MIB) as f32);
    p.cpu_brand = sys.cpus().first().map(|c| c.brand().trim().to_owned()).unwrap_or_default();
    p.cores = System::physical_core_count();
    p.threads = std::env::var("OPENHL_HW_THREADS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
}

/// The adapter part from a live or headless wgpu adapter.
pub fn adapter_part(p: &mut HardwareProfile, adapter: &wgpu::Adapter) {
    let info = adapter.get_info();
    p.gpu_name = std::env::var("OPENHL_HW_GPU").unwrap_or(info.name.clone());
    p.gpu_kind = std::env::var("OPENHL_HW_GPU_KIND").unwrap_or_else(|_| gpu_kind_name(info.device_type).to_owned());
    p.backend = format!("{:?}", info.backend);
    p.driver = format!("{} {}", info.driver, info.driver_info).trim().to_owned();
    let (vram, source) = match env_f("OPENHL_VRAM_MIB") {
        Some(v) => (Some(v), "OPENHL_VRAM_MIB".to_owned()),
        None => match device_local_mib(adapter) {
            Some(v) => (Some(v), "vulkan heaps".to_owned()),
            None => match vram_estimate(&p.gpu_name, gpu_kind_parse(&p.gpu_kind)) {
                Some(v) => (Some(v), "estimated from the name".to_owned()),
                None => (None, "unknown".to_owned()),
            },
        },
    };
    p.vram_mib = vram;
    p.vram_source = source;
}

/// Device-local memory of the adapter (largest device-local heap), Vulkan only; the same query
/// `render::vram` makes on the live adapter.
pub fn device_local_mib(adapter: &wgpu::Adapter) -> Option<f32> {
    #[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios")))]
    {
        // SAFETY: read-only queries on the adapter's own instance and physical device.
        let hal = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() }?;
        let props = unsafe { hal.shared_instance().raw_instance().get_physical_device_memory_properties(hal.raw_physical_device()) };
        let n = props.memory_heap_count as usize;
        // VK_MEMORY_HEAP_DEVICE_LOCAL_BIT = 1.
        let best = props.memory_heaps[..n.min(props.memory_heaps.len())].iter().filter(|h| h.flags.as_raw() & 1 != 0).map(|h| h.size).max()?;
        Some((best as f64 / MIB) as f32)
    }
    #[cfg(any(target_arch = "wasm32", target_os = "macos", target_os = "ios"))]
    {
        let _ = adapter;
        None
    }
}

/// Headless detection before any window exists (the launcher's pre-flight): sysinfo plus the
/// high-performance adapter of a throw-away wgpu instance (Vulkan first, as the game itself picks
/// it; else any backend). ~50-150 ms; the instance is dropped before the app is built.
pub fn detect_headless() -> HardwareProfile {
    let mut p = HardwareProfile::default();
    system_part(&mut p);
    let pick = |backends: wgpu::Backends| -> Option<wgpu::Adapter> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let adapters = bevy::tasks::block_on(instance.enumerate_adapters(backends));
        // Prefer discrete, then integrated, then anything (what `PowerPreference::HighPerformance` does).
        let rank = |t: wgpu::DeviceType| match t {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu => 1,
            wgpu::DeviceType::Other => 2,
            wgpu::DeviceType::VirtualGpu => 3,
            wgpu::DeviceType::Cpu => 4,
        };
        adapters.into_iter().min_by_key(|a| rank(a.get_info().device_type))
    };
    let adapter = pick(wgpu::Backends::VULKAN).filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu).or_else(|| pick(wgpu::Backends::all()));
    match adapter {
        Some(a) => adapter_part(&mut p, &a),
        None => {
            p.gpu_name = std::env::var("OPENHL_HW_GPU").unwrap_or_default();
            p.gpu_kind = std::env::var("OPENHL_HW_GPU_KIND").unwrap_or_else(|_| "unknown".to_owned());
            p.vram_source = "unknown".to_owned();
            p.vram_mib = env_f("OPENHL_VRAM_MIB");
        }
    }
    p
}

/// What `hardware.ron` remembers.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HardwareRecord {
    pub fingerprint: String,
    /// The tier the detector recommended for this fingerprint and the one written into the
    /// player's settings then (tier names as `Quality::parse` reads them).
    pub recommended: String,
    pub applied: String,
    pub detected_at: String,
    pub profile: HardwareProfile,
    pub reasons: Vec<String>,
}

/// `%LOCALAPPDATA%\OpenHL\hardware.ron`; `OPENHL_HARDWARE_RECORD=<file>` overrides it (tests).
pub fn record_path() -> PathBuf {
    if let Some(p) = std::env::var_os("OPENHL_HARDWARE_RECORD") {
        return PathBuf::from(p);
    }
    shared::paths::openhl_path("hardware.ron").unwrap_or_else(|| std::env::temp_dir().join("OpenHL").join("hardware.ron"))
}

impl HardwareRecord {
    pub fn load() -> Option<Self> {
        std::fs::read_to_string(record_path()).ok().and_then(|t| ron::from_str(&t).ok())
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let p = record_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default().struct_names(true))?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_the_display_and_free_ram() {
        let a = HardwareProfile { gpu_name: "NVIDIA GeForce RTX 3070".into(), gpu_kind: "discrete".into(), vram_mib: Some(8017.0), ram_mib: 65_000.0, ram_free_mib: 30_000.0, threads: 28, display: Some((2560, 1440)), ..default() };
        let b = HardwareProfile { ram_free_mib: 10_000.0, display: Some((1920, 1080)), refresh_hz: Some(60.0), ..a.clone() };
        assert_eq!(a.fingerprint(), b.fingerprint());
        let c = HardwareProfile { vram_mib: Some(4096.0), ..a.clone() };
        assert_ne!(a.fingerprint(), c.fingerprint());
        assert!(a.summary().contains("8 GB graphics memory") && a.summary().contains("28 threads") && a.summary().contains("63 GB RAM"), "{}", a.summary());
    }

    #[test]
    fn record_round_trips_through_ron() {
        let r = HardwareRecord { fingerprint: "x".into(), recommended: "low".into(), applied: "low".into(), detected_at: "now".into(), profile: HardwareProfile { threads: 4, ..default() }, reasons: vec!["a".into()] };
        let text = ron::ser::to_string_pretty(&r, ron::ser::PrettyConfig::default().struct_names(true)).unwrap();
        let back: HardwareRecord = ron::from_str(&text).unwrap();
        assert_eq!(back.fingerprint, "x");
        assert_eq!(back.profile.threads, 4);
        assert_eq!(back.reasons, vec!["a".to_owned()]);
    }

    #[test]
    fn system_part_reports_this_machine() {
        let mut p = HardwareProfile::default();
        system_part(&mut p);
        assert!(p.ram_mib > 1024.0 && p.threads >= 1, "{p:?}");
    }

    fn default<T: Default>() -> T {
        T::default()
    }
}
