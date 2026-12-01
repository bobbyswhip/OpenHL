//! Moving portraits: HL's painting canvases play a cell of a Bink atlas movie
//! (`Movies/Atlas/<atlas>.bk2`, a grid of portraits). `hlconv video` converts those
//! movies into flipbooks (`<cache>/movies/Atlas/<atlas>/flipbook.json` + BC1 KTX2
//! pages, see tools/hlconv/README.md "video"); this plays them on the canvases'
//! materials: frame f → page f / frames_per_page, slot s = f % frames_per_page, tile
//! origin ((s % cols)·tile.w, (s / cols)·tile.h); sampling
//! UV = (tile_origin + tile · (cell.zw + cell.xy · uv)) / page_size — one `Affine2` per
//! frame in the base `uv_transform`, the page texture swapped on page change.
//! A canvas whose atlas isn't converted (or that is far away) keeps HL's poster still.
//!
//! The frames go into the canvas' own [`PaintingMaterial`] twin (hlmaterial's `PaintingCanvas`),
//! a material type of its own: stepping it re-prepares only that small slab, not the shared
//! `StandardMaterial` / layers slabs (render lead: ~6 ms a frame in the central hall when the
//! video wrote the source `StandardMaterial`). The source keeps the poster (texture streaming);
//! without a twin (`OPENHL_MATERIAL_LAYERS=0`) the video plays into the source as before.

use std::{collections::HashMap, path::PathBuf};

use bevy::{math::Affine2, prelude::*};
use serde::Deserialize;

use super::VideoSurface;
use crate::hlmaterial::layers::{PaintingCanvas, PaintingMaterial};

/// Canvases closer than this play; farther ones show the poster (page memory + material churn).
const PLAY_RADIUS_M: f32 = 22.0;
/// At most this many (the nearest) play at once.
const MAX_PLAYING: usize = 10;
/// Beyond this a canvas steps at half the flipbook rate; beyond `QUARTER_M`, a quarter.
const HALF_M: f32 = 9.0;
const QUARTER_M: f32 = 15.0;
/// A canvas outside the camera's view (angle from the view axis, cosine) isn't advanced.
const VIEW_COS: f32 = 0.35;
/// A flipbook page nobody has shown for this long is released (VRAM: a page is 11 MB of BC1).
const PAGE_KEEP_S: f32 = 20.0;

#[derive(Deserialize, Debug, Clone)]
struct FlipbookJson {
    fps: f32,
    frame_count: u32,
    tile: [f32; 2],
    page_size: [f32; 2],
    cols: u32,
    frames_per_page: u32,
    pages: Vec<String>,
}

struct Flipbook {
    json: FlipbookJson,
    /// Asset path prefix of the flipbook dir.
    prefix: String,
    pages: Vec<Option<Handle<Image>>>,
    /// Real seconds each page was last wanted (for eviction).
    used: Vec<f32>,
}

#[derive(Resource, Default)]
pub struct Flipbooks {
    /// Atlas → flipbook (None = not converted: poster only).
    by_atlas: HashMap<String, Option<Flipbook>>,
    pub playing: usize,
}

impl Flipbooks {
    fn get(&mut self, atlas: &str, movies: &std::path::Path, roots: &crate::world::Roots) -> Option<&mut Flipbook> {
        self.by_atlas
            .entry(atlas.to_owned())
            .or_insert_with(|| {
                let dir = movies.join(atlas);
                let json: FlipbookJson = serde_json::from_str(&std::fs::read_to_string(dir.join("flipbook.json")).ok()?).ok()?;
                let Some(prefix) = roots.prefix(&dir) else {
                    warn!("objects: flipbook {} is not under a registered asset root", dir.display());
                    return None;
                };
                info!("objects: portrait flipbook {atlas}: {} frames @ {} fps, {} pages", json.frame_count, json.fps, json.pages.len());
                let n = json.pages.len();
                Some(Flipbook { json, prefix, pages: vec![None; n], used: vec![0.0; n] })
            })
            .as_mut()
    }
}

/// Where converted movies live for a world dir: `<build cache>/movies/Atlas`
/// (`OPENHL_MOVIES_DIR` overrides, e.g. a test conversion).
pub fn movies_dir(asset_dir: &std::path::Path) -> PathBuf {
    if let Some(d) = std::env::var_os("OPENHL_MOVIES_DIR") {
        return PathBuf::from(d);
    }
    // The runtime world sits one level deeper (`<build cache>/rt_vN/world`) than the legacy
    // hlconv world (`<build cache>/world`): the converted movies live in `<build cache>/movies`.
    let mut dir = asset_dir.parent();
    let mut build_cache = None;
    while let Some(d) = dir {
        let m = d.join("movies").join("Atlas");
        if m.is_dir() {
            return m;
        }
        build_cache = Some(d);
        dir = d.parent().filter(|p| p.file_name().is_some_and(|n| n != "cache"));
    }
    // Nothing converted yet: where the background converter (`crate::video_convert`) will write,
    // `<cache>/<build>/movies/Atlas` (the topmost directory below `cache`).
    build_cache.or(asset_dir.parent()).unwrap_or(asset_dir).join("movies").join("Atlas")
}

/// Per-canvas playback state.
#[derive(Component, Default)]
pub struct VideoPlayback {
    frame: Option<u32>,
    page: Option<usize>,
}

pub(super) fn play(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<super::ObjectSettings>,
    clock: Res<super::behave::AmbientClock>,
    roots: Option<Res<crate::world::Roots>>,
    server: Res<AssetServer>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut books: ResMut<Flipbooks>,
    converted: Option<Res<crate::video_convert::VideoConvertDone>>,
    mut surfaces: Query<(Entity, &VideoSurface, &GlobalTransform, Option<&mut VideoPlayback>, Option<&PaintingCanvas>)>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    mut paint: ResMut<Assets<PaintingMaterial>>,
) {
    // Idle canvases show the source's poster (whatever chain texture streaming has swapped in).
    for (_, vs, _, pb, canvas) in &surfaces {
        if pb.is_none_or(|p| p.frame.is_none())
            && let Some(twin) = canvas.and_then(|c| c.twin.as_ref())
        {
            mirror_poster(&mats, &mut paint, &vs.material, twin);
        }
    }
    if !settings.video {
        return; // perf A/B only (`OPENHL_VIDEO=0`): posters stay static, no per-frame scan/sort
    }
    // Atlases the background converter finished: forget the cached "no flipbook" answer so they start.
    if let Some(c) = converted.as_ref().and_then(|c| c.0.lock().ok()).filter(|d| !d.is_empty()).as_deref_mut() {
        for a in c.drain(..) {
            books.by_atlas.remove(&a);
        }
    }
    let Some(roots) = roots else { return };
    let Some((cam, fwd)) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| (t.translation(), t.forward().as_vec3())) else { return };
    let real = time.elapsed_secs();
    // The shared ambient clock: every client shows a portrait at the same frame.
    let t = clock.now(&time, &settings);
    let mut playing = 0;
    let looks_at = |to: Vec3| to.length() < 3.0 || to.normalize_or_zero().dot(fwd) > VIEW_COS;
    let nearest = pick_playing(
        surfaces
            .iter()
            .map(|(e, _, gt, pb, _)| {
                let to = gt.translation() - cam;
                Slot { e, dist: to.length(), in_view: looks_at(to), playing: pb.is_some_and(|p| p.frame.is_some()) }
            })
            .collect(),
        slot_keep(),
    );
    for (e, vs, gt, pb, canvas) in &mut surfaces {
        let twin = canvas.and_then(|c| c.twin.clone());
        let near = nearest.contains(&e);
        // In view? (a painting behind the camera keeps its last frame and costs nothing)
        let to = gt.translation() - cam;
        let in_view = near && looks_at(to);
        let book = if near { books.get(&vs.atlas, &vs.movies_dir, &roots) } else { None };
        let Some(book) = book else {
            // Poster still (the fallback): restore it if this canvas was playing.
            if let Some(mut pb) = pb
                && pb.frame.is_some()
            {
                pb.frame = None;
                pb.page = None;
                match &twin {
                    Some(t) => mirror_poster(&mats, &mut paint, &vs.material, t),
                    None => {
                        if let Some(mut m) = mats.get_mut(&vs.material) {
                            m.base_color_texture = Some(vs.poster.clone());
                            m.uv_transform = cell_affine(vs.cell, Vec2::ONE, Vec2::ZERO, Vec2::ONE);
                        }
                    }
                }
            }
            continue;
        };
        let Some(mut pb) = pb else {
            commands.entity(e).insert(VideoPlayback::default());
            continue;
        };
        if !in_view {
            continue;
        }
        let j = &book.json;
        let frames = j.frame_count.max(1);
        let fps = j.fps.max(1.0) as f64;
        // Farther canvases step at a fraction of the flipbook rate (their tile is a few pixels).
        let dist = to.length();
        let step = if dist > QUARTER_M { 4 } else if dist > HALF_M { 2 } else { 1 };
        let frame = ((((t + vs.phase as f64 * j.frame_count as f64 / fps) * fps) as u64 / step * step) % frames as u64) as u32;
        let page = (frame / j.frames_per_page.max(1)) as usize;
        // Keep this page and the next loading.
        for p in [page, (page + 1) % j.pages.len().max(1)] {
            book.used[p] = real;
            if book.pages.get(p).is_some_and(Option::is_none) {
                let path = format!("{}{}", book.prefix, j.pages[p]);
                // Baseline frame-time pass (RAM): a page is only swapped into the canvas material, so
                // the decoded 11 MB main-world copy is dropped after the upload (it stayed for good:
                // ~20 pages, ~220 MiB in the Great Hall / Hogsmeade). `OPENHL_VIDEO_PAGE_CPU=1`: keep it.
                book.pages[p] = Some(if keep_page_cpu() {
                    server.load(path)
                } else {
                    server.load_builder().with_settings(|s: &mut bevy::image::ImageLoaderSettings| s.asset_usage = bevy::asset::RenderAssetUsages::RENDER_WORLD).load(path)
                });
            }
        }
        let Some(img) = book.pages.get(page).cloned().flatten().filter(|h| server.is_loaded(h)) else { continue };
        playing += 1;
        if pb.frame == Some(frame) {
            continue;
        }
        let slot = frame % j.frames_per_page.max(1);
        let tile = Vec2::from(j.tile);
        let origin = Vec2::new((slot % j.cols.max(1)) as f32, (slot / j.cols.max(1)) as f32) * tile;
        let uv = cell_affine(vs.cell, tile, origin, Vec2::from(j.page_size));
        let new_page = pb.page != Some(page);
        if let Some(t) = &twin {
            if let Some(mut m) = paint.get_mut(t) {
                if new_page {
                    m.base.base_color_texture = Some(img);
                }
                m.base.uv_transform = uv;
            }
        } else if let Some(mut m) = mats.get_mut(&vs.material) {
            if new_page {
                m.base_color_texture = Some(img);
            }
            m.uv_transform = uv;
        }
        pb.frame = Some(frame);
        pb.page = Some(page);
    }
    books.playing = playing;
    // Release pages nobody has shown for a while (a canvas still showing one holds its own handle
    // in its material until it moves to the next page).
    for b in books.by_atlas.values_mut().flatten() {
        for (i, p) in b.pages.iter_mut().enumerate() {
            if p.is_some() && real - b.used[i] > PAGE_KEEP_S {
                *p = None;
            }
        }
    }
}

/// A playing canvas keeps its slot until a waiting one is this much closer, and plays on to this
/// much past [`PLAY_RADIUS_M`].
const SLOT_KEEP_M: f32 = 2.0;

/// A canvas asking for one of the [`MAX_PLAYING`] slots.
struct Slot {
    e: Entity,
    dist: f32,
    in_view: bool,
    /// It shows a flipbook frame now.
    playing: bool,
}

/// rc180 (owner rc178: "some paintings flicker or don't move"): which canvases play. Before, the
/// [`MAX_PLAYING`] nearest by distance alone: canvases behind the camera held slots while ones in
/// view beyond the tenth showed the still poster, and two canvases at the same distance (facing
/// across a corridor, walked down its middle) swapped ranks frame to frame, the loser snapping back
/// to the poster each time. Now canvases in view come first, and a playing canvas keeps its slot
/// (and plays a little past the radius) until a waiting one is clearly closer. `keep` false
/// (`OPENHL_VIDEO_SLOT_KEEP=0`): the nearest by distance, as before rc180.
fn pick_playing(mut c: Vec<Slot>, keep: bool) -> Vec<Entity> {
    let bonus = |s: &Slot| if keep && s.playing { SLOT_KEEP_M } else { 0.0 };
    c.retain(|s| s.dist < PLAY_RADIUS_M + bonus(s));
    c.sort_by(|a, b| {
        let first = |s: &Slot| keep && !s.in_view;
        first(a).cmp(&first(b)).then((a.dist - bonus(a)).total_cmp(&(b.dist - bonus(b))))
    });
    c.into_iter().take(MAX_PLAYING).map(|s| s.e).collect()
}

/// `OPENHL_VIDEO_SLOT_KEEP=0`: [`pick_playing`] picks by distance alone (before rc180).
fn slot_keep() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VIDEO_SLOT_KEEP").map_or(true, |v| v != "0"))
}

/// The twin shows the source's poster and cell UV (only written when they differ).
fn mirror_poster(mats: &Assets<StandardMaterial>, paint: &mut Assets<PaintingMaterial>, source: &Handle<StandardMaterial>, twin: &Handle<PaintingMaterial>) {
    let (Some(src), Some(cur)) = (mats.get(source), paint.get(twin)) else { return };
    if cur.base.base_color_texture == src.base_color_texture && cur.base.uv_transform == src.uv_transform {
        return;
    }
    let (tex, uv) = (src.base_color_texture.clone(), src.uv_transform);
    if let Some(mut m) = paint.get_mut(twin) {
        m.base.base_color_texture = tex;
        m.base.uv_transform = uv;
    }
}

/// UV = (origin + tile · (cell.zw + cell.xy · uv)) / page.
fn cell_affine(cell: Vec4, tile: Vec2, origin: Vec2, page: Vec2) -> Affine2 {
    let scale = tile * Vec2::new(cell.x, cell.y) / page;
    let offset = (origin + tile * Vec2::new(cell.z, cell.w)) / page;
    Affine2::from_scale_angle_translation(scale, 0.0, offset)
}

/// `OPENHL_VIDEO_PAGE_CPU=1`: flipbook pages keep their main-world copy (before the frame-time pass).
fn keep_page_cpu() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VIDEO_PAGE_CPU").is_ok_and(|v| v == "1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B0001: `play` (both material stores, the canvas query) initialises in a World.
    #[test]
    fn play_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(play);
        s.initialize(&mut w);
    }

    /// rc180: canvases in view take the slots before nearer ones behind the camera; two canvases at the
    /// same distance no longer trade a slot (the playing one keeps it until the other is 2 m closer);
    /// a playing canvas plays a little past the radius; `keep` false is the old nearest-ten rule.
    #[test]
    fn playing_slots_go_to_canvases_in_view_and_stay_put() {
        let mut w = World::new();
        let es: Vec<Entity> = (0..MAX_PLAYING + 2).map(|_| w.spawn_empty().id()).collect();
        let slot = |i: usize, dist: f32, in_view: bool, playing: bool| Slot { e: es[i], dist, in_view, playing };
        // Ten canvases behind the camera at 2-11 m, two in view at 15 m: both in-view ones play.
        let mut c: Vec<Slot> = (0..MAX_PLAYING).map(|i| slot(i, 2.0 + i as f32, false, false)).collect();
        c.push(slot(MAX_PLAYING, 15.0, true, false));
        c.push(slot(MAX_PLAYING + 1, 15.0, true, false));
        let got = pick_playing(c, true);
        assert!(got.contains(&es[MAX_PLAYING]) && got.contains(&es[MAX_PLAYING + 1]), "{got:?}");
        assert_eq!(got.len(), MAX_PLAYING);
        // The tenth slot: a playing canvas at 10.3 m against a waiting one at 10.0 m keeps it.
        let fill = |extra: Vec<Slot>| {
            let mut c: Vec<Slot> = (0..MAX_PLAYING - 1).map(|i| slot(i, 1.0 + i as f32 * 0.5, true, true)).collect();
            c.extend(extra);
            c
        };
        let got = pick_playing(fill(vec![slot(MAX_PLAYING, 10.3, true, true), slot(MAX_PLAYING + 1, 10.0, true, false)]), true);
        assert!(got.contains(&es[MAX_PLAYING]) && !got.contains(&es[MAX_PLAYING + 1]));
        // ...until the waiting one is clearly closer.
        let got = pick_playing(fill(vec![slot(MAX_PLAYING, 13.0, true, true), slot(MAX_PLAYING + 1, 10.0, true, false)]), true);
        assert!(!got.contains(&es[MAX_PLAYING]) && got.contains(&es[MAX_PLAYING + 1]));
        // Radius: a playing canvas at 23 m plays on, a waiting one at 23 m does not start.
        assert_eq!(pick_playing(vec![slot(0, PLAY_RADIUS_M + 1.0, true, true)], true), vec![es[0]]);
        assert!(pick_playing(vec![slot(0, PLAY_RADIUS_M + 1.0, true, false)], true).is_empty());
        // Old rule: nearest by distance only.
        let mut c: Vec<Slot> = (0..MAX_PLAYING).map(|i| slot(i, 2.0 + i as f32, false, false)).collect();
        c.push(slot(MAX_PLAYING, 15.0, true, false));
        assert!(!pick_playing(c, false).contains(&es[MAX_PLAYING]));
    }

    /// The poster mirror copies the source's texture and UV once, then leaves the twin alone.
    #[test]
    fn mirror_poster_writes_only_on_change() {
        let mut mats = Assets::<StandardMaterial>::default();
        let mut paint = Assets::<PaintingMaterial>::default();
        let poster: Handle<Image> = bevy::asset::uuid_handle!("6f0e2a1b-7c3d-4e5f-8a9b-0c1d2e3f4a5b");
        let src = mats.add(StandardMaterial { base_color_texture: Some(poster.clone()), uv_transform: Affine2::from_scale(Vec2::splat(0.5)), ..default() });
        let twin = paint.add(PaintingMaterial { base: StandardMaterial::default(), extension: crate::hlmaterial::layers::painting_ext_for_tests() });
        mirror_poster(&mats, &mut paint, &src, &twin);
        let m = paint.get(&twin).unwrap();
        assert_eq!(m.base.base_color_texture, Some(poster));
        assert_eq!(m.base.uv_transform, Affine2::from_scale(Vec2::splat(0.5)));
    }
}
