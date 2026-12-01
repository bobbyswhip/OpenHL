//! `music_graph.json` (built from the install by `hlassets::music`, docs/design/M5b-music.md) and
//! the parts of Wwise's interactive-music logic we re-implement over it:
//! switch decision trees (best match), playlists (sequence/random, step/
//! continuous, loop counts, weights, avoid-repeat) and track sub-track choice.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
};

use anyhow::Context;
use serde::Deserialize;

/// Wwise short id of a name: 32-bit FNV-1 over the lower-cased bytes.
pub fn wwise_id(name: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h = h.wrapping_mul(16777619) ^ u32::from(b.to_ascii_lowercase());
    }
    h
}

/// The default state of every Wwise state group.
pub const NONE_STATE: u32 = 748895195;

#[derive(Deserialize, Debug, Clone)]
pub struct Fade {
    pub time_ms: i32,
    #[serde(default)]
    pub curve: u32,
    #[serde(default)]
    pub offset_ms: i32,
}

#[derive(Deserialize, Debug, Clone)]
pub struct TransitionSeg {
    pub segment: u32,
    pub fade_in: Fade,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Rule {
    pub src: Vec<i64>,
    pub dst: Vec<i64>,
    pub src_fade: Fade,
    pub sync: String,
    #[serde(default)]
    pub play_post_exit: bool,
    pub dst_fade: Fade,
    pub entry: String,
    #[serde(default)]
    pub play_pre_entry: bool,
    #[serde(default)]
    pub transition: Option<TransitionSeg>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Meter {
    #[serde(default)]
    pub tempo: f64,
    #[serde(default)]
    pub beats_per_bar: u32,
    #[serde(default)]
    pub beat_value: u32,
    #[serde(default)]
    pub grid_period_ms: f64,
    #[serde(default)]
    pub grid_offset_ms: f64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct SwitchPath {
    pub keys: Vec<u32>,
    pub node: u32,
    #[serde(default)]
    pub weight: u32,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PlaylistItem {
    #[serde(default)]
    pub segment: Option<u32>,
    #[serde(rename = "type")]
    pub kind: String,
    /// Play count; 0 = infinite.
    #[serde(default, rename = "loop")]
    pub loops: i32,
    #[serde(default)]
    pub weight: f64,
    #[serde(default)]
    pub avoid_repeat: u32,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub children: Vec<PlaylistItem>,
}

/// A Wwise music stinger on a node: trigger `trigger` plays `segment` over the music (0 = the
/// trigger is explicitly silenced here).
#[derive(Deserialize, Debug, Clone)]
pub struct StingerDef {
    pub trigger: u32,
    #[serde(default)]
    pub segment: u32,
    #[serde(default)]
    pub sync: String,
    #[serde(default)]
    pub dont_repeat_ms: i32,
}

/// One action of a music-bank event (`set_state`, `trigger`, `play`, ...).
#[derive(Deserialize, Debug, Clone)]
pub struct EventAction {
    pub kind: String,
    #[serde(default)]
    pub group: u32,
    #[serde(default)]
    pub value: u32,
    #[serde(default)]
    pub target: u32,
}

#[derive(Deserialize, Debug, Clone)]
pub struct MusicEvent {
    pub id: u32,
    #[serde(default)]
    pub actions: Vec<EventAction>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Marker {
    pub id: u32,
    pub pos_ms: f64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Clip {
    pub subtrack: u32,
    pub media: u32,
    pub play_at_ms: f64,
    pub begin_trim_ms: f64,
    pub end_trim_ms: f64,
    pub src_duration_ms: f64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct TrackSwitch {
    pub group: u32,
    #[serde(default)]
    pub default: u32,
    #[serde(default)]
    pub assoc: Vec<u32>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Node {
    pub id: u32,
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub parent: u32,
    #[serde(default)]
    pub children: Vec<u32>,
    #[serde(default)]
    pub volume_db: Option<f32>,
    #[serde(default)]
    pub meter: Option<Meter>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub stingers: Vec<StingerDef>,
    // switch
    #[serde(default)]
    pub groups: Vec<u32>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub paths: Vec<SwitchPath>,
    // playlist
    #[serde(default)]
    pub playlist: Option<PlaylistItem>,
    // segment
    #[serde(default)]
    pub duration_ms: f64,
    #[serde(default)]
    pub entry_ms: f64,
    #[serde(default)]
    pub exit_ms: f64,
    #[serde(default)]
    pub markers: Vec<Marker>,
    // track
    #[serde(default)]
    pub track_type: Option<String>,
    #[serde(default)]
    pub subtracks: u32,
    #[serde(default)]
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub switch: Option<TrackSwitch>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Media {
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub rate: u32,
    #[serde(default)]
    pub samples: u64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct StateGroup {
    pub id: u32,
    pub kind: String,
}

#[derive(Deserialize)]
struct GraphJson {
    format: u32,
    #[serde(default)]
    names: HashMap<String, String>,
    #[serde(default)]
    state_groups: Vec<StateGroup>,
    nodes: Vec<Node>,
    #[serde(default)]
    media: HashMap<String, Media>,
    #[serde(default)]
    events: Vec<MusicEvent>,
}

pub struct MusicGraph {
    /// Folder holding music_graph.json (media paths are relative to it).
    pub dir: PathBuf,
    pub nodes: HashMap<u32, Node>,
    pub media: HashMap<u32, Media>,
    pub names: HashMap<u32, String>,
    pub groups: HashMap<u32, StateGroup>,
    /// The music bank's own events (HL's `Music_Stinger_*`, ...), by event id.
    pub events: HashMap<u32, MusicEvent>,
}

/// Current Wwise state/switch values, group id → value id.
pub type States = HashMap<u32, u32>;

impl MusicGraph {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("music_graph.json");
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let g: GraphJson = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        anyhow::ensure!(g.format == 1, "music_graph.json format {} (expected 1)", g.format);
        let parse = |k: &String| k.parse::<u32>().ok();
        Ok(Self {
            dir: dir.to_path_buf(),
            nodes: g.nodes.into_iter().map(|n| (n.id, n)).collect(),
            media: g.media.iter().filter_map(|(k, v)| Some((parse(k)?, v.clone()))).collect(),
            names: g.names.iter().filter_map(|(k, v)| Some((parse(k)?, v.clone()))).collect(),
            groups: g.state_groups.into_iter().map(|s| (s.id, s)).collect(),
            events: g.events.into_iter().map(|e| (e.id, e)).collect(),
        })
    }

    /// `<cache>\<build>\music` (where `hlassets::music` writes; may not be built yet).
    pub fn default_dir() -> anyhow::Result<PathBuf> {
        let install = hlassets::locate::find_install().context("finding the game install (for the cache build id)")?;
        hlassets::music::default_dir(&install)
    }

    /// [`Self::default_dir`], building it from the install first if it has no finished graph
    /// (`hlassets::music::ensure`; console progress for the CLI tools).
    pub fn ensure_default_dir() -> anyhow::Result<PathBuf> {
        let install = hlassets::locate::find_install().context("finding the game install (for the cache build id)")?;
        let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(60));
        let progress = |what: &str, done: usize, total: usize| {
            let mut l = last.lock().unwrap();
            if l.elapsed().as_secs_f32() >= 3.0 || (total > 0 && done == total) {
                *l = std::time::Instant::now();
                eprintln!("music: {what} {done}/{total}");
            }
        };
        hlassets::music::ensure(&install, 0, &progress, &|l| eprintln!("{l}"))
    }

    /// "Name (id)" or "id".
    pub fn label(&self, id: u32) -> String {
        match self.names.get(&id).or_else(|| self.nodes.get(&id).and_then(|n| n.name.as_ref())) {
            Some(n) => format!("{n} ({id})"),
            None => id.to_string(),
        }
    }

    pub fn name(&self, id: u32) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }

    /// A name, `#<id>` or a bare number → id. Names hash straight to their Wwise id,
    /// so a correct name works even where the export could not recover it.
    pub fn resolve_id(s: &str) -> u32 {
        let s = s.trim();
        if let Some(n) = s.strip_prefix('#') {
            return n.parse().unwrap_or(0);
        }
        if let Ok(n) = s.parse::<u32>()
            && s.len() >= 5
        {
            return n;
        }
        wwise_id(s)
    }

    /// Default value of a group we have no state for.
    fn default_value(&self, group: u32) -> u32 {
        match self.groups.get(&group).map(|g| g.kind.as_str()) {
            Some("switch") => 0,
            _ => NONE_STATE,
        }
    }

    /// Picks a switch's child for `states` (Wwise "best match": an exact key at an
    /// earlier level beats a wildcard there; `0` keys are wildcards). `Some(0)` =
    /// the tree explicitly plays nothing; `None` = no path matches.
    pub fn choose(&self, sw: &Node, states: &States, rng: &mut Rng) -> Option<u32> {
        let depth = sw.groups.len();
        let vals: Vec<u32> = sw.groups.iter().map(|g| states.get(g).copied().unwrap_or_else(|| self.default_value(*g))).collect();
        let mut best: Option<(u64, Vec<&SwitchPath>)> = None;
        for p in &sw.paths {
            if p.keys.len() != depth {
                continue;
            }
            let mut score = 0u64;
            let mut ok = true;
            for (i, (&k, &v)) in p.keys.iter().zip(&vals).enumerate() {
                if k == 0 {
                    continue;
                }
                if k != v {
                    ok = false;
                    break;
                }
                score |= 1 << (63 - i.min(63));
            }
            if !ok {
                continue;
            }
            match &mut best {
                Some((s, list)) if *s == score => list.push(p),
                Some((s, _)) if *s > score => {}
                _ => best = Some((score, vec![p])),
            }
        }
        let (_, list) = best?;
        if sw.mode.as_deref() == Some("weighted") && list.len() > 1 {
            let total: u32 = list.iter().map(|p| p.weight.max(1)).sum();
            let mut r = rng.below(total);
            for p in &list {
                let w = p.weight.max(1);
                if r < w {
                    return Some(p.node);
                }
                r -= w;
            }
        }
        Some(list[0].node)
    }

    /// Descends switches from `node` to the playable container (playlist or
    /// segment). Returns the path including `node`; the last element is 0 when
    /// the music should be silent.
    pub fn resolve(&self, node: u32, states: &States, rng: &mut Rng) -> Vec<u32> {
        let mut path = vec![node];
        let mut cur = node;
        for _ in 0..32 {
            let Some(n) = self.nodes.get(&cur) else {
                path.push(0);
                break;
            };
            if n.kind != "switch" {
                break;
            }
            match self.choose(n, states, rng) {
                Some(c) if c != 0 && self.nodes.contains_key(&c) => {
                    path.push(c);
                    cur = c;
                }
                _ => {
                    path.push(0);
                    break;
                }
            }
        }
        path
    }

    /// Summed container volumes from `id` up through its parents (dB).
    pub fn volume_chain_db(&self, id: u32) -> f32 {
        let mut db = 0.0;
        let mut cur = id;
        for _ in 0..64 {
            let Some(n) = self.nodes.get(&cur) else { break };
            db += n.volume_db.unwrap_or(0.0);
            if n.parent == 0 {
                break;
            }
            cur = n.parent;
        }
        db
    }

    /// The transition rule a switch/playlist uses from child `src` to `dst`
    /// (exact ids beat "any", source first).
    pub fn rule(&self, owner: u32, src: u32, dst: u32) -> Option<&Rule> {
        let n = self.nodes.get(&owner)?;
        let mut best: Option<(u8, &Rule)> = None;
        for r in &n.rules {
            let sm = r.src.iter().any(|&s| s == i64::from(src));
            let dm = r.dst.iter().any(|&d| d == i64::from(dst));
            let s_any = r.src.contains(&-1);
            let d_any = r.dst.contains(&-1);
            if !(sm || s_any) || !(dm || d_any) {
                continue;
            }
            let score = (sm as u8) * 2 + dm as u8;
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, r));
            }
        }
        best.map(|(_, r)| r)
    }

    /// What HL's music event `event` plays over the music now (a stinger), as Wwise would:
    /// - `trigger` actions: the stinger for that trigger on the playing container or its nearest
    ///   ancestor (`path`, root .. leaf); a segment 0 there silences it;
    /// - HL's state-driven stingers (`Music_Stinger_Override` = `Stinger` + the stinger
    ///   selector, set and reset in one event): the container the tree picks with the event's
    ///   first value for each group applied on top of `states`;
    /// - `play` of a music node.
    ///
    /// Returns (segment, dont-repeat key, dont-repeat ms).
    pub fn stinger_for(&self, root: u32, event: u32, states: &States, path: &[u32], rng: &mut Rng) -> Option<(u32, u32, i32)> {
        let ev = self.events.get(&event)?;
        for a in &ev.actions {
            if a.kind == "trigger" {
                for n in path.iter().rev() {
                    let Some(node) = self.nodes.get(n) else { continue };
                    if let Some(st) = node.stingers.iter().find(|s| s.trigger == a.target) {
                        return (st.segment != 0).then(|| self.first_segment(st.segment)).flatten().map(|s| (s, a.target, st.dont_repeat_ms));
                    }
                }
                // Not on the playing branch: the root's own stingers apply everywhere.
                if let Some(st) = self.nodes.get(&root).and_then(|n| n.stingers.iter().find(|s| s.trigger == a.target)) {
                    return (st.segment != 0).then(|| self.first_segment(st.segment)).flatten().map(|s| (s, a.target, st.dont_repeat_ms));
                }
            }
        }
        let mut with = states.clone();
        let mut set = false;
        let mut seen = std::collections::HashSet::new();
        for a in &ev.actions {
            if a.kind == "set_state" && seen.insert(a.group) && a.value != NONE_STATE {
                with.insert(a.group, a.value);
                set = true;
            }
        }
        if set {
            let want = self.resolve(root, &with, rng);
            let leaf = want.last().copied().unwrap_or(0);
            if leaf != 0 && Some(&leaf) != path.last() {
                return self.first_segment(leaf).map(|s| (s, event, 10_000));
            }
        }
        ev.actions.iter().find(|a| a.kind == "play").and_then(|a| self.first_segment(a.target)).map(|s| (s, event, 10_000))
    }

    /// The first segment a container plays (itself when it is one).
    pub fn first_segment(&self, id: u32) -> Option<u32> {
        let n = self.nodes.get(&id)?;
        if n.kind == "segment" {
            return Some(id);
        }
        let mut v = vec![];
        self.segments_under(id, &mut v, 0);
        v.into_iter().find(|s| !self.is_rest(*s))
    }

    /// A segment with no clips at all: HL uses these as timed rests between cues.
    pub fn is_rest(&self, seg: u32) -> bool {
        self.nodes.get(&seg).is_some_and(|n| {
            n.kind == "segment" && n.children.iter().all(|t| self.nodes.get(t).is_none_or(|t| t.clips.is_empty()))
        })
    }

    pub fn media_path(&self, media: u32) -> Option<PathBuf> {
        self.media.get(&media)?.file.as_ref().map(|f| self.dir.join(f))
    }

    /// Every segment reachable from `id` (for the browser).
    pub fn segments_under(&self, id: u32, out: &mut Vec<u32>, depth: u32) {
        if depth > 40 || out.len() > 4000 {
            return;
        }
        let Some(n) = self.nodes.get(&id) else { return };
        match n.kind.as_str() {
            "segment" => out.push(id),
            "switch" => {
                for p in &n.paths {
                    if p.node != 0 && !out.contains(&p.node) {
                        self.segments_under(p.node, out, depth + 1);
                    }
                }
            }
            "playlist" => {
                fn walk(g: &MusicGraph, it: &PlaylistItem, out: &mut Vec<u32>, depth: u32) {
                    if let Some(s) = it.segment
                        && !out.contains(&s)
                    {
                        g.segments_under(s, out, depth + 1);
                    }
                    for c in &it.children {
                        walk(g, c, out, depth);
                    }
                }
                if let Some(p) = &n.playlist {
                    walk(self, p, out, depth);
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Playlists
// ---------------------------------------------------------------------------

/// Small deterministic PRNG (xorshift64*), so runs are reproducible from a seed.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u32
    }
    pub fn below(&mut self, n: u32) -> u32 {
        if n == 0 { 0 } else { self.next_u32() % n }
    }
}

/// Walks a playlist tree the way Wwise plays it, one segment at a time.
#[derive(Clone, Debug)]
pub struct Cursor {
    item: PlaylistItem,
    kids: Vec<Cursor>,
    /// Passes completed (containers) / plays done (segment leaves).
    done: i32,
    order: Vec<usize>,
    pos: usize,
    recent: VecDeque<usize>,
    started: bool,
}

impl Cursor {
    pub fn new(item: &PlaylistItem) -> Self {
        Self {
            item: item.clone(),
            kids: item.children.iter().map(Cursor::new).collect(),
            done: 0,
            order: vec![],
            pos: 0,
            recent: VecDeque::new(),
            started: false,
        }
    }

    fn reset(&mut self) {
        self.done = 0;
        self.order.clear();
        self.pos = 0;
        self.started = false;
        for k in &mut self.kids {
            k.reset();
        }
    }

    fn is_random(&self) -> bool {
        self.item.kind.starts_with("random")
    }

    fn is_step(&self) -> bool {
        self.item.kind.ends_with("_step")
    }

    /// Builds the child order for one pass.
    fn new_pass(&mut self, rng: &mut Rng) {
        let n = self.kids.len();
        self.pos = 0;
        self.order.clear();
        if n == 0 {
            return;
        }
        let count = if self.is_step() { 1 } else { n };
        if !self.is_random() {
            if self.is_step() {
                // Step sequence: the next child in order each time the container plays.
                self.order.push(self.done as usize % n);
            } else {
                self.order.extend(0..n);
            }
            return;
        }
        for _ in 0..count {
            let avoid = (self.item.avoid_repeat as usize).min(n.saturating_sub(1));
            let pick = if self.item.shuffle {
                // Shuffle: no child twice in a pass.
                let pool: Vec<usize> = (0..n).filter(|i| !self.order.contains(i) && !self.recent.iter().rev().take(avoid).any(|r| r == i)).collect();
                let pool = if pool.is_empty() { (0..n).filter(|i| !self.order.contains(i)).collect() } else { pool };
                let pool = if pool.is_empty() { (0..n).collect::<Vec<_>>() } else { pool };
                pool[rng.below(pool.len() as u32) as usize]
            } else {
                // Standard: weighted, avoiding the last `avoid_repeat` picks.
                let cands: Vec<usize> = (0..n).filter(|i| !self.recent.iter().rev().take(avoid).any(|r| r == i)).collect();
                let cands = if cands.is_empty() { (0..n).collect() } else { cands };
                let weights: Vec<u32> = cands.iter().map(|&i| (self.kids[i].item.weight * 1000.0).max(1.0) as u32).collect();
                let total: u32 = weights.iter().sum();
                let mut r = rng.below(total);
                let mut chosen = cands[0];
                for (&i, &w) in cands.iter().zip(&weights) {
                    if r < w {
                        chosen = i;
                        break;
                    }
                    r -= w;
                }
                chosen
            };
            self.order.push(pick);
            self.recent.push_back(pick);
            while self.recent.len() > n {
                self.recent.pop_front();
            }
        }
    }

    /// The next segment to play, or None when this item has finished.
    pub fn next(&mut self, rng: &mut Rng, graph: &MusicGraph) -> Option<u32> {
        self.next_inner(rng, graph, 0)
    }

    fn next_inner(&mut self, rng: &mut Rng, graph: &MusicGraph, depth: u32) -> Option<u32> {
        if depth > 32 {
            return None;
        }
        let loops = self.item.loops;
        if self.item.kind == "segment" {
            let seg = self.item.segment?;
            if loops != 0 && self.done >= loops {
                return None;
            }
            self.done += 1;
            // A leaf pointing at a segment missing from this bank is skipped.
            return graph.nodes.get(&seg).filter(|n| n.kind == "segment").map(|_| seg);
        }
        if self.kids.is_empty() {
            return None;
        }
        // Bounded: at most a few passes looking for a playable segment.
        for _ in 0..(self.kids.len() * 4 + 8) {
            if !self.started || self.pos >= self.order.len() {
                if self.started {
                    self.done += 1;
                    if loops != 0 && self.done >= loops {
                        return None;
                    }
                    for k in &mut self.kids {
                        k.reset();
                    }
                }
                self.started = true;
                self.new_pass(rng);
                if self.order.is_empty() {
                    return None;
                }
            }
            let k = self.order[self.pos];
            if let Some(s) = self.kids[k].next_inner(rng, graph, depth + 1) {
                return Some(s);
            }
            self.pos += 1;
        }
        None
    }
}

/// For a segment node: which clips play this time (normal tracks: all;
/// random/sequence: one sub-track; switch tracks: the state's sub-track).
pub fn pick_clips<'a>(track: &'a Node, states: &States, rng: &mut Rng, seq: &mut HashMap<u32, u32>) -> Vec<&'a Clip> {
    let n = track.subtracks.max(1);
    let chosen = match track.track_type.as_deref() {
        Some("random") => Some(rng.below(n)),
        Some("sequence") => {
            let c = seq.entry(track.id).or_insert(0);
            let v = *c % n;
            *c += 1;
            Some(v)
        }
        Some("switch") => track.switch.as_ref().map(|s| {
            let v = states.get(&s.group).copied().unwrap_or(s.default);
            s.assoc.iter().position(|&a| a == v).or_else(|| s.assoc.iter().position(|&a| a == s.default)).unwrap_or(0) as u32
        }),
        _ => None,
    };
    track.clips.iter().filter(|c| chosen.is_none_or(|s| c.subtrack == s)).collect()
}
