//! Robust test screenshots (`--screenshot`, bot `shot` steps, creator / inspect / autopath shots).
//!
//! Bevy's window `Screenshot` copies the swapchain texture at present time. A minimised window has
//! a 0x0 surface and does not present at all, so the capture either never arrives or comes back as
//! a tiny / uniform image (the 72-byte blank PNGs of the testqueue). [`request`] queues a capture
//! that is:
//!
//! - held back while the primary window is zero-sized (the window is asked to restore itself,
//!   except a background window under `OPENHL_CAPTURE_DIR`, which is never brought back up),
//! - validated (not tiny, not a single flat colour) before it is written,
//! - retried (new `Screenshot`, one in flight at a time, so Bevy never sees duplicate targets),
//! - always completed: `done` runs once the PNG is on disk, or after the last attempt failed with a
//!   WARN naming the reason, so `--exit-after` waits for the write and never hangs on a lost shot.
//!
//! `OPENHL_DEBUG_MINIMIZE_AT=<secs>` (with [`ShotPlugin`]) minimises the window once at that time so
//! the minimised path can be exercised by a test run (not for background runs: winit's
//! `SW_MINIMIZE` activates the next window in the Z order, i.e. moves the owner's focus).
//!
//! **Capture canvas** (background mode only, `OPENHL_CAPTURE_DIR`): while the primary window is
//! zero-sized (minimised), every camera that renders to it renders into one offscreen image of the
//! window's last real size instead ([`Canvas`]), and shots read that image. The views stay
//! extracted the whole time (no stale phase bins, no view-return wipe needed), the frames look
//! the same as the window's (same size, same cameras in the same order, same UI), and nothing ever
//! touches the window: it is never restored or activated. When the window has a size again, the
//! cameras go back to it. Frames are paced to 60 Hz while on the canvas (a minimised window has
//! no vsync to throttle it), unless the window is `--novsync`.
//! `OPENHL_CAPTURE_START_MINIMISED=1` (with `OPENHL_CAPTURE_DIR`): the window is created hidden and
//! shown minimised without activation (`SW_SHOWMINNOACTIVE`): the cold "hidden" check, with no
//! window ever on screen and no focus change. Players (no `OPENHL_CAPTURE_DIR`) never get either.

use std::{collections::VecDeque, path::PathBuf};

use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    window::PrimaryWindow,
};

/// Capture attempts before giving up.
const MAX_ATTEMPTS: u32 = 8;
/// A capture that has not arrived this long after being requested counts as a failed attempt.
const CAPTURE_TIMEOUT_S: f32 = 6.0;
/// A capture still not arrived this long after being requested: the shot is given up (done runs).
const CAPTURE_GIVE_UP_S: f32 = 45.0;
/// Pause between attempts.
const RETRY_DELAY_S: f32 = 0.3;
/// How long a zero-sized (minimised) window is waited on before attempts start counting anyway.
const MINIMISED_PATIENCE_S: f32 = 30.0;
/// After a minimised window comes back, frames to let settle before capturing (wpA-5 G1: a capture
/// on the first restored frame showed huge black garbage triangles; render targets, TAA history
/// and the occlusion-culling depth pyramid are all rebuilt on that frame).
const RESTORE_SETTLE_S: f32 = 0.5;
/// Smallest edge a plausible capture has.
const MIN_EDGE: u32 = 16;

type Done = Box<dyn FnOnce(&mut World) + Send + Sync>;

struct Job {
    path: PathBuf,
    done: Option<Done>,
    attempt: u32,
    entity: Option<Entity>,
    spawned_at: f32,
    retry_at: f32,
    minimised_since: Option<f32>,
    last_restore: f32,
    /// When the window was last seen non-zero after having been minimised.
    restored_at: Option<f32>,
    reason: String,
}

#[derive(Resource, Default)]
struct ShotQueue {
    jobs: VecDeque<Job>,
}

/// Optional explicit install (adds the `OPENHL_DEBUG_MINIMIZE_AT` hook); [`request`] installs the
/// capture machinery itself if this was never added.
pub struct ShotPlugin;

impl Plugin for ShotPlugin {
    fn build(&self, app: &mut App) {
        install(app.world_mut());
        app.insert_resource(ExitProbe).add_systems(Last, exit_fallback);
        if background() {
            app.add_systems(PostUpdate, canvas_follow_window.before(bevy::camera::CameraUpdateSystems).before(bevy::ui::UiSystems::Prepare))
                .add_systems(Last, canvas_pace);
            if start_minimised() {
                app.add_systems(Update, show_minimised_no_activate);
            }
        }
        if let Some(at) = std::env::var("OPENHL_DEBUG_MINIMIZE_AT").ok().and_then(|v| v.trim().parse::<f32>().ok()) {
            info!("shot: OPENHL_DEBUG_MINIMIZE_AT={at}: the window minimises itself then");
            app.add_systems(Update, move |time: Res<Time<Real>>, mut windows: Query<&mut Window, With<PrimaryWindow>>, mut fired: Local<bool>| {
                if !*fired && time.elapsed_secs() >= at {
                    *fired = true;
                    if let Ok(mut w) = windows.single_mut() {
                        warn!("shot: debug-minimising the window now");
                        w.set_minimized(true);
                    }
                }
            });
        }
    }
}

fn install(world: &mut World) {
    if world.contains_resource::<ShotQueue>() {
        return;
    }
    world.init_resource::<ShotQueue>();
    world.init_resource::<Canvas>();
    world.add_observer(on_captured);
    world.resource_mut::<Schedules>().add_systems(Update, drive);
}

/// Background (test / capture) run: `OPENHL_CAPTURE_DIR` is set.
fn background() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var_os("OPENHL_CAPTURE_DIR").is_some())
}

/// `OPENHL_CAPTURE_START_MINIMISED=1` in a background run: the window starts hidden (play.rs
/// `capture_window`) and is shown minimised without activation (see the module docs).
pub fn start_minimised() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| background() && std::env::var("OPENHL_CAPTURE_START_MINIMISED").is_ok_and(|v| v == "1"))
}

/// The offscreen image the window's cameras render into while the window is minimised
/// (background mode, see the module docs).
#[derive(Resource, Default)]
struct Canvas {
    image: Option<Handle<Image>>,
    /// The window's last non-zero physical size (the canvas size).
    size: UVec2,
    /// When the cameras moved onto the canvas (`None`: they render to the window).
    since: Option<f32>,
    /// When they last went back to the window.
    back_since: Option<f32>,
    /// The camera this module made the default UI camera (UI follows the window cameras).
    ui_marked: Option<Entity>,
}

impl Canvas {
    /// The canvas, once the cameras have rendered into it for a settle period.
    fn ready(&self, now: f32) -> Option<Handle<Image>> {
        self.image.clone().filter(|_| self.since.is_some_and(|s| now - s >= RESTORE_SETTLE_S))
    }

    /// Back on the window, but not long enough for its frames to have settled.
    fn settling_back(&self, now: f32) -> bool {
        self.since.is_none() && self.back_since.is_some_and(|b| now - b < RESTORE_SETTLE_S)
    }
}

/// The canvas image while it is in use (texture streaming and the render look treat it like the
/// window, `crate::cine::is_capture_target`).
static CANVAS_ID: std::sync::Mutex<Option<AssetId<Image>>> = std::sync::Mutex::new(None);

/// The canvas's logical size while it stands in for a zero-sized window (else `None`).
static CANVAS_LOGICAL: std::sync::Mutex<Option<Vec2>> = std::sync::Mutex::new(None);

/// The last non-zero logical window size any caller of [`view_size`] saw (bits of two f32s).
static LAST_VIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The size the game UI lays out for: the window's logical size, or the capture canvas's while a
/// background window is minimised (the window then reports 0x0, Bevy UI lays out on the canvas).
/// Players (no canvas) get the window's size, and while it is minimised (0x0) its last real size.
///
/// Never 0x0 once the window has had a size: render-128 COLDA crashed because the HUD's DPI scale
/// read a 0x0 window during the viewless-hook span (canvas off) and rebuilt HL's HUD on the hide
/// and again on the un-hide (`hlui::hud::build`); a player minimising the window did the same.
pub fn view_size(w: &Window) -> Vec2 {
    let size = Vec2::new(w.width(), w.height());
    if size.min_element() > 0.0 {
        LAST_VIEW.store(pack_size(size), std::sync::atomic::Ordering::Relaxed);
        return size;
    }
    canvas_logical().or_else(last_view_size).unwrap_or(size)
}

fn pack_size(s: Vec2) -> u64 {
    (s.x.to_bits() as u64) << 32 | s.y.to_bits() as u64
}

/// The last non-zero window size [`view_size`] saw, if any.
pub fn last_view_size() -> Option<Vec2> {
    let v = LAST_VIEW.load(std::sync::atomic::Ordering::Relaxed);
    (v != 0).then(|| Vec2::new(f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32)))
}

/// The capture canvas's logical size while it is in use.
pub fn canvas_logical() -> Option<Vec2> {
    CANVAS_LOGICAL.lock().ok().and_then(|g| *g)
}

/// Is `id` the capture canvas?
pub fn is_canvas(id: AssetId<Image>) -> bool {
    CANVAS_ID.lock().ok().and_then(|g| *g).is_some_and(|c| c == id)
}

/// On a camera moved onto the canvas: its own target, put back when the window has a size again.
#[derive(Component)]
struct OnCanvas(bevy::camera::RenderTarget);

fn targets_primary(rt: &bevy::camera::RenderTarget, primary: Entity) -> bool {
    use bevy::window::WindowRef;
    match rt {
        bevy::camera::RenderTarget::Window(WindowRef::Primary) => true,
        bevy::camera::RenderTarget::Window(WindowRef::Entity(w)) => *w == primary,
        _ => false,
    }
}

/// Fallback size before the window ever had one: the requested window size.
fn requested_size() -> UVec2 {
    std::env::var("OPENHL_WINDOW_SIZE")
        .ok()
        .and_then(|v| v.split_once(['x', 'X']).and_then(|(w, h)| Some(UVec2::new(w.trim().parse().ok()?, h.trim().parse().ok()?))))
        .filter(|s| s.x > 0 && s.y > 0)
        .unwrap_or(UVec2::new(1280, 720))
}

/// Background mode: window cameras onto the canvas while the window is zero-sized, back after.
#[allow(clippy::type_complexity)]
fn canvas_follow_window(
    mut canvas: ResMut<Canvas>,
    time: Res<Time<Real>>,
    window: Query<(Entity, &Window), With<PrimaryWindow>>,
    cams: Query<(Entity, &Camera, &bevy::camera::RenderTarget, Option<&OnCanvas>, Has<bevy::ui::IsDefaultUiCamera>)>,
    mut images: ResMut<Assets<Image>>,
    mut commands: Commands,
) {
    use bevy::camera::{ImageRenderTarget, RenderTarget};
    let now = time.elapsed_secs();
    let Ok((primary, win)) = window.single() else { return };
    let size = UVec2::new(win.physical_width(), win.physical_height());
    let zero = size.x == 0 || size.y == 0;
    if !zero {
        canvas.size = size;
    } else if canvas.size == UVec2::ZERO {
        canvas.size = requested_size();
    }
    // The coldmesh test hook (vendored bevy_render camera.rs) asks for viewless window cameras:
    // a minimised window's cameras then stay on it, unextracted (the real minimised path), and
    // return through the canvas (the view-return wipe) when the hook lets go.
    let hook_hides = debug_viewless(now);
    if zero && !hook_hides {
        let want = canvas.size;
        let handle = match canvas.image.clone().filter(|h| images.get(h).is_some_and(|i| i.size() == want)) {
            Some(h) => h,
            None => {
                let mut img = Image::new_target_texture(want.x, want.y, bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb, None);
                img.asset_usage = bevy::asset::RenderAssetUsages::default();
                img.texture_descriptor.usage |= bevy::render::render_resource::TextureUsages::COPY_SRC;
                let h = images.add(img);
                canvas.image = Some(h.clone());
                h
            }
        };
        if let Ok(mut g) = CANVAS_ID.lock() {
            *g = Some(handle.id());
        }
        if let Ok(mut g) = CANVAS_LOGICAL.lock() {
            *g = Some(want.as_vec2() / win.scale_factor());
        }
        let mut moved = 0;
        for (e, _, rt, _, _) in &cams {
            if targets_primary(rt, primary) {
                commands.entity(e).insert((OnCanvas(rt.clone()), RenderTarget::Image(ImageRenderTarget { handle: handle.clone(), scale_factor: win.scale_factor() })));
                moved += 1;
            }
        }
        if canvas.since.is_none() {
            canvas.since = Some(now);
            canvas.back_since = None;
            info!("shot: window minimised / zero-sized: {moved} window camera(s) render offscreen at {}x{} (capture canvas)", want.x, want.y);
        }
        // UI with no explicit default camera follows the highest-order window camera (Bevy's
        // `DefaultUiCamera`); on the canvas there is none, so mark that camera explicitly.
        let defaults = cams.iter().filter(|c| c.4).count();
        if defaults == 0 {
            let pick = cams.iter().filter(|c| c.3.is_some() || targets_primary(c.2, primary)).max_by_key(|c| (c.1.order, c.0)).map(|c| c.0);
            if let Some(e) = pick {
                commands.entity(e).insert(bevy::ui::IsDefaultUiCamera);
                canvas.ui_marked = Some(e);
            }
        } else if defaults > 1
            && let Some(e) = canvas.ui_marked.take()
        {
            commands.entity(e).remove::<bevy::ui::IsDefaultUiCamera>();
        }
    } else if canvas.since.is_some() {
        let mut back = 0;
        for (e, _, rt, on, _) in &cams {
            let Some(OnCanvas(orig)) = on else { continue };
            // Something else may have retargeted it meanwhile (cine): that target stays.
            if matches!(rt, RenderTarget::Image(i) if canvas.image.as_ref().is_some_and(|h| h.id() == i.handle.id())) {
                commands.entity(e).insert(orig.clone());
                back += 1;
            }
            commands.entity(e).remove::<OnCanvas>();
        }
        if let Some(e) = canvas.ui_marked.take()
            && let Ok(mut ec) = commands.get_entity(e)
        {
            ec.remove::<bevy::ui::IsDefaultUiCamera>();
        }
        canvas.since = None;
        canvas.back_since = Some(now);
        if let Ok(mut g) = CANVAS_ID.lock() {
            *g = None;
        }
        if let Ok(mut g) = CANVAS_LOGICAL.lock() {
            *g = None;
        }
        if zero {
            info!("shot: OPENHL_DEBUG_VIEWLESS hook: {back} camera(s) back on the minimised window, unextracted");
        } else {
            info!("shot: window back at {}x{}: {back} camera(s) render to it again", size.x, size.y);
        }
    }
}

/// Mirrors the vendored `OPENHL_DEBUG_VIEWLESS_FILE` / `OPENHL_DEBUG_VIEWLESS=<from>-<to>` test hook
/// (bevy_render camera.rs `openhl_debug_viewless`; the span here is in seconds of app time, the
/// hook's since the first camera extraction, a frame or two apart).
fn debug_viewless(now: f32) -> bool {
    static FILE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    if let Some(path) = FILE.get_or_init(|| std::env::var_os("OPENHL_DEBUG_VIEWLESS_FILE").map(Into::into)) {
        return path.exists();
    }
    static SPAN: std::sync::OnceLock<Option<(f32, f32)>> = std::sync::OnceLock::new();
    SPAN.get_or_init(|| {
        let v = std::env::var("OPENHL_DEBUG_VIEWLESS").ok()?;
        let (a, b) = v.split_once('-')?;
        Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
    })
    .is_some_and(|(from, to)| now >= from && now < to)
}

/// Frames the GPU may lag the CPU while the cameras are on the canvas (`OPENHL_CANVAS_MAX_LAG`,
/// 0 = unbounded, the pre-vrambisect behaviour).
fn canvas_max_lag() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CANVAS_MAX_LAG").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// rc90 perf (`OPENHL_PERF_HITCH`): µs [`canvas_pace`] waited for the GPU since `perf` last took it
/// (a long frame with little main / render work was the GPU running behind).
pub static CANVAS_WAIT_US: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Main-world frames whose `on_submitted_work_done` has fired (see [`canvas_pace`]).
static CANVAS_GPU_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Background mode, cameras on the canvas: at most 60 frames a second (a minimised window has no
/// vsync to throttle it), unless the window is uncapped (`--novsync`).
///
/// And, vsync or not, at most [`canvas_max_lag`] frames queued ahead of the GPU (vrambisect,
/// 2026-10-12): a window swapchain blocks the CPU in `acquire` once its frames in flight are used
/// up; the canvas has no swapchain, so an uncapped (`--novsync`) background run whose GPU frame
/// outlasted its CPU frame queued work without bound. Seen as GPU submit->done 4-10 s and the
/// driver's heap 2.7 GB above our allocator's count within minutes (every queued frame keeps its
/// staging uploads, ~20 MiB/frame of texture streaming, alive until the GPU reaches it), then
/// out of memory. This waits for the GPU like the swapchain would; frame times stay honest.
fn canvas_pace(
    canvas: Res<Canvas>,
    window: Query<&Window, With<PrimaryWindow>>,
    mut last: Local<Option<std::time::Instant>>,
    gpu: (Option<Res<bevy::render::renderer::RenderDevice>>, Option<Res<bevy::render::renderer::RenderQueue>>),
    mut issued: Local<u64>,
) {
    let lag = canvas_max_lag();
    if canvas.since.is_some()
        && lag > 0
        && let (Some(device), Some(queue)) = gpu
    {
        *issued += 1;
        let mark = *issued;
        queue.0.on_submitted_work_done(move || {
            CANVAS_GPU_DONE.fetch_max(mark, std::sync::atomic::Ordering::Relaxed);
        });
        let want = mark.saturating_sub(lag);
        let t0 = std::time::Instant::now();
        let deadline = t0 + std::time::Duration::from_secs(2);
        while CANVAS_GPU_DONE.load(std::sync::atomic::Ordering::Relaxed) < want && std::time::Instant::now() < deadline {
            let _ = device.wgpu_device().poll(bevy::render::render_resource::PollType::Poll);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        CANVAS_WAIT_US.fetch_add(t0.elapsed().as_micros() as u32, std::sync::atomic::Ordering::Relaxed);
    }
    let now = std::time::Instant::now();
    let vsync = window.single().is_ok_and(|w| !matches!(w.present_mode, bevy::window::PresentMode::AutoNoVsync | bevy::window::PresentMode::Immediate | bevy::window::PresentMode::Mailbox));
    if canvas.since.is_some()
        && vsync
        && let Some(prev) = *last
    {
        let frame = std::time::Duration::from_secs_f64(1.0 / 60.0);
        let spent = now.duration_since(prev);
        if spent < frame {
            std::thread::sleep(frame - spent);
        }
    }
    *last = Some(std::time::Instant::now());
}

/// `OPENHL_CAPTURE_START_MINIMISED=1`: the hidden window is shown minimised, never activated.
fn show_minimised_no_activate(
    mut window: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    mut done: Local<bool>,
    _main: bevy::ecs::system::NonSendMarker,
) {
    if *done {
        return;
    }
    let Ok((e, mut w)) = window.single_mut() else { return };
    let shown = bevy::winit::WINIT_WINDOWS.with_borrow(|ws| ws.get_window(e).map(|ww| show_min_no_activate(ww, &mut w)));
    if let Some(ok) = shown {
        *done = true;
        info!("shot: OPENHL_CAPTURE_START_MINIMISED: window shown minimised without activation ({})", if ok { "SW_SHOWMINNOACTIVE" } else { "fallback" });
    }
}

#[cfg(windows)]
fn show_min_no_activate(w: &winit::window::Window, _: &mut Window) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, ShowWindow};
    let Ok(h) = w.window_handle() else { return false };
    let RawWindowHandle::Win32(h) = h.as_raw() else { return false };
    // SAFETY: the live primary window, owned by this (the main) thread. Bevy keeps
    // `Window::visible` false, so neither it nor winit ever shows the window another way.
    unsafe { ShowWindow(h.hwnd.get() as windows_sys::Win32::Foundation::HWND, SW_SHOWMINNOACTIVE) };
    true
}

#[cfg(not(windows))]
fn show_min_no_activate(_: &winit::window::Window, w: &mut Window) -> bool {
    w.visible = true;
    w.set_minimized(true);
    false
}

/// Queues a screenshot of the primary window to `path` (PNG). `done` runs on the main world once
/// the file is written, or after the final failed attempt; it always runs exactly once.
pub fn request(commands: &mut Commands, path: PathBuf, done: impl FnOnce(&mut World) + Send + Sync + 'static) {
    commands.queue(move |world: &mut World| {
        install(world);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(dir);
        }
        info!("screenshot -> {}", path.display());
        world.resource_mut::<ShotQueue>().jobs.push_back(Job {
            path,
            done: Some(Box::new(done)),
            attempt: 0,
            entity: None,
            spawned_at: 0.0,
            retry_at: 0.0,
            minimised_since: None,
            last_restore: -10.0,
            restored_at: None,
            reason: String::new(),
        });
    });
}

/// Why a captured image is not acceptable, if it is not: too small, or one flat colour.
fn check(width: u32, height: u32, data: Option<&[u8]>) -> Result<(), String> {
    if width < MIN_EDGE || height < MIN_EDGE {
        return Err(format!("capture is only {width}x{height}"));
    }
    let Some(data) = data else { return Err("capture has no pixel data".into()) };
    let bpp = data.len() / (width as usize * height as usize).max(1);
    if bpp == 0 {
        return Err("capture has no pixel data".into());
    }
    let first = &data[..bpp];
    if data.chunks_exact(bpp).all(|px| px == first) {
        return Err(format!("capture is a single flat colour ({width}x{height})"));
    }
    Ok(())
}

fn finish(commands: &mut Commands, job: &mut Job) {
    if let Some(done) = job.done.take() {
        commands.queue(done);
    }
}

fn on_captured(ev: On<ScreenshotCaptured>, mut queue: ResMut<ShotQueue>, mut commands: Commands, time: Res<Time<Real>>) {
    let now = time.elapsed_secs();
    let Some(idx) = queue.jobs.iter().position(|j| j.entity == Some(ev.entity)) else { return };
    let mut job = queue.jobs.remove(idx).unwrap();
    let verdict = check(ev.image.width(), ev.image.height(), ev.image.data.as_deref());
    job.attempt += 1;
    match verdict {
        Err(reason) if job.attempt < MAX_ATTEMPTS => {
            debug!("shot: {} attempt {} rejected: {reason}", job.path.display(), job.attempt);
            job.reason = reason;
            job.entity = None;
            job.retry_at = now + RETRY_DELAY_S;
            queue.jobs.insert(idx, job);
        }
        verdict => {
            if let Err(reason) = &verdict {
                warn!("shot: {} still bad after {} attempts ({reason}); saving it anyway", job.path.display(), job.attempt);
            }
            match save(&ev.image, &job.path) {
                Ok(bytes) => {
                    info!("Screenshot saved to {} ({bytes} bytes, attempt {})", job.path.display(), job.attempt);
                    if bytes < 200 && verdict.is_ok() {
                        warn!("shot: {} is only {bytes} bytes; likely blank", job.path.display());
                    }
                }
                Err(e) => error!("shot: cannot save {}: {e}", job.path.display()),
            }
            finish(&mut commands, &mut job);
        }
    }
}

fn save(image: &Image, path: &std::path::Path) -> Result<u64, String> {
    let dynimg = image.clone().try_into_dynamic().map_err(|e| format!("format not understood: {e}"))?;
    // Drops the alpha channel (brightness under HDR).
    dynimg.to_rgb8().save(path).map_err(|e| e.to_string())?;
    std::fs::metadata(path).map(|m| m.len()).map_err(|e| e.to_string())
}

fn drive(
    mut queue: ResMut<ShotQueue>,
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    canvas: Option<Res<Canvas>>,
) {
    let now = time.elapsed_secs();
    let Some(job) = queue.jobs.front_mut() else { return };
    let mut failed = false;
    match job.entity {
        Some(_) => {
            // A capture in flight is never despawned here: the render world may already hold it,
            // and Bevy then inserts `Captured` on the entity, a command that panics on a despawned
            // one (testqueue frontend-5 A: a slow frame after an online join passed the timeout).
            // A late capture is simply waited for (Bevy despawns the entity once captured);
            // only past CAPTURE_GIVE_UP_S is the shot abandoned (the entity left to Bevy).
            let waited = now - job.spawned_at;
            if waited > CAPTURE_TIMEOUT_S && job.reason.is_empty() {
                warn!("shot: {} still waiting for its capture after {CAPTURE_TIMEOUT_S} s (slow frames or window not presenting)", job.path.display());
                job.reason = format!("no capture arrived within {CAPTURE_GIVE_UP_S} s (window not presenting?)");
            }
            if waited > CAPTURE_GIVE_UP_S {
                job.entity = None;
                failed = true;
            }
        }
        None if now >= job.retry_at => {
            let mut window = windows.single_mut().ok();
            let zero = window.as_ref().is_none_or(|w| w.physical_width() == 0 || w.physical_height() == 0);
            // Background mode: a minimised window's cameras render into the capture canvas.
            let canvas_shot = canvas.as_ref().filter(|_| zero).and_then(|c| c.ready(now));
            if let Some(image) = canvas_shot {
                job.minimised_since = None;
                job.restored_at = None;
                job.entity = Some(commands.spawn(Screenshot::image(image)).id());
                job.spawned_at = now;
            } else if !zero && canvas.as_ref().is_some_and(|c| c.settling_back(now)) {
                // The cameras just came back from the canvas: let the window's frames settle.
            } else if zero && now - *job.minimised_since.get_or_insert(now) < MINIMISED_PATIENCE_S {
                // Minimised: it neither presents nor has a surface. Ask for a restore and wait.
                // Background windows (`OPENHL_CAPTURE_DIR`, play.rs `capture_window`) are never
                // restored: that would pop a test window over the owner's work. Their shots come
                // from the capture canvas above; they only wait here while it settles or while the
                // OPENHL_DEBUG_VIEWLESS hook holds the cameras off it (then the patience runs out
                // and the shot fails with a WARN).
                if now - job.last_restore >= 1.0
                    && std::env::var_os("OPENHL_CAPTURE_DIR").is_none()
                    && let Some(w) = window.as_mut()
                {
                    job.last_restore = now;
                    warn!("shot: window is minimised / zero-sized; restoring it for {}", job.path.display());
                    w.set_minimized(false);
                }
            } else if !zero && job.minimised_since.is_some() && now - *job.restored_at.get_or_insert(now) < RESTORE_SETTLE_S {
                // Just restored: let a few frames render at the real size first.
            } else {
                job.minimised_since = None;
                job.restored_at = None;
                job.entity = Some(commands.spawn(Screenshot::primary_window()).id());
                job.spawned_at = now;
            }
        }
        None => {}
    }
    if failed {
        let mut job = queue.jobs.pop_front().unwrap();
        warn!("shot: giving up on {} after {} attempts: {}", job.path.display(), job.attempt, job.reason);
        finish(&mut commands, &mut job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_tiny_and_flat_captures() {
        assert!(check(1, 1, Some(&[0, 0, 0, 255])).is_err());
        assert!(check(0, 0, Some(&[])).is_err());
        assert!(check(32, 32, None).is_err());
        let flat = vec![7u8; 32 * 32 * 4];
        assert!(check(32, 32, Some(&flat)).unwrap_err().contains("flat"));
    }

    /// Initialise-in-World: the canvas system's queries run together, cameras go onto the canvas
    /// while the window is zero-sized (UI following them) and come back after.
    #[test]
    fn canvas_follows_minimised_window() {
        use bevy::camera::RenderTarget;
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<Canvas>();
        world.init_resource::<Time<Real>>();
        world.insert_resource(Assets::<Image>::default());
        let mut window = Window::default();
        window.resolution.set_physical_resolution(1600, 900);
        let win = world.spawn((window, PrimaryWindow)).id();
        let cam = world.spawn((Camera::default(), RenderTarget::Window(bevy::window::WindowRef::Primary))).id();
        let img_cam = world.spawn((Camera { order: 5, ..default() }, RenderTarget::Image(Handle::<Image>::default().into()))).id();
        world.run_system_once(canvas_follow_window).unwrap();
        assert!(world.resource::<Canvas>().since.is_none());
        assert_eq!(world.resource::<Canvas>().size, UVec2::new(1600, 900));

        world.get_mut::<Window>(win).unwrap().resolution.set_physical_resolution(0, 0);
        world.run_system_once(canvas_follow_window).unwrap();
        let canvas = world.resource::<Canvas>();
        let handle = canvas.image.clone().unwrap();
        assert!(canvas.since.is_some());
        assert_eq!(world.resource::<Assets<Image>>().get(&handle).unwrap().size(), UVec2::new(1600, 900));
        assert!(matches!(world.get::<RenderTarget>(cam), Some(RenderTarget::Image(i)) if i.handle == handle));
        assert!(is_canvas(handle.id()));
        assert_eq!(view_size(world.get::<Window>(win).unwrap()), Vec2::new(1600.0, 900.0), "UI lays out for the canvas");
        assert!(world.get::<bevy::ui::IsDefaultUiCamera>(cam).is_some(), "UI follows the window camera onto the canvas");
        assert!(world.get::<OnCanvas>(img_cam).is_none(), "image cameras are left alone");

        world.get_mut::<Window>(win).unwrap().resolution.set_physical_resolution(1600, 900);
        world.run_system_once(canvas_follow_window).unwrap();
        assert!(matches!(world.get::<RenderTarget>(cam), Some(RenderTarget::Window(bevy::window::WindowRef::Primary))));
        assert!(world.get::<OnCanvas>(cam).is_none());
        assert!(world.get::<bevy::ui::IsDefaultUiCamera>(cam).is_none());
        assert!(!is_canvas(handle.id()));
        assert!(canvas_logical().is_none());
        assert!(world.resource::<Canvas>().settling_back(world.resource::<Time<Real>>().elapsed_secs()));
    }

    #[test]
    fn accepts_varied_capture() {
        let mut px = vec![0u8; 32 * 32 * 4];
        px[100] = 200;
        assert!(check(32, 32, Some(&px)).is_ok());
    }

    /// A minimised (0x0) window never reports 0x0 to the UI: the last real size stands in when the
    /// canvas is off (the viewless-hook span, or a player's minimise), so HL's HUD and screens keep
    /// their DPI scale instead of rebuilding on the hide and again on the un-hide (render-128 COLDA).
    #[test]
    fn view_size_keeps_the_last_real_size_while_zero() {
        let mut w = Window::default();
        w.resolution.set_physical_resolution(1280, 720);
        assert_eq!(view_size(&w), Vec2::new(1280.0, 720.0));
        assert_eq!(last_view_size(), Some(Vec2::new(1280.0, 720.0)));
        w.resolution.set_physical_resolution(0, 0);
        let v = view_size(&w);
        // (The canvas test may hold the canvas size concurrently; either way, never 0x0.)
        assert!(v == Vec2::new(1280.0, 720.0) || canvas_logical().is_some(), "{v}");
        assert!(v.min_element() > 0.0);
    }
}

/// Seconds an `AppExit` may take to actually end the process before it is forced.
const EXIT_GRACE_S: f32 = 4.0;

/// After the app asked to exit, ends the process itself if orderly teardown (audio, task pools,
/// the render thread) is still going `grace` seconds later. `exit` is `process::exit` in practice.
fn arm_exit_watchdog(grace: f32, code: i32, exit: impl FnOnce(i32) + Send + 'static) {
    let _ = std::thread::Builder::new().name("exit-fallback".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs_f32(grace));
        eprintln!("exit: still running {grace} s after AppExit; ending the process (code {code})");
        exit(code);
    });
}

/// When the first `AppExit` was seen, and the frames run after it: the teardown timing the exit
/// lines report (`exit: ...` on stderr; RC52 gate: the client's watchdog fired 4 s after AppExit).
pub static EXIT_SEEN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static FRAMES_AFTER_EXIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Dropped with the main world: says how long after the `AppExit` the app got there.
#[derive(Resource)]
struct ExitProbe;

impl Drop for ExitProbe {
    fn drop(&mut self) {
        if let Some(t) = EXIT_SEEN.get() {
            eprintln!("exit: main world dropping {:.2} s after AppExit ({} frames ran after it)", t.elapsed().as_secs_f32(), FRAMES_AFTER_EXIT.load(std::sync::atomic::Ordering::Relaxed));
        }
    }
}

/// Seconds since the first `AppExit` (None: none yet).
pub fn since_exit() -> Option<f32> {
    EXIT_SEEN.get().map(|t| t.elapsed().as_secs_f32())
}

/// Arms the fallback the first time an `AppExit` is written (screenshots are written before their
/// `done` runs, so nothing pending is lost).
fn exit_fallback(mut exits: MessageReader<AppExit>, mut armed: Local<bool>) {
    if *armed {
        FRAMES_AFTER_EXIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let Some(exit) = exits.read().last() else { return };
    if !*armed {
        *armed = true;
        let _ = EXIT_SEEN.set(std::time::Instant::now());
        let code = match exit {
            AppExit::Success => 0,
            AppExit::Error(c) => i32::from(c.get()),
        };
        arm_exit_watchdog(EXIT_GRACE_S, code, |c| std::process::exit(c));
    }
}

#[cfg(test)]
mod exit_tests {
    use super::*;

    #[test]
    fn watchdog_forces_exit_with_code() {
        let (tx, rx) = std::sync::mpsc::channel();
        arm_exit_watchdog(0.05, 3, move |c| tx.send(c).unwrap());
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(), 3);
    }
}

/// Ends the process `secs` after the call even if the main loop is blocked or never presents
/// (a run's `--exit-after` promise). Exit code `code`.
pub fn hard_cap(secs: f32, code: i32) {
    arm_exit_watchdog(secs, code, |c| std::process::exit(c));
}
