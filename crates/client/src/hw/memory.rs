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
//! - **Budget, stages and the exit rule** (1.0.9, [`budget_for`], [`Stage`], [`ExitGuard`]): memory
//!   is shed in three stages above the watchdog's floor, and the `mem:` line ([`mem_line`]) says
//!   every minute what the process holds. docs/design/hardware-scaling.md §7.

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

/// Page faults of this process so far (soft and hard together; 0 when unknown). The `hitch:` line
/// prints the frame's share: a frozen frame with tens of thousands of them was waiting for memory.
pub fn page_faults() -> u64 {
    #[cfg(not(feature = "system-alloc"))]
    {
        let (mut e, mut u, mut s, mut rss, mut prss, mut c, mut pc, mut pf) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        // SAFETY: plain out-pointers to locals.
        unsafe { mi_process_info(&mut e, &mut u, &mut s, &mut rss, &mut prss, &mut c, &mut pc, &mut pf) };
        pf as u64
    }
    #[cfg(feature = "system-alloc")]
    0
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
/// Main-thread time (µs) of the trim that ran since the `hitch:` line last asked ([`take_trim_ms`]).
static TRIM_FRAME_US: AtomicU64 = AtomicU64::new(0);

/// The main-thread trim since the last call, in ms (0 = none ran).
pub fn take_trim_ms() -> f32 {
    TRIM_FRAME_US.swap(0, Relaxed) as f32 / 1000.0
}

/// A trim pass over this long (ms) is a stall the player sees: the next one waits longer.
pub const TRIM_SLOW_MS: f32 = 20.0;
/// The longest wait between trims (s) after slow passes.
pub const TRIM_MAX_S: f32 = 120.0;

/// Seconds to the next trim after a pass that took `ms`, given the wait before it (`every`) and
/// the base period. A slow pass doubles the wait (a collection that walks a heap Windows has
/// paged out stalled a 16 GB laptop for 1.8 s every 5 s, 1.0.10); quick ones halve it back.
pub fn next_trim_s(every: f32, ms: f32, base: f32) -> f32 {
    if ms > TRIM_SLOW_MS { (every * 2.0).min(TRIM_MAX_S.max(base)) } else { (every * 0.5).max(base) }
}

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
fn trim_main(world: &mut World, mut next: Local<f32>, mut logged: Local<f32>, mut every: Local<f32>) {
    let now = world.resource::<Time<Real>>().elapsed_secs();
    if now < *next {
        return;
    }
    let base = trim_every_s();
    if *every < base {
        *every = base;
    }
    let before = process_mem();
    let t0 = std::time::Instant::now();
    // rc164-mem3: routed blocks waiting for reuse go back to the OS first.
    crate::CountingAlloc::flush_large_cache();
    collect_here(true);
    let us = t0.elapsed().as_micros() as u64;
    collect_workers();
    TRIM_FRAME_US.store(us, Relaxed);
    let ms = us as f32 / 1000.0;
    let wait = next_trim_s(*every, ms, base);
    if ms > TRIM_SLOW_MS {
        warn!("mem trim: the main-thread collection took {ms:.0} ms; next one in {wait:.0} s instead of {:.0} s", *every);
    }
    *every = wait;
    *next = now + wait;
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

/// The CPU-side holders that can be counted directly (bytes): mesh and image data kept in the
/// main world after upload, and the collision shapes (each shared shape once).
#[derive(Default)]
struct Holders {
    meshes: usize,
    mesh_cpu: usize,
    mesh_kept: usize,
    images: usize,
    image_cpu: usize,
    image_kept: usize,
    shapes: usize,
    shape_b: usize,
    collider_n: usize,
}

type ColliderQuery = Option<QueryState<&'static avian3d::prelude::Collider>>;

/// ~2 ms in the castle (20k meshes, 8k images, 14k colliders).
fn holders(world: &mut World, colliders: &mut ColliderQuery) -> Holders {
    let mut h = Holders::default();
    if let Some(a) = world.get_resource::<Assets<Mesh>>() {
        for (_, m) in a.iter() {
            h.meshes += 1;
            let b = crate::render::ramcensus::mesh_cpu_bytes(m);
            if b > 0 {
                h.mesh_kept += 1;
                h.mesh_cpu += b;
            }
        }
    }
    if let Some(a) = world.get_resource::<Assets<Image>>() {
        for (_, i) in a.iter() {
            h.images += 1;
            if let Some(d) = &i.data {
                h.image_kept += 1;
                h.image_cpu += d.len();
            }
        }
    }
    let q = colliders.get_or_insert_with(|| world.query::<&avian3d::prelude::Collider>());
    let mut seen = std::collections::HashSet::new();
    for c in q.iter(world) {
        h.collider_n += 1;
        for s in [c.shape(), c.shape_scaled()] {
            let p = std::sync::Arc::as_ptr(&s.0) as *const () as usize;
            if seen.insert(p) {
                h.shapes += 1;
                h.shape_b += shape_bytes(&*s.0);
            }
        }
    }
    h
}

fn ledger(world: &mut World, mut next: Local<f32>, mut colliders: Local<ColliderQuery>, mut feet: Local<Option<QueryState<&'static GlobalTransform, With<crate::camera::LocalPlayer>>>>) {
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
    let Holders { meshes, mesh_cpu, mesh_kept, images, image_cpu, image_kept, shapes, shape_b, collider_n } = holders(world, &mut colliders);
    let mats = world.get_resource::<Assets<StandardMaterial>>().map_or(0, |a| a.len());
    let clips = world.get_resource::<Assets<AnimationClip>>().map_or(0, |a| a.len());
    let gltfs = world.get_resource::<Assets<bevy::gltf::Gltf>>().map_or(0, |a| a.len());
    // glTF sub-assets (rc163-mem2): every one has its own handle, path and asset-server record.
    let gltf_nodes = world.get_resource::<Assets<bevy::gltf::GltfNode>>().map_or(0, |a| a.len());
    let gltf_meshes = world.get_resource::<Assets<bevy::gltf::GltfMesh>>().map_or(0, |a| a.len());
    let gltf_mats = world.get_resource::<Assets<bevy::gltf::GltfMaterial>>().map_or(0, |a| a.len());
    let scenes = world.get_resource::<Assets<bevy::world_serialization::WorldAsset>>().map_or(0, |a| a.len());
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

// ---------------------------------------------------------------------------
// Memory budget, pressure stages and the exit rule (1.0.9)
// ---------------------------------------------------------------------------
//
// 1.0.8 field reports (a 15.3 GB laptop, 7 GB free at launch, Medium): the client's working set
// reached 5-6 GB in the castle, available RAM fell to the watchdog's floor, one shed returned
// 35-52 MiB (two warm tiers) and the game closed 2 s later while available RAM was rising.
//
// Now: a budget from the machine's RAM ([`budget_for`]) puts three lines above the watchdog's
// floor; the watchdog thread samples available RAM every second and holds a [`Stage`]
// ([`StageTracker`]); the main thread applies each stage's levers ([`apply_stage`]) and says so
// ([`note_applied`]); the exit ([`ExitGuard`]) waits for the last stage to have had time to work
// and never fires while available RAM is rising.

use crate::safety::MemSample;

/// How hard the game is shedding memory. Each stage keeps the levers of the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Stage {
    Normal = 0,
    /// Little on screen changes: warm tiers go and none are kept, detail tiers beyond 150 m are
    /// released to their proxies (the lever the VRAM guard already uses), texture loads halve,
    /// the allocator is trimmed at once.
    Ease = 1,
    /// Texture loads drop to a quarter and the oldest pages of the working set are handed back
    /// to Windows ([`shrink_working_set`]). If readings stay this short for 5 s after that, the
    /// governor steps the quality down.
    Tight = 2,
    /// Detail tiers are released beyond 100 m; one tier and one texture load at a time; the
    /// process's working set is handed back to Windows ([`trim_working_set`]: what the game is
    /// not using right now leaves RAM for the page file and comes back when touched, at the
    /// price of a stall), again every [`WS_TRIM_EVERY_S`] while that still helps
    /// ([`hand_back_helps`]).
    Critical = 3,
}

impl Stage {
    pub fn from_u8(v: u8) -> Stage {
        match v {
            0 => Stage::Normal,
            1 => Stage::Ease,
            2 => Stage::Tight,
            _ => Stage::Critical,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stage::Normal => "normal",
            Stage::Ease => "ease",
            Stage::Tight => "tight",
            Stage::Critical => "critical",
        }
    }

    /// Texture loads / uploads allowed, as a share of the tier's.
    pub fn texture_share(self) -> f32 {
        match self {
            Stage::Normal => 1.0,
            Stage::Ease => 0.5,
            Stage::Tight => 0.25,
            Stage::Critical => 0.0, // one at a time (`scaled_count` never goes under 1)
        }
    }

    /// Main-thread time (ms) a frame's texture uploads may take after its first one.
    pub fn upload_ms(self) -> f32 {
        match self {
            Stage::Normal => f32::INFINITY,
            Stage::Ease => 4.0,
            Stage::Tight => 2.0,
            Stage::Critical => 1.0,
        }
    }

    /// Multiplies the distance beyond which a detail tier is released to its proxy
    /// (`world::stream`, 150 m): 100 m at the last stage only. (A far tier's release gives little
    /// main memory back, and a line that moved with every stage reloaded the ring between the
    /// lines each time the stage changed.)
    pub fn far_tier_factor(self) -> f32 {
        match self {
            Stage::Critical => 2.0 / 3.0,
            _ => 1.0,
        }
    }
}

/// A tier count / byte budget under a stage's share, never under one.
pub fn scaled_count(n: usize, share: f32) -> usize {
    ((n as f32 * share).floor() as usize).max(1)
}

/// The lines (MB of available RAM) the stages start at, and what that leaves the client.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemBudget {
    pub total_mb: f64,
    pub free_launch_mb: f64,
    /// The watchdog's exit line (`safety::mem_floor_mb`).
    pub floor_mb: f64,
    pub critical_mb: f64,
    pub tight_mb: f64,
    pub ease_mb: f64,
    /// Working set the client can reach before [`Stage::Ease`] if nothing else on the PC grows:
    /// what was free at launch (plus what the client already held) minus the ease line.
    pub client_mb: f64,
}

/// The gap between two stage lines: a 32nd of total RAM, 384-1024 MB.
pub fn stage_step_mb(total_mb: f64) -> f64 {
    (total_mb / 32.0).clamp(384.0, 1024.0)
}

/// The budget of a machine with `total_mb` of RAM of which `free_launch_mb` were available when
/// the client (then holding `client_launch_mb`) started. The 1.0.8 laptop (15.3 GB, 7.0 GB
/// free, floor 1306): critical 1796, tight 2286, ease 2776, client 4.6 GB. A 64 GB PC (floor
/// 4096): 5120 / 6144 / 7168, so nothing changes while it has 7 GB available.
pub fn budget_for(total_mb: f64, free_launch_mb: f64, client_launch_mb: f64, floor_mb: f64) -> MemBudget {
    let step = stage_step_mb(total_mb);
    let ease_mb = floor_mb + 3.0 * step;
    MemBudget {
        total_mb,
        free_launch_mb,
        floor_mb,
        critical_mb: floor_mb + step,
        tight_mb: floor_mb + 2.0 * step,
        ease_mb,
        client_mb: (free_launch_mb + client_launch_mb - ease_mb).max(0.0),
    }
}

impl MemBudget {
    /// The stage a reading asks for (no hysteresis). Commit (RAM + page file) running out asks
    /// for the last stages too: under twice / three times `safety::COMMIT_FLOOR_MB` left.
    pub fn stage_for(&self, avail_mb: f64, commit_free_mb: Option<f64>) -> Stage {
        let by_avail = if avail_mb < self.critical_mb {
            Stage::Critical
        } else if avail_mb < self.tight_mb {
            Stage::Tight
        } else if avail_mb < self.ease_mb {
            Stage::Ease
        } else {
            Stage::Normal
        };
        let by_commit = match commit_free_mb {
            Some(c) if c < 2.0 * crate::safety::COMMIT_FLOOR_MB => Stage::Critical,
            Some(c) if c < 3.0 * crate::safety::COMMIT_FLOOR_MB => Stage::Tight,
            _ => Stage::Normal,
        };
        by_avail.max(by_commit)
    }

    /// The same, read `margin` lower: what a stage must clear before it is left.
    fn stage_to_leave(&self, s: MemSample) -> Stage {
        let m = stage_step_mb(self.total_mb);
        self.stage_for(s.avail_mb - m, s.commit_free_mb.map(|c| c - crate::safety::COMMIT_FLOOR_MB))
    }
}

/// Seconds a lower reading must hold before the stage steps down (one stage at a time): what a
/// stage released comes back when it ends and must not push the machine straight back.
pub const STAGE_CALM_S: u32 = 30;
/// The same for leaving [`Stage::Ease`]: its far tiers and warm tiers come back when it ends, and
/// a working set that was handed back grows again as it is used, so the first minutes after a
/// shed say little about what the machine can hold.
pub const EASE_CALM_S: u32 = 300;

/// The stage in force (pure; one [`Self::push`] per second). Up at once, as far as the reading
/// asks; down one stage after [`STAGE_CALM_S`] s ([`EASE_CALM_S`] out of ease) clear of the
/// current stage's line by a full step.
#[derive(Debug, Default)]
pub struct StageTracker {
    stage: Option<Stage>,
    asked: Stage,
    calm_s: u32,
}

impl StageTracker {
    pub fn stage(&self) -> Stage {
        self.stage.unwrap_or(Stage::Normal)
    }

    /// What the last reading alone asked for (the governor steps the quality down only while
    /// the reading itself stays short after a stage's levers).
    pub fn asked(&self) -> Stage {
        self.asked
    }

    pub fn push(&mut self, b: &MemBudget, s: MemSample) -> Stage {
        let now = self.stage();
        let asked = b.stage_for(s.avail_mb, s.commit_free_mb);
        self.asked = asked;
        if asked > now {
            self.stage = Some(asked);
            self.calm_s = 0;
        } else if now > Stage::Normal && b.stage_to_leave(s) < now {
            self.calm_s += 1;
            if self.calm_s >= if now == Stage::Ease { EASE_CALM_S } else { STAGE_CALM_S } {
                self.stage = Some(Stage::from_u8(now as u8 - 1));
                self.calm_s = 0;
            }
        } else {
            self.calm_s = 0;
        }
        self.stage()
    }
}

/// Low seconds in a row before the exit is considered, loading or playing (1.0.8 had 3 while
/// playing and 10 while loading: the same run survived 431 MB under one and closed at 1135 MB
/// under the other).
pub const EXIT_LOW_S: u32 = 10;
/// The last stage's levers must have been applied for this long first.
pub const EXIT_SETTLE_S: u32 = 8;
/// Low seconds after which the exit no longer waits for the levers or a rise.
pub const EXIT_HARD_S: u32 = 45;
/// Available RAM counts as rising when it is this much (MB) above the reading [`RISE_OVER_S`] s
/// ago (the oldest reading of the low spell in its first seconds).
pub const RISE_MB: f64 = 16.0;
pub const RISE_OVER_S: usize = 3;
/// Under this share of the floor the machine is thrashing: the exit waits [`EMERGENCY_S`] s only
/// (still never while available RAM is rising).
pub const EMERGENCY_SHARE: f64 = 1.0 / 3.0;
pub const EMERGENCY_S: u32 = 3;

#[derive(Debug, PartialEq)]
pub enum ExitVerdict {
    Fine,
    /// Under the floor for `low_s` s; `held` says why the game is still open.
    Low { why: String, low_s: u32, held: &'static str },
    Exit { why: String, low_s: u32 },
}

/// The memory exit rule (pure; one [`Self::push`] per second). A second is low when available
/// RAM is under the floor or under `safety::COMMIT_FLOOR_MB` of commit is left. The game closes
/// after [`EXIT_LOW_S`] low seconds in a row, once [`Stage::Critical`]'s levers have been in
/// force for [`EXIT_SETTLE_S`] s, and only while the low number is not rising; after
/// [`EXIT_HARD_S`] low seconds whatever else; after [`EMERGENCY_S`] under a third of the floor
/// and not rising.
#[derive(Debug, Default)]
pub struct ExitGuard {
    low_s: u32,
    deep_s: u32,
    /// The low number (MB) of the last seconds, newest last.
    recent: std::collections::VecDeque<f64>,
}

impl ExitGuard {
    /// `critical_applied_s`: seconds since the main thread applied [`Stage::Critical`]'s levers
    /// (`None`: not applied).
    pub fn push(&mut self, s: MemSample, floor_mb: f64, critical_applied_s: Option<u32>) -> ExitVerdict {
        let commit_low = s.commit_free_mb.filter(|c| *c < crate::safety::COMMIT_FLOOR_MB);
        let (why, level, deep) = if s.avail_mb < floor_mb {
            (format!("your PC was nearly out of free RAM ({:.0} MB available)", s.avail_mb), s.avail_mb, s.avail_mb < floor_mb * EMERGENCY_SHARE)
        } else if let Some(c) = commit_low {
            (format!("your PC was nearly out of memory ({c:.0} MB of RAM and page file left)"), c, c < crate::safety::COMMIT_FLOOR_MB * EMERGENCY_SHARE)
        } else {
            *self = ExitGuard::default();
            return ExitVerdict::Fine;
        };
        self.low_s += 1;
        self.deep_s = if deep { self.deep_s + 1 } else { 0 };
        self.recent.push_back(level);
        while self.recent.len() > RISE_OVER_S + 1 {
            self.recent.pop_front();
        }
        let rising = self.recent.len() > 1 && level >= self.recent[0] + RISE_MB;
        let low_s = self.low_s;
        if low_s >= EXIT_HARD_S {
            return ExitVerdict::Exit { why, low_s };
        }
        let held = if rising {
            "memory is coming back"
        } else if self.deep_s >= EMERGENCY_S {
            return ExitVerdict::Exit { why, low_s };
        } else if low_s < EXIT_LOW_S {
            "giving the sheds time"
        } else if critical_applied_s.is_none_or(|a| a < EXIT_SETTLE_S) {
            "the last shed stage has not had its time yet"
        } else {
            return ExitVerdict::Exit { why, low_s };
        };
        ExitVerdict::Low { why, low_s, held }
    }
}

/// `OPENHL_MEM_PRETEND=1` (test only, with `OPENHL_HW_RAM_MIB` and `OPENHL_HW_RAM_FREE_MIB`): the
/// budget, the watchdog and the governor see a machine with that much RAM, of which that much
/// was available at launch and every MB the client's working set has grown since is gone
/// ([`pretend_sample`]). The real machine's commit numbers stay. A 64 GB PC then sheds and
/// exits at a 16 GB laptop's numbers while it is nowhere near its own.
pub fn pretend_machine() -> Option<(f64, f64)> {
    static V: std::sync::OnceLock<Option<(f64, f64)>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| *v > 0.0);
        if !std::env::var("OPENHL_MEM_PRETEND").is_ok_and(|v| v.trim() == "1") {
            return None;
        }
        num("OPENHL_HW_RAM_MIB").zip(num("OPENHL_HW_RAM_FREE_MIB"))
    })
}

/// The pretend machine's reading: `free_launch_mb` minus the client's working-set growth.
pub fn pretend_sample(total_mb: f64, free_launch_mb: f64, ws_launch_mb: f64, ws_mb: f64, real: MemSample) -> MemSample {
    MemSample { total_mb, avail_mb: (free_launch_mb - (ws_mb - ws_launch_mb)).max(0.0), commit_free_mb: real.commit_free_mb }
}

/// What the budget, the watchdog and the governor see for a real reading (`safety::system_mem`
/// passes every reading through here).
pub fn seen(real: MemSample) -> MemSample {
    let Some((total, free)) = pretend_machine() else { return real };
    static WS0: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    let ws = process_mem().map_or(0.0, |p| p.rss as f64 / MIB);
    pretend_sample(total, free, *WS0.get_or_init(|| ws), ws, real)
}

static STAGE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static ASKED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The stage whose levers the main thread has applied, and when (ms since [`clock`] began; 0 = never).
static APPLIED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static CRITICAL_AT_MS: AtomicU64 = AtomicU64::new(0);
/// What the sheds did, newest last (the exit line quotes it).
static TRIED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static BUDGET: std::sync::OnceLock<MemBudget> = std::sync::OnceLock::new();

fn clock_ms() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// The stage in force (set by the watchdog thread every second).
pub fn stage() -> Stage {
    Stage::from_u8(STAGE.load(Relaxed))
}

/// What the last reading alone asked for ([`StageTracker::asked`]).
pub fn asked_stage() -> Stage {
    Stage::from_u8(ASKED.load(Relaxed))
}

/// Watchdog thread: the stage for this second (never under [`forced_stage`]) and what the
/// reading alone asked for.
pub fn set_stage(s: Stage, asked: Stage) {
    STAGE.store(s.max(forced_stage()) as u8, Relaxed);
    ASKED.store(asked as u8, Relaxed);
}

/// `OPENHL_MEM_STAGE=ease|tight|critical` (test only): at least that stage from the start,
/// whatever the machine has free (measures what a stage's levers give back).
pub fn forced_stage() -> Stage {
    static V: std::sync::OnceLock<Stage> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_MEM_STAGE").as_deref().map(str::trim) {
        Ok("ease") => Stage::Ease,
        Ok("tight") => Stage::Tight,
        Ok("critical") => Stage::Critical,
        _ => Stage::Normal,
    })
}

/// Watchdog thread, once: the machine's budget (the `mem:` line and the levers read it).
pub fn set_budget(b: MemBudget) {
    let _ = BUDGET.set(b);
}

pub fn budget() -> Option<MemBudget> {
    BUDGET.get().copied()
}

/// Seconds since the main thread applied [`Stage::Critical`]'s levers (`None`: not in force).
pub fn critical_applied_s() -> Option<u32> {
    let at = CRITICAL_AT_MS.load(Relaxed);
    (at != 0 && APPLIED.load(Relaxed) == Stage::Critical as u8).then(|| (clock_ms().saturating_sub(at) / 1000) as u32)
}

/// What the sheds did so far, for the exit line.
pub fn tried() -> String {
    let t = TRIED.lock().unwrap_or_else(|e| e.into_inner());
    if t.is_empty() { "no shed stage was applied (the main loop did not run)".to_owned() } else { t.join("; ") }
}

fn note_applied(stage: Stage, what: String) {
    APPLIED.store(stage as u8, Relaxed);
    CRITICAL_AT_MS.store(if stage == Stage::Critical { clock_ms() } else { 0 }, Relaxed);
    let mut t = TRIED.lock().unwrap_or_else(|e| e.into_inner());
    if t.len() >= 12 {
        t.remove(0);
    }
    t.push(what);
}

/// Seconds between working-set trims while [`Stage::Critical`] holds (each costs a burst of page
/// faults as the pages in use come back).
pub const WS_TRIM_EVERY_S: f32 = 20.0;

/// Whether handing the working set back again is worth its page faults: only if the working set
/// has not already climbed back to (nine tenths of) what it was before the last hand-back. When
/// it has, the game is using all of it and another hand-back would only stall it.
pub fn hand_back_helps(ws_before_last: u64, ws_now: u64) -> bool {
    ws_before_last == 0 || ws_now * 10 < ws_before_last * 9
}

/// Asks Windows to take every page of this process out of its working set
/// (`SetProcessWorkingSetSize(-1, -1)`). Pages in use come straight back from the standby list
/// (a soft fault each); the rest (allocator slack, load-time data, tables that only ever grew)
/// stays out and is written to the page file, which frees RAM for the whole PC at once. The
/// memory manager does the same by itself when RAM runs out, but late and for every program:
/// both 1.0.8 exits happened with 21 GB of commit left and available RAM already rising.
/// Returns whether the call succeeded (always false off Windows).
pub fn trim_working_set() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn SetProcessWorkingSetSize(process: isize, min: usize, max: usize) -> i32;
        }
        // SAFETY: the pseudo-handle of this process and the documented "empty the working set"
        // sizes; no pointers.
        unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) != 0 }
    }
    #[cfg(not(windows))]
    false
}

/// The `tight` stage hands the working set back in this many steps, a second apart, each
/// keeping [`WS_KEEP_STEP`] of what is there: about a third goes in all. One 40% step cost a
/// 0.2-0.57 s frame (the pages Windows picked were not all idle); small steps let the pages in
/// use come back and count as young before the next one.
pub const WS_TIGHT_STEPS: u8 = 4;
pub const WS_KEEP_STEP: f64 = 0.9;

/// Asks Windows to shrink this process's working set to `keep` bytes. Unlike
/// [`trim_working_set`] the pages are taken oldest first, so what the game is using stays in and
/// the frame after does not stall on its own pages coming back (the full hand-back cost one
/// frame of 0.5-0.7 s on a desktop and seconds on a 16 GB laptop). The limits are put back
/// afterwards (a soft maximum well above anything the game holds). False when a call failed.
pub fn shrink_working_set(keep: u64) -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn GetProcessWorkingSetSizeEx(process: isize, min: *mut usize, max: *mut usize, flags: *mut u32) -> i32;
            fn SetProcessWorkingSetSizeEx(process: isize, min: usize, max: usize, flags: u32) -> i32;
        }
        const SOFT: u32 = 0x2 | 0x8; // QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE
        let keep = (keep as usize).max(64 << 20);
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: the pseudo-handle of this process; the three out pointers are live locals.
        unsafe {
            let h = GetCurrentProcess();
            if GetProcessWorkingSetSizeEx(h, &mut min, &mut max, &mut flags) == 0 {
                return false;
            }
            let ok = SetProcessWorkingSetSizeEx(h, min.min(keep / 2), keep, SOFT) != 0;
            // Back to a maximum nothing here reaches: the old one may be under the working set,
            // and setting it would trim again.
            SetProcessWorkingSetSizeEx(h, min, max.max(1 << 40), SOFT);
            ok
        }
    }
    #[cfg(not(windows))]
    {
        let _ = keep;
        false
    }
}

type StageTargets<'w> = (
    Option<ResMut<'w, crate::world::tier::Tiers>>,
    Option<ResMut<'w, crate::world::tier::TierSettings>>,
    Option<ResMut<'w, crate::texstream::TexStreamSettings>>,
    Option<Res<'w, super::ScalingKnobs>>,
    Option<Res<'w, super::KnobsEnabled>>,
);

/// Main thread: applies the levers of the stage in force when it changes ([`Stage`] lists them;
/// the far-tier release and the governor read [`stage`] themselves), and lifts them when it
/// eases. Logs one `mem shed:` line per change with what it freed at once (released tiers go
/// over the following seconds).
fn apply_stage(time: Res<Time<Real>>, (tiers, tier_settings, tex, knobs, knobs_on): StageTargets, mut applied: Local<Stage>, mut ws_trim: Local<f32>, mut ws_before: Local<u64>, mut in_use_logged: Local<bool>, mut tight_steps: Local<u8>) {
    let s = stage();
    let now = time.elapsed_secs();
    // The budgets a stage scales are the quality tier's: set again when the tier changes too
    // (`apply_knobs` has just written the tier's own).
    if (s != *applied || (s > Stage::Normal && knobs.as_ref().is_some_and(|k| k.is_changed())))
        && let Some(k) = knobs.as_deref().filter(|_| knobs_on.is_some_and(|e| e.0))
    {
        if let Some(mut ts) = tier_settings {
            ts.warm_tiers = if s > Stage::Normal { 0 } else { k.0.warm_tiers };
            ts.max_loading = if s == Stage::Critical { 1 } else { k.0.max_loading };
        }
        if let Some(mut t) = tex {
            let share = s.texture_share();
            let loads = scaled_count(k.0.texture_loads_in_flight, share);
            t.loads_in_flight = loads;
            t.uploads_per_frame = loads;
            t.load_mib_in_flight = loads as f32 * 10.0;
            t.upload_mib_per_frame = (k.0.texture_upload_mib * share).max(2.0);
            t.upload_ms = s.upload_ms();
        }
    }
    if s != Stage::Tight {
        *tight_steps = 0;
    }
    if s == *applied {
        if *tight_steps > 0 && now >= *ws_trim {
            *tight_steps -= 1;
            *ws_trim = now + 1.0;
            shrink_working_set((process_mem().unwrap_or_default().rss as f64 * WS_KEEP_STEP) as u64);
        }
        // (What the released tiers free goes back to the OS with the periodic trim, `trim_main`.)
        if s == Stage::Critical && now >= *ws_trim {
            *ws_trim = now + WS_TRIM_EVERY_S;
            let before = process_mem().unwrap_or_default();
            if hand_back_helps(*ws_before, before.rss) {
                *ws_before = before.rss;
                *in_use_logged = false;
                let ok = trim_working_set();
                let after = process_mem().unwrap_or_default();
                warn!("mem shed: still critical at {now:.0} s: working set handed back again ({:.0} -> {:.0} MiB{})", before.rss as f64 / MIB, after.rss as f64 / MIB, if ok { "" } else { "; the call failed" });
            } else if !std::mem::replace(&mut *in_use_logged, true) {
                warn!("mem shed: still critical at {now:.0} s: the working set ({:.0} MiB) is back where it was before the last hand-back, so the game is using it; not handing it back again", before.rss as f64 / MIB);
            }
        }
        return;
    }
    let from = std::mem::replace(&mut *applied, s);
    let before = process_mem().unwrap_or_default();
    let warm = match tiers {
        Some(mut t) if s > Stage::Normal => t.drop_warm(),
        _ => 0,
    };
    crate::CountingAlloc::flush_large_cache();
    collect_here(true);
    collect_workers();
    // Emptying the working set froze the game while its pages came back (0.5-0.7 s on a desktop,
    // seconds in the 1.0.9 and 1.0.10 laptop reports): that is kept for the last stage before the
    // exit. `tight` hands back only the oldest pages.
    if s == Stage::Critical && s > from {
        *ws_trim = now + WS_TRIM_EVERY_S;
        *ws_before = before.rss;
        *in_use_logged = false;
        trim_working_set();
    } else if s == Stage::Tight && s > from {
        *tight_steps = WS_TIGHT_STEPS;
        *ws_trim = now;
    }
    let after = process_mem().unwrap_or_default();
    let what = match s {
        Stage::Normal => "levers lifted".to_owned(),
        _ if s < from => format!("back to the {} levers", s.label()),
        Stage::Ease => format!("{warm} warm tiers dropped and none kept, tiers beyond 150 m released, texture loads halved, allocator trimmed"),
        Stage::Tight => format!("{warm} warm tiers dropped, texture loads at a quarter, the oldest third of the working set handed back to Windows over {WS_TIGHT_STEPS} s"),
        Stage::Critical => format!("{warm} warm tiers dropped, tiers beyond {:.0} m released, one tier and one texture loading at a time, working set handed back to Windows", 150.0 * s.far_tier_factor()),
    };
    let line = format!(
        "{} -> {} at {now:.0} s: {what} (working set {:.0} -> {:.0} MiB, private {:.0} -> {:.0} MiB at once)",
        from.label(),
        s.label(),
        before.rss as f64 / MIB,
        after.rss as f64 / MIB,
        before.commit as f64 / MIB,
        after.commit as f64 / MIB
    );
    if s > from {
        warn!("mem shed: {line}");
    } else {
        info!("mem shed: {line}");
    }
    note_applied(s, line);
}

impl Default for Stage {
    fn default() -> Self {
        Stage::Normal
    }
}

/// Seconds between `mem:` lines; half that while a shed stage is in force. Also one line a few
/// seconds after every stage change.
pub const MEM_LINE_S: f32 = 60.0;

/// What the process holds besides the heap, from the numbers at hand: private bytes minus what
/// the allocator committed and the blocks routed past it. On Vulkan most of it is the driver's
/// mappings of video memory (commit that follows VRAM in use and is barely resident; rc164
/// census), the rest the exe and DLLs, thread stacks and the driver's own heaps.
pub fn outside_heap(private: u64, allocator_committed: u64, routed: u64) -> u64 {
    private.saturating_sub(allocator_committed).saturating_sub(routed)
}

/// The always-on memory line (1.0.9): what the process and the machine hold and the CPU-side
/// holders that can be counted, every [`MEM_LINE_S`] and after each stage change. 1.0.8 logged
/// one private-bytes figure, at shed time: nobody could say what the 9-11 GB were or whether
/// they grew.
fn mem_line(world: &mut World, mut next: Local<f32>, mut last_stage: Local<Stage>, mut colliders: Local<ColliderQuery>) {
    let now = world.resource::<Time<Real>>().elapsed_secs();
    let stage = stage();
    if stage != *last_stage {
        // After the levers (`apply_stage`) have had a moment.
        *last_stage = stage;
        *next = next.min(now + 3.0);
    }
    if now < *next {
        return;
    }
    *next = now + if stage > Stage::Normal { MEM_LINE_S / 2.0 } else { MEM_LINE_S };
    let t0 = std::time::Instant::now();
    let pm = process_mem().unwrap_or_default();
    let alloc = allocator_committed().unwrap_or(0);
    let heap = crate::HEAP_LIVE.load(Relaxed).max(0) as u64;
    let routed = crate::LARGE_LIVE.load(Relaxed).max(0) as u64;
    let h = holders(world, &mut colliders);
    let sys = crate::safety::system_mem(&mut sysinfo::System::new());
    let (tables, ecs_rows) = super::vmmap::table_bytes(world);
    let (tiers_live, tiers_warm, level_data) = world.get_resource::<crate::world::tier::Tiers>().map_or((0, 0, 0), |t| (t.iter().count(), t.warm_keys().count(), t.level_data_bytes()));
    let parked = world.get_resource::<crate::world::lodpark::LodParkStats>().map_or(0, |p| p.parked);
    let (tex_loads, tex_queue) = world.get_resource::<crate::texstream::TexStream>().map_or((0, 0), |t| (t.stats.loads_in_flight, t.stats.outstanding));
    let vram = world.get_resource::<crate::render::vram::VramState>().and_then(|v| v.used_mib);
    let count = |n: Option<usize>| n.unwrap_or(0);
    let gltfs = count(world.get_resource::<Assets<bevy::gltf::Gltf>>().map(|a| a.len()));
    let mats = count(world.get_resource::<Assets<StandardMaterial>>().map(|a| a.len()));
    let clips = count(world.get_resource::<Assets<AnimationClip>>().map(|a| a.len()));
    let m = |b: u64| b as f64 / MIB;
    let lines = budget().map_or(String::new(), |b| format!(" (shed under {:.0} / {:.0} / {:.0}, exit under {:.0}; the game's share {:.0})", b.ease_mb, b.tight_mb, b.critical_mb, b.floor_mb, b.client_mb));
    info!(
        "mem: stage {} | private {:.0} MiB, working set {:.0}, PC available {:.0} MB{lines}, commit left {} | heap {:.0} live in {:.0} committed ({:.0} slack) + {:.0} in large blocks | outside the heap {:.0} (video memory mappings: {} in use) | mesh copies {:.0} in {} of {} | image copies {:.0} in {} of {} | collision {:.0} in {} shapes | ECS tables {:.0} ({:.0} in rows, {} entities) | level instance data {:.0} in {tiers_live} tiers, {tiers_warm} warm | {parked} parked parts | textures loading {tex_loads}, waiting {tex_queue} | {gltfs} glTF, {mats} materials, {clips} clips | {:.1} ms",
        stage.label(),
        m(pm.commit),
        m(pm.rss),
        sys.avail_mb,
        sys.commit_free_mb.map_or("?".to_owned(), |c| format!("{c:.0} MB")),
        m(heap),
        m(alloc),
        m(alloc.saturating_sub(heap.saturating_sub(routed))),
        m(routed),
        m(outside_heap(pm.commit, alloc, routed)),
        vram.map_or("?".to_owned(), |v| format!("{v:.0} MiB")),
        m(h.mesh_cpu as u64),
        h.mesh_kept,
        h.meshes,
        m(h.image_cpu as u64),
        h.image_kept,
        h.images,
        m(h.shape_b as u64),
        h.shapes,
        m(tables as u64),
        m(ecs_rows as u64),
        world.entities().len(),
        m(level_data as u64),
        t0.elapsed().as_secs_f64() * 1000.0
    );
}

/// Adds the ledger and the trim (called from the hardware plugin).
pub fn add_systems(app: &mut App) {
    super::vkpool::add_systems(app);
    app.add_systems(Last, (apply_stage, mem_line));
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

    #[cfg(windows)]
    #[test]
    fn a_partial_hand_back_keeps_part_of_the_working_set() {
        let mut v = vec![0u8; 256 << 20];
        for i in (0..v.len()).step_by(4096) {
            v[i] = 1;
        }
        let before = process_mem().unwrap().rss;
        assert!(shrink_working_set(before / 2));
        let after = process_mem().unwrap().rss;
        eprintln!("working set {} -> {} MiB", before >> 20, after >> 20);
        assert!(after < before * 3 / 4, "{before} -> {after}");
        assert!(after > before / 4, "{before} -> {after}");
        // The limits are back: touching the pages grows the working set again.
        let sum: u64 = v.iter().step_by(4096).map(|b| u64::from(*b)).sum();
        assert_eq!(sum, (v.len() / 4096) as u64);
        assert!(process_mem().unwrap().rss > before * 3 / 4);
    }

    #[test]
    fn a_slow_trim_backs_off_and_quick_ones_come_back() {
        // 1.8 s passes: 5 -> 10 -> 20 ... capped.
        let mut every = TRIM_S;
        for want in [10.0, 20.0, 40.0, 80.0, 120.0, 120.0] {
            every = next_trim_s(every, 1800.0, TRIM_S);
            assert_eq!(every, want);
        }
        // Quick passes halve the wait back to the base, never under it.
        for want in [60.0, 30.0, 15.0, 7.5, 5.0, 5.0] {
            every = next_trim_s(every, 3.0, TRIM_S);
            assert_eq!(every, want);
        }
        assert!(page_faults() > 0 || cfg!(feature = "system-alloc"));
    }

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

    fn sample(total_gb: f64, avail_mb: f64, commit_free_mb: Option<f64>) -> MemSample {
        MemSample { total_mb: total_gb * 1024.0, avail_mb, commit_free_mb }
    }

    /// The 1.0.8 reports' laptop: 15.3 GB, 7.0 GB free at launch, the watchdog's floor 1306 MB.
    fn laptop() -> MemBudget {
        budget_for(15676.8, 7218.9, 150.0, crate::safety::mem_floor_for(15676.8))
    }

    /// The shed lines sit above the exit floor and scale with the machine; a PC with plenty
    /// free is never under them.
    #[test]
    fn budget_lines_scale_with_the_machine() {
        let b = laptop();
        assert!((b.floor_mb - 1306.4).abs() < 0.1, "{b:?}");
        assert!((b.critical_mb - 1796.3).abs() < 0.1 && (b.tight_mb - 2286.2).abs() < 0.1 && (b.ease_mb - 2776.1).abs() < 0.1, "{b:?}");
        // What the game may hold before shedding: free at launch minus the ease line.
        assert!((b.client_mb - 4592.8).abs() < 0.1, "{b:?}");
        assert_eq!(b.stage_for(7000.0, Some(22_000.0)), Stage::Normal);
        assert_eq!(b.stage_for(2700.0, Some(22_000.0)), Stage::Ease);
        assert_eq!(b.stage_for(2200.0, Some(22_000.0)), Stage::Tight);
        assert_eq!(b.stage_for(1781.0, Some(22_000.0)), Stage::Critical);
        // Commit running out asks for the last stages whatever RAM is free.
        assert_eq!(b.stage_for(7000.0, Some(2900.0)), Stage::Tight);
        assert_eq!(b.stage_for(7000.0, Some(1900.0)), Stage::Critical);
        assert_eq!(b.stage_for(7000.0, None), Stage::Normal);
        // The owner's 64 GB PC: floor 4096, lines 5120 / 6144 / 7168; 30 GB free = normal.
        let big = budget_for(65_228.0, 34_000.0, 150.0, crate::safety::mem_floor_for(65_228.0));
        assert_eq!((big.critical_mb, big.tight_mb, big.ease_mb), (5120.0, 6144.0, 7168.0));
        assert_eq!(big.stage_for(30_000.0, Some(60_000.0)), Stage::Normal);
        assert_eq!(big.stage_for(7000.0, Some(60_000.0)), Stage::Ease);
        // An 8 GB machine: the step never goes under 384 MB.
        let small = budget_for(7987.0, 3000.0, 150.0, crate::safety::mem_floor_for(7987.0));
        assert_eq!((small.floor_mb, small.critical_mb, small.ease_mb), (1024.0, 1408.0, 2176.0));
        // Nothing free at launch: the share is zero, never negative.
        assert_eq!(budget_for(7987.0, 900.0, 150.0, 1024.0).client_mb, 0.0);
    }

    /// Stages rise at once, as far as the reading asks, and come down one at a time after
    /// [`STAGE_CALM_S`] s ([`EASE_CALM_S`] out of ease) a full step clear of the line.
    #[test]
    fn stages_rise_at_once_and_ease_slowly() {
        let b = laptop();
        let mut t = StageTracker::default();
        assert_eq!(t.push(&b, sample(15.3, 5000.0, None)), Stage::Normal);
        assert_eq!(t.push(&b, sample(15.3, 2700.0, None)), Stage::Ease);
        // Straight to critical when the reading falls that far in a second.
        assert_eq!(t.push(&b, sample(15.3, 1500.0, None)), Stage::Critical);
        // Back above the critical line, but not by a step: stays.
        for _ in 0..2 * STAGE_CALM_S {
            assert_eq!(t.push(&b, sample(15.3, 2000.0, None)), Stage::Critical);
        }
        // A step clear (1796 + 490 = 2286): one stage down after the calm time, not before.
        for _ in 1..STAGE_CALM_S {
            assert_eq!(t.push(&b, sample(15.3, 2400.0, None)), Stage::Critical);
        }
        assert_eq!(t.push(&b, sample(15.3, 2400.0, None)), Stage::Tight);
        // A dip in between restarts the calm count.
        for _ in 0..STAGE_CALM_S - 1 {
            t.push(&b, sample(15.3, 3000.0, None));
        }
        assert_eq!(t.push(&b, sample(15.3, 2500.0, None)), Stage::Tight);
        for _ in 1..STAGE_CALM_S {
            assert_eq!(t.push(&b, sample(15.3, 3000.0, None)), Stage::Tight);
        }
        assert_eq!(t.push(&b, sample(15.3, 3000.0, None)), Stage::Ease);
        // Leaving ease needs the ease line plus a step (3266).
        for _ in 0..2 * STAGE_CALM_S {
            assert_eq!(t.push(&b, sample(15.3, 3200.0, None)), Stage::Ease);
        }
        for _ in 1..EASE_CALM_S {
            assert_eq!(t.push(&b, sample(15.3, 3300.0, None)), Stage::Ease);
        }
        assert_eq!(t.push(&b, sample(15.3, 3300.0, None)), Stage::Normal);
    }

    fn run(g: &mut ExitGuard, floor: f64, readings: &[f64], critical_applied_s: impl Fn(usize) -> Option<u32>) -> Vec<ExitVerdict> {
        readings.iter().enumerate().map(|(i, a)| g.push(sample(15.3, *a, Some(21_000.0)), floor, critical_applied_s(i))).collect()
    }

    /// Both 1.0.8 exits: closed on the third low second (1196, 1225, 1263 MB and 1297, 1294,
    /// 1135 MB against a 1306 MB floor), 2 s after a shed. Neither closes now.
    #[test]
    fn the_1_0_8_reports_do_not_exit() {
        let floor = crate::safety::mem_floor_for(15676.8);
        let v = run(&mut ExitGuard::default(), floor, &[1196.0, 1225.0, 1263.0, 1290.0, 1320.0], |i| Some(i as u32));
        assert!(matches!(v[2], ExitVerdict::Low { low_s: 3, .. }), "{v:?}");
        assert!(matches!(v[3], ExitVerdict::Low { held: "memory is coming back", .. }), "{v:?}");
        assert_eq!(v[4], ExitVerdict::Fine);
        let v = run(&mut ExitGuard::default(), floor, &[1297.0, 1294.0, 1135.0, 1180.0, 1250.0, 1310.0], |i| Some(i as u32));
        assert!(v.iter().all(|x| !matches!(x, ExitVerdict::Exit { .. })), "{v:?}");
        // The same run's load: 431 then 522 MB (a third of the floor is 435) and recovering.
        let v = run(&mut ExitGuard::default(), floor, &[900.0, 700.0, 500.0, 431.0, 522.0, 800.0, 1400.0], |_| None);
        assert!(v.iter().all(|x| !matches!(x, ExitVerdict::Exit { .. })), "{v:?}");
    }

    /// The exit: [`EXIT_LOW_S`] low seconds, the critical levers in force for [`EXIT_SETTLE_S`],
    /// and no rise.
    #[test]
    fn a_starved_machine_exits_only_after_the_last_stage_had_its_time() {
        let floor = crate::safety::mem_floor_for(15676.8);
        // Flat at 1100 MB with the critical levers applied from the first low second.
        let flat = vec![1100.0; 12];
        let v = run(&mut ExitGuard::default(), floor, &flat, |i| Some(i as u32));
        let first_exit = v.iter().position(|x| matches!(x, ExitVerdict::Exit { .. }));
        assert_eq!(first_exit, Some(EXIT_LOW_S as usize - 1), "{v:?}");
        assert!(matches!(&v[0], ExitVerdict::Low { held: "giving the sheds time", low_s: 1, .. }));
        assert!(matches!(&v[9], ExitVerdict::Exit { why, low_s: 10 } if why == "your PC was nearly out of free RAM (1100 MB available)"));
        // The levers only went on at the 9th low second (a stalled frame): 8 more seconds.
        let flat = vec![1100.0; 20];
        let v = run(&mut ExitGuard::default(), floor, &flat, |i| (i >= 8).then(|| i as u32 - 8));
        assert!(matches!(&v[12], ExitVerdict::Low { held: "the last shed stage has not had its time yet", .. }), "{v:?}");
        assert_eq!(v.iter().position(|x| matches!(x, ExitVerdict::Exit { .. })), Some(16), "{v:?}");
        // The main loop never applied them: the hard limit closes the game.
        let flat = vec![1100.0; EXIT_HARD_S as usize];
        let v = run(&mut ExitGuard::default(), floor, &flat, |_| None);
        assert_eq!(v.iter().position(|x| matches!(x, ExitVerdict::Exit { .. })), Some(EXIT_HARD_S as usize - 1));
        // Slowly rising (20 MB a second) holds the exit, up to the hard limit.
        let rising: Vec<f64> = (0..EXIT_HARD_S).map(|i| 300.0 + 20.0 * i as f64).collect();
        let v = run(&mut ExitGuard::default(), floor, &rising, |i| Some(i as u32));
        assert_eq!(v.iter().position(|x| matches!(x, ExitVerdict::Exit { .. })), Some(EXIT_HARD_S as usize - 1), "{v:?}");
        // Falling while critical is in force: out at the tenth second.
        let falling: Vec<f64> = (0..12).map(|i| 1200.0 - 30.0 * i as f64).collect();
        let v = run(&mut ExitGuard::default(), floor, &falling, |i| Some(i as u32));
        assert_eq!(v.iter().position(|x| matches!(x, ExitVerdict::Exit { .. })), Some(9), "{v:?}");
        // Thrashing (under a third of the floor) and not rising: 3 s, levers or not.
        let v = run(&mut ExitGuard::default(), floor, &[420.0, 400.0, 380.0, 360.0], |_| None);
        assert_eq!(v.iter().position(|x| matches!(x, ExitVerdict::Exit { .. })), Some(2), "{v:?}");
        // One good second starts the count afresh.
        let mut g = ExitGuard::default();
        run(&mut g, floor, &[1100.0; 9], |i| Some(i as u32));
        assert_eq!(g.push(sample(15.3, 1400.0, Some(21_000.0)), floor, Some(9)), ExitVerdict::Fine);
        assert!(matches!(g.push(sample(15.3, 1100.0, Some(21_000.0)), floor, Some(10)), ExitVerdict::Low { low_s: 1, .. }));
        // Commit (RAM + page file) running out is judged the same way, by the commit left.
        let mut g = ExitGuard::default();
        let v: Vec<_> = (0..10).map(|i| g.push(sample(15.3, 5000.0, Some(900.0)), floor, Some(i))).collect();
        assert!(matches!(&v[9], ExitVerdict::Exit { why, .. } if why.contains("900 MB of RAM and page file left")), "{v:?}");
    }

    /// The test-only pretend machine: what was free at launch minus the client's growth.
    #[test]
    fn the_pretend_machine_follows_the_working_set() {
        let real = sample(63.7, 34_000.0, Some(60_000.0));
        let s = pretend_sample(15676.0, 7218.0, 200.0, 200.0, real);
        assert_eq!((s.total_mb, s.avail_mb, s.commit_free_mb), (15676.0, 7218.0, Some(60_000.0)));
        assert_eq!(pretend_sample(15676.0, 7218.0, 200.0, 5200.0, real).avail_mb, 2218.0);
        assert_eq!(pretend_sample(15676.0, 7218.0, 200.0, 9000.0, real).avail_mb, 0.0);
        // Off unless asked for: a real reading passes through.
        if pretend_machine().is_none() {
            assert_eq!(seen(real), real);
        }
    }

    /// The critical stage's last lever: the call succeeds on Windows and the process's data is
    /// intact afterwards (pages come back when touched).
    #[test]
    fn working_set_hand_back_is_harmless() {
        let v: Vec<u8> = (0..8usize << 20).map(|i| (i % 251) as u8).collect();
        assert_eq!(trim_working_set(), cfg!(windows));
        assert!(v.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
    }

    #[test]
    fn stage_levers_scale_and_never_reach_zero() {
        assert_eq!((Stage::Tight.far_tier_factor(), Stage::Critical.far_tier_factor()), (1.0, 2.0 / 3.0));
        // A second hand-back only while the working set is still clearly under what it was.
        assert!(hand_back_helps(0, 5000) && hand_back_helps(5000, 2500) && hand_back_helps(5000, 4400));
        assert!(!hand_back_helps(5000, 4500) && !hand_back_helps(5000, 6000));
        assert!(Stage::Normal.upload_ms().is_infinite() && Stage::Critical.upload_ms() == 1.0);
        assert_eq!(scaled_count(16, Stage::Normal.texture_share()), 16);
        assert_eq!(scaled_count(16, Stage::Ease.texture_share()), 8);
        assert_eq!(scaled_count(16, Stage::Tight.texture_share()), 4);
        assert_eq!(scaled_count(16, Stage::Critical.texture_share()), 1);
        assert_eq!(scaled_count(1, Stage::Tight.texture_share()), 1);
        assert!(Stage::Normal < Stage::Ease && Stage::Ease < Stage::Tight && Stage::Tight < Stage::Critical);
        assert_eq!(Stage::from_u8(Stage::Tight as u8), Stage::Tight);
        assert_eq!(outside_heap(10_000, 4_000, 500), 5_500);
        assert_eq!(outside_heap(1_000, 4_000, 500), 0);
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
        app.add_systems(Last, (ledger, trim_main, apply_stage, mem_line));
        app.update();
        app.update();
        // Nothing asked for a shed: no lever was applied.
        assert_eq!(critical_applied_s(), None);
    }
}
