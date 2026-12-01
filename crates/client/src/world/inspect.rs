//! `openhl level <dir-or-key> ...` Ã¢â‚¬â€ level inspector: free-fly camera, collider
//! debug, load/frame stats, scripted screenshots.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::path::PathBuf;

use anyhow::{Context, bail};
use avian3d::prelude::*;
use bevy::{
    asset::AssetMetaCheck,
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    prelude::*,
    window::{CursorGrabMode, CursorOptions, PresentMode, PrimaryWindow},
};

use super::{LevelPhase, LevelState, LoadLevel};
use crate::hlmaterial;

const USAGE: &str = "usage: openhl level <level dir | level key> [--fly] [--show-colliders] [--screenshot <out.png>] \
[--exit-after <secs>] [--at x,y,z] [--look x,y,z] [--yaws a,b,..] [--novsync] [--max-texture <px>] [--quality low|medium|high|ultra]
       openhl level --world [--world-dir <dir>] [--at x,y,z] [--autopath \"x,y,z;x,y,z;..\" [--path-speed m/s] [--shot-every s]
                    [--screenshot <base.png>]] [--stream-radius m] [--collider-radius m] [--no-overlay] ...
  <level key>       e.g. courtyard = %LOCALAPPDATA%\\OpenHL\\cache\\<build>\\levels\\courtyard
  --world           stream the converted world (%LOCALAPPDATA%\\OpenHL\\cache\\<build>\\world, or --world-dir);
                    falls back to the level (default courtyard) when no world.json exists. F5 = streaming overlay
  --autopath        (world) fly the camera along the points once loaded, screenshot every --shot-every s to
                    <base>_NN_tXXX.png, log tier switches / spawn times / frame times, then exit
  --stream-radius   (world) replace every region's stream_radius_m; --collider-radius: collider range (150)
  --texture-budget  (world) safety valve: full-res texture MiB the detail tiers may reference, nearest first
                    (default 40960, 0 = unlimited; env OPENHL_TEXTURE_BUDGET_MIB for play). VRAM is bounded by
                    the texture streaming pool instead
  --texture-pool    texture streaming pool in MiB (default 3000; env OPENHL_TEXTURE_POOL_MIB, also for play;
                    OPENHL_TEXSTREAM=0 loads full mip chains, OPENHL_TEXTURE_MIP_BIAS shifts wanted mips)
  --fly             mouse-look without holding RMB (cursor grabbed; Esc releases)
  --show-colliders  start with collider debug drawing on (F3 toggles)
  --screenshot      save a screenshot once loaded (+ --exit-after secs, default 2) and exit
  --yaws            with --screenshot: one shot per yaw (degrees, Bevy: 0 = -Z, 90 = -X), saved as <out>_yaw<deg>.png
  --views           with --screenshot: \"name=x,y,z>lx,ly,lz;...\" camera views shot in turn (each waits for
                    streaming/textures to settle + exposure to adapt), saved as <out>_<name>.png; HUD hidden
  --at / --look     camera position / look-at point (default: player_start at eye height)
  --novsync         uncapped frame rate (honest frame times)
  --max-texture     level texture size cap in pixels per side (default: full size for KTX2 caches,
                    1024 for legacy PNG caches; 0 = no cap for either)
  --quality         render preset (default high; env OPENHL_QUALITY)
  --music           play HL's music around the camera (M5b); the `openhl play` music flags also work here,
                    e.g. --music-activity flying for an autopath flight
keys: WASD move, Q/E down/up, Shift fast, RMB-drag look, wheel speed, F3 colliders, F4 print stats,
      F6 quality, F7 auto/fixed exposure, F8 tonemapper";

#[derive(Resource, Clone, Debug)]
struct Args {
    dir: PathBuf,
    fly: bool,
    show_colliders: bool,
    screenshot: Option<PathBuf>,
    exit_after: Option<f32>,
    at: Option<Vec3>,
    look: Option<Vec3>,
    yaws: Vec<f32>,
    novsync: bool,
    max_texture: Option<u32>,
    quality: Option<crate::render::Quality>,
    /// `dir` is a world (world.json) rather than a level.
    world: bool,
    autopath: Option<Vec<Vec3>>,
    path_speed: f32,
    shot_every: Option<f32>,
    stream_radius: Option<f32>,
    collider_radius: Option<f32>,
    overlay: bool,
    /// MiB (0 = unlimited).
    texture_budget: Option<f32>,
    /// Texture streaming pool, MiB.
    texture_pool: Option<f32>,
    /// M5b music (`--music` and the play music flags); off by default here.
    music: Option<crate::audio::MusicSettings>,
    /// `--views`: named camera views shot one after another in one run.
    views: Vec<View>,
    /// `--pick "x,y;x,y"`: viewport fractions (0..1, top-left origin) probed at every shot: every
    /// drawn mesh whose bounds the pixel's ray crosses is logged (`pick:` lines), nearest first,
    /// with its entity / ancestor names and material (render lead v9: the forest's black slivers).
    pick: Vec<Vec2>,
}

/// One `--views` entry: `name=x,y,z>lx,ly,lz`.
#[derive(Clone, Debug)]
struct View {
    name: String,
    at: Vec3,
    look: Vec3,
}

/// `name=x,y,z>lx,ly,lz;name2=...`
fn parse_views(s: &str) -> anyhow::Result<Vec<View>> {
    s.split(';')
        .filter(|v| !v.trim().is_empty())
        .map(|v| {
            let (name, rest) = v.split_once('=').with_context(|| format!("view `{v}`: expected name=x,y,z>lx,ly,lz"))?;
            let (at, look) = rest.split_once('>').with_context(|| format!("view `{v}`: expected name=x,y,z>lx,ly,lz"))?;
            Ok(View { name: name.trim().to_owned(), at: vec3(at)?, look: vec3(look)? })
        })
        .collect()
}

fn vec3(s: &str) -> anyhow::Result<Vec3> {
    let v: Vec<f32> = s.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().context("expected x,y,z")?;
    if v.len() != 3 {
        bail!("expected x,y,z, got {s}");
    }
    Ok(Vec3::new(v[0], v[1], v[2]))
}

/// A level key (`courtyard`) Ã¢â€ â€™ `<cache>\levels\courtyard`; a path is used as is.
pub(crate) fn resolve(arg: &str) -> anyhow::Result<PathBuf> {
    let p = PathBuf::from(arg);
    if p.join("level.json").is_file() {
        return Ok(p);
    }
    if p.is_file() && p.file_name().is_some_and(|n| n == "level.json") {
        return Ok(p.parent().map(PathBuf::from).unwrap_or_default());
    }
    if arg.contains(['\\', '/']) {
        bail!("no level.json in {}", p.display());
    }
    let install = hlassets::locate::find_install().context("finding the game install (for the cache build id)")?;
    let d = hlassets::locate::cache_dir(&install.build_id)?.join("levels").join(arg);
    if !d.join("level.json").is_file() {
        bail!("level `{arg}` is not converted yet (no {})", d.join("level.json").display());
    }
    Ok(d)
}

fn parse(mut it: impl Iterator<Item = String>) -> anyhow::Result<Args> {
    let mut dir = None;
    let mut a = Args {
        dir: PathBuf::new(),
        fly: false,
        show_colliders: false,
        screenshot: None,
        exit_after: None,
        at: None,
        look: None,
        yaws: vec![],
        novsync: false,
        max_texture: None,
        quality: None,
        world: false,
        autopath: None,
        path_speed: 8.0,
        shot_every: None,
        stream_radius: None,
        collider_radius: None,
        overlay: true,
        texture_budget: None,
        texture_pool: None,
        music: None,
        views: vec![],
        pick: vec![],
    };
    let mut world_dir: Option<PathBuf> = None;
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--world" => a.world = true,
            "--world-dir" => {
                a.world = true;
                world_dir = Some(val("--world-dir")?.into());
            }
            "--autopath" => a.autopath = Some(super::stream::AutoPath::parse_points(&val("--autopath")?)?),
            "--path-speed" => a.path_speed = val("--path-speed")?.parse().context("--path-speed")?,
            "--shot-every" => a.shot_every = Some(val("--shot-every")?.parse().context("--shot-every")?),
            "--stream-radius" => a.stream_radius = Some(val("--stream-radius")?.parse().context("--stream-radius")?),
            "--collider-radius" => a.collider_radius = Some(val("--collider-radius")?.parse().context("--collider-radius")?),
            "--no-overlay" => a.overlay = false,
            "--texture-budget" => a.texture_budget = Some(val("--texture-budget")?.parse().context("--texture-budget")?),
            "--texture-pool" => a.texture_pool = Some(val("--texture-pool")?.parse().context("--texture-pool")?),
            "--fly" => a.fly = true,
            "--show-colliders" => a.show_colliders = true,
            "--novsync" => a.novsync = true,
            "--max-texture" => a.max_texture = Some(val("--max-texture")?.parse().context("--max-texture")?),
            "--quality" => {
                let v = val("--quality")?;
                a.quality = Some(crate::render::Quality::parse(&v).with_context(|| format!("unknown --quality {v}"))?)
            }
            "--screenshot" => a.screenshot = Some(val("--screenshot")?.into()),
            "--exit-after" => a.exit_after = Some(val("--exit-after")?.parse().context("--exit-after")?),
            "--at" => a.at = Some(vec3(&val("--at")?)?),
            "--look" => a.look = Some(vec3(&val("--look")?)?),
            "--yaws" => {
                a.yaws = val("--yaws")?.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().context("--yaws")?
            }
            "--views" => a.views = parse_views(&val("--views")?)?,
            "--pick" => {
                a.pick = val("--pick")?
                    .split(';')
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| {
                        let (x, y) = p.split_once(',').context("--pick: x,y;x,y")?;
                        Ok(Vec2::new(x.trim().parse()?, y.trim().parse()?))
                    })
                    .collect::<anyhow::Result<_>>()?
            }
            "-h" | "--help" => { println!("{USAGE}"); std::process::exit(0) }
            "--music" => a.music = Some(a.music.take().unwrap_or_default()),
            s if s.starts_with("--") => {
                // The play music flags (--music-activity flying, --time-of-day night, ...) imply --music.
                let mut enabled = true;
                let mut m = a.music.take().unwrap_or_default();
                if !m.parse_flag(s, &mut enabled, || it.next().with_context(|| format!("{s} needs a value")))? {
                    bail!("unknown option {s}\n{USAGE}");
                }
                a.music = enabled.then_some(m);
            }
            s if dir.is_none() => dir = Some(s.to_owned()),
            s => bail!("unexpected argument {s}\n{USAGE}"),
        }
    }
    if a.world {
        match super::stream::resolve_world(world_dir.as_deref())? {
            Some(w) => a.dir = w,
            None => {
                let fallback = dir.clone().unwrap_or_else(|| "courtyard".into());
                eprintln!("level: no world.json found; falling back to level {fallback}");
                a.world = false;
                dir = Some(fallback);
            }
        }
    }
    if !a.world {
        a.dir = std::path::absolute(resolve(&dir.with_context(|| USAGE.to_string())?)?)?;
    }
    if a.autopath.is_some() && !a.world {
        bail!("--autopath needs --world");
    }
    if !a.views.is_empty() {
        if a.screenshot.is_none() {
            bail!("--views needs --screenshot <base.png>");
        }
        if a.autopath.is_some() {
            bail!("--views and --autopath are exclusive");
        }
        a.at = a.at.or(Some(a.views[0].at));
        a.look = a.look.or(Some(a.views[0].look));
    }
    if a.screenshot.is_some() && a.exit_after.is_none() && a.autopath.is_none() {
        a.exit_after = Some(2.0);
    }
    Ok(a)
}

/// Entry point for `openhl level ...`.
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let args = parse(args)?;
    let mut app = App::new();
    let parent = if args.world { args.dir.clone() } else { args.dir.parent().map(PathBuf::from).unwrap_or_else(|| args.dir.clone()) };
    let world = super::register_sources(&mut app, &[parent]);
    let materials = hlmaterial::register_sources(&mut app, &[]);
    app.add_plugins(
        DefaultPlugins
            .set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() })
            .set(crate::render::render_plugin())
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: format!("OpenHL level - {}", args.dir.display()),
                    resolution: (1280u32, 720u32).into(),
                    present_mode: if args.novsync { PresentMode::AutoNoVsync } else { PresentMode::AutoVsync },
                    ..default()
                }),
                ..default()
            }),
    )
    .add_plugins(materials)
    .add_plugins(crate::render::RenderQualityPlugin(crate::render::RenderSettings::from_env().with_quality(args.quality)))
    // Hardware scaling (docs/design/hardware-scaling.md): the tier's knobs + governor, as in play.
    .add_plugins(crate::hw::HardwareScalingPlugin)
    .add_plugins((PhysicsPlugins::default(), PhysicsDebugPlugin))
    .add_plugins((world, crate::terrain::TerrainPlugin, crate::water::WaterPlugin, crate::objects::ObjectsPlugin, crate::daynight::DayNightPlugin, crate::decals::DecalsPlugin))
    // The overcast sun / sky light (play gets it with the WeatherPlugin): `level --world` shots
    // under `OPENHL_OVERCAST` match play's lighting. With `OPENHL_WEATHER` set, the whole
    // WeatherPlugin (cloud presets, weather fog, surface fog, rain), as play; `OPENHL_LEVEL_WEATHER=0`
    // keeps the bare lighting plugin.
    .add_plugins(level_weather_plugin)
    .insert_resource(ClearColor(Color::srgb(0.55, 0.68, 0.85)))
    .insert_resource(super::WorldSettings {
        // None = default caps, Some(0) = none, Some(n) = n (see WorldSettings).
        max_texture: args.max_texture.or(super::WorldSettings::default().max_texture),
    })
    .insert_resource(super::stream::StreamSettings {
        radius_override: args.stream_radius,
        collider_radius_m: args.collider_radius.unwrap_or(super::stream::StreamSettings::default().collider_radius_m),
        overlay: args.overlay,
        texture_budget_mib: match args.texture_budget {
            Some(b) if b <= 0.0 => None,
            Some(b) => Some(b),
            None => super::stream::StreamSettings::default().texture_budget_mib,
        },
        ..default()
    })
    .insert_resource(super::stream::StreamFocus { initial: args.at, ..default() });
    if let Some(p) = args.texture_pool.filter(|p| *p > 0.0) {
        app.insert_resource(crate::texstream::TexStreamSettings { pool_mib: p, ..default() });
    }
    if let Some(mut music) = args.music.clone() {
        if !args.world {
            music.level_key = args.dir.file_name().map(|n| n.to_string_lossy().into_owned());
        }
        app.add_plugins(crate::audio::MusicPlugin(music));
    }
    if let Some(points) = &args.autopath {
        super::stream::add_autopath(
            &mut app,
            super::stream::AutoPath {
                points: points.clone(),
                speed: args.path_speed,
                shot_every: args.shot_every,
                shots: args.screenshot.clone(),
                look: args.look,
                // OPENHL_AUTOPATH_LINGER: seconds to hover at the end (default 4).
                linger: std::env::var("OPENHL_AUTOPATH_LINGER").ok().and_then(|v| v.parse().ok()).unwrap_or(4.0),
            },
        );
    }
    // Dev (`OPENHL_LEVEL_SPELLVFX=1`): HL's Niagara runtime in the inspector too (only the online
    // client adds it otherwise), so level-placed VFX (`levelfx`) and ambient effects play here.
    if args.world && std::env::var("OPENHL_LEVEL_SPELLVFX").is_ok_and(|v| v == "1") {
        // `spellvfx::lifetime::stage_runs` posts stage stops (the sfx plugin registers it online).
        app.add_message::<crate::sfx::SfxEvent>().add_message::<crate::sfx::SfxStop>().add_plugins(crate::spellvfx::SpellVfxPlugin);
        // rc93: the ambient effects and placed fires load with it (online, `worldfx` registers them).
        let _ = crate::spellvfx::EXTRA_SYSTEMS.set(|_| crate::objects::ambient_fx::AMBIENT_SYSTEMS.iter().copied().chain(crate::objects::ambient_fx::fire_systems()).map(|(_, p)| p.to_owned()).collect());
    }
    app.add_plugins(crate::shot::ShotPlugin);
    if let Some(after) = args.exit_after {
        // Independent of the main loop: 300 s level wait + per-view dwell/capture caps + exit-after.
        let views = args.views.len().max(args.yaws.len()).max(1) as f32;
        crate::shot::hard_cap(300.0 + after + views * 200.0 + 60.0, 4);
    }
    app.insert_resource(args)
    .init_resource::<Run>()
    .add_systems(Startup, setup)
    .add_systems(Update, (place_camera, fly_camera, keys, frame_stats, probe_ground, script, pick_probe).chain());
    match app.run() {
        AppExit::Success => Ok(()),
        AppExit::Error(code) => bail!("level inspector exited with error code {code}"),
    }
}

#[derive(Component)]
struct Fly {
    yaw: f32,
    pitch: f32,
    speed: f32,
}

#[derive(Component)]
struct Hud;

#[derive(Resource, Default)]
struct Run {
    placed: bool,
    /// `Time::elapsed_secs` when the level + textures settled.
    settled_at: Option<f32>,
    frames: Vec<f32>,
    shot: usize,
    shot_frames: u32,
    shot_pending: bool,
    shots_done: usize,
    start_pos: Vec3,
    start_yaw: f32,
    start_pitch: f32,
    /// `--views`: when the current view was entered.
    view_started: Option<f32>,
    /// RC60: since when no render pipeline has been waiting (Bevy's queue + the warm-up backlog).
    pipelines_quiet_since: Option<f32>,
}

/// RC60 (rc60-protocol / single-pass-checklist `## RC60`): `--views` / `--yaws` shots also wait for
/// the render pipelines (Bevy's waiting count + the warm-up backlog) to be quiet. On a cold driver
/// cache the warmup2 manifest's replayed keys hold the 2-compile cap for minutes, the camera's own
/// pipelines queue behind them and the view draws nothing: RC59's pure-black Hogsmeade shots at High.
/// The game's loading screen already waits for both (pipelines + drawn gates). `OPENHL_LEVEL_WAIT_PIPELINES=0`
/// = textures-only readiness (RC59).
fn level_wait_pipelines() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LEVEL_WAIT_PIPELINES").is_ok_and(|v| v.trim() == "0"))
}

/// Render pipelines not yet usable: Bevy's waiting set (queued, held by the compile cap, compiling)
/// plus the warm-up work not yet handed to Bevy.
fn pipelines_waiting() -> usize {
    bevy::render::render_resource::openhl_pipelines::WAITING.load(std::sync::atomic::Ordering::Relaxed) + crate::render::warmup::backlog()
}

/// Seconds the pipelines must stay quiet before a shot.
const PIPELINES_QUIET_S: f32 = 1.0;
/// A view waits at most this long for pipelines (a cold driver cache: minutes of compiles).
const PIPELINES_MAX_S: f32 = 420.0;

/// Updates `run.pipelines_quiet_since`; true when the pipelines have been quiet long enough (or the
/// wait is off).
fn pipelines_ready(run: &mut Run, now: f32) -> bool {
    if !level_wait_pipelines() {
        return true;
    }
    if pipelines_waiting() > 0 {
        run.pipelines_quiet_since = None;
        return false;
    }
    now - *run.pipelines_quiet_since.get_or_insert(now) >= PIPELINES_QUIET_S
}

fn setup(
    mut commands: Commands,
    args: Res<Args>,
    mut gizmos: ResMut<GizmoConfigStore>,
    mut load: MessageWriter<LoadLevel>,
    mut load_world: MessageWriter<super::stream::LoadWorld>,
) {
    if args.world {
        load_world.write(super::stream::LoadWorld { dir: args.dir.clone() });
    } else {
        load.write(LoadLevel { dir: args.dir.clone() });
    }
    commands.spawn((Camera3d::default(), Fly { yaw: 0.0, pitch: 0.0, speed: 6.0 }, Transform::from_xyz(0.0, 2.0, 10.0)));
    let (cfg, phys) = gizmos.config_mut::<PhysicsGizmos>();
    cfg.enabled = args.show_colliders;
    cfg.depth_bias = -0.002;
    *phys = PhysicsGizmos { axis_lengths: None, collider_color: Some(Color::srgb(1.0, 0.45, 0.0)), ..PhysicsGizmos::none() };
    commands.spawn((
        Hud,
        if args.views.is_empty() { Visibility::Inherited } else { Visibility::Hidden },
        Text::new("loading..."),
        TextFont { font_size: 14.0.into(), ..default() },
        TextColor(Color::WHITE),
        Node { position_type: PositionType::Absolute, top: px(8), left: px(8), ..default() },
    ));
}

fn look_rot(yaw: f32, pitch: f32) -> Quat {
    Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0)
}

/// Once the level is spawned: camera to --at/--look or the player start.
fn place_camera(
    mut run: ResMut<Run>,
    state: Res<LevelState>,
    args: Res<Args>,
    cam: Single<(&mut Transform, &mut Fly)>,
    mut exit: MessageWriter<AppExit>,
) {
    if run.placed {
        return;
    }
    match state.phase {
        LevelPhase::Failed => {
            error!("level failed: {}", state.error.as_deref().unwrap_or("?"));
            exit.write(AppExit::error());
            run.placed = true;
            return;
        }
        LevelPhase::Ready => {}
        _ => return,
    }
    let (mut tf, mut fly) = cam.into_inner();
    let (start, start_yaw) = state.player_start.unwrap_or_else(|| {
        let (lo, hi) = state.bounds.unwrap_or((Vec3::splat(-5.0), Vec3::splat(5.0)));
        (Vec3::new((lo.x + hi.x) * 0.5, lo.y, hi.z + 2.0), 0.0)
    });
    let pos = args.at.unwrap_or(start + Vec3::Y * 1.7);
    let (yaw, pitch) = match args.look {
        Some(t) => {
            let d = (t - pos).normalize_or(Vec3::NEG_Z);
            (f32::atan2(-d.x, -d.z), d.y.clamp(-1.0, 1.0).asin())
        }
        None => (start_yaw, -0.05),
    };
    *tf = Transform::from_translation(pos).with_rotation(look_rot(yaw, pitch));
    fly.yaw = yaw;
    fly.pitch = pitch;
    run.start_pos = pos;
    run.start_yaw = yaw;
    run.start_pitch = pitch;
    run.placed = true;
    println!(
        "camera        : at ({:.2}, {:.2}, {:.2}) yaw {:.1} deg pitch {:.1} deg{}",
        pos.x,
        pos.y,
        pos.z,
        yaw.to_degrees(),
        pitch.to_degrees(),
        if state.player_start.is_some() && args.at.is_none() { " (player_start)" } else { "" }
    );
    if let Some((lo, hi)) = state.bounds {
        println!("bounds        : ({:.1}, {:.1}, {:.1}) .. ({:.1}, {:.1}, {:.1})", lo.x, lo.y, lo.z, hi.x, hi.y, hi.z);
    }
}

fn fly_camera(
    keys: Res<ButtonInput<KeyCode>>,
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    time: Res<Time>,
    args: Res<Args>,
    cam: Single<(&mut Transform, &mut Fly)>,
    mut cursor: Single<&mut CursorOptions, With<PrimaryWindow>>,
) {
    if args.screenshot.is_some() || args.autopath.is_some() {
        return; // scripted runs keep the requested framing
    }
    let (mut tf, mut fly) = cam.into_inner();
    let grabbed = args.fly && cursor.grab_mode != CursorGrabMode::None;
    if args.fly {
        if keys.just_pressed(KeyCode::Escape) {
            cursor.grab_mode = CursorGrabMode::None;
            cursor.visible = true;
        } else if buttons.just_pressed(MouseButton::Left) {
            cursor.grab_mode = CursorGrabMode::Locked;
            cursor.visible = false;
        }
    }
    if grabbed || buttons.pressed(MouseButton::Right) {
        fly.yaw -= motion.delta.x * 0.003;
        fly.pitch = (fly.pitch - motion.delta.y * 0.003).clamp(-1.54, 1.54);
    }
    let lines = match scroll.unit {
        MouseScrollUnit::Line => scroll.delta.y,
        MouseScrollUnit::Pixel => scroll.delta.y / 40.0,
    };
    if lines != 0.0 {
        fly.speed = (fly.speed * 1.2f32.powf(lines)).clamp(0.5, 500.0);
    }
    tf.rotation = look_rot(fly.yaw, fly.pitch);
    let mut v = Vec3::ZERO;
    let (f, r) = (*tf.forward(), *tf.right());
    for (k, d) in [(KeyCode::KeyW, f), (KeyCode::KeyS, -f), (KeyCode::KeyD, r), (KeyCode::KeyA, -r), (KeyCode::KeyE, Vec3::Y), (KeyCode::KeyQ, Vec3::NEG_Y)] {
        if keys.pressed(k) {
            v += d;
        }
    }
    let boost = if keys.pressed(KeyCode::ShiftLeft) { 4.0 } else { 1.0 };
    tf.translation += v.normalize_or_zero() * fly.speed * boost * time.delta_secs();
}

fn keys(keys: Res<ButtonInput<KeyCode>>, mut gizmos: ResMut<GizmoConfigStore>, state: Res<LevelState>) {
    if keys.just_pressed(KeyCode::F3) {
        let (cfg, _) = gizmos.config_mut::<PhysicsGizmos>();
        cfg.enabled = !cfg.enabled;
        info!("collider debug {}", if cfg.enabled { "on" } else { "off" });
    }
    if keys.just_pressed(KeyCode::F4) {
        println!("{}", state.stats);
    }
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f32 * p).round() as usize]
}

fn frame_summary(frames: &[f32]) -> String {
    let mut s: Vec<f32> = frames.to_vec();
    s.sort_by(f32::total_cmp);
    let mean = s.iter().sum::<f32>() / s.len().max(1) as f32;
    format!(
        "frame time    : mean {:.2} ms ({:.0} fps), p50 {:.2}, p95 {:.2}, max {:.2} ms over {} frames",
        mean,
        1000.0 / mean.max(1e-3),
        percentile(&s, 0.5),
        percentile(&s, 0.95),
        s.last().copied().unwrap_or(0.0),
        s.len()
    )
}

fn frame_stats(
    time: Res<Time>,
    mut run: ResMut<Run>,
    state: Res<LevelState>,
    progress: Res<hlmaterial::Progress>,
    tf: Single<&Transform, With<Camera3d>>,
    mut hud: Single<&mut Text, With<Hud>>,
    mut last_print: Local<f32>,
) {
    let now = time.elapsed_secs();
    if run.settled_at.is_none() && state.phase == LevelPhase::Ready && progress.pending == 0 && now - progress.last_change > 0.5 {
        run.settled_at = Some(now);
        println!("{}", state.stats);
        println!("settled       : textures done at {:.2} s after start", now);
    }
    if run.settled_at.is_some() {
        run.frames.push(time.delta_secs() * 1000.0);
        if now - *last_print > 5.0 && run.frames.len() > 30 {
            *last_print = now;
            let n = run.frames.len();
            info!("{}", frame_summary(&run.frames[n.saturating_sub(300)..]));
        }
    }
    let p = tf.translation;
    let s = &state.stats;
    let text = format!(
        "{} [{:?}] {} instances, {} bodies, textures pending {}\ncam ({:.1}, {:.1}, {:.1})  {:.1} ms\nWASD/QE move, Shift fast, RMB look, wheel speed, F3 colliders, F4 stats",
        state.name,
        state.phase,
        s.instances,
        s.bodies,
        progress.pending,
        p.x,
        p.y,
        p.z,
        time.delta_secs() * 1000.0
    );
    if hud.0 != text {
        hud.0 = text;
    }
}

/// Once settled: ray-casts straight down on a 2 m grid (Ã‚Â±20 m) around the start
/// point and reports how much of it has walkable ground under it Ã¢â‚¬â€ a quick check
/// that the floor has collision.
fn probe_ground(run: Res<Run>, query: SpatialQuery, mut done: Local<bool>) {
    if *done || run.settled_at.is_none() {
        return;
    }
    *done = true;
    let c = run.start_pos;
    let (mut hits, mut total, mut heights) = (0, 0, vec![]);
    for ix in -10..=10 {
        for iz in -10..=10 {
            total += 1;
            let o = Vec3::new(c.x + ix as f32 * 2.0, c.y + 30.0, c.z + iz as f32 * 2.0);
            if let Some(h) = query.cast_ray(o, Dir3::NEG_Y, 200.0, true, &SpatialQueryFilter::default()) {
                hits += 1;
                heights.push(o.y - h.distance);
            }
        }
    }
    heights.sort_by(f32::total_cmp);
    let med = heights.get(heights.len() / 2).copied().unwrap_or(f32::NAN);
    let under = query
        .cast_ray(c + Vec3::Y * 0.5, Dir3::NEG_Y, 50.0, true, &SpatialQueryFilter::default())
        .map_or_else(|| "none".to_string(), |h| format!("{:.2} m below the start", h.distance - 0.5 - 1.7));
    println!("ground probe  : {hits}/{total} grid rays (2 m, +-20 m) hit collision, median top y {med:.2}; under start: {under}");
}

/// `--screenshot` / `--exit-after`: waits for load + textures, then shoots each yaw and exits.
fn script(
    mut commands: Commands,
    mut run: ResMut<Run>,
    args: Res<Args>,
    time: Res<Time>,
    state: Res<LevelState>,
    progress: Res<hlmaterial::Progress>,
    tiers: Option<Res<super::tier::Tiers>>,
    gi: Option<Res<crate::render::gi::GiState>>,
    mut cam: Single<&mut Transform, With<Camera3d>>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(after) = args.exit_after else { return };
    let now = time.elapsed_secs();
    let Some(settled) = run.settled_at else {
        if now > 300.0 || state.phase == LevelPhase::Failed {
            error!("timed out / failed waiting for the level ({:?})", state.phase);
            exit.write(AppExit::error());
        }
        return;
    };
    if now - settled < after {
        return;
    }
    let Some(base) = &args.screenshot else {
        println!("{}", frame_summary(&run.frames));
        exit.write(AppExit::Success);
        return;
    };
    if !args.views.is_empty() {
        let busy = tiers.is_some_and(|t| t.busy()) || gi.is_some_and(|g| g.busy());
        shoot_views(&mut commands, &mut run, &args, base, now, &progress, busy, &mut cam, &mut exit);
        return;
    }
    let yaws: Vec<Option<f32>> = if args.yaws.is_empty() { vec![None] } else { args.yaws.iter().map(|y| Some(*y)).collect() };
    if run.shots_done >= yaws.len() {
        println!("{}", frame_summary(&run.frames));
        exit.write(AppExit::Success);
        return;
    }
    if run.shot_pending {
        if now - settled > after + 60.0 {
            error!("screenshot never arrived");
            exit.write(AppExit::error());
        }
        return;
    }
    // Aim, let frames render (shadows, batching, TAA history, auto exposure adapting), then capture.
    let i = run.shot;
    let yaw = yaws[i].map_or(run.start_yaw, f32::to_radians);
    let pitch = if yaws[i].is_some() { -0.05 } else { run.start_pitch };
    cam.translation = run.start_pos;
    cam.rotation = look_rot(yaw, pitch);
    // RC60: frames count only once the pipelines are in (see `level_wait_pipelines`).
    if !pipelines_ready(&mut run, now) && now - settled < after + PIPELINES_MAX_S {
        run.shot_frames = 0;
        return;
    }
    run.shot_frames += 1;
    if run.shot_frames < 60 {
        return;
    }
    run.shot_frames = 0;
    run.shot_pending = true;
    let path = match yaws[i] {
        None => base.clone(),
        Some(y) => {
            let stem = base.file_stem().map_or_else(|| "shot".into(), |s| s.to_string_lossy().into_owned());
            base.with_file_name(format!("{stem}_yaw{:03}.png", y.rem_euclid(360.0).round() as i32))
        }
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    println!("screenshot    : {}", path.display());
    crate::shot::request(&mut commands, path, |w| {
        let mut run = w.resource_mut::<Run>();
        run.shot_pending = false;
        run.shots_done += 1;
        run.shot += 1;
    });
}

/// `--views`: for each view, place the camera, wait until streaming and textures
/// have been quiet for a while (and auto exposure had time to adapt), shoot
/// `<base>_<name>.png`, next; exits after the last.
/// `--pick`: on every shot request (the frame `shot_pending` turns on), the meshes under each
/// pick pixel by ray vs. world-space bounds (oriented boxes; conservative: a hit is "near the
/// pixel", not a coverage test). Logged nearest first, at most 8 a pixel.
#[allow(clippy::type_complexity)]
fn pick_probe(
    args: Res<Args>,
    run: Option<Res<Run>>,
    mut was: Local<bool>,
    cams: Query<(&Camera, &GlobalTransform, Option<&bevy::camera::RenderTarget>), With<Camera3d>>,
    meshes: Query<(Entity, &GlobalTransform, &bevy::camera::primitives::Aabb, &ViewVisibility, Option<&Name>, Option<&MeshMaterial3d<StandardMaterial>>), With<Mesh3d>>,
    parents: Query<(Option<&Name>, Option<&ChildOf>)>,
    mats: Res<Assets<StandardMaterial>>,
    names: Query<&bevy::gltf::GltfMaterialName>,
) {
    let Some(run) = run else { return };
    let edge = run.shot_pending && !*was;
    *was = run.shot_pending;
    if !edge || args.pick.is_empty() {
        return;
    }
    let Some((cam, cam_gt, _)) =
        cams.iter().find(|(c, _, rt)| c.is_active && !matches!(rt, Some(bevy::camera::RenderTarget::Image(_)))).or_else(|| cams.iter().next())
    else {
        return;
    };
    let Some(size) = cam.logical_viewport_size() else { return };
    for (i, f) in args.pick.iter().enumerate() {
        let Ok(ray) = cam.viewport_to_world(cam_gt, *f * size) else { continue };
        let mut hits: Vec<(f32, Entity)> = vec![];
        let mut inside = 0usize;
        let mut enclosing: Vec<Entity> = vec![];
        for (e, gt, aabb, vis, _, _) in &meshes {
            if !vis.get() {
                continue;
            }
            let inv = gt.affine().inverse();
            let o = inv.transform_point3(ray.origin);
            let d = inv.transform_vector3(*ray.direction);
            let (c, h) = (Vec3::from(aabb.center), Vec3::from(aabb.half_extents));
            let (mut t0, mut t1) = (0.0f32, f32::MAX);
            let mut ok = true;
            for k in 0..3 {
                if d[k].abs() < 1e-9 {
                    if (o[k] - c[k]).abs() > h[k] {
                        ok = false;
                        break;
                    }
                    continue;
                }
                let (a, b) = ((c[k] - h[k] - o[k]) / d[k], (c[k] + h[k] - o[k]) / d[k]);
                t0 = t0.max(a.min(b));
                t1 = t1.min(a.max(b));
            }
            // Skip bounds the camera sits inside (terrain, grass cells, the tree the camera is in,
            // path ribbons): render-44 P's picks were all such 0 m hits. They are counted.
            if ok && t0 <= t1 && t0 > 0.0 {
                // Distance along the world ray (the local direction is scaled).
                let p = gt.transform_point(o + d * t0);
                hits.push((p.distance(ray.origin), e));
            } else if ok && t0 <= t1 {
                inside += 1;
                enclosing.push(e);
            }
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0));
        println!("pick {} ({:.3}, {:.3}): {} meshes on the ray ({inside} more contain the camera)", i, f.x, f.y, hits.len());
        let encl: Vec<(f32, Entity)> = enclosing.iter().take(8).map(|e| (0.0, *e)).collect();
        for (dist, e) in hits.iter().take(16).chain(encl.iter()) {
            let Ok((_, gt, _, _, name, mat)) = meshes.get(*e) else { continue };
            let mut chain = vec![name.map_or_else(|| format!("{e}"), |n| n.to_string())];
            let mut cur = parents.get(*e).ok().and_then(|(_, p)| p.map(|p| p.parent()));
            while let Some(pe) = cur
                && chain.len() < 6
            {
                let Ok((n, p)) = parents.get(pe) else { break };
                if let Some(n) = n {
                    chain.push(n.to_string());
                }
                cur = p.map(|p| p.parent());
            }
            let mname = names.get(*e).map(|n| n.0.clone()).unwrap_or_default();
            let m = mat.and_then(|m| mats.get(&m.0));
            println!(
                "pick {i}:   {dist:6.1} m  {}  material `{mname}` alpha {:?} base {:?} unlit {}  at {:.1?}",
                chain.join(" < "),
                m.map(|m| m.alpha_mode),
                m.map(|m| m.base_color.to_srgba().to_hex()),
                m.is_some_and(|m| m.unlit),
                gt.translation()
            );
        }
    }
}

fn shoot_views(
    commands: &mut Commands,
    run: &mut Run,
    args: &Args,
    base: &std::path::Path,
    now: f32,
    progress: &hlmaterial::Progress,
    busy: bool,
    cam: &mut Transform,
    exit: &mut MessageWriter<AppExit>,
) {
    // Minimum dwell per view (streaming picks up the new focus, exposure adapts); cap.
    const MIN_S: f32 = 12.0;
    const MAX_S: f32 = 120.0;
    if run.shots_done >= args.views.len() {
        println!("{}", frame_summary(&run.frames));
        exit.write(AppExit::Success);
        return;
    }
    if run.shot_pending {
        return;
    }
    let v = &args.views[run.shot];
    *cam = Transform::from_translation(v.at).looking_at(v.look, Vec3::Y);
    let started = *run.view_started.get_or_insert(now);
    let quiet = progress.pending == 0 && now - progress.last_change > 1.5 && !busy;
    // RC60: the camera's pipelines must be in too (cold cache: up to PIPELINES_MAX_S); textures
    // still give up at MAX_S as before.
    let pipes = pipelines_ready(run, now);
    if now - started < MIN_S || !(quiet || now - started > MAX_S) || !(pipes || now - started > PIPELINES_MAX_S) {
        return;
    }
    run.view_started = None;
    run.shot_pending = true;
    let stem = base.file_stem().map_or_else(|| "shot".into(), |s| s.to_string_lossy().into_owned());
    let path = base.with_file_name(format!("{stem}_{}.png", v.name));
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    println!(
        "screenshot    : {} after {:.1} s{}{}",
        path.display(),
        now - started,
        if quiet { "" } else { " (not settled)" },
        if pipes { String::new() } else { format!(" ({} pipelines still waiting)", pipelines_waiting()) }
    );
    crate::shot::request(commands, path, |w| {
        let mut run = w.resource_mut::<Run>();
        run.shot_pending = false;
        run.shots_done += 1;
        run.shot += 1;
    });
}

/// `level` viewer weather: [`crate::weather::WeatherPlugin`] when `OPENHL_WEATHER` is set (unless
/// `OPENHL_LEVEL_WEATHER=0`), else only the overcast lighting plugin.
fn level_weather_plugin(app: &mut App) {
    level_weather_plugin_with(app, level_weather_full(std::env::var("OPENHL_WEATHER").ok().as_deref(), std::env::var("OPENHL_LEVEL_WEATHER").ok().as_deref()));
}

fn level_weather_plugin_with(app: &mut App, full: bool) {
    if full {
        // The viewer runs no SfxPlugin; the weather's audio system writes SfxEvents.
        app.add_message::<crate::sfx::SfxEvent>().add_plugins(crate::weather::WeatherPlugin);
    } else {
        app.add_plugins(crate::weather::lighting::plugin);
    }
}

fn level_weather_full(weather: Option<&str>, escape: Option<&str>) -> bool {
    weather.is_some_and(|w| !w.trim().is_empty()) && !matches!(escape.map(str::trim), Some("0" | "off" | "false"))
}

#[cfg(test)]
mod level_weather_tests {
    #[test]
    fn full_weather_only_when_asked() {
        use super::level_weather_full as f;
        assert!(!f(None, None));
        assert!(f(Some("clear"), None));
        assert!(!f(Some("clear"), Some("0")));
        assert!(!f(Some(" "), None));
    }

    /// The weather's audio system writes `SfxEvent`s, which the viewer (no SfxPlugin) must register.
    #[test]
    fn level_weather_registers_sfx_messages() {
        use bevy::prelude::*;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(bevy::asset::AssetPlugin::default());
        super::level_weather_plugin_with(&mut app, true);
        assert!(app.world().contains_resource::<Messages<crate::sfx::SfxEvent>>());
    }
}
