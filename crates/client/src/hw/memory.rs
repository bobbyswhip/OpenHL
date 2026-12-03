//! System memory (rc162-mem): the memory ledger, the allocator trim and the RAM-sized budgets.
//!
//! - **Ledger** (`OPENHL_MEM_LEDGER=<s>`, dev, off by default): every `s` seconds one `mem ledger:`
//!   line with the process working set / private bytes, the allocator's committed bytes, the live
//!   Rust heap, and the big CPU-side holders by category (mesh and image data kept in the main
//!   world, collision shapes, ECS tables, asset and tier counts), plus the local player's feet. The
//!   heap trace (`OPENHL_HEAP_TRACE`, `heaptrace.rs`) names what the categories don't cover, and
//!   `OPENHL_RAM_CENSUS=1` (`render/ramcensus.rs`) splits meshes / images / colliders by holder.
//! - **Trim** ([`trim_enabled`], default on, `OPENHL_MEM_TRIM=0` = off): mimalloc frees a page only
//!   on the thread that owns it. A block freed by another thread (a glb parsed on an IO thread and
//!   dropped by the main thread when its tier unloads) waits in its page until the owner allocates
//!   again, so idle loader threads sit on freed memory, and pages of exited threads stay abandoned
//!   until something reclaims them. Every [`TRIM_S`] the main thread runs `mi_collect(true)`
//!   (reclaims abandoned segments, purges arenas), the render thread and every Bevy pool thread
//!   `mi_collect(false)`, rayon's threads too (`spawn_broadcast`, never blocking the frame).
//! - **Large blocks** ([`configure_large_blocks`], rc163-mem2, default on, `OPENHL_MEM_LARGE_BLOCKS=0`
//!   = off): blocks of 80-512 KiB come from the system heap. The bundled mimalloc 3.3 packs them
//!   into 512 KiB and 4 MiB pages per thread and size class, and the page census ([`page_census`],
//!   `OPENHL_MEM_PAGES=1`) measured 2-3 GB held in such pages for ~1 GB in use. (In mimalloc 3 a
//!   full page is "abandoned" by design so any thread can free into it: the 35-39K abandoned pages
//!   of rc162's census were full pages, not pages of exited threads.)
//! - **RAM budgets** ([`ram_class`]): a 16 GB machine keeps its tier's preset with fewer warm tiers
//!   ([`super::tiers::TierKnobs::for_machine`]); 24 GB and up keep the tier's knobs.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use bevy::prelude::*;

#[cfg(not(feature = "system-alloc"))]
unsafe extern "C" {
    fn mi_collect(force: bool);
    fn mi_process_info(
        elapsed_msecs: *mut usize,
        user_msecs: *mut usize,
        system_msecs: *mut usize,
        current_rss: *mut usize,
        peak_rss: *mut usize,
        current_commit: *mut usize,
        peak_commit: *mut usize,
        page_faults: *mut usize,
    );
    fn mi_stats_print_out(out: Option<unsafe extern "C" fn(msg: *const std::os::raw::c_char, arg: *mut std::ffi::c_void)>, arg: *mut std::ffi::c_void);
}

const MIB: f64 = 1024.0 * 1024.0;

/// The process's working set and private (commit) bytes, from the OS (mimalloc's `mi_process_info`
/// reads `GetProcessMemoryInfo` on Windows: no new dependency). `None` with `--features system-alloc`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessMem {
    pub rss: u64,
    pub commit: u64,
    pub peak_rss: u64,
    pub peak_commit: u64,
}

#[cfg(not(feature = "system-alloc"))]
pub fn process_mem() -> Option<ProcessMem> {
    let (mut e, mut u, mut s, mut rss, mut prss, mut c, mut pc, mut pf) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    // SAFETY: plain out-pointers to locals.
    unsafe { mi_process_info(&mut e, &mut u, &mut s, &mut rss, &mut prss, &mut c, &mut pc, &mut pf) };
    Some(ProcessMem { rss: rss as u64, commit: c as u64, peak_rss: prss as u64, peak_commit: pc as u64 })
}

#[cfg(feature = "system-alloc")]
pub fn process_mem() -> Option<ProcessMem> {
    None
}

/// mimalloc's own committed bytes (`mi_stats_print_out`'s `committed:` current column).
#[cfg(not(feature = "system-alloc"))]
pub fn allocator_committed() -> Option<u64> {
    unsafe extern "C" fn sink(msg: *const std::os::raw::c_char, arg: *mut std::ffi::c_void) {
        // SAFETY: `arg` is the `String` below for the duration of the call; mimalloc passes a
        // NUL-terminated message.
        let (out, s) = unsafe { (&mut *(arg as *mut String), std::ffi::CStr::from_ptr(msg)) };
        out.push_str(&s.to_string_lossy());
    }
    let mut text = String::new();
    // SAFETY: `sink` only appends to `text`, which outlives the call.
    unsafe { mi_stats_print_out(Some(sink), &mut text as *mut String as *mut std::ffi::c_void) };
    parse_committed(&text)
}

#[cfg(feature = "system-alloc")]
pub fn allocator_committed() -> Option<u64> {
    None
}

/// `committed:` line of mimalloc's stats: peak, total, current (amounts as `1.2 GiB`, `512 B`).
fn parse_committed(text: &str) -> Option<u64> {
    // mimalloc 2.3 prints `%10s :` (`committed :`); older builds `committed:`.
    let line = text.lines().find(|l| l.trim_start().strip_prefix("committed").is_some_and(|r| r.trim_start().starts_with(':')))?;
    let rest = line.trim_start().strip_prefix("committed")?.trim_start().strip_prefix(':')?;
    let toks: Vec<&str> = rest.split_whitespace().collect();
    let mut amounts = vec![];
    let mut i = 0;
    while i < toks.len() && amounts.len() < 3 {
        let Ok(n) = toks[i].parse::<f64>() else { break };
        let unit = toks.get(i + 1).copied().unwrap_or("");
        let k = match unit {
            "KiB" => 1024.0,
            "MiB" => MIB,
            "GiB" => MIB * 1024.0,
            "B" => 1.0,
            _ => {
                amounts.push(n);
                i += 1;
                continue;
            }
        };
        amounts.push(n * k);
        i += 2;
    }
    amounts.get(2).map(|v| *v as u64)
}

#[cfg(not(feature = "system-alloc"))]
unsafe extern "C" {
    fn mi_option_set(option: std::os::raw::c_int, value: std::os::raw::c_long);
}
/// `mi_option_page_commit_on_demand` in the bundled mimalloc 3.3.2 (`mimalloc.h` `mi_option_e`,
/// counted from `show_errors` = 0; `purge_delay` = 15 as `hw::configure_allocator` uses).
#[cfg(not(feature = "system-alloc"))]
const MI_OPTION_PAGE_COMMIT_ON_DEMAND: std::os::raw::c_int = 40;

/// `OPENHL_MEM_COMMIT_ON_DEMAND=1` (dev, off by default): mimalloc commits a page's memory as its
/// blocks are first handed out, not the whole page at once. Lowers private bytes (commit), not
/// the working set (an untouched page is not resident either way).
///
/// rc163-mem2 correction: rc162 set option 3 here as `mi_option_eager_commit = 0`. The bundled
/// mimalloc is 3.3.2 (`libmimalloc-sys` 0.1.49 builds `c_src/mimalloc/v3`), where option 3 is
/// `deprecated_eager_commit` and ignored, so that call did nothing and `OPENHL_MEM_EAGER_COMMIT`
/// has no effect; the saving rc162 measured with it was the trim's.
pub fn commit_on_demand_enabled() -> bool {
    std::env::var("OPENHL_MEM_COMMIT_ON_DEMAND").is_ok_and(|v| v.trim() == "1")
}

/// Called from `hw::configure_allocator` (first thing in `main`, before pages are allocated in
/// earnest).
pub fn configure_commit() {
    configure_large_blocks();
    #[cfg(not(feature = "system-alloc"))]
    if commit_on_demand_enabled() {
        // SAFETY: a process-wide allocator option (plain C call, no pointers).
        unsafe { mi_option_set(MI_OPTION_PAGE_COMMIT_ON_DEMAND, 1) };
    }
}

/// Default block sizes sent to the system heap ([`configure_large_blocks`]): the sizes mimalloc
/// puts in 4 MiB pages (the first step below; verified over the full route). The second step,
/// `OPENHL_MEM_LARGE_BLOCKS=16-512`, was measured on the castle tour only and is not the default.
/// From 81 921 bytes up to
/// mimalloc 3.3's 4 MiB-page limit (`MI_LARGE_MAX_OBJ_SIZE`, 512 KiB; larger blocks already get a
/// page of their own). Two measured steps (rc163-mem2):
/// - the sizes mimalloc puts in 4 MiB pages (requests of 81 921 bytes and up: its size classes
///   step by an eighth, 65 536, 73 728, 81 920, 90 112 ..., and a class goes to a 512 KiB page up
///   to `MI_MEDIUM_MAX_OBJ_SIZE`, 86 698 bytes) held 2.8-3.1 GB for 1.0-1.1 GB in use;
/// - the 512 KiB pages below them (10-82 KiB blocks) held 1.6 GB for 1.2 GB in use.
/// 16 KiB is where the system heap stops using its own small-block buckets (the low-fragmentation
/// heap ends at 16 368 bytes), which have slack of their own.
pub const LARGE_MIN_DEFAULT: usize = 81_921;
pub const LARGE_MAX_DEFAULT: usize = 512 * 1024;

/// The byte range `OPENHL_MEM_LARGE_BLOCKS` asks for: unset = the default range, `0` = none (the
/// rc162 behaviour), `<min>-<max>` in KiB = that range (dev).
pub fn large_block_range(v: Option<&str>) -> Option<(usize, usize)> {
    match v.map(str::trim) {
        None | Some("") | Some("1") => Some((LARGE_MIN_DEFAULT, LARGE_MAX_DEFAULT)),
        Some("0") => None,
        Some(r) => {
            let (a, b) = r.split_once('-')?;
            let (a, b) = (a.trim().parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?);
            (a > 0 && b >= a).then(|| (a * 1024, b * 1024))
        }
    }
}

/// rc163-mem2: blocks of 80-512 KiB by default (mesh buffers, texture mips, tier tables) go to the system
/// heap. mimalloc 3.3 packs them into 512 KiB and 4 MiB pages, one set per thread and size
/// class, and a page stays committed while any block in it lives: the page census measured GBs
/// held in pages at most a quarter used. The system heap gives such a block back on its own.
/// `OPENHL_MEM_LARGE_BLOCKS=0` = off. Called from `hw::configure_allocator`, first thing in `main`.
pub fn configure_large_blocks() {
    #[cfg(not(feature = "system-alloc"))]
    if let Some((min, max)) = large_block_range(std::env::var("OPENHL_MEM_LARGE_BLOCKS").ok().as_deref()) {
        // The source of the routed blocks first (it must never change once one is out).
        crate::LARGE_VIRTUAL.store(large_virtual_enabled(), Relaxed);
        crate::LARGE_CACHE_ON.store(std::env::var("OPENHL_MEM_LARGE_CACHE").map_or(true, |v| v.trim() != "0"), Relaxed);
        // Max first: a block is only routed once both bounds admit it.
        crate::LARGE_MAX.store(max, Relaxed);
        crate::LARGE_MIN.store(min, Relaxed);
    }
}

/// rc164-mem3, default on (`OPENHL_MEM_LARGE_VIRTUAL=0` = the process heap, rc163): each routed
/// block is its own `VirtualAlloc` and goes back to the OS when freed. The process heap did not
/// give back what these blocks freed: over one lap of the standard route its committed bytes rose
/// by 280 MiB with nothing more allocated in it (run a3-before: 907 -> 1187 MiB committed, 815 ->
/// 806 allocated, at the same stop), a third of the lap-over-lap working-set growth. A block
/// costs two system calls and its pages are faulted in fresh, so the range stays at 80 KiB and up
/// (a few thousand live blocks).
pub fn large_virtual_enabled() -> bool {
    cfg!(windows) && std::env::var("OPENHL_MEM_LARGE_VIRTUAL").map_or(true, |v| v.trim() != "0")
}

/// `OPENHL_MEM_TRIM=0`: no periodic allocator trim (the rc161 behaviour).
pub fn trim_enabled() -> bool {
    std::env::var("OPENHL_MEM_TRIM").map_or(true, |v| v.trim() != "0")
}

/// Seconds between trims (`OPENHL_MEM_TRIM_S`, default 5).
pub const TRIM_S: f32 = 5.0;

fn trim_every_s() -> f32 {
    std::env::var("OPENHL_MEM_TRIM_S").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s >= 1.0).unwrap_or(TRIM_S)
}

/// `OPENHL_MEM_LEDGER=<s>`: ledger period (dev; 0 / unset = off).
pub fn ledger_every_s() -> Option<f32> {
    std::env::var("OPENHL_MEM_LEDGER").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s > 0.0)
}

/// Bytes the last trims gave back (working set, commit) and their main-thread time (µs), for the
/// ledger and the log.
static TRIM_RSS_FREED: AtomicU64 = AtomicU64::new(0);
static TRIM_COMMIT_FREED: AtomicU64 = AtomicU64::new(0);
static TRIM_US: AtomicU64 = AtomicU64::new(0);
static TRIMS: AtomicU64 = AtomicU64::new(0);

/// One allocator collection on the calling thread (`force`: also reclaim abandoned segments and
/// purge the arenas; only meaningful on the main thread).
#[inline]
pub fn collect_here(force: bool) {
    #[cfg(not(feature = "system-alloc"))]
    // SAFETY: plain C call; mimalloc collects the calling thread's heap.
    unsafe {
        mi_collect(force)
    };
    #[cfg(feature = "system-alloc")]
    let _ = force;
}

/// Asks every worker thread to collect its own heap (non-blocking): rayon's global pool by
/// broadcast, the Bevy pools by one small task per thread (work stealing spreads them; a thread
/// missed this round is caught by a later one).
fn collect_workers() {
    rayon::spawn_broadcast(|_| collect_here(false));
    use bevy::tasks::{AsyncComputeTaskPool, ComputeTaskPool, IoTaskPool};
    if let Some(p) = IoTaskPool::try_get() {
        for _ in 0..p.thread_num() {
            p.spawn(async { collect_here(false) }).detach();
        }
    }
    if let Some(p) = AsyncComputeTaskPool::try_get() {
        for _ in 0..p.thread_num() {
            p.spawn(async { collect_here(false) }).detach();
        }
    }
    if let Some(p) = ComputeTaskPool::try_get() {
        for _ in 0..p.thread_num() {
            p.spawn(async { collect_here(false) }).detach();
        }
    }
}

/// Main-thread trim (exclusive: runs on the main thread). The workers' collections were asked for
/// on the previous pass, so the forced collection here reclaims what they released meanwhile.
fn trim_main(world: &mut World, mut next: Local<f32>, mut logged: Local<f32>) {
    let now = world.resource::<Time<Real>>().elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + trim_every_s();
    let before = process_mem();
    let t0 = std::time::Instant::now();
    // rc164-mem3: routed blocks waiting for reuse go back to the OS first.
    crate::CountingAlloc::flush_large_cache();
    collect_here(true);
    let us = t0.elapsed().as_micros() as u64;
    collect_workers();
    let after = process_mem();
    if let (Some(b), Some(a)) = (before, after) {
        TRIM_RSS_FREED.fetch_add(b.rss.saturating_sub(a.rss), Relaxed);
        TRIM_COMMIT_FREED.fetch_add(b.commit.saturating_sub(a.commit), Relaxed);
    }
    TRIM_US.fetch_max(us, Relaxed);
    TRIMS.fetch_add(1, Relaxed);
    if now - *logged >= 60.0 {
        *logged = now;
        info!(
            "mem trim: {} passes, {:.0} MiB working set / {:.0} MiB commit returned by the main-thread collections so far (worst {:.1} ms); OPENHL_MEM_TRIM=0 = off",
            TRIMS.load(Relaxed),
            TRIM_RSS_FREED.load(Relaxed) as f64 / MIB,
            TRIM_COMMIT_FREED.load(Relaxed) as f64 / MIB,
            TRIM_US.load(Relaxed) as f64 / 1000.0
        );
    }
}

/// Render-thread trim (exclusive in the render app: runs on the render thread).
fn trim_render(mut next: Local<Option<std::time::Instant>>) {
    let now = std::time::Instant::now();
    if next.is_some_and(|n| now < n) {
        return;
    }
    *next = Some(now + std::time::Duration::from_secs_f32(trim_every_s()));
    collect_here(false);
}

fn trim_render_exclusive(_world: &mut World, next: Local<Option<std::time::Instant>>) {
    trim_render(next);
}

/// Total RAM (MiB) → the RAM class the budgets use. `OPENHL_HW_RAM_MIB` pretends (test only; the
/// detector reads it, `detect.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RamClass {
    /// Under 11.5 GB (8 GB machines): the Very Low tier already.
    Tiny,
    /// 11.5-15 GB (12 GB machines): the Low tier already.
    Small,
    /// 15-23 GB: 16 GB machines (Windows reports 15.4-15.9 GiB). The memory-heavy knobs come from
    /// [`super::tiers::TierKnobs::for_machine`].
    Sixteen,
    /// 23 GB and up: the tier's own knobs (what a 32 GB machine looks like is unchanged).
    Roomy,
}

pub fn ram_class(ram_mib: f32) -> RamClass {
    const GIB: f32 = 1024.0;
    if ram_mib <= 0.0 {
        RamClass::Roomy // unknown: keep the tier's knobs
    } else if ram_mib < 11.5 * GIB {
        RamClass::Tiny
    } else if ram_mib < 15.0 * GIB {
        RamClass::Small
    } else if ram_mib < 23.0 * GIB {
        RamClass::Sixteen
    } else {
        RamClass::Roomy
    }
}

/// 1.0.3: the class from what the game can really use: total RAM, and what other programs left
/// free at launch (`free_mib`, 0 = unknown). A 32 GB machine with 8 GB free budgets like a 16 GB
/// one; the 1.0.2 reporter's 15.3 GB laptop with 6.2 GB free is [`RamClass::Sixteen`] either way.
pub fn usable_ram_class(ram_mib: f32, free_mib: f32) -> RamClass {
    const GIB: f32 = 1024.0;
    let by_free = if free_mib <= 0.0 {
        RamClass::Roomy
    } else if free_mib < 4.0 * GIB {
        RamClass::Tiny
    } else if free_mib < 6.0 * GIB {
        RamClass::Small
    } else if free_mib < 12.0 * GIB {
        RamClass::Sixteen
    } else {
        RamClass::Roomy
    };
    ram_class(ram_mib).min(by_free)
}

/// `OPENHL_HW_RAM_BUDGETS=0`: the RAM class does not touch the budgets (the rc161 behaviour).
pub fn ram_budgets_enabled() -> bool {
    std::env::var("OPENHL_HW_RAM_BUDGETS").map_or(true, |v| v.trim() != "0")
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Bytes of one collision shape's own data (trimesh vertices + triangles + its BVH, roughly; other
/// shapes a few hundred bytes), compound parts included.
fn shape_bytes(s: &dyn avian3d::parry::shape::Shape) -> usize {
    use avian3d::parry::shape::TypedShape;
    match s.as_typed_shape() {
        TypedShape::TriMesh(t) => t.heap_memory_size(),
        TypedShape::ConvexPolyhedron(c) => c.points().len() * 12 + c.faces().len() * 48 + c.edges().len() * 48,
        TypedShape::Compound(c) => c.shapes().iter().map(|(_, s)| shape_bytes(&**s)).sum::<usize>() + c.shapes().len() * 64,
                _ => 64,
    }
}

fn ledger(world: &mut World, mut next: Local<f32>, mut colliders: Local<Option<QueryState<&'static avian3d::prelude::Collider>>>, mut feet: Local<Option<QueryState<&'static GlobalTransform, With<crate::camera::LocalPlayer>>>>) {
    let Some(every) = ledger_every_s() else { return };
    let now = world.resource::<Time<Real>>().elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + every;
    let t0 = std::time::Instant::now();
    let pm = process_mem().unwrap_or_default();
    let alloc = allocator_committed().unwrap_or(0);
    let heap = crate::HEAP_LIVE.load(Relaxed).max(0) as u64;
    let (mut meshes, mut mesh_cpu, mut mesh_kept) = (0usize, 0usize, 0usize);
    if let Some(a) = world.get_resource::<Assets<Mesh>>() {
        for (_, m) in a.iter() {
            meshes += 1;
            let b = crate::render::ramcensus::mesh_cpu_bytes(m);
            if b > 0 {
                mesh_kept += 1;
                mesh_cpu += b;
            }
        }
    }
    let (mut images, mut image_cpu, mut image_kept) = (0usize, 0usize, 0usize);
    if let Some(a) = world.get_resource::<Assets<Image>>() {
        for (_, i) in a.iter() {
            images += 1;
            if let Some(d) = &i.data {
                image_kept += 1;
                image_cpu += d.len();
            }
        }
    }
    let mats = world.get_resource::<Assets<StandardMaterial>>().map_or(0, |a| a.len());
    let clips = world.get_resource::<Assets<AnimationClip>>().map_or(0, |a| a.len());
    let gltfs = world.get_resource::<Assets<bevy::gltf::Gltf>>().map_or(0, |a| a.len());
    // glTF sub-assets (rc163-mem2): every one has its own handle, path and asset-server record.
    let gltf_nodes = world.get_resource::<Assets<bevy::gltf::GltfNode>>().map_or(0, |a| a.len());
    let gltf_meshes = world.get_resource::<Assets<bevy::gltf::GltfMesh>>().map_or(0, |a| a.len());
    let gltf_mats = world.get_resource::<Assets<bevy::gltf::GltfMaterial>>().map_or(0, |a| a.len());
    let scenes = world.get_resource::<Assets<bevy::world_serialization::WorldAsset>>().map_or(0, |a| a.len());
    let (mut shapes, mut shape_b, mut collider_n) = (0usize, 0usize, 0usize);
    {
        let q = colliders.get_or_insert_with(|| world.query::<&avian3d::prelude::Collider>());
        let mut seen = std::collections::HashSet::new();
        for c in q.iter(world) {
            collider_n += 1;
            for s in [c.shape(), c.shape_scaled()] {
                let p = std::sync::Arc::as_ptr(&s.0) as *const () as usize;
                if seen.insert(p) {
                    shapes += 1;
                    shape_b += shape_bytes(&*s.0);
                }
            }
        }
    }
    let at = {
        let q = feet.get_or_insert_with(|| world.query_filtered::<&GlobalTransform, With<crate::camera::LocalPlayer>>());
        q.iter(world).next().map(|t| t.translation())
    };
    // ECS: each table's rows times its components' sizes (column capacity, i.e. what is allocated).
    let mut ecs = 0usize;
    for a in world.archetypes().iter() {
        let row: usize = a.components().iter().filter_map(|id| world.components().get_info(*id)).map(|i| i.layout().size()).sum();
        ecs += row * a.len() as usize;
    }
    let tables = world.storages().tables.len();
    let (mut tiers_live, mut tiers_warm) = (0usize, 0usize);
    if let Some(t) = world.get_resource::<crate::world::tier::Tiers>() {
        tiers_live = t.iter().count();
        tiers_warm = t.warm_keys().count();
    }
    let world_name = world.get_resource::<crate::dungeons::travel::CurrentWorld>().map(|w| format!("{w:?}")).unwrap_or_default();
    let m = |b: usize| b as f64 / MIB;
    info!(
        "mem ledger t={now:.0}s at {} {world_name}: working set {:.0} MiB, private {:.0} MiB (peak {:.0} / {:.0}), allocator committed {:.0} MiB, live heap {:.0} MiB ({:.0} MiB in {} system-heap blocks) | mesh data kept {:.0} MiB in {mesh_kept} of {meshes} meshes | image data kept {:.0} MiB in {image_kept} of {images} images | collision shapes {:.0} MiB in {shapes} ({collider_n} colliders) | ECS rows {:.0} MiB in {} entities, {tables} tables | assets: {mats} standard materials, {clips} clips, {gltfs} glTF | tiers {tiers_live} live, {tiers_warm} warm | trims {} returned {:.0} MiB ws | glTF parts: {gltf_nodes} nodes, {gltf_meshes} meshes, {gltf_mats} materials, {scenes} scenes | ledger {:.1} ms",
        at.map_or("?".to_owned(), |p| format!("({:.0}, {:.0}, {:.0})", p.x, p.y, p.z)),
        m(pm.rss as usize),
        m(pm.commit as usize),
        m(pm.peak_rss as usize),
        m(pm.peak_commit as usize),
        m(alloc as usize),
        m(heap as usize),
        crate::LARGE_LIVE.load(Relaxed).max(0) as f64 / MIB,
        crate::LARGE_BLOCKS.load(Relaxed).max(0),
        m(mesh_cpu),
        m(image_cpu),
        m(shape_b),
        m(ecs),
        world.entities().len(),
        TRIMS.load(Relaxed),
        TRIM_RSS_FREED.load(Relaxed) as f64 / MIB,
        t0.elapsed().as_secs_f64() * 1000.0
    );
    if page_census_enabled() {
        let t1 = std::time::Instant::now();
        let c = page_census();
        info!("mem pages t={now:.0}s: {} | {:.1} ms", page_census_line(&c), t1.elapsed().as_secs_f64() * 1000.0);
    }
    // rc164-mem3 (dev, `OPENHL_MEM_VMMAP`): the address-space census, on its own thread.
    super::vmmap::spawn_log(now);
    if super::vmmap::level() > 0 {
        let t2 = std::time::Instant::now();
        let line = super::vmmap::table_census(world, 12);
        info!("mem tables t={now:.0}s: {line} | {:.1} ms", t2.elapsed().as_secs_f64() * 1000.0);
        info!(
            "mem large t={now:.0}s: {} routed blocks allocated so far, {} of them reused from the cache ({}), {:.0} MiB live in {}",
            crate::LARGE_ALLOCS.load(Relaxed),
            crate::LARGE_CACHE_HITS.load(Relaxed),
            if crate::LARGE_VIRTUAL.load(Relaxed) { "one VirtualAlloc each" } else { "process heap" },
            crate::LARGE_LIVE.load(Relaxed).max(0) as f64 / MIB,
            crate::LARGE_BLOCKS.load(Relaxed).max(0)
        );
    }
}

// ---------------------------------------------------------------------------
// Page census (rc163-mem2): where the allocator's committed bytes sit
// ---------------------------------------------------------------------------

#[cfg(not(feature = "system-alloc"))]
#[repr(C)]
struct MiHeapArea {
    blocks: *mut std::ffi::c_void,
    reserved: usize,
    committed: usize,
    used: usize,
    block_size: usize,
    full_block_size: usize,
    reserved1: *mut std::ffi::c_void,
}

#[cfg(not(feature = "system-alloc"))]
unsafe extern "C" {
    fn mi_heap_main() -> *mut std::ffi::c_void;
    fn mi_heap_visit_blocks(
        heap: *mut std::ffi::c_void,
        visit_blocks: bool,
        visitor: unsafe extern "C" fn(*const std::ffi::c_void, *const MiHeapArea, *mut std::ffi::c_void, usize, *mut std::ffi::c_void) -> bool,
        arg: *mut std::ffi::c_void,
    ) -> bool;
}

/// One block-size class of the page census. Bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageClass {
    pub pages: usize,
    /// Address space of the pages' block areas (a mimalloc page is committed whole).
    pub reserved: usize,
    /// Blocks in use times the block size.
    pub used: usize,
    /// Blocks in use (rc164-mem3).
    pub blocks: usize,
    /// Pages at most a quarter used, and their block areas.
    pub sparse_pages: usize,
    pub sparse_reserved: usize,
    pub sparse_used: usize,
}

/// Upper block sizes of the census classes: the bundled mimalloc 3.3 puts blocks up to 10 KiB in
/// 64 KiB pages, up to ~84 KiB in 512 KiB pages, up to 512 KiB in 4 MiB pages and anything larger
/// in a page of its own (`types.h` `MI_SMALL/MEDIUM/LARGE_MAX_OBJ_SIZE`).
pub const PAGE_CLASS_MAX: [usize; 6] = [1024, 10240, 86698, 512 * 1024, 4 * 1024 * 1024, usize::MAX];
pub const PAGE_CLASS_NAME: [&str; 6] = ["<=1K (64K pages)", "<=10K (64K pages)", "<=84K (512K pages)", "<=512K (4M pages)", "<=4M (own page)", ">4M (own page)"];

pub fn page_class(block_size: usize) -> usize {
    PAGE_CLASS_MAX.iter().position(|m| block_size <= *m).unwrap_or(PAGE_CLASS_MAX.len() - 1)
}

/// Adds one page (block area `reserved` bytes, `used` blocks of `block_size`) to the census.
pub fn page_census_add(c: &mut [PageClass; 6], reserved: usize, used: usize, block_size: usize) {
    let k = &mut c[page_class(block_size)];
    let used_b = used.saturating_mul(block_size).min(reserved.max(block_size));
    k.pages += 1;
    k.reserved += reserved;
    k.used += used_b;
    k.blocks += used;
    if used_b * 4 <= reserved {
        k.sparse_pages += 1;
        k.sparse_reserved += reserved;
        k.sparse_used += used_b;
    }
}

/// `OPENHL_MEM_PAGES=1` (dev, with the ledger): every ledger line is followed by a `mem pages:`
/// line, the allocator's pages by block-size class (pages, MiB held, MiB in use, and the pages at
/// most a quarter used). Reads page headers while other threads allocate (mimalloc's visitor
/// assumes a quiet heap), so the numbers are approximate and it is not on by default.
pub fn page_census_enabled() -> bool {
    std::env::var("OPENHL_MEM_PAGES").is_ok_and(|v| v.trim() == "1")
}

#[cfg(not(feature = "system-alloc"))]
pub fn page_census() -> [PageClass; 6] {
    unsafe extern "C" fn visit(_heap: *const std::ffi::c_void, area: *const MiHeapArea, _block: *mut std::ffi::c_void, _bs: usize, arg: *mut std::ffi::c_void) -> bool {
        // SAFETY: `arg` is the array below for the duration of the visit; `area` is mimalloc's
        // stack copy of one page's numbers.
        let (c, a) = unsafe { (&mut *(arg as *mut [PageClass; 6]), &*area) };
        page_census_add(c, a.reserved, a.used, a.full_block_size.max(1));
        true
    }
    let mut c = [PageClass::default(); 6];
    // SAFETY: areas only (`visit_blocks = false`): reads each page's header, writes nothing.
    unsafe { mi_heap_visit_blocks(mi_heap_main(), false, visit, &mut c as *mut [PageClass; 6] as *mut std::ffi::c_void) };
    c
}

#[cfg(feature = "system-alloc")]
pub fn page_census() -> [PageClass; 6] {
    [PageClass::default(); 6]
}

fn page_census_line(c: &[PageClass; 6]) -> String {
    let m = |b: usize| b as f64 / MIB;
    let mut out = String::new();
    let (mut r, mut u) = (0, 0);
    for (k, name) in c.iter().zip(PAGE_CLASS_NAME) {
        r += k.reserved;
        u += k.used;
        out.push_str(&format!(" | {name}: {} pages {:.0} MiB held, {:.0} in use; sparse {} pages {:.0} held, {:.0} in use; {} blocks", k.pages, m(k.reserved), m(k.used), k.sparse_pages, m(k.sparse_reserved), m(k.sparse_used), k.blocks));
    }
    format!("total {:.0} MiB held, {:.0} in use{out}", m(r), m(u))
}

/// The render world's ECS tables (dev, with the vmmap census), every ledger period.
fn render_tables(world: &mut World, mut next: Local<Option<std::time::Instant>>) {
    let Some(every) = ledger_every_s() else { return };
    let now = std::time::Instant::now();
    if next.is_some_and(|n| now < n) {
        return;
    }
    *next = Some(now + std::time::Duration::from_secs_f32(every));
    info!("mem tables (render world): {}", super::vmmap::table_census(world, 8));
}

/// The watchdog's low-memory request (`safety::shed_requests`, once per low-memory episode): the
/// warm tiers go and the allocator gives back what it holds free, before any exit is considered.
/// (The governor steps the quality down alongside.)
fn shed(world: &mut World, mut seen: Local<u32>) {
    let n = crate::safety::shed_requests();
    if n == *seen {
        return;
    }
    *seen = n;
    let before = process_mem().unwrap_or_default();
    let warm = world.get_resource_mut::<crate::world::tier::Tiers>().map_or(0, |mut t| t.drop_warm());
    crate::CountingAlloc::flush_large_cache();
    collect_here(true);
    collect_workers();
    let after = process_mem().unwrap_or_default();
    warn!("mem shed: low system memory: {warm} warm tiers dropped, allocator trimmed (private {:.0} -> {:.0} MiB)", before.commit as f64 / MIB, after.commit as f64 / MIB);
}

/// Adds the ledger and the trim (called from the hardware plugin).
pub fn add_systems(app: &mut App) {
    super::vkpool::add_systems(app);
    app.add_systems(Last, shed);
    if ledger_every_s().is_some() {
        app.add_systems(Last, ledger);
        if super::vmmap::level() > 0
            && let Some(r) = app.get_sub_app_mut(bevy::render::RenderApp)
        {
            r.add_systems(bevy::render::Render, (super::vmmap::wgpu_report, render_tables).in_set(bevy::render::RenderSystems::Cleanup));
        }
    }
    if trim_enabled() {
        app.add_systems(Last, trim_main);
        if let Some(r) = app.get_sub_app_mut(bevy::render::RenderApp) {
            r.add_systems(bevy::render::Render, trim_render_exclusive.in_set(bevy::render::RenderSystems::Cleanup));
        }
        info!("mem: allocator trim every {:.0} s (main, render and worker threads; OPENHL_MEM_TRIM=0 = off)", trim_every_s());
    } else {
        info!("mem: allocator trim off (OPENHL_MEM_TRIM=0)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_line_parses() {
        let s = "heap stats:     peak       total     current       block      total#\n  reserved:     9.1 GiB    9.1 GiB    8.0 GiB\n committed:     7.5 GiB   40.2 GiB    6.2 GiB\n  reset:       0      \n";
        let c = parse_committed(s).unwrap();
        assert!((c as f64 / (MIB * 1024.0) - 6.2).abs() < 0.01, "{c}");
        assert_eq!(parse_committed("committed:   512 B   1.0 KiB   300 B"), Some(300));
        // The bundled 2.3.2's layout (rc162 census line).
        let c = parse_committed(" committed :    9.7 GiB  204.7 GiB    9.4 GiB  
").unwrap();
        assert!((c as f64 / (MIB * 1024.0) - 9.4).abs() < 0.01, "{c}");
        assert_eq!(parse_committed("nothing here"), None);
    }

    #[test]
    fn process_mem_reads_this_process() {
        if let Some(p) = process_mem() {
            assert!(p.rss > 0 && p.commit > 0, "{p:?}");
        }
        collect_here(false);
    }

    /// 16 GB machines report 15.4-15.9 GiB; 32 GB 31.x; 8 GB 7.x.
    #[test]
    fn ram_classes_by_reported_total() {
        let gib = |g: f32| g * 1024.0;
        assert_eq!(ram_class(gib(7.8)), RamClass::Tiny);
        assert_eq!(ram_class(gib(11.9)), RamClass::Small);
        assert_eq!(ram_class(gib(15.4)), RamClass::Sixteen);
        assert_eq!(ram_class(gib(15.9)), RamClass::Sixteen);
        assert_eq!(ram_class(gib(16.0)), RamClass::Sixteen);
        assert_eq!(ram_class(gib(23.9)), RamClass::Roomy);
        assert_eq!(ram_class(gib(31.8)), RamClass::Roomy);
        assert_eq!(ram_class(gib(63.7)), RamClass::Roomy);
        assert_eq!(ram_class(0.0), RamClass::Roomy);
    }

    /// 1.0.3: free RAM at launch can only lower the class.
    #[test]
    fn usable_class_takes_free_ram_into_account() {
        let gib = |g: f32| g * 1024.0;
        assert_eq!(usable_ram_class(gib(15.3), gib(6.2)), RamClass::Sixteen);
        assert_eq!(usable_ram_class(gib(15.3), gib(4.5)), RamClass::Small);
        assert_eq!(usable_ram_class(gib(31.8), gib(8.0)), RamClass::Sixteen);
        assert_eq!(usable_ram_class(gib(63.7), gib(30.0)), RamClass::Roomy);
        assert_eq!(usable_ram_class(gib(63.7), 0.0), RamClass::Roomy);
        assert_eq!(usable_ram_class(gib(7.8), gib(3.0)), RamClass::Tiny);
    }

    #[test]
    fn large_block_range_parses() {
        assert_eq!(large_block_range(None), Some((LARGE_MIN_DEFAULT, LARGE_MAX_DEFAULT)));
        assert_eq!(large_block_range(Some("1")), Some((LARGE_MIN_DEFAULT, LARGE_MAX_DEFAULT)));
        assert_eq!(large_block_range(Some("0")), None);
        assert_eq!(large_block_range(Some("16-512")), Some((16 * 1024, 512 * 1024)));
        assert_eq!(large_block_range(Some("512-16")), None);
        assert_eq!(large_block_range(Some("junk")), None);
    }

    /// Blocks move between mimalloc and the system heap as they grow and shrink through the
    /// range, keep their bytes, and free to the heap they came from.
    #[test]
    fn large_blocks_route_and_survive_realloc() {
        // A block allocated before the range is set is still freed correctly afterwards.
        let early = vec![7u8; 200_000];
        // (The default source, as `configure_large_blocks` sets it: before the range, once.)
        crate::LARGE_VIRTUAL.store(cfg!(windows), Relaxed);
        crate::LARGE_CACHE_ON.store(true, Relaxed);
        crate::LARGE_MAX.store(LARGE_MAX_DEFAULT, Relaxed);
        crate::LARGE_MIN.store(LARGE_MIN_DEFAULT, Relaxed);
        drop(early);
        let mut v: Vec<u8> = Vec::new();
        for i in 0..1_200_000u32 {
            v.push((i % 251) as u8); // grows through the small, routed and own-page sizes
        }
        v.truncate(300_000);
        v.shrink_to_fit(); // back into the routed range
        v.truncate(1000);
        v.shrink_to_fit(); // and out below it
        assert!(v.iter().enumerate().all(|(i, b)| *b == (i as u32 % 251) as u8));
        let z = vec![0u8; 100_000]; // alloc_zeroed through the route
        assert!(z.iter().all(|b| *b == 0));
        drop(z);
        // Routed blocks are page-aligned when they are the OS's. (The live-block counter is
        // process-wide and other tests free routed blocks in parallel, so it is not asserted.)
        let held: Vec<Vec<u8>> = (0..8).map(|i| vec![i as u8; 90_000 + i * 4096]).collect();
        if cfg!(windows) {
            assert!(held.iter().all(|v| v.as_ptr() as usize % 4096 == 0));
        }
        assert!(held.iter().enumerate().all(|(i, v)| v.iter().all(|b| *b == i as u8)));
        // A block whose alignment is above a page stays with mimalloc and frees there.
        let l = std::alloc::Layout::from_size_align(100_000, 8192).unwrap();
        // SAFETY: a non-zero-size layout; freed with the same layout.
        unsafe {
            let p = std::alloc::alloc(l);
            assert!(!p.is_null() && p as usize % 8192 == 0);
            p.write_bytes(3, 100_000);
            std::alloc::dealloc(p, l);
        }
        drop(held);
        // Freed blocks are reused by the next requests of their class (zeroed when asked), and
        // the flush gives the cached ones back.
        if cfg!(windows) {
            let hits = crate::LARGE_CACHE_HITS.load(Relaxed);
            for i in 0..64u8 {
                let v = vec![i | 1; 200_000];
                assert!(v.iter().all(|b| *b == i | 1));
                drop(v);
                let z = vec![0u8; 200_000];
                assert!(z.iter().all(|b| *b == 0), "a reused block is zeroed for alloc_zeroed");
            }
            assert!(crate::LARGE_CACHE_HITS.load(Relaxed) > hits, "freed blocks were reused");
            let keep = vec![5u8; 300_000];
            drop(vec![6u8; 300_000]);
            crate::CountingAlloc::flush_large_cache();
            assert!(keep.iter().all(|b| *b == 5), "the flush never touches a live block");
        }
        // The range stays on for the rest of the test process: other tests' blocks allocated
        // meanwhile must still be freed to the system heap.
    }

    #[test]
    fn page_census_classes_and_sparse_pages() {
        assert_eq!(page_class(64), 0);
        assert_eq!(page_class(1024), 0);
        assert_eq!(page_class(1025), 1);
        assert_eq!(page_class(10240), 1);
        assert_eq!(page_class(40_000), 2);
        assert_eq!(page_class(100_000), 3);
        assert_eq!(page_class(600_000), 4);
        assert_eq!(page_class(64 << 20), 5);
        let mut c = [PageClass::default(); 6];
        // A 4 MiB page holding one 100 KiB block is sparse; a full one is not.
        page_census_add(&mut c, 4 << 20, 1, 102_400);
        page_census_add(&mut c, 4 << 20, 40, 102_400);
        assert_eq!(c[3].pages, 2);
        assert_eq!(c[3].sparse_pages, 1);
        assert_eq!(c[3].sparse_used, 102_400);
        assert_eq!(c[3].used, 41 * 102_400);
        assert!(page_census_line(&c).contains("<=512K (4M pages): 2 pages 8 MiB held, 4 in use; sparse 1 pages 4 held, 0 in use; 41 blocks"));
        // The live allocator answers without crashing and sees this test's own heap.
        let keep = vec![0u8; 300_000];
        let live = page_census();
        if cfg!(not(feature = "system-alloc")) {
            assert!(live.iter().map(|k| k.pages).sum::<usize>() > 0);
        }
        drop(keep);
    }

    /// The ledger and trim systems initialise and run in a World (overlapping-query rule).
    #[test]
    fn ledger_and_trim_run_in_a_world() {
        // SAFETY (test): single-threaded env write before the systems read it.
        unsafe { std::env::set_var("OPENHL_MEM_LEDGER", "1") };
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default())).init_asset::<Mesh>().init_asset::<Image>();
        app.add_systems(Last, (ledger, trim_main));
        app.update();
        app.update();
    }
}
