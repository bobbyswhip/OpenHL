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
    p.ram_mib = env_f("OPENHL_HW_RAM_MIB").unwrap_or((sys.total_memory() as f64 / MIB) as f32);
    p.ram_free_mib = env_f("OPENHL_HW_RAM_FREE_MIB").unwrap_or((sys.available_memory() as f64 / MIB) as f32);
    // The brand from CPUID, as sysinfo reads it. sysinfo's CPU list on Windows also opens a
    // performance-counter (PDH) query for usage, which loads every counter provider the machine
    // has: the slow part of the pre-flight on some laptops, for a name only the log shows.
    p.cpu_brand = cpu_brand().unwrap_or_else(|| {
        sys.refresh_cpu_list(CpuRefreshKind::nothing());
        sys.cpus().first().map(|c| c.brand().trim().to_owned()).unwrap_or_default()
    });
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

/// The processor's brand string (CPUID leaves 0x80000002-4); `None` off x86-64.
fn cpu_brand() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        // (`__cpuid` is a safe fn on newer compilers.)
        #[allow(unused_unsafe)]
        // SAFETY: CPUID exists on every x86-64 processor; the brand leaves are checked first.
        let r = |leaf: u32| unsafe { __cpuid(leaf) };
        if r(0x8000_0000).eax < 0x8000_0004 {
            return None;
        }
        let mut bytes = Vec::with_capacity(48);
        for leaf in 0x8000_0002u32..=0x8000_0004 {
            let c = r(leaf);
            for v in [c.eax, c.ebx, c.ecx, c.edx] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        let s = String::from_utf8_lossy(&bytes[..end]).trim().to_owned();
        (!s.is_empty()).then_some(s)
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// A headless detection and what it cost (the launcher's `startup:` line).
pub struct Detected {
    pub profile: HardwareProfile,
    /// Memory + CPU.
    pub system_ms: f32,
    /// The graphics part: the adapter cache's key, then the cached adapter or a Vulkan probe.
    pub gpu_ms: f32,
    /// The graphics part came from [`AdapterCache`] (no Vulkan instance was created).
    pub gpu_cached: bool,
}

/// Headless detection before any window exists (the launcher's pre-flight): sysinfo plus the
/// adapter part, from [`AdapterCache`] when the machine's display adapters, their drivers, the
/// Vulkan loader's environment and this build are what they were when it was written, else from
/// [`probe_adapter`] (which refreshes the cache).
pub fn detect_headless() -> Detected {
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f32() * 1000.0;
    let t = std::time::Instant::now();
    let mut p = HardwareProfile::default();
    system_part(&mut p);
    let system_ms = ms(t);
    let t = std::time::Instant::now();
    let key = adapter_cache_enabled().then(|| display_adapters().and_then(|d| adapter_key(&build_id(), &d, &loader_env()))).flatten();
    let cached = key.as_deref().and_then(|k| AdapterCache::load().filter(|c| c.key == k));
    let gpu_cached = match cached {
        Some(c) => {
            c.apply(&mut p);
            true
        }
        None => {
            if probe_adapter(&mut p)
                && let Some(k) = key
            {
                let _ = AdapterCache::of(k, &p).save();
            }
            false
        }
    };
    Detected { profile: p, system_ms, gpu_ms: ms(t), gpu_cached }
}

/// The adapter part from the high-performance adapter of a throw-away wgpu instance (Vulkan first,
/// as the game itself picks it; else any backend). The instance is dropped before the app is built.
/// ~50-150 ms on a desktop; on a laptop with two GPUs it loads both Vulkan drivers and wakes the
/// discrete card. Returns whether an adapter was found.
pub fn probe_adapter(p: &mut HardwareProfile) -> bool {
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
        Some(a) => {
            adapter_part(p, &a);
            true
        }
        None => {
            p.gpu_name = std::env::var("OPENHL_HW_GPU").unwrap_or_default();
            p.gpu_kind = std::env::var("OPENHL_HW_GPU_KIND").unwrap_or_else(|_| "unknown".to_owned());
            p.vram_source = "unknown".to_owned();
            p.vram_mib = env_f("OPENHL_VRAM_MIB");
            false
        }
    }
}

/// The adapter part of a probe, kept between launches in `<OpenHL home>\cache\gpu\adapter.ron`
/// (`OPENHL_HW_PROBE_CACHE=0`: always probe). Only what wgpu reported is kept; memory, CPU and
/// the display are read fresh every launch. Its [`adapter_key`] names this build and every
/// display adapter Windows has present, with its state and driver version, so a new or removed
/// card, a disabled one, a driver update or an OpenHL update probes again. What the key cannot
/// see (a GPU preference changed in the driver's control panel) the renderer's own adapter
/// catches on the first frame (`hw::first_frame`: the cache is dropped and the tier re-judged).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterCache {
    pub key: String,
    pub gpu_name: String,
    pub gpu_kind: String,
    pub backend: String,
    pub driver: String,
    pub vram_mib: Option<f32>,
    pub vram_source: String,
}

impl AdapterCache {
    pub fn of(key: String, p: &HardwareProfile) -> Self {
        AdapterCache { key, gpu_name: p.gpu_name.clone(), gpu_kind: p.gpu_kind.clone(), backend: p.backend.clone(), driver: p.driver.clone(), vram_mib: p.vram_mib, vram_source: p.vram_source.clone() }
    }

    pub fn apply(&self, p: &mut HardwareProfile) {
        p.gpu_name = self.gpu_name.clone();
        p.gpu_kind = self.gpu_kind.clone();
        p.backend = self.backend.clone();
        p.driver = self.driver.clone();
        p.vram_mib = self.vram_mib;
        p.vram_source = self.vram_source.clone();
    }

    fn load() -> Option<Self> {
        std::fs::read_to_string(adapter_cache_path()?).ok().and_then(|t| ron::from_str(&t).ok())
    }

    fn save(&self) -> anyhow::Result<()> {
        let p = adapter_cache_path().ok_or_else(|| anyhow::anyhow!("no OpenHL home"))?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default().struct_names(true))?)?;
        Ok(())
    }
}

/// `<OpenHL home>\cache\gpu\adapter.ron` (next to the pipeline cache).
pub fn adapter_cache_path() -> Option<PathBuf> {
    shared::paths::openhl_path("cache").map(|d| d.join("gpu").join("adapter.ron"))
}

/// Drops the adapter cache (the renderer opened another GPU than it named).
pub fn forget_adapter_cache() {
    if let Some(p) = adapter_cache_path() {
        let _ = std::fs::remove_file(p);
    }
}

/// The cache is used: not turned off, and no detection override is set (an override is applied
/// on top of what wgpu reports, so a cached profile would carry it into the next launch).
fn adapter_cache_enabled() -> bool {
    !std::env::var("OPENHL_HW_PROBE_CACHE").is_ok_and(|v| v.trim() == "0") && ["OPENHL_HW_GPU", "OPENHL_HW_GPU_KIND", "OPENHL_VRAM_MIB"].iter().all(|k| std::env::var_os(k).is_none())
}

fn build_id() -> String {
    format!("{} {}", shared::version::VERSION, shared::version::build_stamp())
}

/// The environment that changes which adapters the Vulkan loader and wgpu report (driver and
/// layer selection, NVIDIA's offload switches).
fn loader_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.to_string_lossy().into_owned())))
        .filter(|(k, _)| ["VK_", "WGPU_", "DISABLE_LAYER", "__NV"].iter().any(|p| k.to_ascii_uppercase().starts_with(p)))
        .collect()
}

/// [`AdapterCache`]'s key (pure, tested): order-independent; `None` without a device list (the
/// cache is then never used: no list, no proof the hardware is the same).
pub fn adapter_key(build: &str, adapters: &[String], env: &[(String, String)]) -> Option<String> {
    if adapters.is_empty() {
        return None;
    }
    let mut a = adapters.to_vec();
    a.sort();
    let mut e: Vec<String> = env.iter().map(|(k, v)| format!("{}={v}", k.to_ascii_uppercase())).collect();
    e.sort();
    Some(format!("v1|{build}|{}|{}", a.join(";"), e.join(";")))
}

/// Every display adapter Windows has present (device instance id, started / problem state and
/// problem code, driver version), without creating a graphics device (a few ms, no GPU wake-up).
#[cfg(windows)]
pub fn display_adapters() -> Option<Vec<String>> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_Status, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, DN_HAS_PROBLEM, DN_STARTED,
    };
    // GUID_DEVCLASS_DISPLAY.
    let filter: Vec<u16> = "{4d36e968-e325-11ce-bfc1-08002be10318}".encode_utf16().chain(Some(0)).collect();
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    let mut len = 0u32;
    // SAFETY: a NUL-terminated filter and an out-length.
    if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, filter.as_ptr(), flags) } != CR_SUCCESS || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` UTF-16 units, as the call was told.
    if unsafe { CM_Get_Device_ID_ListW(filter.as_ptr(), buf.as_mut_ptr(), len, flags) } != CR_SUCCESS {
        return None;
    }
    let mut out = Vec::new();
    for id in buf.split(|c| *c == 0).filter(|s| !s.is_empty()) {
        let z: Vec<u16> = id.iter().copied().chain(Some(0)).collect();
        let mut inst = 0u32;
        // SAFETY: a NUL-terminated device instance id from the list above.
        if unsafe { CM_Locate_DevNodeW(&mut inst, z.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
            return None;
        }
        let (mut status, mut problem) = (0u32, 0u32);
        // SAFETY: two out-values and a devnode handle from `CM_Locate_DevNodeW`.
        if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, inst, 0) } != CR_SUCCESS {
            return None;
        }
        out.push(format!("{}|{}|{}|{}", String::from_utf16_lossy(id), status & (DN_STARTED | DN_HAS_PROBLEM), problem, driver_version(inst).unwrap_or_default()));
    }
    Some(out)
}

#[cfg(not(windows))]
pub fn display_adapters() -> Option<Vec<String>> {
    None
}

/// The driver version of a display devnode (its driver key's `DriverVersion`).
#[cfg(windows)]
fn driver_version(inst: u32) -> Option<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{CM_DRP_DRIVER, CM_Get_DevNode_Registry_PropertyW, CR_SUCCESS};
    let mut buf = [0u16; 260];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `buf` is `len` bytes; the type out-pointer may be null.
    if unsafe { CM_Get_DevNode_Registry_PropertyW(inst, CM_DRP_DRIVER, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len, 0) } != CR_SUCCESS {
        return None;
    }
    let n = (len as usize / 2).min(buf.len());
    let key = String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_owned();
    let k = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(format!(r"SYSTEM\CurrentControlSet\Control\Class\{key}")).ok()?;
    k.get_value::<String, _>("DriverVersion").ok()
}

/// Whether the renderer's adapter is the one the profile names (name and kind as wgpu reports them).
pub fn same_adapter(p: &HardwareProfile, info: &wgpu::AdapterInfo) -> bool {
    p.gpu_name.trim() == info.name.trim() && p.gpu_kind == gpu_kind_name(info.device_type)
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

    /// The adapter cache's key: the same machine in any enumeration order hits; another build, a
    /// card added, removed or disabled, a driver update or a Vulkan loader switch misses; no device
    /// list, no key.
    #[test]
    fn adapter_key_changes_with_build_hardware_driver_and_loader() {
        let igpu = r"PCI\VEN_1002&DEV_1681&SUBSYS_0B291028&REV_C8\4&1|8|0|31.0.21921.1000".to_owned();
        let dgpu = r"PCI\VEN_10DE&DEV_28A1&SUBSYS_0B291028&REV_A1\4&2|8|0|32.0.15.6094".to_owned();
        let env = vec![];
        let k = adapter_key("1.0.10 r1", &[igpu.clone(), dgpu.clone()], &env).unwrap();
        assert_eq!(adapter_key("1.0.10 r1", &[dgpu.clone(), igpu.clone()], &env).unwrap(), k, "order");
        assert_ne!(adapter_key("1.0.11 r1", &[igpu.clone(), dgpu.clone()], &env).unwrap(), k, "build");
        assert_ne!(adapter_key("1.0.10 r1", std::slice::from_ref(&igpu), &env).unwrap(), k, "card removed");
        let disabled = r"PCI\VEN_10DE&DEV_28A1&SUBSYS_0B291028&REV_A1\4&2|1024|22|32.0.15.6094".to_owned();
        assert_ne!(adapter_key("1.0.10 r1", &[igpu.clone(), disabled], &env).unwrap(), k, "card disabled");
        let updated = r"PCI\VEN_10DE&DEV_28A1&SUBSYS_0B291028&REV_A1\4&2|8|0|32.0.15.6109".to_owned();
        assert_ne!(adapter_key("1.0.10 r1", &[igpu.clone(), updated], &env).unwrap(), k, "driver update");
        let vk = vec![("VK_ICD_FILENAMES".to_owned(), "C:\\x.json".to_owned())];
        assert_ne!(adapter_key("1.0.10 r1", &[igpu.clone(), dgpu.clone()], &vk).unwrap(), k, "loader env");
        assert_eq!(adapter_key("1.0.10 r1", &[], &env), None);
    }

    /// The cache carries the adapter part only: memory, CPU and the display stay this launch's.
    #[test]
    fn adapter_cache_carries_only_the_adapter_part() {
        let probed = HardwareProfile { gpu_name: "NVIDIA GeForce RTX 4050 Laptop GPU".into(), gpu_kind: "discrete".into(), backend: "Vulkan".into(), driver: "NVIDIA 561.09".into(), vram_mib: Some(5921.0), vram_source: "vulkan heaps".into(), ram_mib: 15_667.0, ram_free_mib: 6_000.0, threads: 12, ..default() };
        let c = AdapterCache::of("k".into(), &probed);
        let text = ron::ser::to_string_pretty(&c, ron::ser::PrettyConfig::default().struct_names(true)).unwrap();
        let back: AdapterCache = ron::from_str(&text).unwrap();
        assert_eq!(back, c);
        let mut now = HardwareProfile { ram_mib: 15_667.0, ram_free_mib: 4_000.0, threads: 12, display: Some((1920, 1080)), ..default() };
        back.apply(&mut now);
        assert_eq!(now.fingerprint(), probed.fingerprint());
        assert_eq!((now.ram_free_mib, now.display), (4_000.0, Some((1920, 1080))));
        assert_eq!(now.vram_source, "vulkan heaps");
    }

    /// CPUID's brand is the name sysinfo reports (without opening its performance-counter query).
    #[test]
    fn cpu_brand_matches_sysinfo() {
        if let Some(b) = cpu_brand() {
            let mut sys = sysinfo::System::new();
            sys.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
            assert_eq!(b, sys.cpus()[0].brand().trim());
        }
    }

    fn default<T: Default>() -> T {
        T::default()
    }
}
