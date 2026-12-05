//! "Is the game playable yet?" and the loading screen that covers it until it is.
//!
//! HL keeps its loading screen up until the player's surroundings are loaded and the player
//! stands on them. `openhl play --world [--connect ...]` used to hand over control as soon as
//! the window opened: the camera and spells worked while the body was still parked (online:
//! waiting for the server to place it; the server waited for its collision), and the world
//! was still streaming in and compiling shaders, so frames hitched. That read as "I can't
//! walk and it lags", until it settled by itself.
//!
//! [`Readiness`] tracks every gate, in order, with the time each one first held:
//! 1. **world**: the streamer's initial set is in (`LevelPhase::Ready`);
//! 2. **server** (online): the server placed our body (its `NetLoco` ticks);
//! 3. **placed**: our body has physics (`Character`; online: `net::place_local_player`);
//! 4. **grounded**: it is standing on something for [`GROUNDED_S`];
//! 5. **near**: every wanted tier within [`NEAR_M`] is loaded (and collidable, if it collides);
//! 6. **textures**: texture/material jobs below [`TEXTURES_PENDING_OK`];
//! 7. **pipelines**: no render pipeline compiling for [`PIPELINES_QUIET_FRAMES`] frames;
//! 8. **character**: our visual has spawned;
//! 9. **drawn**: the world camera has drawn the world since 1-8 held (an exposure readback).
//!
//! 5–7 give up after [`SETTLE_TIMEOUT_S`] once placed (7 after [`COLD_PIPELINES_TIMEOUT_S`] on a
//! cold pipeline cache, and only once compiling stalled for [`PIPELINES_STALL_S`]), 4 after
//! [`GROUNDED_TIMEOUT_S`]; 1-8 after [`HARD_TIMEOUT_S`]; 9 after [`DRAWN_CAP_S`] more. Each gate is logged when it holds, what is pending is
//! logged every 3 s, and a summary line (`loading: playable ...`) gives the whole timeline.
//!
//! [`LoadScreenPlugin`] (standalone windowed `openhl play` with a world or level) draws HL's
//! loading screen (art, progress bar, spinner, stage line) over everything and holds
//! [`Playable`]`(false)`, which the camera, the cursor grab, bots and the "ready" logic wait
//! on, then fades from black. The player launcher has its own loading screen and reads the
//! same [`Readiness`].

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use bevy::{
    pbr::SpecializedMaterialPipelineCache,
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        extract_resource::{ExtractResource, ExtractResourcePlugin},
        render_resource::{CachedPipelineState, PipelineCache},
        sync_world::MainEntity,
    },
    window::PrimaryWindow,
};
use shared::{Character, Locomotion, net::NetLoco};

use crate::{
    camera::LocalPlayer,
    play::PlayerVisualReady,
    ui_theme::{self, FontRole, HlProgress, UiTheme},
    world::{
        LevelPhase, LevelState,
        stream::WorldStream,
        tier::{TierKey, Tiers},
    },
};

/// Wanted tiers this close to the player (m, the streamer's region distance) must be in.
pub const NEAR_M: f32 = 30.0;
/// Texture/material jobs still pending that count as settled (the launcher's threshold).
pub const TEXTURES_PENDING_OK: usize = 8;
/// Frames in a row with no pipeline compiling.
pub const PIPELINES_QUIET_FRAMES: u32 = 10;
/// Standing on ground this long counts as grounded (the float spring settles).
pub const GROUNDED_S: f32 = 0.3;
/// Once placed: give up on "grounded" after this (a spawn in mid-air must not hang).
pub const GROUNDED_TIMEOUT_S: f32 = 5.0;
/// Once placed: give up on near tiers / textures / pipelines after this.
pub const SETTLE_TIMEOUT_S: f32 = 30.0;
/// The loading screen never stays longer than this.
pub const HARD_TIMEOUT_S: f32 = 180.0;
/// RC35 (rc34-frames.md): once placed, the pipelines gate waits up to this long (instead of
/// [`SETTLE_TIMEOUT_S`]) on a cold driver pipeline cache, i.e. when any compile this session was
/// slow (the first session after an RC changed shaders: 0.8–20 s per pipeline). The tier
/// pre-warm (render/warmup.rs) queues the pipelines of every tier loaded around the spawn, so
/// waiting here compiles them once behind the loading screen instead of objects vanishing
/// and frames hitching in play. A warm cache settles in a few seconds as before.
/// `OPENHL_COLD_PIPELINE_WAIT_S=<s>` overrides it; `0` = the RC34 rule (SETTLE_TIMEOUT_S).
pub const COLD_PIPELINES_TIMEOUT_S: f32 = 90.0;

/// The pipelines gate's give-up time after placement (see [`COLD_PIPELINES_TIMEOUT_S`]).
fn pipelines_timeout(cold: bool) -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let cold_wait = *V.get_or_init(|| std::env::var("OPENHL_COLD_PIPELINE_WAIT_S").ok().and_then(|v| v.parse().ok()).filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(COLD_PIPELINES_TIMEOUT_S));
    if cold { cold_wait.max(SETTLE_TIMEOUT_S).min(HARD_TIMEOUT_S) } else { SETTLE_TIMEOUT_S }
}

/// RC44 (research/night-black.md): past [`pipelines_timeout`] the pipelines gate gives up only once
/// compiling has stalled: no drop in the waiting count and no new slow (driver) compile for this
/// long. RC43's first launch gave up at the fixed 90 s with ~460 pipelines still landing (a PBR-wide
/// shader edit; ~190 s of compiles) and revealed an undrawn black world for a minute.
/// `OPENHL_PIPELINE_STALL_S=<s>` overrides it.
pub const PIPELINES_STALL_S: f32 = 15.0;

/// `OPENHL_PIPELINE_GATE_STALL=0`: the RC43 rule (give up at [`pipelines_timeout`], progress or not).
fn pipelines_stall_s() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        if std::env::var("OPENHL_PIPELINE_GATE_STALL").is_ok_and(|v| v.trim() == "0") {
            return None;
        }
        Some(std::env::var("OPENHL_PIPELINE_STALL_S").ok().and_then(|v| v.trim().parse().ok()).filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(PIPELINES_STALL_S))
    })
}

/// RC44: once every other gate holds (or [`HARD_TIMEOUT_S`] passed), the screen stays up until the
/// world camera has actually drawn the world (an auto-exposure readback recorded after that point
/// with lit, non-flat pixels), at most this long. RC43's reveal showed the clear colour for ~60 s
/// because the PBR and auto-exposure pipelines had not compiled. The transit's drawable gate
/// (`OPENHL_TRANSIT_WAIT_DRAWABLE`) is the same idea for world swaps.
/// `OPENHL_LOADSCREEN_DRAWN_CAP_S=<s>` overrides the cap; `OPENHL_LOADSCREEN_WAIT_DRAWN=0` turns it off.
pub const DRAWN_CAP_S: f32 = 90.0;
/// Frames between exposure readbacks while the drawn gate waits (the default is ~120).
const DRAWN_READBACK_FRAMES: u32 = 3;

fn drawn_cap_s() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        if std::env::var("OPENHL_LOADSCREEN_WAIT_DRAWN").is_ok_and(|v| v.trim() == "0") {
            return None;
        }
        Some(std::env::var("OPENHL_LOADSCREEN_DRAWN_CAP_S").ok().and_then(|v| v.trim().parse().ok()).filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(DRAWN_CAP_S))
    })
}

/// A read-back auto-exposure histogram of a drawn world: some pixels above the bottom bin (an
/// undrawn view is the black clear colour, all in bin 0) and not one flat luminance (a lit clear).
pub fn drawn_histogram(bins: &[u32]) -> bool {
    let total: u64 = bins.iter().map(|&b| b as u64).sum();
    let lit: u64 = bins.iter().skip(1).map(|&b| b as u64).sum();
    lit > 0 && !crate::transit::flat_histogram(bins) && total > 0
}

pub use crate::camera::Playable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    World,
    Server,
    Placed,
    Grounded,
    Near,
    Textures,
    Pipelines,
    Character,
    /// The world camera has drawn the world (see [`DRAWN_CAP_S`]).
    Drawn,
}

impl Gate {
    pub const ALL: [Gate; 9] = [Gate::World, Gate::Server, Gate::Placed, Gate::Grounded, Gate::Near, Gate::Textures, Gate::Pipelines, Gate::Character, Gate::Drawn];

    fn name(self) -> &'static str {
        match self {
            Gate::World => "world",
            Gate::Server => "server placed",
            Gate::Placed => "client placed",
            Gate::Grounded => "grounded",
            Gate::Near => "near tiers",
            Gate::Textures => "textures",
            Gate::Pipelines => "pipelines",
            Gate::Character => "character",
            Gate::Drawn => "drawn",
        }
    }

    /// The loading screen's stage line while this gate is the first one pending.
    pub fn stage(self) -> &'static str {
        match self {
            Gate::World => "Loading the castle and grounds",
            Gate::Server => "Joining the world",
            Gate::Placed | Gate::Grounded => "Finding your feet",
            Gate::Near => "Loading your surroundings",
            Gate::Textures => "Streaming textures",
            Gate::Pipelines => "Preparing shaders",
            Gate::Character => "Dressing your character",
            Gate::Drawn => "Lighting the world",
        }
    }
}

/// A loading screen is up (tracking, not yet playable; not the launcher's menus).
static SCREEN_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a loading screen is up now: work that can wait for the reveal (a first run's far
/// scenery, `world::stream`) waits, so the screen's own work (the near set, its shaders) has the
/// machine.
pub fn screen_up() -> bool {
    SCREEN_UP.load(Ordering::Relaxed)
}

/// The launcher's menus cover the world (Play not pressed yet: nothing tracked).
static MENUS_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the launcher's menus cover the world: no world frame and no gate to protect, so past
/// its initial set the streamer keeps the menus' load budgets (`world::stream`) until Play.
pub fn menus_up() -> bool {
    MENUS_UP.load(Ordering::Relaxed)
}

/// The stage line while the world waits on game files converted from the install.
pub const FIRST_RUN_STAGE: &str = "Preparing game files, first time only";
/// The shader stage on a cold driver cache (the driver keeps what it compiled for later launches).
pub const FIRST_RUN_SHADERS: &str = "Preparing shaders, first time only";
/// Slow (driver) compiles this session that make the shader wait a cold one: a warm cache still
/// has a couple (the laptop's warm launch: 2), a cold one dozens (46 there, 115 on the 12-thread
/// profile with an empty driver cache).
const SHADERS_COLD_SLOW: u64 = 8;

/// rc161: `OPENHL_LOAD_BAR_PARTIAL=0` = the bar moves only when a whole gate holds (rc160).
fn partial_bar() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LOAD_BAR_PARTIAL").is_ok_and(|v| v.trim() == "0"))
}

/// Every gate's state; times are seconds since the app started (real time).
#[derive(Resource, Debug)]
pub struct Readiness {
    started: Instant,
    /// When each gate first held (index = `Gate as usize`).
    pub at: [Option<f32>; 9],
    /// The gate holds this frame (or was given up on).
    pub ok: [bool; 9],
    /// All gates hold (or the hard timeout passed); stays true.
    pub playable_at: Option<f32>,
    /// Details for the logs.
    pub near_pending: Vec<String>,
    pub textures_pending: usize,
    pub pipelines_waiting: usize,
    /// rc161: the most texture jobs / pipelines seen waiting since this screen began: the bar fills
    /// the pending gate's share by how much of that work is done ([`Readiness::fraction`]).
    textures_peak: usize,
    pipelines_peak: usize,
    /// The world's initial set: (tiers in, tiers it waits on) (`WorldStream::initial_progress`), and
    /// whether game files are being converted from the install (`world::direct::converting`).
    world_progress: (usize, usize),
    /// The most of the initial set seen in (0..1): the set grows as the start's wants settle, and
    /// the bar never moves back.
    world_done: f32,
    converting: bool,
    /// This session's driver compiles are cold ([`SHADERS_COLD_SLOW`] slow ones or more): the
    /// shader gate gets a real share of the bar and says it is a one-time wait.
    shaders_cold: bool,
    /// The bar as last shown ([`Readiness::fraction`] never goes below it).
    shown: f32,
    grounded_since: Option<f32>,
    pipelines_quiet: u32,
    /// Stall tracking for the pipelines gate: last frame's waiting count, slow-compile total and
    /// compiled total, and when compiling last progressed ([`pipelines_progressed`]).
    pipelines_last: (usize, u64, u64),
    pipelines_progress_at: f32,
    /// The drawn gate's wait: (when it began, the exposure readback sequence then).
    drawn_from: Option<(f32, u32)>,
    next_log: f32,
    online: bool,
    /// Not tracking yet (the player launcher's menus): the gates after "world" can only hold
    /// once Play placed the body, so nothing is timed, logged or given up on (the hard timeout
    /// must never fire, nor anything turn playable, under the menus). [`Readiness::restart`]
    /// (the launcher's loading screen) clears it.
    pub held: bool,
}

impl Readiness {
    pub fn new(online: bool) -> Self {
        Self {
            held: false,
            started: Instant::now(),
            at: [None; 9],
            ok: [false; 9],
            playable_at: None,
            near_pending: vec![],
            textures_pending: 0,
            pipelines_waiting: 0,
            textures_peak: 0,
            pipelines_peak: 0,
            world_progress: (0, 0),
            world_done: 0.0,
            converting: false,
            shaders_cold: false,
            shown: 0.0,
            grounded_since: None,
            pipelines_quiet: 0,
            pipelines_last: (0, 0, 0),
            pipelines_progress_at: 0.0,
            drawn_from: None,
            next_log: 3.0,
            online,
        }
    }

    /// Starts over (the launcher: on entering its loading screen, after the menus).
    pub fn restart(&mut self) {
        *self = Self::new(self.online);
    }

    pub fn now(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    pub fn holds(&self, g: Gate) -> bool {
        self.ok[g as usize]
    }

    pub fn playable(&self) -> bool {
        self.playable_at.is_some()
    }

    /// The first gate not holding yet.
    pub fn pending(&self) -> Option<Gate> {
        Gate::ALL.into_iter().find(|g| !self.holds(*g))
    }

    /// 0..1 for a progress bar.
    pub fn fraction(&self) -> f32 {
        if self.playable() {
            return 1.0;
        }
        // The world is most of the wait; the rest share the remainder. On a cold driver cache the
        // shaders are a quarter of it (a first launch: 270 pipelines and ~60 s at "97%" otherwise).
        let w = if self.shaders_cold { [0.45, 0.08, 0.04, 0.04, 0.06, 0.05, 0.23, 0.03, 0.02] } else { [0.53, 0.1, 0.05, 0.05, 0.1, 0.07, 0.05, 0.03, 0.02] };
        let done: f32 = Gate::ALL.iter().zip(w).filter(|(g, _)| self.holds(**g)).map(|(_, w)| w).sum();
        // rc161: a long texture or shader wait (a warm launch spent 106 s on "Preparing shaders" with
        // the bar standing still) moves the bar through that gate's share as its work drains.
        let part = |left: usize, peak: usize| if peak == 0 { 0.0 } else { 1.0 - left.min(peak) as f32 / peak as f32 };
        // The world is most of a cold load (a first run converts it from the install): its share moves
        // as the initial set's tiers come in, whichever gate is first pending.
        let world = if self.holds(Gate::World) || !partial_bar() { 0.0 } else { w[Gate::World as usize] * self.world_done };
        let partial = world + match self.pending() {
            Some(Gate::Textures) if partial_bar() => w[Gate::Textures as usize] * part(self.textures_pending, self.textures_peak),
            Some(Gate::Pipelines) if partial_bar() => w[Gate::Pipelines as usize] * part(self.pipelines_waiting, self.pipelines_peak),
            _ => 0.0,
        };
        (done + partial).min(0.99).max(self.shown)
    }

    /// Records the world's initial set: (tiers in, tiers it waits on).
    fn note_world(&mut self, (done, all): (usize, usize)) {
        self.world_progress = (done, all);
        if all > 0 {
            self.world_done = self.world_done.max(done.min(all) as f32 / all as f32);
        }
    }

    /// Records this frame's waiting work (and its peak, for [`Readiness::fraction`]).
    fn note_work(&mut self, textures_pending: usize, pipelines_waiting: usize) {
        self.textures_pending = textures_pending;
        self.pipelines_waiting = pipelines_waiting;
        self.textures_peak = self.textures_peak.max(textures_pending);
        self.pipelines_peak = self.pipelines_peak.max(pipelines_waiting);
    }

    /// The loading screens' stage line: the first pending gate's, with the pipelines still
    /// compiling while that is the wait ("Preparing shaders (412 left)").
    pub fn stage_line(&self) -> String {
        // While server content is the slowest thing: `Server content 41%`.
        if let Some(l) = crate::packs::stage_line(self.pending().is_none()) {
            return l;
        }
        let world_pending = !self.holds(Gate::World) && self.pending().is_some();
        match self.pending() {
            None => "Ready".to_owned(),
            // A first run converts the area from the install: a one-time wait, said once, with its count.
            _ if world_pending && self.converting => match self.world_progress {
                (done, all) if all > 0 => format!("{FIRST_RUN_STAGE} ({done}/{all})"),
                _ => FIRST_RUN_STAGE.to_owned(),
            },
            Some(Gate::Pipelines) if self.pipelines_waiting > 0 => format!("{} ({} left)", if self.shaders_cold { FIRST_RUN_SHADERS } else { Gate::Pipelines.stage() }, self.pipelines_waiting),
            Some(g) => g.stage().to_owned(),
        }
    }

    fn summary(&self) -> String {
        let f = |g: Gate| self.at[g as usize].map_or("-".to_owned(), |t| format!("{t:.1} s"));
        let mut s = format!("world {}", f(Gate::World));
        if self.online {
            s.push_str(&format!(" | server placed {}", f(Gate::Server)));
        }
        for g in [Gate::Placed, Gate::Grounded, Gate::Near, Gate::Textures, Gate::Pipelines, Gate::Character, Gate::Drawn] {
            s.push_str(&format!(" | {} {}", g.name(), f(g)));
        }
        s
    }
}

/// Regions within `within_m` of the streaming focus whose wanted tier isn't in yet: loaded and,
/// if it collides, collidable; with `complete`, also everything in the camera's reach spawned
/// (its distance-streamed cells: what a transition waits for before it reveals).
pub fn near_pending(ws: &WorldStream, tiers: &Tiers, within_m: f32, complete: bool) -> Vec<String> {
    let mut out = vec![];
    for reg in ws.regions.iter().filter(|reg| reg.dist <= within_m) {
        let Some(w) = reg.want else { continue };
        let done = tiers.get(&TierKey { region: reg.key.clone(), tier: w }).is_some_and(|t| {
            t.phase == crate::world::tier::TierPhase::Failed || (t.is_ready() && (!reg.collide || t.is_settled()) && (!complete || t.is_complete()))
        });
        if !done {
            out.push(reg.key.clone());
        }
    }
    out
}

/// rc88 (owner: "it loaded me into the game early ... my character is now invisible"): the loading
/// screen lifted with ~900 pipelines still queued behind 20 s surface compiles, the player's among
/// them. The "drawn" gate now also waits until every visible part of the local player draws (its
/// main-pass pipelines compiled) and the probe lighting of the spawn is in
/// (`render::probes::lighting_settled`), within [`DRAWN_CAP_S`]. `OPENHL_LOAD_WAIT_PLAYER=0` =
/// not for the player (rc87).
fn load_wait_player() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LOAD_WAIT_PLAYER").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc88: the pipelines gate counts a driver compile in flight, or any compile landing, as progress.
/// rc87's 18-22 s surface compiles finished less often than every [`PIPELINES_STALL_S`], so the gate
/// called a busy driver "stalled" and gave up 102 s after placement with ~900 pipelines waiting.
/// `OPENHL_PIPELINE_STALL_INFLIGHT=0` = only a drop in the waiting count or a slow compile (rc87).
fn stall_counts_in_flight() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PIPELINE_STALL_INFLIGHT").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc88: compiling progressed this frame (see [`stall_counts_in_flight`]): fewer waiting, another
/// slow compile, or (in-flight rule) another compile landed or one is running in the driver.
fn pipelines_progressed(waiting: usize, last: (usize, u64, u64), slow: u64, compiled: u64, in_flight: usize, in_flight_rule: bool) -> bool {
    waiting == 0 || waiting < last.0 || slow > last.1 || (in_flight_rule && (compiled > last.2 || in_flight > 0))
}

/// rc88: the local player's mesh parts that are visible in a view this frame (main world → render
/// world), for [`PlayerDrawable`].
#[derive(Resource, Clone, Default, ExtractResource)]
pub struct PlayerParts(pub Vec<Entity>);

/// rc88: (visible player parts, of those the ones whose main-pass pipelines are compiled in every
/// view they are specialised for), published by the render world.
#[derive(Resource, Clone, Default)]
pub struct PlayerDrawable(Arc<(AtomicUsize, AtomicUsize)>);

impl PlayerDrawable {
    pub fn get(&self) -> (usize, usize) {
        (self.0.0.load(Ordering::Relaxed), self.0.1.load(Ordering::Relaxed))
    }

    /// Nothing of the player is visible, or every visible part draws.
    pub fn all_drawn(&self) -> bool {
        let (visible, drawn) = self.get();
        drawn >= visible
    }
}

/// rc88: collects [`PlayerParts`] (PostUpdate, after visibility).
fn collect_player_parts(roots: Query<Entity, With<PlayerVisualReady>>, children: Query<&Children>, parts: Query<&ViewVisibility, With<Mesh3d>>, mut out: ResMut<PlayerParts>) {
    out.0.clear();
    for root in &roots {
        for e in std::iter::once(root).chain(children.iter_descendants(root)) {
            if parts.get(e).is_ok_and(|v| v.get()) {
                out.0.push(e);
            }
        }
    }
}

/// rc88: render world: how many of [`PlayerParts`] draw.
fn count_player_drawable(parts: Res<PlayerParts>, spec: Option<Res<SpecializedMaterialPipelineCache>>, cache: Res<PipelineCache>, out: Res<PlayerDrawable>) {
    let drawn = parts
        .0
        .iter()
        .filter(|e| {
            let me = MainEntity::from(**e);
            let ids: Vec<_> = spec.as_ref().map(|s| s.values().filter_map(|view| view.get(&me).copied()).collect()).unwrap_or_default();
            !ids.is_empty() && ids.iter().all(|id| matches!(cache.get_render_pipeline_state(*id), CachedPipelineState::Ok(_)))
        })
        .count();
    out.0.0.store(parts.0.len(), Ordering::Relaxed);
    out.0.1.store(drawn, Ordering::Relaxed);
}

/// rc88: after the loading screen, the player's drawn parts and the probe lighting (diagnostic:
/// one line when the screen lifts, then on every change for a minute).
fn log_after_reveal(r: Res<Readiness>, player: Res<PlayerDrawable>, mut last: Local<Option<(usize, usize, bool)>>) {
    let Some(at) = r.playable_at else { return };
    let since = r.now() - at;
    if since > 60.0 {
        return;
    }
    let (visible, drawn) = player.get();
    let state = (visible, drawn, crate::render::probes::lighting_settled());
    if *last != Some(state) {
        info!("loading: {since:.1} s after the reveal: player parts drawn {drawn}/{visible} visible, probe lighting {}", if state.2 { "settled" } else { "settling" });
        *last = Some(state);
    }
}

/// rc185-load (owner-approved vendored patch, `openhl_pipelines::set_load_cap`): while nothing is
/// played (the launcher's menus and creator, a loading screen, a transit curtain) render pipelines
/// compile this many at once instead of RC36's 2 (a shader-changing release spent 210 s on
/// "Preparing shaders" two at a time); in game the RC36 cap applies again. Default: the async
/// compute pool's threads. `OPENHL_PIPELINE_LOAD_CONCURRENCY=0` = never raised (rc184), `=N` = N.
fn load_concurrency() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_PIPELINE_LOAD_CONCURRENCY").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) => n,
        None => bevy::tasks::AsyncComputeTaskPool::try_get().map_or(4, |p| p.thread_num()).max(2),
    })
}

/// The load cap for this frame: [`load_concurrency`] while nothing is played, else 0 (none). While
/// the world's initial set is still loading, half of it (at least 2): the compiles share the
/// machine's cores with tier parsing, and a cold-shader launch at the full cap stretched the menus'
/// initial set from 22.7 to 38.8 s (SC1on).
pub(crate) fn load_cap_for(unplayed: bool, concurrency: usize, world_loading: bool) -> usize {
    if !unplayed || concurrency == 0 {
        0
    } else if world_loading {
        (concurrency / 2).max(2).min(concurrency)
    } else {
        concurrency
    }
}

/// Raises / resets the vendored load cap each frame (see [`load_concurrency`]).
fn pipeline_load_cap(r: Res<Readiness>, transit: Option<Res<crate::transit::TransitView>>, stream: Option<Res<WorldStream>>, mut last: Local<Option<usize>>) {
    let curtain = transit.is_some_and(|t| matches!(t.phase, crate::transit::Phase::Departing | crate::transit::Phase::Covering | crate::transit::Phase::Held));
    // Halved while the initial set loads, whichever pool the tier parses run on: on 12 threads the
    // compiles (6 at once), the parses, the glb loads and the main thread share the same few cores,
    // and Play waits for the tiers (the 1.0.8 laptop: 873 s of compile thread time in a 200 s load).
    let world_loading = stream.is_some_and(|s| !s.initial_ready);
    let n = load_cap_for(r.held || !r.playable() || curtain, load_concurrency(), world_loading);
    if *last != Some(n) {
        bevy::render::render_resource::openhl_pipelines::set_load_cap(n);
        info!("pipelines: {} render pipeline compiles at once (OPENHL_PIPELINE_LOAD_CONCURRENCY)", if n == 0 { format!("in game: the RC36 cap of {}", bevy::render::render_resource::openhl_pipelines::render_cap()) } else { format!("nothing played: up to {n}") });
        *last = Some(n);
    }
}

/// Render pipelines waiting to compile (published by the render world every frame).
#[derive(Resource, Clone, Default)]
pub struct PipelinesWaiting(Arc<AtomicUsize>);

impl PipelinesWaiting {
    pub fn get(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

fn count_pipelines(cache: Res<PipelineCache>, out: Res<PipelinesWaiting>) {
    out.0.store(cache.waiting_pipelines().count(), Ordering::Relaxed);
}

/// Tracks [`Readiness`] (every windowed play embed; the launcher reads it too).
pub struct ReadinessPlugin {
    pub online: bool,
}

impl Plugin for ReadinessPlugin {
    fn build(&self, app: &mut App) {
        let waiting = PipelinesWaiting::default();
        let drawable = PlayerDrawable::default();
        app.insert_resource(Readiness::new(self.online))
            .insert_resource(waiting.clone())
            .insert_resource(drawable.clone())
            .init_resource::<PlayerParts>()
            .add_plugins(ExtractResourcePlugin::<PlayerParts>::default())
            .add_systems(Update, (track, log_after_reveal, pipeline_load_cap).chain())
            .add_systems(PostUpdate, (drawn_readbacks, collect_player_parts.after(bevy::camera::visibility::VisibilitySystems::CheckVisibility)));
        // Dev capture runs only: `OPENHL_LOADSCREEN_SHOTS=<dir>` (with `OPENHL_CAPTURE_DIR`).
        if std::env::var_os("OPENHL_CAPTURE_DIR").is_some()
            && let Some(dir) = std::env::var_os("OPENHL_LOADSCREEN_SHOTS").filter(|d| !d.is_empty())
        {
            app.insert_resource(LoadShots { dir: dir.into(), ..default() }).add_systems(Update, loading_shots.after(track));
        }
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .insert_resource(waiting)
                .insert_resource(drawable)
                .add_systems(Render, (count_pipelines.in_set(RenderSystems::Cleanup), count_player_drawable.in_set(RenderSystems::Cleanup), warm_ui_pipelines.in_set(RenderSystems::Queue)));
        }
    }
}

fn track(
    mut r: ResMut<Readiness>,
    level: Option<Res<LevelState>>,
    stream: Option<Res<WorldStream>>,
    tiers: Option<Res<Tiers>>,
    mats: Option<Res<crate::hlmaterial::Progress>>,
    pipelines: Res<PipelinesWaiting>,
    drawable: Option<Res<PlayerDrawable>>,
    net: Option<Res<crate::net::NetStatus>>,
    player: Query<(Has<Character>, Option<&NetLoco>, Option<&Locomotion>), With<LocalPlayer>>,
    visual: Query<(), With<PlayerVisualReady>>,
    metered: Query<&Camera, With<bevy::post_process::auto_exposure::AutoExposure>>,
) {
    SCREEN_UP.store(!r.playable() && !r.held, Ordering::Relaxed);
    MENUS_UP.store(r.held && !r.playable(), Ordering::Relaxed);
    if r.playable() || r.held {
        return;
    }
    let now = r.now();
    let me = player.iter().next();
    let (has_body, server_tick, grounded) = me.map_or((false, 0, false), |(c, n, l)| (c, n.map_or(0, |n| n.tick), l.is_some_and(|l| l.grounded)));
    let placed_at = r.at[Gate::Placed as usize];
    let since_placed = placed_at.map_or(0.0, |t| now - t);

    let world = level.as_ref().is_none_or(|l| matches!(l.phase, LevelPhase::Ready | LevelPhase::Failed));
    // Online: the server stamps NetLoco once it placed the body. Offline there is no server.
    // (The launcher arms its online session only on Play.)
    let online = r.online || crate::net::armed() || net.as_ref().is_some_and(|n| n.started_at.is_some());
    r.online = online;
    let server = if online { server_tick != 0 || has_body } else { me.is_some() };
    let placed = has_body;
    // Standing on something, steadily (or given up on).
    if placed && grounded {
        r.grounded_since.get_or_insert(now);
    } else {
        r.grounded_since = None;
    }
    let grounded_ok = placed && (r.grounded_since.is_some_and(|t| now - t >= GROUNDED_S) || since_placed > GROUNDED_TIMEOUT_S);
    // Near tiers: wanted, within NEAR_M, not loaded (or not yet collidable).
    let near_pending = match (&stream, &tiers) {
        (Some(ws), Some(tiers)) => near_pending(ws, tiers, NEAR_M, false),
        _ => vec![],
    };
    // (Until the texture survey is done only the always-loaded regions are wanted: not the set yet.)
    if !r.holds(Gate::World)
        && let (Some(ws), Some(tiers)) = (&stream, &tiers)
        && !ws.survey_pending()
    {
        r.note_world(ws.initial_progress(tiers));
    }
    r.converting = crate::world::direct::converting();
    r.shaders_cold = bevy::render::render_resource::openhl_pipelines::SLOW.load(Ordering::Relaxed) >= SHADERS_COLD_SLOW;
    // Gates 4-7 are about the place we stand in, so they count only once placed, and must
    // hold together (they can fall back as streaming goes on); SETTLE_TIMEOUT_S bounds them.
    let settle_out = placed && since_placed > SETTLE_TIMEOUT_S;
    let near = placed && (near_pending.is_empty() || settle_out);
    let textures_pending = mats.as_ref().map_or(0, |m| m.pending);
    let textures = placed && (textures_pending < TEXTURES_PENDING_OK || settle_out);
    let cold = bevy::render::render_resource::openhl_pipelines::SLOW.load(Ordering::Relaxed) > 0;
    // RC36 (research/mainthread-freeze.md): on a cold cache the pipelines the warm-up has not
    // handed to Bevy yet count too (render/warmup.rs `backlog`), so its slow blended keys compile
    // here and not in play. A warm cache settles on Bevy's own count as before.
    let waiting = pipelines.0.load(Ordering::Relaxed) + if cold { crate::render::warmup::backlog() } else { 0 };
    r.pipelines_quiet = if waiting == 0 { r.pipelines_quiet.saturating_add(1) } else { 0 };
    // RC44: progress = the waiting count dropped or another slow (driver) compile landed; rc88: or a
    // compile is running / landed ([`stall_counts_in_flight`]).
    let slow = bevy::render::render_resource::openhl_pipelines::SLOW.load(Ordering::Relaxed);
    let compiled = bevy::render::render_resource::openhl_pipelines::COMPILED.load(Ordering::Relaxed);
    let in_flight = bevy::render::render_resource::openhl_pipelines::IN_FLIGHT.load(Ordering::Relaxed);
    if pipelines_progressed(waiting, r.pipelines_last, slow, compiled, in_flight, stall_counts_in_flight()) {
        r.pipelines_progress_at = now;
    }
    r.pipelines_last = (waiting, slow, compiled);
    let stalled_s = now - r.pipelines_progress_at;
    let stall = pipelines_stall_s();
    let pipelines_out = placed && since_placed > pipelines_timeout(cold) && stall.is_none_or(|s| stalled_s > s);
    let pipelines_ok = placed && (r.pipelines_quiet >= PIPELINES_QUIET_FRAMES || pipelines_out);
    let character = !visual.is_empty();

    // RC44 drawn gate: once the rest holds (or the hard timeout passed), wait for an exposure
    // readback recorded after that point showing a drawn world. Without an auto-exposed world
    // camera (fixed exposure, tests) there is nothing to read, so it holds at once.
    let rest = [world, server, placed, grounded_ok, near, textures, pipelines_ok, character];
    let pre = Gate::ALL[..8].iter().zip(rest).all(|(g, ok)| ok || (r.at[*g as usize].is_some() && matches!(g, Gate::World | Gate::Server | Gate::Placed | Gate::Character)));
    let seq = bevy::post_process::auto_exposure::openhl_readback_seq();
    if r.drawn_from.is_none() && (pre || now > HARD_TIMEOUT_S) {
        r.drawn_from = Some((now, seq));
    }
    let metering = metered.iter().any(|c| c.is_active);
    let (drawn, drawn_capped) = match (r.drawn_from, drawn_cap_s()) {
        (None, _) => (false, false),
        (Some(_), None) => (true, false),
        (Some(_), Some(_)) if !metering => (true, false),
        (Some((t0, s0)), Some(cap)) => {
            // A readback that completes 1 after s0 may have been recorded before; 2 was not.
            // Drawn: frames rendered since, and either the histogram shows a lit world or nothing
            // is compiling (every pipeline in: a pitch-dark spawn is drawn, just dark).
            let fresh = seq.wrapping_sub(s0) >= 2;
            // rc88: and the spawn's probe lighting is in and the player's visible parts draw.
            let player = !load_wait_player() || drawable.as_deref().is_none_or(PlayerDrawable::all_drawn);
            let lit = fresh
                && crate::render::probes::lighting_settled()
                && player
                && (r.pipelines_quiet >= PIPELINES_QUIET_FRAMES || bevy::post_process::auto_exposure::openhl_histogram().is_some_and(|(bins, _, _)| drawn_histogram(&bins)));
            (lit || now - t0 > cap, !lit && now - t0 > cap)
        }
    };

    let state = [world, server, placed, grounded_ok, near, textures, pipelines_ok, character, drawn];
    for g in Gate::ALL {
        let i = g as usize;
        // World / server / placed / character / drawn are one-way; the others are live.
        let latched = r.at[i].is_some() && matches!(g, Gate::World | Gate::Server | Gate::Placed | Gate::Character | Gate::Drawn);
        r.ok[i] = state[i] || latched;
        if state[i] && r.at[i].is_none() {
            r.at[i] = Some(now);
            let given_up = match g {
                Gate::Grounded => !r.grounded_since.is_some_and(|t| now - t >= GROUNDED_S),
                Gate::Near => !near_pending.is_empty(),
                Gate::Textures => textures_pending >= TEXTURES_PENDING_OK,
                Gate::Pipelines => r.pipelines_quiet < PIPELINES_QUIET_FRAMES,
                Gate::Drawn => drawn_capped,
                _ => false,
            };
            if given_up && g == Gate::Pipelines && stall.is_some() {
                warn!(
                    "loading: pipelines stalled ({waiting} waiting, no progress for {stalled_s:.0} s, OPENHL_PIPELINE_STALL_S) {since_placed:.0} s after placement; going on anyway"
                );
            } else if given_up && g == Gate::Drawn {
                warn!("loading: the world camera has not drawn the world {:.0} s after the other gates (OPENHL_LOADSCREEN_DRAWN_CAP_S); revealing anyway", now - r.drawn_from.map_or(now, |d| d.0));
            } else if given_up {
                warn!("loading: {} not settled {:.0} s after placement; going on anyway", g.name(), since_placed);
            } else {
                info!("loading: {} ready at {now:.1} s", g.name());
            }
        }
    }
    r.near_pending = near_pending;
    r.note_work(textures_pending, waiting);
    // What the screens show this frame: the bar never moves back (the shader share grows once the
    // compiles turn out cold).
    r.shown = r.fraction();

    let all = Gate::ALL.iter().all(|g| r.holds(*g));
    // Server content (docs/design/content-packs.md §4.3): a required pack holds the screen until it
    // is ready, an optional one at most `packs::OPTIONAL_WAIT_S` once everything else is.
    let pack_hold = crate::packs::loading_hold(all);
    // The hard timeout ends gates 1-8; the screen then still waits for the drawn gate (its own cap).
    if (all || (now > HARD_TIMEOUT_S && r.holds(Gate::Drawn))) && !pack_hold {
        r.playable_at = Some(now);
        if !all {
            warn!("loading: still waiting for {:?} after {HARD_TIMEOUT_S:.0} s; starting anyway", r.pending().map(Gate::name));
        }
        let (visible, drawn) = drawable.as_deref().map_or((0, 0), PlayerDrawable::get);
        info!(
            "loading: playable at {now:.1} s | {} | player parts drawn {drawn}/{visible}, probe lighting {}",
            r.summary(),
            if crate::render::probes::lighting_settled() { "settled" } else { "settling" }
        );
        return;
    }
    if now >= r.next_log {
        r.next_log = now + 3.0;
        let detail = match r.pending() {
            Some(Gate::World) if r.world_progress.1 > 0 => format!(" ({}/{} initial tiers{})", r.world_progress.0, r.world_progress.1, if r.converting { ", converting from the install" } else { "" }),
            Some(Gate::Near) => format!(" ({} tier(s): {})", r.near_pending.len(), r.near_pending.iter().take(6).cloned().collect::<Vec<_>>().join(", ")),
            Some(Gate::Textures) => format!(" ({} texture/material job(s) pending)", r.textures_pending),
            Some(Gate::Pipelines) => format!(" ({} pipeline(s) compiling, last progress {stalled_s:.0} s ago)", r.pipelines_waiting),
            Some(Gate::Drawn) => format!(" (the world camera's first drawn frame; exposure readback #{seq})"),
            Some(Gate::Server) => " (the server is loading the collision under the spawn)".to_owned(),
            _ => String::new(),
        };
        info!("loading: {now:.1} s, waiting for {}{detail} | {}", r.pending().map_or("-", Gate::name), r.summary());
    }
}

/// Fast exposure readbacks while the drawn gate waits (PostUpdate, so it wins over the transit's
/// per-frame reset in Update); the default period once it is over (set once, so a transit's own
/// override afterwards is left alone).
fn drawn_readbacks(r: Res<Readiness>, mut set: Local<bool>) {
    let want = !r.held && !r.playable() && r.drawn_from.is_some() && drawn_cap_s().is_some();
    if want {
        bevy::post_process::auto_exposure::openhl_set_readback_period(DRAWN_READBACK_FRAMES);
        *set = true;
    } else if *set {
        bevy::post_process::auto_exposure::openhl_set_readback_period(0);
        *set = false;
    }
}

/// Compiles the UI pipelines for the world camera's HDR view up front (render world, once).
///
/// Owner play-test 2026-10-12: Bevy specialises the UI pipelines per view target format, and
/// the launcher's menus draw on a 2D (sRGB) camera, so at Play, when the world camera (HDR,
/// `Rgba16Float`) becomes the UI camera, the loading screen's pipelines for it had never been
/// asked for. They queued behind the world's own (187 compiling at "Preparing shaders"), and
/// until each compiled its part of the screen did not draw: first nothing, so the world showed
/// ("3D models rendering in, then it flicked to the loading screen"), then still no bar frame
/// middle or fill (the texture-slice pipeline; only the plain end caps showed). Asking for the
/// HDR variants at startup compiles them during the menus, so the screen covers the world on
/// its first frame. (The same keys Bevy's `queue_uinodes` / `queue_ui_slices` use.)
fn warm_ui_pipelines(
    mut done: Local<bool>,
    cache: Res<PipelineCache>,
    ui: Option<Res<bevy::ui_render::UiPipeline>>,
    mut ui_specs: Option<ResMut<bevy::render::render_resource::SpecializedRenderPipelines<bevy::ui_render::UiPipeline>>>,
    slices: Option<Res<bevy::ui_render::ui_texture_slice_pipeline::UiTextureSlicePipeline>>,
    mut slice_specs: Option<ResMut<bevy::render::render_resource::SpecializedRenderPipelines<bevy::ui_render::ui_texture_slice_pipeline::UiTextureSlicePipeline>>>,
) {
    if *done {
        return;
    }
    let (Some(ui), Some(ui_specs), Some(slices), Some(slice_specs)) = (ui, ui_specs.as_mut(), slices, slice_specs.as_mut()) else { return };
    // What `extract_cameras` gives an HDR camera's main pass.
    let hdr = bevy::render::render_resource::TextureFormat::Rgba16Float;
    for anti_alias in [true, false] {
        ui_specs.specialize(&cache, &ui, bevy::ui_render::UiPipelineKey { target_format: hdr, anti_alias });
    }
    slice_specs.specialize(&cache, &slices, bevy::ui_render::ui_texture_slice_pipeline::UiTextureSlicePipelineKey { target_format: hdr });
    *done = true;
    info!("loading: UI pipelines for the world camera's HDR view queued at startup");
}

/// `OPENHL_LOADSCREEN_SHOTS=<dir>` (capture runs only): screenshots of the loading screen from
/// the frame tracking (re)starts — the first few frames, to catch anything drawn before the
/// screen covers the world — then every [`LoadShots::EVERY_S`] until playable, and two after.
#[derive(Resource, Default)]
struct LoadShots {
    dir: std::path::PathBuf,
    session: Option<Instant>,
    frame: u32,
    n: u32,
    next_at: f32,
    after: u32,
}

impl LoadShots {
    const EVERY_S: f32 = 2.0;
    const FIRST_FRAMES: [u32; 4] = [0, 1, 3, 8];
}

fn loading_shots(mut commands: Commands, r: Res<Readiness>, mut s: ResMut<LoadShots>) {
    if r.held {
        return;
    }
    if s.session != Some(r.started) {
        let dir = std::mem::take(&mut s.dir);
        *s = LoadShots { dir, session: Some(r.started), ..default() };
    }
    let now = r.now();
    let frame = s.frame;
    s.frame += 1;
    let first = LoadShots::FIRST_FRAMES.contains(&frame);
    let due = !r.playable() && now >= s.next_at;
    let after = r.playable() && s.after < 2 && r.playable_at.is_some_and(|t| now - t >= s.after as f32 * 1.5 + 0.5);
    if !(first || due || after) {
        return;
    }
    if due {
        s.next_at = now + LoadShots::EVERY_S;
    }
    if after {
        s.after += 1;
    }
    let stage = if r.playable() { "playable" } else { r.pending().map_or("-", Gate::name) };
    let name = format!("ls-{:03}-f{frame:05}-{now:05.1}s-{:02.0}pct-{}.png", s.n, r.fraction() * 100.0, stage.replace(' ', "_"));
    s.n += 1;
    crate::shot::request(&mut commands, s.dir.join(name), |_| {});
}

// ---------------------------------------------------------------------------
// The loading screen (standalone `openhl play`)
// ---------------------------------------------------------------------------

/// HL's loading screen over standalone windowed play until [`Readiness::playable`].
pub struct LoadScreenPlugin;

impl Plugin for LoadScreenPlugin {
    fn build(&self, app: &mut App) {
        // HL's own loading layout (`crate::hlui::loading`) unless `OPENHL_HLUI=0`.
        if crate::hlui::enabled() && !app.is_plugin_added::<crate::hlui::HlUiPlugin>() {
            app.add_plugins(crate::hlui::HlUiPlugin);
        }
        app.insert_resource(Playable(false)).add_systems(Startup, spawn_screen).add_systems(Update, (dress_screen, update_screen).chain().after(track));
    }
}

#[derive(Component)]
struct ScreenRoot {
    dressed: bool,
    fade: Option<Instant>,
}

#[derive(Component)]
struct ScreenStage;

#[derive(Component)]
struct ScreenDressing;

#[derive(Component)]
struct ScreenPercent;

fn spawn_screen(mut commands: Commands) {
    // Black at once (the theme loads asynchronously; its art and bar are added when it settles).
    let root = commands
        .spawn((
            Name::new("LoadingScreen"),
            ScreenRoot { dressed: false, fade: None },
            Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, ..default() },
            BackgroundColor(Color::BLACK),
            // Above every HUD and panel (the voice screen is 520).
            GlobalZIndex(900),
        ))
        .id();
    if crate::hlui::enabled() {
        commands.entity(root).insert(crate::hlui::loading::HlLoadingScreen);
    }
    commands.spawn((
        ScreenStage,
        Text::new(""),
        TextFont { font_size: 18.0.into(), ..default() },
        TextColor(Color::srgb(0.85, 0.82, 0.74)),
        Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: px(130), ..default() },
        TextLayout::justify(Justify::Center),
        FontRole::Body,
        ChildOf(root),
    ));
}

/// The theme's loading art, progress bar and spinner, once the theme has loaded.
fn dress_screen(mut commands: Commands, theme: Res<UiTheme>, windows: Query<&Window, With<PrimaryWindow>>, mut roots: Query<(Entity, &mut ScreenRoot)>, mut stage: Query<(Entity, &mut TextFont), With<ScreenStage>>) {
    if !theme.settled() {
        return;
    }
    let Ok((root, mut sr)) = roots.single_mut() else { return };
    if sr.dressed || sr.fade.is_some() {
        return;
    }
    sr.dressed = true;
    let win = windows.iter().next();
    let size = win.map_or(Vec2::new(1280.0, 720.0), |w| crate::shot::view_size(w));
    let s = (size.y / 1080.0).clamp(0.5, 2.0);
    if let Some(art) = theme.image("loading_art").filter(|_| !crate::hlui::enabled()) {
        let a = theme.size("loading_art").as_vec2();
        // Fit the width, anchored to the top (the art's smoke fades into the black below), as the launcher.
        let w = size.x.min(size.y * a.x / a.y.max(1.0) * 1.15);
        commands.spawn((ScreenDressing, ImageNode::new(art), Node { position_type: PositionType::Absolute, width: px(w), height: px(w * a.y / a.x.max(1.0)), left: px((size.x - w) * 0.5), top: px(0), ..default() }, ChildOf(root)));
    }
    let foot = commands
        .spawn((
            ScreenDressing,
            Node {
                position_type: PositionType::Absolute,
                left: px(0),
                right: px(0),
                bottom: px(90.0 * s),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                row_gap: px(8.0 * s),
                ..default()
            },
            ChildOf(root),
        ))
        .id();
    // The launcher's layout: stage line, bar, percentage (`hlui::loading::place_foot` puts the foot
    // over HL's hint block and the percentage beside the bar).
    for (e, mut f) in &mut stage {
        f.font_size = (theme.params.bar_text * s * 0.8).into();
        commands.entity(e).insert((Node::default(), ChildOf(foot)));
    }
    ui_theme::spawn_progress(&mut commands, foot, &theme, s * 1.2, 0.0);
    commands.spawn((theme.text("", theme.params.bar_text * s * 0.8, theme.text, FontRole::Body), ScreenPercent, ChildOf(foot)));
    let corner = commands.spawn((ScreenDressing, Node { position_type: PositionType::Absolute, right: px(40.0 * s), bottom: px(34.0 * s), ..default() }, ChildOf(root))).id();
    ui_theme::spawn_spinner(&mut commands, corner, &theme, 90.0 * s);
}

fn update_screen(
    mut commands: Commands,
    r: Res<Readiness>,
    theme: Res<UiTheme>,
    mut playable: ResMut<Playable>,
    mut roots: Query<(Entity, &mut ScreenRoot, &mut BackgroundColor)>,
    mut stage: Query<&mut Text, (With<ScreenStage>, Without<ScreenPercent>)>,
    mut pct: Query<&mut Text, (With<ScreenPercent>, Without<ScreenStage>)>,
    mut bars: Query<&mut HlProgress>,
    dressing: Query<Entity, With<ScreenDressing>>,
) {
    let Ok((root, mut sr, mut bg)) = roots.single_mut() else { return };
    match sr.fade {
        None => {
            let line = r.stage_line();
            for mut t in &mut stage {
                if t.0 != line {
                    t.0.clone_from(&line);
                }
            }
            let f = r.fraction();
            let p = percent_label(f);
            for mut t in &mut pct {
                if t.0 != p {
                    t.0 = p.clone();
                }
            }
            for mut b in &mut bars {
                if (b.target - f).abs() > 1e-4 {
                    b.target = f;
                }
            }
            if r.playable() {
                // Control comes back as the black lifts (HL's FrontendFadeOut, out: 1 -> 0).
                sr.fade = Some(Instant::now());
                playable.0 = true;
                for e in &dressing {
                    commands.entity(e).despawn();
                }
                for mut t in &mut stage {
                    t.0.clear();
                }
            }
        }
        Some(t) => {
            let secs = theme.params.fade_out_s.max(0.01);
            let k = (t.elapsed().as_secs_f32() / secs).clamp(0.0, 1.0);
            let a = 1.0 - k * k * (3.0 - 2.0 * k);
            bg.0 = Color::srgba(0.0, 0.0, 0.0, a);
            if k >= 1.0 {
                commands.entity(root).despawn();
            }
        }
    }
}

/// "NN%" for a 0..1 progress fraction: clamped, NaN as 0, and never "-0%".
pub fn percent_label(f: f32) -> String {
    let p = if f.is_finite() { (f.clamp(0.0, 1.0) * 100.0).floor() } else { 0.0 };
    format!("{}%", p as u32)
}

#[cfg(test)]
mod tests {
    #[test]
    fn percent_never_negative_zero() {
        assert_eq!(super::percent_label(-0.0), "0%");
        assert_eq!(super::percent_label(-0.004), "0%");
        assert_eq!(super::percent_label(f32::NAN), "0%");
        assert_eq!(super::percent_label(0.456), "45%");
        assert_eq!(super::percent_label(1.7), "100%");
    }

    /// rc161: while the shader gate is the wait, the bar moves through its share as the backlog
    /// drains (a warm launch stood 106 s at one value), never past the next gate's start.
    #[test]
    fn bar_moves_while_shaders_compile() {
        let mut r = super::Readiness::new(false);
        for g in [super::Gate::World, super::Gate::Server, super::Gate::Placed, super::Gate::Grounded, super::Gate::Near, super::Gate::Textures] {
            r.ok[g as usize] = true;
        }
        r.note_work(0, 400);
        let start = r.fraction();
        r.note_work(0, 200);
        let half = r.fraction();
        r.note_work(0, 0);
        let drained = r.fraction();
        assert!(half > start && drained > half, "{start} {half} {drained}");
        assert!((half - start - 0.025).abs() < 1e-4, "half the shader share (0.05): {}", half - start);
        r.ok[super::Gate::Pipelines as usize] = true;
        assert!(r.fraction() >= drained - 1e-6, "the gate holding never moves the bar back");
        assert!(r.fraction() <= 0.99);
    }

    use super::*;

    /// A cold first run: the bar moves through the world's share as the initial set's tiers come in
    /// (it stood at 10-20% for minutes), never back when the set grows, and the line says what the
    /// one-time wait is, with its count.
    #[test]
    fn first_run_world_share_moves_and_says_so() {
        let mut r = Readiness::new(false);
        r.note_world((0, 100));
        assert_eq!(r.fraction(), 0.0);
        assert_eq!(r.stage_line(), Gate::World.stage(), "a warm load keeps its line");
        r.converting = true;
        assert_eq!(r.stage_line(), format!("{FIRST_RUN_STAGE} (0/100)"));
        r.note_world((50, 100));
        let half = r.fraction();
        assert!((half - 0.53 * 0.5).abs() < 1e-4, "{half}");
        r.note_world((50, 200));
        assert!(r.fraction() >= half, "a growing set never moves the bar back");
        r.ok[Gate::World as usize] = true;
        assert!((r.fraction() - 0.53).abs() < 1e-4, "the gate holding gives its whole share once");
        assert_eq!(r.stage_line(), Gate::Server.stage(), "the first-run line is the world's only");
    }

    /// A cold driver cache: the shader wait gets a quarter of the bar and says it is one-time; the
    /// re-weighting never moves the bar back.
    #[test]
    fn cold_shaders_get_their_share_and_say_so() {
        let mut r = Readiness::new(false);
        for g in [Gate::World, Gate::Server, Gate::Placed, Gate::Grounded, Gate::Near, Gate::Textures] {
            r.ok[g as usize] = true;
        }
        r.note_work(0, 270);
        assert_eq!(r.stage_line(), "Preparing shaders (270 left)");
        // Cold from the first slow compiles (seconds into the load).
        r.shaders_cold = true;
        assert_eq!(r.stage_line(), format!("{FIRST_RUN_SHADERS} (270 left)"));
        let start = r.fraction();
        assert!((start - 0.72).abs() < 1e-4, "{start}");
        r.note_work(0, 135);
        assert!((r.fraction() - (0.72 + 0.23 * 0.5)).abs() < 1e-4, "half the cold share: {}", r.fraction());
        // Shown once, the bar never goes back (here: the warm weights' 90%).
        r.shaders_cold = false;
        r.shown = r.fraction();
        r.shaders_cold = true;
        assert!(r.fraction() >= r.shown);
    }

    fn app(online: bool) -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(Readiness::new(online)).insert_resource(PipelinesWaiting::default()).add_systems(Update, track);
        app
    }

    fn frames(app: &mut App, n: usize) {
        for _ in 0..n {
            app.update();
        }
    }

    /// Online: nothing is playable while the server hasn't placed the body, however long the
    /// rest has been ready; once placed and standing, it is (and stays).
    #[test]
    fn online_waits_for_server_placement_then_ground() {
        let mut app = app(true);
        let me = app.world_mut().spawn((LocalPlayer, NetLoco::default(), Locomotion { grounded: false, ..Locomotion::IDLE })).id();
        app.world_mut().spawn(PlayerVisualReady);
        frames(&mut app, 20);
        let r = app.world().resource::<Readiness>();
        assert!(!r.playable());
        assert_eq!(r.pending(), Some(Gate::Server));
        assert!(r.holds(Gate::World) && r.holds(Gate::Character));

        // Server placed it (NetLoco ticks), the client gave it its body; still in the air.
        app.world_mut().entity_mut(me).insert((NetLoco { tick: 7, ..default() }, Character));
        frames(&mut app, 20);
        let r = app.world().resource::<Readiness>();
        assert!(!r.playable());
        assert_eq!(r.pending(), Some(Gate::Grounded));

        // Standing: grounded must hold GROUNDED_S.
        app.world_mut().entity_mut(me).insert(Locomotion { grounded: true, ..Locomotion::IDLE });
        frames(&mut app, 2);
        assert!(!app.world().resource::<Readiness>().playable());
        std::thread::sleep(std::time::Duration::from_secs_f32(GROUNDED_S + 0.05));
        frames(&mut app, 2);
        let r = app.world().resource::<Readiness>();
        assert!(r.playable(), "pending {:?}", r.pending());
        assert!(Gate::ALL.iter().all(|g| r.at[*g as usize].is_some()));
    }

    /// Held (the launcher's menus): nothing is tracked, however long it has been, and the hold
    /// never turns playable; `restart` (Play) clears it and tracking starts from zero.
    #[test]
    fn held_never_turns_playable_until_restart() {
        let mut app = app(false);
        {
            let mut r = app.world_mut().resource_mut::<Readiness>();
            r.held = true;
            // As if the menus had been up past the hard timeout.
            if let Some(t) = r.started.checked_sub(std::time::Duration::from_secs_f32(HARD_TIMEOUT_S + 10.0)) {
                r.started = t;
            }
        }
        app.world_mut().spawn((LocalPlayer, Character, Locomotion { grounded: true, ..Locomotion::IDLE }));
        app.world_mut().spawn(PlayerVisualReady);
        frames(&mut app, 5);
        let r = app.world().resource::<Readiness>();
        assert!(!r.playable());
        assert!(r.at.iter().all(Option::is_none));
        app.world_mut().resource_mut::<Readiness>().restart();
        assert!(!app.world().resource::<Readiness>().held);
        frames(&mut app, 2);
        std::thread::sleep(std::time::Duration::from_secs_f32(GROUNDED_S + 0.05));
        frames(&mut app, PIPELINES_QUIET_FRAMES as usize + 2);
        let r = app.world().resource::<Readiness>();
        assert!(r.playable(), "pending {:?}", r.pending());
        assert!(r.playable_at.is_some_and(|t| t < HARD_TIMEOUT_S));
    }

    /// Compiling pipelines hold the screen (until PIPELINES_QUIET_FRAMES quiet frames).
    #[test]
    fn pipelines_hold_the_screen() {
        let mut app = app(false);
        app.world_mut().spawn((LocalPlayer, Character, Locomotion { grounded: true, ..Locomotion::IDLE }));
        app.world_mut().spawn(PlayerVisualReady);
        app.world().resource::<PipelinesWaiting>().0.store(3, Ordering::Relaxed);
        frames(&mut app, 2);
        std::thread::sleep(std::time::Duration::from_secs_f32(GROUNDED_S + 0.05));
        frames(&mut app, 30);
        let r = app.world().resource::<Readiness>();
        assert!(!r.playable());
        assert_eq!(r.pending(), Some(Gate::Pipelines));
        app.world().resource::<PipelinesWaiting>().0.store(0, Ordering::Relaxed);
        frames(&mut app, PIPELINES_QUIET_FRAMES as usize + 1);
        assert!(app.world().resource::<Readiness>().playable());
    }

    fn age(app: &mut App, s: f32) {
        let mut r = app.world_mut().resource_mut::<Readiness>();
        if let Some(t) = r.started.checked_sub(std::time::Duration::from_secs_f32(s)) {
            r.started = t;
        }
    }

    /// RC44: past the give-up time the pipelines gate still holds while the waiting count keeps
    /// dropping, and gives up once it has not moved for PIPELINES_STALL_S.
    #[test]
    fn pipelines_give_up_only_when_stalled() {
        let mut app = app(false);
        app.world_mut().spawn((LocalPlayer, Character, Locomotion { grounded: true, ..Locomotion::IDLE }));
        app.world_mut().spawn(PlayerVisualReady);
        let waiting = app.world().resource::<PipelinesWaiting>().clone();
        waiting.0.store(400, Ordering::Relaxed);
        frames(&mut app, 2);
        std::thread::sleep(std::time::Duration::from_secs_f32(GROUNDED_S + 0.05));
        frames(&mut app, 2);
        // Well past the warm give-up (SETTLE_TIMEOUT_S), but compiles keep landing.
        for n in (30..40).rev() {
            age(&mut app, 4.0);
            waiting.0.store(n * 10, Ordering::Relaxed);
            frames(&mut app, 1);
        }
        let r = app.world().resource::<Readiness>();
        assert!(r.now() > SETTLE_TIMEOUT_S, "{}", r.now());
        assert_eq!(r.pending(), Some(Gate::Pipelines));
        assert!(r.stage_line().contains("300 left"), "{}", r.stage_line());
        // Nothing moves for longer than the stall window: give up.
        age(&mut app, PIPELINES_STALL_S + 1.0);
        frames(&mut app, 2);
        let r = app.world().resource::<Readiness>();
        assert!(r.playable(), "pending {:?}", r.pending());
    }

    #[test]
    fn drawn_histograms() {
        let mut bins = vec![0u32; 64];
        bins[0] = 1000;
        assert!(!drawn_histogram(&bins), "all below range: the black clear colour");
        bins[20] = 1000;
        assert!(drawn_histogram(&bins), "half black, half lit: drawn");
        bins[0] = 0;
        assert!(!drawn_histogram(&bins), "one flat luminance");
        bins[30] = 400;
        bins[41] = 200;
        assert!(drawn_histogram(&bins));
        assert!(!drawn_histogram(&[0; 64]));
    }

    /// rc88: a driver compile in flight (an 18-22 s cold surface compile) or one landing is
    /// progress, not a stall; with the rc87 rule only a drop or a slow compile counted.
    #[test]
    fn busy_driver_is_not_a_stall() {
        let last = (900, 4, 100);
        assert!(pipelines_progressed(900, last, 4, 100, 2, true), "two compiles in the driver");
        assert!(pipelines_progressed(905, last, 4, 101, 0, true), "a compile landed (more queued meanwhile)");
        assert!(!pipelines_progressed(900, last, 4, 100, 0, true), "nothing moving");
        assert!(!pipelines_progressed(900, last, 4, 100, 2, false), "rc87 rule");
        assert!(pipelines_progressed(899, last, 4, 100, 0, false) && pipelines_progressed(900, last, 5, 100, 0, false));
    }

    /// rc185-load: the load cap is up only while nothing is played, and never caps an uncapped
    /// session nor lowers RC36's cap; the system initialises in a World and lifts it once playable.
    #[test]
    fn load_cap_only_while_nothing_is_played() {
        use bevy::render::render_resource::openhl_pipelines::effective_cap;
        assert_eq!(load_cap_for(true, 8, false), 8);
        assert_eq!(load_cap_for(true, 8, true), 4, "half while the initial set loads");
        assert_eq!(load_cap_for(true, 3, true), 2, "never below 2");
        assert_eq!(load_cap_for(true, 1, true), 1, "never above the setting");
        assert_eq!(load_cap_for(false, 8, false), 0);
        assert_eq!(load_cap_for(true, 0, false), 0, "OPENHL_PIPELINE_LOAD_CONCURRENCY=0");
        assert_eq!(effective_cap(2, 0), 2, "in game: RC36");
        assert_eq!(effective_cap(2, 8), 8);
        assert_eq!(effective_cap(4, 1), 4, "never below the session cap");
        assert_eq!(effective_cap(0, 8), 0, "uncapped stays uncapped");
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(Readiness::new(false)).add_systems(Update, pipeline_load_cap);
        app.world_mut().resource_mut::<Readiness>().held = true;
        app.update();
        assert_eq!(bevy::render::render_resource::openhl_pipelines::load_cap(), load_concurrency());
        app.world_mut().resource_mut::<Readiness>().playable_at = Some(1.0);
        app.world_mut().resource_mut::<Readiness>().held = false;
        app.update();
        assert_eq!(bevy::render::render_resource::openhl_pipelines::load_cap(), 0);
    }

    /// rc88: the player's visible parts are collected under its visual (initialises in a World).
    #[test]
    fn player_parts_collect_visible_meshes_under_the_visual() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<PlayerParts>().add_systems(Update, collect_player_parts);
        let shown = app.world_mut().spawn((Mesh3d::default(), ViewVisibility::VISIBLE)).id();
        let culled = app.world_mut().spawn((Mesh3d::default(), ViewVisibility::default())).id();
        let _other = app.world_mut().spawn((Mesh3d::default(), ViewVisibility::VISIBLE)).id();
        app.world_mut().spawn(PlayerVisualReady).add_children(&[shown, culled]);
        app.update();
        assert_eq!(app.world().resource::<PlayerParts>().0, vec![shown]);
        let d = PlayerDrawable::default();
        assert!(d.all_drawn(), "nothing visible: nothing to wait for");
        d.0.0.store(3, Ordering::Relaxed);
        d.0.1.store(2, Ordering::Relaxed);
        assert!(!d.all_drawn());
    }
}
