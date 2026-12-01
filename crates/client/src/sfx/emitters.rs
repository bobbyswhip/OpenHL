//! Placed ambience emitters (docs/design/polish-ledger.md "Atmosphere"): the thousands of
//! `AkComponent`s HL's level designers put in the world, each posting a Wwise ambience event
//! (tree wind, grass rustle, bush rain, water drips, library creaks, kitchen pots, pigeons, crowd
//! murmur, ...) with an inner / outer attenuation radius. `hlassets::export::ambient_audio` sweeps
//! them from the install into `<rt>/ambient_audio.json` (a background thread does it the first
//! time); this plays the ones around the listener:
//!
//! - `..._Loop` events loop on a spatial track (at most [`MAX_LOOPS`] nearest);
//! - every other event (HL's `..._Play` random containers) is triggered every few seconds while the
//!   listener is inside its outer radius (HL's random containers pick a variation each time);
//! - gain follows HL's radii: full inside `innerRadius`, fading to silence at `outerRadius`;
//! - `Rain` events only play while it rains (scaled by the rain amount), `Night` / `Day` events only
//!   at that time of day.
//!
//! `OPENHL_AMBIENT_EMITTERS=0` turns it off (A/B).
//!
//! **Worlds (Stream W, 2026-10-21).** The sweep holds every map's emitters, the dungeons' too
//! (1,376 of 4,953: torches, magic fires, waterfalls, lava), but a separate world sits in its own
//! local frame (origin 0) that overlaps the castle's. Before, all of them were placed in the
//! Overland's frame: inside a dungeon the listener heard the *castle's* emitters at the same raw
//! spot (portrait murmurs in a cave), and the dungeon's own were ~5 km away and never heard. Now
//! each emitter is tagged with its world (`ambient_audio::WorldAudio`, from the separate worlds'
//! level lists), placed in that world's frame, and only the current world's play. The same data
//! gives each dungeon HL's own 2D bed (its `_Audio` level script's, see `sfx::ambience`).
//! `OPENHL_SFX_WORLD_EMITTERS=0`: every emitter in the Overland frame, no dungeon beds, as before.
//!
//! **Rooms and distance (rc84).** Every swept emitter carried the sweep's 30 m default radius (HL
//! leaves `outerRadius` unset and attenuates in Wwise), so a castle fire, a portrait murmur and a
//! tree's wind all reached 30 m through walls and floors. Now an emitter left at the default uses
//! its own sound's attenuation curve from the bank (HL's distance), and rooms separate: an emitter
//! inside an interior region is "indoors"; with the listener indoors, outdoor weather and foliage
//! emitters (wind, rain, trees, grass, birds) are not played and other outdoor ones are heard
//! [`THROUGH_WALL_DB`] down; with the listener outdoors, indoor ones are. `OPENHL_EMITTER_ROOMS=0`:
//! no room separation; `OPENHL_EMITTER_BANK_ATTEN=0`: the sweep's radii only.
//!
//! **One attenuation, Wwise priority (rc93).** A one-shot carried its distance gain and the
//! playback worker applied the bank curve again, so placed one-shots played quieter than HL and
//! window wind 13 m away fell under the cull; now the worker's curve is the only attenuation
//! ([`shot_gain`], `OPENHL_SFX_ATTEN_ONCE=0` = before; HL's radius only gates where an emitter
//! runs). And the 14 nearest candidates used to share one budget, so a crowded room's portrait
//! and fire loops took every slot before a creak or window wind got a turn; now every audible
//! candidate competes on HL's own priority (`Priority` / distance offset from the bank, then
//! level), loops and one-shot emitters have their own caps and the rest run virtually
//! ([`select`], `OPENHL_EMITTER_PRIORITY=0` = before).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use hlassets::export::ambient_audio::{self, Emitter};

use super::{LoopWant, Sfx, SfxEvent, SfxTarget};

const MAX_LOOPS: usize = 6;
/// New one-shots started per tick (twice a second) and alive-emitter cap.
const MAX_SHOTS_PER_TICK: usize = 3;
const MAX_ACTIVE: usize = 14;
/// Spatial grid cell (m).
const CELL_M: f32 = 50.0;
/// Base level of placed ambience under the spell / voice mix (dB, under the SFX bus since rc84:
/// the same level at the default -6 dB slider as the old -9 dB without it).
const BASE_DB: f32 = -3.0;
/// A source in another room (indoors vs outdoors) heard through the walls.
pub const THROUGH_WALL_DB: f32 = -15.0;
/// Candidates are gathered this far out (m): a bank's own curve may reach past the sweep's 30 m.
const MAX_REACH_M: f32 = 80.0;

/// `OPENHL_EMITTER_ROOMS=0`: see the module doc.
pub fn rooms_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_EMITTER_ROOMS").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_EMITTER_BANK_ATTEN=0`: see the module doc.
pub fn bank_atten_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_EMITTER_BANK_ATTEN").is_ok_and(|v| v.trim() == "0"))
}

/// An outdoor weather / foliage emitter (HL's `MultiSource` trees, grassland, birds, wind, rain):
/// never heard from indoors. rc93: also HL's outdoor wildlife (`WorldFXs/Shared` songbirds,
/// rooks, buzzards, crickets) and its `_Outdoor` creaks: once one-shots were attenuated only once,
/// the courtyard finches 13-28 m from the Grand Staircase (in no indoor room, inside the sub-level
/// box) became audible at full level indoors.
pub fn is_weather_or_foliage(event: &str) -> bool {
    let l = event.to_ascii_lowercase();
    const OUTDOOR: &[&str] = &[
        "wind", "rain", "tree", "grass", "bush", "meadow", "hill", "bird", "marsh", "swamp", "seagull", "pond", "storm", "finch", "robin", "sparrow", "tit_play", "rook_", "thrush", "stonechat",
        "buzzard", "linnet", "lapwing", "cricket", "_outdoor_",
    ];
    OUTDOOR.iter().any(|k| l.contains(k))
}

/// `OPENHL_EMITTER_AKROOMS=0`: see [`Space`] (rc92; the interior-region boxes only, as rc84-rc91).
pub fn akrooms_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_EMITTER_AKROOMS").is_ok_and(|v| v.trim() == "0"))
}

/// Which space a listener or emitter is in, for the room test.
///
/// rc92: the interior *region* boxes are whole streamed sub-levels (`hwi_astronomytower_int` spans
/// the Grand Staircase, the Great Hall and the undercroft; `hwi_northtower_int` reaches the trees
/// 50 m below the castle), so the trees' wind, the undercroft's wind howls and window wind three
/// floors up all counted as "indoors, same room" and played at full level in the castle. HL keeps
/// rooms apart with its `AkSpatialAudioVolume` rooms (the reverb rooms, [`super::reverb`]): a
/// source in another room is heard through walls and portals, an outdoor one from outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    Outside,
    /// Indoors, but in no HL indoor room (or the rooms aren't loaded): which room is unknown.
    Inside,
    /// Inside HL indoor room `n` (its index in the room sweep).
    Room(u32),
}

impl Space {
    fn indoor(self) -> bool {
        self != Space::Outside
    }
}

/// The space of a point from HL's room there (`Some((index, bus))`, [`super::reverb::room_index_at`]),
/// the old region test (`region_inside`) and whether the source is outdoor weather / foliage. An
/// indoor room wins; an outdoor wind / rain / foliage source outside every indoor room is outdoors
/// whatever sub-level box it falls in (HL puts window wind just outside the glass).
pub fn space_of(room: Option<(usize, &str)>, region_inside: bool, weather: bool) -> Space {
    match room {
        Some((i, bus)) if bus.starts_with("Indoor") => Space::Room(i as u32),
        _ if weather => Space::Outside,
        _ if region_inside => Space::Inside,
        _ => Space::Outside,
    }
}

/// The level offset (dB) of an emitter for the listener's room, `None` = not played.
pub fn room_db(listener: Space, emitter: Space, event: &str) -> Option<f32> {
    match (listener, emitter) {
        (l, e) if l.indoor() && !e.indoor() && is_weather_or_foliage(event) => None,
        (l, e) if l.indoor() != e.indoor() => Some(THROUGH_WALL_DB),
        (Space::Room(a), Space::Room(b)) if a != b => Some(THROUGH_WALL_DB),
        _ => Some(0.0),
    }
}

struct Em {
    pos: Vec3,
    inner: f32,
    outer: f32,
    event: u32,
    /// A WorldFX preset's time rule: 0 always, 1 day only, 2 night only.
    rule: u8,
}

/// A WorldFX preset rule name -> [`Em::rule`].
fn rule_code(rule: &str) -> u8 {
    match rule.to_ascii_lowercase().as_str() {
        "onlyday" => 1,
        "onlynight" => 2,
        _ => 0,
    }
}

/// The world slot of the Overland in [`State::worlds`] / the grid keys.
const OVERLAND: u16 = 0;

/// `OPENHL_SFX_WORLD_EMITTERS=0`: no world tags (every emitter in the Overland frame), no dungeon
/// beds (pre-2026-10-21).
pub fn world_emitters_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_WORLD_EMITTERS").is_ok_and(|v| v.trim() == "0"))
}

/// Each separate world's HL 2D beds (world key -> event paths), once the loader has them.
static WORLD_BEDS: std::sync::OnceLock<HashMap<String, Vec<String>>> = std::sync::OnceLock::new();

/// The 2D bed events HL's level script starts in separate world `key` (empty: none, or not loaded yet).
pub fn world_beds(key: &str) -> &'static [String] {
    WORLD_BEDS.get().and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_slice())).unwrap_or(&[])
}

/// Whether the loader has finished (the beds are known, possibly none).
pub fn world_beds_known() -> bool {
    WORLD_BEDS.get().is_some()
}

/// What the loader thread hands back.
type Loaded = (Vec<Emitter>, [f32; 3], Option<ambient_audio::WorldAudio>);

/// What an event path resolved to (`None`: not in the install's banks).
#[derive(Clone, Copy)]
pub struct Resolved {
    pub bank: &'static str,
    pub id: u32,
    looped: bool,
    rain: bool,
    night: bool,
    day: bool,
}

#[derive(Default)]
pub struct State {
    rx: Option<Mutex<mpsc::Receiver<anyhow::Result<Loaded>>>>,
    started: bool,
    next_tick: f32,
    ems: Vec<Em>,
    events: Vec<String>,
    resolved: HashMap<u32, Option<Resolved>>,
    /// (world slot, cell) -> emitters.
    grid: HashMap<(u16, i32, i32), Vec<u32>>,
    /// World slot -> separate world key (slot 0 = the Overland, "").
    worlds: Vec<String>,
    max_outer: f32,
    loops_on: HashSet<u32>,
    keys: HashMap<u32, &'static str>,
    next_shot: HashMap<u32, f32>,
    logged: u32,
    /// Per emitter: its [`Space`] (decided on first use, once the regions / rooms are there).
    space: HashMap<u32, Space>,
    /// Per event id: its first sound's attenuation and priority from the bank.
    curves: HashMap<u32, EventDist>,
    /// The Overland origin (UE cm) the emitters were placed against.
    origin: [f64; 3],
    /// Next `OPENHL_SFX_LOG` voice report (s).
    voice_report: f32,
    /// Background resolver ([`bank_async_enabled`]) and the events it is working on.
    prefetch: Option<Prefetch>,
    pending: HashSet<u32>,
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var("OPENHL_AMBIENT_EMITTERS").is_ok_and(|v| v == "0"))
}

fn hash(n: u64) -> u32 {
    let mut x = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (x >> 32) as u32
}

/// Loads the sweep on a thread (it may have to run it).
fn spawn_loader(state: &mut State) {
    state.started = true;
    let (tx, rx) = mpsc::channel();
    state.rx = Some(Mutex::new(rx));
    std::thread::spawn(move || {
        let run = || -> anyhow::Result<Loaded> {
            let install = hlassets::locate::find_install()?;
            let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
            let cache = rt.join("ambient_audio.json");
            let worlds_cache = rt.join("ambient_worlds.json");
            let mut provider = None;
            let emitters = match ambient_audio::load_cached(&cache) {
                Some(e) => e,
                None => {
                    let p = provider.insert(hlassets::provider::Provider::for_install(&install)?);
                    ambient_audio::load_or_scan(p, &cache)?.0
                }
            };
            let worlds = if !world_emitters_enabled() {
                None
            } else if let Some(w) = ambient_audio::load_cached_worlds(&worlds_cache, &install.build_id) {
                Some(w)
            } else {
                let p = match provider.take() {
                    Some(p) => p,
                    None => hlassets::provider::Provider::for_install(&install)?,
                };
                let build = install.build_id.clone();
                match ambient_audio::load_or_scan_worlds(&p, &build, &worlds_cache, || separate_world_levels(&p, &build, &rt)) {
                    Ok(w) => Some(w),
                    Err(e) => {
                        warn!("ambient emitters: separate worlds not tagged ({e:#}); their emitters stay in the Overland frame");
                        None
                    }
                }
            };
            let origin = std::fs::read(rt.join("world").join("world.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v.get("origin_ue_cm").and_then(|o| o.as_array()).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect::<Vec<_>>()))
                .and_then(|v| <[f32; 3]>::try_from(v).ok())
                .unwrap_or([354430.0, -443246.0, -83000.0]);
            Ok((emitters, origin, worlds))
        };
        let _ = tx.send(run());
    });
}

/// Every shipping separate world's levels (`(world key, level paths)`), from the same world indexes
/// `render::probes` reads (built on a miss, cached under `<rt>/worlds`).
fn separate_world_levels(p: &hlassets::provider::Provider, build: &str, rt: &std::path::Path) -> Vec<(String, Vec<String>)> {
    let keys = match hlassets::locate::find_install().and_then(|i| hlassets::gamedb::GameDb::open(&i)).and_then(|db| db.dungeon_world_keys()) {
        Ok(k) => k,
        Err(e) => {
            warn!("ambient emitters: no separate world list ({e:#})");
            return vec![];
        }
    };
    let mut out = vec![];
    for key in keys {
        let path = rt.join("worlds").join(hlassets::export::sanitize(&key)).join("index.json");
        match hlassets::worldindex::load_or_build_separate_world(p, build, &key, &path, false) {
            Ok((wx, _)) => {
                let levels: Vec<String> = wx.regions.iter().flat_map(|r| r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()).cloned()).collect();
                out.push((key, levels));
            }
            Err(e) => debug!("ambient emitters: {key}: no world index ({e:#})"),
        }
    }
    out
}

/// The world slot of an emitter's level (no `worlds`: everything is the Overland's).
fn world_slot(state: &mut State, worlds: Option<&ambient_audio::WorldAudio>, level: &str) -> u16 {
    let Some(key) = worlds.and_then(|w| w.world_of(level)) else { return OVERLAND };
    match state.worlds.iter().position(|k| k == key) {
        Some(i) => i as u16,
        None => {
            state.worlds.push(key.to_owned());
            (state.worlds.len() - 1) as u16
        }
    }
}

/// Bevy position of an emitter: the Overland's frame (`o`), or a separate world's own (origin 0).
fn place(ue: [f64; 3], o: [f32; 3], overland: bool) -> Vec3 {
    let o = if overland { o } else { [0.0; 3] };
    Vec3::new((ue[0] as f32 - o[0]) * 0.01, (ue[2] as f32 - o[2]) * 0.01, (ue[1] as f32 - o[1]) * 0.01)
}

fn index(state: &mut State, emitters: Vec<Emitter>, o: [f32; 3], worlds: Option<ambient_audio::WorldAudio>) {
    let mut ev_ids: HashMap<String, u32> = HashMap::new();
    if state.worlds.is_empty() {
        state.worlds.push(String::new());
    }
    let mut in_worlds = 0usize;
    state.origin = o.map(f64::from);
    for e in emitters {
        let id = *ev_ids.entry(e.event.clone()).or_insert_with(|| {
            state.events.push(e.event.clone());
            state.events.len() as u32 - 1
        });
        let slot = world_slot(state, worlds.as_ref(), &e.level);
        in_worlds += usize::from(slot != OVERLAND);
        let pos = place(e.ue, o, slot == OVERLAND);
        let (inner, outer) = (e.inner_cm * 0.01, e.outer_cm * 0.01);
        state.max_outer = state.max_outer.max(outer);
        let i = state.ems.len() as u32;
        state.ems.push(Em { pos, inner, outer, event: id, rule: rule_code(&e.rule) });
        state.grid.entry((slot, (pos.x / CELL_M).floor() as i32, (pos.z / CELL_M).floor() as i32)).or_default().push(i);
    }
    let beds = worlds.map(|w| w.beds).unwrap_or_default();
    info!(
        "ambient emitters: {} placed ambience emitters, {} distinct events; {in_worlds} in {} separate worlds, {} worlds with an HL 2D bed",
        state.ems.len(),
        state.events.len(),
        state.worlds.len().saturating_sub(1),
        beds.len()
    );
    let _ = WORLD_BEDS.set(beds);
}

/// The listener's world slot (`None`: a separate world with no emitters of its own).
fn listener_slot(state: &State, world: Option<&crate::dungeons::travel::CurrentWorld>) -> Option<u16> {
    use crate::dungeons::travel::CurrentWorld;
    match world {
        None | Some(CurrentWorld::Overland) => Some(OVERLAND),
        // Untagged (`OPENHL_SFX_WORLD_EMITTERS=0`): everything in the Overland's frame, as before.
        Some(CurrentWorld::Dungeon(_)) if !world_emitters_enabled() => Some(OVERLAND),
        Some(CurrentWorld::Dungeon(k)) => state.worlds.iter().position(|w| !w.is_empty() && w.eq_ignore_ascii_case(k)).map(|i| i as u16),
    }
}

impl super::SfxInner {
    /// The bank (of `candidates`, most specific first) that holds the Wwise event `id`.
    fn bank_with_event(&self, candidates: &[String], id: u32) -> Option<&'static str> {
        for c in candidates {
            if let Ok(b) = self.cache.bank(c)
                && b.bank.objects.contains_key(&id)
            {
                return Some(super::intern(c));
            }
        }
        None
    }
}

/// [`resolve`] for the main thread (rc93): `None` while any of the event's candidate banks is still
/// loading in the background (asked for here), else the resolution.
pub(super) fn resolve_now(sfx: &super::SfxInner, path: &str) -> Option<Option<Resolved>> {
    let (cands, _) = ambient_audio::bank_candidates(path);
    let mut settled = true;
    for c in &cands {
        settled &= sfx.bank_settled(super::intern(c));
    }
    settled.then(|| resolve(sfx, path))
}

pub(super) fn resolve(sfx: &super::SfxInner, path: &str) -> Option<Resolved> {
    let (cands, name) = ambient_audio::bank_candidates(path);
    let id = hlassets::wwise::names::fnv(&name);
    let bank = sfx.bank_with_event(&cands, id)?;
    let l = name.to_ascii_lowercase();
    if l.ends_with("_stop") || l.contains("_stop_") {
        return None;
    }
    Some(Resolved { bank, id, looped: l.contains("loop"), rain: l.contains("rain"), night: l.contains("night"), day: l.contains("_day") })
}

/// The first resolutions (all with `OPENHL_SFX_LOG=1`) are logged.
fn log_resolved(st: &mut State, ev: u32, r: Option<Resolved>, log: bool) {
    if st.logged >= 12 && !log {
        return;
    }
    st.logged += 1;
    let name = st.events[ev as usize].rsplit('/').next().unwrap_or("");
    match r {
        Some(r) => info!("ambient emitters: {name} -> {} ({}), loop {}", r.bank, r.id, r.looped),
        None => info!("ambient emitters: {name} has no bank in the install"),
    }
}

/// Distance gain (0..1): full inside `inner`, silent at `outer` (HL's attenuation shape, smoothed).
fn atten(d: f32, inner: f32, outer: f32) -> f32 {
    if d <= inner {
        return 1.0;
    }
    if d >= outer {
        return 0.0;
    }
    let t = (d - inner) / (outer - inner).max(0.01);
    let s = 1.0 - t * t * (3.0 - 2.0 * t);
    s * s
}

/// Interior region boxes for the room test where no [`crate::world::stream::WorldStream`] runs
/// (`openhl assets soundscape-render`).
#[derive(Resource, Default)]
pub struct InteriorBoxes(pub Vec<(Vec3, Vec3)>);

/// Whether a Bevy point lies in an interior region (castle rooms, shops, overland interiors).
fn in_interior(stream: &crate::world::stream::WorldStream, p: Vec3) -> bool {
    stream.regions.iter().filter(|r| matches!(r.kind.as_str(), "interior" | "town_interior" | "overland_interior")).filter_map(|r| r.bounds).any(|(lo, hi)| p.cmpge(lo).all() && p.cmple(hi).all())
}

/// What the bank says about the first sound `event` plays: its distance curve and Wwise priority.
#[derive(Clone, Default)]
pub struct EventDist {
    pub att: Option<hlassets::wwise::Attenuation>,
    pub prio: hlassets::wwise::Priority,
}

/// [`EventDist`] of `event` in `bank` (defaults when the bank or sound isn't there).
fn event_dist(sfx: &super::SfxInner, bank: &'static str, event: u32) -> EventDist {
    let Ok(loaded) = sfx.cache.bank(bank) else { return EventDist::default() };
    let mut pick = |_: usize| 0;
    let media = loaded.event_media(event, &HashMap::new(), &mut pick);
    let Some(sound) = media.first().and_then(|m| loaded.bank.sound_for_media(*m)) else { return EventDist::default() };
    EventDist { att: loaded.bank.attenuation_of(sound).cloned(), prio: loaded.bank.priority_of(sound) }
}

/// `OPENHL_SFX_BANK_ASYNC=0`: an emitter event is resolved (its bank found, loaded and parsed) on
/// the main thread the first time it is a candidate, as before rc93 (the perf trace's 37-397 ms
/// `sfx::emitters::drive` spikes in flight). On: [`Prefetch`] resolves every event within reach
/// (80 m, before any is audible: HL's curves end at 5-50 m) on a background thread, also loads a
/// looping event's media; a candidate whose event isn't resolved yet sits out that tick.
pub fn bank_async_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_BANK_ASYNC").is_ok_and(|v| v.trim() == "0"))
}

/// One resolved event from the prefetch thread: (event index, what it resolved to, its curve /
/// priority).
type Prefetched = (u32, Option<Resolved>, EventDist);

/// The background resolver ([`bank_async_enabled`]).
pub struct Prefetch {
    tx: mpsc::Sender<(u32, String)>,
    rx: Mutex<mpsc::Receiver<Prefetched>>,
}

impl Prefetch {
    /// Starts the thread on the shared SFX state (bank cache, `.wem` -> Ogg conversion).
    pub fn spawn(inner: std::sync::Arc<super::SfxInner>) -> Self {
        let (tx, jobs) = mpsc::channel::<(u32, String)>();
        let (done, rx) = mpsc::channel::<Prefetched>();
        std::thread::Builder::new()
            .name("sfx emitter prefetch".into())
            .spawn(move || {
                while let Ok((ev, path)) = jobs.recv() {
                    let r = resolve(&inner, &path);
                    let ed = r.map(|r| event_dist(&inner, r.bank, r.id)).unwrap_or_default();
                    // A loop starts on the main thread (`set_loop`): have its media converted.
                    if let Some(r) = r.filter(|r| r.looped)
                        && let Some((loaded, media, _)) = inner.resolve(r.bank, &SfxTarget::Id(r.id), &[])
                    {
                        let _ = inner.ogg_for(&loaded, &media);
                    }
                    if done.send((ev, r, ed)).is_err() {
                        break;
                    }
                }
            })
            .ok();
        Self { tx, rx: Mutex::new(rx) }
    }
    fn request(&self, ev: u32, path: &str) -> bool {
        self.tx.send((ev, path.to_owned())).is_ok()
    }
    fn drain(&self) -> Vec<Prefetched> {
        self.rx.lock().map(|r| r.try_iter().collect()).unwrap_or_default()
    }
}

/// `OPENHL_SFX_ATTEN_ONCE=0`: a placed one-shot carries its distance gain *and* the playback
/// worker applies the bank curve again (rc92 and before: quieter than HL, window wind 13 m away
/// culled).
pub fn atten_once_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_ATTEN_ONCE").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_EMITTER_PRIORITY=0`: the rc92 selection (the 14 nearest candidates, loops and
/// one-shots in one budget that skipped ones also used up) instead of [`select`].
pub fn priority_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_EMITTER_PRIORITY").is_ok_and(|v| v.trim() == "0"))
}

/// Physical one-shot emitters at once (rc93): the audible ones with the highest Wwise priority;
/// the rest run virtually (their timers advance, nothing plays). Loops have [`MAX_LOOPS`].
pub const MAX_SHOT_EMITTERS: usize = 12;
/// Each looping event at most this many times among the physical voices (variety: a dense room
/// has dozens of portrait murmurs and fires).
const PER_EVENT: u8 = 2;
/// The same for a one-shot event (each emitter fires only every 6-15 s; HL's window wind allows
/// 15 instances).
const PER_EVENT_SHOT: u8 = 4;

/// The gain a placed one-shot is queued with and whether it already holds the distance (rc93):
/// with a bank curve the worker applies it, so the emitter sends only base + room + rain
/// (`no_dist_db`); without one the emitter's radius fade (`with_dist_db`) is the attenuation and
/// the worker is told so. `once` off: the distance in the gain and the worker's curve on top.
pub fn shot_gain(once: bool, has_curve: bool, with_dist_db: f32, no_dist_db: f32) -> (f32, bool) {
    match (once, has_curve) {
        (true, true) => (no_dist_db, false),
        (true, false) => (with_dist_db, true),
        (false, _) => (with_dist_db, false),
    }
}

/// Candidates looked at per tick (nearest first) before priority decides.
const MAX_CANDIDATES: usize = 96;

/// `OPENHL_SFX_LOG=1`: the emitters name every loop they start and shot they fire (info level), and
/// report their voice budget every 5 s.
fn sfx_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_SFX_LOG").is_ok_and(|v| v == "1"))
}

/// What one candidate would play ([`drive`]).
struct Play {
    i: u32,
    d: f32,
    r: Resolved,
    /// Level of a loop (distance, room, rain, base; dB).
    loop_db: f32,
    /// Gain a one-shot is queued with (without the distance when the worker applies the curve).
    shot_db: f32,
    dist_applied: bool,
    room: f32,
    pos: Vec3,
    /// rc109: how it reaches the listener through HL's rooms.
    heard: Option<super::acoustics::Heard>,
}

/// One audible candidate for [`select`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cand {
    pub event: u32,
    pub looped: bool,
    /// Wwise priority at this distance ([`hlassets::wwise::Priority::at`]).
    pub prio: f32,
    /// Estimated level at the listener (dB).
    pub level_db: f32,
}

/// Wwise-style voice selection (rc93): highest priority first (HL's per-sound `Priority`, lowered
/// toward max distance), then loudest; each event at most [`PER_EVENT`] times; at most
/// `max_loops` loops and `max_shots` one-shot emitters physical. Returns the indices (into
/// `cands`) that play; a candidate passed over costs no budget.
pub fn select(cands: &[Cand], max_loops: usize, max_shots: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..cands.len()).collect();
    order.sort_by(|&a, &b| cands[b].prio.total_cmp(&cands[a].prio).then(cands[b].level_db.total_cmp(&cands[a].level_db)));
    let (mut loops, mut shots) = (0, 0);
    let mut per_event: HashMap<u32, u8> = HashMap::new();
    let mut out = vec![];
    for i in order {
        let c = cands[i];
        let room = if c.looped { loops < max_loops } else { shots < max_shots };
        if !room {
            continue;
        }
        let n = per_event.entry(c.event).or_default();
        if *n >= if c.looped { PER_EVENT } else { PER_EVENT_SHOT } {
            continue;
        }
        *n += 1;
        if c.looped {
            loops += 1;
        } else {
            shots += 1;
        }
        out.push(i);
    }
    out
}

pub fn drive(
    time: Res<Time<Real>>,
    sfx: Option<Res<Sfx>>,
    weather: Option<Res<crate::weather::Weather>>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    area: Option<Res<super::areastate::AudioArea>>,
    boxes: Option<Res<InteriorBoxes>>,
    menu: Option<Res<crate::audio::MusicMenu>>,
    mut out: MessageWriter<SfxEvent>,
    mut st: Local<State>,
) {
    if disabled() {
        return;
    }
    let Some(sfx) = sfx else { return };
    let now = time.elapsed_secs();
    if !st.started {
        spawn_loader(&mut st);
    }
    if let Some(rx) = st.rx.take() {
        let got = rx.lock().ok().and_then(|r| r.try_recv().ok());
        match got {
            Some(Ok((e, o, w))) => index(&mut st, e, o, w),
            Some(Err(e)) => warn!("ambient emitters: off ({e:#})"),
            None => st.rx = Some(rx),
        }
    }
    // Events the prefetch thread has resolved since the last frame.
    if bank_async_enabled() && !st.ems.is_empty() {
        if st.prefetch.is_none() {
            st.prefetch = Some(Prefetch::spawn(sfx.inner.clone()));
        }
        let got = st.prefetch.as_ref().map(Prefetch::drain).unwrap_or_default();
        for (ev, r, ed) in got {
            st.pending.remove(&ev);
            log_resolved(&mut st, ev, r, sfx_log());
            if let Some(r) = r {
                st.curves.entry(r.id).or_insert(ed);
            }
            st.resolved.insert(ev, r);
        }
    }
    if st.ems.is_empty() || now < st.next_tick {
        return;
    }
    // No world ambience behind the launcher (see `ambience::menu_ambience`).
    if super::ambience::in_menu(menu.as_deref()) {
        let on: Vec<u32> = st.loops_on.drain().collect();
        for i in on {
            if let Some(k) = st.keys.get(&i) {
                super::set_loop(&sfx, *k, None);
            }
        }
        return;
    }
    st.next_tick = now + 0.5;
    let Some(at) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let rain = weather.as_deref().map_or(0.0, |w| crate::weather::liquid_rain(&w.0));
    let night = daynight.as_deref().filter(|_| crate::daynight::enabled()).is_some_and(|d| d.night);
    // Everything of the listener's world whose outer radius reaches the listener.
    let slot = listener_slot(&st, world.as_deref());
    let bank_atten = bank_atten_enabled();
    let max_reach = if bank_atten { st.max_outer.max(MAX_REACH_M) } else { st.max_outer };
    let reach = (max_reach / CELL_M).ceil() as i32;
    let (cx, cz) = ((at.x / CELL_M).floor() as i32, (at.z / CELL_M).floor() as i32);
    let default_outer = ambient_audio::DEFAULT_OUTER_CM * 0.01;
    let mut near: Vec<(f32, u32)> = vec![];
    for dx in -reach..=reach {
        for dz in -reach..=reach {
            if let Some(v) = slot.and_then(|s| st.grid.get(&(s, cx + dx, cz + dz))) {
                for &i in v {
                    let e = &st.ems[i as usize];
                    let d = e.pos.distance(at);
                    // A default-radius emitter may reach as far as its bank curve says (below).
                    let outer = if bank_atten && (e.outer - default_outer).abs() < 0.5 { max_reach } else { e.outer };
                    if d < outer {
                        near.push((d, i));
                    }
                }
            }
        }
    }
    let listener_indoor = rooms_enabled() && slot == Some(OVERLAND) && area.as_deref().is_some_and(|a| a.indoor);
    // HL's room around a point (Overland frame), when the room test uses them.
    let akrooms = akrooms_enabled() && super::reverb::rooms_loaded();
    let origin = st.origin;
    let room_at = |p: Vec3| if akrooms { super::reverb::room_index_at(super::areastate::to_ue(p, origin)) } else { None };
    let listener = if listener_indoor { space_of(room_at(at), true, false) } else { Space::Outside };
    // Prefetch: every event in reach resolves off the main thread before it can be heard.
    if st.prefetch.is_some() {
        let want: Vec<u32> = near.iter().map(|&(_, i)| st.ems[i as usize].event).filter(|ev| !st.resolved.contains_key(ev) && !st.pending.contains(ev)).collect::<HashSet<u32>>().into_iter().collect();
        for ev in want {
            let sent = st.prefetch.as_ref().is_some_and(|p| p.request(ev, &st.events[ev as usize]));
            if sent {
                st.pending.insert(ev);
            }
        }
    }
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let prio_on = priority_enabled();
    // rc93: every audible candidate competes on priority (a dense room's portraits and fires no
    // longer hide the farther creaks and window wind); rc92 kept the 42 nearest.
    near.truncate(if prio_on { MAX_CANDIDATES } else { MAX_ACTIVE * 3 });
    let once = atten_once_enabled();
    let log = sfx_log();
    let mut cands: Vec<Cand> = vec![];
    let mut plays: Vec<Play> = vec![];
    let mut active = 0;
    for (d, i) in near {
        let (pos, inner, outer, ev, rule) = {
            let e = &st.ems[i as usize];
            (e.pos, e.inner, e.outer, e.event, e.rule)
        };
        if (rule == 1 && night) || (rule == 2 && !night) {
            continue;
        }
        let r = match st.resolved.get(&ev) {
            Some(r) => *r,
            // Still loading on the prefetch thread: sits out this tick.
            None if st.pending.contains(&ev) => continue,
            None => {
                let r = resolve(&sfx, &st.events[ev as usize]);
                log_resolved(&mut st, ev, r, log);
                st.resolved.insert(ev, r);
                r
            }
        };
        let Some(r) = r else { continue };
        if (r.night && !night) || (r.day && night) || (r.rain && rain < 0.15) {
            continue;
        }
        // Rooms: an outdoor wind / rain / foliage source is not heard indoors; another room's
        // source comes through the walls.
        let room = if rooms_enabled() && slot == Some(OVERLAND) {
            let space = match st.space.get(&i) {
                Some(v) => *v,
                None => {
                    let region_inside = match (stream.as_deref(), boxes.as_deref()) {
                        (Some(s), _) => Some(in_interior(s, pos)),
                        (None, Some(b)) => Some(b.0.iter().any(|(lo, hi)| pos.cmpge(*lo).all() && pos.cmple(*hi).all())),
                        (None, None) => None,
                    };
                    let weather = akrooms_enabled() && is_weather_or_foliage(&st.events[ev as usize]);
                    let v = space_of(room_at(pos), region_inside.unwrap_or(listener_indoor), weather);
                    // Kept once the inputs are final (regions there; rooms loaded or not used).
                    if region_inside.is_some() && (akrooms || !akrooms_enabled()) {
                        st.space.insert(i, v);
                    }
                    v
                }
            };
            match room_db(listener, space, &st.events[ev as usize]) {
                Some(db) => db,
                None => continue,
            }
        } else {
            0.0
        };
        // rc109: HL's rooms and portals carry the sound (the rule above still keeps outdoor
        // weather / foliage out of indoor rooms). Loops take the path's loss, length, low-pass and
        // doorway; one-shots get it from the playback queue ([`super::acoustics::hear`] there).
        let heard = if slot == Some(OVERLAND) { super::acoustics::hear(at, pos) } else { None };
        if heard.is_some_and(|h| h.silent()) {
            continue;
        }
        let (room, shot_room, d) = match heard {
            Some(h) => (h.gain_db, 0.0, h.dist_m),
            None => (room, room, d),
        };
        // Distance: the bank's own curve for a default-radius emitter, else the sweep's radii
        // (HL's radius only gates where the sound runs; the bank's curve is its attenuation).
        let ed = st.curves.entry(r.id).or_insert_with(|| event_dist(&sfx, r.bank, r.id));
        let curve_db = if bank_atten && (once || (outer - default_outer).abs() < 0.5) { ed.att.as_ref().and_then(|c| c.volume_db(d * 100.0)) } else { None };
        let max_d = ed.att.as_ref().and_then(|a| a.max_distance_cm()).map_or(outer, |c| c * 0.01).max(0.01);
        let prio = ed.prio.at(d / max_d);
        let dist_g = match curve_db {
            Some(db) => 10f32.powf(db / 20.0),
            None if d >= outer => 0.0,
            None => atten(d, inner, outer),
        };
        let rain_g = if r.rain { rain } else { 1.0 };
        let other_g = rain_g * 10f32.powf(room / 20.0);
        let g = dist_g * other_g;
        let loop_db = BASE_DB + 20.0 * g.max(1e-6).log10();
        let shot_g = rain_g * 10f32.powf(shot_room / 20.0);
        let (shot_db, dist_applied) = shot_gain(once, curve_db.is_some(), BASE_DB + 20.0 * (dist_g * shot_g).max(1e-6).log10(), BASE_DB + 20.0 * shot_g.max(1e-6).log10());
        if prio_on {
            if g <= 0.0 || loop_db < super::CULL_DB {
                continue; // inaudible here: virtual
            }
        } else {
            active += 1;
            if active > MAX_ACTIVE {
                break;
            }
            if g < 0.02 {
                continue;
            }
        }
        cands.push(Cand { event: ev, looped: r.looped, prio, level_db: loop_db });
        plays.push(Play { i, d, r, loop_db, shot_db, dist_applied, room, pos, heard });
    }
    let physical: Vec<usize> = if prio_on {
        select(&cands, MAX_LOOPS, MAX_SHOT_EMITTERS)
    } else {
        // rc92: nearest first, each event at most twice, loops capped below.
        let mut per_event: HashMap<u32, u8> = HashMap::new();
        (0..cands.len())
            .filter(|&k| {
                let n = per_event.entry(cands[k].event).or_default();
                *n += 1;
                *n <= PER_EVENT
            })
            .collect()
    };
    if log && st.voice_report <= now {
        st.voice_report = now + 5.0;
        let lp = physical.iter().filter(|&&k| cands[k].looped).count();
        info!("emit voices: {} audible ({} loops), physical {} loops + {} one-shot emitters, {} virtual", cands.len(), cands.iter().filter(|c| c.looped).count(), lp, physical.len() - lp, cands.len() - physical.len());
    }
    let mut want_loops: Vec<u32> = vec![];
    let mut shots = 0;
    for (k, p) in plays.iter().enumerate() {
        let name = st.events[cands[k].event as usize].rsplit('/').next().unwrap_or("").to_owned();
        let is_physical = physical.contains(&k);
        if p.r.looped {
            if is_physical && want_loops.len() < MAX_LOOPS {
                want_loops.push(p.i);
                if !st.loops_on.contains(&p.i) {
                    if log {
                        info!("emit loop: {name} at {:.1} m, {:+.1} dB (room {:+.0} dB, prio {:.0})", p.d, p.loop_db, p.room, cands[k].prio);
                    } else {
                        debug!("emit loop: {name} at {:.1} m, {:+.1} dB (room {:+.0} dB)", p.d, p.loop_db, p.room);
                    }
                }
                let key = *st.keys.entry(p.i).or_insert_with(|| leak(format!("emit:{}", p.i)));
                let at_pos = p.heard.map_or(p.pos, |h| h.apparent);
                let shape = p.heard.map(|h| super::LoopShape { cutoff_hz: if h.lpf > 0.0 { h.cutoff_hz() } else { 20_000.0 }, send_db: h.gain_db.max(-60.0) });
                if log && !st.loops_on.contains(&p.i) && let Some(h) = &p.heard {
                    info!("emit loop {name}: acoustics: {}", super::acoustics::describe(h));
                }
                super::set_loop_heard(&sfx, key, Some(LoopWant { bank: p.r.bank, target: SfxTarget::Id(p.r.id), gain_db: p.loop_db, pos: at_pos }), shape);
            }
            continue;
        }
        let i = p.i;
        let due = st.next_shot.get(&i).copied().unwrap_or(now + (hash(i as u64) % 5000) as f32 * 0.001 * 2.0);
        if now < due {
            st.next_shot.insert(i, due);
            continue;
        }
        let next = now + 6.0 + (hash(i as u64 ^ (now as u64) << 20) % 9000) as f32 * 0.001;
        if !is_physical {
            // A virtual voice keeps its schedule (no burst when it becomes audible).
            if prio_on {
                st.next_shot.insert(i, next);
            }
            continue;
        }
        if shots >= MAX_SHOTS_PER_TICK {
            st.next_shot.insert(i, due);
            continue;
        }
        shots += 1;
        if log {
            info!("emit shot: {name} at {:.1} m, {:+.1} dB at the listener (room {:+.0} dB, prio {:.0})", p.d, p.loop_db, p.room, cands[k].prio);
        } else {
            debug!("emit shot: {name} at {:.1} m, {:+.1} dB (room {:+.0} dB)", p.d, p.loop_db, p.room);
        }
        let mut ev = SfxEvent::at(p.r.bank, SfxTarget::Id(p.r.id), p.pos).with_gain(p.shot_db);
        if p.dist_applied {
            ev = ev.with_distance_applied();
        }
        out.write(ev);
        st.next_shot.insert(i, next);
    }
    // Loops that fell out of range / the cap.
    let stale: Vec<u32> = st.loops_on.iter().copied().filter(|i| !want_loops.contains(i)).collect();
    for i in stale {
        if let Some(k) = st.keys.get(&i) {
            super::set_loop(&sfx, *k, None);
        }
        st.loops_on.remove(&i);
    }
    for i in want_loops {
        st.loops_on.insert(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attenuation_shape() {
        assert_eq!(atten(1.0, 5.0, 20.0), 1.0);
        assert_eq!(atten(25.0, 5.0, 20.0), 0.0);
        let mid = atten(12.5, 5.0, 20.0);
        assert!(mid > 0.0 && mid < 1.0);
        assert!(atten(10.0, 5.0, 20.0) > atten(15.0, 5.0, 20.0));
    }

    /// Stream W: a dungeon's emitters land in that world's own frame and slot; the listener hears
    /// only its world's; the Overland's keep the Overland frame.
    #[test]
    fn emitters_are_placed_and_heard_per_world() {
        use crate::dungeons::travel::CurrentWorld;
        let o = [354430.0, -443246.0, -83000.0];
        let wa = ambient_audio::WorldAudio { level_world: [("azkaban_dungeon_light".to_owned(), "Azkaban_Dungeon".to_owned())].into(), ..Default::default() };
        let em = |level: &str, ue: [f64; 3]| Emitter { event: "/Game/WWise/Events/Ambience/Fire/Amb_3D_Fire_Burning_Loop".into(), level: level.into(), ue, inner_cm: 100.0, outer_cm: 1000.0, rule: String::new() };
        let mut st = State::default();
        index(&mut st, vec![em("Azkaban_Dungeon_Light", [2681.0, 774.0, 199.0]), em("CO_AA_Audio", [354430.0 + 1000.0, -443246.0, -83000.0])], o, Some(wa));
        assert_eq!(st.worlds, vec![String::new(), "Azkaban_Dungeon".to_owned()]);
        assert!((st.ems[0].pos - Vec3::new(26.81, 1.99, 7.74)).length() < 0.01, "dungeon frame (origin 0): {:?}", st.ems[0].pos);
        assert!((st.ems[1].pos - Vec3::new(10.0, 0.0, 0.0)).length() < 0.01, "Overland frame");
        assert!(st.grid.keys().any(|k| k.0 == 1) && st.grid.keys().any(|k| k.0 == OVERLAND));
        if world_emitters_enabled() {
            assert_eq!(listener_slot(&st, Some(&CurrentWorld::Dungeon("azkaban_dungeon".into()))), Some(1));
            assert_eq!(listener_slot(&st, Some(&CurrentWorld::Dungeon("Cav_Dungeon_05".into()))), None, "a world without emitters hears none");
        }
        assert_eq!(listener_slot(&st, Some(&CurrentWorld::Overland)), Some(OVERLAND));
    }

    /// rc84: indoors, outdoor wind / rain / foliage is not heard; other rooms come through walls.
    #[test]
    fn rooms_separate_indoor_and_outdoor_emitters() {
        use Space::{Inside, Outside};
        assert_eq!(room_db(Inside, Outside, "/Game/WWise/Events/Ambience/MultiSource/Amb3D_PineTree_Wind_Play"), None);
        assert_eq!(room_db(Inside, Outside, "/Game/WWise/Events/Ambience/Hogwarts/Amb_3D_Hogwarts_Suspension_Bridge_Wind_Loop"), None);
        assert_eq!(room_db(Inside, Outside, "/Game/WWise/Events/Ambience/Fire/Amb_3D_Fire_Burning_Loop"), Some(THROUGH_WALL_DB));
        assert_eq!(room_db(Outside, Inside, "/Game/WWise/Events/Ambience/Hogwarts/Ambient_Portraits/Amb_3D_Hogwarts_Portraits_Loop"), Some(THROUGH_WALL_DB));
        assert_eq!(room_db(Inside, Inside, "/Game/WWise/Events/Ambience/Fire/Amb_3D_Fireplace_Large_Loop"), Some(0.0));
        assert_eq!(room_db(Outside, Outside, "/Game/WWise/Events/Ambience/MultiSource/Amb3D_Bush_Rain_Play"), Some(0.0));
    }

    /// rc92: HL's indoor rooms keep castle rooms apart, and outdoor wind stays outdoors whatever
    /// sub-level box it is in (the owner's "a lot of wind effects in the castle").
    #[test]
    fn hl_rooms_keep_castle_rooms_and_outdoor_wind_apart() {
        use Space::{Inside, Outside, Room};
        let howl = "/Game/WWise/Events/Ambience/WorldFX/Amb3D_Dungeon_WindHowl";
        let window = "/Game/WWise/Events/Ambience/WorldFX/Amb3D_Hogwarts_WindowWind_TopFloor_Play";
        let tree = "/Game/WWise/Events/Ambience/MultiSource/Amb3D_PineTree_Wind_Play";
        // A tree below the castle inside a castle sub-level's box, in no indoor room: outdoors.
        assert_eq!(space_of(Some((966, "OutdoorOverland")), true, true), Outside);
        assert_eq!(room_db(Room(1318), space_of(Some((966, "OutdoorOverland")), true, true), tree), None);
        // Window wind just outside the glass: outdoors, not heard from the room.
        assert_eq!(room_db(Room(1084), space_of(None, true, true), window), None);
        // The undercroft's howl in its own room under the Grand Staircase: through the floor.
        assert_eq!(room_db(Room(1318), space_of(Some((1354, "IndoorHogwartsSmall")), true, true), howl), Some(THROUGH_WALL_DB));
        // Window wind inside the listener's own room: heard as HL placed it.
        assert_eq!(room_db(Room(1084), Room(1084), window), Some(0.0));
        // A portrait with no room of its own in an interior box: indoors, room unknown, as before.
        assert_eq!(space_of(None, true, false), Inside);
        assert_eq!(room_db(Room(1318), Inside, "/Game/WWise/Events/Ambience/Hogwarts/Ambient_Portraits/Amb_3D_Hogwarts_Portraits_Loop"), Some(0.0));
        assert_eq!(space_of(Some((12, "OutdoorCourtyardWide")), false, false), Outside);
        // rc93: the courtyard's songbirds and crickets are outdoor sources too.
        let finch = "/Game/WWise/Events/Ambience/WorldFXs/Shared/Amb3D_Shared_Chaffinch_Play";
        assert!(is_weather_or_foliage(finch) && is_weather_or_foliage("/Game/WWise/Events/Ambience/WorldFXs/Shared/Amb3D_Shared_BlueTit_Play"));
        assert_eq!(room_db(Inside, space_of(Some((966, "OutdoorOverland")), true, is_weather_or_foliage(finch)), finch), None);
        assert!(!is_weather_or_foliage("/Game/WWise/Events/Ambience/WorldFXs/Shared/Amb3D_Shared_WoodCreaking_Medium_Play"));
        assert!(!is_weather_or_foliage("/Game/WWise/Events/Ambience/WorldFXs/Hogwarts/Amb3D_Hogwarts_WoodCreaks_Small_Play"));
    }

    /// rc93: a placed one-shot is attenuated once. HL's window wind (linear-amplitude curve to
    /// silence at 15 m) 13 m away in the listener's room is -17.5 dB from its curve; rc92 applied
    /// that twice (-35 dB, plus base and node volume under the -48 dB cull: dropped).
    #[test]
    fn one_shots_are_attenuated_once() {
        let curve_db = 20.0 * (1.0f32 - 13.0 / 15.0).log10();
        let with = BASE_DB + curve_db;
        let (db, applied) = shot_gain(true, true, with, BASE_DB);
        assert_eq!((db, applied), (BASE_DB, false), "the worker's bank curve is the attenuation");
        assert!(db + curve_db > super::super::CULL_DB, "audible at 13 m: {}", db + curve_db);
        assert_eq!(shot_gain(true, false, with, BASE_DB), (with, true), "no bank curve: the emitter's fade, worker told");
        let (old, _) = shot_gain(false, true, with, BASE_DB);
        assert!(old + curve_db < BASE_DB + 2.0 * curve_db + 0.01, "rc92: twice");
    }

    /// rc93: HL's priorities decide (portraits 40, window wind / creaks 35, fire 30, each -10 at
    /// max distance): a room full of portrait and fire loops no longer takes the one-shots' turn,
    /// a skipped candidate costs no slot, and each event plays at most twice (loops) / 4 times.
    #[test]
    fn priority_selection_keeps_far_one_shots() {
        let portrait = |lvl: f32| Cand { event: 1, looped: true, prio: 38.0, level_db: lvl };
        let fire = |lvl: f32| Cand { event: 2, looped: true, prio: 28.0, level_db: lvl };
        let wind = |prio: f32| Cand { event: 3, looped: false, prio, level_db: -30.0 };
        let creak = Cand { event: 4, looped: false, prio: 34.0, level_db: -25.0 };
        let mut c: Vec<Cand> = (0..10).map(|k| portrait(-10.0 - k as f32)).collect();
        c.extend((0..6).map(|k| fire(-5.0 - k as f32)));
        c.extend([wind(26.3), wind(30.0), creak]);
        let on = select(&c, MAX_LOOPS, MAX_SHOT_EMITTERS);
        let ev = |e: u32| on.iter().filter(|&&k| c[k].event == e).count();
        assert_eq!((ev(1), ev(2)), (2, 2), "two of each loop, the loudest");
        assert!(on.contains(&0) && on.contains(&1) && on.contains(&10));
        assert_eq!((ev(3), ev(4)), (2, 1), "the far window wind and the creak play");
        // Budget: the highest priorities win.
        let many: Vec<Cand> = (0..20).map(|k| Cand { event: 100 + k, looped: false, prio: k as f32, level_db: -20.0 }).collect();
        let on = select(&many, MAX_LOOPS, 3);
        assert_eq!(on, vec![19, 18, 17]);
    }

    #[test]
    fn drive_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        IntoSystem::into_system(drive).initialize(&mut world);
    }
}
