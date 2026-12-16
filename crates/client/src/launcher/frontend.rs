//! The launcher's single app (docs/design/launcher.md): the game (`play::build`, `FrontEnd`
//! embedding) is built first, so the world, the chosen character, texture streaming and the
//! music all load from the moment the window opens; the launcher's screens sit on top.
//!
//! - **States** ([`GameState`]): `Launcher` (screens; the 3D camera is off, a 2D menu camera
//!   draws the UI; the world loads under a small per-frame budget so menus stay smooth) â‡„
//!   `Creator` (the creator on a preview avatar in a studio above the world, the 3D camera
//!   orbiting it) â†’ `Loading` (HL's loading screen; the full load budget; the 3D camera on
//!   behind it, so pipelines compile and textures stream for the real view) â†’ `InGame`.
//! - **Progress** ([`LoadProgress`]): the real work â€” prep (containers + world index), the
//!   streamer's initial tier set (each tier's phase), the selected character (avatar built
//!   and bound): only what can finish before Play; done = "Ready to play" and the bar hides.
//!   After Play the loading screen's bar is [`crate::loadscreen::Readiness`] (joined, placed,
//!   surroundings, shaders), which is held (not tracked) under the menus â€” weighted into one bar + a stage line.
//! - **Online**: the network client is armed on Play and connects once the world is loaded
//!   (its own `connect_when_ready` rule), in this same app.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::time::Instant;

use bevy::{
    prelude::*,
    transform::TransformSystems,
    ui::IsDefaultUiCamera,
    window::{CursorGrabMode, CursorIcon, CursorOptions, PrimaryWindow},
};
use shared::{Character, Locomotion, movement::FLOAT_HEIGHT};

use super::{
    GameState, Screen, TestMode, TestStep,
    prep::{PrepEvent, PrepJob},
    ui::{self, LauncherState, PanelSlot, Request},
};
use crate::{
    appearance::{AvatarVisual, LocalAppearance, creator::CreatorState},
    camera::{InputBlocked, LocalPlayer, OrbitCam},
    play::{PlayerVisual, PlayerVisualReady},
    ui_theme::{self, FontRole, HlProgress, UiTheme},
    world::{
        LevelPhase, LevelState,
        stream::{StreamSettings, WorldStream},
        tier::{TierKey, TierPhase, TierSettings, TierSystems, Tiers},
    },
};

/// Per-frame main-thread budget for tier spawning while the launcher's menus are up (ms).
const MENU_BUDGET_MS: f32 = 4.0;
/// Entities spawned per frame under the menus (their commands apply outside the time
/// budget): starts here, adapts to the frame time between the min and the cap.
const MENU_MAX_ENTITIES: usize = 200;
/// The floor of the adaptive rate. 120 under the menus (40 until 1.0.8): the frame time it backs
/// off on is mostly not the spawns' (shader compiles, the machine itself), and at the floor a
/// machine that never reaches `MENU_FRAME_OK_MS` loaded 40 entities a frame of a 170,000-entity set.
const MENU_MIN_ENTITIES: usize = 120;
const CREATOR_MIN_ENTITIES: usize = 40;
const MENU_MAX_ENTITIES_CAP: usize = 3000;
/// Frame times (ms) the adaptive spawn rate aims between.
const MENU_FRAME_OK_MS: f32 = 22.0;
const MENU_FRAME_SLOW_MS: f32 = 34.0;
/// The creator is interactive 3D (a character on a stage): it aims for well over 60 fps,
/// the world's loading behind it yields further.
const CREATOR_FRAME_OK_MS: f32 = 11.0;
const CREATOR_FRAME_SLOW_MS: f32 = 15.0;
/// Per-frame budget for material assignment + mesh tangent fixes under the menus (ms).
const MENU_MATERIAL_MS: f32 = 4.0;
/// The selected look not built this long after the world is in: the menus' bar stops waiting
/// for it (warned; the avatar's own reveal gives up 45 s after its build starts).
const CHARACTER_WAIT_S: f32 = 60.0;
/// Online: not placed this long after the connect started = the join failed (reported on the
/// loading screen). Before then the world is still loading (the net client connects once it is in).
const JOIN_TIMEOUT_S: f32 = 120.0;
/// Online, before the connect starts: the first load made no progress for this long = stalled
/// (render-129: a Low-tier cold home took 221 s to the world; the old fixed 120 s from Play
/// failed a load that was still moving). Longer than the streamer's own 180 s initial-set cap.
const JOIN_STALL_S: f32 = 240.0;
/// Online, before the connect starts: give up this long after Play even if progress still trickles.
const JOIN_CAP_S: f32 = 900.0;

/// What the online join watchdog says on the loading screen (see [`join_verdict`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoinVerdict {
    Wait,
    /// Still loading the world and it stalled (or hit [`JOIN_CAP_S`]).
    NeverStarted,
    NeverAnswered,
    NeverPlaced,
}

/// Progress-aware join watchdog (pure, tested): `since_connect` = seconds since the net client
/// started connecting (None while the world still loads), `idle` = seconds since the loading
/// progress last moved.
fn join_verdict(since_play: f32, since_connect: Option<f32>, idle: f32, connected: bool) -> JoinVerdict {
    match since_connect {
        Some(c) if c > JOIN_TIMEOUT_S => {
            if connected {
                JoinVerdict::NeverPlaced
            } else {
                JoinVerdict::NeverAnswered
            }
        }
        Some(_) => JoinVerdict::Wait,
        None if idle > JOIN_STALL_S || since_play > JOIN_CAP_S => JoinVerdict::NeverStarted,
        None => JoinVerdict::Wait,
    }
}

/// [`loading`]'s per-session watch for [`join_verdict`] (reset on each new loading screen).
#[derive(Default)]
struct JoinWatch {
    session: Option<Instant>,
    connect_at: Option<Instant>,
    signature: f32,
    moved_at: Option<Instant>,
}
/// Where the creator's preview stands: high above the world (nothing of it in view).
const STUDIO: Vec3 = Vec3::new(0.0, 3000.0, 0.0);

pub(super) fn run(settings: super::Settings, test: Option<TestMode>, launched: Instant, link: Option<super::link::Start>) -> anyhow::Result<()> {
    // Quality / texture pool / music volume / window: the env vars `play` reads.
    settings.apply_env();
    // rc183-load: the prep (install containers, world index) runs while the app builds, so the
    // world starts streaming behind the menus that much sooner (`OPENHL_EARLY_PREP=0`: after it).
    let early_prep = early_prep_enabled().then(|| PrepJob::start(settings.game_dir.clone()));
    let args = crate::play::parse(std::iter::once("--world".to_owned()))?;
    let mut app = App::new();
    let build_t0 = Instant::now();
    crate::play::build(&mut app, args, crate::play::Embed::FrontEnd)?;
    super::early(
        false,
        format!(
            "startup: app built in {:.0} ms (at {:.1} s; prep {}) | parts (ms): {}",
            build_t0.elapsed().as_secs_f32() * 1000.0,
            launched.elapsed().as_secs_f32(),
            if early_prep.is_some() { "running alongside" } else { "starts after the build (OPENHL_EARLY_PREP=0)" },
            crate::play::build_laps()
        ),
    );
    let v3 = super::v3();
    let screen = match &test {
        Some(TestMode { step: TestStep::Screen(s), .. }) => *s,
        // (`OPENHL_TEST_RETURNING=1`: the live check as a returning player, from the main menu.)
        Some(TestMode { step: TestStep::Live, .. }) if std::env::var("OPENHL_TEST_RETURNING").is_ok_and(|v| v == "1") => Screen::Main,
        Some(TestMode { step: TestStep::Sheet | TestStep::Live, .. }) => Screen::Login,
        Some(_) if v3 => Screen::Main,
        Some(_) => Screen::Character,
        None if std::env::var(super::START_SCREEN_ENV).ok().as_deref() == Some("character") => Screen::Character,
        // v3: a returning player (a remembered sign-in) starts on the main menu; the first run on
        // the account screen. No realms service: the main menu (PLAY opens the server list).
        None if v3 => {
            let realms = super::realms::url(settings.realms_url.as_deref()).is_some();
            let openhl = realms && super::realms::url(settings.realms_url.as_deref()).and_then(|b| crate::net::openhl::CentralAccount::load(&b)).is_some();
            if !realms || openhl || !crate::net::account::Sessions::load().sessions.is_empty() { Screen::Main } else { Screen::Login }
        }
        None => Screen::Login,
    };
    let game_dir = settings.game_dir.clone();
    let mut state = LauncherState::new(screen, settings, test);
    if let Some(start) = link {
        state.open_link(start);
    }
    app.insert_resource(state)
        .insert_resource(Front::new(launched, early_prep.unwrap_or_else(|| PrepJob::start(game_dir))))
        .add_plugins(FrontEndPlugin);
    match app.run() {
        AppExit::Success => Ok(()),
        AppExit::Error(code) => anyhow::bail!("launcher exited with error code {code}"),
    }
}

/// `OPENHL_EARLY_PREP=0`: the launcher's prep starts once the app is built (rc182 and before).
fn early_prep_enabled() -> bool {
    !std::env::var("OPENHL_EARLY_PREP").is_ok_and(|v| v.trim() == "0")
}

struct FrontEndPlugin;

impl Plugin for FrontEndPlugin {
    fn build(&self, app: &mut App) {
        // The playable gates (placement, near tiers, shaders) mean nothing under the menus: no
        // tracking, no 180 s "starting anyway" until Play (`enter_loading` restarts it).
        if let Some(mut r) = app.world_mut().get_resource_mut::<crate::loadscreen::Readiness>() {
            r.held = true;
        }
        // rc183-load: the menus' world goes where PLAY's character last stood (`lastspot`).
        let spot = app.world().get_resource::<LauncherState>().and_then(|ls| {
            let saved = super::lastspot::enabled().then(super::lastspot::load).flatten();
            super::lastspot::guess(saved, ls.settings.online, ls.settings.last_character.as_deref())
        });
        match &spot {
            Some(s) => {
                super::early(false, format!("launcher: the world loads behind the menus around {}'s last spot {:?} on {} (OPENHL_LAST_SPOT=0: the world's start)", s.character, s.feet, s.server));
                if let Some(mut f) = app.world_mut().get_resource_mut::<crate::world::stream::StreamFocus>() {
                    f.initial = Some(s.feet());
                }
            }
            None => super::early(false, "launcher: the world loads behind the menus around the world's start".to_string()),
        }
        app.insert_resource(super::lastspot::MenuSpot(spot));
        app.insert_resource(InputBlocked(true))
            // The catalog's common character parts decode in the background from the start.
            .init_resource::<crate::appearance::PreloadParts>()
            .insert_resource(crate::audio::MusicMenu(true))
            // The streaming overlay (F5) starts hidden behind the menus.
            .insert_resource(StreamSettings { overlay: false, ..default() })
            .init_resource::<LoadProgress>()
            .add_message::<super::InGameSettings>()
            .add_message::<super::ExitToMenu>()
            // Exit to Main Menu: take the request, then the teardown (exclusive: it despawns the
            // session's entities and spawns the parked body in one go).
            //
            // The teardown runs in `Last`: `crate::net::NetSet` (PreUpdate / Update / PostUpdate /
            // the fixed schedules) is gated on `NetSettings`, and a set's run condition is
            // evaluated once per schedule run, so removing the resource in the middle of Update
            // let the set's later systems run without it (frontend-7: `status_line`'s
            // `Res<NetSettings>` failed validation, a panic). In `Last` every net schedule of the
            // frame is done, and the next frame evaluates the condition afresh.
            .add_systems(Update, take_exit_request)
            .add_systems(Last, run_exit.run_if(resource_exists::<Exiting>))
            // RC83: a server this launcher hosts stops with it (window closed or Quit).
            .add_systems(Last, stop_hosted_on_exit)
            .add_systems(Last, super::lastspot::track)
            // After leaving a dungeon session the world swaps back to the Overland with the
            // dungeons module's own staged release-then-load, which only runs in an online session
            // (`NetSet`): the menus run it themselves while offline.
            .add_systems(
                Update,
                crate::dungeons::travel::run_swap
                    .run_if(resource_exists::<crate::dungeons::travel::StagedSwap>)
                    .run_if(not(resource_exists::<crate::net::NetSettings>)),
            )
            .add_systems(Startup, (spawn_menu_camera, super::flush_early_logs))
            .add_systems(
                Update,
                (poll_prep, default_look, load_look, park_at_start, update_progress, launcher_root, show_progress, poll_pack_gate, handle_requests, take_in_game_settings, apply_settings, sync_cameras, hide_game_ui, test_driver)
                    .chain(),
            )
            .add_systems(Update, (menu_budget.before(TierSystems), menu_frames, cursor_policy))
            .add_systems(
                Update,
                (ui::link_handoff, ui::poll_jobs, super::shell::tick, ui::escape_back, ui::keyboard, ui::clicks, ui::scroll_list, super::shell::scroll_bars, ui::hl_watch, ui::redraw, super::menu::flow_line, super::menu::btn_visuals, super::menu::update_glow, super::menu::nav_visuals, super::shell::row_visuals, super::shell::reveal)
                    .chain()
                    .after(launcher_root)
                    .before(handle_requests)
                    .run_if(in_state(GameState::Launcher)),
            )
            .add_systems(OnExit(GameState::Launcher), despawn::<LauncherRoot>)
            .add_systems(OnEnter(GameState::Creator), enter_creator)
            .add_systems(Update, (creator_cover, creator_done, creator_tour).chain().run_if(in_state(GameState::Creator)))
            .add_systems(PostUpdate, studio_camera.after(crate::camera::follow).before(TransformSystems::Propagate).run_if(in_state(GameState::Creator)))
            .add_systems(OnExit(GameState::Creator), exit_creator)
            .add_systems(OnEnter(GameState::Loading), enter_loading)
            .add_systems(Update, loading.run_if(in_state(GameState::Loading)))
            .add_systems(OnEnter(GameState::InGame), enter_ingame)
            .add_systems(Update, (fade, net_failure, disconnect_test_shots))
            // HL's menu buttons everywhere the front end draws one (menus and the in-game
            // Disconnected panel), their hover animations, and the animated backdrop.
            .add_systems(Update, (super::menu_button::materialize, super::menu_button::bind_button_fx, super::menu_button::test_hover, super::menu_button::hover_anims, super::menu_button::run_button_fx).chain())
            .add_systems(Update, animate_backdrop.run_if(in_state(GameState::Launcher)));
    }
}

/// RC83: the app is exiting: the hosted server (if any) saves and stops first.
fn stop_hosted_on_exit(mut exits: MessageReader<AppExit>, state: Option<ResMut<LauncherState>>) {
    if exits.read().next().is_none() {
        return;
    }
    if let Some(mut st) = state
        && let Some(mut h) = st.servers.host.take()
    {
        info!("host: the launcher is closing; stopping the hosted server");
        h.stop();
    }
}

// ---------------------------------------------------------------------------
// Bookkeeping
// ---------------------------------------------------------------------------

/// Front-end progress and timings.
#[derive(Resource)]
pub(super) struct Front {
    launched: Instant,
    prep: Option<PrepJob>,
    prep_stage: &'static str,
    prep_frac: f32,
    prep_done: bool,
    /// This launch re-prepares the world after a cache format upgrade (`PrepEvent::Upgrading`).
    reprep: bool,
    world_sent: bool,
    window_s: Option<f32>,
    theme_s: Option<f32>,
    prep_s: Option<f32>,
    world_ready_s: Option<f32>,
    play_s: Option<f32>,
    ingame_s: Option<f32>,
    loading_since: Option<Instant>,
    fade_started: Option<Instant>,
    creator_request: Option<(Option<String>, Option<String>)>,
    /// Frame times (ms) while the launcher's menus were up, for the smoothness report.
    menu_frames: Vec<f32>,
    creator_frames: Vec<f32>,
    /// RC83: the loading screen's frame times.
    loading_frames: Vec<f32>,
    progress_at: Option<Instant>,
}

impl Front {
    /// "frames N, p50 x ms, p95 y ms, max z ms" of the menu frames.
    fn menu_frame_summary(&self) -> String {
        let mut out = frame_summary("menu", &self.menu_frames);
        if !self.creator_frames.is_empty() {
            out.push_str(" || ");
            out.push_str(&frame_summary("creator", &self.creator_frames));
        }
        out
    }
}

/// "<what> frames N | p50 .. p95 .. p99 .. max .." of frame times (ms).
fn frame_summary(what: &str, frames: &[f32]) -> String {
    let mut v = frames.to_vec();
    if v.is_empty() {
        return format!("no {what} frames");
    }
    v.sort_by(f32::total_cmp);
    let at = |q: f32| v[((v.len() - 1) as f32 * q).round() as usize];
    // RC83: how many frames a player would feel as a stall.
    let over = v.iter().filter(|&&ms| ms > 100.0).count();
    format!("{what} frames {} | p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms, max {:.1} ms, over 100 ms {over}", v.len(), at(0.5), at(0.95), at(0.99), v[v.len() - 1])
}

/// Seconds between `launcher: menus up` frame-time summaries while the menus are up (the full
/// summary used to come only with Play; a session closed from the menus logged none).
const MENU_FRAME_REPORT_S: f32 = 15.0;

fn menu_frames(mut front: ResMut<Front>, time: Res<Time<Real>>, state: Res<State<GameState>>, theme: Res<UiTheme>, mut creator_since: Local<Option<Instant>>, mut report_at: Local<Option<Instant>>) {
    let ms = time.delta_secs() * 1000.0;
    // System sleep is no frame of the menus or the loading screen.
    if crate::perf::suspended(time.delta_secs()) {
        return;
    }
    match state.get() {
        GameState::Launcher if theme.settled() && front.window_s.is_some_and(|w| front.now() - w > 2.0) => {
            front.menu_frames.push(ms);
            // The main thread is also the window's message pump: long frames here mean a cursor
            // and clicks that lag (and on Windows no cursor at all while a frame runs, as winit's
            // window class has none), so the distribution is logged while the menus are up.
            if report_at.get_or_insert_with(Instant::now).elapsed().as_secs_f32() >= MENU_FRAME_REPORT_S {
                *report_at = Some(Instant::now());
                info!("launcher: menus up at {:.1} s: {}", front.now(), frame_summary("menu", &front.menu_frames));
            }
        }
        // Skip the creator's first second (the preview's first build and pipeline compiles).
        GameState::Creator => {
            if creator_since.get_or_insert_with(Instant::now).elapsed().as_secs_f32() > 1.0 {
                front.creator_frames.push(ms);
            }
        }
        // RC83: the loading screen's frames, summed up once the game is in.
        GameState::Loading => {
            *creator_since = None;
            front.loading_frames.push(ms);
        }
        GameState::InGame if !front.loading_frames.is_empty() => {
            info!("launcher: loading screen: {}", frame_summary("loading", &front.loading_frames));
            front.loading_frames.clear();
        }
        _ => *creator_since = None,
    }
}

impl Front {
    fn new(launched: Instant, prep: PrepJob) -> Self {
        Front {
            launched,
            prep: Some(prep),
            prep_stage: "Opening the game files",
            prep_frac: 0.0,
            prep_done: false,
            reprep: false,
            world_sent: false,
            window_s: None,
            theme_s: None,
            prep_s: None,
            world_ready_s: None,
            play_s: None,
            ingame_s: None,
            loading_since: None,
            fade_started: None,
            creator_request: None,
            menu_frames: vec![],
            creator_frames: vec![],
            loading_frames: vec![],
            progress_at: None,
        }
    }

    fn now(&self) -> f32 {
        self.launched.elapsed().as_secs_f32()
    }
}

/// The real background work, weighted into one number (and a stage line for the bar).
#[derive(Resource, Default, Debug)]
pub(super) struct LoadProgress {
    pub prep: f32,
    pub world: f32,
    pub textures: f32,
    pub character: f32,
    pub total: f32,
    pub stage: String,
    pub world_ready: bool,
    pub character_ready: bool,
    pub textures_settled: bool,
    /// Everything the menus' bar counts is done (prep, world initial set, the selected look):
    /// the bar shows done and hides; the rest is the loading screen's, after Play.
    pub menu_ready: bool,
    /// Since when the world is in but the selected look isn't (see `CHARACTER_WAIT_S`).
    character_wait: Option<Instant>,
    character_warned: bool,
    max_wanted: usize,
    tex_peak: usize,
    tiers_ready: usize,
    tiers_wanted: usize,
}

fn poll_prep(mut front: ResMut<Front>, mut state: ResMut<LauncherState>, mut load: MessageWriter<crate::world::stream::LoadWorld>, theme: Res<UiTheme>) {
    let now = front.now();
    front.window_s.get_or_insert(now);
    if theme.settled() && front.theme_s.is_none() {
        front.theme_s = Some(now);
    }
    if state.retry_prep {
        state.retry_prep = false;
        front.prep = Some(PrepJob::start(state.settings.game_dir.clone()));
        front.prep_done = false;
    }
    let Some(job) = front.prep.as_ref() else { return };
    for ev in job.poll() {
        match ev {
            PrepEvent::Stage(s, f) => {
                front.prep_stage = s;
                front.prep_frac = f;
            }
            PrepEvent::Upgrading { from } => {
                front.reprep = true;
                info!("launcher: cache upgrade from format {from}; showing the one-time re-preparing message");
            }
            PrepEvent::Done { ms } => {
                front.prep_done = true;
                front.prep_frac = 1.0;
                front.prep_s = Some(now);
                info!("launcher: prep done in {ms:.0} ms (at {now:.1} s)");
            }
            PrepEvent::Failed(e) => {
                // A full disk or a missing install is the player's to fix; anything else is offered as a report.
                crate::release::autoreport::setup_failed(&e);
                error!("launcher: prep failed: {e}");
                state.prep_error = Some(e);
                state.dirty = true;
                front.prep = None;
                return;
            }
        }
    }
    if front.prep_done && !front.world_sent {
        front.world_sent = true;
        front.prep = None;
        let dir = crate::world::direct::world_dir().or_else(|| crate::world::stream::resolve_world(None).ok().flatten());
        match dir {
            Some(dir) => {
                info!("launcher: streaming the world from {} behind the menus", dir.display());
                load.write(crate::world::stream::LoadWorld { dir });
            }
            None => {
                crate::release::autoreport::setup_failed("no world.json (runtime world or cache)");
                state.prep_error = Some("no world.json (runtime world or cache)".into());
                state.dirty = true;
            }
        }
    }
}

/// The selected character becomes the local look: the parked player's avatar builds (and
/// its textures load) in the background while the menus are up.
fn load_look(
    mut commands: Commands,
    mut state: ResMut<LauncherState>,
    local: Option<ResMut<LocalAppearance>>,
    mut visuals: Query<&mut shared::appearance::Appearance, (With<PlayerVisual>, With<AvatarVisual>)>,
) {
    if !state.look_dirty {
        return;
    }
    state.look_dirty = false;
    let Some(name) = state.selected_character() else { return };
    // M8: an account's character comes with its server-side look.
    match state.selected_look() {
        Ok(look) => {
            // The parked player's visual becomes an avatar on a frame of its own
            // (`appearance::adopt_local`, through commands). On the first frames it isn't one
            // yet: had the look been set only on the resource then, the visual kept the default
            // student it adopted, the chosen look was never built, and the menu bar stopped at
            // 94% ("Dressing your character") for good (testqueue / owner play-test,
            // 2026-10-04). Try again next frame until the visual exists to take it.
            if visuals.is_empty() {
                state.look_dirty = true;
            } else {
                info!("launcher: local look \"{name}\" (building in the background)");
            }
            for mut v in &mut visuals {
                if *v != look {
                    *v = look.clone();
                }
            }
            match local {
                Some(mut l) => l.0 = look,
                None => commands.insert_resource(LocalAppearance(look)),
            }
        }
        Err(e) => state.status = format!("{e:#}"),
    }
}

/// Until play starts, the parked body waits at world.json's start (no physics), so the
/// camera-driven work (texture streaming, LOD, area streaming) already looks at the spawn.
/// (Once per parked body: Exit to Main Menu brings back a fresh one.)
/// v3: the quick default character's look once the account is known (the catalog's quick preset,
/// body and preset picked from the account's name so two new players rarely match).
fn default_look(mut ls: ResMut<LauncherState>, catalog: Option<Res<crate::appearance::catalog::Catalog>>) {
    if !ls.v3 || ls.default_look.is_some() || ls.account.is_none() {
        return;
    }
    let Some(c) = catalog else { return };
    let name = ls.account.as_ref().map(|a| a.session.account()).unwrap_or_default();
    let seed = name.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let gender = if seed % 2 == 0 { shared::appearance::Gender::Female } else { shared::appearance::Gender::Male };
    ls.default_look = Some(c.preset_look(gender, (seed / 2 % 4) as u8 + 1));
}

fn park_at_start(
    level: Res<LevelState>,
    state: Res<State<GameState>>,
    spot: Option<Res<super::lastspot::MenuSpot>>,
    mut player: Query<(Entity, &mut Transform), (With<LocalPlayer>, Without<Character>)>,
    mut parked: Local<Option<Entity>>,
) {
    if !matches!(state.get(), GameState::Launcher | GameState::Creator) {
        return;
    }
    // rc183-load: where PLAY's character last stood (`lastspot`), else the world's start.
    // (Parked at the same moment as at the start: once the world's start is known.)
    let Some(start) = level.player_start else { return };
    let remembered = spot.as_ref().and_then(|s| s.0.as_ref()).map(|s| (s.feet(), s.yaw));
    let (feet, yaw) = remembered.unwrap_or(start);
    for (e, mut tf) in &mut player {
        if *parked == Some(e) {
            continue;
        }
        tf.translation = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        tf.rotation = Quat::from_rotation_y(yaw);
        *parked = Some(e);
    }
}

/// RC83: the GI bake's per-frame budget under the menus (ms; `None`: the tier's).
fn menu_gi_ms() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_MENU_GI_MS").ok().and_then(|v| v.trim().parse::<f32>().ok()) {
        Some(ms) if ms <= 0.0 => None,
        Some(ms) => Some(ms),
        None => Some(MENU_GI_MS),
    })
}

/// The default of [`menu_gi_ms`].
const MENU_GI_MS: f32 = 6.0;

fn menu_budget(
    mut commands: Commands,
    state: Res<State<GameState>>,
    stream: Option<Res<WorldStream>>,
    settings: Res<StreamSettings>,
    mut tier: ResMut<TierSettings>,
    material_budget: Option<Res<crate::hlmaterial::ApplyBudget>>,
    time: Res<Time<Real>>,
    mut rate: Local<f32>,
    // Hardware scaling (crate::hw, hardware-scaling.md §1): the loading screen's material budget
    // and frame-pacing targets come from the tier.
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    mut load_pace: Local<f32>,
    mut floor_dt: Local<f32>,
    render_q: Option<Res<crate::render::RenderSettings>>,
    gi_budget: Option<Res<crate::render::gi::GiMenuBudget>>,
) {
    // (The physics simulation keeps running under the menus: pausing it while thousands of
    // static colliders stream in leaves avian a backlog that crawls for minutes after Play.)
    let menus = matches!(state.get(), GameState::Launcher | GameState::Creator);
    // Material assignment budget: the menus' 4 ms; behind the loading screen the tier's budget
    // (it used to be unbounded there: the per-mesh tangent pass alone made 50-200 ms frames);
    // in game unlimited, as before.
    // `OPENHL_HW_LOAD_PACE=1`: frame-paced loading-screen budgets + a material budget (RC19
    // checkpoint: off until measured; the default is the fixed budgets as shipped).
    let paced = crate::hw::load_pace_enabled(render_q.as_deref().map_or(crate::render::Quality::High, |r| r.quality));
    let want = match state.get() {
        GameState::Launcher | GameState::Creator => Some(MENU_MATERIAL_MS),
        GameState::Loading if paced => Some(knobs.as_deref().map_or(12.0, |k| k.0.loading_material_ms)),
        GameState::Loading | GameState::InGame => None,
    };
    match (want, material_budget.as_deref()) {
        (Some(ms), Some(b)) if (b.0 - ms).abs() > 0.01 => commands.insert_resource(crate::hlmaterial::ApplyBudget(ms)),
        (Some(ms), None) => commands.insert_resource(crate::hlmaterial::ApplyBudget(ms)),
        (None, Some(_)) => commands.remove_resource::<crate::hlmaterial::ApplyBudget>(),
        _ => {}
    }
    // RC83: the GI bake under the menus gets a small slice of each frame (it ran 30 ms + a whole
    // slice, 60-110 ms frames for ~18 s, owner log 2026-11-15); the loading screen and the game keep
    // the tier's budget. `OPENHL_MENU_GI_MS` sets it (0 = the tier's).
    let gi = menu_gi_ms().filter(|_| menus);
    match (gi, gi_budget.as_deref()) {
        (Some(ms), Some(b)) if (b.0 - ms).abs() > 0.01 => commands.insert_resource(crate::render::gi::GiMenuBudget(ms)),
        (Some(ms), None) => commands.insert_resource(crate::render::gi::GiMenuBudget(ms)),
        (None, Some(_)) => commands.remove_resource::<crate::render::gi::GiMenuBudget>(),
        _ => {}
    }
    let Some(ws) = stream else { return };
    // (Past the initial set the rest of the wanted tiers keep the menus' budgets until Play.)
    if ws.initial_ready && !menus {
        return;
    }
    // Under the menus the spawn rate adapts to the frame time (the spawned entities' commands
    // and what follows them cost outside the tier budget): more while frames stay under
    // MENU_FRAME_OK_MS, backing off quickly above MENU_FRAME_SLOW_MS.
    let dt = time.delta_secs() * 1000.0;
    if *rate == 0.0 {
        *rate = MENU_MAX_ENTITIES as f32;
    }
    let creator = *state.get() == GameState::Creator;
    let (ok, slow, floor) = if creator { (CREATOR_FRAME_OK_MS, CREATOR_FRAME_SLOW_MS, CREATOR_MIN_ENTITIES) } else { (MENU_FRAME_OK_MS, MENU_FRAME_SLOW_MS, MENU_MIN_ENTITIES) };
    // What this machine's menu frames cost with the rate at its floor (a stall is not a frame).
    if menus && !creator && *rate <= floor as f32 {
        let sample = dt.min(if *floor_dt > 0.0 { *floor_dt * 2.0 } else { MENU_FLOOR_FRAME_MAX_MS });
        *floor_dt = if *floor_dt > 0.0 { *floor_dt + (sample - *floor_dt) * 0.1 } else { sample };
    }
    // (Once Play is available the fixed band stands again: what loads behind the set can take its time.)
    let (ok, slow) = if creator || ws.initial_ready { (ok, slow) } else { menu_frame_band(ok, slow, *floor_dt) };
    if menus {
        if dt < ok {
            *rate = (*rate * 1.08).min(MENU_MAX_ENTITIES_CAP as f32);
        } else if dt > slow {
            *rate = (*rate * 0.7).max(floor as f32);
        }
    }
    let (ms, n) = if creator {
        // (Interactive 3D: a fixed slice per frame, as before.)
        (MENU_BUDGET_MS, *rate as usize)
    } else if menus {
        menu_load_budget(dt, *rate)
    } else if !paced {
        (settings.initial_budget_ms, settings.initial_max_entities)
    } else {
        // The loading screen after Play: the tier's budgets, paced on the frame time like the
        // standalone initial load (`stream::pace_step`) so the screen keeps animating at 60 fps
        // instead of fixed 25 ms / 20,000-entity frames (owner 2026-10-11: "really laggy while
        // the game loads").
        *load_pace = crate::world::stream::pace_step(*load_pace, dt, settings.pace_ok_ms, settings.pace_slow_ms, settings.pace_start);
        (settings.steady_budget_ms + (settings.initial_budget_ms - settings.steady_budget_ms).max(0.0) * *load_pace, ((settings.initial_max_entities as f32 * *load_pace) as usize).max(200))
    };
    if tier.frame_budget_ms != ms || tier.max_entities_per_frame != n {
        tier.frame_budget_ms = ms;
        tier.max_entities_per_frame = n;
    }
}

/// The menus' tier budgets (ms, entities) for a frame that took `dt_ms`: [`MENU_BUDGET_MS`] and
/// `rate` entities per 60 fps frame of real time, not per frame drawn. A machine whose menu frames
/// run long for any other reason kept 4 ms and 40 entities a frame (the 1.0.8 laptop at 7 fps:
/// 28 ms of tier work a second), and its first load ran into the 180 s cap on every launch.
fn menu_load_budget(dt_ms: f32, rate: f32) -> (f32, usize) {
    let frames = (dt_ms / MENU_FRAME_MS).clamp(1.0, MENU_BUDGET_MAX_FRAMES);
    (MENU_BUDGET_MS * frames, (rate * frames) as usize)
}

/// The frame times (ms) the menus' spawn rate aims between: the fixed band, or on a machine whose
/// frames run longer than that with the rate at its floor (`floor_ms`, 0 = not measured), a quarter
/// to a half over those. The frame time is only partly the spawns': the 1.0.8 rule sat at the floor
/// for the whole load wherever a menu frame over a loaded world never came under
/// `MENU_FRAME_SLOW_MS`, which is every machine the load is slow on.
fn menu_frame_band(ok: f32, slow: f32, floor_ms: f32) -> (f32, f32) {
    let floor_ms = floor_ms.min(MENU_FLOOR_FRAME_MAX_MS);
    (ok.max(floor_ms * 1.25), slow.max(floor_ms * 1.5))
}

/// The longest floor frame the band follows (ms): past it the rate stays at its floor.
const MENU_FLOOR_FRAME_MAX_MS: f32 = 100.0;

/// A 60 fps frame (ms), and how many of them one long frame's budgets may stand for.
const MENU_FRAME_MS: f32 = 1000.0 / 60.0;
const MENU_BUDGET_MAX_FRAMES: f32 = 6.0;

fn tier_fraction(phase: TierPhase, collide_pending: bool) -> f32 {
    match phase {
        TierPhase::Queued => 0.0,
        TierPhase::Parsing => 0.15,
        TierPhase::Loading => 0.35,
        TierPhase::Preparing => 0.6,
        TierPhase::Spawning => 0.8,
        TierPhase::Layers => 0.9,
        TierPhase::Ready if collide_pending => 0.95,
        TierPhase::Ready | TierPhase::Failed => 1.0,
    }
}

fn update_progress(
    mut front: ResMut<Front>,
    mut p: ResMut<LoadProgress>,
    stream: Option<Res<WorldStream>>,
    tiers: Res<Tiers>,
    level: Res<LevelState>,
    tex: Option<Res<crate::texstream::TexStream>>,
    mats: Res<crate::hlmaterial::Progress>,
    look: Option<Res<LocalAppearance>>,
    avatars: Query<(&AvatarVisual, &shared::appearance::Appearance), With<PlayerVisual>>,
    anims: Option<Res<crate::anim::AnimLibrary>>,
    ls: Res<LauncherState>,
) {
    p.prep =if front.prep_done { 1.0 } else { front.prep_frac };
    // 4 Hz is plenty for a progress bar (the tier scan is per region).
    if front.progress_at.is_some_and(|t| t.elapsed().as_secs_f32() < 0.25) {
        return;
    }
    front.progress_at = Some(Instant::now());
    // World: the streamer's wanted tiers (the initial set), each by its load phase.
    let (mut sum, mut wanted, mut ready) = (0.0f32, 0usize, 0usize);
    if let Some(ws) = &stream {
        let loaded: std::collections::HashMap<&TierKey, (TierPhase, bool)> = tiers.iter().map(|t| (&t.key, (t.phase, t.is_settled()))).collect();
        for r in &ws.regions {
            let Some(w) = r.want else { continue };
            // (Only what holds the initial set: the rest streams in behind it.)
            if !ws.initial_ready && ws.initial_wait(r, &tiers).is_none() {
                continue;
            }
            wanted += 1;
            let f = loaded.get(&TierKey { region: r.key.clone(), tier: w }).map_or(0.0, |(phase, settled)| tier_fraction(*phase, r.collide && !settled));
            sum += f;
            if f >= 1.0 {
                ready += 1;
            }
        }
        p.max_wanted = p.max_wanted.max(wanted);
        p.world_ready = ws.initial_ready;
    }
    p.tiers_ready = ready;
    p.tiers_wanted = p.max_wanted.max(wanted);
    // Until the streamer's texture survey is done, the full initial set isn't known yet (only
    // always-loaded and area-driven regions are wanted): that part counts as at most half.
    let survey = stream.as_ref().is_some_and(|ws| ws.survey_pending());
    let frac = if p.tiers_wanted > 0 { sum / p.tiers_wanted as f32 } else { 0.0 };
    p.world = if p.world_ready {
        1.0
    } else if survey {
        (frac * 0.5).min(0.5)
    } else {
        frac.min(0.99)
    };
    if p.world_ready && front.world_ready_s.is_none() {
        front.world_ready_s = Some(front.now());
        info!("launcher: world initial set ready at {:.1} s", front.now());
    }
    // Textures: loads in flight (texture streaming + material jobs) against the peak seen.
    let pending = tex.as_ref().map_or(0, |t| t.stats.outstanding + t.stats.loads_in_flight) + mats.pending;
    p.tex_peak = p.tex_peak.max(pending);
    p.textures = if !p.world_ready { 0.0 } else if p.tex_peak == 0 { 1.0 } else { 1.0 - pending as f32 / p.tex_peak as f32 };
    p.textures_settled = p.world_ready && pending < 8;
    // Character: the chosen look built and bound on the parked player, animations compiled.
    let anims_ok = anims.as_ref().is_none_or(|a| a.settled());
    p.character_ready = match (&look, avatars.iter().next()) {
        (Some(l), Some((av, a))) => av.ready && !av.loading && av.built.as_ref() == Some(a) && *a == l.0 && anims_ok,
        _ => false,
    };
    p.character = if p.character_ready {
        1.0
    } else if look.is_some() {
        0.4
    } else {
        0.0
    };
    // The menus' bar counts only what can finish before Play: prep, the world's initial set
    // and, once a character is selected, its look. Texture streaming goes on behind the menus
    // for as long as the camera keeps finding more (it is the loading screen's business, with
    // placement, near tiers and shaders: crate::loadscreen, after Play); counting it here, or
    // waiting on a look that is not coming, left the bar short of 100% for good, which read as
    // "still loading" and kept the player from pressing Play.
    let want_character = look.is_some() || ls.selected_character().is_some();
    // A look that never settles must not hold the bar either (the loading screen still waits
    // for it, capped, after Play): after CHARACTER_WAIT_S with the world in, the menus call it
    // done and the log says what was missing.
    let mut character_ok = p.character_ready;
    if !want_character || p.character_ready || !p.world_ready {
        p.character_wait = None;
    } else {
        let since = *p.character_wait.get_or_insert_with(Instant::now);
        if since.elapsed().as_secs_f32() > CHARACTER_WAIT_S {
            character_ok = true;
            if !p.character_warned {
                p.character_warned = true;
                let detail = match (&look, avatars.iter().next()) {
                    (None, _) => "no local look set".to_owned(),
                    (Some(_), None) => "the parked player has no avatar".to_owned(),
                    (Some(l), Some((av, a))) => format!(
                        "avatar ready {} loading {} built-is-shown {} shown-is-selected {} animations settled {anims_ok}",
                        av.ready,
                        av.loading,
                        av.built.as_ref() == Some(a),
                        *a == l.0
                    ),
                };
                warn!("launcher: the selected character's look isn't ready {CHARACTER_WAIT_S:.0} s after the world ({detail}); the menus' bar shows ready anyway");
            }
        }
    }
    p.menu_ready = front.prep_done && p.world_ready && (!want_character || character_ok);
    p.total = if p.menu_ready {
        1.0
    } else if want_character {
        (0.08 * p.prep + 0.8 * p.world + 0.12 * p.character).min(0.99)
    } else {
        ((0.08 * p.prep + 0.8 * p.world) / 0.88).min(0.99)
    };
    p.stage = if !front.prep_done {
        front.prep_stage.to_owned()
    } else if !p.world_ready {
        if p.tiers_wanted == 0 || level.phase == LevelPhase::Idle {
            "Reading the world".into()
        } else {
            // After a cache upgrade the areas are rebuilt from the install, which takes longer
            // than a normal load: say why, once (later launches find the new cache).
            let what = if front.reprep { "Re-preparing the castle and grounds for this OpenHL version, one time only" } else { "Loading the castle and grounds" };
            if survey { format!("{what} ({} areas)", p.tiers_ready) } else { format!("{what} ({}/{} areas)", p.tiers_ready, p.tiers_wanted) }
        }
    } else if want_character && !p.character_ready {
        "Dressing your character".into()
    } else {
        "Ready to play".into()
    };
}

// ---------------------------------------------------------------------------
// Cameras and visibility
// ---------------------------------------------------------------------------

#[derive(Component)]
struct MenuCamera;

fn spawn_menu_camera(mut commands: Commands) {
    commands.spawn((MenuCamera, Camera2d, Camera { order: 10, clear_color: ClearColorConfig::Custom(Color::BLACK), ..default() }, IsDefaultUiCamera));
}

/// One camera renders at a time (so the UI needs no compositing): the 2D menu camera in
/// the launcher's screens, the play camera everywhere else. The UI follows whichever it is.
fn sync_cameras(
    mut commands: Commands,
    state: Res<State<GameState>>,
    mut menu: Query<(Entity, &mut Camera, Has<IsDefaultUiCamera>), (With<MenuCamera>, Without<OrbitCam>)>,
    mut world: Query<(Entity, &mut Camera, Has<IsDefaultUiCamera>), (With<OrbitCam>, Without<MenuCamera>)>,
) {
    let world_on = !matches!(state.get(), GameState::Launcher);
    for (e, mut cam, marked) in &mut menu {
        if cam.is_active == world_on {
            cam.is_active = !world_on;
        }
        if marked == world_on {
            if world_on {
                commands.entity(e).remove::<IsDefaultUiCamera>();
            } else {
                commands.entity(e).insert(IsDefaultUiCamera);
            }
        }
    }
    for (e, mut cam, marked) in &mut world {
        if cam.is_active != world_on {
            cam.is_active = world_on;
        }
        if marked != world_on {
            if world_on {
                commands.entity(e).insert(IsDefaultUiCamera);
            } else {
                commands.entity(e).remove::<IsDefaultUiCamera>();
            }
        }
    }
}

/// The play HUD only in game.
fn hide_game_ui(state: Res<State<GameState>>, mut hud: Query<&mut Visibility, With<crate::play::Hud>>) {
    let want = if *state.get() == GameState::InGame { Visibility::Inherited } else { Visibility::Hidden };
    for mut v in &mut hud {
        if *v != want {
            *v = want;
        }
    }
}

/// The OS cursor and the input hold under the front end, asserted every frame outside
/// [`GameState::InGame`] and logged on every change (owner play-test 2026-10-12, RC21: "my mouse
/// does not render on the client so I cannot click anything", from the first menu on).
///
/// The menus, the creator and the loading screen are mouse-driven: there the cursor is always
/// visible and never grabbed, and [`InputBlocked`] always holds (the play camera's `cursor_grab`
/// and the on-foot input read it). Whatever else changes them under the front end is undone here,
/// with a WARN naming the state, before winit applies the frame's cursor options
/// (`bevy_winit`'s `changed_windows`, in `Last`). The known case: an in-game screen's key toggle
/// that ran under the menus (the map's `M`, typed into a name) released the hold, and the next
/// click on a menu locked the cursor to one pixel and hid it; `cursor_grab` itself now also
/// refuses outside `InGame`.
///
/// The `launcher: cursor ...` line is the diagnosis for "I can't click anything": cursor visible
/// and ungrabbed, hit-test on, the window focused, the state, and whether input is held.
fn cursor_policy(
    state: Res<State<GameState>>,
    front: Option<Res<Front>>,
    mut blocked: ResMut<InputBlocked>,
    window: Single<(&Window, &mut CursorOptions, Option<&CursorIcon>), With<PrimaryWindow>>,
    mut last: Local<Option<String>>,
    mut releases: Local<u32>,
) {
    let (win, mut cursor, icon) = window.into_inner();
    let s = *state.get();
    if s != GameState::InGame {
        if !blocked.0 {
            // (First time and every 600th: a per-frame writer would otherwise fill the log, as
            // alohomora.rs's dial did before its fix, 2400 lines a minute.)
            *releases += 1;
            if *releases == 1 || *releases % 600 == 0 {
                warn!("launcher: the menus' input hold was released under {s:?} (an in-game screen writing InputBlocked; {} times so far); held again", *releases);
            }
            blocked.0 = true;
        }
        if cursor.grab_mode != CursorGrabMode::None || !cursor.visible {
            warn!("launcher: the cursor was {} under {s:?}; shown and released", if cursor.visible { "grabbed" } else { "hidden" });
            cursor.grab_mode = CursorGrabMode::None;
            cursor.visible = true;
        }
    }
    let icon = icon.map_or_else(|| "system default (no CursorIcon component)".to_owned(), |i| format!("{i:?}"));
    let line = format!(
        "cursor visible {} grab {:?} hit-test {} icon {icon} | window focused {} | {s:?} | input held {}",
        cursor.visible, cursor.grab_mode, cursor.hit_test, win.focused, blocked.0
    );
    if last.as_deref() != Some(line.as_str()) {
        let at = front.as_deref().map_or(0.0, Front::now);
        info!("launcher: {line} (at {at:.1} s)");
        *last = Some(line);
    }
}

fn despawn<T: Component>(mut commands: Commands, q: Query<Entity, With<T>>) {
    for e in &q {
        commands.entity(e).despawn();
    }
}

// ---------------------------------------------------------------------------
// The launcher's frame: backdrop, logo, panel slot, progress
// ---------------------------------------------------------------------------

#[derive(Component)]
struct LauncherRoot;

#[derive(Component)]
struct StageText;

#[derive(Component)]
struct PercentText;

fn launcher_root(
    mut commands: Commands,
    theme: Res<UiTheme>,
    state: Res<State<GameState>>,
    mut ls: ResMut<LauncherState>,
    roots: Query<(), With<LauncherRoot>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut last_size: Local<Vec2>,
    existing: Query<Entity, With<LauncherRoot>>,
    progress: Res<LoadProgress>,
) {
    if *state.get() != GameState::Launcher || !theme.settled() {
        return;
    }
    let Some(win) = windows.iter().next() else { return };
    let size = crate::shot::view_size(win);
    if !roots.is_empty() && size == *last_size && !theme.is_changed() {
        return;
    }
    for e in &existing {
        commands.entity(e).despawn();
    }
    *last_size = size;
    ls.dirty = true;
    let s = ui::ui_scale(Some(win));
    // Above the game's own UI (after an Exit to Main Menu the session's HUD, status line and
    // name tags still exist, idle until the next Play), below the loading screen (50), the
    // fades (100) and the confirm popup (60).
    let root = commands
        .spawn((LauncherRoot, Node { width: percent(100), height: percent(100), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, ..default() }, BackgroundColor(Color::BLACK), GlobalZIndex(40)))
        .id();
    // OpenHL's own backdrop (`ui_theme::brand_backdrop`, never HL's boot art), covering the window.
    if let Some(bg) = theme.image("background") {
        let a = theme.size("background").as_vec2();
        let cover = (size.x / a.x).max(size.y / a.y);
        commands.spawn((
            ImageNode::new(bg),
            Node { position_type: PositionType::Absolute, width: px(a.x * cover), height: px(a.y * cover), left: px((size.x - a.x * cover) * 0.5), top: px((size.y - a.y * cover) * 0.5), ..default() },
            ChildOf(root),
        ));
    }
    // HL's UI smoke drifting over it and HL's glints twinkling (`animate_backdrop`): the menus
    // breathe the way HL's front end does. A handful of nodes, transforms and colours only.
    spawn_backdrop_fx(&mut commands, root, &theme, size);
    // The shell's top bar (tabs, profile chip, balance; `shell::nav`, filled by `ui::redraw`).
    commands.spawn((super::shell::NavSlot, Node { width: percent(100), flex_shrink: 0.0, ..default() }, ChildOf(root)));
    // OpenHL's header lockup: mark, wordmark and the tagline "An open source client for
    // Hogwarts Legacy" (our own art, `assets/branding/`; never HL's wordmark). Sign-in only:
    // the shell's tabs carry the brand in the top bar.
    let head = commands
        .spawn((
            super::shell::BigHeader,
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                margin: UiRect::top(px(if ls.v3 { super::menu::LOCKUP_TOP } else { 14.0 } * s)),
                display: if super::shell::big_header(ls.screen, ls.v3) { Display::Flex } else { Display::None },
                ..default()
            },
            ChildOf(root),
        ))
        .id();
    // v3: the mark over the wordmark, no tagline (the lockup art carries one).
    let lockup = ls.v3 && theme.image("mark").is_some() && theme.image("wordmark").is_some();
    if lockup {
        commands.entity(head).insert(Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            row_gap: px(super::menu::LOCKUP_GAP * s),
            margin: UiRect::top(px(super::menu::LOCKUP_TOP * s)),
            display: if super::shell::big_header(ls.screen, ls.v3) { Display::Flex } else { Display::None },
            ..default()
        });
        // (`menu::modal_top` keeps modals under these sizes.)
        for (k, h) in [("mark", super::menu::LOCKUP_MARK_H * s), ("wordmark", super::menu::LOCKUP_WORD_H * s)] {
            if let Some(img) = theme.image(k) {
                let a = theme.size(k).as_vec2();
                commands.spawn((ImageNode::new(img), Node { width: px(h * a.x / a.y.max(1.0)), height: px(h), ..default() }, ChildOf(head)));
            }
        }
    } else if let Some(logo) = theme.image("logo") {
        let a = theme.size("logo").as_vec2();
        let w = 470.0 * s;
        commands.spawn((ImageNode::new(logo), Node { width: px(w), height: px(w * a.y / a.x), ..default() }, ChildOf(head)));
    } else {
        commands.spawn((theme.text("OpenHL", 30.0 * s, theme.gold, FontRole::Header), ChildOf(head)));
        commands.spawn((theme.text("An open source client for Hogwarts Legacy", 13.0 * s, theme.text, FontRole::Body), ChildOf(head)));
    }
    // The screen's panel, between the header and the progress footer: both in the column's flow,
    // and the panel never taller than the space between them (its slot list scrolls instead) —
    // an absolute footer under a fixed padding let a full character select run under the bar
    // (testqueue gameplay-4).
    let mid = commands
        .spawn((
            Node { flex_grow: 1.0, flex_shrink: 1.0, min_height: px(0), width: percent(100), align_items: AlignItems::Center, justify_content: JustifyContent::Center, padding: UiRect::vertical(px(6.0 * s)), ..default() },
            ChildOf(root),
        ))
        .id();
    let panel = ui_theme::spawn_panel(
        &mut commands,
        mid,
        &theme,
        Node {
            width: px(super::shell::panel_width(ls.screen, ls.v3, size, s)),
            max_height: percent(100),
            flex_direction: FlexDirection::Column,
            padding: UiRect::axes(px(34.0 * s), px(26.0 * s)),
            row_gap: px(8.0 * s),
            ..default()
        },
    );
    commands.entity(panel).insert(PanelSlot);
    if ls.v3 {
        // A flat card (`menu::PANEL_BG`; `ui::redraw` hides it on the main menu).
        commands.entity(panel).remove::<ImageNode>().insert((BackgroundColor(super::menu::PANEL_BG), BorderColor::all(theme.gold.with_alpha(0.32))));
        commands.entity(panel).insert(Node {
            width: px(super::shell::panel_width(ls.screen, ls.v3, size, s)),
            max_height: percent(100),
            flex_direction: FlexDirection::Column,
            padding: UiRect::axes(px(32.0 * s), px(26.0 * s)),
            row_gap: px(10.0 * s),
            border: UiRect::all(px(1.0)),
            border_radius: BorderRadius::all(px(8.0 * s)),
            ..default()
        });
    }
    // The background load: HL's progress bar, its stage line and percentage.
    let foot = commands
        .spawn((
            Node {
                width: percent(100),
                flex_shrink: 0.0,
                margin: UiRect::bottom(px(18.0 * s)),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                row_gap: px(4.0 * s),
                ..default()
            },
            ChildOf(root),
        ))
        .id();
    // v3: the bar alone (no stage line or percentage under the menus).
    let words = if ls.v3 { Display::None } else { Display::Flex };
    commands.spawn((theme.text("", 15.0 * s, theme.text, FontRole::Body), StageText, Node { display: words, ..default() }, ChildOf(foot)));
    // Rebuilt (window resize) with the bar at its current value, not easing up from 0 again.
    let bar = ui_theme::spawn_progress(&mut commands, foot, &theme, s, progress.total);
    commands.entity(bar).insert(MenuProgress);
    commands.spawn((theme.text("", 13.0 * s, theme.dim, FontRole::Body), PercentText, MenuProgress, Node { display: words, ..default() }, ChildOf(foot)));
    let corner = commands.spawn((Node { position_type: PositionType::Absolute, right: px(28.0 * s), bottom: px(24.0 * s), ..default() }, MenuProgress, ChildOf(root))).id();
    ui_theme::spawn_spinner(&mut commands, corner, &theme, 72.0 * s);
}

/// A failure reason as a sentence: capital first letter, one full stop.
/// A drifting smoke layer: slow circular drift + rotation.
#[derive(Component)]
struct Drift {
    amp: Vec2,
    period: f32,
    spin: f32,
    phase: f32,
}

/// A twinkling glint: alpha pulse.
#[derive(Component)]
struct Twinkle {
    period: f32,
    phase: f32,
    peak: f32,
    color: Color,
}

fn spawn_backdrop_fx(commands: &mut Commands, root: Entity, theme: &UiTheme, size: Vec2) {
    let layer = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), width: percent(100), height: percent(100), overflow: Overflow::clip(), ..default() }, Pickable::IGNORE, ChildOf(root))).id();
    let big = size.x.max(size.y) * 1.25;
    for (key, tint, x, y, period, spin, phase) in [
        ("fx_smoke_a", Color::srgba(0.35, 0.5, 0.95, 0.20), 0.25, 0.35, 70.0, 0.004, 0.0),
        ("fx_smoke_b", Color::srgba(0.85, 0.72, 0.5, 0.06), 0.75, 0.6, 95.0, -0.003, 2.0),
        ("fx_smoke_a", Color::srgba(0.25, 0.35, 0.8, 0.14), 0.6, 0.15, 120.0, 0.002, 4.0),
    ] {
        let Some(img) = theme.image(key) else { continue };
        let a = theme.size(key).as_vec2();
        // Cover a square larger than the window, at the texture's own aspect.
        let k = (big / a.x.max(1.0)).max(big / a.y.max(1.0));
        let (w, h) = (a.x * k, a.y * k);
        commands.spawn((
            ImageNode { color: tint, ..ImageNode::new(img) },
            Node { position_type: PositionType::Absolute, left: px(size.x * x - w * 0.5), top: px(size.y * y - h * 0.5), width: px(w), height: px(h), ..default() },
            UiTransform::default(),
            Drift { amp: Vec2::new(size.x * 0.04, size.y * 0.03), period, spin, phase },
            Pickable::IGNORE,
            ChildOf(layer),
        ));
    }
    if let Some(img) = theme.image("fx_glint") {
        let a = theme.size("fx_glint").as_vec2();
        let s = size.y / 720.0;
        // Fixed places around the edges (never over the panel's text): deterministic, no RNG.
        for (i, (x, y, d)) in [(0.06, 0.2, 90.0), (0.94, 0.16, 70.0), (0.9, 0.78, 110.0), (0.04, 0.82, 80.0), (0.5, 0.1, 60.0), (0.22, 0.93, 64.0), (0.78, 0.94, 72.0)].into_iter().enumerate() {
            let d = d * s;
            let (w, h) = (d, d * a.y / a.x.max(1.0));
            let color = if i % 2 == 0 { Color::srgb(1.0, 0.86, 0.55) } else { Color::srgb(0.75, 0.85, 1.0) };
            commands.spawn((
                ImageNode { color: color.with_alpha(0.0), ..ImageNode::new(img.clone()) },
                Node { position_type: PositionType::Absolute, left: px(size.x * x - w * 0.5), top: px(size.y * y - h * 0.5), width: px(w), height: px(h), ..default() },
                Twinkle { period: 3.5 + i as f32 * 0.9, phase: i as f32 * 1.7, peak: 0.55, color },
                Pickable::IGNORE,
                ChildOf(layer),
            ));
        }
    }
}

/// The backdrop's motion: transforms and colours only (no layout, no allocation).
fn animate_backdrop(time: Res<Time<Real>>, mut drift: Query<(&Drift, &mut UiTransform)>, mut twinkle: Query<(&Twinkle, &mut ImageNode)>) {
    let t = time.elapsed_secs();
    for (d, mut tf) in &mut drift {
        let a = std::f32::consts::TAU * (t / d.period) + d.phase;
        tf.translation = Val2::px(d.amp.x * a.cos(), d.amp.y * (a * 0.7).sin());
        tf.rotation = Rot2::radians(t * d.spin + d.phase);
    }
    for (w, mut img) in &mut twinkle {
        let x = ((t + w.phase) / w.period).fract();
        // A quick swell and a slow fade, then rest.
        let k = if x < 0.15 { x / 0.15 } else if x < 0.6 { 1.0 - (x - 0.15) / 0.45 } else { 0.0 };
        img.color = w.color.with_alpha(w.peak * k * k);
    }
}

fn failure_line(why: &str) -> String {
    let mut why = why.trim().trim_end_matches('.').to_owned();
    if let Some(c) = why.get(..1) {
        why.replace_range(..1, &c.to_uppercase());
    }
    format!("{why}.")
}

#[derive(Component)]
struct NetFailurePanel;

/// The Disconnected panel's buttons.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
enum NetFailAct {
    /// Back to the main menu and straight into Play again (same server, character, account).
    Reconnect,
    /// Back to the main menu's server list.
    ServerList,
    Quit,
}

/// A server restart (`ServerShutdown::restarting`): the Disconnected panel reconnects by itself,
/// with a growing wait between tries, until the server is back or [`AUTO_RECONNECT_TRIES`] are used.
/// Survives the trip through the main menu; cleared once in game again or on Server list / Quit.
#[derive(Resource, Clone, Copy, Debug)]
struct AutoReconnect {
    attempt: u32,
    at: Option<Instant>,
}

const AUTO_RECONNECT_TRIES: u32 = 8;

/// Server hardening (2026-10-30): a lost link (`crate::net::watch_connection`'s "lost the
/// connection to ..." after a session was up: a dropped network, a crashed or killed server)
/// reconnects by itself too; the server keeps the body for a minute and the rejoin takes it
/// back. A kick ("removed you from the game") never does. `OPENHL_AUTO_RECONNECT=0`: only after
/// a `/restart` notice, as before.
fn auto_reconnect_on_drop() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_AUTO_RECONNECT").is_ok_and(|v| v.trim() == "0"))
}

/// A failure text of a link that was up and dropped (not a kick, not a failed first connect).
fn link_lost(why: &str) -> bool {
    why.starts_with("lost the connection to ")
}

/// The Disconnected panel's countdown line (`left` s to the next try).
fn reconnect_line(left: f32) -> String {
    format!("Reconnecting in {:.0} s.", left.ceil())
}

/// Seconds before reconnect try `attempt` (0-based): 3, 5, 10, 20, then 30.
fn reconnect_delay(attempt: u32) -> f32 {
    [3.0, 5.0, 10.0, 20.0].get(attempt as usize).copied().unwrap_or(30.0)
}

/// Where [`exit_to_menu`] lands after the Disconnected panel: the server list, and (Reconnect)
/// Play again at once.
#[derive(Resource, Clone, Copy, Debug)]
struct AfterExit {
    reconnect: bool,
}

/// A failed or lost connection after Play ([`crate::net::NetFailure`]): never a silent stall or a
/// window that just closes. HL's panel frame says why over the loading screen or the game, with
/// the cursor released, and offers Reconnect, Server list (also Esc) and Quit.
fn net_failure(
    mut commands: Commands,
    failure: Option<Res<crate::net::NetFailure>>,
    state: Res<State<GameState>>,
    theme: Res<UiTheme>,
    keys: Res<ButtonInput<KeyCode>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    panels: Query<(), With<NetFailurePanel>>,
    clicks: Query<(&Interaction, &NetFailAct), Changed<Interaction>>,
    mut blocked: ResMut<InputBlocked>,
    mut exit: MessageWriter<AppExit>,
    mut to_menu: MessageWriter<super::ExitToMenu>,
    exiting: Option<Res<Exiting>>,
    mut auto: Option<ResMut<AutoReconnect>>,
    mut countdown: Query<&mut Text, With<ReconnectCountdown>>,
) {
    let Some(f) = failure else {
        // Back in game after a restart: the automatic reconnect is done.
        if auto.is_some() && *state.get() == GameState::InGame {
            commands.remove_resource::<AutoReconnect>();
        }
        return;
    };
    if matches!(state.get(), GameState::Launcher | GameState::Creator) || exiting.is_some() {
        return;
    }
    let mut act = clicks.iter().find(|(i, _)| **i == Interaction::Pressed).map(|(_, a)| *a);
    if act.is_none() && keys.just_pressed(KeyCode::Escape) {
        act = Some(NetFailAct::ServerList);
    }
    // A restarting server: reconnect by itself once the wait is over.
    if let Some(a) = auto.as_deref_mut()
        && let Some(at) = a.at
    {
        let left = at.saturating_duration_since(Instant::now()).as_secs_f32();
        for mut t in &mut countdown {
            let want = reconnect_line(left);
            if t.0 != want {
                t.0 = want;
            }
        }
        if act.is_none() && left <= 0.0 {
            a.attempt += 1;
            a.at = None;
            act = Some(NetFailAct::Reconnect);
        }
    }
    if matches!(act, Some(NetFailAct::ServerList | NetFailAct::Quit)) {
        commands.remove_resource::<AutoReconnect>();
    }
    match act {
        Some(NetFailAct::Quit) => {
            info!("launcher: quitting after the connection failure");
            exit.write(AppExit::Success);
            return;
        }
        Some(a) => {
            info!("launcher: {a:?} after the connection failure");
            commands.insert_resource(AfterExit { reconnect: a == NetFailAct::Reconnect });
            to_menu.write(super::ExitToMenu);
            return;
        }
        None => {}
    }
    if !panels.is_empty() || !theme.settled() {
        return;
    }
    // A new failure: a restart notice (or, server hardening, a dropped link that wasn't a kick)
    // starts the automatic reconnect; a failed try during one schedules the next.
    let restarting = f.0.starts_with(shared::net::RESTART_PREFIX) || (auto_reconnect_on_drop() && link_lost(&f.0));
    let attempt = auto.as_deref().map_or(0, |a| a.attempt);
    let scheduled = if (restarting || auto.is_some()) && attempt < AUTO_RECONNECT_TRIES {
        commands.insert_resource(AutoReconnect { attempt, at: Some(Instant::now() + std::time::Duration::from_secs_f32(reconnect_delay(attempt))) });
        true
    } else {
        if auto.is_some() {
            commands.remove_resource::<AutoReconnect>();
        }
        false
    };
    blocked.0 = true;
    let s = ui::ui_scale(windows.iter().next());
    let root = commands
        .spawn((
            NetFailurePanel,
            Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, align_items: AlignItems::Center, justify_content: JustifyContent::Center, ..default() },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.55)),
            GlobalZIndex(150),
        ))
        .id();
    let panel = ui_theme::spawn_panel(
        &mut commands,
        root,
        &theme,
        Node { width: px(640.0 * s), flex_direction: FlexDirection::Column, padding: UiRect::axes(px(34.0 * s), px(26.0 * s)), row_gap: px(10.0 * s), ..default() },
    );
    commands.spawn((theme.text("Disconnected", 22.0 * s, theme.gold, FontRole::Header), ChildOf(panel)));
    commands.spawn((theme.text(failure_line(&f.0), 15.0 * s, theme.text, FontRole::Body), ChildOf(panel)));
    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, column_gap: px(8.0 * s), margin: UiRect::top(px(6.0 * s)), ..default() }, ChildOf(panel))).id();
    let v3 = super::v3();
    for (label, a, primary) in [("Reconnect", NetFailAct::Reconnect, true), (if v3 { "Main menu" } else { "Server list" }, NetFailAct::ServerList, false), (if v3 { "Quit" } else { "Quit game" }, NetFailAct::Quit, false)] {
        super::menu_button::spawn(&mut commands, row, label, primary, false, s, Box::new(move |e| {
            e.insert(a);
        }));
    }
    if scheduled {
        commands.spawn((theme.text("", 14.0 * s, theme.gold, FontRole::Body), ReconnectCountdown, ChildOf(panel)));
    }
    if !v3 {
        commands.spawn((theme.text("Esc returns to the server list.", 13.0 * s, theme.dim, FontRole::BodyItalic), ChildOf(panel)));
    }
}

/// Verification only (`OPENHL_TEST_DISCONNECT_SHOTS=<dir>`, with a capture dir): each Disconnected
/// panel is shot 2 s and 6 s after it opens (`disconnect-<n>-<a|b>.png`).
fn disconnect_test_shots(mut commands: Commands, panels: Query<(), Added<NetFailurePanel>>, mut due: Local<Vec<(Instant, String)>>, mut n: Local<u32>) {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("OPENHL_TEST_DISCONNECT_SHOTS").map(std::path::PathBuf::from)).as_ref() else { return };
    if !panels.is_empty() {
        *n += 1;
        let now = Instant::now();
        due.push((now + std::time::Duration::from_secs(2), format!("disconnect-{}-a.png", *n)));
        due.push((now + std::time::Duration::from_secs(6), format!("disconnect-{}-b.png", *n)));
    }
    let now = Instant::now();
    due.retain(|(at, name)| {
        if *at > now {
            return true;
        }
        ui::shoot(&mut commands, dir.join(name), Default::default());
        false
    });
}

/// The Disconnected panel's automatic-reconnect line.
#[derive(Component)]
struct ReconnectCountdown;

/// On the menus' progress footer (bar, percentage, spinner): hidden once [`LoadProgress::menu_ready`].
#[derive(Component)]
struct MenuProgress;

/// Feeds the bars and stage lines: the menus show [`LoadProgress`] (what can finish before
/// Play; done = "Ready to play" and the bar hides), the loading screen after Play shows
/// [`crate::loadscreen::Readiness`] (joining, placement, surroundings, shaders), or a failed
/// connection.
fn show_progress(
    p: Res<LoadProgress>,
    state: Res<State<GameState>>,
    readiness: Option<Res<crate::loadscreen::Readiness>>,
    failure: Option<Res<crate::net::NetFailure>>,
    mut bars: Query<&mut HlProgress>,
    mut stage: Query<&mut Text, (With<StageText>, Without<PercentText>)>,
    mut pct: Query<&mut Text, (With<PercentText>, Without<StageText>)>,
    mut spinners: Query<&mut Visibility, (With<ui_theme::HlSpinner>, Without<MenuProgress>)>,
    mut menu_footer: Query<&mut Visibility, With<MenuProgress>>,
) {
    let menus = matches!(state.get(), GameState::Launcher | GameState::Creator);
    let failed = failure.as_ref().map(|f| f.0.clone());
    let (frac, line, done) = match (&failed, &readiness) {
        (Some(why), _) if !menus => (0.0, failure_line(why), true),
        (_, Some(r)) if !menus => (r.fraction(), r.stage_line(), r.playable()),
        _ => (p.total, if p.menu_ready { "Ready to play".to_owned() } else { p.stage.clone() }, p.menu_ready),
    };
    for mut b in &mut bars {
        if (b.target - frac).abs() > 1e-4 {
            b.target = frac;
        }
    }
    for mut t in &mut stage {
        if t.0 != line {
            t.0 = line.clone();
        }
    }
    let s = if failed.is_some() && !menus { String::new() } else { crate::loadscreen::percent_label(frac) };
    for mut t in &mut pct {
        if t.0 != s {
            t.0 = s.clone();
        }
    }
    let set = |v: &mut Mut<Visibility>, hidden: bool| {
        let want = if hidden { Visibility::Hidden } else { Visibility::Inherited };
        if **v != want {
            **v = want;
        }
    };
    for mut v in &mut spinners {
        set(&mut v, done);
    }
    // The menus' footer (bar + percentage + spinner) goes once the menus' work is done: a
    // finished bar sitting there read as "still loading" (owner play-test, 2026-10-04).
    for mut v in &mut menu_footer {
        set(&mut v, p.menu_ready);
    }
}

// ---------------------------------------------------------------------------
// Requests from the screens
// ---------------------------------------------------------------------------

/// The custom-content check finished: prompt, press Play again, or stop with one line.
fn poll_pack_gate(mut ls: ResMut<LauncherState>) {
    if !matches!(ls.pack_gate, crate::packs::Gate::Checking { .. }) {
        return;
    }
    let setting = ls.settings.custom_content;
    let (prompt, press, stop) = ls.pack_gate.poll(setting);
    if let Some(p) = prompt {
        ls.pack_prompt = Some(p);
        ls.dirty = true;
    }
    if press {
        ls.request = Some(Request::Play);
    }
    if let Some(line) = stop {
        ls.status = line;
        ls.dirty = true;
    }
}

fn handle_requests(
    mut commands: Commands,
    mut ls: ResMut<LauncherState>,
    mut front: ResMut<Front>,
    mut next: ResMut<NextState<GameState>>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(req) = ls.request.take() else { return };
    match req {
        Request::Quit => {
            exit.write(AppExit::Success);
        }
        Request::Creator { name, load } => {
            front.creator_request = Some((name, load));
            next.set(GameState::Creator);
        }
        Request::Play => {
            front.play_s = Some(front.now());
            info!("launcher: Play at {:.1} s ({})", front.now(), if ls.online { "online" } else { "offline" });
            if ls.online {
                // M8: an account joins as the selected character with a connect token; dev
                // login keeps the M3 name join.
                let (addr, name, account) = match (&ls.account, ls.selected_character()) {
                    (Some(a), Some(c)) => (a.session.server.clone(), c.clone(), Some(crate::net::AccountJoin { session: a.session.clone(), character: c })),
                    _ => (ls.settings.server_addr.clone(), ls.login_name.clone(), None),
                };
                // Server content (docs/design/content-packs.md §4): asked for over the server's
                // pinned HTTPS, decided by the player's setting, maybe a prompt; Play is pressed
                // again once that is settled (`poll_pack_gate`).
                if account.is_some() {
                    let client = shared::account::AccountClient::new(&addr, shared::net::DEFAULT_PORT, crate::net::account::pin_for(&addr)).ok();
                    let shown = ls.servers.shown_name(&addr);
                    match ls.pack_gate.play(&addr, &shown, client) {
                        crate::packs::Step::Proceed => {}
                        crate::packs::Step::Wait => return,
                        crate::packs::Step::Stop(line) => {
                            ls.status = line;
                            ls.dirty = true;
                            return;
                        }
                    }
                }
                match crate::net::arm(&mut commands, &addr, &name, account) {
                    Ok(()) => {}
                    Err(e) => {
                        ls.status = format!("{e:#}");
                        ls.dirty = true;
                        return;
                    }
                }
            }
            next.set(GameState::Loading);
        }
    }
}

/// Settings the running game applies live (the same values `apply_env` hands a new session).
fn apply_settings(
    mut ls: ResMut<LauncherState>,
    mut render: Option<ResMut<crate::render::RenderSettings>>,
    mut tex: Option<ResMut<crate::texstream::TexStreamSettings>>,
    mut music: Option<ResMut<crate::audio::MusicSettings>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    (mut sfx, mut voice_out, mut cap): (Option<ResMut<crate::sfx::SfxSettings>>, Option<ResMut<crate::voice::VoiceSettings>>, Option<ResMut<crate::hlui::settings::FrameCap>>),
) {
    if !ls.settings_dirty {
        return;
    }
    ls.settings_dirty = false;
    let s = ls.settings.clone();
    s.apply_env();
    let mut w = windows.single_mut().ok();
    super::settings::apply_live(&s, render.as_deref_mut(), tex.as_deref_mut(), music.as_deref_mut(), w.as_deref_mut());
    // The shell's Settings also sets the effects / dialogue buses, mute, subtitles, VSync and the
    // frame cap (the same rules HL's in-game settings screen applies).
    crate::hlui::settings::apply_extras(&s, sfx.as_deref_mut(), voice_out.as_deref_mut(), music.as_deref_mut(), cap.as_deref_mut(), w.as_deref_mut());
}

/// HL's in-game settings screen changed something: take it as the launcher's own (saved and
/// applied by the usual path).
fn take_in_game_settings(mut ls: ResMut<LauncherState>, mut rx: MessageReader<super::InGameSettings>) {
    if let Some(m) = rx.read().last() {
        ls.settings = m.0.clone();
        if let Err(e) = ls.settings.save() {
            warn!("settings: {e:#}");
        }
        ls.settings_dirty = true;
    }
}

// ---------------------------------------------------------------------------
// Creator
// ---------------------------------------------------------------------------

#[derive(Component, Clone)]
struct StudioEntity;

/// The studio camera's orbit (the creator's own framing rules).
#[derive(Resource)]
struct Studio {
    yaw: f32,
    pitch: f32,
    dist: f32,
    focus_y: f32,
}

fn enter_creator(
    mut commands: Commands,
    theme_res: Res<UiTheme>,
    mut front: ResMut<Front>,
    mut st: ResMut<CreatorState>,
    catalog: Option<Res<crate::appearance::catalog::Catalog>>,
    ls: Res<LauncherState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let (name, load) = front.creator_request.take().unwrap_or((None, None));
    let look = match (&load, &catalog) {
        (Some(n), _) => crate::appearance::load_character(n).unwrap_or_default(),
        (None, Some(c)) => c.preset_look(shared::appearance::Gender::Male, 1),
        _ => Default::default(),
    };
    let fresh = || {
        (1..).map(|i| format!("character{i}")).find(|n| !ls.characters.contains(n)).unwrap_or_else(|| "player".into())
    };
    // Editing one of the account's characters, or a new one (perhaps started from a look saved on this PC).
    match &name {
        Some(n) => st.set_name(n, true),
        None => st.set_name(&fresh(), false),
    }
    st.status.clear();
    st.open = true;
    st.embedded = true;
    st.launcher_return = Some("character".into());
    st.finished = None;
    st.unsaved = false;
    st.confirm_back = false;
    // A character from before families: straight to where one is chosen.
    st.tab = if st.origin.is_some() && st.family == 0 { crate::appearance::creator::finalize_tab() } else { 0 };
    st.row = 0;
    st.target = None;
    st.dirty = true;
    commands.spawn((
        Name::new("CreatorPreview"),
        StudioEntity,
        crate::appearance::creator::Preview,
        look,
        AvatarVisual::default(),
        Locomotion::IDLE,
        Transform::from_translation(STUDIO),
        Visibility::default(),
    ));
    // RC84: HL's creator room (a dim surround, a pool of light on the floor; never the sky).
    if crate::appearance::creator::backdrop_on() {
        crate::appearance::creator::spawn_backdrop(&mut commands, &mut meshes, &mut materials, STUDIO, StudioEntity, crate::render::studio::backdrop_gain());
    } else {
        old_stage(&mut commands, &mut meshes, &mut materials);
    }
    // Key + fill (the world's own sun lights the studio too; no extra shadow maps).
    commands.spawn((
        StudioEntity,
        DirectionalLight { illuminance: 6000.0, shadow_maps_enabled: false, ..default() },
        Transform::from_translation(STUDIO + Vec3::new(2.0, 4.0, 3.5)).looking_at(STUDIO + Vec3::Y, Vec3::Y),
    ));
    commands.spawn((
        StudioEntity,
        DirectionalLight { illuminance: 2000.0, color: Color::srgb(0.75, 0.82, 1.0), shadow_maps_enabled: false, ..default() },
        Transform::from_translation(STUDIO + Vec3::new(-3.0, 2.0, -2.0)).looking_at(STUDIO + Vec3::Y, Vec3::Y),
    ));
    // rc85: the studio is its own room (fixed eye, no world sun / sky light; render::studio) with a
    // cool back light that separates the student from the dark surround, as HL's creator does.
    if crate::render::studio::enabled() {
        commands.insert_resource(crate::render::studio::StudioLook);
        commands.spawn((
            StudioEntity,
            DirectionalLight { illuminance: 4000.0, color: Color::srgb(0.7, 0.8, 1.0), shadow_maps_enabled: false, ..default() },
            Transform::from_translation(STUDIO + Vec3::new(0.0, 3.0, -4.0)).looking_at(STUDIO + Vec3::Y, Vec3::Y),
        ));
    }
    commands.insert_resource(Studio { yaw: 0.35, pitch: -0.08, dist: 3.2, focus_y: 0.95 });
    info!("launcher: creator open on \"{}\"", st.name);
    // RC66 owner report: the creator showed its frame over a blank sky with no stage or avatar while
    // the first 3D view's shaders compiled (~45 s cold) and the preview built. A cover says "Loading…"
    // until the preview is settled and no pipeline is compiling (`creator_cover`).
    if creator_cover_on() {
        spawn_creator_cover(&mut commands, &theme_res);
    }
}

/// `OPENHL_CREATOR_BACKDROP=0`: the pre-RC84 stage (a dark disc out to the horizon + a pedestal).
fn old_stage(commands: &mut Commands, meshes: &mut Assets<Mesh>, materials: &mut Assets<StandardMaterial>) {
    commands.spawn((
        StudioEntity,
        Mesh3d(meshes.add(Circle::new(600.0))),
        MeshMaterial3d(materials.add(StandardMaterial { base_color: Color::srgb(0.02, 0.025, 0.04), perceptual_roughness: 1.0, reflectance: 0.0, ..default() })),
        Transform::from_translation(STUDIO - Vec3::Y * 0.01).with_rotation(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)),
    ));
    commands.spawn((
        StudioEntity,
        Mesh3d(meshes.add(Circle::new(1.6))),
        MeshMaterial3d(materials.add(StandardMaterial { base_color: Color::srgb(0.12, 0.12, 0.14), perceptual_roughness: 0.9, ..default() })),
        Transform::from_translation(STUDIO).with_rotation(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)),
    ));
}

/// `OPENHL_CREATOR_COVER=0`: the creator shows at once, as before RC66.
fn creator_cover_on() -> bool {
    shared::social::env_on("OPENHL_CREATOR_COVER")
}

/// Over the creator until it is ready to look at (despawned with the studio).
#[derive(Component)]
struct CreatorCover {
    since: Instant,
    /// Consecutive frames with the preview settled and no pipeline compiling.
    quiet: u32,
    /// The last progress log (every 5 s while it waits).
    logged: f32,
    /// rc162: when the preview first stood settled (the thumbnails' wait runs from it, [`COVER_THUMBS_S`]).
    settled_at: Option<Instant>,
    /// rc164-first: pipelines compiled when the cover went up, the progress bar's fill and its shown fraction.
    compiled0: u64,
    fill: Option<Entity>,
    shown: f32,
}

/// rc164-first: the cover's progress (0..1): the pipelines compiled since it went up against those still waiting, half
/// of the bar until the preview character is built (`settled`), never going back.
pub(crate) fn cover_progress(compiled: u64, waiting: usize, settled: bool, shown: f32) -> f32 {
    let total = compiled as f32 + waiting as f32;
    let f = if total == 0.0 { 0.0 } else { compiled as f32 / total };
    let f = if settled { 0.5 + 0.5 * f } else { 0.5 * f };
    f.clamp(0.0, 0.99).max(shown)
}

/// Frames the preview must stay settled with no pipeline compiling before the cover lifts.
const COVER_QUIET_FRAMES: u32 = 20;
/// The cover lifts after this anyway (WARN), so a stuck part never traps the player.
const COVER_CAP_S: f32 = 90.0;
/// rc162: once the preview is ready, the cover also waits up to this long for the open tab's thumbnails (a first
/// creator showed 5 of its 15 quick presets and ten empty frames). `OPENHL_CREATOR_COVER_THUMBS=0`: it does not.
const COVER_THUMBS_S: f32 = 25.0;

fn cover_waits_for_thumbs() -> bool {
    shared::social::env_on("OPENHL_CREATOR_COVER_THUMBS")
}

/// rc162: may the cover lift? The preview quiet for [`COVER_QUIET_FRAMES`], and the thumbnails filmed or
/// [`COVER_THUMBS_S`] spent waiting for them since the preview was ready.
pub(crate) fn cover_lifts(quiet_frames: u32, thumbs_pending: usize, since_settled: f32, wait_thumbs: bool) -> bool {
    quiet_frames >= COVER_QUIET_FRAMES && (!wait_thumbs || thumbs_pending == 0 || since_settled >= COVER_THUMBS_S)
}

/// rc161: when the creator cover last lifted (`--launcher-test flow` shoots the creator only after it, once HL's
/// widgets have drawn; rc160's shot was the cover's black "Loading…" frame). `None` while a cover is up.
static COVER_LIFTED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

fn spawn_creator_cover(commands: &mut Commands, theme: &UiTheme) {
    if let Ok(mut l) = COVER_LIFTED.lock() {
        *l = None;
    }
    let root = commands
        .spawn((
            StudioEntity,
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, justify_content: JustifyContent::Center, row_gap: px(14.0), ..default() },
            BackgroundColor(Color::srgb(0.02, 0.03, 0.08)),
            GlobalZIndex(90),
            Name::new("creator cover"),
        ))
        .id();
    if theme.settled() {
        ui_theme::spawn_spinner(commands, root, theme, 64.0);
        commands.spawn((theme.text("Loading…", 18.0, theme.text, FontRole::Body), ChildOf(root)));
    }
    // rc164-first: real progress under the spinner (`cover_progress`).
    let fill = crate::render::warmup::creator_first().then(|| {
        let track = commands.spawn((Node { width: px(240.0), height: px(3.0), ..default() }, BackgroundColor(theme.dim.with_alpha(0.35)), ChildOf(root))).id();
        commands.spawn((Node { width: percent(0.0), height: percent(100.0), ..default() }, BackgroundColor(theme.gold), ChildOf(track))).id()
    });
    commands.entity(root).insert(CreatorCover {
        since: Instant::now(),
        quiet: 0,
        logged: 0.0,
        settled_at: None,
        compiled0: bevy::render::render_resource::openhl_pipelines::COMPILED.load(std::sync::atomic::Ordering::Relaxed),
        fill,
        shown: 0.0,
    });
}

/// Lifts the cover once the preview avatar is built, bound and textured and the render pipelines
/// have been quiet for [`COVER_QUIET_FRAMES`]; then the creator redraws its frame (fonts settled).
fn creator_cover(
    mut commands: Commands,
    mut covers: Query<(Entity, &mut CreatorCover)>,
    preview: Query<(&AvatarVisual, &shared::appearance::Appearance), With<crate::appearance::creator::Preview>>,
    pipelines: Option<Res<crate::loadscreen::PipelinesWaiting>>,
    mut st: ResMut<CreatorState>,
    thumbs: Option<Res<crate::appearance::thumbs::Thumbs>>,
    mut nodes: Query<&mut Node>,
) {
    let Ok((e, mut c)) = covers.single_mut() else { return };
    // rc164-first: the creator's pipelines first: the warm-up spawns no new proxies while the cover is up.
    crate::render::warmup::hold_for_creator();
    let settled = preview.iter().next().is_some_and(|(av, a)| av.ready && !av.loading && av.built.as_ref() == Some(a));
    let quiet = pipelines.as_ref().is_none_or(|p| p.get() == 0);
    let compiled = bevy::render::render_resource::openhl_pipelines::COMPILED.load(std::sync::atomic::Ordering::Relaxed).saturating_sub(c.compiled0);
    let shown = cover_progress(compiled, pipelines.as_ref().map_or(0, |p| p.get()), settled, c.shown);
    if (shown - c.shown).abs() > 0.005
        && let Some(f) = c.fill
        && let Ok(mut n) = nodes.get_mut(f)
    {
        n.width = percent(shown * 100.0);
        c.shown = shown;
    }
    c.quiet = if settled && quiet { c.quiet + 1 } else { 0 };
    if c.quiet >= COVER_QUIET_FRAMES && c.settled_at.is_none() {
        c.settled_at = Some(Instant::now());
    }
    let pending = thumbs.as_deref().map_or(0, |t| t.pending());
    let waited = c.since.elapsed().as_secs_f32();
    if waited - c.logged >= 5.0 {
        c.logged = waited;
        info!("launcher: creator cover {waited:.0} s: preview settled {settled}, pipelines waiting {}, thumbnails pending {pending}", pipelines.as_ref().map_or(0, |p| p.get()));
    }
    let lift = cover_lifts(c.quiet, pending, c.settled_at.map_or(0.0, |t| t.elapsed().as_secs_f32()), cover_waits_for_thumbs());
    if lift || waited > COVER_CAP_S {
        if lift {
            info!("launcher: creator ready after {waited:.1} s; showing it");
        } else {
            warn!("launcher: creator still not settled after {waited:.0} s (preview settled {settled}, pipelines quiet {quiet}); showing it anyway");
        }
        // A fresh frame now that its fonts and art have settled (the header art laid out in the
        // frame its fonts arrived drew misaligned).
        st.dirty = true;
        commands.entity(e).despawn();
        if let Ok(mut l) = COVER_LIFTED.lock() {
            *l = Some(Instant::now());
        }
    }
}

/// LMB drag orbits (outside the panel), wheel zooms; face tabs frame the face (the
/// standalone creator's rules), around the studio preview.
fn studio_camera(
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<bevy::input::mouse::AccumulatedMouseMotion>,
    scroll: Res<bevy::input::mouse::AccumulatedMouseScroll>,
    windows: Query<&Window, With<PrimaryWindow>>,
    st: Res<CreatorState>,
    time: Res<Time>,
    studio: Option<ResMut<Studio>>,
    mut cam: Query<&mut Transform, With<OrbitCam>>,
) {
    let Some(mut o) = studio else { return };
    let over_panel = windows.iter().next().and_then(|w| w.cursor_position()).is_some_and(|p| p.x < crate::appearance::creator::PANEL_W);
    if !over_panel && buttons.pressed(MouseButton::Left) {
        o.yaw -= motion.delta.x * 0.006;
        o.pitch = (o.pitch - motion.delta.y * 0.004).clamp(-1.2, 1.2);
    }
    let lines = if over_panel { 0.0 } else { scroll.delta.y };
    let face = crate::appearance::creator::FACE_TABS.contains(&st.tab);
    // RC84: 0.75 m cut the head off whenever the idle animation looked down (Eyebrows / Face tabs).
    let face_d = if crate::hlui::creator::fit_on() { 0.95 } else { 0.75 };
    let (want_y, want_d) = if face { (1.55, face_d) } else { (0.95, 3.2) };
    let k = (time.delta_secs() * 5.0).min(1.0);
    o.focus_y += (want_y - o.focus_y) * k;
    if lines != 0.0 {
        o.dist = (o.dist * 0.88f32.powf(lines)).clamp(0.3, 8.0);
    } else {
        o.dist += (want_d - o.dist) * k;
    }
    let rot = Quat::from_euler(EulerRot::YXZ, o.yaw, o.pitch, 0.0);
    let focus = STUDIO + Vec3::Y * o.focus_y;
    for mut tf in &mut cam {
        *tf = Transform::from_translation(focus + rot * Vec3::new(0.0, 0.0, o.dist)).looking_at(focus, Vec3::Y);
        let right = tf.right();
        tf.translation += right * (-o.dist * 0.28);
    }
}

fn creator_done(mut st: ResMut<CreatorState>, mut ls: ResMut<LauncherState>, mut next: ResMut<NextState<GameState>>) {
    let Some(saved) = st.finished.take() else { return };
    let origin = st.origin.take();
    // M8: logged in, the account's list is the character list; the saved look goes up to it
    // (the list refreshes when that finishes).
    if ls.account.is_some() {
        if let Some(name) = &saved {
            ls.settings.last_character = Some(name.clone());
            let _ = ls.settings.save();
            ls.upload_character(name, origin.as_deref().filter(|o| *o != name.as_str()));
        }
        // The creator edited `LocalAppearance` along with its preview: put the selected
        // character's look back on the parked player (the account's refreshed list re-applies it
        // once the upload lands).
        ls.look_dirty = true;
        ls.screen = Screen::Character;
        ls.dirty = true;
        next.set(GameState::Launcher);
        return;
    }
    // Saved under a new name (it chose a family): the file under the old one goes.
    if let (Some(name), Some(old)) = (&saved, &origin)
        && old != name
        && let Ok(valid) = crate::appearance::CharName::parse(old)
    {
        let _ = std::fs::remove_file(crate::appearance::character_path(&valid));
    }
    ls.characters = crate::appearance::list_characters();
    if let Some(name) = &saved
        && let Some(i) = ls.characters.iter().position(|c| c == name)
    {
        ls.char_sel = i;
        ls.settings.last_character = Some(name.clone());
        let _ = ls.settings.save();
    }
    ls.look_dirty = true;
    ls.screen = Screen::Character;
    ls.dirty = true;
    next.set(GameState::Launcher);
}

fn exit_creator(mut commands: Commands, mut st: ResMut<CreatorState>, q: Query<Entity, With<StudioEntity>>) {
    for e in &q {
        commands.entity(e).despawn();
    }
    commands.remove_resource::<crate::render::studio::StudioLook>();
    st.open = false;
    st.embedded = false;
    st.launcher_return = None;
    st.target = None;
    st.dirty = true;
    commands.remove_resource::<Studio>();
}

// ---------------------------------------------------------------------------
// Loading screen (HL's full-screen progress + loading art) and the fade into the game
// ---------------------------------------------------------------------------

#[derive(Component)]
struct LoadingRoot;

/// Black over everything: `UI_BP_PSO_FS`'s `FrontendFadeOut` (in: 0 -> 1 before the game,
/// out: 1 -> 0 once it's up).
#[derive(Component)]
struct FadeOverlay {
    from: f32,
    to: f32,
    started: Instant,
    secs: f32,
    despawn_at_end: bool,
}

fn enter_loading(
    mut commands: Commands,
    mut front: ResMut<Front>,
    theme: Res<UiTheme>,
    windows: Query<&Window, With<PrimaryWindow>>,
    p: Res<LoadProgress>,
    readiness: Option<ResMut<crate::loadscreen::Readiness>>,
) {
    front.loading_since = Some(Instant::now());
    // The playable gates (placed on ground, near tiers, pipelines; crate::loadscreen) are
    // timed from here.
    if let Some(mut r) = readiness {
        r.restart();
    }
    front.fade_started = None;
    let win = windows.iter().next();
    let s = ui::ui_scale(win);
    let size = win.map_or(Vec2::new(1280.0, 720.0), |w| crate::shot::view_size(w));
    let root = commands
        .spawn((LoadingRoot, Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, ..default() }, BackgroundColor(Color::BLACK), GlobalZIndex(50)))
        .id();
    // HL's own loading layout (art, hints) unless `OPENHL_HLUI=0` (crate::hlui::loading).
    if crate::hlui::enabled() {
        commands.entity(root).insert(crate::hlui::loading::HlLoadingScreen);
    }
    if let Some(art) = theme.image("loading_art").filter(|_| !crate::hlui::enabled()) {
        let a = theme.size("loading_art").as_vec2();
        // Fit the width, anchored to the top (the art's smoke fades into the black below).
        let w = size.x.min(size.y * a.x / a.y * 1.15);
        commands.spawn((ImageNode::new(art), Node { position_type: PositionType::Absolute, width: px(w), height: px(w * a.y / a.x), left: px((size.x - w) * 0.5), top: px(0), ..default() }, ChildOf(root)));
    }
    // HL's bar sits bottom-centre, 200 design units up (the PSO screen's slot).
    let foot = commands
        .spawn((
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
    let tsize = theme.params.bar_text * s * 0.8;
    commands.spawn((theme.text("", tsize, theme.text, FontRole::Body), StageText, ChildOf(foot)));
    // From zero: this bar is the post-Play readiness (show_progress), not the menus' preload.
    ui_theme::spawn_progress(&mut commands, foot, &theme, s * 1.2, 0.0);
    commands.spawn((theme.text("", 14.0 * s, theme.dim, FontRole::Body), PercentText, ChildOf(foot)));
    let corner = commands.spawn((Node { position_type: PositionType::Absolute, right: px(40.0 * s), bottom: px(34.0 * s), ..default() }, ChildOf(root))).id();
    ui_theme::spawn_spinner(&mut commands, corner, &theme, 90.0 * s);
    info!("launcher: loading screen (menus' preload {:.0}% at Play, textures {:.0}% streamed)", p.total * 100.0, p.textures * 100.0);
}

fn loading(
    mut commands: Commands,
    mut front: ResMut<Front>,
    p: Res<LoadProgress>,
    theme: Res<UiTheme>,
    players: Query<Has<Character>, With<LocalPlayer>>,
    net: Option<Res<crate::net::NetStatus>>,
    readiness: Option<Res<crate::loadscreen::Readiness>>,
    mut next: ResMut<NextState<GameState>>,
    failure: Option<Res<crate::net::NetFailure>>,
    exiting: Option<Res<Exiting>>,
    mut watch: Local<JoinWatch>,
) {
    // (Leaving for the main menu from the loading screen: never go on into the game.)
    if exiting.is_some() {
        return;
    }
    let since = front.loading_since.map_or(0.0, |t| t.elapsed().as_secs_f32());
    if watch.session != front.loading_since {
        *watch = JoinWatch { session: front.loading_since, ..default() };
    }
    // Offline: the parked body got its physics (placed on the ground at the start).
    // Online: the server's player was attached and placed.
    let placed = match &net {
        Some(n) if n.started_at.is_some() || crate::net::armed() => n.placed_at.is_some(),
        _ => players.iter().any(|c| c),
    };
    // And standing on the ground with its surroundings loaded and shaders compiled (each of
    // those gives up 30 s after placement; crate::loadscreen).
    // Online and still not placed (connected or not: the net client's own 20 s connect timeout
    // reports a server that never answers): say so instead of a bar that never moves. Progress
    // aware (render-129): the window runs from the connect's start, and before that only a
    // stalled first load (or [`JOIN_CAP_S`]) fails it, so a slow PC's long first load doesn't.
    if crate::net::armed() && !placed && failure.is_none() {
        let now = Instant::now();
        if watch.connect_at.is_none() && net.as_ref().is_some_and(|n| n.started_at.is_some()) {
            watch.connect_at = Some(now);
        }
        let sig = p.prep + p.world + p.textures + p.character + p.tiers_ready as f32 + if p.world_ready { 1.0 } else { 0.0 };
        if watch.moved_at.is_none() || (sig - watch.signature).abs() > 1e-4 {
            watch.signature = sig;
            watch.moved_at = Some(now);
        }
        let idle = watch.moved_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
        let connected = net.as_ref().is_some_and(|n| n.connected);
        let why = match join_verdict(since, watch.connect_at.map(|t| t.elapsed().as_secs_f32()), idle, connected) {
            JoinVerdict::Wait => None,
            JoinVerdict::NeverPlaced => Some(format!("joined the server but it never placed your character ({JOIN_TIMEOUT_S:.0} s)")),
            JoinVerdict::NeverAnswered => Some(format!("the server never answered ({JOIN_TIMEOUT_S:.0} s)")),
            JoinVerdict::NeverStarted if idle > JOIN_STALL_S => Some(format!("couldn't start connecting to the server (loading stalled for {JOIN_STALL_S:.0} s)")),
            JoinVerdict::NeverStarted => Some(format!("couldn't start connecting to the server ({since:.0} s)")),
        };
        if let Some(why) = why {
            // A server that never answers is offline (expected); one that took us in but never placed
            // the character, or a load that never started connecting, is our bug.
            if why.starts_with("the server never answered") {
                crate::release::autoreport::expected(&why);
            } else {
                crate::release::autoreport::text(bugreport::Kind::Launch, &why);
            }
            error!("launcher: {why}");
            commands.insert_resource(crate::net::NetFailure(why));
        }
    }
    let settled = readiness.as_ref().is_none_or(|r| r.playable());
    let ready = p.world_ready && placed && settled && (p.character_ready || since > 30.0) && (p.textures_settled || since > 20.0);
    match front.fade_started {
        None if ready && since > 1.0 => {
            front.fade_started = Some(Instant::now());
            let secs = theme.params.fade_out_s;
            commands.spawn((
                FadeOverlay { from: 0.0, to: 1.0, started: Instant::now(), secs, despawn_at_end: false },
                Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, ..default() },
                BackgroundColor(Color::NONE),
                GlobalZIndex(100),
            ));
        }
        Some(t) if t.elapsed().as_secs_f32() >= theme.params.fade_out_s => {
            next.set(GameState::InGame);
        }
        _ => {}
    }
}

fn enter_ingame(
    mut commands: Commands,
    mut front: ResMut<Front>,
    theme: Res<UiTheme>,
    loading: Query<Entity, With<LoadingRoot>>,
    fades: Query<Entity, With<FadeOverlay>>,
    mut blocked: ResMut<InputBlocked>,
    mut menu: ResMut<crate::audio::MusicMenu>,
) {
    for e in loading.iter().chain(fades.iter()) {
        commands.entity(e).despawn();
    }
    let secs = theme.params.fade_out_s;
    commands.spawn((
        FadeOverlay { from: 1.0, to: 0.0, started: Instant::now(), secs, despawn_at_end: true },
        Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, ..default() },
        BackgroundColor(Color::BLACK),
        GlobalZIndex(100),
    ));
    blocked.0 = false;
    menu.0 = false;
    let now = front.now();
    front.ingame_s = Some(now);
    let f = |v: Option<f32>| v.map_or("-".into(), |v| format!("{v:.1} s"));
    info!(
        "launcher: TIMINGS window {} | theme {} | prep {} | world initial set {} | Play pressed {} | playable {} ({} after Play) | {}",
        f(front.window_s),
        f(front.theme_s),
        f(front.prep_s),
        f(front.world_ready_s),
        f(front.play_s),
        f(Some(now)),
        f(front.play_s.map(|p| now - p)),
        front.menu_frame_summary(),
    );
}

// ---------------------------------------------------------------------------
// Exit to Main Menu (`super::ExitToMenu`)
// ---------------------------------------------------------------------------

/// An Exit to Main Menu in progress: fade to black, disconnect, tear down, back to the menus.
#[derive(Resource, Debug)]
struct Exiting {
    started: Instant,
    /// When the disconnect was asked for (the link gets a few frames to send it).
    disconnect_at: Option<Instant>,
}

/// Fade-to-black time before the teardown starts (HL's FrontendFadeOut in).
const EXIT_FADE_S: f32 = 0.35;
/// Time the link gets to send its disconnect packets before it is despawned.
const EXIT_DISCONNECT_S: f32 = 0.3;

/// HL's Field Guide asked for the main menu: start the fade (in game or still loading; never
/// twice). Input stops at once (the cursor is released) so nothing plays on behind the fade.
fn take_exit_request(
    mut commands: Commands,
    mut rx: MessageReader<super::ExitToMenu>,
    state: Res<State<GameState>>,
    exiting: Option<Res<Exiting>>,
    mut blocked: ResMut<InputBlocked>,
) {
    if rx.read().count() == 0 || exiting.is_some() {
        return;
    }
    if !matches!(state.get(), GameState::InGame | GameState::Loading) {
        return;
    }
    info!("launcher: Exit to Main Menu ({:?}, {})", state.get(), if crate::net::armed() { "online" } else { "offline" });
    blocked.0 = true;
    commands.insert_resource(Exiting { started: Instant::now(), disconnect_at: None });
    commands.spawn((
        FadeOverlay { from: 0.0, to: 1.0, started: Instant::now(), secs: EXIT_FADE_S, despawn_at_end: false },
        Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, ..default() },
        BackgroundColor(Color::NONE),
        GlobalZIndex(100),
    ));
}

/// The exit's steps, once the screen is black: ask the link to disconnect, give it
/// [`EXIT_DISCONNECT_S`], then end the session in place and go back to character select.
fn run_exit(world: &mut World) {
    let Some(ex) = world.get_resource::<Exiting>() else { return };
    if ex.started.elapsed().as_secs_f32() < EXIT_FADE_S {
        return;
    }
    match ex.disconnect_at {
        None => {
            let had_link = crate::net::armed() && crate::net::begin_disconnect(world);
            // (No link: no wait.)
            let now = Instant::now();
            let at = if had_link { now } else { now.checked_sub(std::time::Duration::from_secs_f32(EXIT_DISCONNECT_S)).unwrap_or(now) };
            if let Some(mut ex) = world.get_resource_mut::<Exiting>() {
                ex.disconnect_at = Some(at);
            }
            return;
        }
        Some(t) if t.elapsed().as_secs_f32() < EXIT_DISCONNECT_S && crate::net::armed() => return,
        Some(_) => {}
    }
    exit_to_menu(world);
}

/// Ends the session in place and returns to character select (see [`super::ExitToMenu`]).
fn exit_to_menu(world: &mut World) {
    use bevy::ecs::system::RunSystemOnce;
    // 1. The session: online, the link and everything the server replicated; offline, our body.
    if crate::net::armed() {
        crate::net::disarm(world);
    } else {
        let bodies: Vec<Entity> = world.query_filtered::<Entity, With<LocalPlayer>>().iter(world).collect();
        for e in bodies {
            world.despawn(e);
        }
        world.remove_resource::<crate::net::NetFailure>();
    }
    // 2. The world: kept loaded (the menus stream it behind them as before). Left inside a
    //    dungeon, it swaps back to the Overland (release first, then load: `run_swap`).
    let in_dungeon = world.get_resource::<crate::dungeons::travel::CurrentWorld>().is_some_and(|c| *c != crate::dungeons::travel::CurrentWorld::Overland);
    if in_dungeon {
        world.insert_resource(crate::dungeons::travel::CurrentWorld::Overland);
        crate::world::direct::leave_dungeon();
        if let (Some(dir), Some(mut swap)) = (crate::world::direct::world_dir(), world.get_resource_mut::<crate::dungeons::travel::StagedSwap>()) {
            info!("launcher: leaving the dungeon's world for the Overland ({})", dir.display());
            swap.begin(dir);
        }
    }
    if let Some(mut overlay) = world.get_resource_mut::<crate::floo::travel::TravelOverlay>() {
        overlay.active = false;
    }
    // 3. A fresh parked body at the world's start, as at launch (placed again on the next Play).
    if let Err(e) = world.run_system_once(crate::play::spawn_player) {
        error!("launcher: couldn't respawn the parked player: {e}");
    }
    // 4. The menus' bookkeeping, as at launch.
    if let Some(mut r) = world.get_resource_mut::<crate::loadscreen::Readiness>() {
        r.restart();
        r.held = true;
    }
    if let Some(mut f) = world.get_resource_mut::<Front>() {
        f.play_s = None;
        f.ingame_s = None;
        f.loading_since = None;
        f.fade_started = None;
    }
    let after = world.remove_resource::<AfterExit>();
    if let Some(mut ls) = world.get_resource_mut::<LauncherState>() {
        ls.request = None;
        ls.status.clear();
        ls.confirm_delete = false;
        ls.focus = ui::Focus::None;
        // The selected look goes onto the new parked body (built behind the menus again).
        ls.look_dirty = true;
        ls.screen = if ls.v3 { Screen::Main } else { Screen::Character };
        if ls.v3 {
            ls.flow.cancel();
        }
        // From the Disconnected panel: the server list (v3: the main menu); Reconnect plays again
        // at once (the same server, character and account session: a fresh connect token).
        if let Some(a) = after {
            if !ls.v3 {
                ls.screen = Screen::Servers;
                ls.servers.refresh();
            }
            if a.reconnect && ls.online {
                if !ls.v3 {
                    ls.status = "Reconnecting...".into();
                }
                ls.request = Some(ui::Request::Play);
            }
        }
        ls.dirty = true;
    }
    world.insert_resource(InputBlocked(true));
    world.insert_resource(crate::audio::MusicMenu(true));
    // The game's black fade and any failure panel go; the menus fade in from black.
    let leftovers: Vec<Entity> = world.query_filtered::<Entity, Or<(With<FadeOverlay>, With<LoadingRoot>, With<NetFailurePanel>)>>().iter(world).collect();
    for e in leftovers {
        if let Ok(ec) = world.get_entity_mut(e) {
            ec.despawn();
        }
    }
    let secs = world.get_resource::<UiTheme>().map_or(0.5, |t| t.params.fade_out_s);
    world.spawn((
        FadeOverlay { from: 1.0, to: 0.0, started: Instant::now(), secs, despawn_at_end: true },
        Node { width: percent(100), height: percent(100), position_type: PositionType::Absolute, ..default() },
        BackgroundColor(Color::BLACK),
        GlobalZIndex(100),
    ));
    world.remove_resource::<Exiting>();
    world.resource_mut::<NextState<GameState>>().set(GameState::Launcher);
    info!("launcher: back at character select (session ended in place)");
}

fn fade(mut commands: Commands, mut q: Query<(Entity, &FadeOverlay, &mut BackgroundColor)>) {
    for (e, f, mut bg) in &mut q {
        let t = (f.started.elapsed().as_secs_f32() / f.secs.max(0.01)).clamp(0.0, 1.0);
        // UMG's built-in ease in/out on the section.
        let k = t * t * (3.0 - 2.0 * t);
        let a = f.from + (f.to - f.from) * k;
        bg.0 = Color::srgba(0.0, 0.0, 0.0, a);
        if t >= 1.0 && f.despawn_at_end {
            commands.entity(e).despawn();
        }
    }
}

// ---------------------------------------------------------------------------
// `--launcher-test`
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TestRun {
    since: Option<Instant>,
    requested: bool,
    shot: bool,
    settled_since: Option<Instant>,
    captured: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn test_driver(
    mut commands: Commands,
    mut ls: ResMut<LauncherState>,
    theme: Res<UiTheme>,
    state: Res<State<GameState>>,
    p: Res<LoadProgress>,
    front: Res<Front>,
    mut creator_state: ResMut<CreatorState>,
    mut flow: Local<(usize, Option<Instant>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>)>,
    preview: Query<(&AvatarVisual, &shared::appearance::Appearance), With<crate::appearance::creator::Preview>>,
    ready_player: Query<(), With<PlayerVisualReady>>,
    perf: Option<Res<crate::perf::PerfStats>>,
    mut run: Local<TestRun>,
    failure: Option<Res<crate::net::NetFailure>>,
    mut exit: MessageWriter<AppExit>,
    mut exit_menu: MessageWriter<super::ExitToMenu>,
    cover: Query<(), With<CreatorCover>>,
) {
    let Some(test) = ls.test.clone() else { return };
    if run.shot {
        if run.captured.load(std::sync::atomic::Ordering::SeqCst) {
            info!("launcher: --launcher-test {} done (progress {:.0}%, stage \"{}\"); {}", test.name, p.total * 100.0, p.stage, front.menu_frame_summary());
            for l in perf.as_ref().map(|p| p.summary()).unwrap_or_default() {
                info!("launcher: perf {l}");
            }
            exit.write(AppExit::Success);
        }
        return;
    }
    if !theme.settled() {
        return;
    }
    let since = *run.since.get_or_insert_with(Instant::now);
    let t = since.elapsed().as_secs_f32();
    let shoot = |run: &mut TestRun, commands: &mut Commands| {
        run.shot = true;
        ui::shoot(commands, test.screenshot.clone(), run.captured.clone());
    };
    match test.step {
        TestStep::Screen(_) => {
            if t >= test.exit_after {
                shoot(&mut run, &mut commands);
            }
        }
        TestStep::Creator => {
            if !run.requested && t >= 1.0 {
                run.requested = true;
                let first = ls.characters.first().cloned();
                ls.request = Some(Request::Creator { name: first.clone(), load: first });
            }
            if *state.get() == GameState::Creator {
                // (The loading cover first: the shot is of the creator the player gets to see.)
                let settled = cover.is_empty() && preview.iter().next().is_some_and(|(av, a)| av.ready && !av.loading && av.built.as_ref() == Some(a));
                if !settled {
                    run.settled_since = None;
                } else if run.settled_since.get_or_insert_with(Instant::now).elapsed().as_secs_f32() >= test.exit_after {
                    shoot(&mut run, &mut commands);
                }
            }
        }
        // The stops themselves: `creator_tour`.
        TestStep::CreatorTour => {
            if !run.requested && t >= test.menu_secs {
                run.requested = true;
                let first = ls.characters.first().cloned();
                ls.request = Some(Request::Creator { name: first.clone(), load: first });
            }
        }
        TestStep::Tour => tour_step(&mut commands, &mut ls, &test, &mut flow, &mut exit),
        TestStep::Sheet => sheet_step(&mut commands, &mut ls, &test, &mut flow, &mut exit, &p),
        TestStep::Live => {
            let failed = failure.as_ref().map(|f| f.0.clone());
            live_step(&mut commands, &mut ls, *state.get(), &test, &mut flow, &mut exit, &p, failed, !ready_player.is_empty())
        }
        TestStep::Flow => {
            let failed = failure.as_ref().map(|f| f.0.clone());
            flow_step(&mut commands, &mut ls, &mut creator_state, *state.get(), &preview, &test, &mut flow, &mut exit, &p, failed, !ready_player.is_empty(), &mut exit_menu)
        }
        TestStep::Loading | TestStep::InGame => {
            if !run.requested && t >= test.menu_secs && *state.get() == GameState::Launcher {
                run.requested = true;
                if ls.selected_character().is_none() {
                    warn!("launcher test: no saved characters (set OPENHL_CHARACTERS_DIR to a scratch dir with one)");
                }
                ls.request = Some(Request::Play);
            }
            match (test.step, state.get()) {
                (TestStep::Loading, GameState::Loading) => {
                    let in_loading = front.loading_since.map_or(0.0, |l| l.elapsed().as_secs_f32());
                    if (p.total > 0.25 && in_loading > 1.5) || in_loading > test.exit_after.max(2.0) {
                        shoot(&mut run, &mut commands);
                    }
                }
                (TestStep::Loading, GameState::InGame) => shoot(&mut run, &mut commands),
                (TestStep::InGame, GameState::InGame) => {
                    let since_play = front.ingame_s.map_or(0.0, |s| front.now() - s);
                    if since_play >= test.exit_after && !ready_player.is_empty() {
                        shoot(&mut run, &mut commands);
                    }
                }
                _ => {}
            }
        }
    }
}

/// `--launcher-test creator-tour` (RC84): each creator tab, then Body type female and back to male,
/// one shot each once the preview and the thumbnails have settled. Logs how many characters stand
/// on the stage at each stop (the owner saw two after switching body type).
#[allow(clippy::type_complexity)]
fn creator_tour(
    mut commands: Commands,
    ls: Res<LauncherState>,
    mut st: ResMut<CreatorState>,
    thumbs: Res<crate::appearance::thumbs::Thumbs>,
    preview: Query<(&AvatarVisual, &shared::appearance::Appearance), With<crate::appearance::creator::Preview>>,
    avatars: Query<&GlobalTransform, With<AvatarVisual>>,
    cover: Query<(), With<CreatorCover>>,
    mut tour: Local<(usize, Option<Instant>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>)>,
    mut last_thumb: Local<Option<(u32, Instant)>>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(test) = ls.test.as_ref().filter(|t| t.step == TestStep::CreatorTour) else { return };
    let tabs = crate::appearance::creator::tab_names();
    let (stage, since, pending) = &mut *tour;
    if let Some(flag) = pending.as_ref() {
        if flag.load(std::sync::atomic::Ordering::SeqCst) {
            *pending = None;
            *stage += 1;
            *since = None;
        }
        return;
    }
    if !cover.is_empty() {
        return;
    }
    // Stops: every tab, then the body type switched twice on Body (row 0).
    let name = match *stage {
        s if s < tabs.len() => format!("tab-{}", tabs[s].to_ascii_lowercase()),
        s if s == tabs.len() => "body-female".to_owned(),
        s if s == tabs.len() + 1 => "body-male-again".to_owned(),
        _ => {
            info!("launcher: --launcher-test creator-tour done");
            exit.write(AppExit::Success);
            return;
        }
    };
    let first = since.is_none();
    let t = since.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
    if first {
        if *stage < tabs.len() {
            st.tab = *stage;
            st.row = 0;
        } else {
            st.tab = 0;
            st.test_steps.push((0, 1));
        }
        st.dirty = true;
        return;
    }
    let settled = preview.iter().next().is_some_and(|(av, a)| av.ready && !av.loading && av.built.as_ref() == Some(a));
    let on_stage = avatars.iter().filter(|g| g.translation().distance(STUDIO) < crate::appearance::creator::BACKDROP_R).count();
    // (The grid redraws a landed thumbnail up to 0.5 s later: wait until none has landed for 1.5 s.)
    if last_thumb.is_none_or(|(r, _)| r != thumbs.revision) {
        *last_thumb = Some((thumbs.revision, Instant::now()));
    }
    let thumbs_quiet = thumbs.pending() == 0 && last_thumb.is_some_and(|(_, at)| at.elapsed().as_secs_f32() > 1.5);
    if (t >= 3.0 && settled && thumbs_quiet) || t > 60.0 {
        if t > 60.0 {
            warn!("launcher: creator-tour {name} never settled (preview {settled}, thumbnails pending {}); shooting anyway", thumbs.pending());
        }
        let gender = preview.iter().next().map(|(_, a)| a.gender);
        info!("launcher: creator-tour {name}: characters on the stage {on_stage}, preview {gender:?}");
        let stem = test.screenshot.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "creator".into());
        let dir = test.screenshot.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        ui::shoot(&mut commands, dir.join(format!("{stem}-{:02}-{name}.png", *stage + 1)), flag.clone());
        *pending = Some(flag);
    }
}

/// One tick of `--launcher-test tour`: each shell tab in turn, shot once it has settled (the Play
/// tab waits for its health checks and banner).
fn tour_step(commands: &mut Commands, ls: &mut LauncherState, test: &TestMode, flow: &mut (usize, Option<Instant>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>), exit: &mut MessageWriter<AppExit>) {
    use super::shell::SettingsTab;
    let stops: [(&str, ui::Act, f32); 10] = [
        ("home", ui::Act::Tab(Screen::Home), 2.0),
        ("play", ui::Act::Tab(Screen::Servers), 7.0),
        // The third entry (the first saved server) selected: with a stale pin it shows the
        // certificate-changed explanation; then Remove's confirmation.
        ("play-selected", ui::Act::SelectServer(2), 2.0),
        ("play-remove-confirm", ui::Act::RemoveServer, 3.0),
        ("friends", ui::Act::Tab(Screen::Friends), 5.0),
        ("profile", ui::Act::Tab(Screen::Profile), 3.0),
        ("settings-graphics", ui::Act::SettingsTab(SettingsTab::Graphics), 1.5),
        ("settings-voice", ui::Act::SettingsTab(SettingsTab::Voice), 1.5),
        ("settings-keys", ui::Act::SettingsTab(SettingsTab::Keys), 1.5),
        ("characters", ui::Act::Tab(Screen::Character), 4.0),
    ];
    let (stage, since, pending) = flow;
    if let Some(flag) = pending.as_ref() {
        if !flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        *pending = None;
        *stage += 1;
        *since = None;
        return;
    }
    let Some((name, act, settle)) = stops.get(*stage).cloned() else {
        info!("launcher: --launcher-test tour done");
        exit.write(AppExit::Success);
        return;
    };
    let first = since.is_none();
    let t = since.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
    if first {
        ui::run(&act, ls);
        return;
    }
    // The first stop also waits `--menu-secs` (the menus' fonts and art settling).
    let settle = if *stage == 0 { settle.max(test.menu_secs) } else { settle };
    if t >= settle && ls.frames_since_redraw > 20 && !ls.hl_waiting {
        let stem = test.screenshot.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "tour".into());
        let dir = test.screenshot.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        info!("launcher: tour {name}");
        ui::shoot(commands, dir.join(format!("{stem}-{}-{name}.png", *stage + 1)), flag.clone());
        *pending = Some(flag);
    } else if t > 60.0 {
        warn!("launcher: tour {name} never settled; shooting anyway");
        ls.hl_waiting = false;
    }
}

/// The `--launcher-test sheet` stops: (shot name, settle s).
const SHEET: [(&str, f32); 24] = [
    ("account-signin", 3.0),
    ("account-waking", 1.5),
    ("account-error", 1.5),
    ("main", 2.0),
    // 1.0.1: the "Update available" notice (a release set directly; the check never runs in a test).
    ("main-update", 1.5),
    // 1.0.4: the same after a session that ended badly: the update before Play.
    ("main-update-after-crash", 1.5),
    // The update button's popup: the release's notes, Update / Later.
    ("main-update-notes", 1.5),
    ("main-finding", 1.0),
    ("main-waking", 1.5),
    ("main-connecting", 1.0),
    ("error-no-connection", 1.0),
    ("error-full", 1.0),
    ("error-outdated", 1.0),
    ("error-server-updating", 1.0),
    ("error-wake-refused", 1.0),
    ("error-wake-timeout", 1.0),
    ("error-certificate", 1.0),
    ("servers", 6.0),
    // RC83: Recent, a server hosted on this PC.
    ("servers-recent", 1.5),
    ("servers-hosting", 1.5),
    // A community server's sign-in: the same browser sign-in as a realm's.
    ("account-server", 1.5),
    ("character", 4.0),
    ("settings", 2.0),
    ("settings-account", 1.5),
];

/// Puts the launcher in sheet stop `i`'s state (the same fields the real flow sets; no network).
fn sheet_apply(i: usize, ls: &mut LauncherState) {
    use super::flow::{Fail, Phase};
    let now = ls.now();
    let realm = "Hogwarts".to_owned();
    ls.flow.cancel();
    ls.status.clear();
    ls.server_confirm = None;
    ls.focus = ui::Focus::None;
    ls.account_target = None;
    ls.update = Default::default();
    let fail = |ls: &mut LauncherState, f: Fail| ls.flow.machine.force(now, Phase::Failed(f), None);
    match SHEET[i].0 {
        "account-waking" => {
            ls.screen = Screen::Login;
            ls.flow.machine.force(now, Phase::Waking { name: realm }, Some(134.0));
        }
        "account-error" => {
            ls.screen = Screen::Login;
            fail(ls, Fail::Account("the sign-in was not completed".into()));
        }
        "account-signin" => ls.screen = Screen::Login,
        "main" => ls.screen = Screen::Main,
        "main-update" => {
            ls.screen = Screen::Main;
            ls.update.release = Some(super::update::Release { version: "1.0.2".into(), tag: "v1.0.2".into(), setup: None, notes: String::new() });
        }
        "main-update-after-crash" => {
            ls.screen = Screen::Main;
            ls.update.release = Some(super::update::Release { version: "1.0.4".into(), tag: "v1.0.4".into(), setup: None, notes: String::new() });
            ls.update.after_crash = true;
        }
        "main-update-notes" => {
            ls.screen = Screen::Main;
            let notes = "### Added\n\n- [installer] A version that crashes can fix itself: OpenHL looks for a newer version every time it starts and offers it on the main menu.\n\n### Fixed\n\n- [fixes] The website's **Show my characters** opens OpenHL by itself, and the page updates once you confirm in the game.\n- [performance] PCs with 16 GB of RAM no longer close the game while it loads.
- [npcs] The castle ghosts drift through the halls and walls instead of hanging in one place.
- [fixes] A student no longer shows as a floating head.
- [fixes] Snow and rain stay out of tall halls.
- [fixes] The clock tower pendulum swings smoothly.
- [performance] Slower computers run smoother indoors.
- [performance] The log notes the frame rate once a minute.";
            ls.update.release = Some(super::update::Release { version: "1.0.2".into(), tag: "v1.0.2".into(), setup: None, notes: notes.into() });
            ls.update.popup = true;
        }
        "main-finding" => ls.flow.machine.force(now, Phase::Finding, None),
        "main-waking" => ls.flow.machine.force(now, Phase::Waking { name: realm }, Some(134.0)),
        "main-connecting" => ls.flow.machine.force(now, Phase::Connecting { name: realm }, None),
        "error-no-connection" => fail(ls, Fail::NoDirectory),
        "error-full" => fail(ls, Fail::Full),
        "error-outdated" => fail(ls, Fail::Outdated),
        "error-server-updating" => fail(ls, Fail::ServerOutdated(realm)),
        "error-wake-refused" => fail(ls, Fail::WakeRefused(realm, "an earlier realm has room".into())),
        "error-wake-timeout" => fail(ls, Fail::WakeTimeout(realm)),
        "error-certificate" => fail(ls, Fail::CertChanged(realm, "realm1.play.example:5000".into(), "00".into())),
        "servers" => ui::run(&ui::Act::Tab(Screen::Servers), ls),
        "servers-recent" => {
            ls.screen = Screen::Servers;
            ui::run(&ui::Act::ServerView(super::servers::View::Recent), ls);
        }
        "servers-hosting" => {
            ls.screen = Screen::Servers;
            ui::run(&ui::Act::ServerView(super::servers::View::All), ls);
            let pc = super::servers::key(&super::servers::this_pc().addr);
            ls.servers.status.insert(pc, super::servers::Status::Online { name: "Ada's server".into(), ping_ms: 1, players: 1, capacity: 32, pack: 0 });
        }
        "account-server" => {
            ls.screen = Screen::Login;
            ls.account_target = Some(ui::AccountTarget { addr: "play.example.com:5000".into(), name: "Ada's server".into(), realm: false });
        }
        "character" => {
            ls.screen = Screen::Character;
            ls.look_dirty = true;
        }
        "settings" => ui::run(&ui::Act::SettingsTab(super::shell::SettingsTab::Graphics), ls),
        "settings-account" => ui::run(&ui::Act::SettingsTab(super::shell::SettingsTab::Account), ls),
        _ => {}
    }
    ls.dirty = true;
}

/// One tick of `--launcher-test sheet`: each stop's state, shot once settled.
fn sheet_step(commands: &mut Commands, ls: &mut LauncherState, test: &TestMode, flow: &mut (usize, Option<Instant>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>), exit: &mut MessageWriter<AppExit>, p: &LoadProgress) {
    let (stage, since, pending) = flow;
    if let Some(flag) = pending.as_ref() {
        if !flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        *pending = None;
        *stage += 1;
        *since = None;
        return;
    }
    // `OPENHL_TEST_SHEET_ONLY=a,b`: only those stops (test hook).
    let only = std::env::var("OPENHL_TEST_SHEET_ONLY").unwrap_or_default();
    let included = |n: &str| only.trim().is_empty() || only.split(',').any(|o| o.trim() == n);
    while SHEET.get(*stage).is_some_and(|(n, _)| !included(n)) {
        *stage += 1;
    }
    let Some((name, settle)) = SHEET.get(*stage).copied() else {
        info!("launcher: --launcher-test sheet done");
        exit.write(AppExit::Success);
        return;
    };
    let first = since.is_none();
    let t = since.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
    if first {
        sheet_apply(*stage, ls);
        return;
    }
    // The first stop shot also waits `--menu-secs` and for the menus' bar (it hides when done).
    let first_shot = SHEET[..*stage].iter().all(|(n, _)| !included(n));
    let settle = if first_shot { settle.max(test.menu_secs) } else { settle };
    let bar_done = !first_shot || p.menu_ready || t > 150.0;
    if t >= settle && bar_done && ls.frames_since_redraw > 20 && !ls.hl_waiting {
        let stem = test.screenshot.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "sheet".into());
        let dir = test.screenshot.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        info!("launcher: sheet {name} (screen {:?}, PLAY line \"{}\")", ls.screen, ls.flow.machine.phase.line(ls.flow.machine.eta_left(ls.now())));
        ui::shoot(commands, dir.join(format!("{stem}-{:02}-{name}.png", *stage + 1)), flag.clone());
        *pending = Some(flag);
    } else if t > 60.0 {
        warn!("launcher: sheet {name} never settled; shooting anyway");
        ls.hl_waiting = false;
        ls.frames_since_redraw = 99;
    }
}

/// One tick of `--launcher-test live` (see [`TestStep::Live`]): the account screen, sign in (through
/// the browser), the main menu, PLAY, in game. Shots `<stem>-<n>-<name>.png`. `OPENHL_NO_WAKE=1`
/// keeps it from waking a sleeping realm (it stops with "<realm> is asleep." on screen).
fn live_step(
    commands: &mut Commands,
    ls: &mut LauncherState,
    state: GameState,
    test: &TestMode,
    flow: &mut (usize, Option<Instant>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>),
    exit: &mut MessageWriter<AppExit>,
    p: &LoadProgress,
    failed: Option<String>,
    player_ready: bool,
) {
    use super::flow::Phase;
    let (stage, since, pending) = flow;
    if let Some(flag) = pending.as_ref() {
        if !flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        *pending = None;
        *stage += 1;
        *since = None;
        return;
    }
    // A stage's first tick (its one press: `t < 0.1` pressed on every frame of that tenth, and a
    // sign-in refused within it was pressed again with the consumed password: "Enter your password."
    // over the refusal, wincheck188).
    let first = since.is_none();
    let t = since.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
    let stem = test.screenshot.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "live".into());
    let dir = test.screenshot.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let n = *stage + 1;
    let mut shot = |name: &str, pending: &mut Option<std::sync::Arc<std::sync::atomic::AtomicBool>>| {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        info!("live: shot {name}");
        ui::shoot(commands, dir.join(format!("{stem}-{n}-{name}.png")), flag.clone());
        *pending = Some(flag);
    };
    let settled = !ls.dirty && !ls.hl_waiting && ls.frames_since_redraw >= 10;
    let phase = ls.flow.machine.phase.clone();
    match *stage {
        // A returning player (`OPENHL_TEST_RETURNING=1`): the main menu, then straight to PLAY.
        0 if std::env::var("OPENHL_TEST_RETURNING").is_ok_and(|v| v == "1") => {
            if t >= test.menu_secs && settled && (p.menu_ready || t > 150.0) {
                info!("live: returning player on {:?} (remembered sign-ins: {})", ls.screen, crate::net::account::Sessions::load().sessions.len());
                shot("main", pending);
                *stage = 2; // (the shot steps to 3: PLAY)
            }
        }
        // 1: the first-run account screen.
        0 if t >= test.menu_secs && settled && (p.menu_ready || t > 150.0) => {
            info!("live: account screen");
            shot("account", pending);
        }
        // 2: Sign in (in the browser); wait for the sign-in (the realm may need waking: never here, OPENHL_NO_WAKE).
        1 => {
            if first {
                ui::run(&ui::Act::LoginContinue, ls);
                return;
            }
            match &phase {
                Phase::Failed(f) => {
                    error!("live: stopped before the game: {}", f.line());
                    shot("failed", pending);
                    *stage = 90;
                }
                _ if ls.screen == Screen::Main && ls.account.is_some() && settled && t > 1.0 => {
                    info!("live: signed in as {:?} (characters {:?})", ls.account.as_ref().map(|a| a.session.account()), ls.characters);
                    shot("signed-in", pending);
                    *stage = 2; // (the shot steps to 3: PLAY)
                }
                _ if t > 400.0 => {
                    error!("live: no sign-in after 400 s (phase {phase:?}, screen {:?}, status \"{}\")", ls.screen, ls.status);
                    exit.write(AppExit::error());
                }
                _ => {}
            }
        }
        // 4: PLAY; a shot while it works.
        3 => {
            if first {
                ui::run(&ui::Act::Play, ls);
                return;
            }
            if phase.busy() && settled {
                shot("playing", pending);
            } else if matches!(phase, Phase::Joining { .. }) || state != GameState::Launcher {
                *stage += 1;
                *since = None;
            } else if let Phase::Failed(f) = &phase {
                error!("live: PLAY stopped: {}", f.line());
                shot("failed", pending);
                *stage = 90;
            }
        }
        // 5: the loading screen (once), then in game (or the failure on screen).
        4 | 5 => {
            if let Some(why) = &failed {
                if t > 2.0 {
                    error!("live: connection failure: \"{why}\"");
                    shot("disconnected", pending);
                    *stage = 90;
                }
            } else if *stage == 4 && state == GameState::Loading && t > 3.0 {
                shot("loading", pending);
            } else if *stage == 4 && state == GameState::InGame {
                // In game: wait out HL's fade from black before the shot.
                *stage = 5;
                *since = None;
            } else if *stage == 5 && state == GameState::InGame && player_ready && t > 8.0 {
                info!("live: in game on {:?} as {:?}", ls.account.as_ref().map(|a| a.session.server.clone()), ls.selected_character());
                shot("ingame", pending);
                *stage = 90;
            } else if t > 600.0 {
                error!("live: not in game 600 s after PLAY (state {state:?})");
                exit.write(AppExit::error());
            }
        }
        91 => {
            info!("live: done");
            exit.write(AppExit::Success);
        }
        _ => {}
    }
}

/// `--launcher-test flow` with `OPENHL_FLOW_EXIT=1`: Exit to Main Menu rounds done so far.
static FLOW_EXITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// One tick of `--launcher-test flow`: a stage machine over the real front-end actions (the same
/// `ui::run` the buttons call, `Request`s, and the creator's own finish), one screenshot per stage.
fn flow_step(
    commands: &mut Commands,
    ls: &mut LauncherState,
    creator: &mut CreatorState,
    state: GameState,
    preview: &Query<(&AvatarVisual, &shared::appearance::Appearance), With<crate::appearance::creator::Preview>>,
    test: &TestMode,
    flow: &mut (usize, Option<Instant>, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>),
    exit: &mut MessageWriter<AppExit>,
    p: &LoadProgress,
    failed: Option<String>,
    player_ready: bool,
    exit_menu: &mut MessageWriter<super::ExitToMenu>,
) {
    let exit_flow = std::env::var("OPENHL_FLOW_EXIT").is_ok_and(|v| v == "1");
    let (stage, since, pending) = flow;
    // A screenshot in flight: wait for it, then move on.
    if let Some(flag) = pending.as_ref() {
        if !flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        *pending = None;
        *stage += 1;
        *since = None;
        return;
    }
    let t = since.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
    let dir = test.screenshot.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let shot = |name: &str, pending: &mut Option<std::sync::Arc<std::sync::atomic::AtomicBool>>, commands: &mut Commands| {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        ui::shoot(commands, dir.join(name), flag.clone());
        *pending = Some(flag);
    };
    let next = |stage: &mut usize, since: &mut Option<Instant>| {
        *stage += 1;
        *since = None;
    };
    // The panel is built and has drawn a few frames (a shot requested on the frame it was rebuilt
    // can land on that first frame: testqueue frontend-1).
    // (And HL's widgets in: the themed stand-in is drawn while they load.)
    let settled = !ls.dirty && !ls.hl_waiting && ls.frames_since_redraw >= 3;
    match *stage {
        // 0: the character select screen.
        // (Waits for the menus' bar to finish too, at most 150 s: it must read done, then hide.)
        0 if t >= test.exit_after && (settled || t > test.exit_after + 20.0) && (p.menu_ready || t > 150.0) => {
            info!("flow: character select ({} character(s), slots {:?})", ls.characters.len(), ls.slot_counts());
            info!("flow: menu bar {:.0}% ready {} stage \"{}\" at {t:.1} s{}", p.total * 100.0, p.menu_ready, p.stage, if p.menu_ready { "" } else { " (NOT READY: bar stuck)" });
            info!("flow: panel rebuilds so far {} (a few per screen change; one per frame = the click bug)", ls.redraws);
            shot("1-character.png", pending, commands);
        }
        // 1: Continue -> the server list (wait for the health checks, at most 8 s).
        1 => {
            if t < 0.1 {
                ui::run(&ui::Act::ToPlayMenu, ls);
            } else if ((!ls.servers.pending() && t > 1.0) || t > 8.0) && (settled || t > 12.0) {
                info!("flow: server list ({} server(s))", ls.servers.entries.len());
                shot("2-servers.png", pending, commands);
            }
        }
        // 2: Esc/Back from the list returns to character select.
        2 => {
            ui::run(&ui::Act::BackToCharacter, ls);
            info!("flow: back on {:?} (expected Character)", ls.screen);
            next(stage, since);
        }
        // 3: Create -> the creator opens on the studio preview.
        3 => {
            if t < 0.1 {
                ui::run(&ui::Act::NewCharacter, ls);
            } else if state == GameState::Creator {
                let settled = preview.iter().next().is_some_and(|(av, a)| av.ready && !av.loading && av.built.as_ref() == Some(a));
                // rc161: and the loading cover gone 3 s (its redraw done), so the shot is the creator a player uses.
                let cover_gone = !creator_cover_on() || COVER_LIFTED.lock().ok().and_then(|l| *l).is_some_and(|at| at.elapsed().as_secs_f32() > 3.0);
                if settled && cover_gone && t > 2.0 {
                    info!("flow: creator ready ({t:.1} s after opening)");
                    shot("3-creator.png", pending, commands);
                } else if t > 120.0 {
                    error!("flow: creator never settled");
                    exit.write(AppExit::error());
                }
            } else if t > 15.0 {
                error!("flow: creator did not open (state {state:?})");
                exit.write(AppExit::error());
            }
        }
        // 4: Save in Finalize: write the character, finish the creator (Save & return).
        4 => {
            let Some((_, look)) = preview.iter().next() else { return };
            let name = creator.name.clone();
            match crate::appearance::save_character(&name, look) {
                Ok(p) => info!("flow: creator saved {}", p.display()),
                Err(e) => warn!("flow: save failed: {e:#}"),
            }
            creator.finished = Some(Some(name));
            next(stage, since);
        }
        // 5: back on character select with the new character selected, never a dead end.
        5 => {
            if state == GameState::Launcher && ls.screen == Screen::Character && t > 1.5 && (settled || t > 15.0) {
                info!("flow: after Save: screen {:?}, selected {:?}", ls.screen, ls.selected_character());
                shot("4-after-save.png", pending, commands);
            } else if t > 20.0 {
                error!("flow: creator Save did not return to character select (state {state:?}, screen {:?})", ls.screen);
                exit.write(AppExit::error());
            }
        }
        // 6: Continue -> servers -> Play offline -> loading. `OPENHL_FLOW_ONLINE=1`: Join the
        // selected server instead (once its health check answered), and follow it in game.
        6 => {
            let online = std::env::var("OPENHL_FLOW_ONLINE").is_ok_and(|v| v == "1");
            if t < 0.1 {
                ui::run(&ui::Act::ToPlayMenu, ls);
            } else if online && t > 1.5 && (!ls.servers.pending() || t > 10.0) {
                let i = ls.servers.selected;
                let st = ls.servers.entries.get(i).and_then(|e| ls.servers.status.get(&super::servers::key(&e.addr))).map(|s| format!("{s:?}"));
                info!("flow: joining server {i} ({:?}, status {st:?})", ls.servers.entries.get(i).map(|e| &e.addr));
                ui::run(&ui::Act::JoinServer(i), ls);
                if ls.request.is_none() {
                    // Refused before Play (offline server, other account server): on screen.
                    info!("flow: join refused on the server list: \"{}\"", ls.status);
                    shot("5-join-refused.png", pending, commands);
                    // (The shot's completion steps to 9: done.)
                    *stage = 8;
                    return;
                }
                next(stage, since);
            } else if !online && t > 1.5 {
                ui::run(&ui::Act::PlayOffline, ls);
                next(stage, since);
            }
        }
        7 if state == GameState::Loading && t > 3.0 => {
            let sfx = if FLOW_EXITS.load(std::sync::atomic::Ordering::SeqCst) > 0 { "-2" } else { "" };
            shot(&format!("5-loading{sfx}.png"), pending, commands)
        }
        // A loading screen shorter than that (the world already in, e.g. the second round after
        // an Exit to Main Menu: frontend-5 B waited here forever): no loading shot, go on.
        7 if state == GameState::InGame => {
            info!("flow: loading screen over in {t:.1} s (no loading shot)");
            next(stage, since);
        }
        // 8: online: in game, or the failure on screen (offline: done).
        // (`OPENHL_FLOW_EXIT=1`: offline too, wait for the game; then 9..11 below.)
        8 => {
            let online = std::env::var("OPENHL_FLOW_ONLINE").is_ok_and(|v| v == "1");
            let round = FLOW_EXITS.load(std::sync::atomic::Ordering::SeqCst);
            let sfx = if round > 0 { "-2" } else { "" };
            if !online && !exit_flow {
                info!("flow: --launcher-test flow done");
                exit.write(AppExit::Success);
            } else if let Some(why) = &failed {
                if t > 2.0 {
                    info!("flow: connection failure on screen: \"{why}\"");
                    shot(&format!("6-failure{sfx}.png"), pending, commands);
                }
            } else if state == GameState::InGame && player_ready && t > 3.0 {
                info!("flow: in game {} ({:.1} s after the loading screen, round {})", if online { "online" } else { "offline" }, t, round + 1);
                shot(&format!("6-ingame{sfx}.png"), pending, commands);
            } else if t > 240.0 {
                error!("flow: neither in game nor a failure on screen 240 s after Play (state {state:?})");
                exit.write(AppExit::error());
            }
        }
        // 9: `OPENHL_FLOW_EXIT=1`, first round: Exit to Main Menu (HL's Field Guide button's message).
        9 if exit_flow && failed.is_none() && FLOW_EXITS.load(std::sync::atomic::Ordering::SeqCst) == 0 => {
            if t > 1.0 {
                FLOW_EXITS.store(1, std::sync::atomic::Ordering::SeqCst);
                info!("flow: Exit to Main Menu (net armed {})", crate::net::armed());
                exit_menu.write(super::ExitToMenu);
                next(stage, since);
            }
        }
        // 10: back on the menu, offline, the bar done again. rc161: the v3 front end returns to its main menu (one PLAY,
        // `exit_to_menu`), the older one to character select; rc160's check expected character select on v3.
        10 => {
            let home = if ls.v3 { Screen::Main } else { Screen::Character };
            if state == GameState::Launcher && ls.screen == home && settled && t > 2.0 && (p.menu_ready || t > 120.0) {
                info!(
                    "flow: back at {home:?} after Exit to Main Menu ({t:.1} s; net armed {}, menu bar {:.0}% ready {})",
                    crate::net::armed(),
                    p.total * 100.0,
                    p.menu_ready
                );
                shot("7-back-at-menu.png", pending, commands);
            } else if t > 150.0 {
                error!("flow: Exit to Main Menu did not return to {home:?} (state {state:?}, screen {:?})", ls.screen);
                exit.write(AppExit::error());
            }
        }
        // 11: Play again (same mode) -> 6.
        11 => {
            info!("flow: playing again after the exit");
            *stage = 6;
            *since = None;
        }
        9 => {
            info!("flow: --launcher-test flow done");
            exit.write(AppExit::Success);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The menus' tier budgets follow real time: a 60 fps frame gets the 4 ms and the adaptive
    /// entity rate as before, a long frame as many 60 fps frames' worth as it stood for (at most 6),
    /// so a 7 fps menu loads as fast per second as a 60 fps one instead of an eighth as fast.
    #[test]
    fn the_menu_budgets_are_per_second_not_per_frame() {
        assert_eq!(menu_load_budget(MENU_FRAME_MS, 200.0), (MENU_BUDGET_MS, 200));
        assert_eq!(menu_load_budget(5.0, 3000.0), (MENU_BUDGET_MS, 3000), "never under a frame's worth");
        let (ms, n) = menu_load_budget(50.0, 40.0);
        assert!((ms - 12.0).abs() < 0.01 && (119..=120).contains(&n), "{ms} {n}");
        assert_eq!(menu_load_budget(127.0, MENU_MIN_ENTITIES as f32), (MENU_BUDGET_MS * MENU_BUDGET_MAX_FRAMES, MENU_MIN_ENTITIES * 6), "the 1.0.8 laptop's frames: 5,700 entities a second at the floor, not 280");
        assert_eq!(menu_load_budget(2000.0, 40.0), menu_load_budget(127.0, 40.0), "a stall is not a licence");
    }

    /// The spawn rate's frame-time band is the fixed one wherever the machine reaches it, and
    /// follows the machine's own frame time at the floor rate where it does not.
    #[test]
    fn the_menu_frame_band_follows_a_slow_machine() {
        let fixed = (MENU_FRAME_OK_MS, MENU_FRAME_SLOW_MS);
        assert_eq!(menu_frame_band(fixed.0, fixed.1, 0.0), fixed, "not measured yet");
        assert_eq!(menu_frame_band(fixed.0, fixed.1, 12.0), fixed, "a fast machine: as before");
        assert_eq!(menu_frame_band(fixed.0, fixed.1, 40.0), (50.0, 60.0), "the 12-thread profile under the menus");
        assert_eq!(menu_frame_band(fixed.0, fixed.1, 500.0), (125.0, 150.0), "never past the cap");
    }

    /// rc162: the creator's cover lifts once the preview is quiet and the open tab's thumbnails are filmed, or after
    /// waiting for them [`COVER_THUMBS_S`]; with `OPENHL_CREATOR_COVER_THUMBS=0` the thumbnails don't hold it.
    #[test]
    fn the_cover_waits_for_the_thumbnails() {
        assert!(!cover_lifts(COVER_QUIET_FRAMES - 1, 0, 0.0, true), "the preview first");
        assert!(cover_lifts(COVER_QUIET_FRAMES, 0, 0.0, true));
        assert!(!cover_lifts(COVER_QUIET_FRAMES, 10, 5.0, true), "ten presets still filming");
        assert!(cover_lifts(COVER_QUIET_FRAMES, 10, COVER_THUMBS_S, true), "never trapped");
        assert!(cover_lifts(COVER_QUIET_FRAMES, 10, 0.0, false));
        assert!(cover_waits_for_thumbs());
    }

    /// rc164-first: the creator cover's bar: half until the preview character is built, then the rest as its
    /// pipelines compile; it never goes back and never reads full while anything waits.
    #[test]
    fn the_cover_shows_real_progress() {
        assert_eq!(cover_progress(0, 0, false, 0.0), 0.0);
        assert_eq!(cover_progress(10, 10, false, 0.0), 0.25);
        assert_eq!(cover_progress(10, 10, true, 0.0), 0.75);
        assert_eq!(cover_progress(10, 30, true, 0.7), 0.7, "more queued: the bar holds");
        assert!(cover_progress(100, 0, true, 0.0) < 1.0);
    }

    /// The Disconnected panel's countdown is one short line (no try count).
    #[test]
    fn reconnect_line_is_plain() {
        assert_eq!(reconnect_line(2.2), "Reconnecting in 3 s.");
        assert_eq!(reconnect_line(0.0), "Reconnecting in 0 s.");
    }

    /// The sheet's `main-update` stop shows the "Update available" notice, and only that stop.
    #[test]
    fn the_sheet_shows_the_update_notice_once() {
        let mut ls = LauncherState::new(Screen::Main, super::super::Settings::default(), None);
        let at = |n: &str| SHEET.iter().position(|(s, _)| *s == n).unwrap();
        sheet_apply(at("main-update"), &mut ls);
        assert_eq!((ls.screen, ls.update.line().as_deref()), (Screen::Main, Some("Update to 1.0.2")));
        assert!(!ls.update.first());
        sheet_apply(at("main-update-after-crash"), &mut ls);
        assert_eq!((ls.screen, ls.update.line().as_deref(), ls.update.first()), (Screen::Main, Some("Update to 1.0.4"), true));
        assert!(!ls.update.asking());
        sheet_apply(at("main-update-notes"), &mut ls);
        assert!(ls.update.asking() && !super::super::update::note_lines(&ls.update.release.as_ref().unwrap().notes).is_empty());
        sheet_apply(at("main"), &mut ls);
        assert_eq!(ls.update.line(), None, "the next stop starts without it");
        assert!(!ls.update.after_crash && !ls.update.popup);
    }

    /// Startup safety: the systems added or changed for the menus' bar, the post-Play loading
    /// screen and connection failures have no conflicting queries (B0001 would panic at startup).
    #[test]
    fn frontend_systems_initialise() {
        let mut w = World::new();
        let mut s = Schedule::default();
        s.add_systems((show_progress, net_failure, loading, update_progress, launcher_root, ui::hl_watch, cursor_policy, menu_frames, default_look, super::super::menu::flow_line, creator_cover, creator_tour));
        s.initialize(&mut w).expect("front-end systems initialise (no B0001)");
    }

    /// RC21 owner play-test: under the menus, the creator and the loading screen the cursor is
    /// shown and released and the input hold is restored, whatever changed them; in game the
    /// game's own grab and hold stand.
    #[test]
    fn cursor_policy_holds_the_menus_cursor() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(State::new(GameState::Launcher)).insert_resource(InputBlocked(false)).add_systems(Update, cursor_policy);
        app.world_mut().spawn((Window { focused: true, ..default() }, PrimaryWindow, CursorOptions { visible: false, grab_mode: CursorGrabMode::Locked, ..default() }));
        let read = |app: &mut App| {
            let c = app.world_mut().query_filtered::<&CursorOptions, With<PrimaryWindow>>().single(app.world()).unwrap();
            (c.visible, c.grab_mode, app.world().resource::<InputBlocked>().0)
        };
        for state in [GameState::Launcher, GameState::Creator, GameState::Loading] {
            app.insert_resource(State::new(state));
            app.update();
            assert_eq!(read(&mut app), (true, CursorGrabMode::None, true), "{state:?}: cursor shown, released, input held");
            // Something hides and grabs it again (and releases the hold) before the next frame.
            let mut q = app.world_mut().query_filtered::<&mut CursorOptions, With<PrimaryWindow>>();
            let mut c = q.single_mut(app.world_mut()).unwrap();
            c.visible = false;
            c.grab_mode = CursorGrabMode::Locked;
            app.world_mut().resource_mut::<InputBlocked>().0 = false;
        }
        app.insert_resource(State::new(GameState::InGame));
        app.update();
        assert_eq!(read(&mut app), (false, CursorGrabMode::Locked, false), "in game the game's own grab stands");
    }

    /// The run condition the in-game key toggles and `cursor_grab` use: only `InGame` in the
    /// launcher's app; always without one.
    #[test]
    fn gameplay_active_is_in_game_only_under_the_launcher() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = World::new();
        assert!(w.run_system_once(super::super::gameplay_active).unwrap(), "no launcher: always");
        for (state, want) in [(GameState::Launcher, false), (GameState::Creator, false), (GameState::Loading, false), (GameState::InGame, true)] {
            w.insert_resource(State::new(state));
            assert_eq!(w.run_system_once(super::super::gameplay_active).unwrap(), want, "{state:?}");
        }
    }

    /// Exit to Main Menu's systems and the ones it changed (the parked body's placement, the
    /// session-scoped connection / placement / dungeon / appearance state) initialise.
    #[test]
    fn exit_to_menu_systems_initialise() {
        let mut w = World::new();
        let mut s = Schedule::default();
        s.add_systems((
            (take_exit_request, run_exit).chain(),
            park_at_start,
            crate::play::place_player_on_level,
            crate::dungeons::travel::watch_fx,
            crate::dungeons::travel::run_swap,
        ));
        s.initialize(&mut w).expect("exit-to-menu systems initialise (no B0001)");
    }

    /// The request is taken once, only in game or loading; the exit then waits out the fade.
    #[test]
    fn exit_request_only_in_game() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(State::new(GameState::Launcher))
            .insert_resource(InputBlocked(false))
            .add_message::<super::super::ExitToMenu>()
            .add_systems(Update, take_exit_request);
        app.world_mut().write_message(super::super::ExitToMenu);
        app.update();
        assert!(!app.world().contains_resource::<Exiting>(), "ignored in the launcher's menus");
        app.insert_resource(State::new(GameState::InGame));
        app.world_mut().write_message(super::super::ExitToMenu);
        app.world_mut().write_message(super::super::ExitToMenu);
        app.update();
        assert!(app.world().contains_resource::<Exiting>());
        assert!(app.world().resource::<InputBlocked>().0, "input stops at once");
        let fades = app.world_mut().query::<&FadeOverlay>().iter(app.world()).count();
        assert_eq!(fades, 1, "one fade for two requests");
    }

    #[test]
    fn restart_reconnect_backs_off() {
        let d: Vec<f32> = (0..AUTO_RECONNECT_TRIES).map(reconnect_delay).collect();
        assert!(d.windows(2).all(|w| w[1] >= w[0]), "{d:?}");
        assert_eq!(d[0], 3.0);
        assert!(d.iter().sum::<f32>() > 120.0, "the tries cover a couple of minutes of restart");
    }

    /// render-129: a slow first load (world at 221 s on Low) keeps waiting while it moves; only a
    /// stall, the cap, or a connect that doesn't finish fails the join.
    #[test]
    fn join_watchdog_waits_for_a_moving_load() {
        // Still loading at 221 s, progress moving: wait (the old fixed 120 s failed here).
        assert_eq!(join_verdict(221.0, None, 1.0, false), JoinVerdict::Wait);
        // Connect started 30 s ago: wait.
        assert_eq!(join_verdict(260.0, Some(30.0), 0.0, false), JoinVerdict::Wait);
        // Load stalled.
        assert_eq!(join_verdict(300.0, None, JOIN_STALL_S + 1.0, false), JoinVerdict::NeverStarted);
        // Trickling forever: capped.
        assert_eq!(join_verdict(JOIN_CAP_S + 1.0, None, 1.0, false), JoinVerdict::NeverStarted);
        // Connect started but no answer / never placed: the original 120 s window, from the connect.
        assert_eq!(join_verdict(400.0, Some(JOIN_TIMEOUT_S + 1.0), 0.0, false), JoinVerdict::NeverAnswered);
        assert_eq!(join_verdict(400.0, Some(JOIN_TIMEOUT_S + 1.0), 0.0, true), JoinVerdict::NeverPlaced);
        // A fast PC is unchanged: connect at 10 s, failure 120 s after it.
        assert_eq!(join_verdict(125.0, Some(115.0), 0.0, true), JoinVerdict::Wait);
    }

    #[test]
    fn only_a_lost_link_reconnects_by_itself() {
        assert!(link_lost("lost the connection to 1.2.3.4:5000: the server stopped answering (nothing received for 6 s; it shut down, or your network dropped)"));
        assert!(!link_lost("1.2.3.4:5000 removed you from the game: too many requests"));
        assert!(!link_lost("couldn't connect to 127.0.0.1:5000 within 60 s"));
    }

    #[test]
    fn failure_line_reads_as_a_sentence() {
        assert_eq!(failure_line("couldn't connect to 127.0.0.1:5000 within 60 s"), "Couldn't connect to 127.0.0.1:5000 within 60 s.");
    }
}
