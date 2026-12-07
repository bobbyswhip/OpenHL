//! Main-thread stack dump on a long stall (research/mainthread-freeze.md).
//!
//! The 15–17 s cold-cache freezes ended within 0.2 s of a driver pipeline compile finishing, yet
//! nothing on the main thread's code paths was found to wait on one. When the main world has not
//! finished a frame for [`DEFAULT_AFTER_S`] (`OPENHL_STALL_DUMP_S`), a watcher thread samples
//! the main thread's call stack once per stall and logs it (WARN `stall dump:`), naming the wait
//! the next time it happens in play.
//!
//! In play (the world is up and nothing covers the view) the wait is [`PLAY_AFTER_S`]
//! (`OPENHL_STALL_DUMP_PLAY_S`): the 1.0.10 laptop report had fifteen 0.8-2 s freezes whose
//! `hitch:` fields explained nothing and no dump, as none reached 5 s. Those dumps are at least
//! [`PLAY_GAP_S`] apart and at most [`MAX_PLAY_DUMPS`] a session, and each says where both threads
//! were (`transit::watchdog`). Players have no PDB: the lines are module+offset, resolved against
//! the release's PDB afterwards.
//!
//! Cost: one atomic add per frame and a thread waking every 100 ms. The sample suspends the main
//! thread only for `GetThreadContext` and one copy of its live stack (no locks, no allocation
//! while suspended), then unwinds the copy with the OS unwinder and symbolises it with dbghelp off
//! the main thread (module+offset when no PDB is around, as for players). Windows x86_64 only;
//! elsewhere it logs that it is unavailable. `OPENHL_STALL_DUMP=0` turns it off.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use bevy::prelude::*;

/// Seconds without a finished main-world frame before the stack is sampled.
pub const DEFAULT_AFTER_S: f32 = 5.0;
/// The same in play.
pub const PLAY_AFTER_S: f32 = 0.5;
/// Seconds between two play dumps at least.
const PLAY_GAP_S: f32 = 20.0;
/// Dumps per session at most (long stalls / play freezes).
const MAX_DUMPS: u32 = 8;
const MAX_PLAY_DUMPS: u32 = 12;
/// Frames logged at most.
const MAX_FRAMES: usize = 64;

/// Main-world frames finished (bumped in `Last`).
static FRAME: AtomicU64 = AtomicU64::new(0);

fn frame_done() {
    FRAME.fetch_add(1, Relaxed);
}

/// `OPENHL_STALL_DUMP=0` off; `OPENHL_STALL_DUMP_S=<s>` the threshold (default 5; 0 = off).
fn threshold_s() -> Option<f32> {
    if std::env::var("OPENHL_STALL_DUMP").is_ok_and(|v| v == "0") {
        return None;
    }
    let s = std::env::var("OPENHL_STALL_DUMP_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(DEFAULT_AFTER_S);
    (s > 0.0).then_some(s)
}

/// `OPENHL_STALL_DUMP_PLAY_S=<s>`: the threshold in play (default 0.5; 0 = only the long one).
fn play_threshold_s(v: Option<&str>) -> Option<f32> {
    let s = v.and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(PLAY_AFTER_S);
    (s > 0.0).then_some(s)
}

/// Whether to sample now: `stalled` seconds without a frame, `in_play`, the two thresholds, and
/// what was already dumped (this stall: `dumped_long` / `dumped_play`; the session: `dumps`,
/// `play_dumps`; seconds since the last play dump). Returns `Some(true)` for a play dump,
/// `Some(false)` for a long one.
#[allow(clippy::too_many_arguments)]
fn due(stalled: f32, in_play: bool, after_s: f32, play_s: Option<f32>, dumped_long: bool, dumped_play: bool, dumps: u32, play_dumps: u32, since_play_dump_s: f32) -> Option<bool> {
    if !dumped_long && stalled >= after_s && dumps < MAX_DUMPS {
        return Some(false);
    }
    let play_s = play_s?;
    (in_play && !dumped_long && !dumped_play && stalled >= play_s && stalled < after_s && play_dumps < MAX_PLAY_DUMPS && since_play_dump_s >= PLAY_GAP_S).then_some(true)
}

pub struct StallDumpPlugin;

impl Plugin for StallDumpPlugin {
    fn build(&self, app: &mut App) {
        let Some(after_s) = threshold_s() else {
            info!("stall dump: off (OPENHL_STALL_DUMP)");
            return;
        };
        // Plugins build on the main thread: this is the thread to sample.
        let Some(target) = platform::Target::current() else {
            info!("stall dump: not available on this platform");
            return;
        };
        app.add_systems(Last, frame_done);
        let spawned = std::thread::Builder::new().name("stall-dump".into()).spawn(move || watch(target, after_s));
        if spawned.is_err() {
            warn!("stall dump: could not start its thread");
        }
    }
}

fn watch(mut target: platform::Target, after_s: f32) {
    let play_s = play_threshold_s(std::env::var("OPENHL_STALL_DUMP_PLAY_S").ok().as_deref());
    let (mut last, mut since, mut dumped, mut dumps) = (FRAME.load(Relaxed), Instant::now(), false, 0u32);
    let (mut dumped_play, mut play_dumps, mut last_play_dump) = (false, 0u32, None::<Instant>);
    let mut frames = [0u64; MAX_FRAMES];
    loop {
        let slept = Instant::now();
        std::thread::sleep(Duration::from_millis(100));
        let f = FRAME.load(Relaxed);
        // This thread overslept by seconds: the whole process stood still (system sleep), which is
        // no main-thread stall; the wait starts afresh.
        if slept.elapsed() >= Duration::from_secs(3) {
            (last, since, dumped, dumped_play) = (f, Instant::now(), false, false);
            continue;
        }
        if f != last {
            (last, since, dumped, dumped_play) = (f, Instant::now(), false, false);
            continue;
        }
        let stalled = since.elapsed().as_secs_f32();
        let since_play = last_play_dump.map_or(f32::INFINITY, |t| t.elapsed().as_secs_f32());
        // Closing is no play: the world being taken down takes longer than a frame.
        let in_play = crate::safety::in_play() && crate::shot::EXIT_SEEN.get().is_none();
        let Some(play) = due(stalled, in_play, after_s, play_s, dumped, dumped_play, dumps, play_dumps, since_play) else { continue };
        let which = if play {
            dumped_play = true;
            play_dumps += 1;
            last_play_dump = Some(Instant::now());
            format!("play dump {play_dumps} of at most {MAX_PLAY_DUMPS}")
        } else {
            dumped = true;
            dumps += 1;
            format!("dump {dumps} of at most {MAX_DUMPS}")
        };
        let threads = crate::transit::watchdog::where_threads();
        let n = target.capture(&mut frames);
        // A frame finishing during the sample means the stack may be the resumed thread's.
        let steady = FRAME.load(Relaxed) == last;
        if n == 0 {
            warn!("stall dump: no frame for {stalled:.1} s ({threads}); the main thread's stack could not be sampled");
            continue;
        }
        let lines = platform::symbolise(&frames[..n]);
        warn!(
            "stall dump: no main-world frame for {stalled:.1} s ({which}{}); {threads}; main thread stack, innermost first:\n{}",
            if steady { "" } else { "; a frame finished while sampling, the stack may be stale" },
            lines.join("\n")
        );
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod platform {
    use core::ptr::null_mut;
    use std::sync::Once;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext, IMAGEHLP_LINEW64, RtlLookupFunctionEntry, RtlVirtualUnwind, SYMBOL_INFOW, SYMOPT_DEFERRED_LOADS, SYMOPT_LOAD_LINES, SymFromAddrW, SymGetLineFromAddrW64, SymInitializeW, SymSetOptions, UNW_FLAG_NHANDLER,
    };
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetCurrentThreadStackLimits, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME};

    /// SYMOPT_UNDNAME (not exported by windows-sys under that name).
    const SYMOPT_UNDNAME: u32 = 0x2;
    /// Largest stack copy (the live part of the main thread's stack, from RSP up).
    const STACK_COPY_MAX: usize = 8 << 20;
    /// Zeroed slack past the copy: the unwinder may read a little above the last frame.
    const SLACK: usize = 64 << 10;

    /// GetThreadContext wants a 16-byte aligned CONTEXT.
    #[repr(C, align(16))]
    struct Ctx(CONTEXT);

    /// The sampled thread: its handle, stack bounds and a buffer for the stack copy.
    pub struct Target {
        thread: usize,
        lo: usize,
        hi: usize,
        buf: Vec<u8>,
    }

    impl Target {
        /// The calling thread.
        pub fn current() -> Option<Self> {
            // SAFETY: plain Win32 calls on the current thread; the handle is checked.
            unsafe {
                let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, GetCurrentThreadId());
                if h.is_null() {
                    return None;
                }
                let (mut lo, mut hi) = (0usize, 0usize);
                GetCurrentThreadStackLimits(&mut lo, &mut hi);
                if hi <= lo {
                    return None;
                }
                let size = (hi - lo).min(STACK_COPY_MAX);
                Some(Target { thread: h as usize, lo, hi, buf: vec![0u8; size + SLACK] })
            }
        }

        /// The thread's return addresses (its instruction pointer first) into `out`; their count.
        pub fn capture(&mut self, out: &mut [u64]) -> usize {
            let h = self.thread as HANDLE;
            // SAFETY: between SuspendThread and ResumeThread only a syscall and a memcpy of the
            // suspended thread's live stack run (no locks, no allocation: the target may hold the
            // heap or loader lock). The copy stays inside the stack bounds taken on that thread.
            let (ctx, rsp, len) = unsafe {
                let mut ctx: Ctx = core::mem::zeroed();
                ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
                if SuspendThread(h) == u32::MAX {
                    return 0;
                }
                let ok = GetThreadContext(h, &mut ctx.0) != 0;
                let rsp = ctx.0.Rsp as usize;
                let mut len = 0;
                if ok && rsp >= self.lo && rsp < self.hi {
                    len = (self.hi - rsp).min(self.buf.len() - SLACK);
                    core::ptr::copy_nonoverlapping(rsp as *const u8, self.buf.as_mut_ptr(), len);
                }
                ResumeThread(h);
                if !ok || len == 0 {
                    return 0;
                }
                (ctx.0, rsp, len)
            };
            // Unwind the copy: every register pointing into the live stack is moved into the copy
            // (also after each step, as restored registers come from the copy).
            self.buf[len..].fill(0);
            let (real_lo, real_hi) = (rsp as u64, (rsp + len) as u64);
            let copy_lo = self.buf.as_ptr() as u64;
            let copy_hi = copy_lo + len as u64;
            let rebase = |c: &mut CONTEXT| {
                for r in [&mut c.Rax, &mut c.Rcx, &mut c.Rdx, &mut c.Rbx, &mut c.Rsp, &mut c.Rbp, &mut c.Rsi, &mut c.Rdi, &mut c.R8, &mut c.R9, &mut c.R10, &mut c.R11, &mut c.R12, &mut c.R13, &mut c.R14, &mut c.R15] {
                    if *r >= real_lo && *r < real_hi {
                        *r = *r - real_lo + copy_lo;
                    }
                }
            };
            let mut c = ctx;
            rebase(&mut c);
            let mut n = 0;
            while n < out.len() {
                let ip = c.Rip;
                if ip == 0 {
                    break;
                }
                out[n] = ip;
                n += 1;
                // SAFETY: the unwinder reads the copy (RSP and the frame register are inside it,
                // checked below; SLACK covers reads just past its end).
                unsafe {
                    let mut base = 0u64;
                    let f = RtlLookupFunctionEntry(ip, &mut base, null_mut());
                    if f.is_null() {
                        // A leaf: the return address is at [RSP].
                        if c.Rsp < copy_lo || c.Rsp + 8 > copy_hi {
                            break;
                        }
                        c.Rip = (c.Rsp as *const u64).read_unaligned();
                        c.Rsp += 8;
                    } else {
                        let (mut data, mut frame) = (null_mut(), 0u64);
                        RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, ip, f, &mut c, &mut data, &mut frame, null_mut());
                    }
                }
                rebase(&mut c);
                if c.Rsp < copy_lo || c.Rsp >= copy_hi {
                    break;
                }
            }
            n
        }
    }

    // The handle is only used from the watcher thread.
    unsafe impl Send for Target {}

    fn wide(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// One line per address: module+offset, and symbol+displacement (file:line) when dbghelp finds
    /// them (the PDB next to the exe or at its build path; players have none).
    pub fn symbolise(addrs: &[u64]) -> Vec<String> {
        static INIT: Once = Once::new();
        // SAFETY: dbghelp is used from this (the stall-dump) thread only; buffers are sized and
        // aligned for SYMBOL_INFOW + MAX name.
        unsafe {
            let process = GetCurrentProcess();
            INIT.call_once(|| {
                SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES);
                // The exe's own folder first (a PDB copied next to it), then dbghelp's defaults.
                let dir: Vec<u16> = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
                    .map_or_else(Vec::new, |d| d.encode_utf16().chain([0]).collect());
                let ok = SymInitializeW(process, if dir.is_empty() { core::ptr::null() } else { dir.as_ptr() }, 1);
                if ok == 0 {
                    bevy::log::warn!("stall dump: dbghelp SymInitializeW failed ({})", std::io::Error::last_os_error());
                }
            });
            const NAME: usize = 512;
            let words = (core::mem::size_of::<SYMBOL_INFOW>() + NAME * 2).div_ceil(8);
            let mut sym_buf = vec![0u64; words];
            addrs
                .iter()
                .enumerate()
                .map(|(i, &a)| {
                    // Return addresses point after the call: look the call itself up.
                    let q = if i == 0 { a } else { a.saturating_sub(1) };
                    let mut module = String::from("?");
                    let mut hmod = core::ptr::null_mut();
                    if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, q as usize as *const u16, &mut hmod) != 0 {
                        let mut name = [0u16; 260];
                        let len = GetModuleFileNameW(hmod, name.as_mut_ptr(), name.len() as u32) as usize;
                        let path = wide(&name[..len.min(name.len())]);
                        let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned();
                        module = format!("{file}+0x{:x}", a - hmod as u64);
                    }
                    sym_buf.fill(0);
                    let sym = sym_buf.as_mut_ptr() as *mut SYMBOL_INFOW;
                    (*sym).SizeOfStruct = core::mem::size_of::<SYMBOL_INFOW>() as u32;
                    (*sym).MaxNameLen = NAME as u32;
                    let mut disp = 0u64;
                    let mut out = format!("  #{i:<2} 0x{a:016x} {module}");
                    if SymFromAddrW(process, q, &mut disp, sym) != 0 {
                        let len = ((*sym).NameLen as usize).min(NAME);
                        let name = core::slice::from_raw_parts(core::ptr::addr_of!((*sym).Name) as *const u16, len);
                        out.push_str(&format!(" {}+0x{disp:x}", String::from_utf16_lossy(name)));
                        let mut line: IMAGEHLP_LINEW64 = core::mem::zeroed();
                        line.SizeOfStruct = core::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
                        let mut ld = 0u32;
                        if SymGetLineFromAddrW64(process, q, &mut ld, &mut line) != 0 && !line.FileName.is_null() {
                            let mut l = 0;
                            while *line.FileName.add(l) != 0 && l < 1024 {
                                l += 1;
                            }
                            let f = String::from_utf16_lossy(core::slice::from_raw_parts(line.FileName, l));
                            out.push_str(&format!(" ({f}:{})", line.LineNumber));
                        }
                    } else if module.contains(".exe+") {
                        out.push_str(&format!(" (no symbol: {})", std::io::Error::last_os_error()));
                    }
                    out
                })
                .collect()
        }
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
mod platform {
    pub struct Target;

    impl Target {
        pub fn current() -> Option<Self> {
            None
        }

        pub fn capture(&mut self, _out: &mut [u64]) -> usize {
            0
        }
    }

    pub fn symbolise(_addrs: &[u64]) -> Vec<String> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_freezes_are_sampled_early_and_sparingly() {
        let inf = f32::INFINITY;
        // In play: at 0.5 s, once per stall, 20 s apart, 12 a session.
        assert_eq!(due(0.4, true, 5.0, Some(0.5), false, false, 0, 0, inf), None);
        assert_eq!(due(0.6, true, 5.0, Some(0.5), false, false, 0, 0, inf), Some(true));
        assert_eq!(due(0.9, true, 5.0, Some(0.5), false, true, 0, 1, 0.3), None);
        assert_eq!(due(0.6, true, 5.0, Some(0.5), false, false, 0, 1, 5.0), None);
        assert_eq!(due(0.6, true, 5.0, Some(0.5), false, false, 0, MAX_PLAY_DUMPS, inf), None);
        // Loading: only the long one. A stall that goes on gets the long dump too.
        assert_eq!(due(3.0, false, 5.0, Some(0.5), false, false, 0, 0, inf), None);
        assert_eq!(due(5.1, true, 5.0, Some(0.5), false, true, 0, 1, 4.5), Some(false));
        assert_eq!(due(6.0, true, 5.0, Some(0.5), true, true, 1, 1, 5.0), None);
        assert_eq!(due(6.0, false, 5.0, None, false, false, MAX_DUMPS, 0, inf), None);
        assert_eq!(play_threshold_s(None), Some(PLAY_AFTER_S));
        assert_eq!(play_threshold_s(Some("0")), None);
        assert_eq!(play_threshold_s(Some("1.5")), Some(1.5));
    }

    /// The frame counter system initialises and runs in a World.
    #[test]
    fn frame_counter_runs_in_a_world() {
        let mut app = App::new();
        app.add_systems(Last, frame_done);
        let before = FRAME.load(Relaxed);
        app.update();
        assert!(FRAME.load(Relaxed) > before);
    }

    /// A thread parked in a channel receive is sampled and unwound through its own frames, and
    /// the thread keeps running afterwards (it was resumed).
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn samples_a_blocked_thread() {
        /// The frame the sampled thread is parked in. Never inlined, and the receive is not in tail
        /// position (black_box keeps a use after it), so a real frame of this function is on the stack.
        #[inline(never)]
        fn openhl_stalldump_test_wait(rx: &std::sync::mpsc::Receiver<()>) {
            std::hint::black_box(rx.recv()).ok();
            std::hint::black_box(());
        }
        let wait_fn = openhl_stalldump_test_wait as fn(&std::sync::mpsc::Receiver<()>) as usize as u64;
        let (tx_target, rx_target) = std::sync::mpsc::channel();
        let (tx_go, rx_go) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            tx_target.send(platform::Target::current().expect("target")).unwrap();
            openhl_stalldump_test_wait(&rx_go);
            42
        });
        let mut target = rx_target.recv().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let mut frames = [0u64; MAX_FRAMES];
        let n = target.capture(&mut frames);
        let lines = platform::symbolise(&frames[..n]);
        let text = lines.join("\n");
        assert!(n >= 4, "unwound {n} frames:\n{text}");
        // Release builds inline and the linker folds identical functions (ICF), so PDB names of the
        // Rust frames can be another function's. Check by address instead: one return address lies
        // inside the wait function's own body (the receive it calls, possibly inlined into it), and
        // the unwind continues past it to the OS thread start.
        let in_wait = frames[1..n].iter().any(|&a| a > wait_fn && a - wait_fn < 0x4000);
        assert!(in_wait, "no frame returns into the wait function at 0x{wait_fn:016x}:\n{text}");
        assert!(text.contains("RtlUserThreadStart"), "the unwind reaches the thread start:\n{text}");
        // Unoptimised builds keep the real names: the receive and the test's own module path.
        #[cfg(debug_assertions)]
        assert!(text.contains("recv") && text.contains("stalldump"), "the waiting call chain is named:\n{text}");
        tx_go.send(()).unwrap();
        assert_eq!(t.join().unwrap(), 42, "the sampled thread was resumed");
    }
}
