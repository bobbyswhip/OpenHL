//! OpenHL patch (WP-FL8): wall time spent inside wgpu-core's heavy entry points, logged every
//! 5 s under the `openhl_wgpu` target (Bevy's default filter silences `wgpu*` below error).
//! Bevy's per-pass CPU spans only cover command *recording*; in wgpu 29 the bind-group
//! resolution and tracker merging happen at pass end / encoder finish / submit, which is
//! where render-15's "graph encode+submit" growth (15 -> 34 ms, passes ~2.4 ms) must live.
//! Opt-in: `OPENHL_WGPU_PROF=1` turns the timers and the log on (off by default since RC4).

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::Instant;

pub(crate) const PASS_END: usize = 0;
pub(crate) const FINISH: usize = 1;
pub(crate) const SUBMIT: usize = 2;
pub(crate) const BIND_GROUP: usize = 3;
pub(crate) const ACQUIRE: usize = 4;
pub(crate) const PRESENT: usize = 5;
const NAMES: [&str; 6] = ["render pass end", "encoder finish", "queue submit", "create bind group", "surface acquire", "present"];

static NS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static N: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static MAX: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LOGGING: AtomicBool = AtomicBool::new(false);

fn epoch() -> &'static Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    E.get_or_init(Instant::now)
}

fn enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WGPU_PROF").is_ok_and(|v| v == "1"))
}

pub(crate) struct Scope(usize, Option<Instant>);

pub(crate) fn scope(k: usize) -> Scope {
    Scope(k, enabled().then(Instant::now))
}

impl Drop for Scope {
    fn drop(&mut self) {
        let Some(t0) = self.1 else { return };
        let ns = t0.elapsed().as_nanos() as u64;
        NS[self.0].fetch_add(ns, Relaxed);
        N[self.0].fetch_add(1, Relaxed);
        MAX[self.0].fetch_max(ns, Relaxed);
        if self.0 == PRESENT {
            frame_done();
        }
    }
}

static LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);

/// Live-object gauges (render-16: per-call cost inside wgpu-core rose 5-10x while client
/// private memory grew 4 -> 16 GB; these say what wgpu-core keeps alive).
pub(crate) const G_TRACKED: usize = 0;
pub(crate) const G_BIND_GROUPS: usize = 1;
pub(crate) const G_STAGING: usize = 2;
pub(crate) const G_STAGING_BYTES: usize = 3;
pub(crate) const G_ACTIVE_SUBMISSIONS: usize = 4;
pub(crate) const G_ACTIVE_ENCODERS: usize = 5;
static GAUGE: [core::sync::atomic::AtomicI64; 6] = [const { core::sync::atomic::AtomicI64::new(0) }; 6];
/// Textures referenced by the bind groups created this window (sum), for the average.
static BG_TEXTURES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn gauge_add(k: usize, d: i64) {
    GAUGE[k].fetch_add(d, Relaxed);
}
pub(crate) fn gauge_set(k: usize, v: i64) {
    GAUGE[k].store(v, Relaxed);
}
pub(crate) fn bind_group_textures(n: usize) {
    BG_TEXTURES.fetch_add(n as u64, Relaxed);
}

/// Bind groups created this window by label: (count, textures referenced). Names the system
/// that creates hundreds a frame (render-16/18: 400-900/frame, 15-16 textures each).
static BG_LABELS: std::sync::Mutex<Option<std::collections::HashMap<alloc::string::String, (u64, u64)>>> = std::sync::Mutex::new(None);

pub(crate) fn bind_group_label(label: &str, textures: usize) {
    if !enabled() {
        return;
    }
    if let Ok(mut m) = BG_LABELS.lock() {
        let e = m.get_or_insert_with(Default::default).entry(alloc::string::String::from(if label.is_empty() { "(unlabeled)" } else { label })).or_default();
        e.0 += 1;
        e.1 += textures as u64;
    }
}

/// Render commands replayed at encoder finish, by kind (render-38: finish ~15 ms/frame; this says
/// whether it is draws, bind-group switches or pipeline switches).
const CMD_NAMES: [&str; 7] = ["draw", "indirect", "indirect-count", "set bind group", "set pipeline", "set vertex/index", "other"];
static CMDS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// Draws issued by indirect commands (the `count` of multi-draw-indirect).
static INDIRECT_DRAWS: AtomicU64 = AtomicU64::new(0);

/// Wall time replaying each command kind at encoder finish (render-39 B: ~2,300 commands cost
/// ~12 ms, i.e. ~5 us each, so the per-command work, not the count, is the problem).
static CMD_NS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Sub-steps inside the replay (render-40 B: indirect-count ~5.6 us and set bind group ~5 us each):
/// which part is wgpu-core bookkeeping and which is the HAL / driver call.
pub(crate) const SUB_SBG_TRACK: usize = 0;
pub(crate) const SUB_SBG_MERGE: usize = 1;
pub(crate) const SUB_SBG_ASSIGN: usize = 2;
pub(crate) const SUB_DRAW_READY: usize = 3;
pub(crate) const SUB_FLUSH_HAL_BIND: usize = 4;
pub(crate) const SUB_DRAW_TRACK: usize = 5;
pub(crate) const SUB_DRAW_HAL: usize = 6;
pub(crate) const SUB_PASS_TOTAL: usize = 7;
pub(crate) const SUB_FLUSH_INIT: usize = 8;
/// Render lead v11 (polish-12 central hall: queue submit 8.1 ms/frame, no breakdown): the phases of
/// `Queue::submit`. Diagnostic only; no behaviour change.
pub(crate) const SUB_SUBMIT_VALIDATE: usize = 9;
pub(crate) const SUB_SUBMIT_INIT: usize = 10;
pub(crate) const SUB_SUBMIT_BARRIERS: usize = 11;
pub(crate) const SUB_SUBMIT_HAL: usize = 12;
pub(crate) const SUB_SUBMIT_MAINTAIN: usize = 13;
/// Render lead v12 (render-63 H: `submit maintain` 5.1 ms, async drop parked): where the inline
/// drop of completed encoders goes: the raw encoder reset + return to the allocator, the trackers'
/// resource references, and the temp resources / pending-write maps. Diagnostic only.
pub(crate) const SUB_MAINTAIN_RESET: usize = 14;
pub(crate) const SUB_MAINTAIN_TRACKERS: usize = 15;
pub(crate) const SUB_MAINTAIN_TEMP: usize = 16;
const N_SUB: usize = 17;
const SUB_NAMES: [&str; N_SUB] = ["bg track", "bg merge", "bg assign", "draw ready+flush", "flush HAL bind", "draw track+init", "draw HAL", "render pass total", "flush first-use init", "submit validate", "submit mem init", "submit device barriers", "submit HAL", "submit maintain", "maintain: encoder reset", "maintain: tracker refs", "maintain: temp + pending"];

/// Adds `ns` to a sub-step total (for spans that aren't a lexical scope).
pub(crate) fn sub_add(k: usize, ns: u64) {
    if enabled() {
        SUB_NS[k].fetch_add(ns, Relaxed);
    }
}

/// Render lead v12 (render-64 H: `maintain: temp + pending` 3-5 ms/frame = the staging buffers of
/// every queue write being destroyed): staging buffer traffic per frame. [created, reused from the
/// pool, destroyed, returned to the pool, ns spent creating + destroying].
pub(crate) const ST_CREATED: usize = 0;
pub(crate) const ST_REUSED: usize = 1;
pub(crate) const ST_DESTROYED: usize = 2;
pub(crate) const ST_POOLED: usize = 3;
pub(crate) const ST_NS: usize = 4;
pub(crate) const ST_CREATED_BYTES: usize = 5;
static STAGING: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Bytes currently parked in the staging pool.
pub(crate) static STAGING_POOL_BYTES: AtomicU64 = AtomicU64::new(0);
/// Peak of [`STAGING_POOL_BYTES`] since start (hard cap `resource::STAGING_POOL_MAX_BYTES`).
pub(crate) static STAGING_POOL_PEAK: AtomicU64 = AtomicU64::new(0);

pub(crate) fn staging_pool_bytes(b: u64) {
    STAGING_POOL_BYTES.store(b, Relaxed);
    STAGING_POOL_PEAK.fetch_max(b, Relaxed);
}

pub(crate) fn staging(k: usize, n: u64) {
    if enabled() {
        STAGING[k].fetch_add(n, Relaxed);
    }
}

/// Render lead v12: per render-pass label, every 5 s with `OPENHL_WGPU_PASS_PROF=1` (diagnostic):
/// passes, replay ms, full bind-group merges and the views they walked, and the bind-group labels
/// that carry the most merged views. Says which passes walk the bindless material slabs.
pub(crate) fn pass_prof() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WGPU_PASS_PROF").is_ok_and(|v| v == "1"))
}

std::thread_local! {
    /// (merges, views) merged by the render pass this thread is replaying.
    static PASS_MERGES: core::cell::Cell<(u64, u64)> = const { core::cell::Cell::new((0, 0)) };
}

/// (passes, ns, merges, views, commands) per pass label.
static PASS_LABELS: std::sync::Mutex<Option<std::collections::HashMap<alloc::string::String, [u64; 5]>>> = std::sync::Mutex::new(None);
/// (merges, views) per merged bind-group label.
static MERGE_LABELS: std::sync::Mutex<Option<std::collections::HashMap<alloc::string::String, [u64; 2]>>> = std::sync::Mutex::new(None);

fn bump<const K: usize>(m: &std::sync::Mutex<Option<std::collections::HashMap<alloc::string::String, [u64; K]>>>, label: &str, add: [u64; K]) {
    let label = if label.is_empty() { "(unlabeled)" } else { label };
    if let Ok(mut g) = m.lock() {
        let map = g.get_or_insert_with(Default::default);
        let e = match map.get_mut(label) {
            Some(e) => e,
            None => map.entry(alloc::string::String::from(label)).or_insert([0; K]),
        };
        for (a, b) in e.iter_mut().zip(add) {
            *a += b;
        }
    }
}

/// A full merge of a bind group into the current render pass's usage scope.
pub(crate) fn pass_merge(bg_label: &str, views: usize) {
    if !pass_prof() {
        return;
    }
    PASS_MERGES.with(|c| {
        let (m, v) = c.get();
        c.set((m + 1, v + views as u64));
    });
    bump(&MERGE_LABELS, bg_label, [1, views as u64]);
}

/// One render pass replay (`OPENHL_WGPU_PASS_PROF=1`), logged by label when dropped.
pub(crate) struct PassProf(Option<(Instant, alloc::string::String, usize)>);

pub(crate) fn pass_begin(label: Option<&str>, commands: usize) -> PassProf {
    if !pass_prof() {
        return PassProf(None);
    }
    PASS_MERGES.with(|c| c.set((0, 0)));
    PassProf(Some((Instant::now(), alloc::string::String::from(label.unwrap_or("")), commands)))
}

impl Drop for PassProf {
    fn drop(&mut self) {
        let Some((t0, label, commands)) = self.0.take() else { return };
        let (m, v) = PASS_MERGES.with(|c| c.replace((0, 0)));
        bump(&PASS_LABELS, &label, [1, t0.elapsed().as_nanos() as u64, m, v, commands as u64]);
    }
}

fn log_pass_prof(frames: f64) {
    if !pass_prof() {
        return;
    }
    let take = |m: &std::sync::Mutex<Option<std::collections::HashMap<alloc::string::String, [u64; 5]>>>| m.lock().ok().and_then(|mut g| g.take()).unwrap_or_default();
    let mut passes: alloc::vec::Vec<_> = take(&PASS_LABELS).into_iter().collect();
    passes.sort_by(|a, b| b.1[1].cmp(&a.1[1]));
    let parts: alloc::vec::Vec<alloc::string::String> = passes
        .iter()
        .map(|(k, v)| alloc::format!("{k} x{:.1} {:.2} ms, {:.1} merges, {:.0} views, {:.0} cmds", v[0] as f64 / frames, v[1] as f64 / frames / 1e6, v[2] as f64 / frames, v[3] as f64 / frames, v[4] as f64 / frames))
        .collect();
    log::info!(target: "openhl_wgpu", "wgpu-core render passes per frame ({} labels): {}", passes.len(), parts.join(" | "));
    let mut merges: alloc::vec::Vec<_> = MERGE_LABELS.lock().ok().and_then(|mut g| g.take()).unwrap_or_default().into_iter().collect();
    merges.sort_by(|a, b| b.1[1].cmp(&a.1[1]));
    let parts: alloc::vec::Vec<alloc::string::String> = merges
        .iter()
        .take(12)
        .map(|(k, v)| alloc::format!("{k} {:.1} merges, {:.0} views", v[0] as f64 / frames, v[1] as f64 / frames))
        .collect();
    log::info!(target: "openhl_wgpu", "wgpu-core merged bind groups per frame by label: {}", parts.join(" | "));
}
static SUB_NS: [AtomicU64; N_SUB] = [const { AtomicU64::new(0) }; N_SUB];

/// Event counters per frame (render-41: what the bind-group merge and the first-flush init work
/// actually walk).
pub(crate) const C_MERGE_FULL: usize = 0;
pub(crate) const C_MERGE_SETTLED: usize = 1;
pub(crate) const C_MERGE_BUFFERS: usize = 2;
pub(crate) const C_MERGE_VIEWS: usize = 3;
pub(crate) const C_FLUSH_FIRST: usize = 4;
pub(crate) const C_FLUSH_TEX_RANGES: usize = 5;
pub(crate) const C_FLUSH_BUF_RANGES: usize = 6;
pub(crate) const C_PASSES: usize = 7;
/// render-49 (settled still 0): why groups don't settle. Full merges of settle-eligible groups;
/// submit-time settles refused for a generation bump / an encoder-written texture / done; stable
/// textures written by the queue / an encoder (each invalidates its groups) and groups invalidated.
pub(crate) const C_MERGE_ELIGIBLE: usize = 8;
pub(crate) const C_SETTLE_GEN: usize = 9;
pub(crate) const C_SETTLE_ENC: usize = 10;
pub(crate) const C_SETTLE_OK: usize = 11;
pub(crate) const C_WRITE_QUEUE: usize = 12;
pub(crate) const C_WRITE_ENC: usize = 13;
pub(crate) const C_INVALIDATED: usize = 14;
/// Codex review repairs: settles refused over uninitialized ranges; encoder writes that first
/// tracked a skipped texture as sampled; textures re-tracked at submit for written skipped groups.
pub(crate) const C_SETTLE_UNINIT: usize = 15;
pub(crate) const C_SKIP_PREWRITE: usize = 16;
pub(crate) const C_SKIP_REBUILT: usize = 17;
const C_NAMES: [&str; 18] = ["merges full", "merges settled", "merged buffers", "merged views", "first flushes", "flush tex ranges", "flush buf ranges", "passes", "full merges eligible", "settle refused (gen)", "settle refused (enc-written)", "settled", "stable queue writes", "stable encoder writes", "groups invalidated", "settle refused (uninit)", "skip pre-write tracks", "skip textures rebuilt at submit"];
static CNT: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

/// render-49: labels of the first stable textures flagged encoder-written (they never settle).
static ENC_LABELS: std::sync::Mutex<alloc::vec::Vec<alloc::string::String>> = std::sync::Mutex::new(alloc::vec::Vec::new());

pub(crate) fn note_encoder_written(label: &str) {
    if let Ok(mut v) = ENC_LABELS.lock() {
        if v.len() < 12 {
            v.push(alloc::string::String::from(if label.is_empty() { "<unlabeled>" } else { label }));
        }
    }
}

pub(crate) fn count(k: usize, n: usize) {
    if k >= C_SETTLE_OK {
        TEST_CNT.with(|c| c.borrow_mut()[k] += n as u64);
    }
    if enabled() {
        CNT[k].fetch_add(n as u64, Relaxed);
    }
}

std::thread_local! {
    /// Per-thread totals of the settle / skip counters (submits run on the calling thread), for
    /// headless tests (`openhl_test_counters`).
    static TEST_CNT: core::cell::RefCell<[u64; 18]> = const { core::cell::RefCell::new([0; 18]) };
}

/// OpenHL test hook: this thread's totals of (groups settled, settles refused for uninitialized
/// ranges, encoder writes that first tracked a skipped texture as sampled, textures re-tracked at
/// submit for skipped groups written since they settled).
pub fn openhl_test_counters() -> [u64; 4] {
    TEST_CNT.with(|c| {
        let c = c.borrow();
        [c[C_SETTLE_OK], c[C_SETTLE_UNINIT], c[C_SKIP_PREWRITE], c[C_SKIP_REBUILT]]
    })
}

pub(crate) struct SubScope(usize, Option<Instant>);

pub(crate) fn sub(k: usize) -> SubScope {
    SubScope(k, enabled().then(Instant::now))
}

impl Drop for SubScope {
    fn drop(&mut self) {
        if let Some(t0) = self.1 {
            SUB_NS[self.0].fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
        }
    }
}

pub(crate) struct CmdScope(usize, Option<Instant>);

impl Drop for CmdScope {
    fn drop(&mut self) {
        if let Some(t0) = self.1 {
            CMD_NS[self.0].fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
        }
    }
}

pub(crate) fn count_render_command(c: &crate::command::ArcRenderCommand) -> CmdScope {
    use crate::command::ArcRenderCommand as C;
    if !enabled() {
        return CmdScope(6, None);
    }
    let k = match c {
        C::Draw { .. } | C::DrawIndexed { .. } | C::DrawMeshTasks { .. } => 0,
        C::DrawIndirect { count, .. } => {
            INDIRECT_DRAWS.fetch_add(*count as u64, Relaxed);
            1
        }
        C::MultiDrawIndirectCount { .. } => 2,
        C::SetBindGroup { .. } => 3,
        C::SetPipeline(_) => 4,
        C::SetVertexBuffer { .. } | C::SetIndexBuffer { .. } => 5,
        _ => 6,
    };
    CMDS[k].fetch_add(1, Relaxed);
    CmdScope(k, Some(Instant::now()))
}

fn frame_done() {
    FRAMES.fetch_add(1, Relaxed);
    let now_ms = epoch().elapsed().as_millis() as u64;
    let last = LAST_LOG_MS.load(Relaxed);
    if now_ms < last + 5000 || LOGGING.swap(true, Relaxed) {
        return;
    }
    LAST_LOG_MS.store(now_ms, Relaxed);
    let frames = FRAMES.swap(0, Relaxed).max(1) as f64;
    let bg_n = N[BIND_GROUP].load(Relaxed).max(1) as f64;
    let bg_tex = BG_TEXTURES.swap(0, Relaxed) as f64 / bg_n;
    let mut parts = alloc::vec::Vec::new();
    for k in 0..6 {
        let ns = NS[k].swap(0, Relaxed) as f64;
        let n = N[k].swap(0, Relaxed);
        let mx = MAX[k].swap(0, Relaxed) as f64;
        parts.push(alloc::format!("{} {:.2} ms/frame ({:.1}/frame, max {:.2} ms)", NAMES[k], ns / frames / 1e6, n as f64 / frames, mx / 1e6));
    }
    log::info!(target: "openhl_wgpu", "wgpu-core time over {} frames: {}", frames as u64, parts.join(" | "));
    let cmds: alloc::vec::Vec<alloc::string::String> = (0..7)
        .map(|k| alloc::format!("{} {:.0} ({:.2} ms)", CMD_NAMES[k], CMDS[k].swap(0, Relaxed) as f64 / frames, CMD_NS[k].swap(0, Relaxed) as f64 / frames / 1e6))
        .collect();
    log::info!(target: "openhl_wgpu", "wgpu-core render commands per frame: {} | indirect draws {:.0}", cmds.join(" | "), INDIRECT_DRAWS.swap(0, Relaxed) as f64 / frames);
    let subs: alloc::vec::Vec<alloc::string::String> = (0..N_SUB).map(|k| alloc::format!("{} {:.2} ms", SUB_NAMES[k], SUB_NS[k].swap(0, Relaxed) as f64 / frames / 1e6)).collect();
    log::info!(target: "openhl_wgpu", "wgpu-core replay steps per frame: {}", subs.join(" | "));
    let cnts: alloc::vec::Vec<alloc::string::String> = (0..18).map(|k| alloc::format!("{} {:.0}", C_NAMES[k], CNT[k].swap(0, Relaxed) as f64 / frames)).collect();
    log::info!(target: "openhl_wgpu", "wgpu-core replay counts per frame: {}", cnts.join(" | "));
    log_pass_prof(frames);
    let st: alloc::vec::Vec<f64> = (0..6).map(|k| STAGING[k].swap(0, Relaxed) as f64 / frames).collect();
    log::info!(
        target: "openhl_wgpu",
        "wgpu-core staging buffers per frame: created {:.1} ({:.2} MiB) | reused {:.1} | destroyed {:.1} | retired {:.1} | create+destroy {:.2} ms | pool holds {:.1} MiB (peak {:.1}, cap {} MiB)",
        st[0], st[5] / (1024.0 * 1024.0), st[1], st[2], st[3], st[4] / 1e6,
        STAGING_POOL_BYTES.load(Relaxed) as f64 / (1024.0 * 1024.0),
        STAGING_POOL_PEAK.load(Relaxed) as f64 / (1024.0 * 1024.0),
        crate::resource::STAGING_POOL_MAX_BYTES >> 20
    );
    if let Ok(mut v) = ENC_LABELS.lock() {
        if !v.is_empty() {
            log::info!(target: "openhl_wgpu", "wgpu-core newly encoder-written stable textures: {}", v.join(", "));
            v.clear();
        }
    }
    let mut by_label: alloc::vec::Vec<_> = BG_LABELS.lock().ok().and_then(|mut m| m.take()).map(|m| m.into_iter().collect()).unwrap_or_default();
    let fmt = |(k, (n, t)): &(alloc::string::String, (u64, u64))| alloc::format!("{k} {:.1}/frame ({:.0} tex)", *n as f64 / frames, *t as f64 / (*n).max(1) as f64);
    by_label.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    let top: alloc::vec::Vec<alloc::string::String> = by_label.iter().take(8).map(fmt).collect();
    log::info!(target: "openhl_wgpu", "wgpu-core bind groups created by label: {}", top.join(" | "));
    // Render lead v12 (render-64: 65 groups/frame averaging 81 textures, i.e. a ~5k-view material
    // slab rebuilt every frame, hidden from the by-count list): the labels by textures referenced.
    by_label.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    let top: alloc::vec::Vec<alloc::string::String> = by_label.iter().take(6).map(fmt).collect();
    log::info!(target: "openhl_wgpu", "wgpu-core bind groups created by textures referenced: {}", top.join(" | "));
    let g = |k: usize| GAUGE[k].load(Relaxed);
    log::info!(
        target: "openhl_wgpu",
        "wgpu-core live: tracked resources {} | bind groups {} (created ones reference {:.0} textures on average) | staging buffers {} ({:.0} MiB) | in-flight submissions {} holding {} command buffers",
        g(G_TRACKED),
        g(G_BIND_GROUPS),
        bg_tex,
        g(G_STAGING),
        g(G_STAGING_BYTES) as f64 / (1024.0 * 1024.0),
        g(G_ACTIVE_SUBMISSIONS),
        g(G_ACTIVE_ENCODERS)
    );
    LOGGING.store(false, Relaxed);
}
