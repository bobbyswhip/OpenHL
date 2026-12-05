//! Address-space census (rc164-mem3, dev only, off by default): what the process's committed
//! bytes and working set are made of, as Windows sees them.
//!
//! `OPENHL_MEM_VMMAP=1` (with `OPENHL_MEM_LEDGER`): after each ledger line a background thread
//! walks the address space (`VirtualQuery`), asks which pages are resident
//! (`QueryWorkingSetEx`) and logs one `mem vmmap` line: committed and resident MiB by region type
//! (private / mapped / image), protection (read-write, read-only, executable, write-combined,
//! no access), the size class of the allocation the region belongs to, and whether mimalloc owns
//! it; then the largest allocations mimalloc does not own, and the process heaps
//! (`HeapSummary`: the default heap, where the routed 80-512 KiB blocks live, and the heaps other
//! components created). `OPENHL_MEM_VMMAP=2` also summarises the other heaps one by one (walks
//! heaps this code does not own). Nothing here runs unless the variable is set.
//!
//! The render app logs `mem wgpu` next to it: live wgpu objects by kind (`Instance::generate_report`).

use std::collections::BTreeMap;

/// 0 = off, 1 = regions + the default heap, 2 = also every other heap.
pub fn level() -> u8 {
    static V: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MEM_VMMAP").ok().and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(0))
}

pub const TYPE_NAME: [&str; 3] = ["priv", "map", "img"];
pub const PROT_NAME: [&str; 5] = ["rw", "ro", "x", "wc", "na"];
/// Upper bounds (bytes, exclusive) of the allocation size classes.
pub const SIZE_MAX: [u64; 8] = [64 << 10, 256 << 10, 1 << 20, 4 << 20, 16 << 20, 64 << 20, 256 << 20, u64::MAX];
pub const SIZE_NAME: [&str; 8] = ["<64K", "<256K", "<1M", "<4M", "<16M", "<64M", "<256M", ">=256M"];

const MEM_COMMIT: u32 = 0x1000;
const MEM_FREE: u32 = 0x10000;
const MEM_PRIVATE: u32 = 0x20000;
const MEM_MAPPED: u32 = 0x40000;
const MEM_IMAGE: u32 = 0x100_0000;
const PAGE_GUARD: u32 = 0x100;
const PAGE_WRITECOMBINE: u32 = 0x400;

/// Protection class of a committed region: 0 read-write, 1 read-only, 2 executable, 3
/// write-combined (the GPU driver's upload mappings), 4 no access / guard.
pub fn prot_class(protect: u32) -> usize {
    if protect & PAGE_GUARD != 0 {
        return 4;
    }
    if protect & PAGE_WRITECOMBINE != 0 {
        return 3;
    }
    match protect & 0xff {
        0x04 | 0x08 => 0,               // READWRITE, WRITECOPY
        0x02 => 1,                      // READONLY
        0x10 | 0x20 | 0x40 | 0x80 => 2, // EXECUTE*
        _ => 4,                         // NOACCESS, 0
    }
}

pub fn type_class(typ: u32) -> usize {
    match typ {
        MEM_PRIVATE => 0,
        MEM_MAPPED => 1,
        MEM_IMAGE => 2,
        _ => 0,
    }
}

pub fn size_class(bytes: u64) -> usize {
    SIZE_MAX.iter().position(|m| bytes < *m).unwrap_or(SIZE_MAX.len() - 1)
}

/// (type, protection, size class, owned by mimalloc)
pub type Key = (usize, usize, usize, bool);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bucket {
    pub allocs: usize,
    pub commit: u64,
    pub ws: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Alloc {
    pub base: usize,
    pub reserved: u64,
    pub commit: u64,
    pub ws: u64,
    pub typ: usize,
    /// Protection class holding most of the committed bytes.
    pub prot: usize,
    pub mi: bool,
    /// What the allocation is, when its first bytes say so: a Windows heap segment (`0` = none,
    /// `1` = the default process heap's, `2` = another heap's, `3` = a segment-heap region).
    pub heap: u8,
    /// The heap that owns the segment (its handle).
    pub heap_handle: usize,
    /// rc165-mem4: the allocation's first 16 bytes (zeros when unreadable), for telling whose
    /// it is.
    pub head: [u8; 16],
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HeapSum {
    pub handle: usize,
    pub allocated: u64,
    pub committed: u64,
    pub reserved: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub buckets: BTreeMap<Key, Bucket>,
    /// Largest allocations mimalloc does not own, by committed bytes.
    pub top: Vec<Alloc>,
    pub reserved: u64,
    pub commit: u64,
    pub ws: u64,
    pub allocs: usize,
    pub heaps: usize,
    pub default_heap: Option<HeapSum>,
    pub other_heaps: Vec<HeapSum>,
    pub ms: f64,
}

/// One region of an allocation, as the walk sees it.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub size: u64,
    pub committed: bool,
    pub protect: u32,
    pub typ: u32,
    /// Resident bytes of the region (0 for uncommitted ones).
    pub ws: u64,
}

/// Adds one allocation (its regions in address order) to the snapshot.
pub fn add_alloc(s: &mut Snapshot, base: usize, mi: bool, regions: &[Region]) {
    let reserved: u64 = regions.iter().map(|r| r.size).sum();
    let class = size_class(reserved);
    let mut by_prot = [0u64; 5];
    let mut a = Alloc { base, reserved, mi, ..Default::default() };
    let mut seen: [[bool; 5]; 3] = [[false; 5]; 3];
    for r in regions.iter().filter(|r| r.committed) {
        let (t, p) = (type_class(r.typ), prot_class(r.protect));
        let b = s.buckets.entry((t, p, class, mi)).or_default();
        if !seen[t][p] {
            seen[t][p] = true;
            b.allocs += 1;
        }
        b.commit += r.size;
        b.ws += r.ws;
        by_prot[p] += r.size;
        a.commit += r.size;
        a.ws += r.ws;
        a.typ = t;
    }
    a.prot = (0..5).max_by_key(|p| by_prot[*p]).unwrap_or(0);
    s.reserved += reserved;
    s.commit += a.commit;
    s.ws += a.ws;
    s.allocs += 1;
    if !mi && a.commit > 0 {
        s.top.push(a);
    }
}

const MIB: f64 = 1024.0 * 1024.0;

/// The `mem vmmap` line's body: totals, the buckets (`type/prot/size[/mi]: allocations commit ws`),
/// the heaps, the largest allocations.
pub fn line(s: &Snapshot, top_n: usize) -> String {
    let m = |b: u64| b as f64 / MIB;
    let mut out = format!("commit {:.0} MiB, ws {:.0} MiB, reserved {:.0} MiB in {} allocations", m(s.commit), m(s.ws), m(s.reserved), s.allocs);
    let mut by_type = [(0u64, 0u64); 3];
    for ((t, ..), b) in &s.buckets {
        by_type[*t].0 += b.commit;
        by_type[*t].1 += b.ws;
    }
    for (t, (c, w)) in by_type.iter().enumerate() {
        out.push_str(&format!(" | {} {:.0}/{:.0}", TYPE_NAME[t], m(*c), m(*w)));
    }
    out.push_str(" | buckets");
    for ((t, p, c, mi), b) in &s.buckets {
        out.push_str(&format!(" {}/{}/{}{}:{}n,{:.1},{:.1}", TYPE_NAME[*t], PROT_NAME[*p], SIZE_NAME[*c], if *mi { "/mi" } else { "" }, b.allocs, m(b.commit), m(b.ws)));
    }
    out.push_str(&format!(" | heaps {}", s.heaps));
    if let Some(h) = s.default_heap {
        out.push_str(&format!(": default committed {:.0} allocated {:.0} reserved {:.0}", m(h.committed), m(h.allocated), m(h.reserved)));
    }
    if !s.other_heaps.is_empty() {
        let (c, a): (u64, u64) = s.other_heaps.iter().fold((0, 0), |(c, a), h| (c + h.committed, a + h.allocated));
        out.push_str(&format!("; {} others committed {:.0} allocated {:.0}; largest", s.other_heaps.len(), m(c), m(a)));
        let mut hs = s.other_heaps.clone();
        hs.sort_by_key(|h| std::cmp::Reverse(h.committed));
        for h in hs.iter().take(6) {
            out.push_str(&format!(" {:x}:{:.0}/{:.0}", h.handle, m(h.committed), m(h.allocated)));
        }
    }
    let mut top = s.top.clone();
    top.sort_by_key(|a| std::cmp::Reverse(a.commit));
    // Heap segments by owner (count, commit, ws), then the largest allocations.
    let mut by_heap: BTreeMap<(u8, usize), (usize, u64, u64)> = BTreeMap::new();
    for a in top.iter().filter(|a| a.heap != 0) {
        let e = by_heap.entry((a.heap, a.heap_handle)).or_default();
        e.0 += 1;
        e.1 += a.commit;
        e.2 += a.ws;
    }
    out.push_str(" | heap segments");
    for ((kind, handle), (n, c, w)) in &by_heap {
        out.push_str(&format!(" {}{:x}:{n}n,{:.0}c,{:.0}w", ["", "default@", "heap@", "segheap@"][*kind as usize], handle, m(*c), m(*w)));
    }
    out.push_str(" | top");
    // (mimalloc's arenas, the driver's write-combined mappings and images are whole buckets above.)
    for a in top.iter().filter(|a| a.typ == 0 && a.prot != 3 && a.reserved < (256 << 20)).take(top_n) {
        let tag = match a.heap {
            1 => "=default-heap".to_owned(),
            2 => format!("=heap@{:x}", a.heap_handle),
            3 => format!("=segheap@{:x}", a.heap_handle),
            _ => String::new(),
        };
        // rc165-mem4: the first bytes of the unowned mid-sized ones (8-128 MiB).
        let head = if a.heap == 0 && (8 << 20..128 << 20).contains(&a.reserved) { format!("#{}", a.head.iter().map(|b| format!("{b:02x}")).collect::<String>()) } else { String::new() };
        out.push_str(&format!(" {:x}:{}/{},{:.0}r,{:.0}c,{:.0}w{tag}{head}", a.base, TYPE_NAME[a.typ], PROT_NAME[a.prot], m(a.reserved), m(a.commit), m(a.ws)));
    }
    out
}

#[cfg(all(windows, not(feature = "system-alloc")))]
mod sys {
    use super::*;

    #[repr(C)]
    struct Mbi {
        base: usize,
        alloc_base: usize,
        alloc_protect: u32,
        partition_id: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        typ: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WsEx {
        addr: usize,
        attrs: usize,
    }
    #[repr(C)]
    struct HeapSummaryRaw {
        cb: u32,
        allocated: usize,
        committed: usize,
        reserved: usize,
        max_reserve: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualQuery(addr: *const std::ffi::c_void, mbi: *mut Mbi, len: usize) -> usize;
        fn GetCurrentProcess() -> isize;
        fn K32QueryWorkingSetEx(process: isize, pv: *mut std::ffi::c_void, cb: u32) -> i32;
        fn GetProcessHeaps(n: u32, heaps: *mut isize) -> u32;
        fn GetProcessHeap() -> isize;
        fn HeapSummary(heap: isize, flags: u32, summary: *mut HeapSummaryRaw) -> i32;
    }
    unsafe extern "C" {
        fn mi_is_in_heap_region(p: *const std::ffi::c_void) -> bool;
    }

    /// Resident bytes of `[base, base + size)`.
    fn resident(process: isize, base: usize, size: usize, buf: &mut Vec<WsEx>) -> u64 {
        const PAGE: usize = 4096;
        const BATCH: usize = 16384;
        let mut ws = 0u64;
        let mut at = base;
        let end = base + size;
        while at < end {
            buf.clear();
            while at < end && buf.len() < BATCH {
                buf.push(WsEx { addr: at, attrs: 0 });
                at += PAGE;
            }
            // SAFETY: `buf` holds `len` initialised entries; the call only writes their attributes.
            let ok = unsafe { K32QueryWorkingSetEx(process, buf.as_mut_ptr() as *mut std::ffi::c_void, (buf.len() * size_of::<WsEx>()) as u32) };
            if ok != 0 {
                ws += buf.iter().filter(|e| e.attrs & 1 != 0).count() as u64 * PAGE as u64;
            }
        }
        ws
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReadProcessMemory(process: isize, base: *const std::ffi::c_void, buf: *mut std::ffi::c_void, size: usize, read: *mut usize) -> i32;
    }

    /// A Windows heap segment starts with a header whose signature sits at offset 0x10
    /// (0xFFEEFFEE for the classic heap, with the owning heap's address at 0x18; 0xDDEEDDEE for a
    /// segment heap). Reads 16 bytes of the allocation's first page when it is committed and
    /// readable.
    fn heap_tag(base: usize, regions: &[Region], default: isize) -> (u8, usize, [u8; 16]) {
        let Some(first) = regions.first() else { return (0, 0, [0; 16]) };
        if !first.committed || type_class(first.typ) != 0 || prot_class(first.protect) != 0 || first.size < 4096 {
            return (0, 0, [0; 16]);
        }
        // Read through the kernel: an allocation freed since the query fails the call instead of
        // faulting.
        let mut head = [0u8; 0x20];
        let mut got = 0usize;
        // SAFETY: `head` is a 32-byte buffer; the call writes at most that and reports failure
        // for an unreadable address.
        let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), base as *const std::ffi::c_void, head.as_mut_ptr() as *mut std::ffi::c_void, head.len(), &mut got) };
        if ok == 0 || got < head.len() {
            return (0, 0, [0; 16]);
        }
        let first16: [u8; 16] = head[..16].try_into().unwrap_or([0; 16]);
        let sig = u32::from_le_bytes([head[0x10], head[0x11], head[0x12], head[0x13]]);
        let owner = usize::from_le_bytes(head[0x18..0x20].try_into().unwrap_or([0; 8]));
        match sig {
            0xFFEE_FFEE => (if owner == default as usize { 1 } else { 2 }, owner, first16),
            0xDDEE_DDEE => (3, base, first16),
            _ => (0, 0, first16),
        }
    }

    fn heap_sum(h: isize) -> Option<HeapSum> {
        let mut r = HeapSummaryRaw { cb: size_of::<HeapSummaryRaw>() as u32, allocated: 0, committed: 0, reserved: 0, max_reserve: 0 };
        // SAFETY: `h` is a live heap handle from `GetProcessHeaps`; `r` is a sized out-struct.
        (unsafe { HeapSummary(h, 0, &mut r) } != 0).then(|| HeapSum { handle: h as usize, allocated: r.allocated as u64, committed: r.committed as u64, reserved: r.reserved as u64 })
    }

    #[repr(C)]
    struct ModuleInfo {
        base: usize,
        size: u32,
        entry: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32EnumProcessModules(process: isize, modules: *mut isize, cb: u32, needed: *mut u32) -> i32;
        fn K32GetModuleInformation(process: isize, module: isize, info: *mut ModuleInfo, cb: u32) -> i32;
        fn K32GetModuleBaseNameW(process: isize, module: isize, name: *mut u16, size: u32) -> u32;
    }

    /// Loaded modules as (base, end, name).
    fn modules() -> Vec<(usize, usize, String)> {
        let mut out = vec![];
        let mut handles = vec![0isize; 1024];
        let mut needed = 0u32;
        // SAFETY: the buffer has room for 1024 handles; the calls only write the out-parameters.
        unsafe {
            let process = GetCurrentProcess();
            if K32EnumProcessModules(process, handles.as_mut_ptr(), (handles.len() * size_of::<isize>()) as u32, &mut needed) == 0 {
                return out;
            }
            for h in handles.iter().take((needed as usize / size_of::<isize>()).min(1024)) {
                let mut info = ModuleInfo { base: 0, size: 0, entry: 0 };
                let mut name = [0u16; 128];
                if K32GetModuleInformation(process, *h, &mut info, size_of::<ModuleInfo>() as u32) != 0 {
                    let n = K32GetModuleBaseNameW(process, *h, name.as_mut_ptr(), 128) as usize;
                    out.push((info.base, info.base + info.size as usize, String::from_utf16_lossy(&name[..n.min(128)])));
                }
            }
        }
        out
    }

    /// rc165-mem4: what an allocation nobody claims holds, from 64 pages spread over its
    /// committed bytes: the modules its pointer-sized words point into (a C++ object's vtable or
    /// a callback names its owner), pointers into itself (linked structures), how much is zero,
    /// text or plausible floats, and the first 48 bytes at three places.
    pub fn probe(base: usize, committed: usize) -> String {
        const PAGE: usize = 4096;
        let mods = modules();
        // SAFETY: a pseudo-handle.
        let process = unsafe { GetCurrentProcess() };
        let pages = (committed / PAGE).max(1);
        let n = pages.min(64);
        let mut buf = [0u8; PAGE];
        let (mut read, mut zero, mut ascii, mut floats, mut words, mut self_ptr, mut user_ptr, mut spirv) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        let mut by_mod: BTreeMap<String, usize> = BTreeMap::new();
        let mut hex = String::new();
        for i in 0..n {
            let at = base + (pages * i / n) * PAGE;
            let mut got = 0usize;
            // SAFETY: reads through the kernel into a local page; fails cleanly if the page is gone.
            if unsafe { ReadProcessMemory(process, at as *const std::ffi::c_void, buf.as_mut_ptr() as *mut std::ffi::c_void, PAGE, &mut got) } == 0 || got < PAGE {
                continue;
            }
            read += 1;
            zero += buf.iter().filter(|b| **b == 0).count();
            ascii += buf.iter().filter(|b| (0x20..0x7f).contains(*b) || **b == 0x0a || **b == 0x09).count();
            for w in buf.chunks_exact(4) {
                let v = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
                if v == 0x0723_0203 {
                    spirv += 1;
                }
                let e = (v >> 23) & 0xff;
                if v != 0 && (100..=150).contains(&e) {
                    floats += 1;
                }
            }
            for w in buf.chunks_exact(8) {
                let v = usize::from_le_bytes(w.try_into().unwrap_or([0; 8]));
                words += 1;
                if v >= base && v < base + committed {
                    self_ptr += 1;
                } else if let Some(m) = mods.iter().find(|m| v >= m.0 && v < m.1) {
                    *by_mod.entry(m.2.clone()).or_default() += 1;
                } else if (0x1_0000_0000..0x7fff_ffff_ffff).contains(&v) && v & 7 == 0 {
                    user_ptr += 1;
                }
            }
            if i == 0 || i == n / 2 || i + 1 == n {
                hex.push_str(&format!(" @{:x}:{}", at - base, buf[..48].iter().map(|b| format!("{b:02x}")).collect::<String>()));
            }
        }
        let bytes = (read * PAGE).max(1);
        let mut top: Vec<_> = by_mod.into_iter().collect();
        top.sort_by_key(|m| std::cmp::Reverse(m.1));
        format!(
            "{read} pages read: zero {:.0} %, text {:.0} %, float-like words {:.0} %, SPIR-V headers {spirv} | of {words} 8-byte words: {self_ptr} point into the region, {user_ptr} look like other heap pointers, into modules: {} |{hex}",
            zero as f64 * 100.0 / bytes as f64,
            ascii as f64 * 100.0 / bytes as f64,
            floats as f64 * 400.0 / bytes as f64,
            if top.is_empty() { "none".to_owned() } else { top.iter().take(6).map(|(m, c)| format!("{m} {c}")).collect::<Vec<_>>().join(", ") }
        )
    }

    #[repr(C)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        thread_id: u32,
        owner_pid: u32,
        base_pri: i32,
        delta_pri: i32,
        flags: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Thread32First(snap: isize, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snap: isize, entry: *mut ThreadEntry) -> i32;
        fn OpenThread(access: u32, inherit: i32, tid: u32) -> isize;
        fn GetThreadTimes(thread: isize, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        fn GetThreadDescription(thread: isize, name: *mut *mut u16) -> i32;
        fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn CloseHandle(h: isize) -> i32;
        fn GetCurrentProcessId() -> u32;
    }

    /// rc165-mem4: kernel and user CPU seconds of every live thread of this process, by thread
    /// id, with the thread's name (digits dropped, so a pool's threads share one name).
    pub fn thread_times() -> Vec<(u32, String, f64, f64)> {
        let mut out = vec![];
        // SAFETY: a thread snapshot of the system, read entry by entry into a sized struct; each
        // thread handle is opened for limited query and closed.
        unsafe {
            let pid = GetCurrentProcessId();
            let snap = CreateToolhelp32Snapshot(0x4, 0);
            if snap == -1 {
                return out;
            }
            let mut e = ThreadEntry { size: size_of::<ThreadEntry>() as u32, usage: 0, thread_id: 0, owner_pid: 0, base_pri: 0, delta_pri: 0, flags: 0 };
            let mut ok = Thread32First(snap, &mut e);
            while ok != 0 {
                if e.owner_pid == pid {
                    let h = OpenThread(0x0800, 0, e.thread_id);
                    if h != 0 {
                        let (mut c, mut x, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
                        if GetThreadTimes(h, &mut c, &mut x, &mut k, &mut u) != 0 {
                            let mut name: *mut u16 = std::ptr::null_mut();
                            let mut label = String::new();
                            if GetThreadDescription(h, &mut name) >= 0 && !name.is_null() {
                                let mut n = 0;
                                while *name.add(n) != 0 && n < 128 {
                                    n += 1;
                                }
                                label = String::from_utf16_lossy(std::slice::from_raw_parts(name, n));
                                LocalFree(name as *mut std::ffi::c_void);
                            }
                            let label: String = label.chars().filter(|ch| !ch.is_ascii_digit()).collect();
                            let label = label.trim_end_matches([' ', '-', '(', ')', '#']).to_owned();
                            out.push((e.thread_id, if label.is_empty() { "(unnamed)".to_owned() } else { label }, k as f64 / 1e7, u as f64 / 1e7));
                        }
                        CloseHandle(h);
                    }
                }
                ok = Thread32Next(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    pub fn snapshot(level: u8) -> Snapshot {
        let t0 = std::time::Instant::now();
        let mut s = Snapshot::default();
        // SAFETY: a pseudo-handle, never closed.
        let process = unsafe { GetCurrentProcess() };
        let mut buf: Vec<WsEx> = Vec::with_capacity(16384);
        let mut regions: Vec<Region> = Vec::new();
        let mut cur = 0usize;
        let mut addr = 0usize;
        // SAFETY: no arguments.
        let default = unsafe { GetProcessHeap() };
        let mut flush = |s: &mut Snapshot, cur: usize, regions: &[Region]| {
            // mimalloc knows an address when one of its pages covers it. An arena starts with its
            // own bookkeeping, not a page (rc164 asked about the base only and so never saw an
            // arena as mimalloc's): rc165-mem4 asks at 24 addresses spread over the allocation.
            let reserved: usize = regions.iter().map(|r| r.size as usize).sum();
            // SAFETY: plain address tests against mimalloc's page map.
            let mi = (0..24usize).any(|k| unsafe { mi_is_in_heap_region((cur + (reserved / 24 * k).min(reserved.saturating_sub(1))) as *const std::ffi::c_void) });
            let before = s.top.len();
            add_alloc(s, cur, mi, regions);
            if s.top.len() > before {
                let (heap, handle, head) = heap_tag(cur, regions, default);
                let a = s.top.last_mut().unwrap();
                a.heap = heap;
                a.heap_handle = handle;
                a.head = head;
            }
        };
        loop {
            let mut mbi = Mbi { base: 0, alloc_base: 0, alloc_protect: 0, partition_id: 0, region_size: 0, state: 0, protect: 0, typ: 0 };
            // SAFETY: `mbi` is a correctly sized out-struct; any address is a valid query.
            let n = unsafe { VirtualQuery(addr as *const std::ffi::c_void, &mut mbi, size_of::<Mbi>()) };
            if n == 0 || mbi.region_size == 0 {
                break;
            }
            let free = mbi.state == MEM_FREE;
            if (free || mbi.alloc_base != cur) && !regions.is_empty() {
                flush(&mut s, cur, &regions);
                regions.clear();
            }
            if !free {
                cur = mbi.alloc_base;
                let committed = mbi.state == MEM_COMMIT;
                let ws = if committed { resident(process, mbi.base, mbi.region_size, &mut buf) } else { 0 };
                regions.push(Region { size: mbi.region_size as u64, committed, protect: mbi.protect, typ: mbi.typ, ws });
            }
            let Some(next) = mbi.base.checked_add(mbi.region_size) else { break };
            addr = next;
        }
        if !regions.is_empty() {
            flush(&mut s, cur, &regions);
        }
        let mut heaps = vec![0isize; 512];
        // SAFETY: `heaps` has room for 512 handles; the call writes at most that many.
        let n = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
        s.heaps = n;
        s.default_heap = heap_sum(default);
        if level >= 2 {
            for h in heaps.iter().take(n.min(512)).filter(|h| **h != default) {
                if let Some(x) = heap_sum(*h) {
                    s.other_heaps.push(x);
                }
            }
        }
        s.ms = t0.elapsed().as_secs_f64() * 1000.0;
        s
    }
}

/// The `mem threads` line: total kernel and user CPU seconds since the last census, then the
/// thread groups with the most kernel time (`name xN: kernel s / user s`).
pub fn thread_line(by_name: &BTreeMap<String, (usize, f64, f64)>, top_n: usize) -> String {
    let (k, u): (f64, f64) = by_name.values().fold((0.0, 0.0), |(k, u), e| (k + e.1, u + e.2));
    let mut v: Vec<_> = by_name.iter().collect();
    v.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
    let mut out = format!("kernel {k:.1} s, user {u:.1} s ({:.0} % kernel) |", if k + u > 0.0 { k * 100.0 / (k + u) } else { 0.0 });
    for (name, (n, k, u)) in v.iter().take(top_n) {
        out.push_str(&format!(" {name} x{n}: {k:.1} / {u:.1};"));
    }
    out
}

#[cfg(all(windows, not(feature = "system-alloc")))]
pub fn snapshot(level: u8) -> Snapshot {
    sys::snapshot(level)
}

#[cfg(not(all(windows, not(feature = "system-alloc"))))]
pub fn snapshot(_level: u8) -> Snapshot {
    Snapshot::default()
}

/// One census on a background thread (never on the frame), logged as `mem vmmap t=<now>s: ...`.
/// At most one runs at a time.
pub fn spawn_log(now: f32) {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let lv = level();
    if lv == 0 || BUSY.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("openhl-vmmap".into()).spawn(move || {
        let s = snapshot(lv);
        bevy::log::info!("mem vmmap t={now:.0}s: {} | {:.0} ms", line(&s, 24), s.ms);
        // rc165-mem4: where the process's kernel time goes, by thread name, since the last census.
        #[cfg(all(windows, not(feature = "system-alloc")))]
        {
            static LAST: std::sync::Mutex<BTreeMap<u32, (f64, f64)>> = std::sync::Mutex::new(BTreeMap::new());
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            let mut by_name: BTreeMap<String, (usize, f64, f64)> = BTreeMap::new();
            let mut seen = BTreeMap::new();
            for (tid, name, k, u) in sys::thread_times() {
                let (k0, u0) = last.get(&tid).copied().unwrap_or((0.0, 0.0));
                let e = by_name.entry(name).or_default();
                e.0 += 1;
                e.1 += (k - k0).max(0.0);
                e.2 += (u - u0).max(0.0);
                seen.insert(tid, (k, u));
            }
            *last = seen;
            bevy::log::info!("mem threads t={now:.0}s: {}", thread_line(&by_name, 14));
        }
        // rc165-mem4: every private read-write allocation of 8-128 MiB that is neither mimalloc's
        // nor a Windows heap segment is probed when it appears and whenever its commit has grown.
        #[cfg(all(windows, not(feature = "system-alloc")))]
        {
            static SEEN: std::sync::Mutex<BTreeMap<usize, u64>> = std::sync::Mutex::new(BTreeMap::new());
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let live: std::collections::HashSet<usize> = s.top.iter().map(|a| a.base).collect();
            let gone: Vec<usize> = seen.keys().copied().filter(|b| !live.contains(b)).collect();
            for b in gone {
                seen.remove(&b);
                bevy::log::info!("mem vmprobe t={now:.0}s: {b:x} released");
            }
            for a in s.top.iter().filter(|a| a.typ == 0 && a.prot == 0 && a.heap == 0 && !a.mi && (8 << 20..128 << 20).contains(&a.reserved) && a.commit >= 1 << 20) {
                if seen.get(&a.base).is_none_or(|c| *c != a.commit) {
                    let grown = seen.insert(a.base, a.commit).is_some();
                    bevy::log::info!("mem vmprobe t={now:.0}s: {:x} {} {:.0}r,{:.0}c,{:.0}w: {}", a.base, if grown { "commit changed" } else { "new" }, a.reserved as f64 / MIB, a.commit as f64 / MIB, a.ws as f64 / MIB, sys::probe(a.base, a.commit as usize));
                }
                // `OPENHL_MEM_VMTRAP=1`: who touches it next (every 16th page, armed again each census).
                #[cfg(feature = "memtrace")]
                if now >= 60.0 {
                    super::vmtrace::trap(a.base, a.commit as usize, 16);
                }
            }
            #[cfg(feature = "memtrace")]
            super::vmtrace::trap_report(now);
        }
        BUSY.store(false, std::sync::atomic::Ordering::Release);
    });
    if spawned.is_err() {
        BUSY.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Render app, with the vmmap census: live wgpu objects by kind every `OPENHL_MEM_LEDGER` seconds.
pub fn wgpu_report(instance: Option<bevy::prelude::Res<bevy::render::renderer::RenderInstance>>, mut next: bevy::prelude::Local<Option<std::time::Instant>>) {
    let Some(every) = super::memory::ledger_every_s() else { return };
    let now = std::time::Instant::now();
    if next.is_some_and(|n| now < n) {
        return;
    }
    *next = Some(now + std::time::Duration::from_secs_f32(every));
    let Some(report) = instance.and_then(|i| i.generate_report()) else { return };
    let h = report.hub_report();
    let kinds = [
        ("buffers", &h.buffers),
        ("textures", &h.textures),
        ("texture views", &h.texture_views),
        ("samplers", &h.samplers),
        ("bind groups", &h.bind_groups),
        ("bind group layouts", &h.bind_group_layouts),
        ("pipeline layouts", &h.pipeline_layouts),
        ("shader modules", &h.shader_modules),
        ("render pipelines", &h.render_pipelines),
        ("compute pipelines", &h.compute_pipelines),
        ("command encoders", &h.command_encoders),
        ("command buffers", &h.command_buffers),
        ("query sets", &h.query_sets),
    ];
    let mut out = String::new();
    for (name, r) in kinds {
        out.push_str(&format!(" | {name} {} ({} free slots)", r.num_allocated, r.num_released_from_user));
    }
    bevy::log::info!("mem wgpu:{out}");
}

/// ECS table storage in bytes: (allocated, in use by rows). The `mem:` line's numbers
/// ([`table_census`] names the tables).
pub fn table_bytes(world: &bevy::prelude::World) -> (usize, usize) {
    use bevy::ecs::component::StorageType;
    let mut seen = std::collections::HashSet::new();
    let (mut cap_b, mut used_b) = (0usize, 0usize);
    for a in world.archetypes().iter() {
        let tid = a.table_id();
        if !seen.insert(tid.as_usize()) {
            continue;
        }
        let Some(t) = world.storages().tables.get(tid) else { continue };
        // Each column's data plus its added / changed ticks, and the row's entity id.
        let row = 8 + a.components().iter().filter_map(|id| world.components().get_info(*id)).filter(|i| i.storage_type() == StorageType::Table).map(|i| i.layout().size() + 8).sum::<usize>();
        cap_b += t.entity_capacity() * row;
        used_b += t.entity_count() as usize * row;
    }
    (cap_b, used_b)
}

/// ECS table storage (dev, with the vmmap census): bytes allocated (capacity) against bytes in
/// use (rows), and the tables with the most unused capacity with their components. Bevy's tables
/// never shrink, so a table that once held a burst of entities keeps that capacity.
pub fn table_census(world: &bevy::prelude::World, top_n: usize) -> String {
    use bevy::ecs::component::StorageType;
    let mut seen = std::collections::HashSet::new();
    // (slack bytes, capacity rows, rows, row bytes, components)
    let mut rows: Vec<(usize, usize, usize, usize, Vec<String>)> = vec![];
    let (mut cap_b, mut used_b, mut empty_tables, mut empty_b) = (0usize, 0usize, 0usize, 0usize);
    for a in world.archetypes().iter() {
        let tid = a.table_id();
        if !seen.insert(tid.as_usize()) {
            continue;
        }
        let Some(t) = world.storages().tables.get(tid) else { continue };
        let mut row = 0usize;
        let mut names = vec![];
        for id in a.components().iter() {
            let Some(info) = world.components().get_info(*id) else { continue };
            if info.storage_type() != StorageType::Table {
                continue;
            }
            // The data plus its added / changed ticks.
            row += info.layout().size() + 8;
            let n = info.name().to_string();
            names.push(n.rsplit("::").next().unwrap_or(&n).to_owned());
        }
        let (cap, len) = (t.entity_capacity(), t.entity_count() as usize);
        // Every row also has its entity id.
        let row = row + 8;
        cap_b += cap * row;
        used_b += len * row;
        if len == 0 && cap > 0 {
            empty_tables += 1;
            empty_b += cap * row;
        }
        rows.push(((cap - len.min(cap)) * row, cap, len, row, names));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut out = format!("{} tables, capacity {:.0} MiB, rows in use {:.0} MiB, {} empty tables hold {:.0} MiB | most unused:", rows.len(), cap_b as f64 / MIB, used_b as f64 / MIB, empty_tables, empty_b as f64 / MIB);
    for (slack, cap, len, row, names) in rows.iter().take(top_n) {
        let mut names = names.clone();
        names.sort();
        let shown = names.len().min(14);
        out.push_str(&format!(" [{:.1} MiB unused: {len}/{cap} rows x {row} B, {} components: {}{}]", *slack as f64 / MIB, names.len(), names[..shown].join(","), if names.len() > shown { ",..." } else { "" }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(prot_class(0x04), 0);
        assert_eq!(prot_class(0x02), 1);
        assert_eq!(prot_class(0x20), 2);
        assert_eq!(prot_class(0x04 | PAGE_WRITECOMBINE), 3);
        assert_eq!(prot_class(0x04 | PAGE_GUARD), 4);
        assert_eq!(prot_class(0x01), 4);
        assert_eq!(size_class(4096), 0);
        assert_eq!(size_class(64 << 10), 1);
        assert_eq!(size_class(3 << 20), 3);
        assert_eq!(size_class(1 << 30), 7);
        assert_eq!(type_class(MEM_MAPPED), 1);
        assert_eq!(type_class(MEM_IMAGE), 2);
    }

    #[test]
    fn allocations_fold_into_buckets() {
        let mut s = Snapshot::default();
        // A 2 MiB heap segment: 1 MiB committed read-write (half resident), the rest reserved.
        add_alloc(&mut s, 0x1000, false, &[
            Region { size: 1 << 20, committed: true, protect: 0x04, typ: MEM_PRIVATE, ws: 512 << 10 },
            Region { size: 1 << 20, committed: false, protect: 0, typ: MEM_PRIVATE, ws: 0 },
        ]);
        // A mimalloc arena.
        add_alloc(&mut s, 0x4000_0000, true, &[Region { size: 1 << 30, committed: true, protect: 0x04, typ: MEM_PRIVATE, ws: 1 << 29 }]);
        // An image: code and data regions count the allocation once per bucket.
        add_alloc(&mut s, 0x7000_0000, false, &[
            Region { size: 4 << 20, committed: true, protect: 0x20, typ: MEM_IMAGE, ws: 4 << 20 },
            Region { size: 1 << 20, committed: true, protect: 0x04, typ: MEM_IMAGE, ws: 0 },
            Region { size: 1 << 20, committed: true, protect: 0x04, typ: MEM_IMAGE, ws: 0 },
        ]);
        assert_eq!(s.allocs, 3);
        assert_eq!(s.commit, (1 << 20) + (1 << 30) + (6 << 20));
        assert_eq!(s.buckets[&(0, 0, 3, false)], Bucket { allocs: 1, commit: 1 << 20, ws: 512 << 10 });
        assert_eq!(s.buckets[&(0, 0, 7, true)].commit, 1 << 30);
        assert_eq!(s.buckets[&(2, 0, 4, false)], Bucket { allocs: 1, commit: 2 << 20, ws: 0 });
        assert_eq!(s.top.len(), 2, "mimalloc's arena is not in the top list");
        let l = line(&s, 4);
        assert!(l.contains("priv/rw/<4M:1n,1.0,0.5"), "{l}");
        assert!(l.contains("priv/rw/>=256M/mi:1n,1024.0,512.0"), "{l}");
        assert!(l.contains("img/x/<16M:1n,4.0,4.0"), "{l}");
        // The top list names the heap segment and leaves the image and the arena to their buckets.
        s.top[0].heap = 1;
        s.top[0].heap_handle = 0x1000;
        let l = line(&s, 4);
        assert!(l.contains("heap segments default@1000:1n,1c,0w"), "{l}");
        assert!(l.contains("| top 1000:priv/rw,2r,1c,0w=default-heap"), "{l}");
        assert!(!l.split("| top").nth(1).unwrap().contains("img/"), "{l}");
    }

    #[test]
    fn thread_line_orders_by_kernel_time() {
        let mut m: BTreeMap<String, (usize, f64, f64)> = BTreeMap::new();
        m.insert("IO Task Pool".into(), (4, 3.0, 1.0));
        m.insert("main".into(), (1, 1.0, 5.0));
        let l = thread_line(&m, 4);
        assert!(l.starts_with("kernel 4.0 s, user 6.0 s (40 % kernel) | IO Task Pool x4: 3.0 / 1.0; main x1: 1.0 / 5.0;"), "{l}");
        assert!(thread_line(&BTreeMap::new(), 4).starts_with("kernel 0.0 s, user 0.0 s (0 % kernel)"));
    }

    #[test]
    fn table_census_counts_capacity_and_rows() {
        use bevy::prelude::*;
        #[derive(Component)]
        struct A(#[allow(dead_code)] [u8; 100]);
        #[derive(Component)]
        struct B;
        let mut w = World::new();
        let es: Vec<Entity> = (0..1000).map(|_| w.spawn(A([0; 100])).id()).collect();
        // Every entity moves on to the (A, B) table: the (A) table keeps its capacity, empty.
        for e in es {
            w.entity_mut(e).insert(B);
        }
        let line = table_census(&w, 4);
        assert!(line.contains("0/"), "{line}");
        assert!(line.contains("components: A]"), "{line}");
        assert!(line.contains("empty tables hold"), "{line}");
    }

    /// The live walk answers for this process: something is committed and resident, and the
    /// default heap reports.
    #[test]
    fn live_snapshot_sees_this_process() {
        let keep = vec![1u8; 8 << 20];
        let s = snapshot(1);
        if cfg!(all(windows, not(feature = "system-alloc"))) {
            assert!(s.commit > 8 << 20 && s.ws > 0 && s.allocs > 10, "{}", line(&s, 4));
            assert!(s.default_heap.is_some_and(|h| h.committed > 0), "{}", line(&s, 4));
            assert!(s.buckets.keys().any(|k| k.0 == 2), "the exe's own image is mapped");
        }
        assert_eq!(keep[4 << 20], 1);
    }
}
