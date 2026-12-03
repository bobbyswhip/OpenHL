//! SFX & ambience (docs/design/sfx.md): HL's own sound effects, decoded on demand straight from
//! the retail paks by `hlassets::wwise`/`hlassets::sfx` — **no hlconv at runtime** (unlike M5b
//! music / M4c voice, which are converted once offline). Everything funnels through one
//! [`SfxEvent`] queue, drained by [`play_queued`]: it resolves the event/container through the
//! bank's own Wwise switch/random-sequence logic (so e.g. a footstep switch picks its surface's
//! random-sequence container exactly the way HL's own event would), converts whatever `.wem` it
//! needs to Ogg on first use (cached under the `rt` runtime cache like every other on-demand
//! asset), and plays it with kira — spatial 3D for world sounds, the main track for UI.
//!
//! Wiring (in the brief's order): [`footsteps`] (foot-plant timed, surface-switched),
//! [`ambience`] (area x time-of-day loop, `assets/sfx/ambience.ron`), [`objects`] (door/chest
//! open/close via the already-wired-but-unread `objects::InteractChanged`), spells
//! (`crate::net::combat::play_fx` fires `SfxEvent` directly — see its own doc comment), UI
//! (`crate::ui_theme::button_visuals`'s hover/press edges), [`mounts`] (broom/mount wind, scaled
//! by `Locomotion::ground_speed`).
//!
//! **Voice management (RC22 footstep/door spam fix).** Wwise's own rules, rebuilt here:
//! - *distance*: every positional one-shot is attenuated by the bank's own `Attenuation` curve for
//!   its node (`hlassets::wwise::Bank::attenuation_of`, dB over UE centimetres) and never started
//!   when that puts it under [`CULL_DB`] (Wwise's "virtual voice"); kira's default linear
//!   1–100 m fade (which left a step 22 m away at 79 % amplitude) is turned off;
//! - *playback limits*: per event, the bank's `u16MaxNumInstance` (else [`DEFAULT_MAX_PER_EVENT`])
//!   and [`MAX_LIVE`] overall, decided **before** anything is decoded or started ([`admit`]): at
//!   the limit a voice that has played its onset ([`EVICT_AFTER_S`]) is stopped for the new one
//!   (Wwise's "discard oldest"), a clearly louder newcomer displaces the quietest, and otherwise
//!   the newcomer is *refused* — never start-then-evict. RC23 gate (render-132 part 3): 1296
//!   footsteps started in 30 s as 36 bodies walked into the Great Hall, 1278 of them evicting a
//!   voice that had only just begun; the limits held but every start was wasted work and a click;
//! - *staleness*: a one-shot the playback thread cannot start within [`STALE_S`] of being queued
//!   is dropped. Before, the unbounded job queue backed up behind first-use `.wem` conversions
//!   and then played hundreds of footsteps in a burst — and, because a voice's lifetime was
//!   measured from its *queue* time, each late one was pruned a frame after it started: the
//!   owner's "thousands of collision-like clicks";
//! - *occlusion*: a world ray from the listener to the source (`avian3d` scene colliders, bodies
//!   excluded); blocked sounds lose [`OCCLUDED_DB`] and go through a low-pass, with less room
//!   reverb send (HL does this with Wwise Spatial Audio's diffraction/obstruction; this is the
//!   cheap one-ray version of it). The room reverb itself is [`reverb`].

#![allow(clippy::too_many_arguments)]

pub mod acoustics;
pub mod ambience;
pub mod areastate;
pub mod beds;
pub mod emitters;
pub mod foley;
pub mod footsteps;
pub mod mounts;
pub mod objects;
pub mod probe;
pub mod render;
pub mod reverb;
pub mod rules;
pub mod ui;
pub mod weatherbed;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use avian3d::prelude::{LayerMask, Sensor, SpatialQuery, SpatialQueryFilter};
use bevy::prelude::*;
use kira::{
    AudioManager, AudioManagerSettings, Capacities, Decibels, Easing, Tween,
    effect::filter::{FilterBuilder, FilterMode},
    listener::{ListenerHandle, ListenerId},
    sound::{FromFileError, streaming::StreamingSoundData},
    track::{SpatialTrackBuilder, SpatialTrackHandle, TrackBuilder, TrackHandle},
};

use hlassets::{locate, provider::Provider, sfx::SfxCache, wwise::Attenuation};

/// Which object inside the bank to resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SfxTarget {
    /// A numeric HIRC object id — an `Event` (its `Play` actions are followed), or a
    /// container/`Sound` to resolve directly.
    Id(u32),
    /// An event recovered by name under `/Game/WWise/Events/**` ([`hlassets::wwise::names`]);
    /// `keyword` scopes the search (usually the bank's own name).
    Named { keyword: &'static str, name: &'static str },
    /// The bank's lowest-id `Event` — a reasonable "the one obviously relevant sound" fallback
    /// for small single-purpose banks (doors/chests/UI) or spell banks not yet name-mapped.
    FirstEvent,
    /// An HL dialogue event (`/Game/WWise/DialogueEvents/**`, e.g. `emote_react_pain_grunt_short`)
    /// spoken by the speaker whose emote / dialogue bank is the event's `bank`
    /// (`dialogue_emote_goblin`): one of its lines in that bank.
    Dialogue(&'static str),
}

/// One sound to play, fired by any system (combat, objects, UI, ...). Resolved and played by
/// [`play_queued`]; nothing else needs to know kira or the Wwise bank format.
#[derive(Message, Clone, Debug)]
pub struct SfxEvent {
    pub bank: &'static str,
    pub target: SfxTarget,
    /// World position (ignored, 2D on the main track, for UI).
    pub pos: Option<Vec3>,
    /// Wwise state/switch group id -> value, e.g. the footstep surface switch.
    pub states: Vec<(u32, u32)>,
    pub gain_db: f32,
    /// Play every resolved media together (a Wwise layer: a footstep's shoe + cloth) on one
    /// track instead of only the first.
    pub layered: bool,
    /// The Wwise game object it plays on (HL: the caster's / munition's AkComponent). With one,
    /// an event `SfxTarget::Id` runs Wwise's own action list ([`play_event_actions`]): every
    /// `Play` (with its delay and fade-in, each its own voice, looping sounds looped), and every
    /// `Stop` (`Stop_E` on any object, `Stop_E_O` on this one; delay and fade-out) on the voices
    /// already playing. Spell stage sounds use it (`spellvfx`); `None` = the plain one-shot path.
    pub obj: Option<u64>,
    /// `gain_db` already holds the source's distance attenuation (a placed emitter whose sound has
    /// no bank curve, faded by its own radii): the worker applies none (rc93, one attenuation).
    pub distance_applied: bool,
}

impl SfxEvent {
    pub fn at(bank: &'static str, target: SfxTarget, pos: Vec3) -> Self {
        Self { bank, target, pos: Some(pos), states: vec![], gain_db: 0.0, layered: false, obj: None, distance_applied: false }
    }
    pub fn ui(bank: &'static str, target: SfxTarget) -> Self {
        Self { bank, target, pos: None, states: vec![], gain_db: 0.0, layered: false, obj: None, distance_applied: false }
    }
    /// See [`SfxEvent::distance_applied`].
    pub fn with_distance_applied(mut self) -> Self {
        self.distance_applied = true;
        self
    }
    /// Plays on Wwise game object `obj` (see [`SfxEvent::obj`]).
    pub fn on_object(mut self, obj: u64) -> Self {
        self.obj = Some(obj);
        self
    }
    pub fn layered(mut self) -> Self {
        self.layered = true;
        self
    }
    /// Sets the switch states (e.g. [`rules::GROUP_SURFACE`] -> a material's switch value).
    pub fn with_states(mut self, states: Vec<(u32, u32)>) -> Self {
        self.states = states;
        self
    }
    pub fn with_gain(mut self, db: f32) -> Self {
        self.gain_db = db;
        self
    }
}

/// Stops the voices playing on Wwise game object `obj` (HL deactivating a spell stage's
/// `MultiFX2` bundle: its sounds stop with its effects, unless `bIgnoreDeactivate`): those of
/// `events` (event ids; empty = any), only looping ones when `loops_only`, fading over `fade_ms`.
#[derive(Message, Clone, Debug, PartialEq)]
pub struct SfxStop {
    pub obj: u64,
    pub events: Vec<u32>,
    pub loops_only: bool,
    pub fade_ms: u32,
}

/// `OPENHL_SFX_WWISE_ACTIONS=0`: spell events play as plain one-shots again (first media only,
/// no Stop actions, no loops, no delays): the A/B escape for [`play_event_actions`].
pub fn wwise_actions_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_WWISE_ACTIONS").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SFX_WWISE_PROPS=0`: Wwise node properties are not applied (each media at its own
/// level and pitch, as before 2026-10-15). On: a voice gets its hierarchy's summed Volume /
/// MakeUpGain / OutputBusVolume (dB), Pitch (cents) and LPF, with the randomizers' ranges
/// ([`hlassets::wwise::Bank::mix_of`]).
pub fn wwise_props_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_WWISE_PROPS").is_ok_and(|v| v.trim() == "0"))
}

/// A voice's level offset (dB) and playback rate from its Wwise node mix (`nodes`: the sound and
/// its ancestors), randomizers sampled with `seed`. `(0, 1)` when off or nothing is set.
pub fn node_level_rate(bank: &hlassets::wwise::Bank, nodes: &[u32], seed: &mut u64) -> (f32, f64) {
    if !wwise_props_enabled() || nodes.is_empty() {
        return (0.0, 1.0);
    }
    let m = bank.mix_of(nodes);
    let r = |seed: &mut u64| pick_index(seed, 10_001) as f32 / 10_000.0;
    let (rv, rp) = (r(seed), r(seed));
    let (db, cents) = m.sample(rv, rp);
    // Wwise clamps pitch to ±2400 cents.
    (db.clamp(-96.0, 24.0), 2f64.powf(cents.clamp(-2400.0, 2400.0) as f64 / 1200.0))
}

/// A looping spell sound HL stops with an event is cut here at the latest (s), fading.
pub const LOOP_CAP_S: f32 = 30.0;

/// A looping bed (ambience, mount/broom wind): started/updated/stopped by key so only one plays
/// per key at a time, crossfading when the desired bank/target changes.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopWant {
    pub bank: &'static str,
    pub target: SfxTarget,
    pub gain_db: f32,
    pub pos: Vec3,
}

struct Backend {
    manager: AudioManager<crate::audio::out::OutBackend>,
    listener: ListenerHandle,
    listener_id: ListenerId,
    listener_pos: Vec3,
    main: TrackHandle,
    /// The room reverb send ([`reverb`]); `None` when disabled.
    reverb: Option<reverb::ReverbSend>,
    /// The listener-underwater low-pass on the SFX main track (dry until submerged,
    /// [`SfxInner::set_underwater`]).
    underwater: Option<kira::effect::filter::FilterHandle>,
}

/// Bank + resolved root object id: Wwise's "instances of this sound" bucket.
type VoiceKey = (&'static str, u32);

struct OneShot {
    _track: SpatialTrackHandle, // positioned in place by set_loop
    handles: Vec<kira::sound::streaming::StreamingSoundHandle<FromFileError>>,
    started: Instant,
    until: Instant,
    key: VoiceKey,
    /// Level at the listener when started (distance + occlusion + event gain, dB): the
    /// admission rule's priority, as Wwise's distance-offset priority.
    level_db: f32,
    /// Wwise game object ([`SfxEvent::obj`]).
    obj: Option<u64>,
    /// The event that started it (0 = none).
    event: u32,
    /// The played `Sound` and its ancestors: a `Stop` on any of them stops this voice.
    nodes: Vec<u32>,
    /// A looping Wwise sound (played until a Stop, at most [`LOOP_CAP_S`]).
    looping: bool,
}

/// A Wwise `Stop` action with a delay, due at `due`.
struct PendingStop {
    due: Instant,
    target: u32,
    /// `Some(obj)`: only that game object's voices (`Stop_E_O`); `None`: every object.
    scope: Option<Option<u64>>,
    fade_ms: u32,
}

/// Whether a Wwise `Stop` of `target` (scoped to `scope`, see [`PendingStop::scope`]) stops a
/// voice of `nodes` on `obj`.
pub fn stop_hits(nodes: &[u32], obj: Option<u64>, target: u32, scope: Option<Option<u64>>) -> bool {
    nodes.contains(&target) && scope.is_none_or(|o| o == obj)
}

/// Whether an [`SfxStop`] stops a voice (game object, event, looping).
pub fn stage_stop_hits(stop: &SfxStop, obj: Option<u64>, event: u32, looping: bool) -> bool {
    obj == Some(stop.obj) && (stop.events.is_empty() || stop.events.contains(&event)) && (looping || !stop.loops_only)
}

/// How one voice is started ([`start_voice`]).
#[derive(Default, Clone)]
struct VoiceOpts {
    delay_ms: u32,
    fade_in_ms: u32,
    nodes: Vec<u32>,
    looping: bool,
    event: u32,
    /// Every resolved media together (a Play action's layer / switch package), as `layered`.
    layers: bool,
    /// The slowest layer's playback rate (Wwise pitch; 0 = 1): its media plays this much longer.
    slowest_rate: f64,
}

/// What [`admit`] sees of one live voice: its bucket, start time and level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveVoice {
    pub key: VoiceKey,
    pub started: Instant,
    pub level_db: f32,
}

/// The playback-limit decision for a new voice ([`admit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admit {
    /// Room for it.
    Start,
    /// Stop this live voice (index into the slice given) and start the new one.
    Evict(usize),
    /// At the limit and nothing is worth stopping: never started.
    Refuse,
}

struct Loop {
    want: LoopWant,
    _track: SpatialTrackHandle, // positioned in place by set_loop
    handle: kira::sound::streaming::StreamingSoundHandle<FromFileError>,
    /// rc109: a loop heard between rooms ([`set_loop_heard`]): its low-pass and the shape applied.
    filter: Option<kira::effect::filter::FilterHandle>,
    shape: Option<LoopShape>,
}

/// rc109: how a placed loop reaches the listener from another room ([`acoustics::Heard`]): the
/// low-pass cutoff and the reverb send (dB).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopShape {
    pub cutoff_hz: f64,
    pub send_db: f32,
}

/// The SFX state: [`SfxInner`] (shared with the playback worker) plus the worker's job queue.
#[derive(Resource)]
pub struct Sfx {
    inner: Arc<SfxInner>,
    /// One-shots go to the playback worker ([`worker`]): resolving, `.wem` -> Ogg, opening the
    /// stream and starting the voice took ~2.2 ms per frame on the main thread (render-65 trace).
    jobs: Mutex<mpsc::Sender<Job>>,
}

impl std::ops::Deref for Sfx {
    type Target = SfxInner;
    fn deref(&self) -> &SfxInner {
        &self.inner
    }
}

/// One queued one-shot for the playback worker.
struct Job {
    ev: SfxEvent,
    /// When it was queued: a job older than [`STALE_S`] when the worker reaches it is dropped.
    queued: Instant,
    /// Listener distance (m) at queue time, for positional sounds.
    dist_m: Option<f32>,
    /// The listener's line of sight to the source is blocked by world geometry.
    occluded: bool,
    /// rc109: how the sound gets between HL's rooms ([`acoustics::hear`]); `None` = off / not loaded.
    heard: Option<acoustics::Heard>,
    volume_db: f32,
    muted: bool,
    log: bool,
}

/// The distance behaviour of one resolved sound (cached per bank + media).
struct Atten {
    /// The bank's own `Attenuation` for the node chain (dB and LPF over UE cm, with its curve
    /// scaling), `None` = use [`default_falloff_db`].
    att: Option<Attenuation>,
    /// Wwise's playback limit for the node chain.
    max_instances: Option<u16>,
}

pub struct SfxInner {
    cache: SfxCache,
    /// Opened once for name recovery ([`hlassets::wwise::names`]); SFX itself only needs the
    /// legacy paks, this is the one place a full IoStore mount is worth it. 1.0.3: the world's
    /// shared mount (`world::direct::shared_provider`), not a second copy of its indices (~65 MB).
    provider: Option<std::sync::Arc<Provider>>,
    /// Material-name index for floor physical materials (built at load, ~40 ms; see `physmat`).
    names: Option<hlassets::physmat::NameIndex>,
    backend: Mutex<Option<Backend>>,
    one_shots: Mutex<Vec<OneShot>>,
    loops: Mutex<HashMap<&'static str, Loop>>,
    bank_errors: Mutex<HashMap<&'static str, ()>>,
    /// Media ids the install does not hold (warned once, then skipped).
    bad_media: Mutex<std::collections::HashSet<u32>>,
    /// `SfxTarget::Named` -> event id per (bank, keyword, name): `find_event` scans every package
    /// name for the keyword, far too slow to repeat per sound.
    named: Mutex<HashMap<(&'static str, &'static str, &'static str), Option<u32>>>,
    /// Attenuation / instance-limit data per (bank, first media id).
    atten: Mutex<HashMap<(&'static str, u32), Arc<Atten>>>,
    /// The playback limit learned for each voice bucket (the bank's, clamped), so the main thread
    /// can tell a full bucket before queueing ([`SfxInner::bucket_full`]).
    caps: Mutex<HashMap<VoiceKey, usize>>,
    /// Voice bookkeeping since the last report ([`prune`] logs them).
    stats: Stats,
    /// Delayed Wwise `Stop` actions ([`prune`] applies them when due).
    pending_stops: Mutex<Vec<PendingStop>>,
    /// Wwise's global states (HL's `Season`, set by [`weatherbed`]): every resolve sees them,
    /// an event's own states win.
    global_states: Mutex<Vec<(u32, u32)>>,
    /// HL's layered 2D beds ([`beds`]), by key.
    beds: Mutex<HashMap<&'static str, beds::Slot>>,
    /// rc93: the background bank loader ([`SfxInner::bank_now`], `OPENHL_SFX_BANK_ASYNC`) and the
    /// jobs it has queued (so each is asked for once).
    bank_loads: std::sync::OnceLock<Mutex<mpsc::Sender<BankJob>>>,
    bank_pending: Mutex<std::collections::HashSet<String>>,
    /// Banks the loader could not read (not asked for again).
    bank_failed: Mutex<std::collections::HashSet<&'static str>>,
}

/// One background load for the main thread ([`SfxInner::bank_now`], [`SfxInner::loop_ready`]).
enum BankJob {
    /// Read and parse a bank into the cache.
    Bank(&'static str),
    /// A loop's bank, its resolve and its media's `.wem` -> Ogg conversion.
    Loop(&'static str, SfxTarget),
}

/// The bank loader thread: runs [`BankJob`]s off the main thread, then clears their pending mark.
fn bank_loader(sfx: &SfxInner, rx: &mpsc::Receiver<BankJob>) {
    while let Ok(job) = rx.recv() {
        let key = match &job {
            BankJob::Bank(b) => {
                if sfx.cache.bank(b).is_err() {
                    sfx.bank_failed.lock().unwrap().insert(b);
                }
                format!("bank:{b}")
            }
            BankJob::Loop(b, t) => {
                if let Some((loaded, media, _)) = sfx.resolve(b, t, &[]) {
                    let _ = sfx.ogg_for(&loaded, &media);
                }
                format!("loop:{b}:{t:?}")
            }
        };
        sfx.bank_pending.lock().unwrap().remove(&key);
    }
}

#[derive(Default)]
struct Stats {
    started: AtomicU32,
    stale: AtomicU32,
    culled: AtomicU32,
    evicted: AtomicU32,
    refused: AtomicU32,
    occluded: AtomicU32,
}

#[derive(Resource, Clone, Debug)]
pub struct SfxSettings {
    pub volume_db: f32,
    pub muted: bool,
}

impl Default for SfxSettings {
    fn default() -> Self {
        Self { volume_db: std::env::var("OPENHL_SFX_VOLUME_DB").ok().and_then(|v| v.parse().ok()).unwrap_or(-6.0), muted: std::env::var_os("OPENHL_SFX_MUTE").is_some() }
    }
}

/// Every one-shot voice at once (each may stream up to 4 layered files).
pub const MAX_LIVE: usize = 40;
/// Instances of one event at once when its bank sets no `u16MaxNumInstance`.
pub const DEFAULT_MAX_PER_EVENT: usize = 6;
/// Hard ceiling on a bank's own instance limit (a mixer-wide "32" would defeat [`MAX_LIVE`]).
pub const MAX_PER_EVENT_CAP: usize = 12;
/// A queued one-shot older than this when the worker gets to it is dropped, not played late.
pub const STALE_S: f32 = 0.25;
/// Attenuated below this at the listener, a one-shot is not started at all (a virtual voice).
pub const CULL_DB: f32 = -48.0;
/// At a playback limit, a live voice younger than this is not stopped for a newcomer of similar
/// level: its onset (the part of a footstep / door you actually hear) gets to play.
pub const EVICT_AFTER_S: f32 = 0.2;
/// A newcomer this much louder at the listener than the quietest live voice displaces it even
/// when that one is still fresh.
pub const LOUDER_DB: f32 = 3.0;
/// Level lost behind world geometry, and the low-pass that goes with it.
pub const OCCLUDED_DB: f32 = -9.0;
pub const OCCLUDED_CUTOFF_HZ: f64 = 1100.0;
/// How often [`prune`] reports voice statistics (only when something was dropped/culled/evicted).
const REPORT_EVERY_S: f32 = 30.0;

/// Stand-in distance curve when a bank's node carries no attenuation (UI-less world sounds from
/// small per-prop banks): full to 2 m, then -6 dB per doubling (inverse-distance), so 32 m is
/// -24 dB and the [`CULL_DB`] cull lands at about 500 m — i.e. such sounds are always started
/// when queued, exactly like before, but at a sensible level.
pub fn default_falloff_db(dist_m: f32) -> f32 {
    if dist_m <= 2.0 {
        return 0.0;
    }
    -20.0 * (dist_m / 2.0).log10()
}

/// Wwise LPF (0 = open, 100 = closed) -> a one-pole low-pass cutoff (Hz). Wwise's own mapping
/// is logarithmic from ~20 kHz down to ~20 Hz; this follows that shape.
pub fn lpf_cutoff_hz(lpf: f32) -> f64 {
    let v = (lpf / 100.0).clamp(0.0, 1.0) as f64;
    20_000.0 * 10f64.powf(-3.0 * v)
}

pub struct SfxPlugin;

impl Plugin for SfxPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SfxSettings>()
            .init_resource::<areastate::AudioArea>()
            .add_message::<SfxEvent>()
            .add_message::<SfxStop>()
            // Object / UI edges post HL's music stingers (also registered by `audio::MusicPlugin`;
            // here so the writers are valid with --no-music).
            .add_message::<crate::audio::MusicStinger>()
            .add_systems(Startup, setup)
            .add_systems(Update, acoustics::drive)
            .add_systems(Update, acoustics::check_doorways.run_if(resource_exists::<avian3d::collider_tree::ColliderTrees>))
            .add_systems(
                Update,
                (
                    footsteps::footsteps,
                    objects::object_sounds,
                    areastate::drive,
                    ambience::ambience,
                    emitters::drive,
                    reverb::drive,
                    mounts::wind,
                    foley::mount_foley,
                    foley::creature_foley,
                    foley::swim_foley,
                    weatherbed::weather_bed,
                    ui::button_sounds,
                    ui::screen_sounds,
                    play_queued,
                    apply_stage_stops,
                    apply_bus,
                    update_listener,
                    prune,
                )
                    .chain(),
            );
    }
}

fn setup(mut commands: Commands) {
    if let Some(sfx) = open() {
        commands.insert_resource(sfx);
    }
}

/// The SFX state with its audio output and playback worker (`None`: no install).
pub fn open() -> Option<Sfx> {
    let install = match locate::find_install() {
        Ok(i) => i,
        Err(e) => {
            warn!("sfx: off ({e:#})");
            return None;
        }
    };
    let cache = match SfxCache::open(&install) {
        Ok(c) => c,
        Err(e) => {
            warn!("sfx: off ({e:#})");
            return None;
        }
    };
    let provider = crate::world::direct::shared_provider().map_err(|e| warn!("sfx: name recovery off ({e:#})")).ok();
    // The underwater low-pass sits on the main track, fully dry until the listener is submerged.
    let mut main_track = kira::track::MainTrackBuilder::new();
    let mut underwater = underwater_lpf_enabled().then(|| main_track.add_effect(FilterBuilder::new().mode(FilterMode::LowPass).cutoff(UNDERWATER_CUTOFF_HZ).mix(kira::Mix::DRY)));
    let backend = match AudioManager::<crate::audio::out::OutBackend>::new(AudioManagerSettings { capacities: Capacities { sub_track_capacity: 384, ..Default::default() }, main_track_builder: main_track, ..Default::default() }) {
        Ok(mut manager) => match {
            crate::audio::apply_test_volume(&mut manager);
            manager.add_listener(mint::Vector3 { x: 0.0, y: 0.0, z: 0.0 }, mint::Quaternion { v: mint::Vector3 { x: 0.0, y: 0.0, z: 0.0 }, s: 1.0 })
        } {
            Ok(listener) => {
                let listener_id = listener.id();
                // The SFX bus: every loop (ambience beds, placed emitters, rain, wind) plays under
                // it, so the Sound Effects slider and mute reach them ([`apply_bus`]).
                let main = manager.add_sub_track(TrackBuilder::new().sub_track_capacity(192)).ok();
                let reverb = reverb::build_send(&mut manager);
                main.map(|main| Backend { manager, listener, listener_id, listener_pos: Vec3::ZERO, main, reverb, underwater: underwater.take() })
            }
            Err(e) => {
                warn!("sfx: no spatial listener ({e}); SFX will be silent");
                None
            }
        },
        Err(e) => {
            warn!("sfx: no audio output ({e}); SFX will be silent");
            None
        }
    };
    info!("sfx: on ({} legacy paks indexed), audio {}", install.root.display(), if backend.is_some() { "on" } else { "off" });
    let names = provider.as_deref().map(hlassets::physmat::NameIndex::build);
    let inner = Arc::new(SfxInner {
        cache,
        provider,
        names,
        backend: Mutex::new(backend),
        one_shots: Mutex::new(vec![]),
        loops: Mutex::new(HashMap::new()),
        bank_errors: Mutex::new(HashMap::new()),
        bad_media: Mutex::new(Default::default()),
        named: Mutex::new(HashMap::new()),
        atten: Mutex::new(HashMap::new()),
        caps: Mutex::new(HashMap::new()),
        stats: Stats::default(),
        pending_stops: Mutex::new(vec![]),
        global_states: Mutex::new(vec![]),
        beds: Mutex::new(HashMap::new()),
        bank_loads: std::sync::OnceLock::new(),
        bank_pending: Mutex::new(Default::default()),
        bank_failed: Mutex::new(Default::default()),
    });
    if emitters::bank_async_enabled() {
        let (btx, brx) = mpsc::channel::<BankJob>();
        let shared = inner.clone();
        if std::thread::Builder::new().name("openhl-sfx-banks".into()).spawn(move || bank_loader(&shared, &brx)).is_ok() {
            let _ = inner.bank_loads.set(Mutex::new(btx));
            // Banks every session needs at once (the footsteps' first stride took 61 ms parsing
            // `footsteps_akb` on the main thread in the perf trace).
            inner.bank_now(rules::FOOTSTEP_BANK);
        }
    }
    let (tx, rx) = mpsc::channel::<Job>();
    let shared = inner.clone();
    // Ends when the resource (the sender) is dropped.
    if let Err(e) = std::thread::Builder::new().name("openhl-sfx".into()).spawn(move || worker(&shared, &rx)) {
        warn!("sfx: no playback thread ({e}); one-shots are silent");
    }
    Some(Sfx { inner, jobs: Mutex::new(tx) })
}

/// `OPENHL_SFX_UNDERWATER_LPF=0`: no low-pass on the SFX while the camera is under water.
pub fn underwater_lpf_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_UNDERWATER_LPF").is_ok_and(|v| v.trim() == "0"))
}

/// The submerged listener's low-pass cutoff. HL's own value lives in its mixer (Init.bnk bus
/// effects, not decoded here): no state group or RTPC on any sound bank's nodes matches an
/// underwater name, so this is our setting, in the range of the occlusion filter.
pub const UNDERWATER_CUTOFF_HZ: f64 = 500.0;

impl SfxInner {
    /// A content-pack sound (docs/design/content-packs.md §5.4): client-decoded PCM on its own
    /// spatial track under the SFX bus (so the Sound Effects slider and mute apply), never the UI
    /// bus. `pos: None` plays it for the player (no panning, no distance fade). The caller keeps
    /// the track alive and moves it.
    pub fn play_pack(&self, data: kira::sound::static_sound::StaticSoundData, pos: Option<Vec3>, volume_db: f32, max_distance: f32) -> Option<(SpatialTrackHandle, kira::sound::static_sound::StaticSoundHandle)> {
        let mut backend = self.backend.lock().ok()?;
        let b = backend.as_mut()?;
        let at = pos.unwrap_or(b.listener_pos);
        let tb = SpatialTrackBuilder::new()
            .volume(Decibels(volume_db))
            .distances((1.0, max_distance.max(1.5)))
            .attenuation_function(pos.map(|_| Easing::Linear))
            .spatialization_strength(if pos.is_some() { 0.8 } else { 0.0 });
        let listener = b.listener_id;
        let made = if bus_enabled() { b.main.add_spatial_sub_track(listener, to_mint(at), tb) } else { b.manager.add_spatial_sub_track(listener, to_mint(at), tb) };
        let mut track = made.ok()?;
        let handle = track.play(data).ok()?;
        Some((track, handle))
    }

    /// Where the listener is (pack sounds played for the player follow it).
    pub fn listener_pos(&self) -> Option<Vec3> {
        self.backend.lock().ok()?.as_ref().map(|b| b.listener_pos)
    }

    /// Moves a pack sound's track.
    pub fn move_pack(track: &mut SpatialTrackHandle, pos: Vec3) {
        track.set_position(to_mint(pos), Tween { duration: Duration::from_millis(30), ..Default::default() });
    }

    /// A bank for main-thread code that must not block (rc93): the cached bank, or `None` while
    /// the background loader reads and parses it (asked for on the first call). Without the loader
    /// (`OPENHL_SFX_BANK_ASYNC=0`) it loads here, as before.
    pub fn bank_now(&self, bank: &'static str) -> Option<Arc<hlassets::sfx::LoadedBank>> {
        let Some(tx) = self.bank_loads.get() else { return self.cache.bank(bank).ok() };
        if self.cache.bank_cached(bank) {
            return self.cache.bank(bank).ok();
        }
        if self.bank_failed.lock().unwrap().contains(bank) {
            return None;
        }
        let key = format!("bank:{bank}");
        if self.bank_pending.lock().unwrap().insert(key) {
            let _ = tx.lock().unwrap().send(BankJob::Bank(bank));
        }
        None
    }

    /// Whether `bank` is settled for the main thread: parsed, failed for good, or loaded here
    /// (no loader). Asks the loader for it otherwise.
    pub fn bank_settled(&self, bank: &'static str) -> bool {
        self.bank_now(bank).is_some() || self.bank_failed.lock().unwrap().contains(bank) || self.bank_loads.get().is_none()
    }

    /// Whether a loop's bank is parsed and its media converted (so [`set_loop`] starts it without
    /// blocking); if not, the background loader is asked to get it ready. Always true without it.
    fn loop_ready(&self, bank: &'static str, target: &SfxTarget) -> bool {
        let Some(tx) = self.bank_loads.get() else { return true };
        let ready = self.cache.bank_cached(bank) && self.resolve(bank, target, &[]).is_some_and(|(loaded, media, _)| media.first().is_none_or(|m| self.cache.ogg_cached(&loaded, *m)));
        if !ready {
            let key = format!("loop:{bank}:{target:?}");
            if self.bank_pending.lock().unwrap().insert(key) {
                let _ = tx.lock().unwrap().send(BankJob::Loop(bank, *target));
            }
        }
        ready
    }

    /// Sets a Wwise global state (group, value) for every later resolve (`value` replaces the
    /// group's previous one).
    pub fn set_global_state(&self, group: u32, value: u32) {
        let mut g = self.global_states.lock().unwrap();
        g.retain(|(k, _)| *k != group);
        g.push((group, value));
    }

    /// The listener went under (or came up): the main track's low-pass fades in (out).
    pub fn set_underwater(&self, on: bool) {
        let mut backend = self.backend.lock().unwrap();
        if let Some(f) = backend.as_mut().and_then(|b| b.underwater.as_mut()) {
            f.set_mix(if on { kira::Mix::WET } else { kira::Mix::DRY }, Tween { duration: Duration::from_millis(if on { 250 } else { 600 }), ..Default::default() });
        }
    }

    /// Resolves `target` inside `bank` to media ids (applying `states` at switches, picking the
    /// first candidate's weighted entry at random-sequence containers — a fixed `pick` would
    /// never vary; `fastrand`-free so this crate stays dependency-light). Also returns the root
    /// object id the media came from (the event or container), the instance-limit bucket.
    fn resolve(&self, bank: &'static str, target: &SfxTarget, states: &[(u32, u32)]) -> Option<(std::sync::Arc<hlassets::sfx::LoadedBank>, Vec<u32>, u32)> {
        let loaded = match self.cache.bank(bank) {
            Ok(b) => b,
            Err(e) => {
                if self.bank_errors.lock().unwrap().insert(bank, ()).is_none() {
                    warn!("sfx: bank {bank:?} unavailable ({e:#})");
                }
                return None;
            }
        };
        let mut all: HashMap<u32, u32> = self.global_states.lock().unwrap().iter().copied().collect();
        all.extend(states.iter().copied());
        let states = all;
        let mut seed = pick_seed();
        let mut pick = |len: usize| pick_index(&mut seed, len);
        if let SfxTarget::Dialogue(event) = target {
            // `a|b`: the first event this speaker has a line for (not every bank voices every
            // reaction; HL's grunts are the universal fallback).
            let media = event.split('|').find_map(|e| self.cache.dialogue_media(&loaded, e, &mut pick));
            if media.is_none() {
                warn!("sfx: no line of dialogue event {event:?} in bank {bank:?}");
            }
            let key = rules::fnv(event);
            return media.map(|m| (loaded, m, key));
        }
        let id = match target {
            SfxTarget::Dialogue(_) => return None,
            SfxTarget::Id(id) => *id,
            SfxTarget::FirstEvent => rules::first_event(&loaded.bank)?,
            SfxTarget::Named { keyword, name } => {
                let Some(provider) = &self.provider else { return None };
                let key = (bank, *keyword, *name);
                let known = self.named.lock().unwrap().get(&key).copied();
                let found = match known {
                    Some(found) => found,
                    None => {
                        let found = self.cache.find_event(&loaded, provider, keyword, name);
                        if found.is_none() {
                            warn!("sfx: no event named {name:?} in bank {bank:?} (keyword {keyword:?})");
                        }
                        self.named.lock().unwrap().insert(key, found);
                        found
                    }
                };
                found?
            }
        };
        let media = if matches!(loaded.bank.objects.get(&id), Some(hlassets::wwise::Obj::Event(_))) {
            loaded.event_media(id, &states, &mut pick)
        } else {
            loaded.resolve_media(id, &states, &mut pick)
        };
        if media.is_empty() {
            return None;
        }
        Some((loaded, media, id))
    }

    /// Where a looping `media` loops (rc86): the `.wem`'s own loop points, as Wwise plays them
    /// (lead-in once, then start..end), else the whole file. Call after [`Self::ogg_for`].
    pub(crate) fn loop_of(&self, media: u32) -> kira::sound::Region {
        match self.cache.loop_region(media) {
            Some((s, e)) => (s..e).into(),
            None => (..).into(),
        }
    }

    fn ogg_for(&self, loaded: &hlassets::sfx::LoadedBank, media: &[u32]) -> Option<PathBuf> {
        let id = *media.first()?;
        if self.bad_media.lock().unwrap().contains(&id) {
            return None;
        }
        match self.cache.ogg_path(loaded, id) {
            Ok(p) => Some(p),
            Err(e) => {
                // A media the install lacks (e.g. `ambience_bats_akb`'s 151516953): once, not every retry.
                if self.bad_media.lock().unwrap().insert(id) {
                    warn!("sfx: media {id}: {e:#}");
                }
                None
            }
        }
    }

    /// The bank's own distance/instance rules for the `Sound` that plays `media` (walking up its
    /// actor-mixer chain), cached per bank + media.
    fn atten_for(&self, bank: &'static str, loaded: &hlassets::sfx::LoadedBank, media: u32) -> Arc<Atten> {
        if let Some(a) = self.atten.lock().unwrap().get(&(bank, media)) {
            return a.clone();
        }
        let b = &loaded.bank;
        let a = match b.sound_for_media(media) {
            Some(sound) => Atten { att: b.attenuation_of(sound).cloned(), max_instances: b.max_instances_of(sound) },
            None => Atten { att: None, max_instances: None },
        };
        let a = Arc::new(a);
        self.atten.lock().unwrap().insert((bank, media), a.clone());
        a
    }

    /// Stops (fading over `fade_ms`) every live voice `hit` picks.
    fn stop_where(&self, fade_ms: u32, hit: impl Fn(&OneShot) -> bool) -> usize {
        let mut shots = self.one_shots.lock().unwrap();
        let now = Instant::now();
        let fade = Duration::from_millis(fade_ms.max(10) as u64);
        let mut n = 0;
        for v in shots.iter_mut().filter(|v| !v.handles.is_empty() && hit(v)) {
            for h in &mut v.handles {
                h.stop(Tween { duration: fade, ..Default::default() });
            }
            v.handles.clear();
            v.until = now + fade + Duration::from_millis(80);
            n += 1;
        }
        n
    }

    /// A Wwise `Stop` action on `target` (see [`stop_hits`]).
    fn wwise_stop(&self, target: u32, scope: Option<Option<u64>>, fade_ms: u32) -> usize {
        self.stop_where(fade_ms, |v| stop_hits(&v.nodes, v.obj, target, scope))
    }

    /// Whether a new voice in `key`'s bucket would be refused by its playback limit right now
    /// (the bank's limit once learned by a first play, else [`DEFAULT_MAX_PER_EVENT`]) or by
    /// [`MAX_LIVE`]: lets a source (footsteps) not even queue steps that can only displace one
    /// another. A fresh-sounding newcomer may still be admitted by `admit` (it is louder, or the
    /// bucket's oldest voice has played its onset), so this is a hint, not the decision.
    pub fn bucket_full(&self, key: VoiceKey) -> bool {
        let cap = self.caps.lock().unwrap().get(&key).copied().unwrap_or(DEFAULT_MAX_PER_EVENT);
        let shots = self.one_shots.lock().unwrap();
        let live: Vec<(VoiceKey, bool)> = shots.iter().map(|s| (s.key, s.handles.is_empty())).collect();
        bucket_full_in(&live, key, cap)
    }
}

/// [`SfxInner::bucket_full`]'s rule over `(bucket, fading-out)` pairs: voices already stopped
/// (fading) do not count.
pub fn bucket_full_in(live: &[(VoiceKey, bool)], key: VoiceKey, cap: usize) -> bool {
    let playing = live.iter().filter(|(_, fading)| !fading);
    let total = playing.clone().count();
    total >= MAX_LIVE || playing.filter(|(k, _)| *k == key).count() >= cap
}

/// A fresh seed per resolve: the clock (Windows' 100 ns ticks) plus a counter, so two sounds in
/// one tick still differ.
fn pick_seed() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    t ^ N.fetch_add(0x9E37_79B9_7F4A_7C15, std::sync::atomic::Ordering::Relaxed)
}

/// splitmix64 step, index in `0..len`. The old LCG returned `seed % len` from a seed that was
/// always a multiple of 100 (Windows clock): for many container sizes that is the same index
/// every time (polish-20: one goblin grunt line, always).
fn pick_index(seed: &mut u64, len: usize) -> usize {
    *seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z % len.max(1) as u64) as usize
}

fn to_mint(v: Vec3) -> mint::Vector3<f32> {
    mint::Vector3 { x: v.x, y: v.y, z: v.z }
}

/// Whether world geometry blocks the straight line from the listener to a source. The ray starts
/// clear of the camera and stops short of the source so neither end's own collider counts;
/// bodies and sensors are excluded by entity. Nothing within 2 m is ever occluded.
pub(crate) fn occluded(spatial: &SpatialQuery, filter: &SpatialQueryFilter, listener: Vec3, source: Vec3) -> bool {
    let d = source - listener;
    let len = d.length();
    if len < 2.0 {
        return false;
    }
    let Ok(dir) = Dir3::new(d) else { return false };
    let start = listener + dir * 0.4;
    let reach = (len - 0.9).max(0.1);
    spatial.cast_ray(start, dir, reach, true, filter).is_some()
}

/// One-shots: footsteps, door/chest open-close, spell cast/impact, UI clicks. Only queues them
/// (with the listener distance and a one-ray occlusion check): [`worker`] resolves and plays
/// them off the main thread.
fn play_queued(
    sfx: Option<Res<Sfx>>,
    settings: Res<SfxSettings>,
    mut events: MessageReader<SfxEvent>,
    spatial: SpatialQuery,
    bodies: Query<Entity, (With<shared::Locomotion>, Without<ChildOf>)>,
    sensors: Query<Entity, With<Sensor>>,
) {
    let Some(sfx) = sfx else {
        events.clear();
        return;
    };
    if events.is_empty() {
        return;
    }
    // `OPENHL_SFX_LOG=1`: one line per event — resolved, decoded, voice started (or why not).
    // Audible output can't be checked from here (the PC's own mixer may be muted).
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let log = *LOG.get_or_init(|| std::env::var("OPENHL_SFX_LOG").is_ok_and(|v| v == "1"));
    let listener = sfx.backend.lock().unwrap().as_ref().map(|b| b.listener_pos);
    let mut filter: Option<SpatialQueryFilter> = None;
    let jobs = sfx.jobs.lock().unwrap();
    let queued = Instant::now();
    for ev in events.read() {
        let (dist_m, occ, heard) = match (ev.pos, listener) {
            (Some(p), Some(l)) => {
                let dist = p.distance(l);
                // rc109: between rooms, HL's rooms and portals decide; the one-ray test stays for
                // what stands in the way inside one room (Wwise's obstruction).
                let mut heard = acoustics::hear(l, p);
                let f = filter.get_or_insert_with(|| SpatialQueryFilter::from_excluded_entities(bodies.iter().chain(sensors.iter())).with_mask(LayerMask(!crate::net::creature_proxy::PROXY_LAYER) & crate::world::colliders::WITHOUT_BLOCKERS));
                // rc110: behind a wall to the rooms but in plain view: heard directly.
                if heard.is_some_and(|h| acoustics::in_plain_view(&h, l, p, || !occluded(&spatial, f, l, p))) {
                    heard = heard.map(|h| h.seen(p, dist));
                }
                let occ = heard.is_none_or(|h| h.route == acoustics::Route::Direct) && occluded(&spatial, f, l, p);
                (Some(dist), occ, heard)
            }
            (Some(_), None) => (None, false, None),
            (None, _) => (None, false, None),
        };
        // A dead worker (spawn failed) drops the job: silent, as with no audio device.
        let _ = jobs.send(Job { ev: ev.clone(), queued, dist_m, occluded: occ, heard, volume_db: settings.volume_db, muted: settings.muted, log });
    }
}

/// The playback thread: resolve, decode and open each one-shot without the backend lock, then
/// take it only to add the spatial track and start the voice.
fn worker(sfx: &SfxInner, rx: &mpsc::Receiver<Job>) {
    while let Ok(job) = rx.recv() {
        play_one(sfx, &job);
    }
}

/// The playback-limit decision for a new voice in `key`'s bucket at `level_db`, over the voices
/// playing now. Under both limits: start. At the bucket's limit (`per_event_cap`) the candidates
/// are that bucket's voices; else at [`MAX_LIVE`] every voice is one. Among them: the oldest goes
/// if it has played for [`EVICT_AFTER_S`] (Wwise's "discard oldest", once its onset was heard);
/// else the quietest goes if the newcomer is [`LOUDER_DB`] louder (distance priority); else the
/// newcomer is refused. So a fresh voice is never cut for one just like it.
pub fn admit(live: &[LiveVoice], key: VoiceKey, per_event_cap: usize, level_db: f32, now: Instant) -> Admit {
    let same: Vec<usize> = live.iter().enumerate().filter(|(_, v)| v.key == key).map(|(i, _)| i).collect();
    let cands: Vec<usize> = if same.len() >= per_event_cap {
        same
    } else if live.len() >= MAX_LIVE {
        (0..live.len()).collect()
    } else {
        return Admit::Start;
    };
    let Some(&oldest) = cands.iter().min_by_key(|&&i| live[i].started) else { return Admit::Start };
    if now.saturating_duration_since(live[oldest].started).as_secs_f32() >= EVICT_AFTER_S {
        return Admit::Evict(oldest);
    }
    let quietest = cands.iter().copied().min_by(|&a, &b| live[a].level_db.total_cmp(&live[b].level_db)).unwrap_or(oldest);
    if level_db >= live[quietest].level_db + LOUDER_DB {
        return Admit::Evict(quietest);
    }
    Admit::Refuse
}

/// [`SfxStop`]s: stop the matching live voices at once.
fn apply_stage_stops(sfx: Option<Res<Sfx>>, mut stops: MessageReader<SfxStop>) {
    let Some(sfx) = sfx else {
        stops.clear();
        return;
    };
    for st in stops.read() {
        sfx.stop_where(st.fade_ms, |v| stage_stop_hits(st, v.obj, v.event, v.looping));
    }
}

/// An event on a Wwise game object, run as Wwise runs its action list: `Stop`s first act on the
/// voices already playing (delayed ones are queued for [`prune`]), then each `Play` starts its own
/// voice (delay, fade-in, loop). HL's spell banks depend on it: the cast stops the prep whoosh,
/// the impact stops the cast and the flight loop, Accio's 12 s reel loop runs until a hit or void
/// event stops it, the flight loop stops itself after 4 s. `false`: not an event with actions.
fn play_event_actions(sfx: &SfxInner, job: &Job) -> bool {
    let ev = &job.ev;
    let (SfxTarget::Id(id), Some(obj)) = (ev.target, ev.obj) else { return false };
    let Ok(loaded) = sfx.cache.bank(ev.bank) else { return false };
    let actions: Vec<hlassets::wwise::EventAction> = loaded.bank.event_actions(id).into_iter().cloned().collect();
    if actions.is_empty() {
        return false;
    }
    let now = Instant::now();
    for a in actions.iter().filter(|a| a.is_stop()) {
        let scope = a.on_own_object().then_some(Some(obj));
        if a.delay_ms() == 0 {
            let n = sfx.wwise_stop(a.target, scope, a.transition_ms());
            if job.log && n > 0 {
                info!("sfx log: {} event {id}: Stop {} stopped {n} voice(s), {} ms fade", ev.bank, a.target, a.transition_ms());
            }
        } else {
            sfx.pending_stops.lock().unwrap().push(PendingStop { due: now + Duration::from_millis(a.delay_ms() as u64), target: a.target, scope, fade_ms: a.transition_ms() });
        }
    }
    if job.queued.elapsed().as_secs_f32() > STALE_S {
        sfx.stats.stale.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let states: HashMap<u32, u32> = ev.states.iter().copied().collect();
    let mut seed = pick_seed();
    let mut pick = |len: usize| pick_index(&mut seed, len);
    for a in actions.iter().filter(|a| a.is_play()) {
        let media = loaded.resolve_media(a.target, &states, &mut pick);
        let Some(&m0) = media.first() else { continue };
        let b = &loaded.bank;
        let sound = b.sound_for_media(m0);
        let mut nodes = sound.map(|s| b.ancestry(s)).unwrap_or_default();
        if !nodes.contains(&a.target) {
            nodes.push(a.target);
        }
        let looping = sound.and_then(|s| b.sound_loop(s)).is_some();
        let opts = VoiceOpts { delay_ms: a.delay_ms(), fade_in_ms: a.transition_ms(), nodes, looping, event: id, layers: true, slowest_rate: 1.0 };
        start_voice(sfx, job, &loaded, &media, a.target, opts);
    }
    true
}

fn play_one(sfx: &SfxInner, job: &Job) {
    if job.ev.obj.is_some() && wwise_actions_enabled() && play_event_actions(sfx, job) {
        return;
    }
    let (ev, log) = (&job.ev, job.log);
    if job.queued.elapsed().as_secs_f32() > STALE_S {
        sfx.stats.stale.fetch_add(1, Ordering::Relaxed);
        if log {
            info!("sfx log: {} {:?}: stale ({} ms in the queue), dropped", ev.bank, ev.target, job.queued.elapsed().as_millis());
        }
        return;
    }
    let Some((loaded, media, root)) = sfx.resolve(ev.bank, &ev.target, &ev.states) else {
        if log {
            info!("sfx log: {} {:?}: event not resolved", ev.bank, ev.target);
        }
        return;
    };
    start_voice(sfx, job, &loaded, &media, root, VoiceOpts::default());
}

/// Admits, decodes and starts one voice of `media` (bucket `root`).
fn start_voice(sfx: &SfxInner, job: &Job, loaded: &hlassets::sfx::LoadedBank, media: &[u32], root: u32, mut opts: VoiceOpts) {
    let (ev, log) = (&job.ev, job.log);
    let key: VoiceKey = (ev.bank, root);
    // Distance: the bank's curve (or the stand-in) at the listener distance; too quiet = never started.
    let atten = sfx.atten_for(ev.bank, loaded, media[0]);
    let (dist_db, lpf) = match job.dist_m {
        Some(_) if ev.distance_applied => (0.0, 0.0),
        Some(d) => {
            // rc109: the distance the sound travels (round a corner through a doorway).
            let d = job.heard.map_or(d, |h| h.dist_m);
            let cm = d * 100.0;
            let db = atten.att.as_ref().and_then(|a| a.volume_db(cm)).unwrap_or_else(|| default_falloff_db(d));
            (db, atten.att.as_ref().and_then(|a| a.lpf_at(cm)).unwrap_or(0.0))
        }
        None => (0.0, 0.0),
    };
    // rc109: the room path's loss joins the one-ray occlusion (only tested in the listener's room).
    let occ_db = if job.occluded { OCCLUDED_DB } else { 0.0 } + job.heard.map_or(0.0, |h| h.gain_db);
    // Wwise's node properties per layer (the voice's sound + ancestors; a layer's own sound).
    let bank = &loaded.bank;
    let chain = |m: u32| -> Vec<u32> {
        let mut n = bank.sound_for_media(m).map(|s| bank.ancestry(s)).unwrap_or_default();
        if m == media[0] {
            let extra: Vec<u32> = opts.nodes.iter().copied().filter(|x| !n.contains(x)).collect();
            n.extend(extra);
        }
        n
    };
    let mut seed = pick_seed();
    let mixes: Vec<(u32, f32, f64)> = media.iter().take(4).map(|&m| {
        let (db, rate) = node_level_rate(bank, &chain(m), &mut seed);
        (m, db, rate)
    }).collect();
    let mix0_db = mixes.first().map_or(0.0, |m| m.1);
    let node_lpf = if wwise_props_enabled() { bank.mix_of(&chain(media[0])).lpf } else { 0.0 };
    let lpf = (lpf + node_lpf + job.heard.map_or(0.0, |h| h.lpf)).min(100.0);
    opts.slowest_rate = mixes.iter().map(|m| m.2).fold(1.0f64, f64::min);
    let level_db = dist_db + occ_db + ev.gain_db + mix0_db;
    if log && let Some(h) = &job.heard {
        info!("sfx log: {} {:?}: acoustics: {}", ev.bank, ev.target, acoustics::describe(h));
    }
    if level_db < CULL_DB {
        sfx.stats.culled.fetch_add(1, Ordering::Relaxed);
        if log {
            info!("sfx log: {} {:?}: culled ({:.1} dB at {:.1} m)", ev.bank, ev.target, dist_db + occ_db, job.dist_m.unwrap_or(0.0));
        }
        return;
    }
    // Wwise playback limits, decided before any decoding: refused voices cost nothing, and a
    // live voice is only stopped once its onset has played or for a clearly louder newcomer.
    let per_event = atten.max_instances.map_or(DEFAULT_MAX_PER_EVENT, |m| (m as usize).clamp(1, MAX_PER_EVENT_CAP));
    sfx.caps.lock().unwrap().insert(key, per_event);
    {
        let mut shots = sfx.one_shots.lock().unwrap();
        // Voices already stopped (fading out after an eviction) hold no slot.
        let playing: Vec<usize> = shots.iter().enumerate().filter(|(_, s)| !s.handles.is_empty()).map(|(i, _)| i).collect();
        let live: Vec<LiveVoice> = playing.iter().map(|&i| LiveVoice { key: shots[i].key, started: shots[i].started, level_db: shots[i].level_db }).collect();
        match admit(&live, key, per_event, level_db, Instant::now()) {
            Admit::Start => {}
            Admit::Evict(i) => {
                let mut old = shots.remove(playing[i]);
                for h in &mut old.handles {
                    h.stop(Tween { duration: Duration::from_millis(30), ..Default::default() });
                }
                // Keep the track alive just long enough for the fade.
                old.until = Instant::now() + Duration::from_millis(80);
                old.handles.clear();
                shots.push(old);
                sfx.stats.evicted.fetch_add(1, Ordering::Relaxed);
            }
            Admit::Refuse => {
                sfx.stats.refused.fetch_add(1, Ordering::Relaxed);
                if log {
                    info!("sfx log: {} {:?}: refused (instance limit {per_event}, {:.1} dB at {:.1} m)", ev.bank, ev.target, level_db, job.dist_m.unwrap_or(0.0));
                }
                return;
            }
        }
    }
    let Some(ogg) = sfx.ogg_for(loaded, media) else {
        if log {
            info!("sfx log: {} {:?}: media not decoded", ev.bank, ev.target);
        }
        return;
    };
    let mut oggs = vec![(ogg, media[0])];
    if ev.layered || opts.layers {
        for m in media.iter().skip(1).take(3) {
            if let Some(o) = sfx.ogg_for(loaded, std::slice::from_ref(m)) {
                oggs.push((o, *m));
            }
        }
    }
    // Open the streams (file open + Ogg header parse) before taking the backend lock.
    let datas: Vec<(PathBuf, StreamingSoundData<FromFileError>)> = oggs
        .into_iter()
        .filter_map(|(o, m)| match StreamingSoundData::from_file(&o) {
            Ok(d) => {
                // Wwise's action delay / fade-in and the sound's own loop.
                let mut d = d;
                // Its node properties: pitch, and the layer's level relative to the track's.
                if let Some(&(_, db, rate)) = mixes.iter().find(|x| x.0 == m) {
                    if (rate - 1.0).abs() > 1e-4 {
                        d = d.playback_rate(kira::PlaybackRate(rate));
                    }
                    if (db - mix0_db).abs() > 0.01 {
                        d = d.volume(Decibels(db - mix0_db));
                    }
                }
                if opts.delay_ms > 0 {
                    d = d.start_time(kira::StartTime::Delayed(Duration::from_millis(opts.delay_ms as u64)));
                }
                if opts.fade_in_ms > 0 {
                    d = d.fade_in_tween(Some(Tween { duration: Duration::from_millis(opts.fade_in_ms as u64), ..Default::default() }));
                }
                if opts.looping {
                    d = d.loop_region(sfx.loop_of(m));
                }
                Some((o, d))
            }
            Err(e) => {
                warn!("sfx: cannot open {}: {e}", o.display());
                None
            }
        })
        .collect();
    let Some(first) = datas.first().map(|d| d.0.clone()) else { return };
    // The conversion above may have taken a while: a step that is now stale is not played late.
    if job.queued.elapsed().as_secs_f32() > STALE_S * 2.0 {
        sfx.stats.stale.fetch_add(1, Ordering::Relaxed);
        if log {
            info!("sfx log: {} {:?}: stale after decoding ({} ms), dropped", ev.bank, ev.target, job.queued.elapsed().as_millis());
        }
        return;
    }
    let mut backend = sfx.backend.lock().unwrap();
    let Some(b) = backend.as_mut() else {
        if log {
            info!("sfx log: {} {:?}: decoded {}, no audio device", ev.bank, ev.target, first.display());
        }
        return;
    };
    if log {
        info!(
            "sfx log: {} {:?}: voice started ({}) {:.1} dB at {:.1} m{}{}",
            ev.bank,
            ev.target,
            first.file_name().map(|f| f.to_string_lossy()).unwrap_or_default(),
            dist_db + occ_db + ev.gain_db,
            job.dist_m.unwrap_or(0.0),
            if job.occluded { " [occluded]" } else { "" },
            if job.muted { " [OPENHL_SFX_MUTE]" } else { "" }
        );
    }
    let vol = if job.muted { Decibels::SILENCE } else { Decibels(job.volume_db + ev.gain_db + dist_db + occ_db + mix0_db) };
    // UI sounds (no world position) play centered on the listener: no distance attenuation.
    // rc109: a sound from another room comes from the doorway it reaches us through.
    let pos = job.heard.filter(|_| ev.pos.is_some()).map(|h| h.apparent).or(ev.pos).unwrap_or(b.listener_pos);
    // kira's own fade is off: the bank's curve above is the attenuation. Panning stays.
    let mut tb = SpatialTrackBuilder::new().volume(vol).attenuation_function(None::<Easing>).spatialization_strength(0.8);
    if ev.pos.is_some()
        && let Some(rv) = &b.reverb
    {
        // Behind a wall the direct path is muffled and the room's reverb reaches the listener
        // less too (the source is in another room).
        // rc109: from another room, its reverb comes as weakened as its direct sound.
        let send_db = if job.occluded { -6.0 } else { 0.0 } + job.heard.map_or(0.0, |h| h.gain_db.max(-60.0));
        tb = tb.with_send(&rv.send, Decibels(send_db));
    }
    let cutoff = if job.occluded { OCCLUDED_CUTOFF_HZ.min(lpf_cutoff_hz(lpf)) } else { lpf_cutoff_hz(lpf) };
    if cutoff < 18_000.0 {
        tb = tb.with_effect(FilterBuilder::new().mode(FilterMode::LowPass).cutoff(cutoff));
    }
    if job.occluded {
        sfx.stats.occluded.fetch_add(1, Ordering::Relaxed);
    }
    let dest = match b.manager.add_spatial_sub_track(b.listener_id, to_mint(pos), tb) {
        Ok(t) => t,
        Err(e) => {
            warn!("sfx: no spatial track slots left ({e}); dropping a one-shot");
            return;
        }
    };
    drop(backend);
    sfx.stats.started.fetch_add(1, Ordering::Relaxed);
    play_on(dest, datas, key, level_db, ev.obj, opts, &mut sfx.one_shots.lock().unwrap());
}

fn play_on(mut track: SpatialTrackHandle, datas: Vec<(PathBuf, StreamingSoundData<FromFileError>)>, key: VoiceKey, level_db: f32, obj: Option<u64>, opts: VoiceOpts, out: &mut Vec<OneShot>) {
    let mut until = 0.0f32;
    let mut handles = vec![];
    for (ogg, data) in datas {
        // A looping voice lives until a Stop (or the cap); the delay comes before either.
        let rate = if opts.slowest_rate > 0.0 { opts.slowest_rate } else { 1.0 };
        let dur = if opts.looping { LOOP_CAP_S } else { data.duration().as_secs_f32() / rate as f32 } + opts.delay_ms as f32 / 1000.0;
        match track.play(data) {
            Ok(h) => {
                until = until.max(dur);
                handles.push(h);
            }
            Err(e) => warn!("sfx: cannot play {}: {e}", ogg.display()),
        }
    }
    if until > 0.0 {
        let now = Instant::now();
        // The lifetime runs from the actual start (not the queue time): a voice is never pruned
        // under a sound that only just began.
        out.push(OneShot { _track: track, handles, started: now, until: now + Duration::from_secs_f32(until + 0.25), key, level_db, obj, event: opts.event, nodes: opts.nodes, looping: opts.looping });
    }
}

/// Whether two loop requests play the same sound (only position / gain differ).
fn same_sound(a: &LoopWant, b: &LoopWant) -> bool {
    a.bank == b.bank && a.target == b.target
}

/// Starts/updates/stops a named loop (ambience bed, mount wind) to match `want` (`None` fades it
/// out). Cheap when nothing changed.
pub fn set_loop(sfx: &SfxInner, key: &'static str, want: Option<LoopWant>) {
    set_loop_heard(sfx, key, want, None);
}

/// [`set_loop`] for a placed loop heard through HL's rooms (rc109): with a `shape`, the loop's
/// track carries a low-pass and both it and the reverb send cross-fade to each new shape over
/// 300 ms (walking through a doorway never clicks).
pub fn set_loop_heard(sfx: &SfxInner, key: &'static str, want: Option<LoopWant>, shape: Option<LoopShape>) {
    let mut loops = sfx.loops.lock().unwrap();
    let mut backend = sfx.backend.lock().unwrap();
    let Some(b) = backend.as_mut() else { return };
    let fade = Tween { duration: std::time::Duration::from_millis(300), ..Default::default() };
    match want {
        None => {
            if let Some(mut l) = loops.remove(key) {
                l.handle.stop(Tween { duration: std::time::Duration::from_secs_f32(1.5), ..Default::default() });
            }
        }
        Some(want) => {
            if loops.get(key).is_some_and(|l| l.want == want && l.shape == shape) {
                return; // nothing changed
            }
            if let Some(l) = loops.get_mut(key)
                && same_sound(&l.want, &want)
                && l.shape != shape
                && let Some(s) = shape
            {
                if let Some(f) = l.filter.as_mut() {
                    f.set_cutoff(s.cutoff_hz, fade);
                }
                if let Some(rv) = &b.reverb {
                    let _ = l._track.set_send(&rv.send, Decibels(s.send_db), fade);
                }
                l.shape = shape;
            }
            // Same sound, new position or gain: update the playing loop in place. Before, any
            // change (the wind loop's `pos` follows the flyer every frame) stopped the loop and
            // opened a new spatial track plus a new streaming decoder of the OGG each frame, each
            // fading out for 1.5 s: dozens of decoders at once, growing with time in the air. That
            // saturated the CPU and slowed every system (WP-FL8, render-24 trace: `sfx::mounts::wind`
            // 34 ms per call, unrelated systems 10–30× slower per call).
            if let Some(l) = loops.get_mut(key)
                && same_sound(&l.want, &want)
            {
                if l.want.pos != want.pos {
                    // rc109: a jump (the sound now arriving through another doorway) glides.
                    let ms = if l.want.pos.distance(want.pos) > 1.0 { 300 } else { 50 };
                    l._track.set_position(to_mint(want.pos), Tween { duration: std::time::Duration::from_millis(ms), ..Default::default() });
                }
                if (l.want.gain_db - want.gain_db).abs() > 0.1 {
                    l.handle.set_volume(Decibels(want.gain_db), Tween { duration: std::time::Duration::from_millis(250), ..Default::default() });
                }
                l.want = want;
                return;
            }
            if let Some(mut l) = loops.remove(key) {
                l.handle.stop(Tween { duration: std::time::Duration::from_secs_f32(1.5), ..Default::default() });
            }
            // rc93: never parse a bank or convert media here; the next call starts it once ready.
            if !sfx.loop_ready(want.bank, &want.target) {
                return;
            }
            let Some((loaded, media, _)) = sfx.resolve(want.bank, &want.target, &[]) else { return };
            let Some(ogg) = sfx.ogg_for(&loaded, &media) else { return };
            let vol = Decibels(want.gain_db);
            // rc84: the track outlives its handle until the stopped loop has faded (kira unloads a
            // dropped track at once, which cut every loop's 1.5 s fade-out short).
            let mut tb = SpatialTrackBuilder::new().volume(vol).persist_until_sounds_finish(true);
            if !matches!(key, "wind" | "ambience")
                && let Some(rv) = &b.reverb
            {
                tb = tb.with_send(&rv.send, Decibels(shape.map_or(0.0, |s| s.send_db)));
            }
            let filter = shape.map(|s| tb.add_effect(FilterBuilder::new().mode(FilterMode::LowPass).cutoff(s.cutoff_hz)));
            let listener = b.listener_id;
            let made = if bus_enabled() { b.main.add_spatial_sub_track(listener, to_mint(want.pos), tb) } else { b.manager.add_spatial_sub_track(listener, to_mint(want.pos), tb) };
            let Ok(mut track) = made else { return };
            let region = sfx.loop_of(media[0]);
            match StreamingSoundData::from_file(&ogg).map(|d| d.loop_region(region)) {
                Ok(data) => match track.play(data) {
                    Ok(mut handle) => {
                        handle.set_volume(Decibels::SILENCE, Tween::default());
                        handle.set_volume(vol, Tween { duration: std::time::Duration::from_secs_f32(1.5), ..Default::default() });
                        loops.insert(key, Loop { want, _track: track, handle, filter, shape });
                    }
                    Err(e) => warn!("sfx: cannot loop {}: {e}", ogg.display()),
                },
                Err(e) => warn!("sfx: cannot open {}: {e}", ogg.display()),
            }
        }
    }
}

fn update_listener(sfx: Option<Res<Sfx>>, cams: Query<&GlobalTransform, With<Camera3d>>) {
    let Some(sfx) = sfx else { return };
    let Some(tf) = cams.iter().next() else { return };
    let mut backend = sfx.backend.lock().unwrap();
    let Some(b) = backend.as_mut() else { return };
    let (pos, rot) = (tf.translation(), tf.rotation());
    b.listener.set_position(to_mint(pos), Tween::default());
    b.listener.set_orientation(mint::Quaternion { v: mint::Vector3 { x: rot.x, y: rot.y, z: rot.z }, s: rot.w }, Tween::default());
    b.listener_pos = pos;
}

/// A `&'static str` for a bank / event name, leaked once per distinct name (callers that build a
/// want every frame must not leak a copy each time).
pub fn intern(s: &str) -> &'static str {
    static NAMES: std::sync::OnceLock<Mutex<std::collections::HashSet<&'static str>>> = std::sync::OnceLock::new();
    let mut set = NAMES.get_or_init(Default::default).lock().unwrap();
    if let Some(v) = set.get(s) {
        return v;
    }
    let v: &'static str = Box::leak(s.to_owned().into_boxed_str());
    set.insert(v);
    v
}

/// `OPENHL_SFX_BUS=0`: loops play straight on the manager again, outside the Sound Effects slider
/// and mute (before rc84 the ambience, emitters, rain and wind ignored both).
pub fn bus_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_BUS").is_ok_and(|v| v.trim() == "0"))
}

/// The bus level for the Sound Effects setting (one-shots carry it per voice already).
pub fn bus_db(settings: &SfxSettings) -> Decibels {
    if settings.muted { Decibels::SILENCE } else { Decibels(settings.volume_db) }
}

/// Keeps the SFX bus at the Sound Effects slider / mute.
fn apply_bus(sfx: Option<Res<Sfx>>, settings: Res<SfxSettings>, mut applied: Local<Option<(f32, bool)>>) {
    let Some(sfx) = sfx else { return };
    if !bus_enabled() || *applied == Some((settings.volume_db, settings.muted)) {
        return;
    }
    let mut backend = sfx.backend.lock().unwrap();
    let Some(b) = backend.as_mut() else { return };
    b.main.set_volume(bus_db(&settings), Tween { duration: Duration::from_millis(150), ..Default::default() });
    *applied = Some((settings.volume_db, settings.muted));
}

/// Drops finished one-shot tracks, and every [`REPORT_EVERY_S`] logs what the voice limits did.
fn prune(sfx: Option<Res<Sfx>>, time: Res<Time<Real>>, mut next_report: Local<f32>) {
    let Some(sfx) = sfx else { return };
    let now = Instant::now();
    // Delayed Wwise Stops that are due.
    let due: Vec<PendingStop> = {
        let mut p = sfx.pending_stops.lock().unwrap();
        let (due, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut *p).into_iter().partition(|s| s.due <= now);
        *p = keep;
        due
    };
    for st in due {
        sfx.wwise_stop(st.target, st.scope, st.fade_ms);
    }
    // A loop nothing stopped fades out at its cap instead of being cut.
    sfx.stop_where(300, |v| v.looping && v.until <= now + Duration::from_millis(400));
    sfx.one_shots.lock().unwrap().retain(|v| v.until > now);
    let t = time.elapsed_secs();
    if t < *next_report {
        return;
    }
    *next_report = t + REPORT_EVERY_S;
    let s = &sfx.stats;
    let (started, stale, culled, evicted, refused, occ) = (
        s.started.swap(0, Ordering::Relaxed),
        s.stale.swap(0, Ordering::Relaxed),
        s.culled.swap(0, Ordering::Relaxed),
        s.evicted.swap(0, Ordering::Relaxed),
        s.refused.swap(0, Ordering::Relaxed),
        s.occluded.swap(0, Ordering::Relaxed),
    );
    // Quiet windows (nothing started, nothing dropped) print nothing.
    if started + stale + culled + evicted + refused > 0 {
        info!("sfx: voices in the last {REPORT_EVERY_S:.0} s: {started} started ({occ} occluded), {stale} stale dropped, {culled} culled by distance, {evicted} evicted by instance limits, {refused} refused by instance limits");
    }
}

#[cfg(test)]
mod loop_tests {
    use super::*;

    /// Wwise node properties on a voice: a -5 dB / +330 cents chain plays 5 dB down and ~1.21x
    /// faster; nothing set (or no nodes) = unchanged.
    #[test]
    fn node_props_set_level_and_rate() {
        use hlassets::wwise::*;
        let base = |parent: u32, props: Vec<(u8, u32)>| NodeBase { parent, props, ..Default::default() };
        let mut objects = std::collections::HashMap::new();
        objects.insert(10, Obj::ActorMixer(ActorMixer { base: base(0, vec![(PROP_VOLUME, (-5.0f32).to_bits())]), children: vec![30] }));
        objects.insert(30, Obj::Sound(Sound { stream_type: 0, source_id: 7, base: base(10, vec![(PROP_PITCH, 330.0f32.to_bits())]) }));
        let bank = Bank { id: 1, version: 141, objects, didx: Default::default(), data: vec![], errors: vec![], census: Default::default() };
        let mut seed = 1;
        let (db, rate) = node_level_rate(&bank, &[30, 10], &mut seed);
        if wwise_props_enabled() {
            assert!((db + 5.0).abs() < 1e-4 && (rate - 2f64.powf(330.0 / 1200.0)).abs() < 1e-6, "{db} {rate}");
        }
        assert_eq!(node_level_rate(&bank, &[], &mut seed), (0.0, 1.0));
    }

    /// Wwise Stop scoping as HL's spell banks use it: the Stupefy cast's `Stop_E` of the prep whoosh
    /// container (358229208) stops it on every object; the flight loop's `Stop_E_O` only on its own.
    #[test]
    fn wwise_stops_match_ancestry_and_object() {
        let whoosh = [988099529u32, 358229208, 104353728, 203496283];
        assert!(stop_hits(&whoosh, Some(7), 358229208, None), "Stop_E on a parent container, any object");
        assert!(stop_hits(&whoosh, Some(7), 203496283, None), "a mixer above");
        assert!(!stop_hits(&whoosh, Some(7), 539622402, None), "another container");
        assert!(stop_hits(&whoosh, Some(7), 358229208, Some(Some(7))), "Stop_E_O on its own object");
        assert!(!stop_hits(&whoosh, Some(8), 358229208, Some(Some(7))), "Stop_E_O leaves other objects");
        // A stage deactivation: its own object's voices of the listed events; loops only if asked.
        let st = SfxStop { obj: 7, events: vec![2245697030], loops_only: true, fade_ms: 200 };
        assert!(stage_stop_hits(&st, Some(7), 2245697030, true));
        assert!(!stage_stop_hits(&st, Some(7), 2245697030, false), "a one-shot keeps its tail");
        assert!(!stage_stop_hits(&st, Some(8), 2245697030, true), "another caster's");
        assert!(!stage_stop_hits(&st, Some(7), 1, true), "another event");
        let any = SfxStop { obj: 7, events: vec![], loops_only: false, fade_ms: 0 };
        assert!(stage_stop_hits(&any, Some(7), 1, false));
        assert!(!stage_stop_hits(&any, None, 1, false));
    }

    /// `apply_stage_stops` runs next to the other sfx systems without a `Sfx` resource.
    #[test]
    fn apply_stage_stops_initialises_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<SfxStop>().add_systems(Update, apply_stage_stops);
        app.world_mut().write_message(SfxStop { obj: 1, events: vec![], loops_only: false, fade_ms: 0 });
        app.update();
    }

    /// WP-FL8: a moving or fading loop is the same sound (updated in place, never re-opened).
    #[test]
    fn position_and_gain_changes_keep_the_loop() {
        let a = LoopWant { bank: "B", target: SfxTarget::FirstEvent, gain_db: -20.0, pos: Vec3::ZERO };
        let moved = LoopWant { gain_db: -12.0, pos: Vec3::new(5.0, 90.0, -3.0), ..a.clone() };
        assert!(same_sound(&a, &moved));
        let other = LoopWant { bank: "C", ..a.clone() };
        assert!(!same_sound(&a, &other));
    }

    /// Seeds that are multiples of 100 (Windows clock ticks) still spread over every index.
    #[test]
    fn picks_vary() {
        for len in [2usize, 3, 4, 6, 18] {
            let mut seen = std::collections::HashSet::new();
            for k in 0..200u64 {
                let mut s = k * 100;
                seen.insert(pick_index(&mut s, len));
            }
            assert_eq!(seen.len(), len, "len {len}");
        }
    }

    /// B0001: the queueing system (with its physics ray) and the listener / prune systems
    /// initialise together in a world with the physics plugins.
    #[test]
    fn systems_initialise() {
        use bevy::ecs::system::IntoSystem;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, avian3d::prelude::PhysicsPlugins::default()));
        app.init_asset::<Mesh>();
        app.init_resource::<SfxSettings>();
        app.init_resource::<Messages<SfxEvent>>();
        app.finish();
        app.cleanup();
        let w = app.world_mut();
        let mut s = IntoSystem::into_system(play_queued);
        s.initialize(w);
        let mut s = IntoSystem::into_system(update_listener);
        s.initialize(w);
        let mut s = IntoSystem::into_system(prune);
        s.initialize(w);
    }
}

#[cfg(test)]
mod voice_tests {
    use super::*;
    use hlassets::wwise::CurvePoint;

    /// The stand-in falloff is inverse-distance from 2 m and never culls anything closer than 500 m.
    #[test]
    fn default_falloff_shape() {
        assert_eq!(default_falloff_db(0.5), 0.0);
        assert_eq!(default_falloff_db(2.0), 0.0);
        assert!((default_falloff_db(4.0) + 6.02).abs() < 0.05);
        assert!((default_falloff_db(32.0) + 24.08).abs() < 0.05);
        assert!(default_falloff_db(400.0) > CULL_DB);
        assert!(default_falloff_db(600.0) < CULL_DB);
        for d in [1.0f32, 3.0, 10.0, 50.0, 200.0] {
            assert!(default_falloff_db(d) >= default_falloff_db(d * 1.5));
        }
    }

    /// Wwise LPF 0 is open, 100 is closed, monotone between.
    #[test]
    fn lpf_mapping() {
        assert!(lpf_cutoff_hz(0.0) >= 19_999.0);
        assert!(lpf_cutoff_hz(100.0) < 30.0);
        let mid = lpf_cutoff_hz(50.0);
        assert!(mid > 300.0 && mid < 1200.0, "{mid}");
        assert!(lpf_cutoff_hz(20.0) > lpf_cutoff_hz(60.0));
    }

    /// Instance limits (render-132 part 3): below the limits a voice starts; at the bucket's
    /// limit the oldest goes only once it has played its onset, a clearly louder newcomer
    /// displaces the quietest, and otherwise the newcomer is refused — never start-then-evict.
    #[test]
    fn admission_never_cuts_a_fresh_voice_for_one_like_it() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let v = |key: VoiceKey, ms: u64, level_db: f32| LiveVoice { key, started: at(ms), level_db };
        let steps: VoiceKey = ("footsteps_akb", 1);
        let door: VoiceKey = ("door_akb", 2);
        // Three fresh footsteps (30-80 ms old) at -10 dB, cap 3, a similar one arrives: refused.
        let live = vec![v(steps, 40, -10.0), v(door, 0, -4.0), v(steps, 30, -10.0), v(steps, 80, -12.0)];
        let now = at(110);
        assert_eq!(admit(&live, steps, 3, -11.0, now), Admit::Refuse);
        // Cap 4: room for it.
        assert_eq!(admit(&live, steps, 4, -11.0, now), Admit::Start);
        // Another event under its own cap: room.
        assert_eq!(admit(&live, door, 6, -30.0, now), Admit::Start);
        // A clearly louder step (3 dB over the quietest) displaces the quietest (index 3), not the oldest.
        assert_eq!(admit(&live, steps, 3, -8.5, now), Admit::Evict(3));
        assert_eq!(admit(&live, steps, 3, -9.5, now), Admit::Refuse, "2.5 dB louder is not clearly louder");
        // Once the oldest step (index 2, 30 ms) has played EVICT_AFTER_S it goes for any newcomer.
        let later = at(30 + (EVICT_AFTER_S * 1000.0) as u64 + 1);
        assert_eq!(admit(&live, steps, 3, -40.0, later), Admit::Evict(2));
        // Global limit: MAX_LIVE fresh voices of other events, a new door is refused unless louder.
        let full: Vec<LiveVoice> = (0..MAX_LIVE as u32).map(|i| v(("x", i), 100, -20.0 + (i % 5) as f32)).collect();
        assert_eq!(admit(&full, door, 6, -20.0, at(150)), Admit::Refuse);
        let Admit::Evict(i) = admit(&full, door, 6, -10.0, at(150)) else { panic!("a loud door displaces the quietest") };
        assert_eq!(full[i].level_db, -20.0);
        let Admit::Evict(_) = admit(&full, door, 6, -40.0, at(400)) else { panic!("an aged voice goes") };
        assert_eq!(admit(&[], steps, 1, 0.0, now), Admit::Start);
    }

    /// A saturated bucket churns no faster than its voices age: 40 walkers' steps (80/s) through
    /// a cap of 8 start at most one voice per EVICT_AFTER_S per slot, and every start plays out
    /// its onset. Before, each arrival evicted the voice before it (1296 starts / 1278 evictions).
    #[test]
    fn saturated_bucket_turns_over_slowly() {
        let t0 = Instant::now();
        let steps: VoiceKey = ("footsteps_akb", 1);
        let mut live: Vec<LiveVoice> = vec![];
        let (mut started, mut evicted_fresh) = (0, 0);
        let dt = Duration::from_millis(1000 / 80);
        let mut now = t0;
        for _ in 0..(80 * 10) {
            now += dt;
            match admit(&live, steps, 8, -10.0, now) {
                Admit::Start => {
                    live.push(LiveVoice { key: steps, started: now, level_db: -10.0 });
                    started += 1;
                }
                Admit::Evict(i) => {
                    if now.duration_since(live[i].started).as_secs_f32() < EVICT_AFTER_S {
                        evicted_fresh += 1;
                    }
                    live.remove(i);
                    live.push(LiveVoice { key: steps, started: now, level_db: -10.0 });
                    started += 1;
                }
                Admit::Refuse => {}
            }
            // Footsteps are ~0.4 s long.
            live.retain(|v| now.duration_since(v.started).as_secs_f32() < 0.4);
        }
        assert_eq!(evicted_fresh, 0);
        // 8 slots, each re-used at most every 0.2 s: <= 40 starts/s over 10 s (plus the first fill).
        assert!(started <= 8 + 40 * 10, "{started}");
        assert!(started >= 8 * 10 * 2, "slots are still re-used: {started}");
    }

    /// The main-thread hint: a bucket is full when its playing voices reach the cap (fading-out
    /// ones hold no slot), or everything is full.
    #[test]
    fn bucket_full_counts_playing_voices_only() {
        let steps: VoiceKey = ("footsteps_akb", 1);
        let door: VoiceKey = ("door_akb", 2);
        let live = vec![(steps, false), (steps, true), (steps, false), (door, false)];
        assert!(!bucket_full_in(&live, steps, 3), "two playing + one fading is under a cap of 3");
        assert!(bucket_full_in(&live, steps, 2));
        assert!(!bucket_full_in(&live, door, 2));
        let full: Vec<(VoiceKey, bool)> = (0..MAX_LIVE as u32).map(|i| (("x", i), false)).collect();
        assert!(bucket_full_in(&full, door, 6));
        assert!(!bucket_full_in(&[], steps, 1));
    }

    /// A step 22 m away used to play at 79 % amplitude through kira's 1–100 m linear fade. Through
    /// HL's own footstep attenuation (`footsteps_akb` 436212378: dB-scaled Sine `(0,0) -> (4000,-1)`,
    /// LPF Constant to 5.5 m then Exp1 to 65 at 40 m) it is -12 dB and low-passed at 22 m, below
    /// the cull floor before 40 m, so no voice is spent on it.
    #[test]
    fn far_footsteps_are_culled_by_the_bank_curve() {
        let hl = Attenuation {
            cone: None,
            curves: vec![vec![CurvePoint { x: 0.0, y: 0.0, shape: 1 }, CurvePoint { x: 4000.0, y: -1.0, shape: 4 }], vec![CurvePoint { x: 0.0, y: 0.0, shape: 9 }, CurvePoint { x: 550.0, y: 0.0, shape: 6 }, CurvePoint { x: 4000.0, y: 65.0, shape: 4 }]],
            slots: [0, 0, 0, 1, 0xFF, 0xFF, 0xFF],
            scalings: vec![2, 0],
        };
        assert!(hl.volume_db(300.0).unwrap() > -2.0);
        let at22 = hl.volume_db(2200.0).unwrap();
        assert!(at22 < -10.0 && at22 > -16.0, "{at22}");
        assert!(hl.lpf_at(2200.0).unwrap() > 15.0);
        assert!(hl.volume_db(3950.0).unwrap() < CULL_DB);
        assert!(lpf_cutoff_hz(hl.lpf_at(2200.0).unwrap()) < 6000.0);
    }
}
