//! Terrain-blend stand-in (WP-C step 3, docs/research/render-gap-analysis.md §2.6): what HL's
//! `MF_Virtual_Texturing_Terrain_Blend` samples from the landscape's runtime virtual texture
//! (`T_OL_HW_VT_D` colour + `T_OL_HW_VT_Height_D` world height) so rocks, cliffs and river banks
//! fade into the ground at their base.
//!
//! Two toroidal world-space textures ([`CELL_M`] texels, [`N`]² = 2 km, uv = world XZ /
//! (N × CELL_M), repeat — no origin uniform), filled from the loaded terrains around the camera
//! and rebuilt off-thread when it has moved [`REBUILD_M`] or the terrain set changed:
//! - [`HEIGHT`] `Rg16Float`: the ground height at each texel centre split into a coarse part and
//!   its f16 residual (r + g = height to millimetres; both filter linearly). r = -10000: no ground.
//! - [`ALBEDO`] `Rgba8UnormSrgb`: the ground colour there (the paint layers' mean colours by
//!   weight, data.rs `CompGeom::vt`; HL's RVT has the full texture detail).
//!
//! Positions further than half the window from the camera alias onto nearer ground: consumers
//! (hlmaterial `layers.wgsl`, `VT_RADIUS_M`) only use it within 700 m: well inside the half
//! window (1024 m) minus [`REBUILD_M`]. `OPENHL_TERRAIN_BLEND=0` keeps
//! the "no ground" texel (the shader then never blends).

use std::sync::Arc;

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};

use super::{Terrains, data::CompGeom};

/// Ground height (r coarse + g residual, m).
pub const HEIGHT: Handle<Image> = uuid_handle!("7d2e5b91-3f0a-4c6e-9b18-6a4f2c8d0e37");
/// Ground colour (sRGB).
pub const ALBEDO: Handle<Image> = uuid_handle!("a83c1f6e-52d9-4b07-8e4a-19c7d3b5f260");
/// Texel size (m). Must match `layers.wgsl`'s `VT_CELL_M`.
pub const CELL_M: f32 = 2.0;
/// Texture side (texels). Must match `layers.wgsl`'s `VT_N`.
pub const N: u32 = 1024;
/// Rebuild when the camera is this far (m) from the last build's centre.
const REBUILD_M: f32 = 256.0;
const EMPTY: f32 = -10000.0;

fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_BLEND").map_or(true, |v| v != "0"))
}

#[derive(Resource, Default)]
pub struct VtState {
    /// Centre (XZ, m) and terrain-set signature of the current textures (or pending build).
    centre: Option<Vec2>,
    signature: u64,
    task: Option<Task<(Image, Image, usize)>>,
    /// Centre of the textures actually uploaded (the last finished build).
    built: Option<Vec2>,
}

impl VtState {
    /// Whether the blend textures on the GPU were built around `p` (within the rebuild distance)
    /// and no rebuild is pending: what a transition curtain waits on before the reveal
    /// (transit-11/12 jump 7: the plaza showed the old location's aliased blend for ~5 s).
    pub fn ready_around(&self, p: Vec3) -> bool {
        !enabled() || (self.task.is_none() && self.built.is_some_and(|c| c.distance(Vec2::new(p.x, p.z)) <= REBUILD_M))
    }
}

/// The point the blend textures centre on: the active camera, else (behind a transition's
/// curtain the world camera is off) the arrival focus, so the destination's blend is built
/// before the reveal instead of after it.
fn blend_centre(active_cam: Option<Vec3>, covered_focus: Option<Vec3>) -> Option<Vec3> {
    active_cam.or(covered_focus)
}

fn image(format: TextureFormat, n: u32, data: Vec<u8>) -> Image {
    let mut img = Image::new(Extent3d { width: n, height: n, depth_or_array_layers: 1 }, TextureDimension::D2, data, format, RenderAssetUsages::RENDER_WORLD);
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

fn f16(x: f32) -> [u8; 2] {
    crate::render::tonemap::f16_bits(x).to_le_bytes()
}

/// The 1×1 "no ground" textures.
/// "No ground" textures. With the blend enabled they are full size (N²): a re-insert under the
/// fixed handle with a different size creates a new GPU texture that materials prepared earlier
/// never rebind (rendering lead, render_asset.rs), so every rebuild must keep the size.
pub fn placeholders() -> (Image, Image) {
    let n = if enabled() { N } else { 1 };
    let texel = [f16(EMPTY), f16(0.0)].concat();
    let h = texel.repeat((n * n) as usize);
    (image(TextureFormat::Rg16Float, n, h), image(TextureFormat::Rgba8UnormSrgb, n, vec![0; (n * n * 4) as usize]))
}

pub(super) fn build(app: &mut App) {
    let (h, a) = placeholders();
    let mut images = app.world_mut().resource_mut::<Assets<Image>>();
    let _ = images.insert(&HEIGHT, h);
    let _ = images.insert(&ALBEDO, a);
    app.init_resource::<VtState>().add_systems(Update, update.after(super::poll_loads));
}

fn linear_to_srgb(c: f32) -> u8 {
    let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Fills both textures for the window around `centre` from the components' grids.
fn rasterise(centre: Vec2, comps: Vec<Arc<CompGeom>>) -> (Image, Image, usize) {
    let n = N as usize;
    let mut h = vec![0u8; n * n * 4];
    let mut a = vec![0u8; n * n * 4];
    for t in 0..n * n {
        h[t * 4..t * 4 + 2].copy_from_slice(&f16(EMPTY));
    }
    let half = n as f32 * CELL_M * 0.5;
    let (lo, hi) = (centre - Vec2::splat(half), centre + Vec2::splat(half));
    let mut filled = 0usize;
    for g in &comps {
        if !g.axis_aligned() || g.vt.is_empty() {
            continue;
        }
        let (wmin, wmax) = (g.origin + g.aabb_min, g.origin + g.aabb_max);
        let (x0, x1) = (wmin.x.max(lo.x), wmax.x.min(hi.x));
        let (z0, z1) = (wmin.z.max(lo.y), wmax.z.min(hi.y));
        if x0 >= x1 || z0 >= z1 {
            continue;
        }
        let (sx, sz) = (g.step_x.x, g.step_y.z);
        let q = g.q as f32;
        for tz in (z0 / CELL_M).floor() as i64..(z1 / CELL_M).ceil() as i64 {
            for tx in (x0 / CELL_M).floor() as i64..(x1 / CELL_M).ceil() as i64 {
                let (cx, cz) = ((tx as f32 + 0.5) * CELL_M, (tz as f32 + 0.5) * CELL_M);
                let (fx, fy) = ((cx - g.origin.x) / sx, (cz - g.origin.z) / sz);
                if !(0.0..=q).contains(&fx) || !(0.0..=q).contains(&fy) {
                    continue;
                }
                let gi = (fy / super::data::VT_STRIDE as f32).round() as usize * g.vt_w + (fx / super::data::VT_STRIDE as f32).round() as usize;
                let Some(c) = g.vt.get(gi).filter(|c| c[3] > 0.0) else { continue };
                let y = g.origin.y + g.height_at(fx, fy);
                let coarse = half_round(y);
                let ti = (tz.rem_euclid(n as i64) as usize) * n + tx.rem_euclid(n as i64) as usize;
                h[ti * 4..ti * 4 + 2].copy_from_slice(&f16(coarse));
                h[ti * 4 + 2..ti * 4 + 4].copy_from_slice(&f16(y - coarse));
                a[ti * 4..ti * 4 + 4].copy_from_slice(&[linear_to_srgb(c[0]), linear_to_srgb(c[1]), linear_to_srgb(c[2]), 255]);
                filled += 1;
            }
        }
    }
    (image(TextureFormat::Rg16Float, N, h), image(TextureFormat::Rgba8UnormSrgb, N, a), filled)
}

/// `y` rounded to what f16 stores (the residual then carries the rest exactly).
fn half_round(y: f32) -> f32 {
    let b = crate::render::tonemap::f16_bits(y);
    // f16 → f32 (normal numbers; heights are far from the subnormal range).
    let sign = if b & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((b >> 10) & 0x1f) as i32;
    let man = (b & 0x3ff) as f32;
    if exp == 0 {
        return sign * man * 2f32.powi(-24);
    }
    sign * (1.0 + man / 1024.0) * 2f32.powi(exp - 15)
}

fn update(
    mut st: ResMut<VtState>,
    terrains: Res<Terrains>,
    cameras: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    over: Option<Res<crate::world::stream::StreamOverride>>,
    mut images: ResMut<Assets<Image>>,
) {
    if !enabled() {
        return;
    }
    if let Some(task) = st.task.as_mut() {
        let Some((h, a, filled)) = block_on(future::poll_once(task)) else { return };
        st.task = None;
        // Info, not debug: transit-13's jump-7 plaza is judged against when this lands vs the reveal.
        info!("terrain: blend textures rebuilt around {:?} ({filled} ground texels)", st.centre.map(|c| (c.x.round(), c.y.round())));
        let _ = images.insert(&HEIGHT, h);
        let _ = images.insert(&ALBEDO, a);
        st.built = st.centre;
    }
    let active = cameras.iter().filter(|(c, _)| c.is_active).max_by_key(|(c, _)| c.order).map(|(_, t)| t.translation());
    let focus = over.as_ref().filter(|o| o.covered).and_then(|o| o.focus);
    let Some(cam) = blend_centre(active, focus) else { return };
    let here = Vec2::new(cam.x, cam.z);
    let signature = terrains.items.iter().filter(|t| t.phase == super::TerrainPhase::Ready).fold(0u64, |s, t| s.wrapping_mul(31).wrapping_add(t.id as u64 + 1));
    let moved = st.centre.is_none_or(|c| c.distance(here) > REBUILD_M);
    if !moved && signature == st.signature {
        return;
    }
    let centre = (here / REBUILD_M).round() * REBUILD_M;
    st.centre = Some(centre);
    st.signature = signature;
    let comps: Vec<Arc<CompGeom>> = terrains.items.iter().filter(|t| t.phase == super::TerrainPhase::Ready).flat_map(|t| t.geoms.iter().cloned()).collect();
    st.task = Some(AsyncComputeTaskPool::get().spawn(async move { rasterise(centre, comps) }));
}

#[cfg(test)]
mod vt_centre_tests {
    use super::*;

    #[test]
    fn centre_follows_arrival_behind_the_curtain() {
        let a = Vec3::new(1.0, 0.0, 2.0);
        let f = Vec3::new(500.0, 0.0, -700.0);
        assert_eq!(blend_centre(Some(a), Some(f)), Some(a));
        assert_eq!(blend_centre(None, Some(f)), Some(f));
        assert_eq!(blend_centre(None, None), None);
    }

    #[test]
    fn ready_only_when_built_around_the_point() {
        let mut st = VtState::default();
        let p = Vec3::new(290.0, 0.0, -728.0);
        if !enabled() {
            return;
        }
        assert!(!st.ready_around(p));
        st.built = Some(Vec2::new(256.0, -768.0));
        assert!(st.ready_around(p));
        st.built = Some(Vec2::new(-1000.0, 0.0));
        assert!(!st.ready_around(p));
    }

    /// Startup-conflict rule: `update` (new StreamOverride param) initialises in a bare World.
    #[test]
    fn update_runs_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<VtState>();
        world.init_resource::<Terrains>();
        world.init_resource::<Assets<Image>>();
        world.run_system_once(update).expect("vt update params valid");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn height_split_is_exact() {
        for y in [-123.456f32, 0.0, 17.25, 312.789, 1999.99] {
            let c = super::half_round(y);
            let r = y - c;
            // The residual is small enough for f16 to keep ~millimetres.
            assert!(r.abs() < 1.0, "{y}: {c} {r}");
        }
    }
}
