//! GPU adapter safeguard (docs/design/render-performance.md §"GPU safety").
//!
//! - [`render_plugin`] asks wgpu for the high-performance (discrete) adapter.
//! - At startup the chosen adapter (name, type, backend, driver) is logged, and every discrete
//!   adapter seen is remembered in `%LOCALAPPDATA%\OpenHL\gpu_seen.txt` (any OS: the platform's
//!   local data dir).
//! - When the chosen adapter is integrated / CPU / virtual while a discrete GPU exists (another
//!   adapter on this machine reports one, or one was used before, e.g. a discrete GPU that is now
//!   lost and needs a reboot), the world is **not** loaded: [`AdapterCheck::blocked`] is set, the
//!   streamer refuses `LoadWorld` with the message, and a banner explains it. Loading the whole
//!   world on an iGPU's shared memory runs out of memory and its numbers mean nothing.
//! - `OPENHL_ALLOW_WEAK_GPU=1` loads anyway (tests, laptops without a discrete GPU never block).

use std::path::PathBuf;

use bevy::{
    prelude::*,
    render::{
        renderer::{RenderAdapter, RenderAdapterInfo},
        settings::{Backends, PowerPreference, RenderCreation, WgpuFeatures, WgpuSettings},
    },
};
use wgpu::DeviceType;

/// rc183-load: the persistent pipeline cache's size cap (vendored `OPENHL_PIPELINE_CACHE_MAX_MIB`,
/// default 512) on a machine with this much RAM. Past the cap the next launch starts the cache
/// empty, and every pipeline the driver's own cache has dropped compiles cold behind the loading
/// screen (a copy of the owner's 561 MiB file: Play to playable 110 s instead of ~11 s when the driver
/// had dropped the `layers.wgsl` variants, `scratch/notes/rc183-load-protocol.md`; seeding it costs
/// ~0.7 GB of RAM).
/// With 24 GB or more the cap is 2048 MiB (the file grew ~125 MiB over the last two weeks of RCs);
/// smaller machines keep 512.
pub fn pipeline_cache_cap_mib(ram_mib: u64) -> Option<u64> {
    (ram_mib >= 24 * 1024).then_some(2048)
}

/// Sets [`pipeline_cache_cap_mib`] as `OPENHL_PIPELINE_CACHE_MAX_MIB` unless that is set already or
/// `OPENHL_PIPELINE_CACHE_CAP_AUTO=0` (the vendored 512 MiB). Call before any other thread exists.
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_pipeline_cache_cap() {
    if std::env::var_os("OPENHL_PIPELINE_CACHE_MAX_MIB").is_some() || std::env::var("OPENHL_PIPELINE_CACHE_CAP_AUTO").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    use sysinfo::{MemoryRefreshKind, RefreshKind, System};
    let sys = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()));
    if let Some(cap) = pipeline_cache_cap_mib(sys.total_memory() / (1024 * 1024)) {
        // SAFETY: called first thing in `main`, before any other thread of this process exists.
        unsafe { std::env::set_var("OPENHL_PIPELINE_CACHE_MAX_MIB", cap.to_string()) };
    }
}

/// Bevy's `RenderPlugin` with our wgpu settings.
/// `OPENHL_BINDLESS=0` (A/B): disables binding arrays, so materials are not bindless.
pub fn render_plugin() -> bevy::render::RenderPlugin {
    let mut s = WgpuSettings { power_preference: PowerPreference::HighPerformance, memory_hints: memory_hints(), ..default() };
    if std::env::var("OPENHL_BINDLESS").is_ok_and(|v| v == "0") {
        info!("render: binding arrays disabled (OPENHL_BINDLESS=0)");
        s.disabled_features = Some(WgpuFeatures::TEXTURE_BINDING_ARRAY | WgpuFeatures::BUFFER_BINDING_ARRAY);
    }
    vulkan_without_indirect_validation(&mut s);
    // render-139: the persistent driver pipeline cache (vendor/bevy_render "OpenHL patch") lives
    // in the game's own cache folder, never next to the player's HL files.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = shared::paths::openhl_path("cache") {
        bevy::render::render_resource::openhl_pipelines::set_cache_dir(dir.join("gpu"));
    }
    bevy::render::RenderPlugin { render_creation: RenderCreation::Automatic(Box::new(s)), ..default() }
}

/// wgpu's indirect-call validation (`InstanceFlags::VALIDATION_INDIRECT_CALL`: a compute pass
/// re-validating every indirect draw's arguments into a copy, per render pass, plus its buffers)
/// is only needed on DX12. Bevy keeps it whenever DX12 is among the instance's backends, which on
/// Windows is always, even though wgpu then picks Vulkan (render-36: `backend: Vulkan`, 8
/// "Indirect draw validation" buffer pairs alive). Every Bevy draw is multi-draw indirect, so
/// this ran for every pass of every view. With a Vulkan adapter present the instance is
/// Vulkan-only and the validation is off; without one nothing changes (DX12 keeps it).
/// `WGPU_BACKEND` set by the user wins; `OPENHL_INDIRECT_VALIDATION=1` keeps wgpu's default.
fn vulkan_without_indirect_validation(s: &mut WgpuSettings) {
    if std::env::var("OPENHL_INDIRECT_VALIDATION").is_ok_and(|v| v == "1") || std::env::var("WGPU_BACKEND").is_ok() {
        return;
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: Backends::VULKAN, ..wgpu::InstanceDescriptor::new_without_display_handle() });
    let vulkan = bevy::tasks::block_on(instance.enumerate_adapters(Backends::VULKAN));
    if vulkan.iter().any(|a| !weak(a.get_info().device_type)) {
        s.backends = Some(Backends::VULKAN);
        s.instance_flags.remove(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL);
        info!("render: Vulkan instance without indirect-call validation ({} Vulkan adapter(s))", vulkan.len());
    }
}

/// GPU allocator block sizes. wgpu's default (`Performance`) suballocates from 128–256 MiB
/// device blocks, and a block is only freed once every allocation in it is gone. Streaming
/// churns thousands of mixed-size textures through those blocks, so they stay pinned by a few
/// live textures: render-14 held 6464 MiB reserved for 3228 MiB allocated. The driver budget
/// counts the reserved bytes, so the VRAM guard starved the texture pool to its 1000 MiB floor
/// for memory nobody used. `MemoryUsage` (8–64 MiB blocks) gives fragmented memory back.
/// Allocations bigger than a block (128 MiB mesh slabs) are dedicated either way.
///
/// render-46 / ui-6 S3: even `MemoryUsage` grew its blocks to 64 MiB and held ~1 GB reserved but
/// unused (59 × 64 MiB blocks with 841 MiB free) at 94–97 % of the driver budget, where the OS
/// pages us (frames 50–100 ms). Blocks now stay 4–16 MiB (`Manual`): a block's stranded tail is
/// a few MiB, not tens. Textures over 16 MiB get their own allocation, as the 128 MiB mesh slabs
/// already do. ~5 GB in 16 MiB blocks is ~320 device allocations, far under Windows' 4096 limit.
/// `OPENHL_MEMORY_HINTS=usage` = wgpu's `MemoryUsage` (8–64 MiB), `performance` = its default.
///
/// RC5 L1: `OPENHL_ALLOC_BLOCK_MIB=4..16` caps the block size (default 4 since RC6). render-103
/// ended with 197 × 16 MiB blocks holding 1337 MiB free, 66 of them under a quarter used: a block
/// pinned by a few live textures strands up to N MiB, so smaller blocks strand less. Textures over
/// N MiB get their own allocation (more device allocations; still far under Windows' 4096).
/// Render lead v23 (render-111, 16 MiB default): reserved 5770 vs allocated 4262 MiB (191 × 16 MiB
/// blocks with 1339 MiB free); the guard counts reserved, so it cut the texture pool to 635 MiB in
/// the hall and 500 in the courtyard and could never return it to the floor. Every run at 4 MiB
/// (render-104..109) kept the gap near 450 MiB (698 blocks) and the pool at 1500.
fn memory_hints() -> wgpu::MemoryHints {
    const MIB: u64 = 1024 * 1024;
    match std::env::var("OPENHL_MEMORY_HINTS").ok().as_deref() {
        Some("performance") => wgpu::MemoryHints::Performance,
        Some("usage") => wgpu::MemoryHints::MemoryUsage,
        _ => wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 4 * MIB..alloc_block_mib() * MIB },
    }
}

/// `OPENHL_ALLOC_BLOCK_MIB` (see [`memory_hints`]), clamped to 4..=16; default 4.
fn alloc_block_mib() -> u64 {
    std::env::var("OPENHL_ALLOC_BLOCK_MIB").ok().and_then(|v| v.parse::<u64>().ok()).map_or(4, |v| v.clamp(4, 16))
}

/// The adapter verdict (read by the streamer and the banner).
#[derive(Resource, Default, Clone, Debug)]
pub struct AdapterCheck {
    /// Set when the world must not load on this adapter (see the module docs).
    pub blocked: Option<String>,
    pub checked: bool,
}

pub struct AdapterCheckPlugin;

impl Plugin for AdapterCheckPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AdapterCheck>().add_systems(PreUpdate, check_adapter).add_systems(Update, banner);
    }
}

fn weak(t: DeviceType) -> bool {
    matches!(t, DeviceType::IntegratedGpu | DeviceType::Cpu | DeviceType::VirtualGpu)
}

/// The decision, separate from the IO for testing: `chosen` = (name, type); `discrete_known` =
/// names of discrete adapters present now or used before.
pub fn verdict(chosen: (&str, DeviceType), discrete_known: &[String], allow: bool) -> Option<String> {
    if allow || !weak(chosen.1) || discrete_known.is_empty() {
        return None;
    }
    Some(format!(
        "The game is running on \"{}\" ({:?}), not on your graphics card ({}). The graphics card may be \
         disabled or have stopped responding — restart the computer, or check that the game uses the \
         high-performance GPU in your system's graphics settings. Set OPENHL_ALLOW_WEAK_GPU=1 to load anyway.",
        chosen.0,
        chosen.1,
        discrete_known.join(", ")
    ))
}

fn seen_file() -> Option<PathBuf> {
    // Per machine (like gpu.lock), so the platform folder on every OS (macOS: Application Support).
    Some(shared::paths::platform_home()?.join("gpu_seen.txt"))
}

fn read_seen() -> Vec<String> {
    seen_file().and_then(|p| std::fs::read_to_string(p).ok()).map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()).unwrap_or_default()
}

fn remember(name: &str) {
    let mut seen = read_seen();
    if seen.iter().any(|s| s == name) {
        return;
    }
    seen.push(name.to_owned());
    if let Some(p) = seen_file() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, seen.join("\n") + "\n");
    }
}

/// Discrete adapters currently visible to wgpu (all backends), by name.
fn discrete_now() -> Vec<String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: Backends::all(), ..wgpu::InstanceDescriptor::new_without_display_handle() });
    bevy::tasks::block_on(instance.enumerate_adapters(Backends::all()))
        .into_iter()
        .map(|a| a.get_info())
        .filter(|i| i.device_type == DeviceType::DiscreteGpu)
        .map(|i| i.name)
        .collect()
}

fn check_adapter(mut check: ResMut<AdapterCheck>, info: Option<Res<RenderAdapterInfo>>, adapter: Option<Res<RenderAdapter>>) {
    if check.checked {
        return;
    }
    let Some(info) = info else { return };
    check.checked = true;
    let limits = adapter.map(|a| a.limits());
    info!(
        "render: adapter \"{}\" ({:?}, {:?}, driver {} {}){}",
        info.name,
        info.device_type,
        info.backend,
        info.driver,
        info.driver_info,
        limits.map_or(String::new(), |l| format!(", max buffer {} MiB, max texture {}", l.max_buffer_size >> 20, l.max_texture_dimension_2d))
    );
    if info.device_type == DeviceType::DiscreteGpu {
        remember(&info.name);
        return;
    }
    let allow = std::env::var("OPENHL_ALLOW_WEAK_GPU").is_ok_and(|v| v == "1");
    let mut known = discrete_now();
    for s in read_seen() {
        if !known.contains(&s) {
            known.push(s);
        }
    }
    check.blocked = verdict((&info.name, info.device_type), &known, allow);
    match &check.blocked {
        Some(m) => error!("render: {m}"),
        None if weak(info.device_type) => warn!("render: running on {:?} adapter \"{}\" (no discrete GPU known; OPENHL_ALLOW_WEAK_GPU={allow})", info.device_type, info.name),
        None => {}
    }
}

#[derive(Component)]
struct AdapterBanner;

fn banner(mut commands: Commands, check: Res<AdapterCheck>, existing: Query<(), With<AdapterBanner>>) {
    let Some(msg) = &check.blocked else { return };
    if !existing.is_empty() {
        return;
    }
    commands.spawn((
        AdapterBanner,
        Node { position_type: PositionType::Absolute, top: px(0), left: px(0), right: px(0), padding: UiRect::all(px(16)), ..default() },
        BackgroundColor(Color::srgba(0.35, 0.02, 0.02, 0.92)),
        GlobalZIndex(i32::MAX),
        children![(Text::new(format!("Graphics card not in use\n\n{msg}")), TextFont { font_size: 18.0.into(), ..default() }, TextColor(Color::WHITE))],
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_cache_cap_follows_ram() {
        assert_eq!(pipeline_cache_cap_mib(64 * 1024), Some(2048));
        assert_eq!(pipeline_cache_cap_mib(24 * 1024), Some(2048));
        // 16 GB machines keep the vendored 512 MiB (the seeded cache is held in RAM).
        assert_eq!(pipeline_cache_cap_mib(16 * 1024), None);
    }

    #[test]
    fn integrated_with_known_discrete_blocks() {
        let known = vec!["NVIDIA GeForce RTX 3070".to_owned()];
        assert!(verdict(("Intel(R) UHD Graphics 770", DeviceType::IntegratedGpu), &known, false).is_some());
        assert!(verdict(("Intel(R) UHD Graphics 770", DeviceType::IntegratedGpu), &known, true).is_none());
        assert!(verdict(("Intel(R) UHD Graphics 770", DeviceType::IntegratedGpu), &[], false).is_none());
        assert!(verdict(("NVIDIA GeForce RTX 3070", DeviceType::DiscreteGpu), &known, false).is_none());
        assert!(verdict(("Microsoft Basic Render Driver", DeviceType::Cpu), &known, false).is_some());
    }
}
