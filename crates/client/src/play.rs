//! `openhl play [--flat] [--level <key>] ...` â€” third-person play mode.
//!
//! DefaultPlugins + avian3d + `shared::MovementPlugin` (fixed 60 Hz) + camera/input.
//! Until the world loader lands, the only level is `--flat`: a large checkered
//! floor with boxes, ledges, ramps and a stair course.
//!
//! Hooks for the animation state machine (integrated by the owner):
//! - the player root entity carries [`LocalPlayer`], `shared::Locomotion`
//!   (updated every fixed tick) and `shared::PlayerInput`;
//! - the character scene is a child entity marked [`PlayerVisual`] (glTF scene
//!   root; HL's +Z-forward rig rotated 180 deg about Y, feet on the ground).
//!   `PlayerVisualReady` is inserted on it once the scene has spawned.
//!
//! `--autotest` drives scripted `PlayerInput` (walk, jog, sprint, turn, jump,
//! stairs up, ramp down, ramp up, stairs down), logs position/speed/grounded
//! every 0.5 s and a summary, takes screenshots when `--screenshot` is given,
//! and exits by itself.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::{
    f32::consts::PI,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use avian3d::prelude::*;
use bevy::{
    asset::{AssetMetaCheck, RenderAssetUsages},
    image::ImageSampler,
    light::CascadeShadowConfigBuilder,
    prelude::*,
    render::{
        render_resource::{Extent3d, TextureDimension, TextureFormat},
    },
    world_serialization::WorldInstanceReady,
};
use shared::{
    Character, Locomotion, MovementPlugin, PlayerInput,
    movement::{FLOAT_HEIGHT, JOG_SPEED, SPRINT_SPEED, WALK_SPEED},
};

use crate::{
    anim::AnimSet,
    camera::{self, InputSource, LocalPlayer, PlayCameraPlugin},
    hlmaterial,
    world::{LevelPhase, LevelState, LoadLevel},
};

const USAGE: &str = "usage: openhl play [--flat] [--level <key>] [--mesh <character.glb>] [--autotest] \
[--screenshot <out.png>] [--exit-after <secs>] [--quality low|medium|high|ultra]
  --flat        flat test level (default)
  --quality     render preset (default high; env OPENHL_QUALITY); F6/F7/F8 cycle quality/exposure/tonemapper
  --level       converted level key (e.g. courtyard) or level dir; spawns at its player_start
  --world       stream the converted world (cache\\<build>\\world, or --world-dir <dir>); spawns at world.json
                player_start; without a world.json falls back to --level (default courtyard). F5 = streaming overlay
  --mesh        dev: draw the player as this character glb instead of an HL avatar
  --character   M4: spawn as a character saved by `openhl create` (%LOCALAPPDATA%\\OpenHL\\characters\\<name>.ron);
                without it the player is HL's default student, built from the install like every
                character (docs/design/portability.md). F12 opens the character creator on yourself
  --autotest    scripted run: walk/jog/sprint/turn/jump/stairs/ramps, logs + summary, then exits
  --screenshot  with --autotest: also <stem>_sprint/_jump/_stairs.png; otherwise one shot at --exit-after
  --exit-after  seconds after the character is ready (default 3 with --screenshot); caps --autotest
  --novsync     uncapped frame rate (honest frame times for perf runs)
  --texture-pool texture streaming pool in MiB (default 3000; env OPENHL_TEXTURE_POOL_MIB)
  --no-sfx      footsteps/ambience/doors/spells/UI/wind off (docs/design/sfx.md; env OPENHL_SFX_MUTE mutes instead;
                env OPENHL_SFX_VOLUME_DB sets volume, default -6)
music (M5b; HL's score from `hlconv music`, rules in assets/music/rules.ron):
{MUSIC}
multiplayer (M3; docs/design/M3-multiplayer.md):
{NET}
voice chat (M9; docs/design/M9-voice-chat.md; hold V to talk, F1 voice settings):
{VOICE}
controls: WASD move | mouse look (click to grab, Esc releases) | wheel zoom | Shift sprint | Ctrl/Caps walk | Space jump";

fn usage() -> String {
    USAGE.replace("{MUSIC}", crate::audio::MusicSettings::USAGE).replace("{NET}", crate::net::USAGE).replace("{VOICE}", crate::voicechat::USAGE)
}

/// `OPENHL_WINDOW_SIZE=<w>x<h>` (the launcher's Settings screen writes it);
/// unset (the normal `openhl play` case) keeps the original 1280x720.
/// Bevy's task pools, with `OPENHL_ASYNC_THREADS` / `OPENHL_IO_THREADS` overrides (A/B,
/// docs/design/transitions.md §6f). Bevy's defaults give each of the async-compute and IO pools a
/// quarter of the cores, at most 4: tier parses (and `--direct` materialisation), trimesh builds
/// and the GI bake share the first, every glb / texture load the second, so a load of hundreds of
/// tiers queues on 4 threads whatever the machine has. The cap is 8 here (still a quarter of the
/// cores, so 8-thread machines keep 2): transit-7's run B (8 + 8) halved the slowest jump
/// (51.5 -> 25.4 s), whose tiers waited on glb loads queued behind texture loads; transit-7 run A
/// is the 4 + 4 baseline.
/// The async compute pool's threads. Render pipelines compile there (vendored
/// `create_pipeline_task`, up to the pool's size at once behind a loading screen, the RC36 cap in
/// game); tier parses have their own pool (`world::direct::spawn_tier_task`), so above the Low tiers
/// it gets half the CPUs (at most 8) instead of the plan's quarter. With an empty driver cache on the
/// 12-thread profile, 3 at once left 124 of ~300 pipelines compiling at the reveal (to hitch in play);
/// 6 at once had 2 left. Low tiers keep the plan (memory bandwidth); parses back on this pool
/// (`OPENHL_TIER_POOL=0`) keep the plan too.
fn async_compute_threads(plan: usize, cpus: usize, tier: crate::render::Quality, tier_pool_separate: bool) -> usize {
    if tier_pool_separate && tier > crate::render::Quality::Low { plan.max((cpus / 2).min(8)) } else { plan }
}

fn task_pools(quality: Option<crate::render::Quality>) -> bevy::app::TaskPoolPlugin {
    use bevy::app::TaskPoolThreadAssignmentPolicy as Policy;
    let mut o = bevy::app::TaskPoolOptions::default();
    // v18: a long jump's glb loads are the curtain's critical path (render-81/84 T: one
    // destination's glbs took 11-28 s on 7 IO threads, the world camera off the whole time; the
    // same loader headless does ~1700 glbs/s). IO gets half the cores (at most 14) and the compute
    // pool keeps its old size: IO threads sleep unless something loads. `OPENHL_IO_WIDE=0` = old.
    // Hardware scaling (crate::hw::threads, hardware-scaling.md §1): the counts come from the core
    // count and the tier; with `OPENHL_HW_LOW_PRIO=1` every IO / async-compute thread starts below
    // normal priority (opt-in: it starved a 4-CPU box's loaders, hardware-scaling.md §5.4).
    let tier = crate::hw::threads::plan_tier(crate::hw::forced_tier().or(quality).or_else(|| std::env::var("OPENHL_QUALITY").ok().and_then(|v| crate::render::Quality::parse(&v))).unwrap_or_default());
    let plan = crate::hw::threads::plan(crate::hw::threads::logical_cpus(), tier);
    let hook = crate::hw::threads::loader_spawn_hook();
    let fixed = |n: usize, base: Policy| Policy { min_threads: n, max_threads: n, percent: 1.0, on_thread_spawn: hook.clone(), ..base };
    o.async_compute = fixed(async_compute_threads(plan.async_compute, crate::hw::threads::logical_cpus(), tier, crate::world::direct::tier_pool_separate()), o.async_compute);
    if std::env::var("OPENHL_IO_WIDE").map_or(true, |v| v != "0") {
        o.io = fixed(plan.io, o.io);
        o.compute.min_threads = o.compute.min_threads.max(plan.compute);
    } else {
        o.io = Policy { max_threads: o.io.max_threads.max(8), on_thread_spawn: hook.clone(), ..o.io };
    }
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<usize>().ok()).filter(|v| *v > 0);
    if let Some(n) = env("OPENHL_ASYNC_THREADS") {
        o.async_compute = fixed(n, o.async_compute);
    }
    if let Some(n) = env("OPENHL_IO_THREADS") {
        o.io = fixed(n, o.io);
    }
    // Bevy's logger does not exist yet here: the hardware-scaling plugin logs this line at build.
    crate::hw::threads::note_plan(format!(
        "threads: {} CPUs, tier {:?}: IO {}, async compute {}, compute >= {}, texture reads {}{}",
        crate::hw::threads::logical_cpus(),
        tier,
        o.io.max_threads,
        o.async_compute.max_threads,
        o.compute.min_threads,
        plan.tex,
        if hook.is_some() { " (loader pools below normal priority)" } else { "" }
    ));
    bevy::app::TaskPoolPlugin { task_pool_options: o }
}

#[cfg(test)]
mod task_pool_tests {
    use crate::{hw::threads::plan, render::Quality};

    /// The transit-7 wide-IO rule is unchanged for High on every core count it was tuned on.
    #[test]
    fn io_pool_gets_half_the_cores_compute_keeps_its_share() {
        let io_compute = |c: usize| {
            let p = plan(c, Quality::High);
            (p.io, p.compute)
        };
        assert_eq!(io_compute(28), (14, 14));
        assert_eq!(io_compute(16), (8, 8));
        assert_eq!(io_compute(8), (4, 4));
        assert_eq!(io_compute(4), (2, 2));
        assert_eq!(io_compute(64), (14, 48));
    }

    /// The plugin builds with the plan and hooks (no panic; the pools are created by Bevy).
    #[test]
    fn task_pool_plugin_builds() {
        let p = super::task_pools(Some(Quality::Low));
        assert!(p.task_pool_options.io.max_threads >= 2);
        assert!(p.task_pool_options.async_compute.max_threads >= 1);
    }

    /// Pipeline compiles get half the CPUs (at most 8) once tier parses have their own pool, above
    /// the Low tiers; otherwise the plan's quarter.
    #[test]
    fn compile_pool_gets_half_the_cpus() {
        use super::async_compute_threads as f;
        let q = |c: usize, t: Quality| plan(c, t).async_compute;
        assert_eq!(f(q(12, Quality::Medium), 12, Quality::Medium, true), 6, "the 6-core laptop");
        assert_eq!(f(q(28, Quality::High), 28, Quality::High, true), 8);
        assert_eq!(f(q(4, Quality::Medium), 4, Quality::Medium, true), 2);
        assert_eq!(f(q(16, Quality::Low), 16, Quality::Low, true), q(16, Quality::Low), "low tiers keep the plan");
        assert_eq!(f(q(12, Quality::Medium), 12, Quality::Medium, false), q(12, Quality::Medium), "OPENHL_TIER_POOL=0");
    }
}

fn window_resolution() -> bevy::window::WindowResolution {
    let r: (u32, u32) = std::env::var("OPENHL_WINDOW_SIZE")
        .ok()
        .and_then(|v| v.split_once(['x', 'X']).map(|(w, h)| (w.trim().parse(), h.trim().parse())))
        .and_then(|(w, h): (Result<u32, _>, Result<u32, _>)| Some((w.ok()?, h.ok()?)))
        .unwrap_or((1280, 720));
    let r = bevy::window::WindowResolution::from(r);
    // Frame capture (`capture_window`): 1:1 pixels whatever the display scaling.
    if std::env::var_os("OPENHL_CAPTURE_DIR").is_some() { r.with_scale_factor_override(1.0) } else { r }
}

/// Dev frame capture (`crate::cine`, `OPENHL_CAPTURE_DIR`): the window opens unfocused and stays
/// below every other window (it never covers anyone's work), at 1:1 pixels, so a 1920x1080
/// `OPENHL_WINDOW_SIZE` captures exactly 1920x1080 whatever the display scaling.
pub(crate) fn capture_window() -> Window {
    if std::env::var_os("OPENHL_CAPTURE_DIR").is_none() {
        return Window::default();
    }
    Window {
        focused: false,
        window_level: bevy::window::WindowLevel::AlwaysOnBottom,
        // `OPENHL_CAPTURE_START_MINIMISED=1`: created hidden, then shown minimised without
        // activation by shot.rs (the cold "hidden" check; capture continues on its canvas).
        visible: !crate::shot::start_minimised(),
        ..default()
    }
}

/// `OPENHL_WINDOW_MODE=windowed|borderless|fullscreen` (the launcher's Settings
/// screen writes it); unset keeps the original windowed mode.
fn window_mode() -> bevy::window::WindowMode {
    use bevy::window::WindowMode;
    match std::env::var("OPENHL_WINDOW_MODE").ok().as_deref() {
        Some("borderless") => WindowMode::BorderlessFullscreen(MonitorSelection::Current),
        Some("fullscreen") => WindowMode::Fullscreen(MonitorSelection::Current, VideoModeSelection::Current),
        _ => WindowMode::Windowed,
    }
}

#[derive(Resource, Clone, Debug)]
pub struct PlayArgs {
    pub level: Option<String>,
    /// `--world` (Some(None) = default export) / `--world-dir <dir>`.
    pub world: Option<Option<PathBuf>>,
    /// `--mesh <glb>` (dev): the player drawn as this glb instead of an HL avatar.
    pub mesh: Option<PathBuf>,
    pub autotest: bool,
    pub screenshot: Option<PathBuf>,
    pub exit_after: Option<f32>,
    /// `--novsync`: uncapped frame rate (perf measurement).
    pub novsync: bool,
    pub quality: Option<crate::render::Quality>,
    /// Texture streaming pool, MiB (default: env OPENHL_TEXTURE_POOL_MIB, else 3000).
    pub texture_pool: Option<f32>,
    /// M5b music (None = --no-music).
    pub music: Option<crate::audio::MusicSettings>,
    /// SFX (docs/design/sfx.md): `--no-sfx` turns off footsteps/ambience/doors/spells/UI/wind.
    pub no_sfx: bool,
    /// M3: `--connect ...` (None = offline, exactly as before).
    pub net: Option<crate::net::NetArgs>,
    /// M4: `--character <name>` (a creator save); the avatar builder replaces `--mesh`.
    pub character: Option<String>,
    /// M9 voice chat flags (`--mic`, `--voice-mode`, ...).
    pub voice: crate::voicechat::VoiceArgs,
}

pub fn parse(mut it: impl Iterator<Item = String>) -> anyhow::Result<PlayArgs> {
    let mut a = PlayArgs {
        level: None,
        world: None,
        mesh: None,
        autotest: false,
        screenshot: None,
        exit_after: None,
        novsync: false,
        quality: None,
        texture_pool: None,
        music: Some(crate::audio::MusicSettings::default()),
        no_sfx: false,
        net: None,
        character: None,
        voice: crate::voicechat::VoiceArgs::default(),
    };
    let mut net = crate::net::NetFlags::default();
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} needs a value\n{}", usage()));
        match arg.as_str() {
            "--flat" => a.level = None,
            "--level" => a.level = Some(val("--level")?),
            "--world" => a.world = Some(a.world.clone().flatten()),
            "--world-dir" => a.world = Some(Some(val("--world-dir")?.into())),
            "--mesh" => a.mesh = Some(val("--mesh")?.into()),
            "--character" => a.character = Some(val("--character")?),
            "--autotest" => a.autotest = true,
            "--screenshot" => a.screenshot = Some(val("--screenshot")?.into()),
            "--exit-after" => a.exit_after = Some(val("--exit-after")?.parse().context("--exit-after")?),
            "--texture-pool" => a.texture_pool = Some(val("--texture-pool")?.parse().context("--texture-pool")?),
            "--no-sfx" => a.no_sfx = true,
            "--novsync" => a.novsync = true,
            "--quality" => {
                let v = val("--quality")?;
                a.quality = Some(crate::render::Quality::parse(&v).with_context(|| format!("unknown --quality {v}"))?)
            }
            "-h" | "--help" => { println!("{}", usage()); std::process::exit(0) }
            s if net.parse_flag(s, || it.next().with_context(|| format!("{s} needs a value")))? => {}
            s if a.voice.parse_flag(s, || it.next().with_context(|| format!("{s} needs a value")))? => {}
            s => {
                let mut enabled = a.music.is_some();
                let mut m = a.music.take().unwrap_or_default();
                if !m.parse_flag(s, &mut enabled, || it.next().with_context(|| format!("{s} needs a value")))? {
                    bail!("unknown argument {s}\n{}", usage());
                }
                a.music = enabled.then_some(m);
            }
        }
    }
    if a.screenshot.is_some() && a.exit_after.is_none() && !a.autotest {
        a.exit_after = Some(3.0);
    }
    a.net = net.finish()?;
    a.voice = std::mem::take(&mut a.voice).finish()?;
    if a.net.is_some() && a.autotest {
        bail!("--autotest drives the offline flat course; online scripted runs use --bot");
    }
    Ok(a)
}

pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let args = parse(args)?;
    if args.net.as_ref().is_some_and(|n| n.headless) {
        return crate::net::bot::run_headless(args);
    }
    run(args)
}

/// `openhl play ... --headless`: no window, so no gpu.lock (main.rs).
pub fn is_headless(args: &[String]) -> bool {
    args.iter().any(|a| a == "--headless")
}

/// How the play mode is built into an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Embed {
    /// `openhl play ...`: exactly the dev entry point (window, world, player, exit logic).
    Standalone,
    /// The player launcher's single app (docs/design/launcher.md): the same world, player
    /// and plugins, built before the launcher's menus open so everything loads behind them.
    /// Direct mode is still being enabled on a background thread (`hl://` is registered
    /// deferred), the world is requested by the launcher once that finishes, the player is
    /// placed only once the launcher's Loading state begins, and the HUD / ready / exit
    /// logic runs in its `InGame` state only.
    FrontEnd,
}

fn run(args: PlayArgs) -> anyhow::Result<()> {
    let mut app = App::new();
    build(&mut app, args, Embed::Standalone)?;
    let exit = app.run();
    if let Some(s) = crate::shot::since_exit() {
        eprintln!("exit: app.run returned {s:.2} s after AppExit ({exit:?})");
    }
    match exit {
        AppExit::Success => Ok(()),
        AppExit::Error(code) => bail!("play exited with error code {code}"),
    }
}

/// Wall time of [`build`]'s parts (plugin builds read the install and the cache synchronously),
/// for the startup lines: "sources 310, engine 900, ..." (parts under 5 ms left out).
#[derive(Default)]
struct BuildLaps {
    at: Option<std::time::Instant>,
    parts: Vec<(&'static str, f32)>,
}

impl BuildLaps {
    fn start() -> Self {
        BuildLaps { at: Some(std::time::Instant::now()), parts: Vec::new() }
    }

    fn lap(&mut self, name: &'static str) {
        let now = std::time::Instant::now();
        if let Some(at) = self.at.replace(now) {
            self.parts.push((name, (now - at).as_secs_f32() * 1000.0));
        }
    }

    fn line(&self) -> String {
        let shown: Vec<String> = self.parts.iter().filter(|(_, ms)| *ms >= 5.0).map(|(n, ms)| format!("{n} {ms:.0}")).collect();
        if shown.is_empty() { "every part under 5 ms".to_owned() } else { shown.join(", ") }
    }
}

/// The last [`build`]'s laps ([`BuildLaps::line`]), for the launcher's `startup: app built` line.
static BUILD_LAPS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub(crate) fn build_laps() -> String {
    BUILD_LAPS.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Adds everything `openhl play` runs to `app` (DefaultPlugins included). See [`Embed`].
pub(crate) fn build(app: &mut App, args: PlayArgs, embed: Embed) -> anyhow::Result<()> {
    let mut laps = BuildLaps::start();
    build_timed(app, args, embed, &mut laps)?;
    let line = laps.line();
    if embed != Embed::FrontEnd {
        info!("startup: play::build parts (ms): {line}");
    }
    if let Ok(mut s) = BUILD_LAPS.lock() {
        *s = line;
    }
    Ok(())
}

fn build_timed(app: &mut App, args: PlayArgs, embed: Embed, laps: &mut BuildLaps) -> anyhow::Result<()> {
    let front = embed == Embed::FrontEnd;
    // `--mesh` (dev): the character glb through its own asset source (any dir on disk).
    let mesh_file = match &args.mesh {
        Some(m) if m.is_file() => {
            let abs = std::path::absolute(m)?;
            let dir = abs.parent().context("mesh has no parent dir")?;
            // Phase 3: the character's skeletal glb decoded natively (skel_native), hlconv's as the rig fallback.
            app.register_asset_source("player", crate::skel_native::overlay_source(dir));
            Some(format!("player://{}", abs.file_name().context("no file name")?.to_string_lossy()))
        }
        Some(m) => {
            error!("play: --mesh {} not found; the player is an HL avatar instead", m.display());
            None
        }
        None => None,
    };
    // The broom, wand, mounts and creatures: skeletal packages decoded from the install into
    // the runtime cache on first use, with their materials (`props://<Mesh>.glb`).
    let props = crate::skel_native::props_dir();
    if let Some(dir) = &props {
        app.register_asset_source(crate::skel_native::PROPS, crate::skel_native::overlay_source(dir));
    }
    // Dev leftovers that still name hlconv exports (`scratch://`), when that folder exists.
    if let Some(dir) = crate::net::scratch_dir() {
        app.register_asset_source("scratch", crate::skel_native::overlay_source(&dir));
    }
    // `--world`: the streamed world when a world.json exists, else the --level behaviour.
    // The launcher (FrontEnd) opens before direct mode is on: its world dir is where
    // `direct::enable` (running on the launcher's prep thread) will put the runtime world.
    let world_dir = match (&args.world, front) {
        (_, true) => Some(crate::world::direct::predicted_root().context("no Hogwarts Legacy install (runtime world dir)")?),
        (Some(w), false) => {
            let d = crate::world::stream::resolve_world(w.as_deref())?;
            if d.is_none() {
                eprintln!("play: no world.json found; falling back to --level {}", args.level.as_deref().unwrap_or("courtyard"));
            }
            d
        }
        (None, false) => None,
    };
    let level_arg = match (&args.world, &world_dir) {
        (_, Some(_)) => None,
        (Some(_), None) => Some(args.level.clone().unwrap_or_else(|| "courtyard".into())),
        (None, None) => args.level.clone(),
    };
    let level_dir = level_arg.as_deref().map(crate::world::inspect::resolve).transpose()?;
    laps.lap("world dir");
    let world = match (&world_dir, front) {
        (Some(_), true) => Some(crate::world::register_sources_deferred(app)),
        (Some(w), false) => Some(crate::world::register_sources(app, std::slice::from_ref(w))),
        (None, _) => level_dir
            .as_ref()
            .map(|d| crate::world::register_sources(app, &[d.parent().unwrap_or(d).to_path_buf()])),
    };
    let mut mat_dirs = match (&mesh_file, &args.mesh) {
        (Some(_), Some(m)) => hlmaterial::default_dirs(m),
        _ => vec![],
    };
    mat_dirs.extend(props);
    // M4: the avatar catalog builds `--character` and every remote player's replicated look.
    let look = args.character.as_deref().map(crate::appearance::load_character_arg).transpose()?;
    laps.lap("world sources");
    let avatar = match crate::appearance::register_sources(app) {
        Ok((plugin, dir)) => {
            // Character textures load whole (never queued behind the world's streaming).
            app.insert_resource(hlmaterial::DirectDirs(vec![dir.clone()]));
            mat_dirs.push(dir);
            Some(plugin)
        }
        Err(e) if look.is_some() => return Err(e.context("--character needs the avatar catalog")),
        Err(e) => {
            error!("play: NO CHARACTER CATALOG ({e:#}): the Hogwarts Legacy install could not be read, so characters without --mesh are drawn as capsules");
            None
        }
    };
    AVATARS.store(avatar.is_some(), std::sync::atomic::Ordering::Relaxed);
    laps.lap("avatar catalog");
    let materials = hlmaterial::register_sources(app, &mat_dirs);
    laps.lap("material sources");
    // The biped always; the M3b mounts (hippogriff/graphorn/thestral) and M4b creature sets
    // when their clips are available (each is skipped on its own otherwise). Graphorn and
    // thestral were missing here (backlog item 8 live check, 2026-10-01): their `.ron` sets
    // exist on disk but were never registered, so mounting either logged "animset ... was not
    // registered" and rode an unposed, unanimated mesh.
    // "npc": NPCs' lighter set (docs/design/npc-schedules.md "Performance").
    // "broom": the flying broom's own clips, which also put its seat where the rider clips expect it (net/broom.rs).
    let mut optional: Vec<String> = vec!["hippogriff".into(), "graphorn".into(), "thestral".into(), "npc".into(), "ghost".into(), "broom".into()];
    // rc164-mem3: creature sets (enemies, beasts, world-event rigs, plants) load when the first
    // creature of the kind appears and go some time after the last one; the humanoid sets, the
    // broom and the mounts above stay for the session (`anim::runtime::gate_scenes`).
    let resident = optional.clone();
    let mut on_demand: Vec<String> = crate::net::creatures::animsets();
    on_demand.extend(crate::gathering::living::animsets());
    on_demand.extend(crate::gathering::turrets::animsets());
    // rc181: the painted characters' idles (`objects::portrait`), while one of them is live.
    on_demand.extend(crate::objects::portrait::animsets());
    on_demand.retain(|s| s != "biped" && !resident.contains(s));
    optional.extend(on_demand.iter().cloned());
    let optional: Vec<&str> = optional.iter().map(String::as_str).collect();
    let on_demand: Vec<&str> = on_demand.iter().map(String::as_str).collect();
    let anim = crate::anim::register_sources_lenient(app, &["biped"], &optional, &on_demand)?;
    // NPC voices (docs/design/npc-schedules.md "Voices"): lip-sync clips decode on load from
    // `<rt>/vo` (online play and the launcher's online path only).
    let vo_dir = if args.net.is_some() || front { crate::net::voices::vo_dir() } else { None };
    if let Some(d) = &vo_dir {
        crate::voice::register_source(app, d);
    }
    laps.lap("animsets + voice sources");

    // Windowed sessions also log to <OpenHL home>/logs (release.rs; `openhl report` sends them).
    #[cfg(not(feature = "systrace"))]
    let defaults = DefaultPlugins.set(bevy::log::LogPlugin { custom_layer: crate::release::log_layer, ..default() });
    #[cfg(feature = "systrace")]
    let defaults = DefaultPlugins;
    // Diagnostic builds only (`--features client/systrace`, perf.rs): per-system span totals in the log.
    #[cfg(feature = "systrace")]
    let defaults = defaults.set(bevy::log::LogPlugin { custom_layer: crate::perf::systrace::layer, ..default() });
    app.add_plugins(
        defaults
            .set(AssetPlugin {
                meta_check: AssetMetaCheck::Never,
                ..default()
            })
            .set(crate::render::render_plugin())
            .set(task_pools(args.quality))
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: "OpenHL".into(),
                    resolution: window_resolution(),
                    mode: window_mode(),
                    present_mode: if args.novsync { bevy::window::PresentMode::AutoNoVsync } else { bevy::window::PresentMode::AutoVsync },
                    ..capture_window()
                }),
                ..default()
            }),
    );
    laps.lap("engine");
    app.add_plugins((materials, anim));
    laps.lap("materials + anim");
    app.add_plugins(crate::render::RenderQualityPlugin(crate::render::RenderSettings::from_env().with_quality(args.quality)));
    laps.lap("render data");
    // Hardware scaling (docs/design/hardware-scaling.md): the detected profile, the tier's knobs
    // and the overload governor. After the render settings it follows.
    app.add_plugins(crate::hw::HardwareScalingPlugin)
    .add_plugins((PhysicsPlugins::default(), MovementPlugin, PlayCameraPlugin, crate::camframe::CamFramePlugin, crate::cine::CinePlugin, shared::phys_tree::PhysTreePacePlugin))
    // No whole-world transform propagation before every physics step (perf-1: 8.3 ms/frame; the
    // render-65 hall trace's `mark_dirty_trees` + propagation): only physics-posed entities whose
    // `Transform` moved get their `GlobalTransform` refreshed (shared::phys_sync, equivalence test
    // `lean_sync_matches_stock_propagation`). `OPENHL_PHYS_PROPAGATE=1`: avian's stock pass.
    .add_plugins(shared::phys_sync::LeanPhysicsTransformPlugin)
    // WP-FL8 (render-9: 0.3-2.8 s client physics ticks while tier colliders stream in during flight;
    // narrow/broad/solver stayed under 8 ms, the rest was collider bookkeeping), the server's two fixes:
    // - the static tree optimises in place instead of cloning the whole BVH after every insert. Safe:
    //   the tree is only out between the broad phase and the solver's end, and nothing of ours queries
    //   it there (no collision hooks; tnua's sensors, flight and every other spatial query run in
    //   FixedUpdate / Update). `OPENHL_PHYS_TREE_IN_PLACE=0`: A/B.
    // - render-34 (trace of world entry; play-build2-smoke's 4.8–12.8 s "physics solver" stalls):
    //   the only long physics span was `block_on_optimize_trees` (365–1018 ms per tick, the stall's
    //   ticks × catch-up). With async tasks the optimisation is a task on the AsyncComputeTaskPool,
    //   which at world entry is saturated by glb decodes, tier parses and terrain loads, and
    //   `block_on` waits for a free worker. Paced (phys_tree.rs), the pass is a ≤512-leaf reinsert:
    //   cheaper inline than queued. Inline by default; `OPENHL_PHYS_TREE_ASYNC=1` = avian's tasks.
    .insert_resource(avian3d::prelude::ColliderTreeOptimization {
        use_async_tasks: std::env::var("OPENHL_PHYS_TREE_ASYNC").is_ok_and(|v| v == "1"),
        optimize_in_place: !std::env::var("OPENHL_PHYS_TREE_IN_PLACE").is_ok_and(|v| v == "0"),
        ..default()
    })
    // - avian computes each new collider's mass twice (insert hook, then `update_collider_mass_properties`
    //   for every Changed collider); static level colliders never change after insert, but any other new
    //   collider (a door leaf) made that pass walk every level collider added since. Off; ours skips
    //   `LevelCollider`s. `OPENHL_COLLIDER_MASS_ALWAYS=1`: avian's own pass (A/B).
    .configure_sets(
        FixedPostUpdate,
        avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::UpdateColliderMassProperties.run_if(collider_mass_avian),
    )
    .add_systems(
        FixedPostUpdate,
        update_non_level_collider_mass
            .run_if(not(collider_mass_avian))
            .in_set(avian3d::schedule::PhysicsSystems::Prepare)
            .after(avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::UpdateColliderMassProperties)
            .before(avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::QueueRecomputation),
    )
    // M3b: the broom under flying characters and their flight attitude (offline and online).
    .add_plugins((crate::net::broom::BroomVisualPlugin, crate::net::mount::MountVisualPlugin, crate::skin_compact::SkinCompactPlugin));
    laps.lap("hw + physics + mounts");
    // HL's own UI look (fonts, colours, frames) for the HUD and creator, read from the install.
    app.add_plugins(crate::ui_theme::UiThemePlugin)
    .add_plugins((crate::shot::ShotPlugin, crate::winfocus::WinFocusPlugin, crate::monitor_guard::MonitorGuardPlugin))
    .insert_resource(ClearColor(Color::srgb(0.55, 0.68, 0.85)))
    .insert_resource(GlobalAmbientLight {
        color: Color::srgb(0.85, 0.9, 1.0),
        brightness: 500.0,
        ..default()
    })
    .insert_resource(PlayerMesh(mesh_file))
    .init_resource::<Run>()
    .add_systems(Startup, (spawn_lights, spawn_hud));
    laps.lap("ui");
    if front {
        // The launcher's states gate the game's HUD and ready/exit logic (menus first).
        app.init_state::<crate::launcher::GameState>().add_systems(
            Update,
            (sync_visual_locomotion, (mark_ready, hud, log_state, auto_exit).chain().run_if(in_state(crate::launcher::GameState::InGame))).chain(),
        );
    } else {
        app.add_systems(Update, (sync_visual_locomotion, mark_ready, hud, log_state, auto_exit).chain());
    }
    // Online, the server spawns our player (net::attach_local_player).
    let online = args.net.clone();
    let automated = args.exit_after.is_some() || args.autotest || online.as_ref().is_some_and(|n| n.bot.is_some());
    if online.is_none() {
        app.add_systems(Startup, spawn_player);
    }
    if let Some(plugin) = avatar {
        app.add_plugins((plugin, crate::appearance::creator::CreatorPlugin { standalone: false }));
    }
    laps.lap("avatars + creator");
    if let Some(look) = look {
        app.insert_resource(crate::appearance::LocalAppearance(look));
    }
    let mut parked = false;
    if let Some(p) = args.texture_pool.filter(|p| *p > 0.0) {
        app.insert_resource(crate::texstream::TexStreamSettings { pool_mib: p, ..default() });
    }

    match (world, level_dir) {
        (Some(world), _) if world_dir.is_some() => {
            // Streamed world: the body is parked until the tiers around world.json's
            // player_start (and their colliders) are ready.
            app.add_plugins((world, crate::terrain::TerrainPlugin, crate::water::WaterPlugin, crate::objects::ObjectsPlugin, crate::daynight::DayNightPlugin, crate::decals::DecalsPlugin))
                .insert_resource(LevelToLoad(world_dir.clone().unwrap_or_default()));
            // The launcher requests the world itself, once its prep thread has enabled direct mode.
            if !front {
                app.add_systems(Startup, request_world);
            }
            parked = true;
        }
        (Some(world), Some(dir)) => {
            // The body is parked (physics disabled) until the level is ready, then
            // placed at its player_start.
            app.add_plugins((world, crate::terrain::TerrainPlugin, crate::water::WaterPlugin, crate::objects::ObjectsPlugin, crate::daynight::DayNightPlugin, crate::decals::DecalsPlugin))
                .insert_resource(LevelToLoad(dir))
                .add_systems(Startup, request_level);
            parked = true;
        }
        _ => {
            app.add_systems(Startup, spawn_flat_level);
            // Online on the flat level: the dungeon travel systems (net) write `LoadWorld`, which
            // only the world plugin registers; without it they panic every frame.
            if online.is_some() {
                app.add_message::<crate::world::stream::LoadWorld>();
            }
        }
    }
    laps.lap("world");
    // What "playable" waits for (world, placement, near tiers, textures, pipelines); the
    // launcher's loading screen reads it, standalone play gets its own loading screen.
    app.add_plugins(crate::loadscreen::ReadinessPlugin { online: online.is_some() });
    if parked {
        // Converts HL's portrait movies in the background on first need (paintings are stills until then).
        app.add_plugins(crate::video_convert::VideoConvertPlugin);
    }
    if parked && !front {
        app.add_plugins(crate::loadscreen::LoadScreenPlugin);
    }
    if parked && online.is_none() {
        if front {
            // Placed (physics on) once the launcher's Loading state starts, never under the menus.
            // Offline only: an armed (online) session's body comes from the server.
            app.add_systems(
                Update,
                place_player_on_level
                    .before(mark_ready)
                    .run_if(in_state(crate::launcher::GameState::Loading).or_else(in_state(crate::launcher::GameState::InGame)))
                    .run_if(|| !crate::net::armed()),
            );
        } else {
            app.add_systems(Update, place_player_on_level.before(mark_ready));
        }
    }

    laps.lap("loading screen");
    if let Some(mut music) = args.music.clone() {
        // Without a streamed world the area is the level's key (e.g. courtyard).
        if world_dir.is_none() {
            music.level_key = Some(level_arg.clone().unwrap_or_else(|| "flat".into()));
        }
        if front {
            // The dev readout stays off behind the launcher's menus (F10 still shows it).
            music.hud = false;
        }
        app.add_plugins(crate::audio::MusicPlugin(music));
    }
    laps.lap("music");
    if !args.no_sfx {
        app.add_plugins(crate::sfx::SfxPlugin);
    } else {
        // Many systems (weather, floo, gathering, worldfx, vignettes) write `SfxEvent`; without the
        // plugin nothing reads them, but the message must still exist or those systems fail
        // parameter validation and the client exits on its first frame.
        app.add_message::<crate::sfx::SfxEvent>();
    }
    laps.lap("sfx");
    // Eye blinks on every head with HL's lid morphs (no-op without morph heads).
    app.add_plugins(crate::eyes::plugin);
    // HL facial animation layers (OPENHL_FACE_ANIM=0 turns them off).
    app.add_plugins(crate::face::plugin);
    app.add_plugins(crate::lookat::plugin);
    app.add_plugins(crate::footik::plugin);
    // Hair / hat / dress / scarf swing (HL's AnimDynamics nodes; OPENHL_CLOTH_SIM=0 turns it off).
    app.add_plugins(crate::animdyn::plugin);
    // Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"): harmless without a world/net/sfx —
    // its systems all take their dependencies as `Option<Res<..>>` and no-op until they're there.
    app.add_plugins(crate::weather::WeatherPlugin);
    // Glitch tagger (off unless OPENHL_GLITCH_TAGGER=1): tag broken models / NPCs.
    app.add_plugins(crate::glitchtag::GlitchTagPlugin);
    laps.lap("face + cloth + weather");
    if args.autotest {
        app.insert_resource(InputSource::Scripted)
            .init_resource::<Autotest>()
            .add_systems(PreUpdate, drive_autotest.before(bevy_enhanced_input::prelude::EnhancedInputSystems::Apply));
    }
    if front {
        // The launcher's Online choice comes later: the client is built inert and armed on
        // Play (`net::arm`), then connects once the world is loaded, as `--connect` does.
        let placeholder = crate::net::NetFlags { connect: Some("127.0.0.1".into()), ..default() }.finish()?.context("net placeholder")?;
        app.insert_resource(crate::net::NetDeferred)
            .add_plugins((crate::net::NetClientPlugin { args: placeholder, headless: false }, crate::net::avatar::AvatarPlugin));
        // M9: the mic opens only once an online session has joined (or F1 is used).
        app.add_plugins(crate::voicechat::VoiceChatPlugin { args: args.voice.clone(), headless: false });
    }
    if let Some(d) = vo_dir {
        // Playback only (no microphone); `--no-sfx` keeps it silent but still lip-syncs.
        let settings = crate::voice::VoiceSettings { dir: Some(d), native: true, audio: !args.no_sfx, ..default() };
        app.add_plugins((crate::voice::VoicePlugin(settings), crate::net::voices::NpcVoicePlugin));
    }
    if let Some(net) = online {
        app.add_plugins((crate::net::NetClientPlugin { args: net.clone(), headless: false }, crate::net::avatar::AvatarPlugin))
            // M9 voice chat (docs/design/M9-voice-chat.md).
            .add_plugins(crate::voicechat::VoiceChatPlugin { args: args.voice.clone(), headless: false });
        if let Some(script) = &net.bot {
            app.insert_resource(InputSource::Scripted)
                .add_plugins(crate::net::bot::BotPlugin::new(script, &net.name)?)
                .add_systems(Update, take_bot_shots.before(auto_exit));
        }
    }
    laps.lap("net + voice");
    hard_exit_watch(args.exit_after);
    // Self-close before the PC is dragged down (owner 2026-10-03); frame-rate guard on automated runs.
    app.add_plugins(crate::safety::SafetyPlugin { guard_fps: automated });
    app.insert_resource(args);
    laps.lap("safety");
    Ok(())
}

// ---------------------------------------------------------------------------
// Player
// ---------------------------------------------------------------------------

/// `player://` path of the `--mesh` character glb (dev). None = HL avatars (the normal case),
/// or a capsule stand-in when the install can't be read ([`capsule_fallback`]).
#[derive(Resource)]
pub(crate) struct PlayerMesh(pub(crate) Option<String>);

/// The avatar catalog is available (set by `build`): characters without a glb are avatars.
static AVATARS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Characters with no glb would be drawn as capsules: no avatar catalog (the install could not
/// be read). The last resort only; logged loudly when it happens.
pub(crate) fn capsule_fallback(mesh: &Option<String>) -> bool {
    mesh.is_none() && !AVATARS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The character's glTF scene root (child of the [`LocalPlayer`] body).
/// The animation state machine attaches here.
#[derive(Component)]
pub struct PlayerVisual;

/// Any character's visual child (local or, in M3, a remote player's avatar).
#[derive(Component)]
pub struct CharacterVisual;

/// Inserted on the [`PlayerVisual`] entity once its scene has spawned.
#[derive(Component)]
pub struct PlayerVisualReady;

/// `OPENHL_COLLIDER_MASS_ALWAYS=1`: avian's own collider mass pass (see the physics setup).
fn collider_mass_avian(mut always: Local<Option<bool>>) -> bool {
    *always.get_or_insert_with(|| std::env::var("OPENHL_COLLIDER_MASS_ALWAYS").is_ok_and(|v| v == "1"))
}

/// avian's `update_collider_mass_properties`, minus static level colliders (as the server's).
#[allow(clippy::type_complexity)]
fn update_non_level_collider_mass(
    mut q: Query<
        (&avian3d::prelude::Collider, &avian3d::prelude::ColliderDensity, &mut avian3d::prelude::ColliderMassProperties),
        (
            Or<(Changed<avian3d::prelude::Collider>, Changed<avian3d::prelude::ColliderDensity>)>,
            Without<avian3d::prelude::Sensor>,
            Without<crate::world::LevelCollider>,
        ),
    >,
) {
    for (c, density, mut props) in &mut q {
        *props = avian3d::prelude::ColliderMassProperties::from(c.mass_properties(density.0));
    }
}

/// Spawn point (body origin): feet on the floor at the world origin.
const SPAWN: Vec3 = Vec3::new(0.0, FLOAT_HEIGHT, 0.0);

/// Everything the local player's body carries besides its transform and physics
/// (M3 inserts this on the server-spawned, predicted entity).
pub(crate) fn local_player_bundle() -> impl Bundle {
    (
        Name::new("LocalPlayer"),
        LocalPlayer,
        // Terrain colliders follow the player.
        crate::terrain::TerrainFocus,
        // Rendered between 60 Hz physics ticks.
        TransformInterpolation,
        Visibility::default(),
        camera::on_foot_controls(),
        // Written by the controller once the body exists.
        Locomotion::IDLE,
        PlayerInput::default(),
    )
}

/// The offline local player (parked, no physics, with a level/world until placed). Also the
/// launcher's Exit to Main Menu, which brings back the parked body the menus show.
pub(crate) fn spawn_player(
    mut commands: Commands,
    assets: Res<AssetServer>,
    mesh: Res<PlayerMesh>,
    level: Option<Res<LevelToLoad>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let player = commands.spawn((local_player_bundle(), Transform::from_translation(SPAWN))).id();
    // With a level, the physics body is created only once the player is placed
    // (toggling RigidBodyDisabled trips avian 0.7's island bookkeeping).
    if level.is_none() {
        commands.entity(player).insert(Character);
    }
    spawn_character_visual(&mut commands, player, &mesh.0, &assets, &mut meshes, &mut materials, true);
}

/// The character as a child of `body`, driven by the animation state machine from its own
/// `Locomotion` (copied from the body): the `--mesh` glb, else an empty visual the M4 avatar
/// builder turns into an HL character (`appearance::adopt_local` / `adopt_remote`), else (no
/// install to build characters from) a capsule.
/// `local`: the [`PlayerVisual`] the ready/screenshot logic waits for.
pub(crate) fn spawn_character_visual(
    commands: &mut Commands,
    body: Entity,
    mesh: &Option<String>,
    assets: &AssetServer,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    local: bool,
) -> Entity {
    // HL rigs face +Z; Bevy forward is -Z. Feet sit FLOAT_HEIGHT below the body origin.
    let visual_tf = Transform::from_xyz(0.0, -FLOAT_HEIGHT, 0.0).with_rotation(Quat::from_rotation_y(PI));
    let name = Name::new(if local { "PlayerVisual" } else { "RemoteVisual" });
    match mesh {
        Some(path) => {
            let mut v = commands.spawn((
                name,
                CharacterVisual,
                AnimSet::new("biped"),
                Locomotion::IDLE,
                WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path.clone()))),
                visual_tf,
                ChildOf(body),
            ));
            if local {
                v.insert(PlayerVisual).observe(|ev: On<WorldInstanceReady>, mut commands: Commands| {
                    commands.entity(ev.entity).insert(PlayerVisualReady);
                });
            }
            v.id()
        }
        None if !capsule_fallback(mesh) => {
            // The avatar builder adopts it (and marks the local one ready once it is built).
            let mut v = commands.spawn((name, CharacterVisual, Locomotion::IDLE, visual_tf, Visibility::default(), ChildOf(body)));
            if local {
                v.insert(PlayerVisual);
            }
            v.id()
        }
        None => {
            error!("play: drawing {} as a CAPSULE: no character catalog (the game install could not be read)", if local { "the player" } else { "a remote character" });
            let color = if local { Color::srgb(0.7, 0.3, 0.25) } else { Color::srgb(0.25, 0.4, 0.7) };
            let mut v = commands.spawn((
                name,
                CharacterVisual,
                Mesh3d(meshes.add(Capsule3d::new(0.35, 1.1))),
                MeshMaterial3d(materials.add(color)),
                Transform::from_xyz(0.0, 0.9 - FLOAT_HEIGHT, 0.0),
                ChildOf(body),
            ));
            if local {
                v.insert((PlayerVisual, PlayerVisualReady));
            }
            v.id()
        }
    }
}

/// The animation machine reads `Locomotion` on the visual; the controller writes it on the body.
fn sync_visual_locomotion(
    body: Query<&Locomotion, (With<LocalPlayer>, Without<PlayerVisual>)>,
    mut visual: Query<(&ChildOf, &mut Locomotion), With<PlayerVisual>>,
) {
    for (parent, mut loco) in &mut visual {
        if let Ok(src) = body.get(parent.parent()) {
            *loco = *src;
        }
    }
}

// ---------------------------------------------------------------------------
// Converted level (`--level <key>`)
// ---------------------------------------------------------------------------

#[derive(Resource)]
pub(crate) struct LevelToLoad(pub(crate) PathBuf);

fn request_level(level: Res<LevelToLoad>, mut load: MessageWriter<LoadLevel>) {
    load.write(LoadLevel { dir: level.0.clone() });
}

fn request_world(world: Res<LevelToLoad>, mut load: MessageWriter<crate::world::stream::LoadWorld>) {
    load.write(crate::world::stream::LoadWorld { dir: world.0.clone() });
}

/// Once the level is ready, teleport the parked body to player_start and enable physics.
pub(crate) fn place_player_on_level(
    mut commands: Commands,
    state: Res<LevelState>,
    time: Res<Time>,
    spatial: SpatialQuery,
    mut failed: Local<bool>,
    mut ready_since: Local<Option<f32>>,
    // Not placed yet = no physics body. (Was a one-shot `Local`: the launcher's Exit to Main
    // Menu brings back a fresh parked body, which the next offline Play must place again.)
    mut player: Query<(Entity, &mut Transform), (With<LocalPlayer>, Without<Character>)>,
    mut exit: MessageWriter<AppExit>,
) {
    if *failed || player.is_empty() {
        return;
    }
    match state.phase {
        LevelPhase::Ready => {}
        LevelPhase::Failed => {
            error!("level failed: {}", state.error.as_deref().unwrap_or("?"));
            exit.write(AppExit::error());
            *failed = true;
            return;
        }
        _ => return,
    }
    let (mut feet, yaw) = state.player_start.unwrap_or((Vec3::ZERO, 0.0));
    // Colliders are built asynchronously: only drop the body once there is
    // ground under the start (otherwise it falls into whatever loads later).
    let since = *ready_since.get_or_insert(time.elapsed_secs());
    let probe = feet + Vec3::Y * 2.0;
    match spatial.cast_ray(probe, Dir3::NEG_Y, 12.0, true, &SpatialQueryFilter::default()) {
        Some(hit) => feet.y = probe.y - hit.distance,
        None if time.elapsed_secs() - since < 20.0 => return,
        None => warn!("no ground collider under player_start after 20 s; placing anyway"),
    }
    let Ok((entity, mut tf)) = player.single_mut() else { return };
    tf.translation = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
    tf.rotation = Quat::from_rotation_y(yaw);
    commands.entity(entity).insert(Character);
    info!("placed player at ({:.2}, {:.2}, {:.2}) yaw {:.0} deg", feet.x, feet.y, feet.z, yaw.to_degrees());
    *ready_since = None;
}

// ---------------------------------------------------------------------------
// Flat test level
// ---------------------------------------------------------------------------

const GROUND_SIZE: f32 = 256.0;

/// Stair course along -X at z = COURSE_Z: stairs up, platform, ramp down.
const COURSE_Z: f32 = -30.0;
const STAIRS_X0: f32 = -10.0;
const STEP_RISE: f32 = 0.18;
const STEP_TREAD: f32 = 0.30;
const STEPS: usize = 12;
const PLATFORM_LEN: f32 = 4.0;
const RAMP_DEG: f32 = 25.0;

fn stairs_top() -> f32 {
    STEP_RISE * STEPS as f32
}
fn platform_x0() -> f32 {
    STAIRS_X0 - STEP_TREAD * STEPS as f32
}
fn ramp_x0() -> f32 {
    platform_x0() - PLATFORM_LEN
}
fn ramp_x1() -> f32 {
    ramp_x0() - stairs_top() / RAMP_DEG.to_radians().tan()
}

fn spawn_flat_level(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
) {
    // Ground: 1 m checker so motion reads in screenshots.
    let n = GROUND_SIZE as u32;
    let mut px = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let v = if (x + y) % 2 == 0 { 118 } else { 96 };
            let v = if x % 8 == 0 || y % 8 == 0 { v - 30 } else { v };
            px.extend_from_slice(&[v, v + 4, v, 255]);
        }
    }
    let mut img = Image::new(
        Extent3d {
            width: n,
            height: n,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        px,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::nearest();
    commands.spawn((
        Name::new("Ground"),
        Mesh3d(meshes.add(Plane3d::default().mesh().size(GROUND_SIZE, GROUND_SIZE))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color_texture: Some(images.add(img)),
            perceptual_roughness: 0.95,
            ..default()
        })),
        RigidBody::Static,
        Collider::half_space(Vec3::Y),
    ));

    let stone = materials.add(StandardMaterial {
        base_color: Color::srgb(0.62, 0.58, 0.52),
        perceptual_roughness: 0.9,
        ..default()
    });
    let accent = materials.add(StandardMaterial {
        base_color: Color::srgb(0.45, 0.52, 0.66),
        perceptual_roughness: 0.8,
        ..default()
    });
    let warn = materials.add(StandardMaterial {
        base_color: Color::srgb(0.72, 0.42, 0.32),
        perceptual_roughness: 0.8,
        ..default()
    });
    let mut block = |name: &str, size: Vec3, tf: Transform, mat: &Handle<StandardMaterial>| {
        commands.spawn((
            Name::new(name.to_owned()),
            Mesh3d(meshes.add(Cuboid::from_size(size))),
            MeshMaterial3d(mat.clone()),
            tf,
            RigidBody::Static,
            Collider::cuboid(size.x, size.y, size.z),
        ));
    };

    // The stair course (autotest path).
    let width = 3.0;
    for i in 0..STEPS {
        let h = STEP_RISE * (i + 1) as f32;
        let x = STAIRS_X0 - STEP_TREAD * (i as f32 + 0.5);
        let mat = if i % 2 == 0 { &stone } else { &accent };
        block(
            "Step",
            Vec3::new(STEP_TREAD, h, width),
            Transform::from_xyz(x, h * 0.5, COURSE_Z),
            mat,
        );
    }
    let top = stairs_top();
    block(
        "Platform",
        Vec3::new(PLATFORM_LEN, top, width),
        Transform::from_xyz(platform_x0() - PLATFORM_LEN * 0.5, top * 0.5, COURSE_Z),
        &stone,
    );
    ramp(&mut block, "Ramp25", ramp_x0(), ramp_x1(), top, width, COURSE_Z, &accent);

    // Free-play props near the spawn, off the autotest path.
    block("Box1", Vec3::splat(1.0), Transform::from_xyz(4.0, 0.5, -4.0), &accent);
    block("Box2", Vec3::new(2.0, 2.0, 2.0), Transform::from_xyz(6.0, 1.0, -8.0), &stone);
    block("Wall", Vec3::new(0.4, 3.0, 8.0), Transform::from_xyz(-3.5, 1.5, -8.0), &stone);
    block("Ledge 0.25", Vec3::new(2.0, 0.25, 2.0), Transform::from_xyz(4.0, 0.125, 3.0), &accent);
    block("Ledge 0.50", Vec3::new(2.0, 0.5, 2.0), Transform::from_xyz(7.0, 0.25, 3.0), &warn);
    ramp(&mut block, "Ramp35", 10.0, 10.0 + 2.0 / 35f32.to_radians().tan(), 2.0, 3.0, -4.0, &accent);
    ramp(&mut block, "Ramp55 (too steep)", 14.0, 14.0 + 2.5 / 55f32.to_radians().tan(), 2.5, 3.0, -4.0, &warn);
}

/// A slab ramp whose top surface runs from (x_top, top) down to (x_ground, 0) along X.
fn ramp(
    block: &mut impl FnMut(&str, Vec3, Transform, &Handle<StandardMaterial>),
    name: &str,
    x_top: f32,
    x_ground: f32,
    top: f32,
    width: f32,
    z: f32,
    mat: &Handle<StandardMaterial>,
) {
    let thick = 0.2;
    let run = x_top - x_ground;
    let len = (run * run + top * top).sqrt();
    // Local +X along the slope, rising toward x_top.
    let angle = f32::atan2(top, run);
    let rot = Quat::from_rotation_z(angle);
    let normal = rot * Vec3::Y;
    let mid = Vec3::new((x_top + x_ground) * 0.5, top * 0.5, z);
    block(
        name,
        Vec3::new(len, thick, width),
        Transform::from_translation(mid - normal * thick * 0.5).with_rotation(rot),
        mat,
    );
}

fn spawn_lights(mut commands: Commands, level: Option<Res<LevelToLoad>>) {
    if level.is_some() {
        return; // the level brings its own sun/sky
    }
    commands.spawn((
        DirectionalLight {
            illuminance: 10000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        CascadeShadowConfigBuilder {
            num_cascades: 3,
            minimum_distance: 0.1,
            maximum_distance: 80.0,
            first_cascade_far_bound: 8.0,
            ..default()
        }
        .build(),
        Transform::from_xyz(20.0, 40.0, 25.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

// ---------------------------------------------------------------------------
// HUD, logging, exit
// ---------------------------------------------------------------------------

/// The play HUD text (the launcher hides it under its menus).
#[derive(Component)]
pub(crate) struct Hud;

/// rc160: the developer readouts (this HUD's speed / feet / keys text, the net status line) are drawn only without
/// HL's HUD, or with `OPENHL_DEBUG_HUD=1`.
pub(crate) fn debug_hud() -> bool {
    !crate::hlui::enabled() || std::env::var("OPENHL_DEBUG_HUD").is_ok_and(|v| v == "1")
}

fn spawn_hud(mut commands: Commands) {
    commands.spawn((
        Hud,
        Text::new(""),
        TextFont {
            font_size: 15.0.into(),
            ..default()
        },
        Node {
            position_type: PositionType::Absolute,
            top: px(10),
            left: px(10),
            ..default()
        },
    ));
}

/// Run progress shared by the exit/screenshot logic.
#[derive(Resource, Default)]
struct Run {
    /// Time the character became ready (visual spawned and materials settled).
    ready_at: Option<f32>,
    next_log: f32,
    shots_pending: usize,
    shot_requested: bool,
    finished: bool,
}

/// The character counts as ready once its scene has spawned and material jobs
/// have settled (or after 60 s regardless), and never under the loading screen.
fn mark_ready(
    time: Res<Time>,
    mut run: ResMut<Run>,
    ready: Query<(), With<PlayerVisualReady>>,
    progress: Res<hlmaterial::Progress>,
    playable: Option<Res<crate::camera::Playable>>,
    mut first_check: Local<Option<f32>>,
) {
    if run.ready_at.is_some() || !crate::camera::Playable::now(playable) {
        return;
    }
    let now = time.elapsed_secs();
    // In the launcher this first runs on entering the game, long after the app started (the
    // menus): the 60 s cap is app time (unchanged, so the safety watchdog arms exactly as
    // before), but the warning only claims a wait that actually happened here (testqueue
    // frontend-2: "not ready after 60 s" right after a 13.7 s load).
    let first = *first_check.get_or_insert(now);
    let settled = !ready.is_empty() && progress.pending == 0 && now - progress.last_change > 0.5;
    if settled || now > 60.0 {
        if !settled && now - first > 60.0 {
            warn!("character not ready after 60 s; starting anyway");
        } else if !settled {
            info!(
                "character still settling at the start of play (visual {}, {} material job(s) pending); not waiting for it",
                if ready.is_empty() { "not spawned" } else { "spawned" },
                progress.pending
            );
        }
        info!("ready at t={now:.1}s");
        run.ready_at = Some(now);
        run.next_log = now;
        crate::safety::mark_ready();
    }
}

fn hud(
    player: Single<(&PlayerInput, &Locomotion, &Transform), With<LocalPlayer>>,
    mut text: Single<&mut Text, With<Hud>>,
    source: Res<InputSource>,
    test: Option<Res<Autotest>>,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
) {
    // Main-thread pass: the readout refreshes at 10 Hz (`OPENHL_UI_LAYOUT_GATE=0`: every frame);
    // a changed text re-measures and re-lays out the whole UI.
    if crate::hlui::layout_gate::enabled() {
        let now = time.elapsed_secs();
        if now < *next {
            return;
        }
        *next = now + 0.1;
    }
    // rc160 (first-play audit): with HL's HUD on, the readout drew under the school panel at top left, a first-time
    // player's first sight; HL's own HUD and the hints say how to move. `OPENHL_DEBUG_HUD=1` brings it back.
    if !debug_hud() {
        if !text.0.is_empty() {
            text.0.clear();
        }
        return;
    }
    let (input, loco, tf) = *player;
    let mode = if *source == InputSource::Scripted {
        test.map_or_else(|| "BOT (scripted input)".to_owned(), |t| format!("AUTOTEST {}", t.phase_name()))
    } else {
        "WASD move | mouse look (Esc frees, click takes it back) | wheel zoom | Shift sprint | Ctrl/Caps walk | Space jump".to_owned()
    };
    let s = format!(
        "{}  {:.2} m/s  {}  vy {:+.2}\nfeet ({:.2}, {:.2}, {:.2})  facing {:.0} deg\n{mode}",
        camera::gait_name(input, loco.ground_speed),
        loco.ground_speed,
        if loco.grounded { "grounded" } else { "airborne" },
        loco.vertical_speed,
        tf.translation.x,
        tf.translation.y - FLOAT_HEIGHT,
        tf.translation.z,
        loco.facing_yaw.to_degrees(),
    );
    if text.0 != s {
        text.0 = s;
    }
}

/// Position/speed/grounded every 0.5 s after the character is ready, with the animation
/// machine's state (`anim=Fall` while `grounded=0` on a standing body was the owner's "frozen
/// character", 2026-10-12; `*` = the machine is overriding a stale airborne flag,
/// `anim::runtime::Support`).
fn log_state(
    time: Res<Time>,
    mut run: ResMut<Run>,
    player: Single<(&Position, &Locomotion, &PlayerInput), With<LocalPlayer>>,
    test: Option<Res<Autotest>>,
    lib: Option<Res<crate::anim::AnimLibrary>>,
    rigs: Query<(Entity, &crate::anim::AnimSm, Option<&ChildOf>)>,
    visuals: Query<(), With<PlayerVisual>>,
) {
    let Some(ready) = run.ready_at else { return };
    let now = time.elapsed_secs();
    if now < run.next_log {
        return;
    }
    run.next_log += 0.5;
    let (pos, loco, input) = *player;
    // The machine sits on the visual (`--mesh` glb) or on the avatar rig under it.
    let anim = rigs
        .iter()
        .find(|(e, _, parent)| visuals.contains(*e) || parent.is_some_and(|p| visuals.contains(p.parent())))
        .map_or(String::new(), |(_, sm, _)| {
            let name = lib.as_deref().map_or("?", |l| l.state_name(sm));
            format!(" anim={name}{}", if sm.supported() { "*" } else { "" })
        });
    info!(
        "t={:6.2} feet=({:7.2},{:6.2},{:7.2}) speed={:5.2} vy={:+5.2} grounded={} facing={:4.0} gait={}{anim}{}",
        now - ready,
        pos.x,
        pos.y - FLOAT_HEIGHT,
        pos.z,
        loco.ground_speed,
        loco.vertical_speed,
        loco.grounded as u8,
        loco.facing_yaw.to_degrees(),
        camera::gait_name(input, loco.ground_speed),
        test.map_or(String::new(), |t| format!(" phase={}", t.phase_name())),
    );
}

/// Starts a screenshot, counted in `Run::shots_pending` until saved.
fn screenshot(commands: &mut Commands, run: &mut Run, path: PathBuf) {
    run.shots_pending += 1;
    crate::shot::request(commands, path, |w| w.resource_mut::<Run>().shots_pending -= 1);
}

/// `<dir>/<stem>_<suffix>.<ext>`
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let stem = path.file_stem().map_or_else(|| "shot".into(), |s| s.to_string_lossy().into_owned());
    let ext = path.extension().map_or_else(|| "png".into(), |s| s.to_string_lossy().into_owned());
    path.with_file_name(format!("{stem}_{suffix}.{ext}"))
}

/// M3 bot `shot <name>` steps â†’ `<stem>_<name>.png` (with `--screenshot`).
fn take_bot_shots(
    mut commands: Commands,
    mut run: ResMut<Run>,
    args: Res<PlayArgs>,
    mut shots: ResMut<crate::net::bot::PendingShots>,
    cams: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    visuals: Query<(&GlobalTransform, &crate::net::creatures::CreatureVisual)>,
    creatures: Query<&shared::enemy::Creature>,
    // Combat feel (combat-4): duel shots assert both duelists are in frame too.
    avatars: Query<(&GlobalTransform, &crate::net::avatar::RemoteAvatar)>,
    names: Query<&shared::net::PlayerName>,
) {
    // RC61 follow-ups: the bot's `shot` step waits for these to be saved (`PendingShots::in_flight`).
    shots.taken = true;
    for name in std::mem::take(&mut shots.names) {
        // Where every creature is on screen at this moment, so a test can assert the subject is
        // in frame (docs/design/enemies.md §12.2): `framing <shot>: <kind> screen (x, y) of WxH, N m, in frame|OUT`.
        if let Some((camera, cam_t)) = cams.iter().find(|(c, _)| c.is_active) {
            let size = camera.logical_viewport_size().unwrap_or(Vec2::ONE);
            let mut any = false;
            for (gt, cv) in &visuals {
                let Ok(c) = creatures.get(cv.data) else { continue };
                if !c.hostile {
                    continue;
                }
                any = true;
                let chest = gt.translation() + Vec3::Y * 1.0;
                let dist = chest.distance(cam_t.translation());
                match camera.world_to_viewport(cam_t, chest) {
                    Ok(p) => {
                        let inside = p.x >= 0.0 && p.y >= 0.0 && p.x <= size.x && p.y <= size.y;
                        info!("framing {name}: {} screen ({:.0}, {:.0}) of {:.0}x{:.0}, {dist:.1} m, {}", c.kind, p.x, p.y, size.x, size.y, if inside { "in frame" } else { "OUT" });
                    }
                    Err(_) => info!("framing {name}: {} behind the camera, {dist:.1} m, OUT", c.kind),
                }
            }
            // Other players (`player <name>`), same format (combat-feel duel shots).
            for (gt, av) in &avatars {
                let who = names.get(av.data).map_or("?".to_owned(), |n| n.0.clone());
                let chest = gt.translation() + Vec3::Y * 1.0;
                let dist = chest.distance(cam_t.translation());
                match camera.world_to_viewport(cam_t, chest) {
                    Ok(p) => {
                        let inside = p.x >= 0.0 && p.y >= 0.0 && p.x <= size.x && p.y <= size.y;
                        info!("framing {name}: player {who} screen ({:.0}, {:.0}) of {:.0}x{:.0}, {dist:.1} m, {}", p.x, p.y, size.x, size.y, if inside { "in frame" } else { "OUT" });
                    }
                    Err(_) => info!("framing {name}: player {who} behind the camera, {dist:.1} m, OUT"),
                }
            }
            if !any {
                info!("framing {name}: no enemy exists");
            }
        }
        if let Some(path) = &args.screenshot {
            run.shots_pending += 1;
            shots.in_flight += 1;
            crate::shot::request(&mut commands, suffixed(path, &name), |w| {
                w.resource_mut::<Run>().shots_pending -= 1;
                let mut s = w.resource_mut::<crate::net::bot::PendingShots>();
                s.in_flight = s.in_flight.saturating_sub(1);
            });
        }
    }
}

/// `--exit-after`: seconds of loading allowed on top before the run gives up (the main loop's own
/// check); [`hard_exit_watch`] ends the process 10 min later still if the main loop is blocked.
const LOAD_GRACE_S: f32 = 600.0;

/// `--exit-after` is a promise to whoever started the run: a thread ends the process if the main
/// loop hasn't (blocked for good, or never got ready) by `exit_after + LOAD_GRACE_S + 600 s`.
pub fn hard_exit_watch(exit_after: Option<f32>) {
    let Some(after) = exit_after else { return };
    let limit = std::time::Duration::from_secs_f32(after + LOAD_GRACE_S + 600.0);
    let _ = std::thread::Builder::new().name("exit-after-watch".into()).spawn(move || {
        std::thread::sleep(limit);
        eprintln!("--exit-after: still running {:.0} s after start (main loop blocked?); ending the process", limit.as_secs_f32());
        std::process::exit(3);
    });
}

fn auto_exit(
    mut commands: Commands,
    time: Res<Time>,
    mut run: ResMut<Run>,
    args: Res<PlayArgs>,
    mut exit: MessageWriter<AppExit>,
) {
    let now = time.elapsed_secs();
    // `--exit-after` must always end the run (testqueue worldfeat-2: a client still in its initial
    // world load 6 min later never exited): the session's loading gets `LOAD_GRACE_S` on top.
    if run.ready_at.is_none()
        && let Some(after) = args.exit_after
        && now > after + LOAD_GRACE_S
    {
        error!("--exit-after: the character was never ready after {now:.0} s of loading; exiting");
        exit.write(AppExit::error());
        return;
    }
    let Some(ready) = run.ready_at else { return };
    // The autotest always ends by itself; 180 s is a safety cap.
    let cap_secs = args.exit_after.or(args.autotest.then_some(180.0));
    let cap = cap_secs.is_some_and(|s| now - ready >= s);
    if !(run.finished || cap) {
        return;
    }
    if args.autotest && !run.finished {
        error!("autotest did not finish within {cap_secs:?} s");
        exit.write(AppExit::error());
        return;
    }
    match &args.screenshot {
        Some(path) if !run.shot_requested => {
            run.shot_requested = true;
            screenshot(&mut commands, &mut run, path.clone());
        }
        Some(_) if run.shots_pending > 0 => {
            if now - ready > args.exit_after.unwrap_or(0.0) + 200.0 {
                error!("screenshot never arrived");
                exit.write(AppExit::error());
            }
        }
        _ => {
            exit.write(AppExit::Success);
        }
    }
}

// ---------------------------------------------------------------------------
// Autotest
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// Hold still for `secs`.
    Idle { secs: f32 },
    /// Straight ahead at `yaw_deg` for `secs`.
    Run { gait: Gait, yaw_deg: f32, secs: f32 },
    /// Jog while the yaw sweeps linearly between two angles.
    Turn { from_deg: f32, to_deg: f32, secs: f32 },
    /// Hold jump (standing) for `secs`, then idle `land` seconds.
    Jump { hold: f32, land: f32 },
    /// Jog toward (x, z) until within 0.4 m (8 s timeout).
    Goto { x: f32, z: f32, gait: Gait },
    /// Stand still with the camera at `yaw_deg` for `secs`.
    Look { yaw_deg: f32, secs: f32 },
    Shot(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gait {
    Walk,
    Jog,
    Sprint,
}

impl Gait {
    fn speed(self) -> f32 {
        match self {
            Gait::Walk => WALK_SPEED,
            Gait::Jog => JOG_SPEED,
            Gait::Sprint => SPRINT_SPEED,
        }
    }
}

fn script() -> Vec<(&'static str, Step)> {
    let z = COURSE_Z;
    vec![
        ("settle", Step::Idle { secs: 1.0 }),
        ("walk", Step::Run { gait: Gait::Walk, yaw_deg: 0.0, secs: 2.0 }),
        ("jog", Step::Run { gait: Gait::Jog, yaw_deg: 0.0, secs: 2.0 }),
        ("sprint", Step::Run { gait: Gait::Sprint, yaw_deg: 0.0, secs: 1.5 }),
        ("sprint", Step::Shot("sprint")),
        ("sprint", Step::Run { gait: Gait::Sprint, yaw_deg: 0.0, secs: 0.5 }),
        ("turn", Step::Turn { from_deg: 0.0, to_deg: 90.0, secs: 1.5 }),
        ("stop", Step::Idle { secs: 1.0 }),
        ("jump", Step::Jump { hold: 0.33, land: 0.0 }),
        ("jump", Step::Shot("jump")),
        ("jump", Step::Jump { hold: 0.2, land: 1.2 }),
        ("to-stairs", Step::Goto { x: STAIRS_X0 + 2.0, z, gait: Gait::Jog }),
        ("stairs-up", Step::Goto { x: STAIRS_X0 - 1.8, z, gait: Gait::Jog }),
        ("stairs-up", Step::Shot("stairs")),
        ("stairs-up", Step::Goto { x: platform_x0() - PLATFORM_LEN * 0.5, z, gait: Gait::Jog }),
        ("ramp-down", Step::Goto { x: ramp_x1() - 3.0, z, gait: Gait::Jog }),
        ("ramp-up", Step::Goto { x: platform_x0() - PLATFORM_LEN * 0.5, z, gait: Gait::Jog }),
        ("stairs-down", Step::Goto { x: STAIRS_X0 + 3.0, z, gait: Gait::Walk }),
        // Back to the wall near the spawn (face at x = -3.3), then look so the
        // camera would sit inside it: the spring arm must pull in.
        ("to-wall", Step::Goto { x: -1.5, z: -14.0, gait: Gait::Jog }),
        ("to-wall", Step::Goto { x: -2.85, z: -8.0, gait: Gait::Walk }),
        ("wall", Step::Look { yaw_deg: -90.0, secs: 0.6 }),
        ("wall", Step::Shot("wall")),
        ("wall", Step::Look { yaw_deg: -90.0, secs: 0.2 }),
        ("wall-clear", Step::Look { yaw_deg: 90.0, secs: 1.5 }),
        ("end", Step::Idle { secs: 0.5 }),
    ]
}

/// Scripted input state and measurements.
#[derive(Resource)]
struct Autotest {
    steps: Vec<(&'static str, Step)>,
    index: usize,
    /// Time the current step began (None until the character is ready).
    step_start: Option<f32>,
    /// Smoothed camera/input yaw.
    yaw: f32,
    /// Speed samples of the last 0.5 s of each Run step: (phase, mean, want).
    speeds: Vec<(&'static str, f32, f32)>,
    samples: Vec<f32>,
    jump_base: f32,
    jump_apex: f32,
    stairs_max: f32,
    platform_reached: bool,
    grounded_frames: u32,
    frames_on_course: u32,
    /// Camera arm length with the camera turned into the wall / turned away.
    wall_arm: f32,
    clear_arm: f32,
}

impl Default for Autotest {
    fn default() -> Self {
        Self {
            steps: script(),
            index: 0,
            step_start: None,
            yaw: 0.0,
            speeds: vec![],
            samples: vec![],
            jump_base: f32::NAN,
            jump_apex: f32::MIN,
            stairs_max: f32::MIN,
            platform_reached: false,
            grounded_frames: 0,
            frames_on_course: 0,
            wall_arm: f32::MAX,
            clear_arm: 0.0,
        }
    }
}

impl Autotest {
    fn phase_name(&self) -> &'static str {
        self.steps.get(self.index).map_or("done", |s| s.0)
    }
}

fn drive_autotest(
    mut commands: Commands,
    time: Res<Time>,
    mut test: ResMut<Autotest>,
    mut run: ResMut<Run>,
    args: Res<PlayArgs>,
    player: Single<(&mut PlayerInput, &Position, &Locomotion), With<LocalPlayer>>,
    cam: Single<&camera::OrbitCam>,
) {
    let (mut input, pos, loco) = player.into_inner();
    let Some(_) = run.ready_at else { return };
    if run.finished {
        return;
    }
    let now = time.elapsed_secs();
    let t = &mut *test;
    let Some(&(phase, step)) = t.steps.get(t.index) else {
        *input = PlayerInput { seq: input.seq + 1, yaw: t.yaw, ..default() };
        report(t);
        run.finished = true;
        return;
    };
    let start = *t.step_start.get_or_insert(now);
    let el = now - start;
    let feet = pos.y - FLOAT_HEIGHT;

    // Course measurements.
    if phase.starts_with("stairs") || phase.starts_with("ramp") {
        t.stairs_max = t.stairs_max.max(feet);
        t.frames_on_course += 1;
        t.grounded_frames += loco.grounded as u32;
        if feet > stairs_top() - 0.1 && pos.x < platform_x0() {
            t.platform_reached = true;
        }
    }

    match phase {
        "wall" if el > 0.3 => t.wall_arm = t.wall_arm.min(cam.arm),
        "wall-clear" => t.clear_arm = cam.arm,
        _ => {}
    }

    // Screenshot steps keep the previous input so held buttons aren't released for a frame.
    let mut next = if matches!(step, Step::Shot(_)) {
        input.clone()
    } else {
        PlayerInput { yaw: t.yaw, seq: input.seq, ..default() }
    };
    let done = match step {
        Step::Idle { secs } => el >= secs,
        Step::Run { gait, yaw_deg, secs } => {
            t.yaw = yaw_deg.to_radians();
            next.yaw = t.yaw;
            next.move_dir = Vec2::Y;
            next.walk = gait == Gait::Walk;
            next.sprint = gait == Gait::Sprint;
            if el >= secs - 0.5 {
                t.samples.push(loco.ground_speed);
            }
            let done = el >= secs;
            let next_same = matches!(t.steps.get(t.index + 1), Some((p, _)) if *p == phase);
            if done && !next_same {
                let mean = t.samples.iter().sum::<f32>() / t.samples.len().max(1) as f32;
                t.speeds.push((phase, mean, gait.speed()));
                t.samples.clear();
            }
            done
        }
        Step::Turn { from_deg, to_deg, secs } => {
            let k = (el / secs).clamp(0.0, 1.0);
            t.yaw = (from_deg + (to_deg - from_deg) * k).to_radians();
            next.yaw = t.yaw;
            next.move_dir = Vec2::Y;
            el >= secs
        }
        Step::Jump { hold, land } => {
            if t.jump_base.is_nan() {
                t.jump_base = feet;
            }
            t.jump_apex = t.jump_apex.max(feet);
            next.jump = el < hold;
            el >= hold + land
        }
        Step::Goto { x, z, gait } => {
            let d = Vec2::new(x - pos.x, z - pos.z);
            if d.length() < 0.4 {
                true
            } else if el > 8.0 {
                warn!("autotest: goto ({x}, {z}) timed out at ({:.2}, {:.2})", pos.x, pos.z);
                true
            } else {
                // Turn the camera toward the target at <= 4 rad/s, move straight ahead.
                let want = f32::atan2(-d.x, -d.y);
                let diff = (want - t.yaw + PI).rem_euclid(std::f32::consts::TAU) - PI;
                t.yaw += diff.clamp(-4.0 * time.delta_secs(), 4.0 * time.delta_secs());
                next.yaw = t.yaw;
                next.move_dir = Vec2::Y;
                next.walk = gait == Gait::Walk;
                next.sprint = gait == Gait::Sprint;
                false
            }
        }
        Step::Look { yaw_deg, secs } => {
            t.yaw = yaw_deg.to_radians();
            next.yaw = t.yaw;
            el >= secs
        }
        Step::Shot(name) => {
            if let Some(path) = &args.screenshot {
                screenshot(&mut commands, &mut run, suffixed(path, name));
            }
            true
        }
    };
    if *input != next {
        next.seq = input.seq.wrapping_add(1);
        *input = next;
    }
    if done {
        t.index += 1;
        t.step_start = Some(now);
    }
}

fn report(t: &Autotest) {
    info!("AUTOTEST SUMMARY");
    for (phase, mean, want) in &t.speeds {
        info!(
            "  {phase:<7} mean speed (last 0.5 s) {mean:.3} m/s, target {want:.2} ({:+.1}%)",
            (mean / want - 1.0) * 100.0
        );
    }
    info!("  jump apex {:.3} m above take-off (target 1.0-1.2)", t.jump_apex - t.jump_base);
    info!(
        "  stair course: max feet height {:.3} m (stairs top {:.2}), platform reached: {}, grounded {:.0}% of course frames",
        t.stairs_max,
        stairs_top(),
        t.platform_reached,
        100.0 * t.grounded_frames as f32 / t.frames_on_course.max(1) as f32
    );
    info!(
        "  camera arm: {:.2} m facing into the wall, {:.2} m after turning away",
        t.wall_arm, t.clear_arm
    );
}
