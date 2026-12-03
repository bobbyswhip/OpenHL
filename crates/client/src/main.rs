//! OpenHL client. `openhl doctor` checks the install and content pipeline.
//!
//! `--target wasm32-unknown-unknown` builds the browser character viewer
//! (docs/design/web-client.md) instead: everything that touches the game
//! install directly (hlassets: pak/iostore/sqlite/registry), kira/cpal audio,
//! the play/terrain/water sandboxes and world streamer (their own file IO),
//! and `texstream` (raw partial-file reads, plus `std::time::Instant`, which
//! panics on wasm32-unknown-unknown) are compiled out, leaving `viewer`,
//! `hlmaterial`, `anim`, `camera` and `render` shared with the native build.

#[cfg(not(target_arch = "wasm32"))]

/// Rust heap census (WP-FL8, render-16/18: client private memory 4 -> 16 GB in ~2 min of flight).
/// Live bytes and allocation volume, logged by `perf` every 10 s, separate Rust-heap growth from
/// driver / mapped memory. Two relaxed atomics per (de)allocation.
pub struct CountingAlloc;
/// The allocator under the counters: mimalloc (RC6, render lead v22: render-108/109's heap probe
/// ran 4-5x slower after mass frees on the Windows heap, and every CPU stage with it), or the
/// system heap with `--features system-alloc`.
#[cfg(all(not(target_arch = "wasm32"), not(feature = "system-alloc")))]
static INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(any(target_arch = "wasm32", feature = "system-alloc"))]
static INNER: std::alloc::System = std::alloc::System;
pub static HEAP_LIVE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
pub static HEAP_ALLOCATED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// rc163-mem2: blocks of `LARGE_MIN..=LARGE_MAX` bytes come from the system heap instead of
/// mimalloc (`hw::memory::configure_large_blocks` sets the range first thing in `main`;
/// `usize::MAX..=0` = none). mimalloc 3.3 packs those sizes into 4 MiB pages per thread and size
/// class, and one live block keeps its whole page committed.
pub static LARGE_MIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
pub static LARGE_MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Live bytes and blocks on the system heap through that route.
pub static LARGE_LIVE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
pub static LARGE_BLOCKS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// Blocks ever allocated through that route (the ledger's rate).
pub static LARGE_ALLOCS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// rc164-mem3: the routed blocks come straight from the OS, one `VirtualAlloc` each, and go back
/// with `VirtualFree` (`hw::memory::configure_large_blocks` sets this before the range, once;
/// `false` = the process heap, rc163). The process heap kept what these blocks freed: measured
/// over one lap of the route, its committed bytes rose 280 MiB with nothing more allocated in it
/// (381 MiB committed and free on lap 2), and it never came back.
pub static LARGE_VIRTUAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// rc164-mem3: freed routed blocks wait here for the next request of their size class instead of
/// going straight back to the OS (the route sees ~1400 blocks a second on the standard route, each
/// two system calls and a fresh page fault per 4 KiB). Blocks are sized up to a multiple of
/// [`LARGE_CACHE_GRAIN`]; every class keeps at most [`LARGE_CACHE_SLOTS`] blocks, and the main
/// thread's allocator trim empties the cache every few seconds ([`CountingAlloc::flush_large_cache`]),
/// so it holds at most a few tens of MiB for a few seconds. `hw::memory::configure_large_blocks`
/// sets it with the range (`OPENHL_MEM_LARGE_CACHE=0` = off).
pub static LARGE_CACHE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Routed requests served from the cache so far.
pub static LARGE_CACHE_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const LARGE_CACHE_GRAIN: usize = 16 * 1024;
/// Classes cover blocks up to 1 MiB (the default range ends at 512 KiB); larger ones are not cached.
const LARGE_CACHE_CLASSES: usize = 65;
pub const LARGE_CACHE_SLOTS: usize = 8;
#[allow(clippy::declare_interior_mutable_const)]
const LARGE_CACHE_EMPTY: std::sync::atomic::AtomicPtr<u8> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
#[allow(clippy::declare_interior_mutable_const)]
const LARGE_CACHE_ROW: [std::sync::atomic::AtomicPtr<u8>; LARGE_CACHE_SLOTS] = [LARGE_CACHE_EMPTY; LARGE_CACHE_SLOTS];
static LARGE_CACHE: [[std::sync::atomic::AtomicPtr<u8>; LARGE_CACHE_SLOTS]; LARGE_CACHE_CLASSES] = [LARGE_CACHE_ROW; LARGE_CACHE_CLASSES];
#[cfg(all(windows, not(feature = "system-alloc")))]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(addr: *mut std::ffi::c_void, size: usize, kind: u32, protect: u32) -> *mut std::ffi::c_void;
    fn VirtualFree(addr: *mut std::ffi::c_void, size: usize, kind: u32) -> i32;
}
#[cfg(all(not(target_arch = "wasm32"), not(feature = "system-alloc")))]
unsafe extern "C" {
    fn mi_is_in_heap_region(p: *const std::ffi::c_void) -> bool;
}
use std::alloc::GlobalAlloc as _;
impl CountingAlloc {
    /// Whether a block of `n` bytes belongs on the system heap.
    #[inline(always)]
    fn large(n: usize) -> bool {
        n >= LARGE_MIN.load(std::sync::atomic::Ordering::Relaxed) && n <= LARGE_MAX.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Whether a block of this layout is routed away from mimalloc. (An alignment above a page
    /// stays with mimalloc; alloc and dealloc both decide by the layout, so they agree.)
    #[inline(always)]
    fn routed(l: std::alloc::Layout) -> bool {
        Self::large(l.size()) && l.align() <= 4096
    }
    /// One routed block from the OS (page-aligned, zeroed) or the process heap.
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "system-alloc")))]
    #[inline(always)]
    unsafe fn os_alloc(l: std::alloc::Layout, zeroed: bool) -> *mut u8 {
        #[cfg(windows)]
        if LARGE_VIRTUAL.load(std::sync::atomic::Ordering::Relaxed) {
            // Sized up to its class, so a freed block fits any later request of the class.
            let class = l.size().div_ceil(LARGE_CACHE_GRAIN);
            if class < LARGE_CACHE_CLASSES && LARGE_CACHE_ON.load(std::sync::atomic::Ordering::Relaxed) {
                for slot in &LARGE_CACHE[class] {
                    if slot.load(std::sync::atomic::Ordering::Relaxed).is_null() {
                        continue;
                    }
                    let p = slot.swap(std::ptr::null_mut(), std::sync::atomic::Ordering::AcqRel);
                    if !p.is_null() {
                        LARGE_CACHE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if zeroed {
                            // SAFETY: the block is `class * GRAIN >= l.size()` committed bytes.
                            unsafe { p.write_bytes(0, l.size()) };
                        }
                        return p;
                    }
                }
            }
            // MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE. Fresh pages are zero.
            return unsafe { VirtualAlloc(std::ptr::null_mut(), class * LARGE_CACHE_GRAIN, 0x3000, 0x04) as *mut u8 };
        }
        unsafe { if zeroed { std::alloc::System.alloc_zeroed(l) } else { std::alloc::System.alloc(l) } }
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "system-alloc")))]
    #[inline(always)]
    unsafe fn os_dealloc(p: *mut u8, l: std::alloc::Layout) {
        #[cfg(windows)]
        if LARGE_VIRTUAL.load(std::sync::atomic::Ordering::Relaxed) {
            let class = l.size().div_ceil(LARGE_CACHE_GRAIN);
            if class < LARGE_CACHE_CLASSES && LARGE_CACHE_ON.load(std::sync::atomic::Ordering::Relaxed) {
                for slot in &LARGE_CACHE[class] {
                    if slot.load(std::sync::atomic::Ordering::Relaxed).is_null()
                        && slot.compare_exchange(std::ptr::null_mut(), p, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Relaxed).is_ok()
                    {
                        return;
                    }
                }
            }
            // MEM_RELEASE: the whole reservation, address space included.
            unsafe { VirtualFree(p as *mut std::ffi::c_void, 0, 0x8000) };
            return;
        }
        unsafe { std::alloc::System.dealloc(p, l) }
    }
    /// Gives every cached routed block back to the OS (the allocator trim calls it every few
    /// seconds). Returns the number of blocks released.
    pub fn flush_large_cache() -> usize {
        #[allow(unused_mut)]
        let mut n = 0;
        #[cfg(all(windows, not(feature = "system-alloc")))]
        for row in &LARGE_CACHE {
            for slot in row {
                if slot.load(std::sync::atomic::Ordering::Relaxed).is_null() {
                    continue;
                }
                let p = slot.swap(std::ptr::null_mut(), std::sync::atomic::Ordering::AcqRel);
                if !p.is_null() {
                    // SAFETY: a block this cache owns: allocated by `VirtualAlloc`, freed by its user.
                    unsafe { VirtualFree(p as *mut std::ffi::c_void, 0, 0x8000) };
                    n += 1;
                }
            }
        }
        n
    }
    #[inline(always)]
    unsafe fn inner_alloc(l: std::alloc::Layout, zeroed: bool) -> *mut u8 {
        #[cfg(all(not(target_arch = "wasm32"), not(feature = "system-alloc")))]
        if Self::routed(l) {
            let p = unsafe { Self::os_alloc(l, zeroed) };
            if !p.is_null() {
                LARGE_LIVE.fetch_add(l.size() as i64, std::sync::atomic::Ordering::Relaxed);
                LARGE_BLOCKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                LARGE_ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return p;
        }
        unsafe { if zeroed { INNER.alloc_zeroed(l) } else { INNER.alloc(l) } }
    }
    /// Frees to the heap the block came from. A block in the range is the OS's (or the system
    /// heap's) unless mimalloc knows the address (allocated before the range was set).
    #[inline(always)]
    unsafe fn inner_dealloc(p: *mut u8, l: std::alloc::Layout) {
        #[cfg(all(not(target_arch = "wasm32"), not(feature = "system-alloc")))]
        if Self::routed(l) && !unsafe { mi_is_in_heap_region(p as *const std::ffi::c_void) } {
            LARGE_LIVE.fetch_sub(l.size() as i64, std::sync::atomic::Ordering::Relaxed);
            LARGE_BLOCKS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            return unsafe { Self::os_dealloc(p, l) };
        }
        unsafe { INNER.dealloc(p, l) }
    }
}
unsafe impl std::alloc::GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        HEAP_LIVE.fetch_add(l.size() as i64, std::sync::atomic::Ordering::Relaxed);
        HEAP_ALLOCATED.fetch_add(l.size() as u64, std::sync::atomic::Ordering::Relaxed);
        let p = unsafe { Self::inner_alloc(l, false) };
        if heaptrace::on() {
            heaptrace::alloc(p, l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        HEAP_LIVE.fetch_sub(l.size() as i64, std::sync::atomic::Ordering::Relaxed);
        if heaptrace::on() {
            heaptrace::free(p);
        }
        unsafe { Self::inner_dealloc(p, l) }
    }
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        HEAP_LIVE.fetch_add(l.size() as i64, std::sync::atomic::Ordering::Relaxed);
        HEAP_ALLOCATED.fetch_add(l.size() as u64, std::sync::atomic::Ordering::Relaxed);
        let p = unsafe { Self::inner_alloc(l, true) };
        if heaptrace::on() {
            heaptrace::alloc(p, l.size());
        }
        p
    }
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
        HEAP_LIVE.fetch_add(n as i64 - l.size() as i64, std::sync::atomic::Ordering::Relaxed);
        HEAP_ALLOCATED.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        let on = heaptrace::on();
        if on {
            heaptrace::free(p);
        }
        // A block entering, leaving or inside the system-heap range moves by hand (the two heaps
        // cannot resize each other's blocks); everything else is mimalloc's own realloc.
        // SAFETY: `n` is a valid size for `l`'s alignment (GlobalAlloc::realloc's contract).
        let nl = unsafe { std::alloc::Layout::from_size_align_unchecked(n, l.align()) };
        let q = if Self::routed(l) || Self::routed(nl) {
            let q = unsafe { Self::inner_alloc(nl, false) };
            if !q.is_null() {
                unsafe {
                    std::ptr::copy_nonoverlapping(p, q, l.size().min(n));
                    Self::inner_dealloc(p, l);
                }
            }
            q
        } else {
            unsafe { INNER.realloc(p, l, n) }
        };
        if on {
            heaptrace::alloc(q, n);
        }
        q
    }
}
#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;
// Dev: `OPENHL_HEAP_TRACE=<KiB>` names the holders of large live allocations (RC48 RAM work).
mod heaptrace;

use hlassets::{gamedb::GameDb, locate, pak};

mod anim;
// HL's AnimBP AnimDynamics on piece dangle bones: hair / hat / dress / scarf secondary motion.
mod animdyn;
// M4 character customization: avatar builder + creator (native: reads the cache via hlassets).
#[cfg(not(target_arch = "wasm32"))]
mod appearance;
#[cfg(not(target_arch = "wasm32"))]
mod assets_cmd;
// M5b music (kira/cpal + the game install): native only.
#[cfg(not(target_arch = "wasm32"))]
mod audio;
mod bindings;
mod camera;
// Bot `frame` step: scripted screenshot framing on an NPC / object / point.
mod camframe;
// Dev-only cinematic camera paths + frame capture for trailer footage (bot `cine` step).
mod cine;
// Day and night on the server's game clock (docs/design/visuals.md): native only.
#[cfg(not(target_arch = "wasm32"))]
mod daynight;
// HL's deferred decals as projector boxes (docs/design/asset-gaps.md).
mod decals;
#[cfg(not(target_arch = "wasm32"))]
mod video_convert;
mod hlmaterial;
// Main-world copies of uploaded world meshes released (docs/design/hardware-scaling.md §6).
mod meshmem;
// The player launcher (docs/design/launcher.md): `openhl` with no arguments, or
// the hidden `--launcher-test <step>` used to screenshot it. Never runs for any
// other subcommand.
#[cfg(not(target_arch = "wasm32"))]
mod launcher;
// Phase 3 of docs/design/runtime-assets.md: native skeletal meshes / clips (reads the install).
#[cfg(not(target_arch = "wasm32"))]
mod skel_native;
mod skin_compact;
// M3 multiplayer client + bots (lightyear/UDP): native only.
#[cfg(not(target_arch = "wasm32"))]
mod net;
// Server content packs (docs/design/content-packs.md): consent, download, disarm, cache, use.
#[cfg(not(target_arch = "wasm32"))]
mod packs;
// Floo fast travel + map screen (docs/design/floo-map.md): needs hlassets' gamedb (native only),
// and is networked-only (server-authoritative), so it lives next to `net`.
#[cfg(not(target_arch = "wasm32"))]
mod floo;
// Dungeons & separate worlds (docs/design/dungeons.md): same posture as `floo` (networked-only,
// needs hlassets' gamedb), lives next to it.
#[cfg(not(target_arch = "wasm32"))]
mod dungeons;
// World interactivity: collectibles & puzzles (docs/design/collectibles.md): same posture as
// `floo`/`dungeons` (networked-only, needs hlassets' gamedb), lives next to them.
#[cfg(not(target_arch = "wasm32"))]
mod collect;
// Gear / inventory / vendors / potions (roadmap item 7, docs/design/gear-inventory.md): same
// posture as `floo`/`dungeons`/`collect` (networked-only, server-authoritative).
#[cfg(not(target_arch = "wasm32"))]
mod inventory;
// Room of Requirement decorating (protocol 0038): per-player Rooms, HL decor, HL's conjuration HUD.
#[cfg(not(target_arch = "wasm32"))]
mod ror;
// Potions, gathering & magical beasts (docs/design/potions-gathering.md): networked-only,
// server-authoritative, like `inventory`.
#[cfg(not(target_arch = "wasm32"))]
mod gathering;
// Spell ↔ world interactions (docs/design/spell-world-interactions.md): draws the server's
// frozen / burning / broken world objects and ground marks; networked, native only.
#[cfg(not(target_arch = "wasm32"))]
mod worldfx;
#[cfg(not(target_arch = "wasm32"))]
mod objects;
// Alohomora: the padlock minigame + its server unlock (docs/design/spell-world-interactions.md).
#[cfg(not(target_arch = "wasm32"))]
mod alohomora;
// Utility spells (Lumos, Revelio): input, wand light, followers, the Revelio pulse.
#[cfg(not(target_arch = "wasm32"))]
mod utility;
// Flying Keys (HL COM_19 Daedalian Keys): the server's shared keys, the slap.
mod flykeys;
// Spell doors (Depulso doors, Revelio hidden ways): follow the server, open the way.
#[cfg(not(target_arch = "wasm32"))]
mod spelldoors;
// School life (docs/design/progression.md §1A): timetable HUD, lessons, House Cup, curfew.
#[cfg(not(target_arch = "wasm32"))]
mod school;
// Quests, tasks, achievements, collections (docs/design/rp-loop.md).
mod quests;
// Hardware scaling (docs/design/hardware-scaling.md): detection, quality tiers, the overload governor.
#[cfg(not(target_arch = "wasm32"))]
mod hw;
// In-game glitch tagger (docs/DEVELOPING.md "Glitch tagger"): pick, note, JSONL log + screenshot.
#[cfg(not(target_arch = "wasm32"))]
mod glitchtag;
#[cfg(not(target_arch = "wasm32"))]
mod loadscreen;
#[cfg(not(target_arch = "wasm32"))]
mod perf;
#[cfg(not(target_arch = "wasm32"))]
mod play;
// Machine-safety watchdog: self-close on RAM exhaustion / frame-rate collapse (native only).
#[cfg(not(target_arch = "wasm32"))]
mod safety;
// Release support: log/crash files, `openhl report`, `openhl prepare` (docs/release/RELEASE.md).
#[cfg(not(target_arch = "wasm32"))]
mod release;
mod render;
// Untrusted PNGs (server banners) decoded with limits (docs/design/security.md).
#[cfg(not(target_arch = "wasm32"))]
mod safe_png;
mod shot;
// Main-thread stack dump on a long main-world stall (research/mainthread-freeze.md).
mod stalldump;
// Window focus policy: the game never takes focus by itself (background windows never activate).
#[cfg(not(target_arch = "wasm32"))]
mod winfocus;
// Monitor hot-unplug survival: windows outlive the display they were on (render-142).
#[cfg(not(target_arch = "wasm32"))]
mod monitor_guard;
// SFX & ambience (docs/design/sfx.md): kira/cpal + the game install, native only.
#[cfg(not(target_arch = "wasm32"))]
mod sfx;
mod spellvfx;
#[cfg(not(target_arch = "wasm32"))]
mod terrain;
// Packed vertex formats (docs/design/hl-pipeline-parity.md §7.1): snorm frames + exact half UVs.
mod vpack;
// Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"): uses `objects::wind` + `sfx`, native only.
#[cfg(not(target_arch = "wasm32"))]
mod weather;
#[cfg(not(target_arch = "wasm32"))]
mod texstream;
// Dedicated, demand-ordered install-read threads for texstream (cache v14).
#[cfg(not(target_arch = "wasm32"))]
mod texpool;
// Long-jump transitions: HL's fast-travel curtain (docs/design/transitions.md).
#[cfg(not(target_arch = "wasm32"))]
mod transit;
// Traversal polish, client side (door push).
mod traverse;
// Player emotes, sitting and interaction clips (shared::social).
#[cfg(not(target_arch = "wasm32"))]
mod social;
// Stream G: restyling at the salon / Ollivanders on the M4 creator; the server's wardrobe into the local look.
#[cfg(not(target_arch = "wasm32"))]
mod restyle;
// HL's real UMG widget layouts (docs/design/hl-ui.md): decoder CLI + bevy_ui runtime.
#[cfg(not(target_arch = "wasm32"))]
mod hlui;
// HL's own UI look (fonts, frames, progress bar, spinner), read from the install at runtime.
#[cfg(not(target_arch = "wasm32"))]
mod ui_theme;
mod viewer;
#[cfg(not(target_arch = "wasm32"))]
mod water;
mod world;
// M4c voices (kira spatial + the game install): native only.
#[cfg(not(target_arch = "wasm32"))]
mod voice;
// M9 voice chat (docs/design/M9-voice-chat.md): mic capture, Opus, relay, 3D playback. Native only.
#[cfg(not(target_arch = "wasm32"))]
mod eyes;
// HL facial animation: per-head face layer arbiter (idle/expression/lip-sync/blinks/saccades).
#[cfg(not(target_arch = "wasm32"))]
mod face;
mod footik;
mod lookat;
mod voicechat;

#[cfg(target_arch = "wasm32")]
mod fsa;
#[cfg(target_arch = "wasm32")]
mod idb;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(target_arch = "wasm32")]
fn main() {
    web::main();
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    release::install_panic_hook();
    match std::env::args().nth(1).as_deref() {
        // The exit-notice helper (release.rs): one message box, no GPU lock, no window of ours.
        Some(release::NOTICE_ARG) => return release::notice_main(std::env::args().skip(2)),
        // The error-report sender (release/autoreport.rs): one dialog, then exit.
        Some(release::autoreport::SEND_ARG) => return release::autoreport::send_main(std::env::args().skip(2)),
        Some(release::autoreport::TEST_ARG) => return release::autoreport::test_main(),
        _ => {}
    }
    // A panic that unwinds out of the app (a Bevy system's panic is re-raised on this thread)
    // ends the process: a windowed session says so on screen (readiness audit H3).
    let body = || match std::env::args().nth(1).as_deref() {
        Some(release::NOTICE_TEST_ARG) => release::notice_test_main(std::env::args().skip(2)),
        _ => run(),
    };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_err() {
        release::crash_notice();
        std::process::exit(101);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run() {
    launcher::mark_process_start();
    render::adapter::apply_pipeline_cache_cap();
    // rc165-mem4 (dev builds with `--features memtrace`, `OPENHL_MEM_VMTRACE=1`): before any
    // other thread exists.
    #[cfg(feature = "memtrace")]
    hw::vmtrace::install();
    // Allocator options (hardware scaling, opt-in): before the app allocates in earnest.
    hw::configure_allocator();
    heaptrace::init();
    let cmd = std::env::args().nth(1);
    // An `openhl://join/<host>:<port>` link (a website's Play button) is the player launcher with
    // that server selected (launcher::link; checked strictly there, never run as a command).
    let link = launcher::link::from_args(&std::env::args().skip(1).collect::<Vec<_>>());
    let cmd = if link.is_some() { None } else { cmd };
    release::autoreport::set_app(if cmd.is_none() { bugreport::App::Launcher } else { bugreport::App::Client });
    if link.is_some() {
        // Started by Windows from the URL protocol: run from the install folder, as the shortcut does.
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf)) {
            let _ = std::env::set_current_dir(dir);
        }
    }
    // Every windowed mode is GPU-heavy: hold the lock for the whole process.
    // No subcommand (or `--launcher-test`) is the player launcher: it opens a
    // window too, same as any other mode below.
    let _gpu = match cmd.as_deref() {
        Some("doctor") | Some("music") | Some("assets") | Some("prepare") | Some("report") | Some("host") | Some("--version") | Some("version") | Some("--help") | Some("-h") | Some("help") => None,
        // M3 headless bots (`play ... --headless`) open no window and never touch the GPU.
        Some("play") if play::is_headless(&std::env::args().collect::<Vec<_>>()) => None,
        None | Some(_) => {
            release::set_windowed();
            // What an earlier run left (a crash, a hard exit) is offered now.
            release::autoreport::session_start();
            match (&link, gpu_lock_or_busy(link.is_none())) {
                (_, Ok(f)) => f,
                // OpenHL is already open: the link goes to its launcher, which selects the server.
                (Some(start), Err(())) => {
                    if let Err(e) = launcher::link::write_handoff(start) {
                        eprintln!("join link: couldn't hand it to the open OpenHL ({e})");
                    }
                    return;
                }
                (None, Err(())) => None,
            }
        }
    };
    // The world (level/play --world) is converted on demand from the game install by default
    // (docs/design/runtime-assets.md). `--cache` (or an explicit `--world-dir`) uses the
    // pre-exported hlconv cache instead (headless bots too: M4a, their collision matches the server's);
    // if the install can't be opened, the cache is the fallback.
    let args: Vec<String> = std::env::args().collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let world_cmd = matches!(cmd.as_deref(), Some("level") | Some("play")) && (has("--world") || has("--direct"));
    let direct = world_cmd && !has("--cache") && !has("--world-dir");
    if direct && let Err(e) = world::direct::enable() {
        if has("--direct") {
            eprintln!("--direct: {e:#}");
            std::process::exit(1);
        }
        eprintln!("direct world unavailable ({e:#}); using the pre-exported cache");
    }
    // M4d preview: `--season winter|spring|summer|fall`, `--holiday halloween|christmas`.
    let flag_val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let season = flag_val("--season").map(|v| world::seasons::Season::parse(&v).unwrap_or_else(|| panic!("unknown --season {v} (winter|spring|summer|fall)")));
    let holiday = flag_val("--holiday").map(|v| world::seasons::Holiday::parse(&v).unwrap_or_else(|| panic!("unknown --holiday {v} (halloween|christmas)")));
    world::seasons::set_preview(season, holiday);
    if cmd.is_none() || (cmd.as_deref() == Some("play") && has("--connect")) {
        world::seasons::set_online_session();
    }
    // Day/night: `--time HH:MM` (start of the local clock), `--time-scale x` (game minutes per
    // real second; 0 freezes). Online, the server's clock wins.
    let time = flag_val("--time").map(|v| daynight::parse_hhmm(&v).unwrap_or_else(|| panic!("--time {v}: HH:MM")));
    let time_scale = flag_val("--time-scale").map(|v| v.parse::<f32>().unwrap_or_else(|_| panic!("--time-scale {v}: a number")));
    daynight::set_preview(time, time_scale);
    let skip_vals: Vec<usize> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| matches!(a.as_str(), "--season" | "--holiday" | "--time" | "--time-scale"))
        .flat_map(|(i, _)| [i, i + 1])
        .collect();
    let kept: Vec<String> = args.iter().enumerate().filter(|(i, _)| !skip_vals.contains(i)).map(|(_, a)| a.clone()).collect();
    let rest = || kept.clone().into_iter().skip(2).filter(|a| a != "--direct" && a != "--cache");
    match cmd.as_deref() {
        // The player launcher: no subcommand (a double-click), or the hidden
        // `--launcher-test <step>` it reads for screenshotting itself. Every
        // other subcommand below is dispatched exactly as before.
        None => {
            if let Err(e) = launcher::main(std::env::args().skip(1)) {
                eprintln!("launcher: {e:#}");
                release::launcher_error_notice(&e);
                std::process::exit(1);
            }
        }
        Some("--launcher-test") => {
            if let Err(e) = launcher::main(std::env::args().skip(1)) {
                eprintln!("launcher: {e:#}");
                std::process::exit(1);
            }
        }
        Some("--version") | Some("version") => println!("{}", shared::version::describe(shared::net::PROTOCOL_ID)),
        // Headless first-run preparation + cache verify/repair (docs/release/RELEASE.md).
        Some("prepare") => {
            if let Err(e) = release::prepare_main(std::env::args().skip(2)) {
                eprintln!("prepare: {e:#}");
                release::autoreport::setup_failed(&format!("{e:#}"));
                std::process::exit(1);
            }
        }
        // RC83: host a server on this PC, as the launcher's Servers > Host does (testers, scripts).
        Some("host") => {
            if let Err(e) = launcher::host::main(std::env::args().skip(2)) {
                eprintln!("host: {e:#}");
                std::process::exit(1);
            }
        }
        // One text file to send with a bug report.
        Some("report") => {
            if let Err(e) = release::report_main(std::env::args().skip(2)) {
                eprintln!("report: {e:#}");
                std::process::exit(1);
            }
        }
        Some("doctor") => {
            if let Err(e) = doctor() {
                eprintln!("doctor: {e:#}");
                std::process::exit(1);
            }
        }
        Some("level") => {
            if let Err(e) = world::inspect::main(rest()) {
                eprintln!("level: {e:#}");
                std::process::exit(1);
            }
        }
        Some("play") => {
            if let Err(e) = play::main(rest()) {
                eprintln!("play: {e:#}");
                release::launcher_error_notice(&e);
                std::process::exit(1);
            }
        }
        // M4 character creator (docs/design/M4-customization.md).
        Some("create") => {
            let res = appearance::creator::main(std::env::args().skip(2));
            // Opened from the launcher: hand back to it (it waits for our GPU lock), selecting
            // whatever character a "Save & return" just saved (if any).
            if let Ok(screen) = std::env::var(launcher::RETURN_ENV) {
                let select = res.as_ref().ok().and_then(|n| n.clone());
                launcher::relaunch_on(&screen, select.as_deref());
            }
            if let Err(e) = res {
                eprintln!("create: {e:#}");
                std::process::exit(1);
            }
        }
        Some("view") => {
            if let Err(e) = viewer::main(std::env::args().skip(2)) {
                eprintln!("view: {e:#}");
                std::process::exit(1);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        Some("music") => {
            if let Err(e) = audio::browser::main(std::env::args().skip(2)) {
                eprintln!("music: {e:#}");
                std::process::exit(1);
            }
        }
        // M4c voices debug viewer (opens a window: needs the GPU lock, handled by the catch-all below).
        #[cfg(not(target_arch = "wasm32"))]
        Some("voice") => {
            if let Err(e) = viewer::voice_main(std::env::args().skip(2)) {
                eprintln!("voice: {e:#}");
                std::process::exit(1);
            }
        }
        Some("terrain") => {
            if let Err(e) = terrain::viewer::main(std::env::args().skip(2)) {
                eprintln!("terrain: {e:#}");
                std::process::exit(1);
            }
        }
        // HL's real UI screens, one at a time with sample data (docs/design/hl-ui.md); a window.
        #[cfg(not(target_arch = "wasm32"))]
        Some("uipreview") => {
            if let Err(e) = hlui::preview::main(std::env::args().skip(2)) {
                eprintln!("uipreview: {e:#}");
                std::process::exit(1);
            }
        }
        // Runtime asset core (docs/design/runtime-assets.md): probe / verify / index, no window.
        Some("assets") => {
            if let Err(e) = assets_cmd::main(std::env::args().skip(2)) {
                eprintln!("assets: {e:#}");
                std::process::exit(1);
            }
        }
        _ => println!(
            "openhl client\nusage: openhl                    launch the player launcher (point at your Hogwarts Legacy folder and play)\n       openhl prepare [--help] | openhl report [<file>] [--help] | openhl --version | openhl doctor | openhl view <mesh.glb> [--anim <anim.glb>]... | openhl create [--help] | openhl play [--help]"
        ),
    }
    // The session's error lines (and any panic it survived) are offered once, at exit.
    release::autoreport::session_end();
}

/// Only one game window at a time (`gpu_lock_or_busy`): waits for an exclusive lock on
/// `<platform data dir>/OpenHL/gpu.lock` (`%LOCALAPPDATA%\OpenHL` on Windows; never moved by
/// `OPENHL_HOME`). The OS drops it when the process exits (even on a crash), so it can't go
/// stale. `File::try_lock` is LockFileEx on Windows and flock on Linux/macOS. `wait` false (a join
/// link): `Err(())` at once when another OpenHL window holds it.
#[cfg(not(target_arch = "wasm32"))]
fn gpu_lock_or_busy(wait: bool) -> Result<Option<std::fs::File>, ()> {
    use std::fs::{OpenOptions, TryLockError};
    let dir = shared::paths::platform_home().unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("gpu.lock");
    let file = match OpenOptions::new().create(true).truncate(false).write(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gpu lock: cannot open {} ({e}); continuing without it", path.display());
            return Ok(None);
        }
    };
    let mut waited = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if !wait => return Err(()),
            Err(TryLockError::WouldBlock) => {
                if !waited {
                    eprintln!("another OpenHL window is open; waiting for it to close...");
                    waited = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            Err(TryLockError::Error(e)) => {
                eprintln!("gpu lock: {e}; continuing without it");
                return Ok(None);
            }
        }
    }
}

/// Prints what we found; each section reports its own failure and carries on.
#[cfg(not(target_arch = "wasm32"))]
fn doctor() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    println!("install root : {}", install.root.display());
    println!("store        : {}", install.store);
    println!("build id     : {}", install.build_id);
    match locate::cache_dir(&install.build_id) {
        Ok(d) => println!("cache dir    : {}", d.display()),
        Err(e) => println!("cache dir    : ERROR {e:#}"),
    }
    match hlassets::oodle::locate() {
        Ok(dll) => println!("oodle        : {dll}"),
        Err(e) => println!("oodle        : ERROR {e:#}"),
    }

    match pak::list_paks(&install) {
        Ok(paks) => {
            let total: usize = paks.iter().map(|p| p.entries).sum();
            println!("legacy paks  : {} retail, {total} entries (mods skipped)", paks.len());
            for p in &paks {
                println!(
                    "  {:<42} {:>4} {:>7} entries  encrypted={} compression={:?}",
                    p.path.file_name().unwrap_or_default().to_string_lossy(),
                    p.version.to_string(),
                    p.entries,
                    p.encrypted,
                    p.compression
                );
            }
        }
        Err(e) => println!("legacy paks  : ERROR {e:#}"),
    }

    match hlassets::iostore::index_install(&install.paks_dir) {
        Ok(ix) => println!("iostore      : {} containers, {} packages", ix.containers, ix.packages),
        Err(e) => println!("iostore      : ERROR {e:#}"),
    }

    match GameDb::open(&install) {
        Ok(db) => {
            println!("game db      : {}", db.source);
            let show = |r: anyhow::Result<i64>| r.map_or_else(|e| format!("ERROR {e:#}"), |n| n.to_string());
            println!("  tables          : {}", show(db.table_count()));
            println!("  fast travel     : {}", show(db.fast_travel_count()));
            println!("  locations       : {}", show(db.location_count()));
        }
        Err(e) if e.is::<pak::OodleRequired>() => {
            println!("game db      : BLOCKED (Oodle) {e}");
            println!("               set OPENHL_GAMEDB=<path to a .sqlite> for a dev fallback");
        }
        Err(e) => println!("game db      : ERROR {e:#}"),
    }
    Ok(())
}
