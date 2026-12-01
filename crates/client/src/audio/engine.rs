//! Music playback over [`MusicGraph`] with kira.
//!
//! Everything is placed on one kira clock (1000 ticks/s), so segment starts,
//! fades and stops are scheduled sample-accurately ahead of time instead of
//! from the frame loop:
//! - a *segment* is played by starting each of its tracks' clips at
//!   `t0 + play_at + begin_trim` (from `begin_trim` in the file) and stopping it
//!   at `t0 + play_at + src_duration + end_trim`; `t0` is the clock time of the
//!   segment's position 0, so pre-entry audio and post-exit tails fall where
//!   the composer put them;
//! - *continuation*: the next segment of the playlist is scheduled a few
//!   seconds ahead with its entry cue on the current segment's exit cue;
//! - *transitions* (target path changed): the switch whose choice changed
//!   supplies HL's transition rule — sync point (immediate / next grid, bar,
//!   beat, marker / exit cue), source fade-out (time, offset, curve) or
//!   post-exit tail, destination fade-in and entry (entry cue, same time,
//!   last exit position), and an optional transition segment. A planned
//!   transition stays revocable until just before its sync point.
//! - Without a rule (or across the root) we crossfade over [`FALLBACK_FADE_S`].
//!
//! Without an audio device the engine runs "dry" on the wall clock: the same
//! scheduling and logs, no sound (used by tests/headless runs).

use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use kira::{
    AudioManager, AudioManagerSettings, Decibels, Easing, StartTime, Tween,
    clock::{ClockHandle, ClockSpeed, ClockTime},
    sound::{
        FromFileError, PlaybackState,
        streaming::{StreamingSoundData, StreamingSoundHandle},
    },
};

use super::graph::{Cursor, Fade, MusicGraph, Node, Rng, Rule, States, pick_clips};
use super::out::OutBackend;

/// Scheduling lead: anything placed on the clock is at least this far ahead.
const LEAD_S: f64 = 0.12;
/// A planned transition is committed (sounds scheduled) this long before its sync point.
const COMMIT_S: f64 = 0.35;
/// The next playlist segment is scheduled this long before the current exit cue.
const HORIZON_S: f64 = 4.0;
/// Crossfade used where the graph gives no rule (and for the first start).
pub const FALLBACK_FADE_S: f64 = 1.5;
const TICKS_PER_S: f64 = 1000.0;

type Handle = StreamingSoundHandle<FromFileError>;

struct Backend {
    manager: AudioManager<OutBackend>,
    clock: ClockHandle,
}

struct Voice {
    handle: Option<Handle>,
    start: f64,
    end: f64,
    /// Its stop has been sent (the clip-end stop, or a transition's fade-out / cut).
    stop_sent: bool,
}

/// The clip-end stop goes out this long before the clip's end (rc86, see [`late_stop_enabled`]).
const END_STOP_LEAD_S: f64 = 0.3;

/// `OPENHL_MUSIC_LATE_STOP=0`: every clip's end stop is sent when it starts again (rc85).
///
/// kira's `stop` takes effect on the playback state at once and only delays its fade: sent with
/// the clip, it replaced the clip's fade-in (from silence) with a fade from the current level,
/// silence, to silence. Every segment entered with a fade-in - the first after each transition,
/// which is how the castle suites start - played silently to its end (171 s for the castle
/// exploration suite); music came back only on the next playlist segment, if the player stayed.
pub fn late_stop_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_MUSIC_LATE_STOP").is_ok_and(|v| v.trim() == "0"))
}

/// Whether a voice's clip-end stop is due now (it has started and its end is near).
pub fn end_stop_due(start: f64, end: f64, now: f64) -> bool {
    now >= start && now >= end - END_STOP_LEAD_S
}

/// One scheduled segment instance.
#[derive(Clone, Debug)]
pub struct SegPlay {
    pub seg: u32,
    /// Clock time (s) of segment position 0.
    pub t0: f64,
    pub entry: f64,
    pub exit: f64,
    pub dur: f64,
}

impl SegPlay {
    fn exit_at(&self) -> f64 {
        self.t0 + self.exit
    }
    fn entry_at(&self) -> f64 {
        self.t0 + self.entry
    }
}

/// What the current leaf (playlist or lone segment) plays next.
#[derive(Clone, Debug)]
struct Leaf {
    id: u32,
    cursor: Option<Cursor>,
    single_done: bool,
}

impl Leaf {
    fn new(graph: &MusicGraph, id: u32) -> Self {
        let cursor = graph.nodes.get(&id).and_then(|n| n.playlist.as_ref()).map(Cursor::new);
        Self { id, cursor, single_done: false }
    }

    fn next(&mut self, graph: &MusicGraph, rng: &mut Rng) -> Option<u32> {
        match &mut self.cursor {
            Some(c) => c.next(rng, graph),
            None if !self.single_done && graph.nodes.get(&self.id).is_some_and(|n| n.kind == "segment") => {
                self.single_done = true;
                Some(self.id)
            }
            None => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Pending {
    path: Vec<u32>,
    at: f64,
    sync: String,
    rule: Option<Rule>,
}

/// Snapshot for the HUD / logs.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub audio: bool,
    pub path: Vec<u32>,
    pub segment: Option<u32>,
    pub seg_pos: f64,
    pub seg_exit: f64,
    pub next_segment: Option<(u32, f64)>,
    pub pending: Option<(u32, String, f64)>,
    pub voices: usize,
}

pub struct Engine {
    pub graph: MusicGraph,
    backend: Option<Backend>,
    wall0: Instant,
    rng: Rng,
    seq: HashMap<u32, u32>,
    voices: Vec<Voice>,
    /// Path now playing (root .. leaf; leaf 0 = silence).
    path: Vec<u32>,
    leaf: Option<Leaf>,
    cur: Option<SegPlay>,
    next: Option<SegPlay>,
    pending: Option<Pending>,
    /// Where each leaf was left (for "last exit position" re-entry).
    memory: HashMap<u32, (Leaf, u32, f64)>,
    states: States,
    master_db: f32,
    muted: bool,
    /// After a [`Engine::cut`]: nothing new starts before this clock time (the old music has
    /// faded out completely first).
    hold_until: f64,
    /// Stinger dont-repeat memory: key -> clock time it last played.
    stingers: HashMap<u32, f64>,
    /// Human-readable events since the last drain.
    pub log: Vec<String>,
    /// A content-pack track playing in place of HL's music ([`Engine::play_pack`]).
    pack: Option<Handle>,
    pack_active: bool,
}

impl Engine {
    /// `audio = false` (or no output device) runs dry on the wall clock.
    pub fn new(graph: MusicGraph, audio: bool, seed: u64) -> Self {
        let backend = if audio {
            match AudioManager::<OutBackend>::new(AudioManagerSettings::default()) {
                Ok(mut manager) => match {
                    super::apply_test_volume(&mut manager);
                    manager.add_clock(ClockSpeed::TicksPerSecond(TICKS_PER_S))
                } {
                    Ok(mut clock) => {
                        clock.start();
                        Some(Backend { manager, clock })
                    }
                    Err(e) => {
                        eprintln!("music: cannot add clock ({e}); running without sound");
                        None
                    }
                },
                Err(e) => {
                    eprintln!("music: no audio output ({e}); running without sound");
                    None
                }
            }
        } else {
            None
        };
        Self {
            graph,
            backend,
            wall0: Instant::now(),
            rng: Rng::new(seed),
            seq: HashMap::new(),
            voices: vec![],
            path: vec![],
            leaf: None,
            cur: None,
            next: None,
            pending: None,
            memory: HashMap::new(),
            states: States::new(),
            master_db: 0.0,
            muted: false,
            hold_until: 0.0,
            stingers: HashMap::new(),
            log: vec![],
            pack: None,
            pack_active: false,
        }
    }

    pub fn has_audio(&self) -> bool {
        self.backend.is_some()
    }

    /// Music clock, seconds.
    pub fn now(&self) -> f64 {
        match &self.backend {
            Some(b) => {
                let t = b.clock.time();
                (t.ticks as f64 + t.fraction) / TICKS_PER_S
            }
            None => self.wall0.elapsed().as_secs_f64(),
        }
    }

    fn clock_time(&self, t: f64) -> StartTime {
        match &self.backend {
            Some(b) => StartTime::ClockTime(ClockTime::from_ticks_f64(b.clock.id(), (t * TICKS_PER_S).max(0.0))),
            None => StartTime::Immediate,
        }
    }

    pub fn set_master(&mut self, db: f32, muted: bool) {
        if (db - self.master_db).abs() < 1e-3 && muted == self.muted {
            return;
        }
        self.master_db = db;
        self.muted = muted;
        if let Some(b) = &mut self.backend {
            let v = if muted { Decibels::SILENCE } else { Decibels(db + super::test_volume_db()) };
            b.manager.main_track().set_volume(v, Tween { duration: Duration::from_millis(150), ..Default::default() });
        }
    }

    /// The path currently heard (or being faded to).
    pub fn path(&self) -> &[u32] {
        &self.path
    }

    pub fn status(&self) -> Status {
        let now = self.now();
        Status {
            audio: self.backend.is_some(),
            path: self.path.clone(),
            segment: self.cur.as_ref().map(|s| s.seg),
            seg_pos: self.cur.as_ref().map_or(0.0, |s| now - s.t0),
            seg_exit: self.cur.as_ref().map_or(0.0, |s| s.exit),
            next_segment: self.next.as_ref().map(|s| (s.seg, s.entry_at() - now)),
            pending: self.pending.as_ref().map(|p| (*p.path.last().unwrap_or(&0), p.sync.clone(), p.at - now)),
            voices: self.voices.iter().filter(|v| v.end > now).count(),
        }
    }

    /// A server content-pack track (docs/design/content-packs.md §5.4) replaces HL's music until
    /// [`Engine::stop_pack`]: HL's music fades out over `fade_s`, then the client-written Ogg
    /// stream (`packs::audio::MusicStream::ogg`, decoded by the same symphonia Vorbis decoder as HL's
    /// music) starts on this engine's main track, under the music volume and mute. False when the
    /// stream is refused (it then stays HL's music).
    pub fn play_pack(&mut self, ogg: Vec<u8>, fade_s: f64, looped: bool) -> bool {
        let data = match StreamingSoundData::from_cursor(std::io::Cursor::new(ogg)) {
            Ok(d) => d,
            Err(e) => {
                self.log.push(format!("pack music refused: {e}"));
                return false;
            }
        };
        self.stop_pack(0.05);
        self.cut(fade_s);
        let fade = Tween { duration: Duration::from_secs_f64(fade_s.max(0.05)), ..Default::default() };
        let mut data = data.fade_in_tween(fade);
        if looped {
            data = data.loop_region(..);
        }
        let start = self.clock_time(self.hold_until);
        self.pack_active = true;
        if let Some(b) = &mut self.backend {
            match b.manager.play(data.start_time(start)) {
                Ok(h) => self.pack = Some(h),
                Err(e) => self.log.push(format!("pack music not started: {e}")),
            }
        }
        true
    }

    /// Gives the music back to HL (it restarts on the next [`Engine::update`]).
    pub fn stop_pack(&mut self, fade_s: f64) {
        if let Some(mut h) = self.pack.take() {
            h.stop(Tween { duration: Duration::from_secs_f64(fade_s.max(0.01)), ..Default::default() });
        }
        if self.pack_active {
            self.pack_active = false;
            self.hold_until = self.now() + fade_s;
        }
    }

    /// A pack track is playing in place of HL's music.
    pub fn pack_active(&self) -> bool {
        self.pack_active
    }

    /// Requests the music for `states` under `root` (HL's decision trees pick the
    /// container); call every frame. Cheap when nothing changed.
    pub fn update(&mut self, root: u32, states: &States) {
        if self.pack_active {
            // A pack track owns the music; HL's director waits.
            return;
        }
        self.states = states.clone();
        let mut rng = self.rng.clone();
        let want = self.graph.resolve(root, states, &mut rng);
        self.rng = rng;
        self.retarget(want);
        self.tick();
    }

    /// Stops everything with a short fade.
    pub fn stop_all(&mut self, fade_s: f64) {
        let now = self.now();
        for v in &mut self.voices {
            if let Some(h) = &mut v.handle {
                h.stop(Tween { duration: Duration::from_secs_f64(fade_s.max(0.01)), ..Default::default() });
            }
            v.end = v.end.min(now + fade_s);
            v.stop_sent = true;
        }
        self.cur = None;
        self.next = None;
        self.pending = None;
        self.leaf = None;
        self.path.clear();
    }

    /// A hard cut (the front end's menu music <-> the world's music must never overlap): the
    /// current music fades out over `fade_s` and whatever comes next starts only after that.
    pub fn cut(&mut self, fade_s: f64) {
        let now = self.now();
        self.log.push(format!("t={now:.2} cut ({fade_s:.1} s fade, nothing new before it ends)"));
        self.stop_all(fade_s);
        self.hold_until = now + fade_s;
    }

    /// Plays HL's music event `event` as a stinger over the current music (see
    /// [`MusicGraph::stinger_for`]); `false` when it resolves to nothing or is inside its
    /// dont-repeat time. A stinger never changes what the director is playing.
    pub fn post_stinger(&mut self, root: u32, event: u32) -> bool {
        let now = self.now();
        if now < self.hold_until || self.pack_active {
            return false;
        }
        let mut rng = self.rng.clone();
        let found = self.graph.stinger_for(root, event, &self.states, &self.path, &mut rng);
        self.rng = rng;
        let Some((seg, key, dont_repeat_ms)) = found else {
            self.log.push(format!("t={now:.2} stinger {} resolves to nothing here", self.graph.label(event)));
            return false;
        };
        if self.stingers.get(&key).is_some_and(|t| now - t < f64::from(dont_repeat_ms.max(0)) / 1000.0) {
            return false;
        }
        self.stingers.insert(key, now);
        let ok = self.schedule_segment(seg, now + LEAD_S, 0.0, None, now).is_some();
        self.log.push(format!("t={now:.2} stinger {} -> segment {}", self.graph.label(event), self.graph.label(seg)));
        ok
    }

    fn target(&self) -> &[u32] {
        self.pending.as_ref().map_or(&self.path, |p| &p.path)
    }

    fn retarget(&mut self, want: Vec<u32>) {
        let leaf_of = |p: &[u32]| p.last().copied().unwrap_or(0);
        if leaf_of(&want) == leaf_of(self.target()) {
            return;
        }
        let now = self.now();
        if leaf_of(&want) == leaf_of(&self.path) {
            // Back to what is playing before the planned change happened: cancel it.
            if let Some(p) = self.pending.take() {
                self.log.push(format!("t={now:.2} cancel transition to {}", self.graph.label(leaf_of(&p.path))));
            }
            return;
        }
        // Where the paths diverge: that switch's rule governs (src/dst = its children).
        let i = self.path.iter().zip(&want).take_while(|(a, b)| a == b).count();
        let rule = if i > 0 && i < want.len() {
            let owner = want[i - 1];
            let src = self.path.get(i).copied().unwrap_or(0);
            self.graph.rule(owner, src, want[i]).cloned()
        } else {
            None
        };
        let (at, sync) = match (&rule, &self.cur) {
            (Some(r), Some(cur)) => (self.sync_time(cur, &r.sync, now), r.sync.clone()),
            (_, _) => (now + LEAD_S, "immediate".into()),
        };
        let at = at.max(self.hold_until);
        self.log.push(format!(
            "t={now:.2} plan {} -> {} ({} in {:.2} s{})",
            self.graph.label(leaf_of(&self.path)),
            self.graph.label(leaf_of(&want)),
            sync,
            at - now,
            if rule.is_none() { ", no rule: crossfade" } else { "" }
        ));
        self.pending = Some(Pending { path: want, at, sync, rule });
    }

    /// Clock time of the rule's sync point in the current segment.
    fn sync_time(&self, cur: &SegPlay, sync: &str, now: f64) -> f64 {
        let base = now + LEAD_S;
        let node = self.graph.nodes.get(&cur.seg);
        let meter = node.and_then(|n| n.meter.clone()).unwrap_or_default();
        let beat = if meter.tempo > 0.0 { 60.0 / meter.tempo * 4.0 / f64::from(meter.beat_value.max(1)) } else { 0.0 };
        let aligned = |origin: f64, period: f64| -> f64 {
            if period <= 0.01 {
                return base;
            }
            let k = ((base - origin) / period).ceil().max(0.0);
            origin + k * period
        };
        let exit = cur.exit_at().max(base);
        let t = match sync {
            "immediate" => base,
            "next_beat" => aligned(cur.entry_at(), beat),
            "next_bar" => aligned(cur.entry_at(), beat * f64::from(meter.beats_per_bar.max(1))),
            "next_grid" => aligned(cur.entry_at() + meter.grid_offset_ms / 1000.0, meter.grid_period_ms / 1000.0),
            "next_marker" | "next_user_marker" => {
                let user = sync == "next_user_marker";
                node.and_then(|n| {
                    n.markers
                        .iter()
                        .filter(|m| !user || (m.id != 43573010 && m.id != 1539036744))
                        .map(|m| cur.t0 + m.pos_ms / 1000.0)
                        .filter(|&t| t >= base)
                        .reduce(f64::min)
                })
                .unwrap_or(exit)
            }
            _ => exit, // exit_marker, entry_marker, unknown
        };
        t.min(exit.max(base)).max(base)
    }

    fn tick(&mut self) {
        let now = self.now();
        // Commit a planned transition shortly before its sync point.
        if let Some(p) = &self.pending
            && now >= p.at - COMMIT_S
        {
            let p = self.pending.take().unwrap();
            self.commit(p, now);
        }
        // Continuation: queue the leaf's next segment on the current exit cue.
        if let Some(cur) = self.cur.clone()
            && self.next.is_none()
            && now >= cur.exit_at() - HORIZON_S
            && self.pending.as_ref().is_none_or(|p| p.at > cur.exit_at())
            && let Some(mut leaf) = self.leaf.take()
        {
            let mut rng = self.rng.clone();
            let seg = leaf.next(&self.graph, &mut rng);
            self.rng = rng;
            self.leaf = Some(leaf);
            match seg {
                Some(seg) => {
                    let entry = self.graph.nodes.get(&seg).map_or(0.0, |n| n.entry_ms / 1000.0);
                    let t0 = cur.exit_at() - entry;
                    if let Some(sp) = self.schedule_segment(seg, t0, 0.0, None, now) {
                        self.next = Some(sp);
                    }
                }
                None => {
                    // Finished (non-looping playlist / lone segment): silence until the target changes.
                    self.log.push(format!("t={now:.2} {} finished", self.graph.label(self.path.last().copied().unwrap_or(0))));
                    self.leaf = None;
                }
            }
        }
        // Promote next -> current at its entry cue.
        if let Some(n) = &self.next
            && now >= n.entry_at()
        {
            let n = self.next.take().unwrap();
            self.log.push(format!("t={now:.2} segment {} ({:.1} s)", self.graph.label(n.seg), n.exit - n.entry));
            self.cur = Some(n);
        }
        if let Some(c) = &self.cur
            && self.next.is_none()
            && self.leaf.is_none()
            && now > c.t0 + c.dur + 0.5
        {
            self.cur = None;
        }
        // Clip-end stops, sent once the clip is playing (its fade-in, if any, has run).
        if late_stop_enabled() {
            let mut due = vec![];
            for (i, v) in self.voices.iter().enumerate() {
                if !v.stop_sent && v.handle.is_some() && end_stop_due(v.start, v.end, now) {
                    due.push((i, self.clock_time(v.end - 0.02)));
                }
            }
            for (i, start_time) in due {
                let v = &mut self.voices[i];
                if let Some(h) = &mut v.handle {
                    h.stop(Tween { start_time, duration: Duration::from_millis(20), easing: Easing::Linear });
                }
                v.stop_sent = true;
            }
        }
        // Surface decode errors, drop finished voices.
        for v in &mut self.voices {
            if let Some(e) = v.handle.as_mut().and_then(|h| h.pop_error()) {
                self.log.push(format!("t={now:.2} decode error: {e}"));
            }
        }
        self.voices.retain(|v| {
            let alive = v.handle.as_ref().is_some_and(|h| h.state() != PlaybackState::Stopped);
            now < v.end + 1.0 || alive && now < v.end + 30.0
        });
    }

    fn commit(&mut self, p: Pending, now: f64) {
        let at = p.at.max(now + LEAD_S);
        let rule = p.rule.clone();
        // 1. The old material: drop what has not started, fade/stop the rest.
        let (fade_len, fade_start, keep_tail) = match &rule {
            Some(r) => {
                let (len, start) = fade_out_window(&r.src_fade, at);
                (len, start, r.play_post_exit && r.sync == "exit_marker" && r.src_fade.time_ms <= 0)
            }
            None => (FALLBACK_FADE_S, at, false),
        };
        let easing = rule.as_ref().map_or(Easing::Linear, |r| easing_of(r.src_fade.curve));
        let start_time = self.clock_time(fade_start);
        for v in &mut self.voices {
            if v.start >= at - 1e-3 {
                if let Some(h) = &mut v.handle {
                    h.stop(Tween { duration: Duration::from_millis(5), ..Default::default() });
                }
                v.end = v.end.min(now);
                v.stop_sent = true;
            } else if !keep_tail && v.end > at {
                if let Some(h) = &mut v.handle {
                    h.stop(Tween { start_time, duration: Duration::from_secs_f64(fade_len.max(0.01)), easing });
                }
                v.end = v.end.min(fade_start + fade_len);
                v.stop_sent = true;
            }
        }
        // Remember where the old leaf was left.
        if let (Some(leaf), Some(cur)) = (self.leaf.take(), self.cur.clone()) {
            self.memory.insert(leaf.id, (leaf, cur.seg, (at - cur.t0).clamp(0.0, cur.dur)));
        }
        let old_cur = self.cur.take();
        self.next = None;
        let dest = *p.path.last().unwrap_or(&0);
        self.log.push(format!(
            "t={now:.2} transition -> {} at {:.2} ({}; fade-out {:.1} s{})",
            self.graph.label(dest),
            at,
            p.sync,
            fade_len,
            if keep_tail { ", post-exit tail" } else { "" }
        ));
        self.path = p.path;
        if dest == 0 {
            return;
        }
        // 2. The destination.
        let (fade_in, entry_kind) = match &rule {
            Some(r) => ((r.dst_fade.time_ms > 0).then(|| (f64::from(r.dst_fade.time_ms) / 1000.0, easing_of(r.dst_fade.curve))), r.entry.as_str()),
            None => (Some((FALLBACK_FADE_S, Easing::Linear)), "entry_marker"),
        };
        let mut t = at;
        if let Some(tr) = rule.as_ref().and_then(|r| r.transition.clone())
            && let Some(ts) = self.graph.nodes.get(&tr.segment).filter(|n| n.kind == "segment")
        {
            let (entry, exit) = (ts.entry_ms / 1000.0, ts.exit_ms / 1000.0);
            let fi = (tr.fade_in.time_ms > 0).then(|| (f64::from(tr.fade_in.time_ms) / 1000.0, easing_of(tr.fade_in.curve)));
            if self.schedule_segment(tr.segment, at - entry, 0.0, fi, now).is_some() {
                self.log.push(format!("t={now:.2} transition segment {}", self.graph.label(tr.segment)));
                t = at - entry + exit;
            }
        }
        let resumed = if entry_kind == "last_exit_position" { self.memory.remove(&dest) } else { None };
        let (leaf, first, pos) = match resumed {
            Some((leaf, seg, pos)) => (leaf, Some(seg), pos),
            None => {
                let mut leaf = Leaf::new(&self.graph, dest);
                let mut rng = self.rng.clone();
                let mut s = leaf.next(&self.graph, &mut rng);
                // Deliberate deviation: entering a container fresh never opens on one of
                // HL's silent rest segments (they still play between cues afterwards).
                for _ in 0..4 {
                    match s {
                        Some(seg) if self.graph.is_rest(seg) => s = leaf.next(&self.graph, &mut rng),
                        _ => break,
                    }
                }
                self.rng = rng;
                let pos = match (entry_kind, &old_cur, s) {
                    ("same_time", Some(oc), Some(s)) => {
                        let d = self.graph.nodes.get(&s).map_or(0.0, |n| n.duration_ms / 1000.0);
                        (at - oc.t0).clamp(0.0, d)
                    }
                    (_, _, Some(s)) => self.graph.nodes.get(&s).map_or(0.0, |n| n.entry_ms / 1000.0),
                    _ => 0.0,
                };
                (leaf, s, pos)
            }
        };
        let Some(first) = first else {
            self.log.push(format!("t={now:.2} {} has nothing playable", self.graph.label(dest)));
            self.leaf = Some(leaf);
            return;
        };
        // Segment position `pos` lands on `t`; audio before it is only played if still in the future.
        let t0 = t - pos;
        let entry_pos = self.graph.nodes.get(&first).map_or(0.0, |n| n.entry_ms / 1000.0);
        let pre_entry = rule.as_ref().is_none_or(|r| r.play_pre_entry);
        let from = if t > at + 1e-3 && pre_entry { 0.0 } else { pos.min(entry_pos) };
        if let Some(sp) = self.schedule_segment(first, t0, from, fade_in, now) {
            self.log.push(format!("t={now:.2} segment {} from {:.1} s (entry {})", self.graph.label(first), pos, entry_kind));
            if t > at + 1e-3 {
                self.next = Some(sp);
            } else {
                self.cur = Some(sp);
            }
        }
        self.leaf = Some(leaf);
    }

    /// Starts every clip of `seg` with segment position 0 at clock `t0`, skipping
    /// audio before segment position `from` and before now + lead.
    fn schedule_segment(&mut self, seg: u32, t0: f64, from: f64, fade_in: Option<(f64, Easing)>, now: f64) -> Option<SegPlay> {
        let node: Node = self.graph.nodes.get(&seg)?.clone();
        let sp = SegPlay {
            seg,
            t0,
            entry: node.entry_ms / 1000.0,
            exit: node.exit_ms / 1000.0,
            dur: node.duration_ms / 1000.0,
        };
        let earliest = (now + LEAD_S - t0).max(from);
        let mut started = 0;
        for &tid in &node.children {
            let Some(track) = self.graph.nodes.get(&tid).filter(|n| n.kind == "track").cloned() else { continue };
            let vol = self.graph.volume_chain_db(tid);
            let clips: Vec<_> = {
                let mut rng = self.rng.clone();
                let c = pick_clips(&track, &self.states, &mut rng, &mut self.seq).into_iter().cloned().collect();
                self.rng = rng;
                c
            };
            for c in clips {
                let a = (c.play_at_ms + c.begin_trim_ms) / 1000.0;
                let b = (c.play_at_ms + c.src_duration_ms + c.end_trim_ms) / 1000.0;
                let play_from = a.max(earliest);
                if play_from >= b - 0.01 {
                    continue;
                }
                let file_pos = c.begin_trim_ms / 1000.0 + (play_from - a);
                let start_abs = t0 + play_from;
                let end_abs = t0 + b;
                let handle = match (self.backend.is_some(), self.graph.media_path(c.media)) {
                    (true, Some(path)) => self.start_voice(&path, start_abs, end_abs, file_pos, vol, fade_in),
                    (true, None) => {
                        self.log.push(format!("media {} missing from the export", c.media));
                        None
                    }
                    _ => None,
                };
                let stop_sent = !late_stop_enabled();
                self.voices.push(Voice { handle, start: start_abs, end: end_abs, stop_sent });
                started += 1;
            }
        }
        if started == 0 && self.graph.is_rest(seg) {
            self.log.push(format!("t={now:.2} rest: {} is one of HL's silent segments ({:.1} s)", self.graph.label(seg), sp.exit - sp.entry));
        } else if started == 0 {
            self.log.push(format!("t={now:.2} segment {} has nothing left to play from {:.1} s", self.graph.label(seg), earliest));
        }
        Some(sp)
    }

    fn start_voice(&mut self, path: &PathBuf, start: f64, end: f64, file_pos: f64, vol_db: f32, fade_in: Option<(f64, Easing)>) -> Option<Handle> {
        let start_time = self.clock_time(start);
        let stop_time = self.clock_time(end - 0.02);
        let data = match StreamingSoundData::from_file(path) {
            Ok(d) => d,
            Err(e) => {
                self.log.push(format!("cannot open {}: {e}", path.display()));
                return None;
            }
        };
        let mut data = data.start_time(start_time).start_position(file_pos).volume(Decibels(vol_db));
        if let Some((len, easing)) = fade_in {
            data = data.fade_in_tween(Tween { start_time: StartTime::Immediate, duration: Duration::from_secs_f64(len.max(0.01)), easing });
        }
        let b = self.backend.as_mut()?;
        match b.manager.play(data) {
            Ok(mut h) => {
                if !late_stop_enabled() {
                    h.stop(Tween { start_time: stop_time, duration: Duration::from_millis(20), easing: Easing::Linear });
                }
                Some(h)
            }
            Err(e) => {
                self.log.push(format!("cannot play {}: {e}", path.display()));
                None
            }
        }
    }
}

/// Fade-out window (length, start) for a source fade relative to the sync point:
/// it ends `offset` after the sync point and lasts `time` (never starting before it).
fn fade_out_window(f: &Fade, at: f64) -> (f64, f64) {
    if f.time_ms <= 0 {
        return (0.01, at);
    }
    let len = f64::from(f.time_ms) / 1000.0;
    let end = at + f64::from(f.offset_ms.max(0)) / 1000.0;
    let start = (end - len).max(at);
    ((end - start).max(0.05), start)
}

/// Wwise fade curve → kira easing (0 Log3, 1 Sine, 2 Log1, 3 InvSCurve, 4 Linear,
/// 5 SCurve, 6 Exp1, 7 SineRecip, 8 Exp3).
fn easing_of(curve: u32) -> Easing {
    match curve {
        0 => Easing::OutPowi(3),
        1 | 2 => Easing::OutPowi(2),
        3 | 5 => Easing::InOutPowi(2),
        6 | 7 => Easing::InPowi(2),
        8 => Easing::InPowi(3),
        _ => Easing::Linear,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kira::{
        backend::{Backend, Renderer},
        clock::ClockSpeed,
        sound::static_sound::StaticSoundData,
    };
    use std::sync::{Arc, Mutex};

    /// A test output that hands its renderer to the test (no device).
    struct Grab;
    type Slot = Arc<Mutex<Option<Renderer>>>;
    static SLOT: Mutex<Option<Slot>> = Mutex::new(None);
    /// One test at a time: they share `SLOT`.
    static SERIAL: Mutex<()> = Mutex::new(());
    impl Backend for Grab {
        type Settings = ();
        type Error = ();
        fn setup(_: (), _: usize) -> Result<(Self, u32), ()> {
            Ok((Grab, 48_000))
        }
        fn start(&mut self, r: Renderer) -> Result<(), ()> {
            *SLOT.lock().unwrap().get_or_insert_with(Default::default).lock().unwrap() = Some(r);
            Ok(())
        }
    }

    /// RMS of a clock-started, faded-in tone over 0.6 s, with its clip-end stop sent at once
    /// (rc85) or not.
    fn faded_in_rms(stop_at_start: bool) -> f32 {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _g = SLOT.lock().unwrap().take();
        let mut m = AudioManager::<Grab>::new(AudioManagerSettings::default()).unwrap();
        let mut clock = m.add_clock(ClockSpeed::TicksPerSecond(1000.0)).unwrap();
        clock.start();
        let frames: Arc<[kira::Frame]> = (0..48_000 * 2).map(|i| kira::Frame::from_mono((i as f32 * 0.05).sin() * 0.5)).collect();
        let data = StaticSoundData { sample_rate: 48_000, frames, settings: Default::default(), slice: None }
            .start_time(ClockTime::from_ticks_f64(clock.id(), 50.0))
            .fade_in_tween(Tween { duration: Duration::from_millis(100), ..Default::default() });
        let mut h = m.play(data).unwrap();
        if stop_at_start {
            h.stop(Tween { start_time: StartTime::ClockTime(ClockTime::from_ticks_f64(clock.id(), 1500.0)), duration: Duration::from_millis(20), easing: Easing::Linear });
        }
        let slot = SLOT.lock().unwrap().clone().unwrap();
        let mut r = slot.lock().unwrap();
        let r = r.as_mut().unwrap();
        let (mut sum, mut n) = (0f64, 0usize);
        let mut buf = vec![0f32; 1024];
        for _ in 0..56 {
            r.on_start_processing();
            r.process(&mut buf, 2);
            sum += buf.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
            n += buf.len();
        }
        (10.0 * (sum / n as f64).max(1e-20).log10()) as f32
    }

    /// Content packs (docs/design/content-packs.md §2.1): the canonical music stream (written by
    /// `packs`, the server's validated Vorbis packets re-paged) is accepted by kira's streaming
    /// decoder (symphonia, as HL's music) and renders audio; and the canonical PCM of a sound
    /// renders through `StaticSoundData`.
    #[test]
    fn canonical_pack_audio_plays_through_kira() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _g = SLOT.lock().unwrap().take();
        let limits = packs::Limits::DEFAULT;
        let ogg = packs::testkit::ogg(2.0, 9);
        let c = packs::disarm(packs::Kind::Music, &ogg, &limits, &packs::Deadline::none()).unwrap();
        let packs::Loaded::Music(music) = packs::load_canonical(packs::Kind::Music, &c.bytes, &limits).unwrap() else { panic!("music") };
        let s = packs::disarm(packs::Kind::Sound, &ogg, &limits, &packs::Deadline::none()).unwrap();
        let packs::Loaded::Sound(pcm) = packs::load_canonical(packs::Kind::Sound, &s.bytes, &limits).unwrap() else { panic!("sound") };
        assert!(pcm.samples.iter().any(|v| *v != 0), "the sample decodes to sound");
        let mut m = AudioManager::<Grab>::new(AudioManagerSettings::default()).unwrap();
        let data = StreamingSoundData::from_cursor(std::io::Cursor::new(music.ogg.clone())).expect("kira opens the canonical stream");
        let _h = m.play(data).unwrap();
        let sound = crate::packs::world::static_sound(&pcm);
        assert_eq!(sound.frames.len(), pcm.frames as usize);
        let slot = SLOT.lock().unwrap().clone().unwrap();
        let mut r = slot.lock().unwrap();
        let r = r.as_mut().unwrap();
        let mut buf = vec![0f32; 1024];
        let mut peak = 0f32;
        // The streaming decoder fills its buffer on its own thread.
        for _ in 0..400 {
            r.on_start_processing();
            r.process(&mut buf, 2);
            peak = buf.iter().fold(peak, |p, s| p.max(s.abs()));
            if peak > 1e-4 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(peak > 1e-4, "the canonical music stream rendered silence");
    }

    /// rc86: kira applies `stop` to the playback state at once, so a clip-end stop sent with a
    /// faded-in clip silences it from the start (the castle suites' "no music"); sent late, the
    /// clip plays.
    #[test]
    fn stop_sent_with_a_fade_in_silences_the_clip() {
        let silent = faded_in_rms(true);
        let heard = faded_in_rms(false);
        assert!(silent < -100.0, "rc85 path: {silent} dB");
        assert!(heard > -15.0, "late stop: {heard} dB");
        assert!(end_stop_due(10.0, 20.0, 19.8) && !end_stop_due(10.0, 20.0, 19.0) && !end_stop_due(10.0, 10.2, 9.95));
    }
}
