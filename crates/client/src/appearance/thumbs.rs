//! Creator thumbnails: a rendered picture of each shape / style option (body preset, face shape,
//! eyebrow shape, hairstyle, scars & moles) for the creator's icon grids.
//!
//! HL has no static art for these (`DT_AvatarPresets` rows carry no icon reference — HL's own
//! creator previews them live), so we render them ourselves, once: one hidden rig avatar built
//! by the ordinary avatar builder, parked 3 km above the world (as the launcher parks its
//! stage) and filmed by one offscreen camera into a small `Image` per option. Options are
//! rendered on a fixed neutral base look (so a thumbnail never depends on the player's current
//! picks and is cacheable), one at a time in the background — each job waits for the rig to
//! finish loading its look like the scripted screenshots do — so the cost stays off the frame.
//! Finished thumbnails are kept in memory and written to `<runtime cache>/avatar/thumbs/` as
//! PNGs; later sessions read those back instead of rendering.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use bevy::{
    asset::RenderAssetUsages,
    camera::{ClearColorConfig, RenderTarget},
    image::{CompressedImageFormats, ImageSampler, ImageType},
    prelude::*,
    render::{
        render_resource::TextureFormat,
        view::screenshot::{Screenshot, ScreenshotCaptured},
    },
};
use shared::{Locomotion, appearance::Appearance};

use super::AvatarVisual;
use crate::hlmaterial;

const SIZE: u32 = 128;
/// Where the rig and its camera live: 3 km up and well away from the launcher's studio (RC84: both
/// stood at (0, 3000, 0), so every thumbnail filmed the player's preview too, and the creator showed
/// the thumbnail rig as a second character beside the one being edited). Its own backdrop
/// (`creator::spawn_backdrop`) keeps the sky out of the picture.
const STAGE: Vec3 = Vec3::new(4000.0, 3000.0, -4000.0);
/// Real seconds before a job that never settles is dropped.
const TIMEOUT_S: f32 = 40.0;
/// Frames the settled rig is filmed before the picture is kept.
const HOLD_FRAMES: u32 = 8;

/// How a thumbnail is framed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Framing {
    /// Face close-up (face shape, eyebrows, scars & moles).
    Face,
    /// Head with room for the hair.
    Hair,
    /// Head and shoulders (quick presets).
    Bust,
}

impl Framing {
    fn focus_dist(self) -> (f32, f32) {
        match self {
            Framing::Face => (1.57, 0.62),
            Framing::Hair => (1.6, 0.95),
            Framing::Bust => (1.4, 1.5),
        }
    }
}

struct Job {
    key: String,
    look: Appearance,
    framing: Framing,
    /// rc162: times this job was dropped and queued again ([`retry_on`]).
    tries: u8,
}

/// rc162: a thumbnail that never settled or filmed flat is queued again at the back (up to [`RETRIES`] times) instead of
/// being dropped for the session: a creator opened while the world was still loading lost most of its quick-preset
/// pictures that way (the tile stayed an empty frame until the next launch). `OPENHL_THUMB_RETRY=0`: dropped, as before.
pub fn retry_on() -> bool {
    shared::social::env_on("OPENHL_THUMB_RETRY")
}

const RETRIES: u8 = 2;

/// rc162: what happens to a job that failed (`tries` so far): queued again, or dropped.
fn requeue(tries: u8, on: bool) -> bool {
    on && tries < RETRIES
}

enum Phase {
    Idle,
    Filming { job: Job, target: Handle<Image>, held: u32, since: f32, shot: Shot },
}

/// A capture in flight: the observer drops the captured image here, `drive` validates it.
#[derive(Clone, Default)]
struct Shot {
    slot: std::sync::Arc<std::sync::Mutex<Option<Image>>>,
    requested: bool,
    attempts: u32,
}

/// Captured picture is usable: right size, not one flat colour (the all-black PNGs of creator-4
/// were an uncaught render failure cached forever), and something stands in it (RC84: filmed while
/// the pipelines compiled, the female presets were cached as empty sky: "blank grey squares").
fn usable(img: &Image) -> bool {
    let Some(data) = img.data.as_deref() else { return false };
    let (w, h) = (img.width() as usize, img.height() as usize);
    let bpp = data.len() / (w * h).max(1);
    if bpp < 3 || w < 16 || h < 16 {
        return false;
    }
    let first = &data[..bpp];
    !data.chunks_exact(bpp).all(|px| px == first) && has_subject(data, w, h, bpp)
}

/// Enough of the picture's middle differs from its border (the background) to be a character:
/// at least [`SUBJECT_MIN`] of the central half's pixels more than [`SUBJECT_DIFF`] (summed RGB,
/// 0-765) from the border's mean colour.
fn has_subject(data: &[u8], w: usize, h: usize, bpp: usize) -> bool {
    let px = |x: usize, y: usize| {
        let i = (y * w + x) * bpp;
        [data[i] as i32, data[i + 1] as i32, data[i + 2] as i32]
    };
    let (mut sum, mut n) = ([0i64; 3], 0i64);
    for y in 0..h {
        for x in 0..w {
            if x < 3 || y < 3 || x >= w - 3 || y >= h - 3 {
                let p = px(x, y);
                for k in 0..3 {
                    sum[k] += p[k] as i64;
                }
                n += 1;
            }
        }
    }
    let mean = sum.map(|s| (s / n.max(1)) as i32);
    let (mut hit, mut total) = (0usize, 0usize);
    for y in h / 4..h * 3 / 4 {
        for x in w / 4..w * 3 / 4 {
            let p = px(x, y);
            total += 1;
            if (0..3).map(|k| (p[k] - mean[k]).abs()).sum::<i32>() > SUBJECT_DIFF {
                hit += 1;
            }
        }
    }
    hit as f32 >= total as f32 * SUBJECT_MIN
}

const SUBJECT_DIFF: i32 = 60;
const SUBJECT_MIN: f32 = 0.08;

#[derive(Resource)]
pub struct Thumbs {
    done: HashMap<String, Handle<Image>>,
    queue: VecDeque<Job>,
    known: HashSet<String>,
    phase: Phase,
    /// Bumped whenever a thumbnail lands (the creator redraws its grid on a change).
    pub revision: u32,
    /// No thumbnails are queued or filmed (scripted `--gallery` runs: the background rig shares the
    /// global material/texture pending counters the gallery waits on to call a look settled, so a
    /// queued batch of ~115 thumbnails kept every look after the first from ever settling).
    pub paused: bool,
}

impl Default for Thumbs {
    fn default() -> Self {
        Self { done: HashMap::new(), queue: VecDeque::new(), known: HashSet::new(), phase: Phase::Idle, revision: 0, paused: false }
    }
}

impl Thumbs {
    /// The finished thumbnail for `key`, if any; otherwise queues it (once) and returns `None`.
    pub fn get_or_request(&mut self, key: &str, look: impl FnOnce() -> Appearance, framing: Framing) -> Option<Handle<Image>> {
        if let Some(h) = self.done.get(key) {
            return Some(h.clone());
        }
        if !self.paused && self.known.insert(key.to_owned()) {
            self.queue.push_back(Job { key: key.to_owned(), look: look(), framing, tries: 0 });
        }
        None
    }

    /// Jobs not finished yet.
    #[allow(dead_code)]
    pub fn pending(&self) -> usize {
        self.queue.len() + usize::from(matches!(self.phase, Phase::Filming { .. }))
    }
}

#[derive(Component)]
struct ThumbRig;

#[derive(Component)]
struct ThumbCam;

#[derive(Component, Clone)]
struct ThumbBackdrop;

fn path_for(key: &str) -> Option<PathBuf> {
    // v3 (RC84): v2 caches hold pictures of two characters, or of empty sky.
    let dir = crate::skel_native::rt_root()?.join("avatar").join("thumbs_v3");
    let name: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    Some(dir.join(format!("{name}.png")))
}

pub struct ThumbPlugin;

impl Plugin for ThumbPlugin {
    fn build(&self, app: &mut App) {
        if app.world().contains_resource::<Thumbs>() {
            return;
        }
        app.init_resource::<Thumbs>().add_systems(Update, drive);
    }
}

fn drive(
    mut commands: Commands,
    mut thumbs: ResMut<Thumbs>,
    mut images: ResMut<Assets<Image>>,
    time: Res<Time>,
    progress: Res<hlmaterial::Progress>,
    cache: Res<super::MatCache>,
    server: Res<AssetServer>,
    mut rig: Query<(&mut Appearance, &AvatarVisual), With<ThumbRig>>,
    mut cam: Query<(&mut Camera, &mut Transform, &mut RenderTarget), With<ThumbCam>>,
    pipelines: Option<Res<crate::loadscreen::PipelinesWaiting>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    if thumbs.queue.is_empty() && matches!(thumbs.phase, Phase::Idle) {
        return;
    }
    // The rig and its camera, made on first need.
    let (Ok((mut look, av)), Ok((mut camera, mut tf, mut target))) = (rig.single_mut(), cam.single_mut()) else {
        if rig.is_empty() {
            commands.spawn((Name::new("ThumbRig"), ThumbRig, Appearance::default(), AvatarVisual::default(), Locomotion::IDLE, Transform::from_translation(STAGE), Visibility::default()));
            if super::creator::backdrop_on() {
                super::creator::spawn_backdrop(&mut commands, &mut meshes, &mut materials, STAGE, ThumbBackdrop, 1.0);
            }
            commands.spawn((
                Name::new("ThumbCam"),
                ThumbCam,
                Camera3d::default(),
                Camera { is_active: false, order: -10, clear_color: ClearColorConfig::Custom(Color::srgb(0.13, 0.13, 0.15)), ..default() },
                AmbientLight { color: Color::WHITE, brightness: 900.0, ..default() },
                Transform::default(),
            ));
        }
        return;
    };
    // Finished thumbnails already on disk load without rendering (a few per frame).
    let mut disk = 0;
    while matches!(thumbs.phase, Phase::Idle) && disk < 4 {
        let Some(front) = thumbs.queue.front() else { break };
        let Some(path) = path_for(&front.key) else { break };
        let Ok(bytes) = std::fs::read(&path) else { break };
        let Ok(img) = Image::from_buffer(&bytes, ImageType::Extension("png"), CompressedImageFormats::NONE, true, ImageSampler::linear(), RenderAssetUsages::default()) else { break };
        if !usable(&img) {
            break;
        }
        let job = thumbs.queue.pop_front().expect("front exists");
        let h = images.add(img);
        thumbs.done.insert(job.key, h);
        thumbs.revision += 1;
        disk += 1;
    }
    let now = time.elapsed_secs();
    match std::mem::replace(&mut thumbs.phase, Phase::Idle) {
        Phase::Idle => {
            let Some(job) = thumbs.queue.pop_front() else {
                camera.is_active = false;
                return;
            };
            let mut img = Image::new_target_texture(SIZE, SIZE, TextureFormat::Rgba8UnormSrgb, None);
            img.asset_usage = RenderAssetUsages::default();
            img.texture_descriptor.usage |= bevy::render::render_resource::TextureUsages::COPY_SRC;
            let handle = images.add(img);
            *look = job.look.clone();
            let (focus_y, dist) = job.framing.focus_dist();
            let focus = STAGE + Vec3::new(0.0, focus_y, 0.0);
            let rot = Quat::from_rotation_y(0.35);
            *tf = Transform::from_translation(focus + rot * Vec3::new(0.0, 0.0, dist)).looking_at(focus, Vec3::Y);
            *target = RenderTarget::from(handle.clone());
            camera.is_active = true;
            thumbs.phase = Phase::Filming { job, target: handle, held: 0, since: now, shot: Shot::default() };
        }
        Phase::Filming { job, target: handle, mut held, since, mut shot } => {
            // (No pipeline compiling: until then the rig isn't drawn and the picture is empty.)
            let settled = av.ready
                && !av.loading
                && av.built.as_ref() == Some(&*look)
                && progress.pending == 0
                && cache.pending(&server) == 0
                && pipelines.as_ref().is_none_or(|p| p.get() == 0);
            if !shot.requested {
                if settled {
                    held += 1;
                } else {
                    held = 0;
                }
                if held >= HOLD_FRAMES {
                    let slot = shot.slot.clone();
                    commands.spawn(Screenshot::image(handle.clone())).observe(move |ev: On<ScreenshotCaptured>| {
                        *slot.lock().unwrap() = Some(ev.image.clone());
                    });
                    shot.requested = true;
                }
            } else if let Some(img) = shot.slot.lock().unwrap().take() {
                shot.requested = false;
                shot.attempts += 1;
                if usable(&img) {
                    if let Some(path) = path_for(&job.key) {
                        if let Some(dir) = path.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        if let Ok(d) = img.clone().try_into_dynamic() {
                            let _ = d.save(path);
                        }
                    }
                    // The tile shows the validated copy, not the live render target.
                    let mut keep = img;
                    keep.asset_usage = RenderAssetUsages::default();
                    thumbs.done.insert(job.key, images.add(keep));
                    thumbs.revision += 1;
                    camera.is_active = false;
                    return;
                }
                if shot.attempts >= 4 {
                    camera.is_active = false;
                    if requeue(job.tries, retry_on()) {
                        warn!("creator thumbnails: {} rendered a flat image {} times; queued again", job.key, shot.attempts);
                        thumbs.queue.push_back(Job { tries: job.tries + 1, ..job });
                    } else {
                        warn!("creator thumbnails: {} rendered a flat image {} times; dropped (no cache written)", job.key, shot.attempts);
                    }
                    return;
                }
                held = 0; // film a few more frames, then try again
            }
            if now - since > TIMEOUT_S {
                camera.is_active = false;
                if requeue(job.tries, retry_on()) {
                    warn!("creator thumbnails: {} never settled; queued again", job.key);
                    thumbs.queue.push_back(Job { tries: job.tries + 1, ..job });
                } else {
                    warn!("creator thumbnails: {} never settled; dropped", job.key);
                }
            } else {
                thumbs.phase = Phase::Filming { job, target: handle, held, since, shot };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Image {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&f(x, y));
            }
        }
        Image::new(
            bevy::render::render_resource::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            bevy::render::render_resource::TextureDimension::D2,
            data,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        )
    }

    /// rc162: a failed thumbnail is queued again twice before it is dropped (none with `OPENHL_THUMB_RETRY=0`).
    #[test]
    fn a_failed_thumbnail_is_tried_again() {
        assert!(requeue(0, true) && requeue(1, true) && !requeue(2, true));
        assert!(!requeue(0, false));
        assert!(retry_on());
    }

    /// RC84: an empty sky gradient (what the female presets were cached as) is rejected; a figure
    /// on the backdrop is kept; a flat image is rejected as before.
    #[test]
    fn thumbnails_need_a_subject() {
        let sky = image(128, 128, |_, y| [110, 130 + (y / 8) as u8, 150, 255]);
        assert!(!usable(&sky), "empty sky");
        assert!(!usable(&image(128, 128, |_, _| [30, 30, 40, 255])), "flat");
        let figure = image(128, 128, |x, y| if (44..84).contains(&x) && y > 20 { [180, 140, 120, 255] } else { [20, 22, 30, 255] });
        assert!(usable(&figure), "a figure on the backdrop");
    }
}
