//! Far terrain shadows (WP-FL3, docs/research/flight-rendering.md §1.2, C3).
//!
//! HL draws the sun's shadow of the landscape far beyond its 45 m cascades: a far cascade to
//! 2 km for `bCastFarShadow` primitives (the landscape components set it) plus heightfield
//! distance-field shadows to 1 km (`r.DistanceFieldShadowing`, landscape only). Without them a
//! broom view of the valleys has no hill or cliff shadows beyond our cascades (60 m on High), and
//! the ground reads flat.
//!
//! Ours is the heightfield analogue of the DF shadow: the world's landscape heights (every
//! `terrain.json` of the world, the files the terrain renderer streams) are rasterised once per
//! world into a max-height texture with [`CELL_M`] texels, addressed toroidally in world space
//! (uv = world XZ / (N × CELL_M), repeat), so no origin or uniform is needed and the whole world
//! fits in one period. `terrain.wgsl` marches it toward the sun beyond the sun's last cascade and
//! takes the occluded share of the sun's diffuse term away. Rebuilt off-thread when the world
//! changes. `OPENHL_TERRAIN_HEIGHT_SHADOW=0` turns it off (the texture stays a "no terrain" texel).

use std::path::{Path, PathBuf};

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};

use crate::render::gi_terrain::HeightGrid;

/// The height texture every terrain material binds (replaced in place when a world's grid is built).
pub const HEIGHT_TEXTURE: Handle<Image> = uuid_handle!("2b7f4d3a-9c51-4e0b-8a77-5d1c6e2f9a14");

/// `openhl::height_shadow` (heightshadow.wgsl): the binding-free march helpers terrain.wgsl and
/// hlmaterial's layers.wgsl (rocks) share.
pub const SHADER: Handle<Shader> = uuid_handle!("c4a1e9d2-6b37-4f80-9e15-2d8b7c3f0a61");

/// Texel size (m). Must match `terrain.wgsl`'s `HS_CELL_M`.
pub const CELL_M: f32 = 8.0;
/// Largest texture side (16 km period at 8 m).
const MAX_N: u32 = 2048;
/// "No landscape" height: the march never hits it.
const EMPTY: f32 = -10000.0;

fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_HEIGHT_SHADOW").map_or(true, |v| v != "0"))
}

/// rc182 (owner: far hillsides black at a low, clouded sun, lit once near): the far shadow takes
/// away the sun term exactly as Bevy added it (cloud cookie, atmosphere transmittance, Burley,
/// contact shadow) and never on top of the last cascade's own shadow (`hs_sun_loss_pbr`).
/// `OPENHL_HS_SUN_MATCH=0`: the pre-rc182 loss (albedo / pi x NoL x colour, `hs_sun_loss`).
fn sun_match() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HS_SUN_MATCH").is_ok_and(|v| v.trim() == "0"))
}

const SUN_MATCH_ON: &str = "const HS_SUN_MATCH: bool = true;";

/// heightshadow.wgsl with [`sun_match`] applied (and [`shader_salt`]).
fn shader_source(sun_match: bool) -> String {
    let src = include_str!("heightshadow.wgsl");
    let src = if sun_match { src.to_owned() } else { src.replacen(SUN_MATCH_ON, "const HS_SUN_MATCH: bool = false;", 1) };
    salted(src, shader_salt())
}

const MAX_M_LINE: &str = "const HS_MAX_M: f32 = 1000.0;";

/// rc185-load, test runs only: `OPENHL_SHADER_SALT=<1..999>` moves the far shadow's march limit by
/// salt mm (invisible), which changes the compiled code of every terrain / layers pipeline that
/// imports this module, i.e. what a release that edits a shared shader does to the driver's cache
/// (each salt compiles cold once). Unset / 0: the shader as shipped.
fn shader_salt() -> u32 {
    std::env::var("OPENHL_SHADER_SALT").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|s| (1..1000).contains(s)).unwrap_or(0)
}

fn salted(src: String, salt: u32) -> String {
    if salt == 0 { src } else { src.replacen(MAX_M_LINE, &format!("const HS_MAX_M: f32 = 1000.{salt:03};"), 1) }
}

#[derive(Resource, Default)]
struct HeightShadow {
    /// World dir the current texture (or pending build) is for.
    dir: Option<PathBuf>,
    task: Option<Task<Option<(Image, String)>>>,
}

/// The texture keeps one size for the whole session while enabled ([`MAX_N`]²; 8 MiB): a size
/// change makes the render world create a new texture + view, and every material that already
/// bound the old view (terrain tiles, rocks) would keep sampling it, i.e. no far shadow on
/// anything prepared before the grid landed, and the old texture leaks (render-11 leak hunt).
/// Same size → the upload writes into the existing texture in place.
fn empty_image() -> Image {
    if enabled() { height_image(MAX_N, vec![EMPTY; (MAX_N * MAX_N) as usize]) } else { height_image(1, vec![EMPTY]) }
}

pub(super) fn build(app: &mut App) {
    let placeholder = empty_image();
    if let Err(e) = app.world_mut().resource_mut::<Assets<Image>>().insert(&HEIGHT_TEXTURE, placeholder) {
        error!("terrain: could not register the height-shadow texture: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, Shader::from_wgsl(shader_source(sun_match()), "openhl/terrain/heightshadow.wgsl")) {
        error!("terrain: could not register heightshadow.wgsl: {e}");
    }
    app.init_resource::<HeightShadow>().add_systems(Update, update);
}

fn height_image(n: u32, h: Vec<f32>) -> Image {
    let data: Vec<u8> = h.iter().flat_map(|v| crate::render::tonemap::f16_bits(*v).to_le_bytes()).collect();
    let mut img = Image::new(
        Extent3d { width: n, height: n, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::R16Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

/// Every `terrain.json` of a world dir (the root's and each region tier's), without reading them.
fn terrain_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let root = dir.join(super::LAYER_FILE);
    if root.is_file() {
        out.push(root);
    }
    if let Ok(regions) = std::fs::read_dir(dir.join("regions")) {
        for r in regions.flatten() {
            if let Ok(tiers) = std::fs::read_dir(r.path()) {
                for t in tiers.flatten() {
                    let f = t.path().join(super::LAYER_FILE);
                    if f.is_file() {
                        out.push(f);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// World XZ bounds of every landscape file (`bounds` in terrain.json).
fn world_bounds(files: &[PathBuf]) -> Option<(Vec2, Vec2)> {
    #[derive(serde::Deserialize)]
    struct B {
        min: [f32; 3],
        max: [f32; 3],
    }
    #[derive(serde::Deserialize)]
    struct J {
        bounds: B,
    }
    let mut lo = Vec2::splat(f32::MAX);
    let mut hi = Vec2::splat(f32::MIN);
    for f in files {
        let Ok(j) = std::fs::read(f).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<J>(&b)?)) else { continue };
        lo = lo.min(Vec2::new(j.bounds.min[0], j.bounds.min[2]));
        hi = hi.max(Vec2::new(j.bounds.max[0], j.bounds.max[2]));
    }
    (lo.x <= hi.x).then_some((lo, hi))
}

/// Builds the toroidal max-height texture for a world dir (background task).
fn build_grid(dir: PathBuf) -> Option<(Image, String)> {
    let t0 = std::time::Instant::now();
    let files = terrain_files(&dir);
    let (lo, hi) = world_bounds(&files)?;
    let extent = (hi - lo).max_element();
    // Always MAX_N (see `empty_image`): the 16 km period holds every HL world.
    let n = MAX_N;
    if extent > n as f32 * CELL_M {
        warn!("terrain: height shadow covers {:.0} m of a {extent:.0} m landscape (texture capped at {n}²)", n as f32 * CELL_M);
    }
    let grid = HeightGrid::build(&files, lo, hi)?;
    let mut h = vec![EMPTY; (n * n) as usize];
    let (x0, z0) = ((lo.x / CELL_M).floor() as i64, (lo.y / CELL_M).floor() as i64);
    let (x1, z1) = ((hi.x / CELL_M).ceil() as i64, (hi.y / CELL_M).ceil() as i64);
    let mut filled = 0usize;
    for tz in z0..z1 {
        for tx in x0..x1 {
            // Texel (tx, tz) covers world [tx, tx+1) × [tz, tz+1) × CELL_M; its max height.
            let p = Vec2::new(tx as f32, tz as f32) * CELL_M;
            let m = grid.max_over(p, p + Vec2::splat(CELL_M));
            if m.is_finite() {
                let (ix, iz) = (tx.rem_euclid(n as i64) as u32, tz.rem_euclid(n as i64) as u32);
                h[(iz * n + ix) as usize] = m;
                filled += 1;
            }
        }
    }
    let msg = format!(
        "terrain: height shadow {n}² at {CELL_M} m ({} landscape components, {filled} texels) in {:.0} ms",
        grid.components,
        t0.elapsed().as_secs_f32() * 1000.0
    );
    Some((height_image(n, h), msg))
}

fn update(stream: Option<Res<crate::world::stream::WorldStream>>, mut st: ResMut<HeightShadow>, mut images: ResMut<Assets<Image>>) {
    if !enabled() {
        return;
    }
    if let Some(task) = st.task.as_mut() {
        let Some(done) = block_on(future::poll_once(task)) else { return };
        st.task = None;
        match done {
            Some((img, msg)) => {
                info!("{msg}");
                let _ = images.insert(&HEIGHT_TEXTURE, img);
            }
            None => {
                info!("terrain: no landscape for the height shadow");
                let _ = images.insert(&HEIGHT_TEXTURE, empty_image());
            }
        }
    }
    let Some(ws) = stream else { return };
    if st.dir.as_deref() == Some(ws.dir.as_path()) {
        return;
    }
    st.dir = Some(ws.dir.clone());
    let dir = ws.dir.clone();
    // A pending build for the previous world is dropped (cancelled) here.
    st.task = Some(AsyncComputeTaskPool::get().spawn(async move { build_grid(dir) }));
}

#[cfg(test)]
mod tests {
    /// rc182: the escape flips exactly the one switch constant; the default source is the file.
    #[test]
    fn sun_match_escape_flips_the_constant() {
        let on = super::shader_source(true);
        assert_eq!(on.matches(super::SUN_MATCH_ON).count(), 1);
        let off = super::shader_source(false);
        assert!(!off.contains(super::SUN_MATCH_ON));
        assert_eq!(off.matches("const HS_SUN_MATCH: bool = false;").count(), 1);
        assert_eq!(on.len() + 1, off.len());
    }

    /// rc185-load: the test salt changes exactly the march limit's literal; 0 leaves the file.
    #[test]
    fn shader_salt_changes_only_the_march_limit() {
        let src = include_str!("heightshadow.wgsl").to_owned();
        assert_eq!(src.matches(super::MAX_M_LINE).count(), 1);
        assert_eq!(super::salted(src.clone(), 0), src);
        let s = super::salted(src.clone(), 7);
        assert!(s.contains("const HS_MAX_M: f32 = 1000.007;") && !s.contains(super::MAX_M_LINE));
        assert_eq!(s.len(), src.len() + 2);
    }

    /// Builds the height texture from the local cache's world (if present) and reports it:
    /// `cargo test -p client heightshadow -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn build_from_local_cache() {
        let Ok(base) = std::env::var("LOCALAPPDATA") else { return };
        let dir = std::path::Path::new(&base).join("OpenHL/cache/20773316/rt_v7/world");
        if !dir.is_dir() {
            return;
        }
        let (img, msg) = super::build_grid(dir).expect("landscape");
        println!("{msg}; texture {}x{}", img.width(), img.height());
        assert!(img.width() >= 64);
    }
}
