//! `openhl terrain <tier dir | terrain.json> ...` â€” terrain inspector: free-fly
//! camera, LOD / layer debug views, collider check, load/frame stats, scripted
//! screenshots. Optionally loads an M2 level next to it (`--level`) to check
//! how the terrain meets placed geometry.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::path::PathBuf;

use anyhow::{Context, bail};
use avian3d::prelude::*;
use bevy::{
    asset::AssetMetaCheck,
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured, save_to_disk},
    window::PresentMode,
};

use super::{TerrainChunk, TerrainCollider, TerrainPhase, TerrainPlugin, TerrainSettings, Terrains};
use crate::{
    hlmaterial,
    world::{self, LevelPhase, LevelState, LoadLevel},
};

const USAGE: &str = "usage: openhl terrain <tier dir | terrain.json> [more tiles...] [--screenshot <out.png>] [--exit-after <secs>] \
[--at x,y,z] [--look x,y,z] [--yaws a,b,..] [--debug layers|normals|lod] [--lod-scale f] [--no-collision] \
[--level <level dir>] [--ground] [--novsync] [--quality low|medium|high|ultra]
  --screenshot  save a screenshot once loaded (+ --exit-after secs, default 2) and exit
  --yaws        one shot per yaw (degrees, Bevy: 0 = -Z, 90 = -X), saved as <out>_yaw<deg>.png
  --at / --look camera position / look-at point (default: above the terrain, looking at its centre)
  --ground      --at / --look y are heights above the terrain at their x, z
  --debug       false colour: dominant paint layer, shading normal, or LOD stride
  --level       also load an M2 level dir (placed meshes; its lights replace the default sun/sky)
keys: WASD move, Q/E down/up, Shift fast, RMB-drag look, wheel speed, F2 debug view, F3 colliders, F4 stats";

#[derive(Resource, Clone, Debug)]
struct Args {
    file: PathBuf,
    /// More tiles (terrain.json files) shown together with `file`.
    more: Vec<PathBuf>,
    screenshot: Option<PathBuf>,
    exit_after: Option<f32>,
    at: Option<Vec3>,
    look: Option<Vec3>,
    yaws: Vec<f32>,
    debug: u32,
    lod_scale: f32,
    collision: bool,
    level: Option<PathBuf>,
    novsync: bool,
    quality: Option<crate::render::Quality>,
    /// `--at` y (and `--look` y) are metres above the terrain at their x, z.
    ground: bool,
}

fn vec3(s: &str) -> anyhow::Result<Vec3> {
    let v: Vec<f32> = s.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().context("expected x,y,z")?;
    if v.len() != 3 {
        bail!("expected x,y,z, got {s}");
    }
    Ok(Vec3::new(v[0], v[1], v[2]))
}

fn parse(mut it: impl Iterator<Item = String>) -> anyhow::Result<Args> {
    let mut file = None;
    let mut a = Args {
        file: PathBuf::new(),
        more: vec![],
        screenshot: None,
        exit_after: None,
        at: None,
        look: None,
        yaws: vec![],
        debug: 0,
        lod_scale: 1.0,
        collision: true,
        level: None,
        novsync: false,
        quality: None,
        ground: false,
    };
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--screenshot" => a.screenshot = Some(val("--screenshot")?.into()),
            "--exit-after" => a.exit_after = Some(val("--exit-after")?.parse().context("--exit-after")?),
            "--at" => a.at = Some(vec3(&val("--at")?)?),
            "--look" => a.look = Some(vec3(&val("--look")?)?),
            "--yaws" => {
                a.yaws = val("--yaws")?.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().context("--yaws")?
            }
            "--debug" => {
                a.debug = match val("--debug")?.as_str() {
                    "layers" => 1,
                    "normals" => 2,
                    "lod" => 3,
                    "none" => 0,
                    d => bail!("unknown --debug {d}\n{USAGE}"),
                }
            }
            "--lod-scale" => a.lod_scale = val("--lod-scale")?.parse().context("--lod-scale")?,
            "--no-collision" => a.collision = false,
            "--level" => a.level = Some(std::path::absolute(val("--level")?)?),
            "--novsync" => a.novsync = true,
            "--ground" => a.ground = true,
            "--quality" => {
                let v = val("--quality")?;
                a.quality = Some(crate::render::Quality::parse(&v).with_context(|| format!("unknown --quality {v}"))?)
            }
            "-h" | "--help" => { println!("{USAGE}"); std::process::exit(0) }
            s if s.starts_with("--") => bail!("unknown option {s}\n{USAGE}"),
            s if file.is_none() => file = Some(PathBuf::from(s)),
            s => a.more.push(PathBuf::from(s)),
        }
    }
    let f = std::path::absolute(file.with_context(|| USAGE.to_string())?)?;
    a.file = if f.is_dir() { f.join(super::LAYER_FILE) } else { f };
    if !a.file.is_file() {
        bail!("no terrain.json at {}", a.file.display());
    }
    for m in a.more.iter_mut() {
        let p = std::path::absolute(&*m)?;
        *m = if p.is_dir() { p.join(super::LAYER_FILE) } else { p };
        if !m.is_file() {
            bail!("no terrain.json at {}", m.display());
        }
    }
    if a.screenshot.is_some() && a.exit_after.is_none() {
        a.exit_after = Some(2.0);
    }
    Ok(a)
}

/// Entry point for `openhl terrain ...`.
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let args = parse(args)?;
    let mut app = App::new();
    let mut roots = vec![];
    if let Some(l) = &args.level
        && let Some(p) = l.parent()
    {
        roots.push(p.to_path_buf());
    }
    let world = world::register_sources(&mut app, &roots);
    let materials = hlmaterial::register_sources(&mut app, &[]);
    app.add_plugins(
        DefaultPlugins.set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() }).set(WindowPlugin {
            primary_window: Some(Window {
                title: format!("OpenHL terrain - {}", args.file.display()),
                resolution: (1280u32, 720u32).into(),
                present_mode: if args.novsync { PresentMode::AutoNoVsync } else { PresentMode::AutoVsync },
                ..default()
            }),
            ..default()
        }),
    )
    .add_plugins(materials)
    .add_plugins(crate::render::RenderQualityPlugin(crate::render::RenderSettings::from_env().with_quality(args.quality)))
    .add_plugins((PhysicsPlugins::default(), PhysicsDebugPlugin))
    .add_plugins(world)
    .add_plugins(TerrainPlugin)
    .insert_resource(TerrainSettings { debug: args.debug, lod_scale: args.lod_scale, ..default() })
    .insert_resource(ClearColor(Color::srgb(0.55, 0.68, 0.85)))
    .insert_resource(args)
    .init_resource::<Run>()
    .add_systems(Startup, setup)
    .add_systems(Update, (place_camera, fly_camera, keys, frame_stats, collider_check, script).chain());
    match app.run() {
        AppExit::Success => Ok(()),
        AppExit::Error(code) => bail!("terrain viewer exited with error code {code}"),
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
    terrain: u32,
    /// Every terrain loaded (the first is `terrain`).
    all: Vec<u32>,
    placed: bool,
    settled_at: Option<f32>,
    frames: Vec<f32>,
    shot: usize,
    shot_frames: u32,
    shot_pending: bool,
    shots_done: usize,
    start_pos: Vec3,
    start_yaw: f32,
    start_pitch: f32,
    collider_checked: bool,
}

fn setup(
    mut commands: Commands,
    args: Res<Args>,
    mut run: ResMut<Run>,
    mut terrains: ResMut<Terrains>,
    mut gizmos: ResMut<GizmoConfigStore>,
    mut load: MessageWriter<LoadLevel>,
) {
    run.terrain = terrains.load(&args.file, None, args.collision);
    run.all = std::iter::once(run.terrain).chain(args.more.iter().map(|f| terrains.load(f, None, args.collision))).collect();
    match &args.level {
        Some(dir) => {
            load.write(LoadLevel { dir: dir.clone() });
        }
        None => {
            // No level: HL's default look (sun, sky atmosphere, ambient) as a look-owning tier would get it.
            let origin_z = std::fs::read(&args.file)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|j| j.get("origin_ue_cm")?.get(2)?.as_f64())
                .map(|z| z as f32);
            let sky = serde_json::json!([{ "type": "sky", "intensity": 2.1, "color": [1.0, 1.0, 1.0] }]);
            let mut stats = world::LevelStats::default();
            let dir = args.file.parent().map(PathBuf::from).unwrap_or_default();
            world::spawn_tier_lights(
                &mut commands,
                sky.as_array().map(Vec::as_slice).unwrap_or_default(),
                &mut stats,
                &dir,
                origin_z.or(Some(-83000.0)),
                world::tier::TierMember(world::tier::TierId(u32::MAX)),
                true,
            );
        }
    }
    commands.spawn((Camera3d::default(), Fly { yaw: 0.0, pitch: 0.0, speed: 20.0 }, Transform::from_xyz(0.0, 50.0, 100.0)));
    let (cfg, phys) = gizmos.config_mut::<PhysicsGizmos>();
    cfg.enabled = false;
    cfg.depth_bias = -0.002;
    *phys = PhysicsGizmos { axis_lengths: None, collider_color: Some(Color::srgb(1.0, 0.45, 0.0)), ..PhysicsGizmos::none() };
    commands.spawn((
        Hud,
        Text::new("loading..."),
        TextFont { font_size: 14.0.into(), ..default() },
        TextColor(Color::WHITE),
        Node { position_type: PositionType::Absolute, top: px(8), left: px(8), ..default() },
    ));
}

fn look_rot(yaw: f32, pitch: f32) -> Quat {
    Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0)
}

/// Terrain (and level, if any) ready.
fn loaded(run: &Run, terrains: &Terrains, level: &LevelState, args: &Args) -> Result<bool, String> {
    for id in &run.all {
        let Some(t) = terrains.get(*id) else { return Err("terrain record missing".into()) };
        match t.phase {
            TerrainPhase::Failed => return Err(t.error.clone().unwrap_or_default()),
            TerrainPhase::Loading => return Ok(false),
            TerrainPhase::Ready => {}
        }
    }
    if args.level.is_some() {
        match level.phase {
            LevelPhase::Failed => return Err(level.error.clone().unwrap_or_default()),
            LevelPhase::Ready => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn place_camera(
    mut run: ResMut<Run>,
    terrains: Res<Terrains>,
    level: Res<LevelState>,
    args: Res<Args>,
    chunks: Query<&TerrainChunk>,
    cam: Single<(&mut Transform, &mut Fly)>,
    mut exit: MessageWriter<AppExit>,
) {
    if run.placed {
        return;
    }
    match loaded(&run, &terrains, &level, &args) {
        Err(e) => {
            error!("load failed: {e}");
            exit.write(AppExit::error());
            run.placed = true;
            return;
        }
        Ok(false) => return,
        Ok(true) => {}
    }
    let (lo, hi) = chunks
        .iter()
        .fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(lo, hi), c| (lo.min(c.world_min), hi.max(c.world_max)));
    let (lo, hi) = if lo.x > hi.x { (Vec3::splat(-50.0), Vec3::splat(50.0)) } else { (lo, hi) };
    let centre = (lo + hi) * 0.5;
    let ext = (hi - lo).max_element();
    let ground = |p: Vec3| if args.ground { p + Vec3::Y * terrains.height_at(p).unwrap_or(0.0) } else { p };
    let pos = args.at.map(ground).unwrap_or(Vec3::new(centre.x, hi.y + 0.25 * ext + 30.0, hi.z + 0.35 * ext));
    let target = args.look.map(ground).unwrap_or(centre);
    let d = (target - pos).normalize_or(Vec3::NEG_Z);
    let (yaw, pitch) = (f32::atan2(-d.x, -d.z), d.y.clamp(-1.0, 1.0).asin());
    let (mut tf, mut fly) = cam.into_inner();
    *tf = Transform::from_translation(pos).with_rotation(look_rot(yaw, pitch));
    (fly.yaw, fly.pitch) = (yaw, pitch);
    (run.start_pos, run.start_yaw, run.start_pitch) = (pos, yaw, pitch);
    run.placed = true;
    for (i, t) in run.all.iter().filter_map(|id| terrains.get(*id)).enumerate() {
        println!("{}", t.stats);
        if args.debug == 1 && i == 0 {
            print_legend(&t.file);
        }
    }
    if let Some(dir) = &args.level {
        level_vs_terrain(dir, &terrains);
    }
    println!(
        "bounds        : ({:.1}, {:.1}, {:.1}) .. ({:.1}, {:.1}, {:.1})\ncamera        : at ({:.1}, {:.1}, {:.1}) yaw {:.1} deg pitch {:.1} deg",
        lo.x,
        lo.y,
        lo.z,
        hi.x,
        hi.y,
        hi.z,
        pos.x,
        pos.y,
        pos.z,
        yaw.to_degrees(),
        pitch.to_degrees()
    );
}

/// `--level`: every placed instance pivot over the terrain vs the terrain height there
/// (props, stations and fences stand on the ground, so their pivots should sit on it).
fn level_vs_terrain(dir: &std::path::Path, terrains: &Terrains) {
    let Some(j) = std::fs::read(dir.join("level.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    else {
        return;
    };
    let mut dz: Vec<(f32, String)> = vec![];
    for inst in j["instances"].as_array().into_iter().flatten() {
        let mesh = inst["mesh"].as_str().unwrap_or("?");
        for t in inst["transforms"].as_array().into_iter().flatten() {
            let v: Vec<f32> = t.as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
            if v.len() < 3 {
                continue;
            }
            let p = Vec3::new(v[0], v[1], v[2]);
            if let Some(h) = terrains.height_at(p) {
                dz.push((p.y - h, mesh.to_owned()));
            }
        }
    }
    if dz.is_empty() {
        println!("level/terrain : no instance of {} lies over the terrain", dir.display());
        return;
    }
    let mut s: Vec<f32> = dz.iter().map(|d| d.0).collect();
    s.sort_by(f32::total_cmp);
    let pct = |p: f32| s[((s.len() - 1) as f32 * p).round() as usize];
    let near = |m: f32| s.iter().filter(|x| x.abs() <= m).count() as f32 / s.len() as f32 * 100.0;
    println!(
        "level/terrain : {} instance pivots over the terrain: pivot - terrain p10 {:.2} m, median {:.2} m, p90 {:.2} m; within 0.25 m {:.0}%, within 1 m {:.0}%",
        s.len(),
        pct(0.1),
        pct(0.5),
        pct(0.9),
        near(0.25),
        near(1.0)
    );
    let mut ex: Vec<&(f32, String)> = dz.iter().filter(|d| d.1.contains("FreeStanding") || d.1.contains("Fence_Post")).collect();
    ex.truncate(6);
    for (d, m) in ex {
        println!("level/terrain :   {m}: pivot {d:+.2} m from the terrain");
    }
}

/// `--debug layers` legend: palette index, debug colour, key, texture and its average colour
/// (the 1x1 BC1 mip's first endpoint).
fn print_legend(file: &std::path::Path) {
    let Some(j) = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return };
    let dir = file.parent().map(|d| d.join(j["layers_dir"].as_str().unwrap_or("terrain_layers"))).unwrap_or_default();
    let avg = |f: &str| -> Option<[u8; 3]> {
        let b = std::fs::read(dir.join(f)).ok()?;
        // Level index entry 0 is the largest; the smallest level is the last entry.
        let n = u32::from_le_bytes(b.get(40..44)?.try_into().ok()?) as usize;
        let o = 80 + 24 * (n.max(1) - 1);
        let off = u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?) as usize;
        let c = u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?);
        let (r, g, bl) = ((c >> 11) & 31, (c >> 5) & 63, c & 31);
        Some([(r * 255 / 31) as u8, (g * 255 / 63) as u8, (bl * 255 / 31) as u8])
    };
    for (i, l) in j["layers"].as_array().into_iter().flatten().enumerate() {
        let d = l["diffuse"].as_str().unwrap_or("-");
        let c = super::material::debug_color(i as u32);
        println!(
            "layer {i:>2}      : debug #{:02x}{:02x}{:02x}  {:<18} {:<10} {:<42} avg {} tint {}",
            c[0],
            c[1],
            c[2],
            l["key"].as_str().unwrap_or("?"),
            l["kind"].as_str().unwrap_or("?"),
            d,
            avg(d).map_or("-".into(), |a| format!("#{:02x}{:02x}{:02x}", a[0], a[1], a[2])),
            l["tint"]
        );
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
) {
    if args.screenshot.is_some() {
        return;
    }
    let (mut tf, mut fly) = cam.into_inner();
    if buttons.pressed(MouseButton::Right) {
        fly.yaw -= motion.delta.x * 0.003;
        fly.pitch = (fly.pitch - motion.delta.y * 0.003).clamp(-1.54, 1.54);
    }
    let lines = match scroll.unit {
        MouseScrollUnit::Line => scroll.delta.y,
        MouseScrollUnit::Pixel => scroll.delta.y / 40.0,
    };
    if lines != 0.0 {
        fly.speed = (fly.speed * 1.2f32.powf(lines)).clamp(0.5, 2000.0);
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

fn keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut gizmos: ResMut<GizmoConfigStore>,
    mut settings: ResMut<TerrainSettings>,
    terrains: Res<Terrains>,
    run: Res<Run>,
) {
    if keys.just_pressed(KeyCode::F2) {
        settings.debug = (settings.debug + 1) % 4;
        info!("terrain debug view {}", ["shaded", "layers", "normals", "lod"][settings.debug as usize]);
    }
    if keys.just_pressed(KeyCode::F3) {
        let (cfg, _) = gizmos.config_mut::<PhysicsGizmos>();
        cfg.enabled = !cfg.enabled;
    }
    if keys.just_pressed(KeyCode::F4)
        && let Some(t) = terrains.get(run.terrain)
    {
        println!("{}", t.stats);
    }
}

fn lod_summary(chunks: &Query<&TerrainChunk>) -> String {
    let mut hist = std::collections::BTreeMap::<usize, usize>::new();
    for c in chunks.iter() {
        *hist.entry(c.lods[c.current].0).or_default() += 1;
    }
    let h: Vec<String> = hist.iter().map(|(s, n)| format!("stride {s}: {n}")).collect();
    format!("{} tris drawn ({})", super::triangles_drawn(chunks), h.join(", "))
}

fn frame_summary(frames: &[f32]) -> String {
    let mut s: Vec<f32> = frames.to_vec();
    s.sort_by(f32::total_cmp);
    let pct = |p: f32| if s.is_empty() { 0.0 } else { s[((s.len() - 1) as f32 * p).round() as usize] };
    let mean = s.iter().sum::<f32>() / s.len().max(1) as f32;
    format!(
        "frame time    : mean {:.2} ms ({:.0} fps), p50 {:.2}, p95 {:.2}, max {:.2} ms over {} frames",
        mean,
        1000.0 / mean.max(1e-3),
        pct(0.5),
        pct(0.95),
        s.last().copied().unwrap_or(0.0),
        s.len()
    )
}

fn frame_stats(
    time: Res<Time>,
    mut run: ResMut<Run>,
    progress: Res<hlmaterial::Progress>,
    chunks: Query<&TerrainChunk>,
    colliders: Query<(), With<TerrainCollider>>,
    tf: Single<&Transform, With<Camera3d>>,
    mut hud: Single<&mut Text, With<Hud>>,
) {
    let now = time.elapsed_secs();
    if run.placed && run.settled_at.is_none() && progress.pending == 0 && now - progress.last_change > 0.5 {
        run.settled_at = Some(now);
        println!("settled       : {:.2} s after start", now);
    }
    if run.settled_at.is_some() {
        run.frames.push(time.delta_secs() * 1000.0);
    }
    let p = tf.translation;
    let text = format!(
        "terrain: {} components, {} colliders\n{}\ncam ({:.1}, {:.1}, {:.1})  {:.1} ms\nWASD/QE move, Shift fast, RMB look, wheel speed, F2 debug, F3 colliders, F4 stats",
        chunks.iter().len(),
        colliders.iter().len(),
        lod_summary(&chunks),
        p.x,
        p.y,
        p.z,
        time.delta_secs() * 1000.0
    );
    if hud.0 != text {
        hud.0 = text;
    }
}

/// Once colliders exist: rays straight down vs the mesh's own bilinear height.
fn collider_check(
    mut run: ResMut<Run>,
    args: Res<Args>,
    terrains: Res<Terrains>,
    query: SpatialQuery,
    colliders: Query<&TerrainCollider>,
    chunks: Query<&TerrainChunk>,
    time: Res<Time>,
) {
    if run.collider_checked || !args.collision || run.settled_at.is_none_or(|s| time.elapsed_secs() - s < 0.5) {
        return;
    }
    run.collider_checked = true;
    let (mut n, mut hits, mut max_err, mut sum_err) = (0, 0, 0.0f32, 0.0f32);
    let with_collider: Vec<(u32, usize)> = chunks.iter().filter(|c| c.collider.is_some()).map(|c| (c.terrain, c.index)).collect();
    for g in with_collider.iter().filter_map(|(t, i)| terrains.get(*t)?.geoms.get(*i)) {
        for k in 0..25 {
            // Off-grid sample points (not on vertices) to exercise the interpolation too.
            // (Rays exactly on a cell boundary, e.g. x = 33.000, can pass through parry's heightfield.)
            let (fx, fy) = (3.37 + (k % 5) as f32 * 29.71, 5.13 + (k / 5) as f32 * 28.93);
            let p = g.origin + g.step_x * fx + g.step_y * fy;
            if g.hole.as_ref().is_some_and(|h| h[(fy as usize).min(g.q - 1) * g.q + (fx as usize).min(g.q - 1)]) {
                continue;
            }
            let want = g.origin.y + g.height_at(fx, fy);
            // The world-space lookup must agree with the component-local one.
            if terrains.height_at(p).is_none_or(|h| (h - want).abs() > 1e-3) {
                warn!("height_at mismatch at {p}");
            }
            n += 1;
            let from = Vec3::new(p.x, want + 50.0, p.z);
            let filter = SpatialQueryFilter::default();
            // Terrain colliders only (a --level's props may stand on the same spot).
            if let Some(h) = query.cast_ray_predicate(from, Dir3::NEG_Y, 200.0, true, &filter, &|e| colliders.contains(e)) {
                hits += 1;
                let err = ((from.y - h.distance) - want).abs();
                max_err = max_err.max(err);
                sum_err += err;
            } else if n - hits <= 5 {
                println!(
                    "collider miss : {} at quad ({fx:.1}, {fy:.1}) world ({:.1}, {:.1}, {:.1}); holes {}",
                    g.name,
                    p.x,
                    want,
                    p.z,
                    g.hole.is_some()
                );
            }
        }
    }
    let owned = colliders.iter().filter(|c| chunks.get(c.chunk).is_ok_and(|ch| ch.collider.is_some())).count();
    println!(
        "collider check: {hits}/{n} rays hit ({} terrain colliders, {owned} linked to chunks); |ray - mesh height| mean {:.3} m, max {:.3} m",
        colliders.iter().len(),
        sum_err / hits.max(1) as f32,
        max_err
    );
}

fn script(
    mut commands: Commands,
    mut run: ResMut<Run>,
    args: Res<Args>,
    time: Res<Time>,
    chunks: Query<&TerrainChunk>,
    mut cam: Single<&mut Transform, With<Camera3d>>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(after) = args.exit_after else { return };
    let now = time.elapsed_secs();
    let Some(settled) = run.settled_at else {
        if now > 300.0 {
            error!("timed out waiting for the terrain");
            exit.write(AppExit::error());
        }
        return;
    };
    if now - settled < after {
        return;
    }
    let finish = |run: &Run, exit: &mut MessageWriter<AppExit>| {
        println!("lod           : {}", lod_summary(&chunks));
        println!("{}", frame_summary(&run.frames));
        exit.write(AppExit::Success);
    };
    let Some(base) = &args.screenshot else {
        finish(&run, &mut exit);
        return;
    };
    let yaws: Vec<Option<f32>> = if args.yaws.is_empty() { vec![None] } else { args.yaws.iter().map(|y| Some(*y)).collect() };
    if run.shots_done >= yaws.len() {
        finish(&run, &mut exit);
        return;
    }
    if run.shot_pending {
        if now - settled > after + 60.0 {
            error!("screenshot never arrived");
            exit.write(AppExit::error());
        }
        return;
    }
    let i = run.shot;
    let yaw = yaws[i].map_or(run.start_yaw, f32::to_radians);
    let pitch = if yaws[i].is_some() { -0.15 } else { run.start_pitch };
    cam.translation = run.start_pos;
    cam.rotation = look_rot(yaw, pitch);
    // Let LODs, shadows, TAA history and auto exposure settle on the new view.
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
    commands.spawn(Screenshot::primary_window()).observe(save_to_disk(path)).observe(|_: On<ScreenshotCaptured>, mut run: ResMut<Run>| {
        run.shot_pending = false;
        run.shots_done += 1;
        run.shot += 1;
    });
}
