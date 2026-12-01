//! Dev-only cinematic camera paths and frame capture (trailer footage). Never part of normal play:
//! everything here is inert unless a `--bot` script runs a `cine` step.
//!
//! **Path file** (`cine <file>` bot step, or `OPENHL_CINE=<file>` with a bare `cine` step), one key
//! per line, `#` comments:
//!
//! ```text
//! <t>  me    <dist> <yaw°> <pitch°> [lift m]      # around the local player; yaw 0 = in front of
//!                                                 #   its (smoothed) heading, 180 = behind
//! <t>  at    <x> <y> <z>  <lx> <ly> <lz>          # camera at a world point, looking at another
//! <t>  atme  <x> <y> <z>  [lift m]                # camera at a world point, looking at the player
//! <t>  orbit <cx> <cy> <cz> <dist> <yaw°> <pitch°> # around a world point; yaw 0 = its +Z side
//! <t>  pinme <ahead> <side> <up> [lift m]          # camera parked relative to where the player
//!                                                 #   was when the shot began (ahead along its
//!                                                 #   heading, side = right), looking at the player
//! cut                                             # the next key starts a new shot (no blend)
//! end <t>                                         # the path (and the capture) stops here
//! ```
//! Any key may end in `fov=<deg>` (vertical; default 50). Between the keys of one shot the camera
//! position and look point follow a time-parametrised Catmull-Rom spline (each key is resolved
//! every frame, so `me` / `atme` keys follow the moving player), the FOV is eased linearly.
//!
//! **Capture** (`OPENHL_CAPTURE_DIR=<dir>`): while a path runs, every rendered frame is saved as
//! `<dir>/<path file stem>/f<frame:05>_<µs since start:010>.png`. Frames are read back with
//! Bevy's `Screenshot` and written by a pool of threads, so the game keeps running in real time
//! (the server and the remote players are on wall-clock time; a fixed timestep would desync
//! them). The compositor resamples the timestamped frames to a constant frame rate. When the
//! writer queue is full, a frame is dropped and counted rather than stalling the game.
//! `OPENHL_CINE_EXIT=1` exits the client once the last frame is on disk.
//! `OPENHL_CAPTURE_FORMAT=ppm` writes uncompressed binary PPMs (`.ppm`, same names) instead of
//! PNGs: no deflate on the writer threads, so they stop competing with the game for CPU
//! (trailer v1: PNG writing held a 4-client flight take at 22-35 fps with 11-82 ms frames).
//!
//! Alongside the frames, `<dir>/<stem>/poses.csv` logs every frame's camera position and look
//! point, the local player's position and every remote player's avatar position (world m), so a
//! take's smoothness can be checked frame by frame (camera and subject deltas against each frame's
//! dt), not by eye.
//!
//! `me` / `pinme` / `atme` keys follow the body's **current** `Transform`, plus its network-
//! correction offset, as the play camera does. Until the trailer v2 fix they read the body's
//! `GlobalTransform`, which is only propagated after this system runs, so the camera trailed
//! the rider by one frame. At 20 m/s and 11-82 ms frames, that was 0.2-1.6 m of on-screen
//! judder that changed every frame.
//!
//! The play camera renders into an offscreen image while capturing (`OPENHL_CAPTURE_SIZE=<w>x<h>`,
//! default 1920x1080), so frames stay correct whatever happens to the window (minimised,
//! covered, any size); the render look, volumetrics and texture streaming treat that image like
//! the window ([`is_capture_target`]).
//!
//! While a path runs the UI is hidden (every root UI node), unless `OPENHL_CINE_UI=1` (all UI) or
//! `OPENHL_CINE_UI=trade` (only the trade screen). Either way the capture camera is then marked the default UI
//! camera, so the kept UI is drawn into the captured frames (it used to stay on the window).
//!
//! Dev-only trailer switches (off unless set): `OPENHL_CINE_TRACK_VISUAL=1` makes `me` / `atme` / `pinme` keys aim
//! at the local player's rendered character (its `PlayerVisual` root) instead of the physics body, which a broom
//! rider sits well below; `OPENHL_AUDIO_CAPTURE=1` (`audio::out`) writes the game's own mix for each captured path
//! to `<stem>/audio.wav`. `poses.csv` also logs the visual's root (`vis_*`) and the vertical FOV.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
};

use bevy::{
    camera::{ImageRenderTarget, RenderTarget},
    prelude::*,
    render::{
        render_resource::{TextureFormat, TextureUsages},
        view::screenshot::{Screenshot, ScreenshotCaptured},
    },
    transform::TransformSystems,
    window::WindowRef,
};

use crate::camera::{LocalPlayer, OrbitCam};

/// Writer threads and queue depth (frames held in memory while PNGs are written).
const WRITERS: usize = 8;
const QUEUE: usize = 48;
const DEFAULT_FOV_DEG: f32 = 50.0;
/// Heading smoothing for `me` keys (s): a bot's instant turns become a camera swing.
const HEADING_HALF_LIFE: f32 = 0.45;

#[derive(Clone, Debug, PartialEq)]
enum KeyKind {
    Me { dist: f32, yaw: f32, pitch: f32, lift: f32 },
    At { pos: Vec3, look: Vec3 },
    AtMe { pos: Vec3, lift: f32 },
    Orbit { center: Vec3, dist: f32, yaw: f32, pitch: f32 },
    PinMe { offset: Vec3, lift: f32 },
}

#[derive(Clone, Debug, PartialEq)]
struct Key {
    t: f32,
    kind: KeyKind,
    fov: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CinePath {
    name: String,
    /// Shots: keys between `cut`s, in time order.
    shots: Vec<Vec<Key>>,
    end: f32,
}

/// Parses a path file's text (see the module docs).
pub fn parse(name: &str, text: &str) -> anyhow::Result<CinePath> {
    use anyhow::{Context, bail};
    let mut shots: Vec<Vec<Key>> = vec![vec![]];
    let mut end = None;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut fov = DEFAULT_FOV_DEG;
        let mut w = vec![];
        for word in line.split_whitespace() {
            if let Some(v) = word.strip_prefix("fov=") {
                fov = v.parse().with_context(|| format!("{name}:{}: bad fov", n + 1))?;
            } else {
                w.push(word);
            }
        }
        if w.is_empty() {
            continue;
        }
        if w[0] == "cut" {
            if !shots.last().is_some_and(|s| s.is_empty()) {
                shots.push(vec![]);
            }
            continue;
        }
        let num = |i: usize| -> anyhow::Result<f32> { w.get(i).and_then(|s| s.parse::<f32>().ok()).with_context(|| format!("{name}:{}: `{line}`: number {i} missing or bad", n + 1)) };
        let opt = |i: usize, d: f32| -> anyhow::Result<f32> { if w.len() > i { num(i) } else { Ok(d) } };
        if w[0] == "end" {
            end = Some(num(1)?);
            continue;
        }
        let t = num(0)?;
        let kind = match w.get(1).copied() {
            Some("me") => KeyKind::Me { dist: num(2)?, yaw: num(3)?.to_radians(), pitch: num(4)?.to_radians(), lift: opt(5, 0.3)? },
            Some("at") => KeyKind::At { pos: Vec3::new(num(2)?, num(3)?, num(4)?), look: Vec3::new(num(5)?, num(6)?, num(7)?) },
            Some("atme") => KeyKind::AtMe { pos: Vec3::new(num(2)?, num(3)?, num(4)?), lift: opt(5, 0.3)? },
            Some("pinme") => KeyKind::PinMe { offset: Vec3::new(num(3)?, num(4)?, -num(2)?), lift: opt(5, 0.3)? },
            Some("orbit") => KeyKind::Orbit { center: Vec3::new(num(2)?, num(3)?, num(4)?), dist: num(5)?, yaw: num(6)?.to_radians(), pitch: num(7)?.to_radians() },
            other => bail!("{name}:{}: unknown key kind {other:?} (me | at | atme | orbit, or cut / end)", n + 1),
        };
        let shot = shots.last_mut().unwrap();
        if shot.last().is_some_and(|k| k.t >= t) {
            bail!("{name}:{}: key times must increase", n + 1);
        }
        shot.push(Key { t, kind, fov: fov.to_radians() });
    }
    shots.retain(|s| !s.is_empty());
    if shots.is_empty() {
        bail!("{name}: no keys");
    }
    let last = shots.last().and_then(|s| s.last()).map_or(0.0, |k| k.t);
    Ok(CinePath { name: name.to_owned(), shots, end: end.unwrap_or(last).max(last) })
}

/// What the keys resolve against this frame.
struct Ctx {
    me: Vec3,
    heading: f32,
    /// The player's position and heading when the current shot began (`pinme`).
    anchor: (Vec3, f32),
}

impl Key {
    /// (camera position, look point).
    fn resolve(&self, c: &Ctx) -> (Vec3, Vec3) {
        match self.kind {
            KeyKind::Me { dist, yaw, pitch, lift } => {
                let look = c.me + Vec3::Y * lift;
                let front = Quat::from_rotation_y(c.heading) * Vec3::NEG_Z;
                (crate::camframe::camera_at(look, front, dist, yaw, pitch), look)
            }
            KeyKind::At { pos, look } => (pos, look),
            KeyKind::AtMe { pos, lift } => (pos, c.me + Vec3::Y * lift),
            KeyKind::Orbit { center, dist, yaw, pitch } => (crate::camframe::camera_at(center, Vec3::Z, dist, yaw, pitch), center),
            KeyKind::PinMe { offset, lift } => (c.anchor.0 + Quat::from_rotation_y(c.anchor.1) * offset, c.me + Vec3::Y * lift),
        }
    }
}

/// Cubic Hermite through `p` at times `t` (Catmull-Rom tangents from the neighbours' times),
/// evaluated at `at` within segment `i` (t[i] <= at <= t[i+1]).
fn hermite(p: &[Vec3], t: &[f32], i: usize, at: f32) -> Vec3 {
    let n = p.len();
    let tangent = |k: usize| -> Vec3 {
        let (a, b) = (k.saturating_sub(1), (k + 1).min(n - 1));
        if a == b { Vec3::ZERO } else { (p[b] - p[a]) / (t[b] - t[a]) }
    };
    let h = t[i + 1] - t[i];
    let s = ((at - t[i]) / h).clamp(0.0, 1.0);
    let (s2, s3) = (s * s, s * s * s);
    let (h00, h10, h01, h11) = (2.0 * s3 - 3.0 * s2 + 1.0, s3 - 2.0 * s2 + s, -2.0 * s3 + 3.0 * s2, s3 - s2);
    p[i] * h00 + tangent(i) * (h10 * h) + p[i + 1] * h01 + tangent(i + 1) * (h11 * h)
}

impl CinePath {
    /// The shot running at `t`, and (position, look point, vertical FOV).
    fn sample(&self, t: f32, c: &Ctx) -> (usize, Vec3, Vec3, f32) {
        let si = self.shots.iter().rposition(|s| s[0].t <= t).unwrap_or(0);
        let keys = &self.shots[si];
        let resolved: Vec<(Vec3, Vec3)> = keys.iter().map(|k| k.resolve(c)).collect();
        if keys.len() == 1 || t <= keys[0].t {
            return (si, resolved[0].0, resolved[0].1, keys[0].fov);
        }
        let Some(i) = keys.windows(2).position(|w| t < w[1].t) else {
            let l = keys.len() - 1;
            return (si, resolved[l].0, resolved[l].1, keys[l].fov);
        };
        let times: Vec<f32> = keys.iter().map(|k| k.t).collect();
        let pos: Vec<Vec3> = resolved.iter().map(|r| r.0).collect();
        let look: Vec<Vec3> = resolved.iter().map(|r| r.1).collect();
        let s = ((t - keys[i].t) / (keys[i + 1].t - keys[i].t)).clamp(0.0, 1.0);
        let fov = keys[i].fov + (keys[i + 1].fov - keys[i].fov) * (s * s * (3.0 - 2.0 * s));
        (si, hermite(&pos, &times, i, t), hermite(&look, &times, i, t), fov)
    }
}

/// The offscreen image the play camera renders into while capturing.
static CAPTURE_TARGET: Mutex<Option<AssetId<Image>>> = Mutex::new(None);

/// Is `rt` the capture image (or shot.rs's capture canvas, a minimised background window's
/// stand-in)? Such a camera is the play camera, not a minimap/thumbnail image camera: it keeps the
/// full render look and drives texture streaming.
pub fn is_capture_target(rt: Option<&RenderTarget>) -> bool {
    match rt {
        Some(RenderTarget::Image(i)) => CAPTURE_TARGET.lock().ok().and_then(|g| *g).is_some_and(|id| id == i.handle.id()) || crate::shot::is_canvas(i.handle.id()),
        _ => false,
    }
}

fn capture_size() -> UVec2 {
    std::env::var("OPENHL_CAPTURE_SIZE")
        .ok()
        .and_then(|v| v.split_once(['x', 'X']).and_then(|(w, h)| Some(UVec2::new(w.trim().parse().ok()?, h.trim().parse().ok()?))))
        .unwrap_or(UVec2::new(1920, 1080))
}

/// A `cine` bot step: `Some(file)` loads that path, `None` uses `OPENHL_CINE`.
#[derive(Resource, Default)]
pub struct CineRequest(pub Vec<Option<String>>);

struct Writer {
    tx: Option<SyncSender<(PathBuf, Image)>>,
    threads: Vec<std::thread::JoinHandle<()>>,
    dir: PathBuf,
    written: Arc<AtomicU64>,
    /// `poses.csv` (see the module docs).
    poses: Option<std::io::BufWriter<std::fs::File>>,
    dropped: u64,
    requested: u64,
}

#[derive(Resource, Default)]
pub(crate) struct Cine {
    path: Option<CinePath>,
    start: f32,
    heading: Option<f32>,
    shot: usize,
    frame: u64,
    writer: Option<Writer>,
    /// Set by the thread that joins the writers once the last frame is on disk.
    finished: Option<Arc<AtomicBool>>,
    /// `pinme`: the player's pose when the current shot began.
    anchor: (Vec3, f32),
    anchor_shot: Option<usize>,
    /// The offscreen capture image (while capturing).
    target: Option<Handle<Image>>,
}

/// A capture screenshot in flight: where its PNG goes.
#[derive(Component)]
struct CineFrame(PathBuf);

pub struct CinePlugin;

impl Plugin for CinePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CineRequest>()
            .init_resource::<Cine>()
            .add_observer(on_frame)
            .add_systems(Update, (start, finish))
            .add_systems(PostUpdate, (drive.after(crate::camera::follow).after(crate::camframe::apply_frame).before(TransformSystems::Propagate), hide_ui));
    }
}

fn start(
    mut req: ResMut<CineRequest>,
    mut cine: ResMut<Cine>,
    real: Res<Time<Real>>,
    mut images: ResMut<Assets<Image>>,
    cams: Query<Entity, With<OrbitCam>>,
    mut commands: Commands,
) {
    for r in std::mem::take(&mut req.0) {
        let Some(file) = r.or_else(|| std::env::var("OPENHL_CINE").ok()) else {
            warn!("cine: no path file (`cine <file>` or OPENHL_CINE)");
            continue;
        };
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) => {
                error!("cine: cannot read {file}: {e}");
                continue;
            }
        };
        let stem = std::path::Path::new(&file).file_stem().and_then(|s| s.to_str()).unwrap_or("cine").to_owned();
        let path = match parse(&stem, &text) {
            Ok(p) => p,
            Err(e) => {
                error!("cine: {e:#}");
                continue;
            }
        };
        if cine.writer.is_some() {
            warn!("cine: a capture is still running; the new path replaces it");
            close_writer(&mut cine);
        }
        info!("cine: {stem}: {} shot(s), {:.2} s", path.shots.len(), path.end);
        cine.writer = std::env::var_os("OPENHL_CAPTURE_DIR").map(|d| open_writer(PathBuf::from(d).join(&stem)));
        // trailer2 (dev, `OPENHL_AUDIO_CAPTURE=1`): the game's own mix for this path, aligned to its t=0.
        if let Some(w) = cine.writer.as_ref() {
            crate::audio::out::set_cine_capture(Some((w.dir.clone(), std::time::Instant::now())));
        }
        if cine.writer.is_some() && cine.target.is_none() {
            let size = capture_size();
            let mut img = Image::new_target_texture(size.x, size.y, TextureFormat::Rgba8UnormSrgb, None);
            img.asset_usage = bevy::asset::RenderAssetUsages::default();
            img.texture_descriptor.usage |= TextureUsages::COPY_SRC;
            let handle = images.add(img);
            if let Ok(mut g) = CAPTURE_TARGET.lock() {
                *g = Some(handle.id());
            }
            for cam in &cams {
                commands.entity(cam).insert(RenderTarget::Image(ImageRenderTarget { handle: handle.clone(), scale_factor: 1.0 }));
                // With `OPENHL_CINE_UI`, the UI must draw into the capture image too: Bevy's default UI camera is
                // the highest-order *window* camera, and the play camera no longer targets the window.
                if cine_ui_mode() != CineUi::Hidden {
                    commands.entity(cam).insert(bevy::ui::IsDefaultUiCamera);
                }
            }
            info!("cine: the play camera renders offscreen at {}x{} while capturing", size.x, size.y);
            cine.target = Some(handle);
        }
        cine.path = Some(path);
        cine.start = real.elapsed_secs();
        cine.heading = None;
        cine.shot = usize::MAX;
        cine.frame = 0;
        cine.anchor_shot = None;
    }
}

fn open_writer(dir: PathBuf) -> Writer {
    if let Err(e) = std::fs::create_dir_all(&dir) {
        error!("cine: cannot create {}: {e}", dir.display());
    }
    let (tx, rx) = sync_channel::<(PathBuf, Image)>(QUEUE);
    let rx: Arc<Mutex<Receiver<(PathBuf, Image)>>> = Arc::new(Mutex::new(rx));
    let written = Arc::new(AtomicU64::new(0));
    let threads = (0..WRITERS)
        .map(|i| {
            let rx = rx.clone();
            let written = written.clone();
            std::thread::Builder::new()
                .name(format!("cine-writer-{i}"))
                .spawn(move || {
                    loop {
                        let job = rx.lock().ok().and_then(|r| r.recv().ok());
                        let Some((path, image)) = job else { break };
                        match image.try_into_dynamic() {
                            Ok(img) => match {
                                let rgb = img.to_rgb8();
                                if path.extension().is_some_and(|e| e == "ppm") { write_ppm(rgb.width(), rgb.height(), rgb.as_raw(), &path) } else { rgb.save(&path).map_err(std::io::Error::other) }
                            } {
                                Ok(()) => {
                                    written.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(e) => error!("cine: cannot write {}: {e}", path.display()),
                            },
                            Err(e) => error!("cine: frame format not understood: {e}"),
                        }
                    }
                })
                .expect("cine writer thread")
        })
        .collect();
    info!("cine: capturing to {}", dir.display());
    let poses = std::fs::File::create(dir.join("poses.csv")).ok().map(|f| {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(f);
        let _ = writeln!(w, "frame,t_us,cam_x,cam_y,cam_z,look_x,look_y,look_z,me_x,me_y,me_z,vis_x,vis_y,vis_z,fov_deg,remotes(id x y z)...");
        w
    });
    Writer { tx: Some(tx), threads, dir, written, poses, dropped: 0, requested: 0 }
}

/// Stops taking frames; a thread joins the writers and flags `finished` once all are on disk.
fn close_writer(cine: &mut Cine) {
    let Some(mut w) = cine.writer.take() else { return };
    crate::audio::out::set_cine_capture(None);
    w.tx = None;
    let done = Arc::new(AtomicBool::new(false));
    cine.finished = Some(done.clone());
    let (requested, dropped, dir, written) = (w.requested, w.dropped, w.dir.clone(), w.written.clone());
    let threads = std::mem::take(&mut w.threads);
    std::thread::spawn(move || {
        for t in threads {
            let _ = t.join();
        }
        info!("cine: capture finished: {} frames written to {} ({requested} requested, {dropped} dropped at the queue)", written.load(Ordering::Relaxed), dir.display());
        done.store(true, Ordering::Release);
    });
}

fn finish(mut cine: ResMut<Cine>, mut exit: MessageWriter<AppExit>, cams: Query<Entity, With<OrbitCam>>, mut commands: Commands) {
    if cine.path.is_none() && cine.writer.is_none() && cine.target.take().is_some() {
        // Back to the window once the path is over.
        for cam in &cams {
            commands.entity(cam).insert(RenderTarget::Window(WindowRef::Primary));
            if cine_ui_mode() != CineUi::Hidden {
                commands.entity(cam).remove::<bevy::ui::IsDefaultUiCamera>();
            }
        }
        if let Ok(mut g) = CAPTURE_TARGET.lock() {
            *g = None;
        }
    }
    if cine.finished.as_ref().is_some_and(|f| f.load(Ordering::Acquire)) {
        cine.finished = None;
        if std::env::var("OPENHL_CINE_EXIT").is_ok_and(|v| v == "1") {
            info!("cine: OPENHL_CINE_EXIT=1: exiting");
            exit.write(AppExit::Success);
        }
    }
}

/// (`pub(crate)`: spell camera shakes are added after a path places the camera, `spellvfx::present`.)
pub(crate) fn drive(
    mut cine: ResMut<Cine>,
    real: Res<Time<Real>>,
    me: Query<(&Transform, &shared::PlayerInput, Option<&crate::camera::PivotOffset>), (With<LocalPlayer>, Without<OrbitCam>)>,
    mut cam: Query<(&mut Transform, &mut Projection), With<OrbitCam>>,
    remotes: Query<(Entity, &Transform), (With<crate::net::avatar::RemoteAvatar>, Without<OrbitCam>, Without<LocalPlayer>)>,
    visuals: Query<&Transform, (With<crate::play::PlayerVisual>, Without<LocalPlayer>, Without<OrbitCam>, Without<crate::net::avatar::RemoteAvatar>)>,
    bodies: Query<&Children, With<LocalPlayer>>,
    mut commands: Commands,
) {
    let Some(path) = cine.path.clone() else { return };
    let t = real.elapsed_secs() - cine.start;
    if t > path.end {
        info!("cine: {} done after {:.2} s, {} frames", path.name, t, cine.frame);
        cine.path = None;
        close_writer(&mut cine);
        return;
    }
    // This frame's body (and its decaying correction offset, as the play camera's pivot), not the
    // stale `GlobalTransform`: see the module docs.
    let (me_pos, input_yaw) = me.single().map_or((Vec3::ZERO, 0.0), |(t, i, o)| (t.translation + o.map_or(Vec3::ZERO, |o| o.0), i.yaw));
    // The rendered character's root (feet), this frame: the body's `PlayerVisual` child placed by the body's current
    // transform. Its local offset carries the broom seat, attitude and the decaying correction (`net::VisualOffset`).
    let vis_pos = me.single().ok().and_then(|(body, _, _)| {
        let kids = bodies.single().ok()?;
        kids.iter().find_map(|c| visuals.get(c).ok()).map(|v| body.transform_point(v.translation))
    });
    // trailer2 (dev, `OPENHL_CINE_TRACK_VISUAL=1`): `me` / `atme` / `pinme` keys aim at the rendered character instead of
    // the physics body (mounted on a broom the rider sits well below the body, and was cut off at the frame edge).
    let me_pos = if track_visual() { vis_pos.unwrap_or(me_pos) } else { me_pos };
    // Wrap-aware exponential smoothing of the heading; snapped on every cut.
    let shot_now = path.shots.iter().rposition(|s| s[0].t <= t).unwrap_or(0);
    let heading = match cine.heading {
        Some(h) if shot_now == cine.shot => {
            let d = (input_yaw - h + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            h + d * (1.0 - 0.5f32.powf(real.delta_secs() / HEADING_HALF_LIFE))
        }
        _ => input_yaw,
    };
    cine.heading = Some(heading);
    if shot_now != cine.shot {
        info!("cine: {} shot {} at {:.2} s", path.name, shot_now, t);
        cine.shot = shot_now;
    }
    if cine.anchor_shot != Some(shot_now) {
        cine.anchor_shot = Some(shot_now);
        cine.anchor = (me_pos, input_yaw);
    }
    let (_, pos, look, fov) = path.sample(t, &Ctx { me: me_pos, heading, anchor: cine.anchor });
    if let Ok((mut tf, mut proj)) = cam.single_mut() {
        *tf = Transform::from_translation(pos).looking_at(look, Vec3::Y);
        if let Projection::Perspective(p) = proj.as_mut() {
            p.fov = fov;
        }
    }
    let frame = cine.frame;
    cine.frame += 1;
    let target = cine.target.clone();
    if let Some(w) = cine.writer.as_mut() {
        w.requested += 1;
        if let Some(csv) = w.poses.as_mut() {
            use std::io::Write;
            let vis = vis_pos.unwrap_or(me_pos);
            let mut line = format!(
                "{frame},{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.3}",
                (t.max(0.0) * 1e6) as u64,
                pos.x,
                pos.y,
                pos.z,
                look.x,
                look.y,
                look.z,
                me_pos.x,
                me_pos.y,
                me_pos.z,
                vis.x,
                vis.y,
                vis.z,
                fov.to_degrees()
            );
            let mut rs: Vec<(Entity, Vec3)> = remotes.iter().map(|(e, t)| (e, t.translation)).collect();
            rs.sort_by_key(|r| r.0.to_bits());
            for (e, p) in rs {
                line.push_str(&format!(",{},{:.4},{:.4},{:.4}", e.index(), p.x, p.y, p.z));
            }
            let _ = writeln!(csv, "{line}");
        }
        let file = w.dir.join(format!("f{frame:05}_{:010}.{}", (t.max(0.0) * 1e6) as u64, if ppm() { "ppm" } else { "png" }));
        let shot = match &target {
            Some(h) => Screenshot::image(h.clone()),
            None => Screenshot::primary_window(),
        };
        commands.spawn((shot, CineFrame(file)));
    }
}

/// `OPENHL_CAPTURE_FORMAT=ppm`: uncompressed frames (see the module docs).
fn ppm() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CAPTURE_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("ppm")))
}

/// A binary PPM (P6) of 8-bit RGB rows.
fn write_ppm(w: u32, h: u32, rgb: &[u8], path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
    write!(f, "P6
{w} {h}
255
")?;
    f.write_all(rgb)?;
    f.flush()
}

fn on_frame(ev: On<ScreenshotCaptured>, frames: Query<&CineFrame>, mut cine: ResMut<Cine>) {
    let Ok(CineFrame(file)) = frames.get(ev.entity) else { return };
    // A frame captured after the path ended still has its writer, unless a new path replaced it.
    let Some(w) = cine.writer.as_mut() else { return };
    let Some(tx) = w.tx.as_ref() else { return };
    match tx.try_send((file.clone(), ev.image.clone())) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            w.dropped += 1;
            if w.dropped.is_power_of_two() {
                warn!("cine: writer queue full, {} frame(s) dropped so far", w.dropped);
            }
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// `OPENHL_CINE_UI` (dev): what UI a running path keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CineUi {
    /// Unset: every root UI node hidden (a clean frame).
    Hidden,
    /// `1`: all UI kept (and drawn into the capture image).
    All,
    /// `trade`: only HL's trade screen (`hlui::trade`, root named "HL trade screen"); HUD and the rest hidden.
    Trade,
}

fn cine_ui_mode() -> CineUi {
    static V: std::sync::OnceLock<CineUi> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_CINE_UI").as_deref() {
        Ok("1") => CineUi::All,
        Ok("trade") => CineUi::Trade,
        _ => CineUi::Hidden,
    })
}

/// `OPENHL_CINE_TRACK_VISUAL=1` (dev): `me` keys follow the rendered character (see `drive`).
fn track_visual() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CINE_TRACK_VISUAL").is_ok_and(|v| v == "1"))
}

/// Every root UI node is hidden while a path runs (a clean frame), unless `OPENHL_CINE_UI` keeps some (`CineUi`).
fn hide_ui(cine: Res<Cine>, mut roots: Query<(&mut Visibility, Option<&Name>), (With<Node>, Without<ChildOf>)>) {
    if cine.path.is_none() {
        return;
    }
    let mode = cine_ui_mode();
    if mode == CineUi::All {
        return;
    }
    for (mut v, name) in &mut roots {
        let keep = mode == CineUi::Trade && name.is_some_and(|n| n.as_str() == "HL trade screen");
        let want = if keep { Visibility::Inherited } else { Visibility::Hidden };
        if *v != want {
            *v = want;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_samples() {
        let p = parse(
            "t",
            "0 at 0 0 0  0 0 -1 fov=40\n1 at 10 0 0 10 0 -1\n2 at 20 0 0 20 0 -1 # third\ncut\n3 me 5 180 10\nend 4\n",
        )
        .unwrap();
        assert_eq!(p.shots.len(), 2);
        assert_eq!(p.end, 4.0);
        let c = Ctx { me: Vec3::new(100.0, 0.0, 0.0), heading: 0.0, anchor: (Vec3::ZERO, 0.0) };
        let (s, pos, _, fov) = p.sample(0.0, &c);
        assert_eq!((s, pos), (0, Vec3::ZERO));
        assert!((fov - 40f32.to_radians()).abs() < 1e-5);
        // Evenly spaced collinear keys: the spline passes the middle key and stays on the line.
        let (_, mid, _, _) = p.sample(1.0, &c);
        assert!(mid.distance(Vec3::new(10.0, 0.0, 0.0)) < 1e-4, "{mid}");
        let (_, q, _, _) = p.sample(1.5, &c);
        assert!((q.x - 15.0).abs() < 1e-3 && q.y.abs() < 1e-5, "{q}");
        // After the cut: behind the player (heading 0 faces -Z, so behind is +Z), 10 deg up.
        let (s, pos, look, _) = p.sample(3.5, &c);
        assert_eq!(s, 1);
        assert!(pos.z > look.z && pos.y > look.y && (pos.distance(look) - 5.0).abs() < 1e-4, "{pos} {look}");
    }

    /// trailer2: `drive` (now also reading the local `PlayerVisual`) and `hide_ui` (names) initialise in a World
    /// without conflicting accesses (Bevy panics at initialisation on a conflict).
    #[test]
    fn systems_initialise_without_conflicts() {
        let mut world = World::new();
        let mut d = IntoSystem::into_system(drive);
        d.initialize(&mut world);
        let mut h = IntoSystem::into_system(hide_ui);
        h.initialize(&mut world);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(parse("t", "").is_err());
        assert!(parse("t", "0 fly 1 2 3").is_err());
        assert!(parse("t", "1 at 0 0 0 0 0 1\n0 at 0 0 0 0 0 1").is_err());
        assert!(parse("t", "0 me 5").is_err());
    }
}
