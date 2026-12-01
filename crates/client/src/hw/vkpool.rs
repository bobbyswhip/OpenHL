//! Vulkan command-pool release (rc165-mem4): the driver's command memory goes back when a pool
//! is recycled.
//!
//! What rc164 called "unidentified 32 MiB private regions" is the NVIDIA Vulkan driver's
//! command-buffer memory: user-space mappings its kernel side makes (they never pass
//! `VirtualAlloc`), 32 MiB each, filled with GPU command streams. Every wgpu command encoder owns
//! a `VkCommandPool`; wgpu-core keeps finished encoders in a free list for the life of the device
//! and wgpu-hal recycles one with `vkResetCommandPool(pool, 0)`, which by the Vulkan
//! specification keeps the pool's memory. A pool therefore holds the largest pass it ever
//! recorded, the frame's passes land in different pools over time (every view, cascade and
//! phase takes whichever encoder is free), and the total only rises: 72 -> 130 -> 442 MiB over
//! three laps of the test route (rc164 measured 60 -> 240 -> 380 before and after its changes).
//!
//! The fix belongs in wgpu-hal (`vulkan/command.rs`, `CommandEncoder::reset_all`: pass
//! `VK_COMMAND_POOL_RESET_RELEASE_RESOURCES_BIT`, always or on a schedule) or in wgpu-core's
//! `CommandAllocator` (trim or destroy idle encoders). Neither is ours to edit (the registry
//! crate, the vendored tree), and project code cannot reach the pools: the encoders sit in
//! wgpu-core's private free list and a command buffer does not name its pool. So this module
//! redirects one entry of the device's Vulkan function table, the `vkResetCommandPool` pointer
//! `ash` loaded for wgpu-hal's device, to [`reset_shim`], which adds the release flag (to every
//! reset by default; to one reset in [`every`], chosen pseudo-randomly, when a larger number is
//! set) and calls the driver's function. A released pool allocates again the next time it
//! records.
//!
//! `OPENHL_VK_POOL_RELEASE=0` = off, the stock behaviour; `=<n>` = one reset in `n`; unset =
//! [`EVERY_DEFAULT`]. Vulkan only; other backends are untouched.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use bevy::prelude::*;

/// One reset in this many releases the pool's memory; 0 = off. Default 1, every reset: a pool
/// then holds only what its current pass recorded. Measured over three laps of the test route
/// (rc165-mem4): the driver's command memory stays at 39-69 MiB (72 -> 130 -> 442 MiB with stock
/// resets). One reset in 128 is not enough (60 -> 99 -> 241 MiB): a pool is reused by ~128
/// passes between two releases and is back at its high-water mark almost at once. Frame time
/// with every reset releasing: +0.8 % and +0.1 % in the two back-to-back pairs on a steady
/// machine, equal at every stop.
pub const EVERY_DEFAULT: u64 = 1;

/// `OPENHL_VK_POOL_RELEASE`: unset = [`EVERY_DEFAULT`], `0` = off, `<n>` = one reset in `n`.
pub fn every_from(v: Option<&str>) -> u64 {
    match v.map(str::trim) {
        None | Some("") => EVERY_DEFAULT,
        Some(s) => s.parse::<u64>().unwrap_or(EVERY_DEFAULT),
    }
}

pub fn every() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| every_from(std::env::var("OPENHL_VK_POOL_RELEASE").ok().as_deref()))
}

/// Whether reset number `n` releases, for one release in `every` (0 = never). A multiplicative
/// hash of the counter: pools are recycled in a repeating order, and a plain `n % every` would
/// pick the same pools each frame whenever the frame's pool count divides `every`.
#[inline]
pub fn releases(n: u64, every: u64) -> bool {
    every != 0 && (n.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) % every == 0
}

static REAL_RESET: AtomicUsize = AtomicUsize::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static RELEASES: AtomicU64 = AtomicU64::new(0);

/// (resets seen, resets that released) since the shim was installed.
pub fn counts() -> (u64, u64) {
    (RESETS.load(Relaxed), RELEASES.load(Relaxed))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios")))]
mod vk_impl {
    use super::*;
    use ash::vk;

    type ResetFn = unsafe extern "system" fn(vk::Device, vk::CommandPool, vk::CommandPoolResetFlags) -> vk::Result;

    unsafe extern "system" fn reset_shim(device: vk::Device, pool: vk::CommandPool, flags: vk::CommandPoolResetFlags) -> vk::Result {
        // SAFETY: REAL_RESET holds the driver's `vkResetCommandPool`, stored before this
        // function was put in its place.
        let real: ResetFn = unsafe { std::mem::transmute(REAL_RESET.load(Relaxed)) };
        let n = RESETS.fetch_add(1, Relaxed);
        let flags = if releases(n, every()) {
            RELEASES.fetch_add(1, Relaxed);
            flags | vk::CommandPoolResetFlags::RELEASE_RESOURCES
        } else {
            flags
        };
        // SAFETY: the caller's own arguments (wgpu-hal resets a pool none of whose buffers is
        // pending), plus a flag that is valid for every pool.
        unsafe { real(device, pool, flags) }
    }

    /// Puts [`reset_shim`] in the device's function table. `true` when installed (Vulkan).
    pub fn install(device: &bevy::render::renderer::RenderDevice) -> bool {
        if REAL_RESET.load(Relaxed) != 0 {
            return true;
        }
        // SAFETY: the hal device is only used to reach its function table.
        let Some(hal) = (unsafe { device.wgpu_device().as_hal::<wgpu::hal::api::Vulkan>() }) else { return false };
        let table = hal.raw_device().fp_v1_0() as *const ash::DeviceFnV1_0 as *mut ash::DeviceFnV1_0;
        // SAFETY: `table` is the function table inside wgpu-hal's `ash::Device`, alive as long as
        // the device. One pointer-sized field is replaced by a function of the same signature,
        // after the original is saved; a thread calling through the field meanwhile gets the old
        // or the new pointer, both valid. (The table is only reachable by shared reference: this
        // write is the one liberty the module takes, see the module docs for why.)
        unsafe {
            let field = std::ptr::addr_of_mut!((*table).reset_command_pool);
            REAL_RESET.store(field.read() as usize, Relaxed);
            field.write(reset_shim);
        }
        true
    }
}

fn install(device: Option<Res<bevy::render::renderer::RenderDevice>>, mut done: Local<bool>) {
    if *done {
        return;
    }
    let Some(device) = device else { return };
    *done = true;
    #[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios")))]
    if vk_impl::install(&device) {
        info!("vkpool: command-pool resets give the pool's memory back to the driver (one in {}; OPENHL_VK_POOL_RELEASE=0 = off)", every());
    } else {
        info!("vkpool: not a Vulkan device, command pools untouched");
    }
    #[cfg(any(target_arch = "wasm32", target_os = "macos", target_os = "ios"))]
    let _ = device;
}

/// Dev (with the vmmap census): the shim's counters every ledger period.
fn report(mut next: Local<Option<std::time::Instant>>) {
    let Some(period) = super::memory::ledger_every_s() else { return };
    let now = std::time::Instant::now();
    if next.is_some_and(|n| now < n) {
        return;
    }
    *next = Some(now + std::time::Duration::from_secs_f32(period));
    let (resets, released) = counts();
    info!("mem vkpool: {resets} command-pool resets so far, {released} released their memory (one in {})", every());
}

/// Called from the hardware plugin with the memory systems.
pub fn add_systems(app: &mut App) {
    if every() == 0 {
        return;
    }
    if let Some(r) = app.get_sub_app_mut(bevy::render::RenderApp) {
        r.add_systems(bevy::render::Render, install.in_set(bevy::render::RenderSystems::Cleanup));
        if super::vmmap::level() > 0 {
            r.add_systems(bevy::render::Render, report.in_set(bevy::render::RenderSystems::Cleanup));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_parses() {
        assert_eq!(every_from(None), EVERY_DEFAULT);
        assert_eq!(every_from(Some("")), EVERY_DEFAULT);
        assert_eq!(every_from(Some("0")), 0);
        assert_eq!(every_from(Some(" 16 ")), 16);
        assert_eq!(every_from(Some("x")), EVERY_DEFAULT);
    }

    #[test]
    fn releases_one_in_n_whatever_the_frame_length() {
        assert!((0..10_000).all(|n| !releases(n, 0)));
        assert!((0..1000).all(|n| releases(n, 1)));
        // About one in 128 overall ...
        let hits = (0..128_000u64).filter(|n| releases(*n, 128)).count();
        assert!((800..1200).contains(&hits), "{hits}");
        // ... and for every position in a repeating frame of 64 pools (a plain modulo would
        // release the same position every time): each position is hit, none far more than its share.
        for frame in [48u64, 64, 128] {
            let mut per = vec![0u32; frame as usize];
            for n in 0..frame * 20_000 {
                if releases(n, 128) {
                    per[(n % frame) as usize] += 1;
                }
            }
            let (lo, hi) = (*per.iter().min().unwrap(), *per.iter().max().unwrap());
            assert!(lo > 0 && hi < lo * 3, "frame {frame}: {lo}..{hi}");
        }
    }

    /// The systems initialise in a render-less app (no device: nothing to install).
    #[test]
    fn systems_initialise() {
        let mut app = App::new();
        app.add_systems(Update, (install, report));
        app.update();
    }
}
