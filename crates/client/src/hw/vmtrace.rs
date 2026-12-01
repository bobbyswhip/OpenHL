//! Virtual-memory call trace (rc165-mem4; dev builds with `--features memtrace` only, and off
//! until its variable is set; a shipped client does not contain this module): who reserves, commits and
//! gives back address space in this process, whatever component asks (the Rust heap's
//! allocator, the GPU driver, a C library).
//!
//! `OPENHL_MEM_VMTRACE=1`: first thing in `main` the three ntdll system-call stubs every
//! user-mode virtual-memory request goes through (`NtAllocateVirtualMemory`,
//! `NtAllocateVirtualMemoryEx`, `NtFreeVirtualMemory`) are redirected to counters in this module,
//! which then make the same system call. Recorded without allocating:
//! - totals and a size histogram of reserve / commit / decommit / release calls and bytes (the
//!   allocator's commit churn, measured at the OS boundary);
//! - every reservation of 8-128 MiB with its call stack, its later commits and whether it was
//!   released (the "32 MiB regions" of rc164: which code owns them);
//! - one commit and one decommit call in `OPENHL_MEM_VMTRACE_SAMPLE` (default 16) with its stack.
//!
//! A background thread logs `mem vmtrace` lines every `OPENHL_MEM_VMTRACE_EVERY_S` (default 60):
//! rates since the last report, live reservations grouped by the code that made them, and the
//! call sites with the most committed / decommitted bytes. Nothing here runs, and ntdll is not
//! touched, unless the variable is set. x86-64 Windows only.

/// Whether the trace was asked for.
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MEM_VMTRACE").is_ok_and(|v| v.trim() == "1"))
}

/// Reservations of this size range are recorded one by one.
pub const TRACK_MIN: usize = 8 << 20;
pub const TRACK_MAX: usize = 128 << 20;

/// Histogram bucket of a request size: 0 = up to 64 KiB, then one per doubling, the last = 1 GiB
/// and up.
pub const BUCKETS: usize = 16;
pub fn bucket(bytes: usize) -> usize {
    let kib64 = bytes.div_ceil(64 << 10).max(1);
    ((usize::BITS - (kib64 - 1).leading_zeros()) as usize).min(BUCKETS - 1)
}
/// Upper bound of a bucket, for the log (`64K`, `128K`, ... `>=1G`).
pub fn bucket_name(b: usize) -> String {
    if b >= BUCKETS - 1 {
        return ">=1G".into();
    }
    let kib = 64usize << b;
    if kib >= 1024 { format!("{}M", kib / 1024) } else { format!("{kib}K") }
}

/// Frames that only say "memory was requested": the grouping key skips them. `s` is
/// `module!symbol` (or `module+offset`).
pub fn boring(s: &str) -> bool {
    const STARTS: [&str; 22] = ["mi_", "_mi_", "<alloc::", "<core::", "<std::", "alloc::", "core::", "std::", "hashbrown", "smallvec", "__rust", "VirtualAlloc", "VirtualFree", "NtAllocate", "NtFree", "ZwAllocate", "ZwFree", "RtlCapture", "memcpy", "memmove", "bytemuck", "enum2$<core"];
    const HAS: [&str; 12] = ["raw_vec", "CountingAlloc", "GlobalAlloc", "vmtrace", "heaptrace", "spec_from", "spec_extend", "::to_vec", "::to_owned", "::clone", "::collect", "::from_iter"];
    let f = s.rsplit_once('!').map_or(s, |x| x.1);
    STARTS.iter().any(|k| f.starts_with(k)) || HAS.iter().any(|k| f.contains(k))
}

/// A symbol as dbghelp names it, readable: Rust's v0 names (`RNvNt...`, the leading underscore
/// dropped by dbghelp) demangled without their hashes, and cut to 120 characters.
pub fn demangled(sym: &str) -> String {
    let s = if sym.starts_with('R') && sym.len() > 3 { format!("{:#}", rustc_demangle::demangle(&format!("_{sym}"))) } else { sym.to_owned() };
    let s = if s.starts_with("_R") { sym.to_owned() } else { s };
    if s.len() > 120 { format!("{}...", s.chars().take(117).collect::<String>()) } else { s }
}

/// Grouping key of a symbolised stack: its first `n` frames that are not allocator plumbing.
pub fn key(symbols: &[String], n: usize) -> String {
    let k: Vec<&str> = symbols.iter().map(String::as_str).filter(|s| !boring(s)).take(n).collect();
    if k.is_empty() { "(allocator frames only)".into() } else { k.join(" < ") }
}

#[cfg(all(windows, target_arch = "x86_64", not(feature = "system-alloc")))]
mod sys {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    const FRAMES: usize = 28;
    const REGIONS: usize = 4096;
    const SAMPLES: usize = 1 << 16;
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_DECOMMIT: u32 = 0x4000;
    const MEM_RELEASE: u32 = 0x8000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const u8) -> isize;
        fn GetProcAddress(module: isize, name: *const u8) -> *mut u8;
        fn VirtualAlloc(addr: *mut std::ffi::c_void, size: usize, kind: u32, protect: u32) -> *mut std::ffi::c_void;
        fn VirtualProtect(addr: *mut std::ffi::c_void, size: usize, protect: u32, old: *mut u32) -> i32;
        fn FlushInstructionCache(process: isize, addr: *const std::ffi::c_void, size: usize) -> i32;
        fn GetCurrentThreadId() -> u32;
        fn GetProcessId(process: isize) -> u32;
        fn GetCurrentProcessId() -> u32;
        fn GetModuleHandleExW(flags: u32, addr: *const u16, module: *mut isize) -> i32;
        fn GetModuleFileNameW(module: isize, name: *mut u16, size: u32) -> u32;
        fn RtlCaptureStackBackTrace(skip: u32, n: u32, frames: *mut *mut std::ffi::c_void, hash: *mut u32) -> u16;
    }

    type AllocFn = unsafe extern "system" fn(isize, *mut usize, usize, *mut usize, u32, u32) -> i32;
    type AllocExFn = unsafe extern "system" fn(isize, *mut usize, *mut usize, u32, u32, *mut std::ffi::c_void, u32) -> i32;
    type FreeFn = unsafe extern "system" fn(isize, *mut usize, *mut usize, u32) -> i32;

    /// The real system calls (stubs in a page of our own), set before the redirect is written.
    static TRAMP_ALLOC: AtomicUsize = AtomicUsize::new(0);
    static TRAMP_ALLOC_EX: AtomicUsize = AtomicUsize::new(0);
    static TRAMP_FREE: AtomicUsize = AtomicUsize::new(0);

    // calls and bytes: reserve, commit, decommit, release
    static CALLS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    static BYTES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    static HIST_CALLS: [[AtomicU64; BUCKETS]; 4] = [const { [const { AtomicU64::new(0) }; BUCKETS] }; 4];
    static HIST_BYTES: [[AtomicU64; BUCKETS]; 4] = [const { [const { AtomicU64::new(0) }; BUCKETS] }; 4];

    #[derive(Clone, Copy)]
    struct Region {
        base: usize,
        size: usize,
        ms: u64,
        freed_ms: u64,
        tid: u32,
        kind: u32,
        protect: u32,
        commits: u32,
        commit_bytes: u64,
        last_commit_ms: u64,
        frames: [usize; FRAMES],
        /// Stack of the first commit made after the reservation.
        commit_frames: [usize; FRAMES],
    }
    #[derive(Clone, Copy)]
    struct Sample {
        /// 1 = commit, 2 = decommit.
        what: u32,
        size: usize,
        frames: [usize; FRAMES],
    }
    /// Tables outside the Rust heap (one `VirtualAlloc` each, made before the redirect).
    static REGION_TABLE: AtomicUsize = AtomicUsize::new(0);
    static REGION_NEXT: AtomicUsize = AtomicUsize::new(0);
    static REGION_LOST: AtomicU64 = AtomicU64::new(0);
    static SAMPLE_TABLE: AtomicUsize = AtomicUsize::new(0);
    static SAMPLE_NEXT: AtomicUsize = AtomicUsize::new(0);
    static SAMPLE_EVERY: AtomicU64 = AtomicU64::new(16);
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static STATUS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    fn now_ms() -> u64 {
        START.get().map_or(0, |s| s.elapsed().as_millis() as u64)
    }

    #[inline]
    fn stack() -> [usize; FRAMES] {
        let mut f = [0usize; FRAMES];
        // SAFETY: writes at most FRAMES pointers into a local array; no allocation.
        unsafe { RtlCaptureStackBackTrace(1, FRAMES as u32, f.as_mut_ptr() as *mut *mut std::ffi::c_void, std::ptr::null_mut()) };
        f
    }

    #[inline]
    fn count(what: usize, size: usize) {
        CALLS[what].fetch_add(1, Relaxed);
        BYTES[what].fetch_add(size as u64, Relaxed);
        let b = bucket(size);
        HIST_CALLS[what][b].fetch_add(1, Relaxed);
        HIST_BYTES[what][b].fetch_add(size as u64, Relaxed);
    }

    fn regions() -> &'static mut [Region] {
        let n = REGION_NEXT.load(Relaxed).min(REGIONS);
        let t = REGION_TABLE.load(Relaxed) as *mut Region;
        if t.is_null() {
            return &mut [];
        }
        // SAFETY: the table holds REGIONS entries for the life of the process; entries below
        // REGION_NEXT are written (a racing writer can leave a torn entry: diagnostic only).
        unsafe { std::slice::from_raw_parts_mut(t, n) }
    }

    fn sample(what: u32, size: usize) {
        let every = SAMPLE_EVERY.load(Relaxed).max(1);
        if CALLS[what as usize].load(Relaxed) % every != 0 {
            return;
        }
        let t = SAMPLE_TABLE.load(Relaxed) as *mut Sample;
        let i = SAMPLE_NEXT.fetch_add(1, Relaxed);
        if !t.is_null() && i < SAMPLES {
            // SAFETY: slot i is claimed by the fetch_add above and inside the table.
            unsafe { t.add(i).write(Sample { what, size, frames: stack() }) };
        }
    }

    /// After a successful allocation call for this process: `base` / `size` as the kernel
    /// returned them.
    fn on_alloc(base: usize, size: usize, kind: u32, protect: u32) {
        if kind & MEM_RESERVE != 0 {
            count(0, size);
            if (TRACK_MIN..TRACK_MAX).contains(&size) {
                let i = REGION_NEXT.fetch_add(1, Relaxed);
                let t = REGION_TABLE.load(Relaxed) as *mut Region;
                if !t.is_null() && i < REGIONS {
                    // SAFETY: slot i is claimed by the fetch_add above and inside the table.
                    unsafe {
                        t.add(i).write(Region {
                            base,
                            size,
                            ms: now_ms(),
                            freed_ms: 0,
                            tid: GetCurrentThreadId(),
                            kind,
                            protect,
                            commits: 0,
                            commit_bytes: if kind & MEM_COMMIT != 0 { size as u64 } else { 0 },
                            last_commit_ms: 0,
                            frames: stack(),
                            commit_frames: [0; FRAMES],
                        })
                    };
                } else {
                    REGION_NEXT.store(REGIONS, Relaxed);
                    REGION_LOST.fetch_add(1, Relaxed);
                }
            }
        }
        if kind & MEM_COMMIT != 0 {
            count(1, size);
            sample(1, size);
            if kind & MEM_RESERVE == 0 {
                for r in regions().iter_mut().filter(|r| r.freed_ms == 0 && base >= r.base && base < r.base + r.size) {
                    if r.commits == 0 {
                        r.commit_frames = stack();
                    }
                    r.commits += 1;
                    r.commit_bytes += size as u64;
                    r.last_commit_ms = now_ms();
                }
            }
        }
    }

    fn on_free(base: usize, size: usize, kind: u32) {
        if kind & MEM_RELEASE != 0 {
            count(3, size);
            for r in regions().iter_mut().filter(|r| r.freed_ms == 0 && r.base == base) {
                r.freed_ms = now_ms().max(1);
            }
        } else if kind & MEM_DECOMMIT != 0 {
            count(2, size);
            sample(2, size);
        }
    }

    /// Whether a process handle means this process: the pseudo-handle, or a real handle to it
    /// (a driver that opened its own process).
    #[inline]
    fn is_self(process: isize) -> bool {
        // SAFETY: plain queries; an invalid handle answers 0.
        process == -1 || unsafe { GetProcessId(process) == GetCurrentProcessId() }
    }

    unsafe extern "system" fn hook_alloc(process: isize, base: *mut usize, zero_bits: usize, size: *mut usize, kind: u32, protect: u32) -> i32 {
        // SAFETY: the stub makes the system call the caller asked for, with its arguments.
        let real: AllocFn = unsafe { std::mem::transmute(TRAMP_ALLOC.load(Relaxed)) };
        let status = unsafe { real(process, base, zero_bits, size, kind, protect) };
        if status >= 0 && is_self(process) && !base.is_null() && !size.is_null() {
            // SAFETY: the kernel just wrote both through these pointers.
            unsafe { on_alloc(*base, *size, kind, protect) };
        }
        status
    }

    unsafe extern "system" fn hook_alloc_ex(process: isize, base: *mut usize, size: *mut usize, kind: u32, protect: u32, ext: *mut std::ffi::c_void, ext_n: u32) -> i32 {
        // SAFETY: as in `hook_alloc`.
        let real: AllocExFn = unsafe { std::mem::transmute(TRAMP_ALLOC_EX.load(Relaxed)) };
        let status = unsafe { real(process, base, size, kind, protect, ext, ext_n) };
        if status >= 0 && is_self(process) && !base.is_null() && !size.is_null() {
            // SAFETY: as in `hook_alloc`.
            unsafe { on_alloc(*base, *size, kind, protect) };
        }
        status
    }

    unsafe extern "system" fn hook_free(process: isize, base: *mut usize, size: *mut usize, kind: u32) -> i32 {
        // SAFETY: as in `hook_alloc`.
        let real: FreeFn = unsafe { std::mem::transmute(TRAMP_FREE.load(Relaxed)) };
        let status = unsafe { real(process, base, size, kind) };
        if status >= 0 && is_self(process) && !base.is_null() && !size.is_null() {
            // SAFETY: as in `hook_alloc`.
            unsafe { on_free(*base, *size, kind) };
        }
        status
    }

    /// Redirects one ntdll system-call stub to `hook`. The stub is `mov r10, rcx; mov eax, <n>;
    /// ...; syscall; ret`: a copy of exactly that goes to `tramp` (16 bytes of an executable
    /// page), then the stub's first 12 bytes become `mov rax, hook; jmp rax` (rax is the stub's
    /// own scratch register). Returns the stub address, or why it was left alone.
    unsafe fn redirect(ntdll: isize, name: &[u8], hook: usize, tramp: *mut u8, slot: &AtomicUsize) -> Result<usize, String> {
        let shown = String::from_utf8_lossy(&name[..name.len() - 1]).into_owned();
        // SAFETY: `name` is NUL-terminated; ntdll is never unloaded.
        let stub = unsafe { GetProcAddress(ntdll, name.as_ptr()) };
        if stub.is_null() {
            return Err(format!("{shown}: not exported"));
        }
        // SAFETY: an exported function has at least 16 readable bytes.
        let head = unsafe { std::slice::from_raw_parts(stub, 8) };
        if head[..4] != [0x4C, 0x8B, 0xD1, 0xB8] {
            return Err(format!("{shown}: unexpected stub bytes {head:02x?} (already hooked?)"));
        }
        let mut code = [0xCCu8; 16];
        code[..8].copy_from_slice(head); // mov r10, rcx; mov eax, n
        code[8..11].copy_from_slice(&[0x0F, 0x05, 0xC3]); // syscall; ret
        // SAFETY: `tramp` is 16 writable bytes of our executable page.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), tramp, 16) };
        slot.store(tramp as usize, Relaxed);
        let mut patch = [0u8; 12];
        patch[..2].copy_from_slice(&[0x48, 0xB8]);
        patch[2..10].copy_from_slice(&(hook as u64).to_le_bytes());
        patch[10..].copy_from_slice(&[0xFF, 0xE0]);
        let mut old = 0u32;
        // SAFETY: the stub's page becomes writable for the 12-byte write and gets its protection
        // back; this runs before any other thread exists.
        unsafe {
            if VirtualProtect(stub as *mut std::ffi::c_void, 16, 0x40, &mut old) == 0 {
                return Err(format!("{shown}: the stub's page could not be made writable"));
            }
            std::ptr::copy_nonoverlapping(patch.as_ptr(), stub, 12);
            let mut back = 0u32;
            VirtualProtect(stub as *mut std::ffi::c_void, 16, old, &mut back);
            FlushInstructionCache(-1, stub as *const std::ffi::c_void, 16);
        }
        Ok(stub as usize)
    }

    pub fn install() {
        if !enabled() || STATUS.get().is_some() {
            return;
        }
        START.get_or_init(std::time::Instant::now);
        if let Some(n) = std::env::var("OPENHL_MEM_VMTRACE_SAMPLE").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n > 0) {
            SAMPLE_EVERY.store(n, Relaxed);
        }
        let every = std::env::var("OPENHL_MEM_VMTRACE_EVERY_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60).max(5);
        // SAFETY: plain reservations for the tables and the stub page (zeroed by the OS); ntdll
        // is loaded in every process.
        let status = unsafe {
            let regions = VirtualAlloc(std::ptr::null_mut(), REGIONS * size_of::<Region>(), 0x3000, 0x04);
            let samples = VirtualAlloc(std::ptr::null_mut(), SAMPLES * size_of::<Sample>(), 0x3000, 0x04);
            let page = VirtualAlloc(std::ptr::null_mut(), 4096, 0x3000, 0x40) as *mut u8;
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr() as *const u8);
            if regions.is_null() || samples.is_null() || page.is_null() || ntdll == 0 {
                "not installed (no memory for the tables)".to_owned()
            } else {
                REGION_TABLE.store(regions as usize, Relaxed);
                SAMPLE_TABLE.store(samples as usize, Relaxed);
                let done = [
                    redirect(ntdll, b"NtAllocateVirtualMemory\0", hook_alloc as usize, page, &TRAMP_ALLOC),
                    redirect(ntdll, b"NtAllocateVirtualMemoryEx\0", hook_alloc_ex as usize, page.add(16), &TRAMP_ALLOC_EX),
                    redirect(ntdll, b"NtFreeVirtualMemory\0", hook_free as usize, page.add(32), &TRAMP_FREE),
                ];
                let mut old = 0u32;
                // The stub page is finished: execute-read only.
                VirtualProtect(page as *mut std::ffi::c_void, 4096, 0x20, &mut old);
                done.iter().map(|r| match r { Ok(a) => format!("ok@{a:x}"), Err(e) => e.clone() }).collect::<Vec<_>>().join(", ")
            }
        };
        let _ = STATUS.set(status);
        let _ = std::thread::Builder::new().name("openhl-vmtrace".into()).spawn(move || {
            let mut last = Totals::read();
            let mut t_last = std::time::Instant::now();
            let mut cache = std::collections::HashMap::new();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(every));
                let t = Totals::read();
                report(&last, &t, t_last.elapsed().as_secs_f64(), &mut cache);
                last = t;
                t_last = std::time::Instant::now();
            }
        });
    }

    #[derive(Clone, Copy, Default)]
    struct Totals {
        calls: [u64; 4],
        bytes: [u64; 4],
        hist_calls: [[u64; BUCKETS]; 4],
        hist_bytes: [[u64; BUCKETS]; 4],
    }
    impl Totals {
        fn read() -> Self {
            let mut t = Self::default();
            for w in 0..4 {
                t.calls[w] = CALLS[w].load(Relaxed);
                t.bytes[w] = BYTES[w].load(Relaxed);
                for b in 0..BUCKETS {
                    t.hist_calls[w][b] = HIST_CALLS[w][b].load(Relaxed);
                    t.hist_bytes[w][b] = HIST_BYTES[w][b].load(Relaxed);
                }
            }
            t
        }
    }

    /// `module!symbol` of a return address.
    fn symbol(ip: usize, cache: &mut std::collections::HashMap<usize, String>) -> String {
        if let Some(s) = cache.get(&ip) {
            return s.clone();
        }
        let mut module = 0isize;
        let mut name = [0u16; 260];
        // SAFETY: FROM_ADDRESS | UNCHANGED_REFCOUNT with an address; the buffer has 260 units.
        let n = unsafe {
            if GetModuleHandleExW(0x4 | 0x2, ip as *const u16, &mut module) != 0 { GetModuleFileNameW(module, name.as_mut_ptr(), 260) as usize } else { 0 }
        };
        let path = String::from_utf16_lossy(&name[..n.min(260)]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or("").to_owned();
        let mut scratch = std::collections::HashMap::new();
        let sym = demangled(&crate::heaptrace::symbol(ip, &mut scratch));
        let s = if file.is_empty() {
            sym
        } else if sym.starts_with("0x") {
            format!("{file}+{:x}", ip.wrapping_sub(module as usize))
        } else {
            format!("{file}!{sym}")
        };
        cache.insert(ip, s.clone());
        s
    }

    /// The stack's frames, without the first (the redirect itself).
    fn symbols(frames: &[usize; FRAMES], cache: &mut std::collections::HashMap<usize, String>) -> Vec<String> {
        frames.iter().skip(1).filter(|ip| **ip != 0).map(|ip| symbol(*ip, cache)).collect()
    }

    fn report(a: &Totals, b: &Totals, secs: f64, cache: &mut std::collections::HashMap<usize, String>) {
        const MIB: f64 = 1024.0 * 1024.0;
        let secs = secs.max(1.0);
        let names = ["reserve", "commit", "decommit", "release"];
        let mut out = format!("mem vmtrace t={:.0}s ({}):", now_ms() as f64 / 1000.0, STATUS.get().map_or("", String::as_str));
        for w in 0..4 {
            out.push_str(&format!(" {} {:.1} MiB/s in {:.0} calls/s (total {:.1} GiB, {} calls);", names[w], (b.bytes[w] - a.bytes[w]) as f64 / MIB / secs, (b.calls[w] - a.calls[w]) as f64 / secs, b.bytes[w] as f64 / MIB / 1024.0, b.calls[w]));
        }
        bevy::log::info!("{out}");
        for w in [1usize, 2] {
            let mut h = format!("mem vmtrace {} by request size since the last report (MiB/s, calls/s):", names[w]);
            for k in 0..BUCKETS {
                let (dc, db) = (b.hist_calls[w][k] - a.hist_calls[w][k], b.hist_bytes[w][k] - a.hist_bytes[w][k]);
                if dc > 0 {
                    h.push_str(&format!(" <={}:{:.1},{:.0}", bucket_name(k), db as f64 / MIB / secs, dc as f64 / secs));
                }
            }
            bevy::log::info!("{h}");
        }
        // Reservations of 8-128 MiB, grouped by who made them.
        let now = now_ms();
        let rs: Vec<Region> = regions().to_vec();
        // key -> (live, live bytes, committed bytes of the live ones, released, newest ms, example)
        let mut groups: std::collections::BTreeMap<String, (usize, u64, u64, usize, u64, usize)> = Default::default();
        for (i, r) in rs.iter().enumerate() {
            let k = format!("{} MiB {} by {}", r.size >> 20, if r.kind & MEM_COMMIT != 0 { "committed" } else { "reserved" }, key(&symbols(&r.frames, cache), 6));
            let g = groups.entry(k).or_insert((0, 0, 0, 0, 0, i));
            if r.freed_ms == 0 {
                g.0 += 1;
                g.1 += r.size as u64;
                g.2 += r.commit_bytes;
                g.4 = g.4.max(r.ms);
                g.5 = i;
            } else {
                g.3 += 1;
            }
        }
        let mut gs: Vec<_> = groups.into_iter().collect();
        gs.sort_by_key(|g| std::cmp::Reverse(g.1.1));
        bevy::log::info!("mem vmtrace regions: {} reservations of 8-128 MiB seen ({} not recorded), {} groups", rs.len(), REGION_LOST.load(Relaxed), gs.len());
        for (k, (live, bytes, committed, released, newest, example)) in gs.iter().take(24) {
            let r = &rs[*example];
            bevy::log::info!(
                "mem vmtrace region: {live} live ({:.0} MiB, {:.0} MiB committed by calls), {released} released, newest {:.0} s ago, thread {} prot {:x}: {k} || first later commit by: {}",
                *bytes as f64 / MIB,
                *committed as f64 / MIB,
                now.saturating_sub(*newest) as f64 / 1000.0,
                r.tid,
                r.protect,
                key(&symbols(&r.commit_frames, cache), 6)
            );
        }
        // Ages of the live 32 MiB reservations (seconds since start), for matching against the route.
        let mut born: Vec<String> = rs.iter().filter(|r| r.freed_ms == 0 && r.size == 32 << 20).map(|r| format!("{:.0}", r.ms as f64 / 1000.0)).collect();
        born.truncate(200);
        bevy::log::info!("mem vmtrace 32 MiB reservations live, made at t(s): {}", born.join(" "));
        // Sampled commit / decommit call sites since the last report.
        let n = SAMPLE_NEXT.load(Relaxed).min(SAMPLES);
        let t = SAMPLE_TABLE.load(Relaxed) as *const Sample;
        let every = SAMPLE_EVERY.load(Relaxed).max(1);
        let mut sites: [std::collections::HashMap<String, (u64, u64)>; 2] = Default::default();
        for i in 0..n {
            // SAFETY: i < SAMPLES, inside the table.
            let s = unsafe { t.add(i).read() };
            if s.what == 1 || s.what == 2 {
                let e = sites[s.what as usize - 1].entry(key(&symbols(&s.frames, cache), 5)).or_default();
                e.0 += 1;
                e.1 += s.size as u64;
            }
        }
        let full = SAMPLE_NEXT.swap(0, Relaxed) > SAMPLES;
        for (w, m) in sites.iter().enumerate() {
            let mut v: Vec<_> = m.iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1.1));
            bevy::log::info!("mem vmtrace {} sites: {} samples (1 call in {every}){}", names[w + 1], v.iter().map(|e| e.1.0).sum::<u64>(), if full { ", table full: the rest of the window unrecorded" } else { "" });
            for (k, (c, bytes)) in v.iter().take(30) {
                bevy::log::info!("mem vmtrace {} site: {:>7.1} MiB/s in {:>6.0} calls/s: {k}", names[w + 1], (*bytes * every) as f64 / MIB / secs, (*c * every) as f64 / secs);
            }
        }
    }

    // ---- write trap (`OPENHL_MEM_VMTRAP=1`, with the vmmap census) ----
    //
    // Some allocations are made by the kernel for a driver and never pass the stubs above. For
    // those the census can still ask who *touches* them: it puts PAGE_GUARD on a sample of
    // their pages; the first touch of such a page raises a one-shot guard-page exception, the
    // handler below records the faulting instruction and stack and lets the access go on.
    // Risky by nature (a system call handed a guarded buffer fails instead): a short
    // diagnostic run only.
    const TRAPS: usize = 64;
    const HITS: usize = 512;
    #[derive(Clone, Copy)]
    struct Hit {
        addr: usize,
        rip: usize,
        write: bool,
        tid: u32,
        frames: [usize; FRAMES],
    }
    static TRAP_RANGES: [(AtomicUsize, AtomicUsize); TRAPS] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; TRAPS];
    static TRAP_N: AtomicUsize = AtomicUsize::new(0);
    static HIT_TABLE: AtomicUsize = AtomicUsize::new(0);
    static HIT_NEXT: AtomicUsize = AtomicUsize::new(0);
    static HIT_SHOWN: AtomicUsize = AtomicUsize::new(0);

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *mut ExceptionRecord,
        address: usize,
        n: u32,
        info: [usize; 15],
    }
    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut std::ffi::c_void,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut std::ffi::c_void;
    }

    unsafe extern "system" fn on_exception(p: *mut ExceptionPointers) -> i32 {
        // SAFETY: the dispatcher passes valid records.
        let r = unsafe { &*(*p).record };
        // STATUS_GUARD_PAGE_VIOLATION: info[0] = 0 read / 1 write, info[1] = the address.
        if r.code != 0x8000_0001 || r.n < 2 {
            return 0;
        }
        let addr = r.info[1];
        let n = TRAP_N.load(Relaxed).min(TRAPS);
        if !TRAP_RANGES[..n].iter().any(|(b, e)| addr >= b.load(Relaxed) && addr < e.load(Relaxed)) {
            return 0; // not ours (a thread's stack guard): the next handler
        }
        let t = HIT_TABLE.load(Relaxed) as *mut Hit;
        let i = HIT_NEXT.fetch_add(1, Relaxed);
        if !t.is_null() && i < HITS {
            // SAFETY: slot i is claimed above and inside the table.
            unsafe { t.add(i).write(Hit { addr, rip: r.address, write: r.info[0] == 1, tid: GetCurrentThreadId(), frames: stack() }) };
        }
        -1 // the guard is gone (one-shot): run the access again
    }

    pub fn trap_enabled() -> bool {
        static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *V.get_or_init(|| std::env::var("OPENHL_MEM_VMTRAP").is_ok_and(|v| v.trim() == "1"))
    }

    /// Guards every `step`-th committed page of `[base, base + committed)` (read-write pages
    /// only). Returns the pages armed.
    pub fn trap(base: usize, committed: usize, step: usize) -> usize {
        if !trap_enabled() {
            return 0;
        }
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            // SAFETY: a table outside the Rust heap for the life of the process; the handler
            // only reads statics.
            unsafe {
                HIT_TABLE.store(VirtualAlloc(std::ptr::null_mut(), HITS * size_of::<Hit>(), 0x3000, 0x04) as usize, Relaxed);
                AddVectoredExceptionHandler(1, on_exception);
            }
        });
        let n = TRAP_N.load(Relaxed);
        let known = TRAP_RANGES[..n.min(TRAPS)].iter().position(|(b, _)| b.load(Relaxed) == base);
        let slot = match known {
            Some(i) => i,
            None if n < TRAPS => {
                TRAP_RANGES[n].0.store(base, Relaxed);
                TRAP_N.store(n + 1, Relaxed);
                n
            }
            None => return 0,
        };
        TRAP_RANGES[slot].1.store(base + committed, Relaxed);
        let mut armed = 0;
        let mut at = base;
        while at < base + committed {
            let mut old = 0u32;
            // SAFETY: changes the protection of one committed page of this process; a page that
            // went away fails the call.
            if unsafe { VirtualProtect(at as *mut std::ffi::c_void, 4096, 0x04 | 0x100, &mut old) } != 0 {
                if old & 0xff == 0x04 {
                    armed += 1;
                } else {
                    // Not plain read-write: put it back.
                    let mut back = 0u32;
                    // SAFETY: as above.
                    unsafe { VirtualProtect(at as *mut std::ffi::c_void, 4096, old, &mut back) };
                }
            }
            at += 4096 * step.max(1);
        }
        armed
    }

    /// Logs the trap hits recorded since the last call, grouped by stack.
    pub fn trap_report(now: f32) {
        if !trap_enabled() {
            return;
        }
        let t = HIT_TABLE.load(Relaxed) as *const Hit;
        let n = HIT_NEXT.load(Relaxed).min(HITS);
        let from = HIT_SHOWN.swap(n, Relaxed).min(n);
        if t.is_null() || from == n {
            return;
        }
        let mut cache = std::collections::HashMap::new();
        let mut groups: std::collections::BTreeMap<String, (usize, usize, usize, u32)> = Default::default();
        for i in from..n {
            // SAFETY: i < HITS, written by the handler.
            let h = unsafe { t.add(i).read() };
            // The faulting instruction first, then the callers past the exception dispatch.
            let mut syms: Vec<String> = vec![symbol(h.rip, &mut cache)];
            let rest = symbols(&h.frames, &mut cache);
            let cut = rest.iter().position(|s| s.contains("KiUserExceptionDispatcher")).map_or(0, |p| p + 1);
            syms.extend(rest.into_iter().skip(cut).take(14));
            let k = format!("{} {}", if h.write { "write" } else { "read" }, syms.join(" < "));
            let g = groups.entry(k).or_insert((0, h.addr, h.addr, h.tid));
            g.0 += 1;
            g.1 = g.1.min(h.addr);
            g.2 = g.2.max(h.addr);
        }
        for (k, (c, lo, hi, tid)) in groups {
            bevy::log::info!("mem vmtrap t={now:.0}s: {c} hits at {lo:x}..{hi:x} thread {tid}: {k}");
        }
        if HIT_NEXT.load(Relaxed) >= HITS {
            bevy::log::info!("mem vmtrap t={now:.0}s: hit table full ({HITS})");
        }
    }

    /// (calls, bytes) so far: reserve, commit, decommit, release.
    pub fn totals() -> [(u64, u64); 4] {
        std::array::from_fn(|w| (CALLS[w].load(Relaxed), BYTES[w].load(Relaxed)))
    }

    pub fn status() -> Option<&'static str> {
        STATUS.get().map(String::as_str)
    }
}

/// Installs the trace when `OPENHL_MEM_VMTRACE=1`. Call first thing in `main`, before any other
/// thread exists.
pub fn install() {
    #[cfg(all(windows, target_arch = "x86_64", not(feature = "system-alloc")))]
    sys::install();
}

/// `OPENHL_MEM_VMTRAP=1` (dev, with `OPENHL_MEM_VMMAP`): guards a sample of an allocation's pages
/// so the next access to each is recorded with its stack. Returns the pages armed.
pub fn trap(base: usize, committed: usize, step: usize) -> usize {
    #[cfg(all(windows, target_arch = "x86_64", not(feature = "system-alloc")))]
    return sys::trap(base, committed, step);
    #[cfg(not(all(windows, target_arch = "x86_64", not(feature = "system-alloc"))))]
    {
        let _ = (base, committed, step);
        0
    }
}

/// Logs the accesses the traps caught since the last call.
pub fn trap_report(now: f32) {
    #[cfg(all(windows, target_arch = "x86_64", not(feature = "system-alloc")))]
    sys::trap_report(now);
    #[cfg(not(all(windows, target_arch = "x86_64", not(feature = "system-alloc"))))]
    let _ = now;
}

/// (calls, bytes) so far for reserve, commit, decommit, release; zeros when the trace is off.
pub fn totals() -> [(u64, u64); 4] {
    #[cfg(all(windows, target_arch = "x86_64", not(feature = "system-alloc")))]
    return sys::totals();
    #[cfg(not(all(windows, target_arch = "x86_64", not(feature = "system-alloc"))))]
    [(0, 0); 4]
}

/// What the install did (`None` = never asked for).
pub fn status() -> Option<&'static str> {
    #[cfg(all(windows, target_arch = "x86_64", not(feature = "system-alloc")))]
    return sys::status();
    #[cfg(not(all(windows, target_arch = "x86_64", not(feature = "system-alloc"))))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_double_from_64k() {
        assert_eq!(bucket(1), 0);
        assert_eq!(bucket(64 << 10), 0);
        assert_eq!(bucket((64 << 10) + 1), 1);
        assert_eq!(bucket(128 << 10), 1);
        assert_eq!(bucket(2 << 20), 5);
        assert_eq!(bucket(32 << 20), 9);
        assert_eq!(bucket(1 << 30), 14);
        assert_eq!(bucket(8 << 30), BUCKETS - 1);
        assert_eq!(bucket_name(0), "64K");
        assert_eq!(bucket_name(5), "2M");
        assert_eq!(bucket_name(9), "32M");
        assert_eq!(bucket_name(BUCKETS - 1), ">=1G");
    }

    #[test]
    fn key_skips_allocator_frames() {
        let s: Vec<String> = ["ntdll.dll!NtAllocateVirtualMemory", "KERNELBASE.dll!VirtualAlloc", "openhl.exe!mi_os_commit", "openhl.exe!alloc::raw_vec::finish_grow", "openhl.exe!openhl::world::tier::build", "openhl.exe!bevy_ecs::system::run"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(key(&s, 2), "openhl.exe!openhl::world::tier::build < openhl.exe!bevy_ecs::system::run");
        assert_eq!(key(&s[..3], 2), "(allocator frames only)");
        assert!(boring("openhl.exe!_mi_arena_alloc") && !boring("nvoglv64.dll+1234"));
        assert_eq!(demangled("RNvNtNtCs4EWeKTs0bYW_6openhl9glitchtag5logic9push_text"), "openhl::glitchtag::logic::push_text");
        assert_eq!(demangled("RtlAllocateHeap"), "RtlAllocateHeap");
        assert_eq!(demangled("0x1234"), "0x1234");
    }

    /// The trace is off in tests (the variable is unset): nothing is installed, totals stay zero.
    #[test]
    fn off_by_default() {
        if std::env::var("OPENHL_MEM_VMTRACE").is_err() {
            install();
            assert!(status().is_none());
        }
    }
}
