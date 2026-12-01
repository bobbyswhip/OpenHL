//! `openhl view <mesh.glb> [<part.glb>]... [--anim <anim.glb>]...` — M1 mesh/animation viewer.
//!
//! Everything is keyed by joint NAME, never by path and never by hard-coded bone
//! names, so it works for any skeleton (human or creature):
//! - The first mesh is the rig. Every named node under it gets
//!   `AnimationTargetId` = hash(name), driven by one `AnimationPlayer`.
//! - Every clip's curves are re-keyed from Bevy's path-based ids to the same
//!   name-based ids, so clips from other files play whatever their root path.
//! - Extra meshes (head, hair, robe...) are modular parts: each `SkinnedMesh`
//!   joint list is rebound to the rig's joint entities with the same name, so
//!   the rig's animated bones deform them directly (no per-frame copying).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::{
    collections::{HashMap, HashSet},
    f32::consts::FRAC_PI_2,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
#[cfg(target_arch = "wasm32")]
use bevy::diagnostic::{DiagnosticsStore, FrameTimeDiagnosticsPlugin};
use bevy::{
    animation::{AnimatedBy, AnimationTargetId},
    asset::AssetMetaCheck,
    camera::primitives::Aabb,
    gltf::GltfNode,
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    light::CascadeShadowConfigBuilder,
    mesh::skinning::SkinnedMesh,
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured, save_to_disk},
    world_serialization::WorldInstanceReady,
};
#[cfg(target_arch = "wasm32")]
use bevy::asset::io::AssetSourceBuilder;

use crate::{
    anim::{
        self,
        retarget::{bone_id, target_names},
    },
    hlmaterial,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::voice;

const USAGE: &str = "usage: openhl view <rig.glb|/Game/package> [<part.glb>]... [--anim <anim.glb>]... [--scale <f>] [--zup] \
[--materials <dir>]... [--yaw <deg>] [--pitch <deg>] [--zoom <f>] [--focus-height <0..1>] \
[--screenshot <out.png>] [--exit-after <secs>] \
[--animset <name|file.ron> [--speed-ramp] [--screenshot-every <secs>] [--shots-dir <dir>]]
  --animset    drive the rig with a data-driven state machine (assets/animsets/<name>.ron) instead of --anim clips
  --speed-ramp script ground speed through the set's blend speeds, then a jump (the model stays in place)
  --screenshot-every  timed screenshots over the demo into --shots-dir (default %LOCALAPPDATA%\\OpenHL\\scratch\\animsm); exits when done
  --materials  material JSON/texture dir (repeatable); default <glb dir>\\materials then <glb dir>\\raw
  --yaw        camera azimuth in degrees, 0 = camera on +Z (HL characters face +Z: front view), 90 = from +X; default 34
  --pitch      camera elevation in degrees (negative = from above); default -14
  --zoom       >1 moves the camera closer; --focus-height aims at that fraction of the model's height";

/// Parsed `view` arguments.
#[derive(Resource, Clone, Debug)]
pub struct ViewArgs {
    /// First = rig (its skeleton drives everything), rest = parts bound to it by joint name.
    pub meshes: Vec<PathBuf>,
    pub anims: Vec<PathBuf>,
    pub scale: f32,
    pub zup: bool,
    pub screenshot: Option<PathBuf>,
    pub exit_after: Option<f32>,
    /// Material dirs; empty = defaults next to each mesh.
    pub materials: Vec<PathBuf>,
    /// Camera yaw/pitch in degrees.
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub focus_height: Option<f32>,
    /// `--animset`: state-machine demo (see `anim::demo`).
    pub animset: Option<String>,
    pub speed_ramp: bool,
    pub screenshot_every: Option<f32>,
    pub shots_dir: Option<PathBuf>,
    /// M4c voices (native only): `openhl voice --line <id>` fires this line once the rig is ready.
    #[cfg(not(target_arch = "wasm32"))]
    pub speak_line: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    pub vo_dir: Option<PathBuf>,
}

/// Parses the arguments after `view`.
pub fn parse(mut it: impl Iterator<Item = String>) -> anyhow::Result<ViewArgs> {
    let mut a = ViewArgs {
        meshes: vec![],
        anims: vec![],
        scale: 1.0,
        zup: false,
        screenshot: None,
        exit_after: None,
        materials: vec![],
        yaw: 34.0,
        pitch: -14.0,
        zoom: 1.0,
        focus_height: None,
        animset: None,
        speed_ramp: false,
        screenshot_every: None,
        shots_dir: None,
        #[cfg(not(target_arch = "wasm32"))]
        speak_line: None,
        #[cfg(not(target_arch = "wasm32"))]
        vo_dir: None,
    };
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--anim" => a.anims.push(val("--anim")?.into()),
            "--scale" => a.scale = val("--scale")?.parse().context("--scale")?,
            "--zup" => a.zup = true,
            "--materials" => a.materials.push(val("--materials")?.into()),
            "--yaw" => a.yaw = val("--yaw")?.parse().context("--yaw")?,
            "--pitch" => a.pitch = val("--pitch")?.parse().context("--pitch")?,
            "--zoom" => a.zoom = val("--zoom")?.parse::<f32>().context("--zoom")?.max(0.01),
            "--focus-height" => a.focus_height = Some(val("--focus-height")?.parse().context("--focus-height")?),
            "--screenshot" => a.screenshot = Some(val("--screenshot")?.into()),
            "--exit-after" => a.exit_after = Some(val("--exit-after")?.parse().context("--exit-after")?),
            "--animset" => a.animset = Some(val("--animset")?),
            "--speed-ramp" => a.speed_ramp = true,
            "--screenshot-every" => {
                a.screenshot_every = Some(val("--screenshot-every")?.parse::<f32>().context("--screenshot-every")?.max(0.05))
            }
            "--shots-dir" => a.shots_dir = Some(val("--shots-dir")?.into()),
            "-h" | "--help" => { println!("{USAGE}"); std::process::exit(0) }
            s if s.starts_with("--") => bail!("unknown option {s}\n{USAGE}"),
            s => a.meshes.push(s.into()),
        }
    }
    if a.meshes.is_empty() {
        bail!("{USAGE}");
    }
    if a.animset.is_none() && (a.speed_ramp || a.screenshot_every.is_some() || a.shots_dir.is_some()) {
        bail!("--speed-ramp/--screenshot-every/--shots-dir need --animset\n{USAGE}");
    }
    if a.animset.is_some() && !a.anims.is_empty() {
        bail!("--animset and --anim are exclusive\n{USAGE}");
    }
    // A screenshot without an explicit time is taken after 3 s of playback.
    if a.screenshot.is_some() && a.exit_after.is_none() {
        a.exit_after = Some(3.0);
    }
    Ok(a)
}

/// Entry point for `openhl view ...`.
#[cfg(not(target_arch = "wasm32"))]
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    run(parse(args)?)
}

/// wasm32 (docs/design/web-client.md): where the `hlweb0://` mesh/anim asset source
/// reads from. `Http`: the dev/test path, a relative URL served by a plain static
/// server. `Fsa`: the production path, a folder the player picked
/// (`showDirectoryPicker`, a real click — see `web.rs`), read through
/// [`crate::fsa::FsaAssetReader`].
#[cfg(target_arch = "wasm32")]
pub enum WebMeshSource {
    Http(String),
    Fsa(web_sys::FileSystemDirectoryHandle),
}

/// wasm32: where the material library's index (`hlmat0://`) comes from — the same
/// two backends as [`WebMeshSource`], paired with its pre-built
/// [`hlmaterial::WasmManifest`] (HTTP: fetched; FSA: listed live from the handle,
/// see `web.rs`). Registering the source needs the `App` [`run_web`] builds, so this
/// (unlike [`WebMeshSource`]) carries the manifest through to be registered there.
#[cfg(target_arch = "wasm32")]
pub enum WebMaterialsSource {
    Http { dir: String, manifest: hlmaterial::WasmManifest },
    Fsa { dir: web_sys::FileSystemDirectoryHandle, manifest: hlmaterial::WasmManifest },
}

/// wasm32: drives the character with the data-driven animation state machine
/// (`anim` module) instead of raw `--anim` clip playback — mirrors the native
/// `--animset --speed-ramp` combination.
#[cfg(target_arch = "wasm32")]
pub struct WebAnimSet {
    pub name: String,
    pub ron_text: String,
    pub ramp: bool,
}

/// wasm32 entry point (docs/design/web-client.md): no CLI, no native file checks —
/// `args.meshes`/`args.anims` are relative file names under one registered asset
/// source (`hlweb0://`, see [`WebMeshSource`]), and the material index comes from a
/// pre-fetched or FSA-listed [`hlmaterial::WasmManifest`] instead of a directory scan
/// (the browser can't `std::fs::read_dir` either backend). Everything past
/// asset-source registration (`setup`, `bind_parts`, `build_clips`, ...) is the same
/// systems the native `run` uses.
#[cfg(target_arch = "wasm32")]
pub fn run_web(
    mut args: ViewArgs,
    mesh_source: WebMeshSource,
    materials_source: WebMaterialsSource,
    animset: Option<WebAnimSet>,
) -> anyhow::Result<()> {
    let mut app = App::new();
    match mesh_source {
        WebMeshSource::Http(root) => {
            app.register_asset_source("hlweb0", AssetSourceBuilder::platform_default(&root, None));
        }
        WebMeshSource::Fsa(handle) => {
            let reader = crate::fsa::FsaAssetReader::new(handle);
            app.register_asset_source("hlweb0", AssetSourceBuilder::new(move || Box::new(reader.clone())));
        }
    }
    let materials = match materials_source {
        WebMaterialsSource::Http { dir, manifest } => hlmaterial::register_sources_wasm(&mut app, PathBuf::from(dir), manifest),
        WebMaterialsSource::Fsa { dir, manifest } => hlmaterial::register_sources_wasm_fsa(&mut app, dir, manifest),
    };
    let asset_paths: Vec<(String, String)> =
        args.meshes.iter().chain(&args.anims).map(|f| (format!("hlweb0://{}", f.display()), stem(f))).collect();

    let animsm = match &animset {
        Some(a) => {
            args.animset = Some(a.name.clone());
            Some(anim::register_sources_wasm(&a.name, &a.ron_text, "hlweb0")?)
        }
        None => None,
    };

    app.add_plugins(
        DefaultPlugins
            .set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() })
            .set(WindowPlugin {
                primary_window: Some(Window { title: "OpenHL viewer (web)".into(), resolution: (1280u32, 720u32).into(), ..default() }),
                ..default()
            }),
    )
    .add_plugins(materials)
    .add_plugins(crate::render::RenderQualityPlugin::default())
    // Measurements (docs/design/web-client.md): frame time in the browser, logged to
    // the console every couple of seconds by `wasm_perf_log`, alongside JS heap size.
    .add_plugins(FrameTimeDiagnosticsPlugin::default())
    .add_systems(Update, wasm_perf_log);
    if let (Some(plugin), Some(a)) = (animsm, &animset) {
        app.add_plugins(plugin).add_plugins(anim::demo::AnimDemoPlugin(anim::demo::DemoConfig {
            set: a.name.clone(),
            ramp: a.ramp,
            shot_every: None,
            shots_dir: PathBuf::new(),
        }));
    }
    app.insert_resource(ClearColor(Color::srgb(0.11, 0.12, 0.14)))
        .insert_resource(GlobalAmbientLight { color: Color::srgb(0.85, 0.9, 1.0), brightness: 600.0, ..default() })
        .insert_resource(args)
        .insert_resource(PendingPaths(asset_paths))
        .init_resource::<Stage>()
        .add_systems(Startup, setup)
        .add_systems(Update, (bind_parts, build_clips, focus_model, keys, orbit_camera, hud, auto_exit).chain());
    // Bevy's wasm winit backend runs the browser's own event loop (requestAnimationFrame)
    // and this returns immediately after handing control to it, not after the app exits.
    app.run();
    Ok(())
}

/// wasm32 (docs/design/web-client.md "Measurements"): every ~2 s, frame time /
/// FPS from `FrameTimeDiagnosticsPlugin` plus the JS heap size (Chrome's
/// non-standard `performance.memory`; `None` elsewhere) to the console.
#[cfg(target_arch = "wasm32")]
fn wasm_perf_log(diagnostics: Res<DiagnosticsStore>, time: Res<Time>, mut next: Local<f32>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 2.0;
    let fps = diagnostics.get(&FrameTimeDiagnosticsPlugin::FPS).and_then(|d| d.smoothed()).unwrap_or(0.0);
    let frame_ms = diagnostics.get(&FrameTimeDiagnosticsPlugin::FRAME_TIME).and_then(|d| d.smoothed()).unwrap_or(0.0);
    let mem = js_heap_mib().map_or_else(|| "n/a".to_owned(), |m| format!("{m:.1} MiB"));
    info!("perf: {fps:.1} fps, {frame_ms:.2} ms/frame, JS heap {mem}");
}

/// Chrome-only (`performance.memory`, non-standard, not in web-sys's typed API):
/// used JS heap size in MiB.
#[cfg(target_arch = "wasm32")]
fn js_heap_mib() -> Option<f64> {
    let perf = web_sys::window()?.performance()?;
    let mem = js_sys::Reflect::get(&perf, &wasm_bindgen::JsValue::from_str("memory")).ok()?;
    if mem.is_undefined() {
        return None;
    }
    let used = js_sys::Reflect::get(&mem, &wasm_bindgen::JsValue::from_str("usedJSHeapSize")).ok()?.as_f64()?;
    Some(used / (1024.0 * 1024.0))
}

/// A glb that supplies clips: the rig file first, then each `--anim`.
struct Source {
    label: String,
    gltf: Handle<Gltf>,
}

#[derive(Resource)]
struct Sources(Vec<Source>);

/// Viewer progress and playback state.
#[derive(Resource, Default)]
struct Stage {
    /// Entity carrying the `AnimationPlayer` (the spawned scene root).
    player: Option<Entity>,
    /// Rig joint entities by name (first occurrence wins).
    bones: HashMap<String, Entity>,
    clips_built: bool,
    clip_names: Vec<String>,
    clip_handles: Vec<Handle<AnimationClip>>,
    clip_nodes: Vec<AnimationNodeIndex>,
    current: usize,
    ready_at: Option<f32>,
    focus_frames: u32,
    focused: bool,
    shot_requested: bool,
    shot_done: bool,
}

/// Scene root of the rig (the first mesh).
#[derive(Component)]
struct ModelRoot;
/// Scene root of any mesh file, rig or part (bounds are taken over all of them).
#[derive(Component)]
struct ModelPart;
/// A part whose scene has spawned but isn't bound to the rig yet.
#[derive(Component)]
struct PendingBind;
#[derive(Component)]
struct Ground;
#[derive(Component)]
struct KeyLight;
#[derive(Component)]
struct Hud;

/// Orbit camera state.
#[derive(Component)]
struct Orbit {
    focus: Vec3,
    yaw: f32,
    pitch: f32,
    dist: f32,
    /// Model radius, scales pan and zoom limits.
    radius: f32,
}

#[cfg(not(target_arch = "wasm32"))]
fn run(mut args: ViewArgs) -> anyhow::Result<()> {
    // A `/Game/...` skeletal package instead of a file: decoded from the install (with its
    // material JSONs) into the runtime cache's props dir first.
    for m in &mut args.meshes {
        let s = m.to_string_lossy().replace('\\', "/");
        if s.starts_with("/Game/") {
            *m = crate::skel_native::ensure_prop_file(&s)?;
        }
    }
    // Asset paths: meshes first, then anims (setup() relies on this order).
    let files: Vec<PathBuf> = args.meshes.iter().chain(&args.anims).cloned().collect();

    let mut app = App::new();
    // One asset source per file directory, so any path on disk is loadable without
    // allowing unapproved paths globally.
    let mut dirs: Vec<PathBuf> = vec![];
    let mut asset_paths = vec![];
    for f in &files {
        if !f.is_file() {
            bail!("not a file: {}", f.display());
        }
        let abs = std::path::absolute(f)?;
        let dir = abs.parent().context("file has no parent dir")?.to_path_buf();
        let idx = dirs.iter().position(|d| *d == dir).unwrap_or_else(|| {
            dirs.push(dir.clone());
            dirs.len() - 1
        });
        let name = abs.file_name().context("no file name")?.to_string_lossy().into_owned();
        asset_paths.push((format!("src{idx}://{name}"), stem(f)));
    }
    for (i, d) in dirs.iter().enumerate() {
        app.register_asset_source(format!("src{i}"), crate::skel_native::overlay_source(d));
    }
    // Material dirs: --materials, else <glb dir>\materials and \raw of every mesh.
    let mut mat_dirs: Vec<PathBuf> = vec![];
    let wanted = if args.materials.is_empty() {
        args.meshes
            .iter()
            .flat_map(|m| {
                let mut v = hlmaterial::default_dirs(m);
                // A native dir of the runtime cache (props, avatar assets) keeps the material
                // JSONs next to the glb (`skel_native`).
                if let (Some(rt), Some(dir)) = (crate::skel_native::rt_root(), std::path::absolute(m).ok().and_then(|p| p.parent().map(|d| d.to_path_buf())))
                    && dir.starts_with(&rt)
                    && !dir.starts_with(rt.join("skel"))
                {
                    v.push(dir);
                }
                v
            })
            .collect()
    } else {
        args.materials.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>()?
    };
    for d in wanted {
        if !d.is_dir() {
            bail!("--materials: not a directory: {}", d.display());
        }
        if !mat_dirs.contains(&d) {
            mat_dirs.push(d);
        }
    }
    let materials = hlmaterial::register_sources(&mut app, &mat_dirs);
    let animsm = match &args.animset {
        Some(set) => Some(anim::register_sources(&mut app, &[set.as_str()])?),
        None => None,
    };
    // M4c voices: `openhl voice --line <id>` (registered here, before DefaultPlugins, like the sources above).
    #[cfg(not(target_arch = "wasm32"))]
    let voice_dir = if args.speak_line.is_some() {
        let dir = match &args.vo_dir {
            Some(d) => d.clone(),
            None => voice::index::VoiceIndex::default_dir().context("--line needs a vo cache dir (pass --vo-dir or run `hlconv vo` first)")?,
        };
        voice::register_source(&mut app, &dir);
        Some(dir)
    } else {
        None
    };

    let title = format!("OpenHL viewer - {}", args.meshes[0].display());
    app.add_plugins(
        DefaultPlugins
            .set(AssetPlugin {
                meta_check: AssetMetaCheck::Never,
                ..default()
            })
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title,
                    resolution: (1280u32, 720u32).into(),
                    ..default()
                }),
                ..default()
            }),
    )
    .add_plugins((materials, crate::skin_compact::SkinCompactPlugin))
    // Studio lighting, no sky; post stack per OPENHL_QUALITY (default high).
    .add_plugins(crate::render::RenderQualityPlugin::default());
    if let (Some(plugin), Some(set)) = (animsm, &args.animset) {
        app.add_plugins(plugin).add_plugins(anim::demo::AnimDemoPlugin(anim::demo::DemoConfig {
            // The demo looks the set up by its registered name (the file stem).
            set: Path::new(set).file_stem().map_or_else(|| set.clone(), |s| s.to_string_lossy().into_owned()),
            ramp: args.speed_ramp,
            shot_every: args.screenshot_every,
            shots_dir: args.shots_dir.clone().unwrap_or_else(anim::demo::DemoConfig::default_shots_dir),
        }));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = voice_dir {
        app.add_plugins(voice::VoicePlugin(voice::VoiceSettings { dir: Some(dir), ..default() }))
            .add_systems(Update, speak_once_ready);
    }
    app.insert_resource(ClearColor(Color::srgb(0.11, 0.12, 0.14)))
    .insert_resource(GlobalAmbientLight {
        color: Color::srgb(0.85, 0.9, 1.0),
        brightness: 600.0,
        ..default()
    })
    .insert_resource(args)
    .insert_resource(PendingPaths(asset_paths))
    .init_resource::<Stage>()
    .add_systems(Startup, setup)
    .add_systems(
        Update,
        (bind_parts, build_clips, focus_model, keys, orbit_camera, hud, auto_exit).chain(),
    );
    match app.run() {
        AppExit::Success => Ok(()),
        AppExit::Error(code) => bail!("viewer exited with error code {code}"),
    }
}

#[derive(Resource)]
struct PendingPaths(Vec<(String, String)>);

fn stem(p: &Path) -> String {
    p.file_stem().map_or_else(|| "?".into(), |s| s.to_string_lossy().into_owned())
}

fn setup(
    mut commands: Commands,
    assets: Res<AssetServer>,
    args: Res<ViewArgs>,
    paths: Res<PendingPaths>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let n_meshes = args.meshes.len();
    // Clip sources: the rig file plus every --anim (parts' own clips are ignored).
    let sources = paths
        .0
        .iter()
        .enumerate()
        .filter(|(i, _)| *i == 0 || *i >= n_meshes)
        .map(|(_, (p, label))| Source {
            label: label.clone(),
            gltf: assets.load(p.clone()),
        })
        .collect::<Vec<_>>();
    commands.insert_resource(Sources(sources));

    let mut root_tf = Transform::from_scale(Vec3::splat(args.scale));
    if args.zup {
        root_tf.rotation = Quat::from_rotation_x(-FRAC_PI_2);
    }
    for (i, (path, _)) in paths.0.iter().take(n_meshes).enumerate() {
        let scene = WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path.clone())));
        let mut e = commands.spawn((ModelPart, scene, root_tf));
        if i == 0 {
            e.insert(ModelRoot).observe(on_rig_ready);
            if let Some(set) = &args.animset {
                let name = Path::new(set).file_stem().map_or_else(|| set.clone(), |s| s.to_string_lossy().into_owned());
                e.insert(anim::AnimSet::new(name));
            }
        } else {
            e.observe(|ev: On<WorldInstanceReady>, mut commands: Commands| {
                commands.entity(ev.entity).insert(PendingBind);
            });
        }
    }

    commands.spawn((
        Ground,
        Mesh3d(meshes.add(Plane3d::default().mesh().size(1.0, 1.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.32, 0.33, 0.35),
            perceptual_roughness: 0.95,
            ..default()
        })),
        Transform::from_scale(Vec3::splat(10.0)),
    ));

    // Key light with shadows, plus a soft cool fill from the other side.
    commands.spawn((
        KeyLight,
        DirectionalLight {
            illuminance: 9000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(3.0, 5.0, 4.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 2500.0,
            color: Color::srgb(0.75, 0.82, 1.0),
            ..default()
        },
        Transform::from_xyz(-4.0, 2.0, -3.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    commands.spawn((
        Camera3d::default(),
        Orbit {
            focus: Vec3::ZERO,
            yaw: args.yaw.to_radians(),
            pitch: args.pitch.to_radians().clamp(-FRAC_PI_2 + 0.02, FRAC_PI_2 - 0.02),
            dist: 5.0,
            radius: 1.0,
        },
        Transform::default(),
    ));

    commands.spawn((
        Hud,
        Text::new("loading..."),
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

/// Takes over animation for the spawned scene: one player on the scene root,
/// every named descendant targeted by bone name.
fn on_rig_ready(
    ev: On<WorldInstanceReady>,
    mut commands: Commands,
    mut stage: ResMut<Stage>,
    children: Query<&Children>,
    names: Query<&Name>,
    players: Query<(), With<AnimationPlayer>>,
) {
    let root = ev.entity;
    let mut dupes = 0;
    for e in children.iter_descendants(root) {
        if players.contains(e) {
            commands.entity(e).remove::<(AnimationPlayer, AnimationGraphHandle)>();
        }
        if let Ok(name) = names.get(e) {
            if stage.bones.contains_key(name.as_str()) {
                dupes += 1;
            } else {
                stage.bones.insert(name.as_str().to_owned(), e);
            }
            commands.entity(e).insert((bone_id(name.as_str()), AnimatedBy(root)));
        }
    }
    if dupes > 0 {
        warn!("{dupes} duplicate node names under the model; those nodes share animation tracks");
    }
    commands.entity(root).insert(AnimationPlayer::default());
    stage.player = Some(root);
    info!("rig spawned: {} named nodes", stage.bones.len());
}

/// Binds spawned parts to the rig: skinned meshes get their joint lists pointed at
/// the rig's same-named joints; rigid meshes parented to a named node are
/// re-parented to the rig's node of that name. The part's own skeleton stays inert.
fn bind_parts(
    mut commands: Commands,
    stage: Res<Stage>,
    pending: Query<Entity, With<PendingBind>>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    mut skins: Query<&mut SkinnedMesh>,
    rigid: Query<(), (With<Mesh3d>, Without<SkinnedMesh>)>,
    players: Query<(), With<AnimationPlayer>>,
) {
    if stage.player.is_none() {
        return; // rig not spawned yet
    }
    for part in &pending {
        commands.entity(part).remove::<PendingBind>();
        let (mut hit, mut miss, mut rigid_moved) = (0, 0, 0);
        for e in children.iter_descendants(part) {
            // The part never animates itself.
            if players.contains(e) {
                commands.entity(e).remove::<(AnimationPlayer, AnimationGraphHandle)>();
            }
            commands.entity(e).remove::<(AnimatedBy, AnimationTargetId)>();
            if let Ok(mut skin) = skins.get_mut(e) {
                for j in skin.joints.iter_mut() {
                    match names.get(*j).ok().and_then(|n| stage.bones.get(n.as_str())) {
                        Some(&rig_joint) => {
                            *j = rig_joint;
                            hit += 1;
                        }
                        None => miss += 1,
                    }
                }
            } else if rigid.contains(e)
                && let Ok(parent) = parents.get(e)
                && let Some(&rig_node) = names.get(parent.parent()).ok().and_then(|n| stage.bones.get(n.as_str()))
            {
                commands.entity(e).insert(ChildOf(rig_node));
                rigid_moved += 1;
            }
        }
        if miss > 0 {
            warn!("part {part}: {miss} joints have no same-named rig joint; they stay in bind pose");
        }
        info!("part {part} bound: {hit} skin joints -> rig, {rigid_moved} rigid meshes re-parented");
    }
}

/// Once every glb and the model are loaded: retarget all clips and build the graph.
fn build_clips(
    mut commands: Commands,
    mut stage: ResMut<Stage>,
    sources: Res<Sources>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    mut clips: ResMut<Assets<AnimationClip>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    time: Res<Time>,
    mut exit: MessageWriter<AppExit>,
    args: Res<ViewArgs>,
) {
    if stage.clips_built {
        return;
    }
    for s in &sources.0 {
        if server.load_state(&s.gltf).is_failed() {
            error!("failed to load {}: {:?}", s.label, server.load_state(&s.gltf));
            exit.write(AppExit::error());
            stage.clips_built = true;
            return;
        }
    }
    let Some(player) = stage.player else { return };
    if !sources.0.iter().all(|s| server.is_loaded_with_dependencies(&s.gltf)) {
        return;
    }

    let mut done: HashSet<AssetId<AnimationClip>> = HashSet::new();
    let mut names = vec![];
    let mut handles = vec![];
    for s in &sources.0 {
        let Some(gltf) = gltfs.get(&s.gltf) else { continue };
        let map = target_names(gltf, &nodes);
        let by_handle: HashMap<AssetId<AnimationClip>, &str> =
            gltf.named_animations.iter().map(|(n, h)| (h.id(), &**n)).collect();
        for (i, h) in gltf.animations.iter().enumerate() {
            if !done.insert(h.id()) {
                continue; // same file passed twice; already retargeted
            }
            let clip_name = by_handle.get(&h.id()).map_or_else(|| format!("#{i}"), |n| n.to_string());
            let label = format!("{}:{clip_name}", s.label);
            let Some(mut clip) = clips.get_mut(h) else { continue };
            let old = std::mem::take(clip.curves_mut());
            let (mut matched, mut unknown) = (0, 0);
            for (id, curves) in old {
                match map.get(&id) {
                    Some(bone) => {
                        if stage.bones.contains_key(bone) {
                            matched += 1;
                        }
                        clip.curves_mut().entry(bone_id(bone)).or_default().extend(curves);
                    }
                    None => unknown += 1,
                }
            }
            let total = clip.curves().len();
            info!("clip {label}: {:.2}s, {matched}/{total} tracks hit mesh bones, {unknown} unresolved", clip.duration());
            names.push(label);
            handles.push(h.clone());
        }
    }

    let mut graph = AnimationGraph::new();
    let root = graph.root;
    let nodes_ix: Vec<_> = handles.iter().map(|h| graph.add_clip(h.clone(), 1.0, root)).collect();
    // With --animset the state machine owns the player and its graph.
    if args.animset.is_none() {
        commands.entity(player).insert(AnimationGraphHandle(graphs.add(graph)));
    }
    if nodes_ix.is_empty() && args.animset.is_none() {
        warn!("no animation clips found; showing bind pose");
    }
    stage.clip_names = names;
    stage.clip_handles = handles;
    stage.clip_nodes = nodes_ix;
    stage.clips_built = true;
    stage.ready_at = Some(time.elapsed_secs());
}

/// Plays clip `i` from the start, looping.
fn play(stage: &mut Stage, player: &mut AnimationPlayer, i: usize) {
    if let Some(&node) = stage.clip_nodes.get(i) {
        stage.current = i;
        player.stop_all();
        player.play(node).repeat();
    }
}

/// Frames the camera on the model's world bounds a few frames after it's posed.
fn focus_model(
    mut stage: ResMut<Stage>,
    keys: Res<ButtonInput<KeyCode>>,
    roots: Query<Entity, With<ModelPart>>,
    children: Query<&Children>,
    bounds: Query<(&Aabb, &GlobalTransform), With<Mesh3d>>,
    mut cam: Single<&mut Orbit>,
    mut ground: Single<&mut Transform, With<Ground>>,
    key_light: Single<Entity, With<KeyLight>>,
    mut players: Query<&mut AnimationPlayer>,
    mut commands: Commands,
    args: Res<ViewArgs>,
) {
    if !stage.clips_built || stage.player.is_none() {
        return;
    }
    // Start the first clip as soon as the graph exists.
    if stage.focus_frames == 0
        && let Some(mut p) = stage.player.and_then(|e| players.get_mut(e).ok())
    {
        play(&mut stage, &mut p, 0);
    }
    stage.focus_frames += 1;
    if (stage.focused || stage.focus_frames < 4) && !keys.just_pressed(KeyCode::KeyF) {
        return;
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for e in roots.iter().flat_map(|r| children.iter_descendants(r)) {
        if let Ok((aabb, gt)) = bounds.get(e) {
            let (c, h) = (Vec3::from(aabb.center), Vec3::from(aabb.half_extents));
            for i in 0..8 {
                let s = Vec3::new(
                    if i & 1 == 0 { -1.0 } else { 1.0 },
                    if i & 2 == 0 { -1.0 } else { 1.0 },
                    if i & 4 == 0 { -1.0 } else { 1.0 },
                );
                let p = gt.transform_point(c + h * s);
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
    }
    if lo.x > hi.x {
        if stage.focus_frames > 600 && !stage.focused {
            warn!("model has no mesh bounds; keeping default camera");
            stage.focused = true;
        }
        return;
    }
    let center = (lo + hi) * 0.5;
    let radius = ((hi - lo).length() * 0.5).max(1e-3);
    cam.focus = match args.focus_height {
        Some(f) => Vec3::new(center.x, lo.y + (hi.y - lo.y) * f, center.z),
        None => center,
    };
    cam.radius = radius;
    cam.dist = radius * 2.6 / args.zoom;
    ground.translation = Vec3::new(center.x, lo.y, center.z);
    ground.scale = Vec3::splat(radius * 12.0);
    commands.entity(*key_light).insert(
        CascadeShadowConfigBuilder {
            num_cascades: 1,
            minimum_distance: radius * 0.05,
            maximum_distance: radius * 12.0,
            ..default()
        }
        .build(),
    );
    info!("focus: center {center:?}, radius {radius:.3}");
    stage.focused = true;
}

/// Space = next clip, 1-9 = pick clip.
fn keys(input: Res<ButtonInput<KeyCode>>, mut stage: ResMut<Stage>, mut players: Query<&mut AnimationPlayer>) {
    let n = stage.clip_nodes.len();
    let Some(mut player) = stage.player.and_then(|e| players.get_mut(e).ok()) else { return };
    if n == 0 {
        return;
    }
    const DIGITS: [KeyCode; 9] = [
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
    ];
    let pick = if input.just_pressed(KeyCode::Space) {
        Some((stage.current + 1) % n)
    } else {
        DIGITS.iter().position(|k| input.just_pressed(*k)).filter(|&i| i < n)
    };
    if let Some(i) = pick {
        play(&mut stage, &mut player, i);
    }
}

/// Left drag = orbit, right/middle drag = pan, wheel = zoom.
fn orbit_camera(
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    cam: Single<(&mut Orbit, &mut Transform)>,
    args: Res<ViewArgs>,
) {
    let (mut o, mut tf) = cam.into_inner();
    // Scripted screenshots keep the requested framing whatever the mouse does.
    let input = args.screenshot.is_none() && args.screenshot_every.is_none();
    let d = motion.delta;
    if input && buttons.pressed(MouseButton::Left) {
        o.yaw -= d.x * 0.006;
        o.pitch = (o.pitch - d.y * 0.006).clamp(-FRAC_PI_2 + 0.02, FRAC_PI_2 - 0.02);
    } else if input && (buttons.pressed(MouseButton::Right) || buttons.pressed(MouseButton::Middle)) {
        let k = o.dist * 0.0015;
        let (right, up) = (tf.right(), tf.up());
        o.focus += (-d.x * k) * right + (d.y * k) * up;
    }
    let lines = match scroll.unit {
        _ if !input => 0.0,
        MouseScrollUnit::Line => scroll.delta.y,
        MouseScrollUnit::Pixel => scroll.delta.y / 40.0,
    };
    if lines != 0.0 {
        let r = o.radius;
        o.dist = (o.dist * 0.88f32.powf(lines)).clamp(r * 0.05, r * 50.0);
    }
    let rot = Quat::from_euler(EulerRot::YXZ, o.yaw, o.pitch, 0.0);
    *tf = Transform::from_translation(o.focus + rot * Vec3::new(0.0, 0.0, o.dist)).looking_at(o.focus, Vec3::Y);
}

fn hud(
    stage: Res<Stage>,
    players: Query<&AnimationPlayer>,
    clips: Res<Assets<AnimationClip>>,
    mut text: Single<&mut Text, With<Hud>>,
    args: Res<ViewArgs>,
) {
    let mut s = String::new();
    if !stage.clips_built {
        s.push_str("loading...");
    } else if let Some(set) = &args.animset {
        s = format!("animset {set} (state machine)");
    } else if stage.clip_nodes.is_empty() {
        s.push_str("no clips (bind pose)");
    } else {
        let i = stage.current;
        let t = stage
            .player
            .and_then(|e| players.get(e).ok())
            .and_then(|p| p.animation(stage.clip_nodes[i]))
            .map_or(0.0, |a| a.seek_time());
        let dur = clips.get(&stage.clip_handles[i]).map_or(0.0, |c| c.duration());
        s = format!(
            "[{}/{}] {}  {t:6.2} / {dur:.2}s",
            i + 1,
            stage.clip_nodes.len(),
            stage.clip_names[i]
        );
    }
    s.push_str("\nSpace next clip | 1-9 pick | LMB orbit | RMB pan | wheel zoom | F refocus");
    if text.0 != s {
        text.0 = s;
    }
}

/// `--exit-after` / `--screenshot`: counts from when playback starts.
fn auto_exit(
    mut commands: Commands,
    mut stage: ResMut<Stage>,
    args: Res<ViewArgs>,
    time: Res<Time>,
    progress: Res<hlmaterial::Progress>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(after) = args.exit_after else { return };
    let now = time.elapsed_secs();
    let Some(ready) = stage.ready_at else {
        if now > after + 60.0 {
            error!("timed out waiting for the model to load");
            exit.write(AppExit::error());
        }
        return;
    };
    // Textures bake in the background; count from when the last one landed.
    if progress.pending > 0 && now - ready < after + 120.0 {
        return;
    }
    let ready = ready.max(progress.last_change);
    if now - ready < after {
        return;
    }
    match &args.screenshot {
        None => {
            exit.write(AppExit::Success);
        }
        Some(path) if !stage.shot_requested => {
            stage.shot_requested = true;
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(dir);
            }
            commands
                .spawn(Screenshot::primary_window())
                .observe(save_to_disk(path.clone()))
                .observe(|_: On<ScreenshotCaptured>, mut stage: ResMut<Stage>| stage.shot_done = true);
        }
        Some(_) if stage.shot_done => {
            exit.write(AppExit::Success);
        }
        Some(_) => {
            if now - ready > after + 10.0 {
                error!("screenshot never arrived");
                exit.write(AppExit::error());
            }
        }
    }
}

/// M4c voices: fires `--speak-line` once the model root has an attached `AnimSm` (the animset's rig +
/// graph are ready — see `anim::runtime::attach`), exactly once.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Component)]
struct SpokenOnce;

/// Rig root that has finished attaching an animset and hasn't spoken yet.
#[cfg(not(target_arch = "wasm32"))]
type ReadyUnspokenRoot = (With<ModelRoot>, With<anim::AnimSm>, Without<SpokenOnce>);

#[cfg(not(target_arch = "wasm32"))]
fn speak_once_ready(
    mut commands: Commands,
    args: Res<ViewArgs>,
    roots: Query<Entity, ReadyUnspokenRoot>,
    mut speak: MessageWriter<voice::Speak>,
) {
    let Some(line_id) = &args.speak_line else { return };
    for e in &roots {
        info!("voice: speaking {line_id} on {e:?}");
        speak.write(voice::Speak { speaker: e, line_id: line_id.clone(), occluded: false });
        commands.entity(e).insert(SpokenOnce);
    }
}

/// `openhl voice --line <id> [--character <file>] [<view flags>...]`: wraps the `view` viewer with
/// `--animset biped` and fires the line once the rig is ready — the same window/orbit/screenshot
/// controls as `view` apply, so `--screenshot`/`--exit-after`/`--zoom`/`--focus-height` all work for
/// grabbing mouth-open vs. mouth-closed frames (M4c "Verify").
#[cfg(not(target_arch = "wasm32"))]
pub fn voice_main(mut it: impl Iterator<Item = String>) -> anyhow::Result<()> {
    /// HL's full-body student (the preview mesh of the character creator).
    const DEFAULT_RIG: &str = "/Game/RiggedObjects/Characters/SK_Biped_M";
    const VOICE_USAGE: &str = "usage: openhl voice --line <line id> [--character <rig.glb>] [--vo-dir <dir>] [<view flags>...]
  --line        LineID to speak (e.g. abrahamronen_10668) — see vo_index.json
  --character   rig glb (default: HL's SK_Biped_M student, decoded from the install)
  --vo-dir      hlconv vo output dir (default: %LOCALAPPDATA%\\OpenHL\\cache\\<build>\\vo)
  any other `openhl view` flag (--zoom, --focus-height, --screenshot, --exit-after, ...) passes through";
    let mut line: Option<String> = None;
    let mut character: Option<PathBuf> = None;
    let mut vo_dir: Option<PathBuf> = None;
    let mut rest: Vec<String> = vec![];
    while let Some(a) = it.next() {
        match a.as_str() {
            "--line" => line = Some(it.next().with_context(|| format!("--line needs a value\n{VOICE_USAGE}"))?),
            "--character" => character = Some(it.next().with_context(|| format!("--character needs a value\n{VOICE_USAGE}"))?.into()),
            "--vo-dir" => vo_dir = Some(it.next().with_context(|| format!("--vo-dir needs a value\n{VOICE_USAGE}"))?.into()),
            "-h" | "--help" => { println!("{VOICE_USAGE}"); std::process::exit(0) }
            other => rest.push(other.to_owned()),
        }
    }
    let line = line.with_context(|| format!("--line is required\n{VOICE_USAGE}"))?;
    let character = match character {
        Some(c) => c,
        // HL's student preview body, decoded from the install (with its materials) into the
        // runtime cache's props dir on first use.
        None => crate::skel_native::ensure_prop_file(DEFAULT_RIG).with_context(|| format!("no --character given and the default rig {DEFAULT_RIG} could not be decoded\n{VOICE_USAGE}"))?,
    };
    let mut argv = vec![character.to_string_lossy().into_owned(), "--animset".into(), "biped".into()];
    argv.extend(rest);
    let mut args = parse(argv.into_iter())?;
    args.speak_line = Some(line);
    args.vo_dir = vo_dir;
    run(args)
}
