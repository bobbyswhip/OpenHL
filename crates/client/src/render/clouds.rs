//! Cloud layer + cloud shadows (cheap stand-in for HL's volumetric clouds).
//!
//! HL (research §6.2): `VolumetricCloudsComponent`, a ~442–658 m layer,
//! `CoverageChance` 0.715, ground shadows from a light-function material. Here:
//! - a 60 km plane at the layer base with [`CloudMaterial`]: per pixel a short
//!   ray march through the slab over a tileable noise texture drifting with the
//!   wind, lit by the sun (light march for self-shadowing, HG phase, powder) and
//!   a sky ambient term, faded out with distance;
//! - cloud shadows: an alpha-masked plane with the same noise and drift, on a
//!   render layer only the sun sees, so it casts into the sun's shadow cascades
//!   (i.e. within the shadow distance; hard-ish edges).
//!
//! `OPENHL_CLOUDS=0` disables both.
//!
//! **Cloud-shadow cookie (overcast-2 item 2, RC31).** HL's sun carries a cloud-shadow light function
//! (`M_CloudsLightFunction` over the weather map, `LightFunctionScale` 5 km, fade 10 km) everywhere,
//! not just inside the shadow cascades. With `pbr_light_textures` the sun gets a tiled
//! [`bevy::light::DirectionalLightTexture`] built from the same noise ([`CloudCookie`]): R8, baked
//! over a window around the camera (below), `1 - mask * (1 - shade / lit)` with HL's
//! `CloudShadowMinMax` remap (`weather::lighting`), drifting with the wind. The shaded
//! fraction is the drawn clouds' in every weather (day pass 2026-10-29, [`cookie_hl_cover`]; RC31-RC54
//! forced HL's preset coverage under overcast). It replaces the caster mesh;
//! `OPENHL_CLOUD_COOKIE=0` (or `OPENHL_BINDLESS=0`, which disables light textures) = the caster.
//!
//! **Aligned with the drawn clouds (RC32, rc32-fog-cloud Q2).** A directional cookie is an
//! orthographic lookup (`local_from_world * P`), so every point on one sun ray reads one texel. The
//! cookie is therefore baked as a *projection along the sun*: per texel, the point where its ray
//! crosses the shade height (35 % up the slab) and the drawn clouds' own mask there (same noise,
//! bilinear + repeat, wind drift and height lean as `clouds.wgsl`). The window is ~21 km
//! ([`COOKIE_HALF`]) around the camera, snapped to whole texels, rebaked off the main thread when the
//! camera, wind drift, sun or weather move it ([`CookieWindow`]); between bakes the light slides
//! against the wind drift. HL's 10 km light-function fade (`LightFunctionFadeDistance`) is baked in
//! (smoothstep 6..10 km from the camera, [`COOKIE_FADE`]), so the window border is unshadowed and
//! the tiled wrap is seamless. With the RC32 fog patch (`OPENHL_VOLFOG_LIGHT_TEXTURES`) the sun's
//! fog shafts sample it as well.
//!
//! Weather (atmos v7): HL's per-weather `D_VolumetricCloudsPresets` row reaches here as ratios
//! against the level's own layer ([`crate::weather::cloud_presets::CloudSky`], 1 = unchanged):
//! coverage, extinction, slab thickness (top) and wind. The shadow caster is rebuilt when the
//! coverage moves.

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    camera::visibility::RenderLayers,
    math::{DVec2, DVec3},
    mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology},
    pbr::{MaterialPipeline, MaterialPipelineKey},
    prelude::*,
    reflect::TypePath,
    render::render_resource::{
        AsBindGroup, Extent3d, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError, TextureDimension, TextureFormat,
    },
    shader::ShaderRef,
};

use super::{Quality, RenderSettings, SceneSky};

const CLOUD_SHADER: Handle<Shader> = uuid_handle!("4f1f7c2e-9a53-4d8e-b0a7-5c1e2d6f9a31");
/// Render layer holding the shadow-only cloud plane (the sun sees it, cameras don't).
pub const CLOUD_SHADOW_LAYER: usize = 7;

/// HL's layer (research §6.2), metres above the level origin.
const BASE: f32 = 450.0;
const TOP: f32 = 660.0;
/// HL `CoverageChance` 0.715, mapped to the fraction of sky covered.
const COVERAGE: f32 = 0.715 * 0.7;

/// Coverage, overridable for testing (OPENHL_CLOUD_COVER, 0..1).
fn coverage() -> f32 {
    super::sky::dev_f("OPENHL_CLOUD_COVER").unwrap_or(COVERAGE).clamp(0.0, 1.0)
}
/// Noise tile size (m) and extinction per metre inside a cloud.
const TILE: f32 = 4500.0;
const DENSITY: f32 = 0.06;
const WIND: Vec2 = Vec2::new(6.0, 2.5);
const HALF_SIZE: f32 = 30_000.0;
/// Clouds fade out between 0.4× and 1× this distance (no aerial perspective on transparents).
const FADE: f32 = 26_000.0;
/// Sky ambient on clouds per unit sun illuminance (≈ the GI sky model's zenith × 1.3).
const AMBIENT_K: f32 = 0.035 * 2.1 * 1.9;

pub fn enabled() -> bool {
    !std::env::var("OPENHL_CLOUDS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// The sun's cloud-shadow cookie instead of the caster mesh (module doc). Needs binding arrays
/// (Bevy's light textures ride the clustered-decal bindings), so `OPENHL_BINDLESS=0` keeps the caster.
pub fn cookie_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let off = |k: &str| std::env::var(k).is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"));
        !off("OPENHL_CLOUD_COOKIE") && !off("OPENHL_BINDLESS")
    })
}

/// HL's level cloud layer `CoverageChance` (the [`crate::weather::cloud_presets::CloudSky::cover`]
/// ratios are against it): the cookie's shaded fraction under overcast is this × the ratio.
const HL_LEVEL_COVERAGE: f32 = 0.715;
/// Cookie resolution over the window (RC32): ~20 m texels (cloud edges are soft over ~1 km);
/// High / Ultra ~10 m.
fn cookie_size(q: Quality) -> usize {
    if matches!(q, Quality::High | Quality::Ultra) { 2048 } else { 1024 }
}
/// The overcast at which the cookie's shaded fraction reaches HL's coverage (Overcast_01).
const COOKIE_FULL_AT: f32 = 0.2;

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct CloudParams {
    pub base: f32,
    pub top: f32,
    pub coverage: f32,
    pub density: f32,
    pub wind: Vec2,
    pub tile: f32,
    pub fade: f32,
    pub ambient: Vec4,
    /// Towards the light the clouds are lit by (sun by day, moon by night) and its
    /// linear RGB illuminance (Bevy lux; reddened near the horizon).
    pub light_dir: Vec4,
    pub light: Vec4,
    pub steps: u32,
    pub light_steps: u32,
    pub time: f32,
    /// Width of the coverage edge in noise units ([`EDGE_DAY`] .. [`EDGE_NIGHT`]).
    pub edge: f32,
    /// HL `OutputBlend` (`VolumetricClouds.usf`: `ScatteredLight *= OutputBlend` after the march;
    /// `DA_LightingDefaults_Overland` `CloudLightingParameters.Basic.FinalOutput` 0.5), radiance only.
    pub output: f32,
}

/// HL `OutputBlend` = `DA_LightingDefaults_Overland` `Basic.FinalOutput`.
pub const CLOUD_OUTPUT_BLEND: f32 = 0.5;

/// HL-style cloud lighting (overcast-2 item 3): the clouds' sky ambient is the atmosphere's zenith
/// light, not scaled by the overcast sky-light capture factor (`daynight::write_sky_state`), and
/// the scattered light takes HL's `OutputBlend`. `OPENHL_CLOUD_OVERCAST_LIGHT=0` = pre-RC31.
pub fn hl_light_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_CLOUD_OVERCAST_LIGHT").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// The cloud radiance gain: [`CLOUD_OUTPUT_BLEND`] with HL lighting, else 1.
pub fn output_gain(hl: bool) -> f32 {
    if hl { CLOUD_OUTPUT_BLEND } else { 1.0 }
}

/// Coverage edge width by day (the slab's look since v24).
const EDGE_DAY: f32 = 0.25;
/// Under the moon (render lead v29, "moonlit cloud blobs"): a softer edge, so the thinner night
/// clouds fray out instead of reading as pale cut-out blobs at the night exposure.
const EDGE_NIGHT: f32 = 0.45;
/// HL's night rig (`DA_NightLightRig_Overland`, NewMoon and FullMoon alike): `CloudsAdvanced`
/// `FogDensityMultiplier` 0.5 (the clouds' extinction at night) ...
const NIGHT_DENSITY: f32 = 0.5;
/// ... and `CloudLighting` overrides `Ambient` to 0 (the day rig's is 0.75): moonlight only.
const NIGHT_AMBIENT: f32 = 0.0;

/// 0 by day, 1 under the moon (`1 - dayness`); `OPENHL_CLOUD_NIGHT=0` keeps the day look at night.
fn night_weight(dayness: Option<f32>) -> f32 {
    if std::env::var("OPENHL_CLOUD_NIGHT").is_ok_and(|v| v == "0") {
        return 0.0;
    }
    dayness.map_or(0.0, |d| (1.0 - d).clamp(0.0, 1.0))
}

#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub struct CloudMaterial {
    #[uniform(0)]
    pub params: CloudParams,
    #[texture(1)]
    #[sampler(2)]
    pub noise: Handle<Image>,
}

impl Material for CloudMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(CLOUD_SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Premultiplied
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

pub struct CloudPlugin;

impl Plugin for CloudPlugin {
    fn build(&self, app: &mut App) {
        let _ = app
            .world_mut()
            .resource_mut::<Assets<Shader>>()
            .insert(CLOUD_SHADER.id(), Shader::from_wgsl(include_str!("clouds.wgsl"), "openhl/render/clouds.wgsl"));
        app.add_plugins(MaterialPlugin::<CloudMaterial>::default())
            .add_systems(Update, (manage_clouds, update_clouds, update_cookie).chain())
            .add_systems(PostUpdate, place_cookie.after(crate::daynight::drive_lights).before(bevy::transform::TransformSystems::Propagate));
    }
}

#[derive(Component)]
struct CloudLayer;

#[derive(Component)]
struct CloudShadow;

/// The noise's shape channel (for rebuilding the shadow caster at a new coverage) and the
/// coverage the current caster was built at.
#[derive(Resource)]
struct CloudShape {
    shape: std::sync::Arc<Vec<f32>>,
    caster_cover: f32,
}

/// The sun's cloud-shadow cookie (module doc): the image, what it was built for, and the wind
/// drift (integrated like the cloud layer's scroll, unwrapped, so the light's offset never pops).
#[derive(Resource)]
pub struct CloudCookie {
    pub image: Handle<Image>,
    /// The noise's shape channel, and sorted (for the coverage quantile).
    shape: std::sync::Arc<Vec<f32>>,
    sorted: std::sync::Arc<Vec<f32>>,
    /// (mask coverage, shade / lit) the image holds.
    built: (f32, f32),
    /// RC32: the projection the image holds (None until the first bake) and its size (texels).
    pub window: Option<CookieWindow>,
    size: usize,
    pending: Option<PendingBake>,
    /// Pattern drift (m, world x/z): the cloud layer's integrated `WIND * wind`.
    pub drift: DVec2,
    /// Height (m) the shade is cast from (the caster's: 35 % up the slab).
    pub height: f32,
}

/// A cookie bake in flight: row bands on the async compute pool, and what they are a bake of.
struct PendingBake {
    bands: Vec<(usize, bevy::tasks::Task<Vec<u8>>)>,
    done: Vec<(usize, Vec<u8>)>,
    built: (f32, f32),
    window: CookieWindow,
    why: &'static str,
    t0: std::time::Instant,
}

/// RC32 (Q2): half the cookie window across the sun (m on flat ground; ~21 km wide, so the 10 km
/// fade ends inside it and the tiled wrap is seamless).
const COOKIE_HALF: f32 = 10_500.0;
/// HL's light-function fade (`LightFunctionFadeDistance` 10 km; the 6 km start is ours): the shade
/// fades to unshadowed between these horizontal distances from the camera.
const COOKIE_FADE: (f32, f32) = (6_000.0, 10_000.0);
/// The drawn clouds' height lean (`clouds.wgsl` `uv + h * vec2(0.011, 0.006)`), noise units per slab.
const LEAN: DVec2 = DVec2::new(0.011, 0.006);
/// Where in the slab the shade is cast from (the caster's 35 %).
const SHADE_H: f64 = 0.35;
/// Rebake when the camera has moved this far from the bake (m, horizontal), the wind has carried
/// the pattern this far since it (m), the sun has turned this far (degrees; ground error at 500 m
/// is under 5 m / sin² alt), or the shade height has moved (m).
const REBAKE_MOVE: f64 = 2_000.0;
const REBAKE_DRIFT: f64 = 1_500.0;
const REBAKE_SUN_DEG: f32 = 0.5;
const REBAKE_HEIGHT: f32 = 10.0;
/// Row bands one bake is split into.
const BAKE_BANDS: usize = 4;

/// What one cookie bake is a projection of (RC32, module doc): the light frame, the window, and
/// the wind drift, camera and shade height it was baked at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CookieWindow {
    /// The light's translation at the bake (the window centre, snapped to whole texels).
    pub t: DVec3,
    /// The light's rotation (`looking_to(-to_sun, Y)`) and its local X/Y scale (half-window, m).
    pub rot: Quat,
    pub scale: Vec2,
    /// Wind drift, camera position and shade height at the bake.
    pub drift: DVec2,
    pub cam: DVec3,
    pub height: f32,
}

impl CookieWindow {
    fn axes(&self) -> (DVec3, DVec3, DVec3) {
        ((self.rot * Vec3::X).as_dvec3(), (self.rot * Vec3::Y).as_dvec3(), (self.rot * Vec3::Z).as_dvec3())
    }

    /// The light's translation now: the baked window shifted against the wind drift since the bake
    /// (the bake read the noise at `c + drift_bake`; the drawn clouds now read `c + drift_now`).
    pub fn translation(&self, drift: DVec2) -> Vec3 {
        let d = drift - self.drift;
        (self.t - DVec3::new(d.x, 0.0, d.y)).as_vec3()
    }

    #[cfg(test)]
    /// Texel (i, j) of an `n`² bake: where its sun ray crosses the shade height (world x, z) and the
    /// 10 km fade weight of the ray (0 = the full pattern, 1 = unshadowed).
    pub fn texel(&self, n: usize, i: usize, j: usize) -> (DVec2, f64) {
        let (ex, ey, to_sun) = self.axes();
        self.texel_on(n, i, j, ex, ey, to_sun)
    }

    fn texel_on(&self, n: usize, i: usize, j: usize, ex: DVec3, ey: DVec3, to_sun: DVec3) -> (DVec2, f64) {
        let (u, v) = ((i as f64 + 0.5) / n as f64, (j as f64 + 0.5) / n as f64);
        // `pbr_lighting` directional cookie: uv = local.xy * (-0.5, 0.5) + 0.5 (image row 0 = v 0).
        let (lx, ly) = (1.0 - 2.0 * u, 2.0 * v - 1.0);
        let q = self.t + ex * (lx * self.scale.x as f64) + ey * (ly * self.scale.y as f64);
        let sy = to_sun.y.max(0.05);
        let c = q + to_sun * ((self.height as f64 - q.y) / sy);
        // The ray at the camera's height: its horizontal distance from the camera is HL's fade input.
        let g = q + to_sun * ((self.cam.y - q.y) / sy);
        let dist = ((g.x - self.cam.x).powi(2) + (g.z - self.cam.z).powi(2)).sqrt();
        let f = ((dist - COOKIE_FADE.0 as f64) / (COOKIE_FADE.1 - COOKIE_FADE.0) as f64).clamp(0.0, 1.0);
        (DVec2::new(c.x, c.z), f * f * (3.0 - 2.0 * f))
    }
}

/// The cookie light's rotation for a sun shining along `rotation`'s −Z (Bevy lights' axis), rolled
/// like `drive_lights` so local Y is in the sun's vertical plane.
fn cookie_rotation(rotation: Quat) -> Quat {
    let to_sun = (rotation * Vec3::Z).normalize_or(Vec3::Y);
    Transform::IDENTITY.looking_to(-to_sun, Vec3::Y).rotation
}

/// The window for a bake now: the sun's frame, the half-window (local Y foreshortened by the sun's
/// sine, floored at 0.25 so low-sun texels stay short), centred on the camera but snapped to whole
/// texels of `live` (the light's current translation), so a rebake keeps the texel lattice.
pub fn cookie_window(sun: Quat, cam: DVec3, live: Option<DVec3>, n: usize, drift: DVec2, height: f32) -> CookieWindow {
    let rot = cookie_rotation(sun);
    let to_sun = rot * Vec3::Z;
    let scale = Vec2::new(COOKIE_HALF, COOKIE_HALF * to_sun.y.max(0.25));
    let (ex, ey, ez) = ((rot * Vec3::X).as_dvec3(), (rot * Vec3::Y).as_dvec3(), to_sun.as_dvec3());
    let base = live.unwrap_or(cam);
    let d = cam - base;
    let snap = |e: DVec3, s: f32| {
        let texel = 2.0 * s as f64 / n as f64;
        e * ((d.dot(e) / texel).round() * texel)
    };
    let t = base + snap(ex, scale.x) + snap(ey, scale.y) + ez * d.dot(ez);
    CookieWindow { t, rot, scale, drift, cam, height }
}

/// The drawn clouds' noise lookup (`clouds.wgsl`: bilinear, repeating, texel centres at
/// (k + 0.5) / n; column = world x, row = world z), shape channel.
fn shape_at(shape: &[f32], n: usize, uv: DVec2) -> f32 {
    let x = uv.x.rem_euclid(1.0) * n as f64 - 0.5;
    let y = uv.y.rem_euclid(1.0) * n as f64 - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
    let w = |a: f64| (a as i64).rem_euclid(n as i64) as usize;
    let (xa, xb, ya, yb) = (w(x0), w(x0 + 1.0), w(y0), w(y0 + 1.0));
    let s = |xx: usize, yy: usize| shape[yy * n + xx];
    let top = s(xa, ya) + (s(xb, ya) - s(xa, ya)) * fx;
    let bot = s(xa, yb) + (s(xb, yb) - s(xa, yb)) * fx;
    top + (bot - top) * fy
}

/// Rows `rows` of an `n`² cookie bake (R8): per texel the drawn clouds' shadow mask where its sun
/// ray crosses the shade height, `1 - mask * (1 - shade_over_lit)`, faded to 1 by 10 km.
#[allow(clippy::too_many_arguments)]
pub fn bake_cookie_rows(shape: &[f32], shape_n: usize, win: &CookieWindow, n: usize, cover: f32, shade_over_lit: f32, depth: bool, rows: std::ops::Range<usize>) -> Vec<u8> {
    let k = 1.0 - shade_over_lit.clamp(0.0, 1.0);
    let (ex, ey, to_sun) = win.axes();
    let mut out = Vec::with_capacity(rows.len() * n);
    for j in rows {
        for i in 0..n {
            let (c, fade) = win.texel_on(n, i, j, ex, ey, to_sun);
            let uv = (c + win.drift) / TILE as f64 + LEAN * SHADE_H;
            let v = (1.0 - cookie_occlusion(shape_at(shape, shape_n, uv), cover, depth) * k) as f64;
            let v = v + (1.0 - v) * fade;
            out.push((v * 255.0).round() as u8);
        }
    }
    out
}

/// `OPENHL_CLOUD_COOKIE_COVER=hl`: under overcast the cookie's shaded share is pushed to HL's preset
/// `CoverageChance` (RC31-RC54: 0.62 of the ground in deep cloud shade from Overcast_01 up, whatever
/// the sky shows). Default (day pass 2026-10-29): the cookie is the drawn clouds' own mask in every
/// weather. HL's `M_CloudsLightFunction` samples the clouds' own `WeatherMap` (the material's
/// `Sample the Weather Map` / `WeatherMap` parameter, the texture `GenerateWeatherMapCS` writes for
/// the cloud march), so the ground shade and the drawn clouds are one field; the weather changes
/// how dark the shade is (`CloudShadowMinMax`, [`crate::weather::lighting`]) and the preset's
/// coverage ratio (already in the drawn cover), not where it falls. Reading the coverage chance as
/// the shaded share was an inference (`sky-weather.md` / overcast-2 §1.2 [I]).
pub fn cookie_hl_cover() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CLOUD_COOKIE_COVER").is_ok_and(|v| v.trim().eq_ignore_ascii_case("hl")))
}

/// The shadow mask coverage for the cookie: the drawn clouds' `cover` on a clear day; under
/// overcast the threshold whose shaded share is HL's preset coverage (`hl_cover`, 0..1), reached
/// at [`COOKIE_FULL_AT`]. `sorted` = the shape channel, ascending.
pub fn cookie_cover(sorted: &[f32], cover: f32, hl_cover: f32, overcast: f32) -> f32 {
    if sorted.is_empty() {
        return cover;
    }
    // The shape value with a share `f` above it; `shadow_mask`'s edge is centred 0.125 above 1 - cover.
    let cover_for = |f: f32| {
        let i = (((1.0 - f.clamp(0.0, 1.0)) * sorted.len() as f32) as usize).min(sorted.len() - 1);
        (1.125 - sorted[i]).clamp(0.0, 1.25)
    };
    let g = (overcast / COOKIE_FULL_AT).clamp(0.0, 1.0);
    if g <= 0.0 {
        return cover;
    }
    // The drawn clouds' shaded share at `cover`, so the cross-fade is in shaded share.
    let lo = 1.0 - cover + 0.125;
    let f_vis = 1.0 - sorted.partition_point(|v| *v < lo) as f32 / sorted.len() as f32;
    cover_for(f_vis + (hl_cover.clamp(0.0, 1.0) - f_vis) * g)
}

/// The cookie texels (R8): `1 - mask * (1 - shade_over_lit)` over one noise tile (tests: the
/// per-tile reference the windowed bake is checked against).
#[cfg(test)]
pub fn cookie_texels(shape: &[f32], cover: f32, shade_over_lit: f32, depth: bool) -> Vec<u8> {
    let k = 1.0 - shade_over_lit.clamp(0.0, 1.0);
    shape.iter().map(|&v| ((1.0 - cookie_occlusion(v, cover, depth) * k) * 255.0).round() as u8).collect()
}

fn cookie_image(texels: Vec<u8>, size: usize) -> Image {
    let n = size as u32;
    let mut img = Image::new(Extent3d { width: n, height: n, depth_or_array_layers: 1 }, TextureDimension::D2, texels, TextureFormat::R8Unorm, RenderAssetUsages::default());
    // The decal sampler is the first light texture's: linear and repeating, like the gobos'.
    img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
        address_mode_u: bevy::image::ImageAddressMode::Repeat,
        address_mode_v: bevy::image::ImageAddressMode::Repeat,
        mag_filter: bevy::image::ImageFilterMode::Linear,
        min_filter: bevy::image::ImageFilterMode::Linear,
        ..default()
    });
    img
}

fn steps(q: Quality) -> (u32, u32, bool) {
    match q {
        Quality::VeryLow => (6, 1, false),
        Quality::Low => (8, 2, false),
        Quality::Medium => (12, 3, true),
        Quality::High => (16, 4, true),
        Quality::Ultra => (24, 6, true),
    }
}

type CloudEntities = Or<(With<CloudLayer>, With<CloudShadow>)>;

fn manage_clouds(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    skies: Query<(), With<SceneSky>>,
    layers: Query<Entity, CloudEntities>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut cloud_mats: ResMut<Assets<CloudMaterial>>,
    mut std_mats: ResMut<Assets<StandardMaterial>>,
) {
    let want = enabled() && settings.sky && !skies.is_empty();
    let (steps, light_steps, shadows) = steps(settings.quality);
    let have = !layers.is_empty();
    if have && (!want || settings.is_changed()) {
        for e in &layers {
            commands.entity(e).despawn();
        }
    } else if have {
        return;
    }
    if !want {
        commands.remove_resource::<CloudCookie>();
        return;
    }
    let (noise_img, shape) = noise_image(512);
    let mask = shadow_mask(&shape, coverage());
    let shape = std::sync::Arc::new(shape);
    if cookie_enabled() {
        let mut sorted = (*shape).clone();
        sorted.sort_by(f32::total_cmp);
        let built = (coverage(), crate::weather::lighting::cloud_shadow_factor((0.0, 1.0), 0.0));
        // Unshadowed until the first bake (it needs the camera and the sun) lands.
        let size = cookie_size(settings.quality);
        let image = images.add(cookie_image(vec![255; size * size], size));
        info!(
            "clouds: cloud-shadow cookie on the sun ({size}² over {:.0} km, projected along the sun, fade {:.0}..{:.0} km; OPENHL_CLOUD_COOKIE=0 = the caster mesh)",
            COOKIE_HALF * 2.0 / 1000.0,
            COOKIE_FADE.0 / 1000.0,
            COOKIE_FADE.1 / 1000.0
        );
        commands.insert_resource(CloudCookie {
            image,
            shape: shape.clone(),
            sorted: std::sync::Arc::new(sorted),
            built,
            window: None,
            size,
            pending: None,
            drift: DVec2::ZERO,
            height: BASE + (TOP - BASE) * 0.35,
        });
    }
    commands.insert_resource(CloudShape { shape, caster_cover: coverage() });
    let noise = images.add(noise_img);
    let mesh = meshes.add(plane_mesh());
    commands.spawn((
        Name::new("cloud layer"),
        CloudLayer,
        Mesh3d(mesh.clone()),
        MeshMaterial3d(cloud_mats.add(CloudMaterial {
            params: CloudParams {
                base: BASE,
                top: TOP,
                coverage: coverage(),
                density: DENSITY,
                wind: WIND,
                tile: TILE,
                fade: FADE,
                ambient: Vec4::ZERO,
                light_dir: Vec4::Y,
                light: Vec4::ZERO,
                steps,
                light_steps,
                time: 0.0,
                edge: EDGE_DAY,
                output: output_gain(hl_light_enabled()),
            },
            noise: noise.clone(),
        })),
        Transform::from_xyz(0.0, BASE, 0.0),
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
    ));
    if shadows && !cookie_enabled() {
        // Geometry, not an alpha-masked plane: masked casters produced no shadow
        // in Bevy 0.19's directional shadow pass here (opaque ones do).
        commands.spawn((
            Name::new("cloud shadow caster"),
            CloudShadow,
            Mesh3d(meshes.add(shadow_mesh(&mask, 512))),
            MeshMaterial3d(std_mats.add(StandardMaterial {
                base_color: Color::WHITE,
                unlit: true,
                double_sided: true,
                cull_mode: None,
                ..default()
            })),
            Transform::from_xyz(0.0, super::sky::dev_f("OPENHL_CLOUD_SHADOW_Y").unwrap_or(BASE + (TOP - BASE) * 0.35), 0.0),
            // `OPENHL_CLOUD_DEBUG=1` also shows the caster to cameras.
            if super::sky::dev_f("OPENHL_CLOUD_DEBUG").is_some() {
                RenderLayers::from_layers(&[0, CLOUD_SHADOW_LAYER])
            } else {
                RenderLayers::layer(CLOUD_SHADOW_LAYER)
            },
            bevy::light::NotShadowReceiver,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn update_clouds(
    time: Res<Time>,
    suns: Query<(&DirectionalLight, &GlobalTransform)>,
    sky: Option<Res<super::SkyState>>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    weather: Option<Res<crate::weather::cloud_presets::CloudSky>>,
    shape: Option<ResMut<CloudShape>>,
    layer: Query<&MeshMaterial3d<CloudMaterial>, With<CloudLayer>>,
    mut shadow: Query<(&mut Transform, &Mesh3d), With<CloudShadow>>,
    mut cloud_mats: ResMut<Assets<CloudMaterial>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut scroll: Local<Vec2>,
    mut pending: Local<Option<bevy::tasks::Task<Mesh>>>,
    cookie: Option<ResMut<CloudCookie>>,
    clock: Option<Res<crate::daynight::GameTime>>,
) {
    use bevy::tasks::{AsyncComputeTaskPool, block_on, futures_lite::future};
    let w = weather.map(|w| *w).unwrap_or_default();
    let dt = if drift_frozen(clock.as_deref().map(|c| c.scale)) { 0.0 } else { time.delta_secs() };
    let cover = (coverage() * w.cover).clamp(0.0, 1.0);
    // Wind scroll integrated (the speed follows the weather), wrapped to one noise tile; the
    // shader's `wind * time` is this offset with time 1.
    *scroll = (*scroll + WIND * w.wind * dt).rem_euclid(Vec2::splat(TILE));
    if let Some(mut c) = cookie {
        c.drift += (WIND * w.wind * dt).as_dvec2();
        c.height = BASE + (TOP - BASE) * w.thickness * 0.35;
    }
    // Day/night: the cycle's light (sun or moon) and sky ambient; else the brightest light.
    let (dir, light, ambient) = match sky.as_deref() {
        Some(s) => (s.light_dir, s.light, s.cloud_ambient),
        None => match suns.iter().max_by(|a, b| a.0.illuminance.total_cmp(&b.0.illuminance)) {
            Some((l, tf)) => {
                let c = l.color.to_linear();
                (-*tf.forward(), Vec3::new(c.red, c.green, c.blue) * l.illuminance, Vec3::new(0.78, 0.86, 1.0) * AMBIENT_K * l.illuminance)
            }
            None => (Vec3::Y, Vec3::ZERO, Vec3::ZERO),
        },
    };
    let n = night_weight(daynight.map(|d| d.dayness));
    for m in &layer {
        if let Some(mut mat) = cloud_mats.get_mut(&m.0) {
            mat.params.time = 1.0;
            mat.params.wind = *scroll;
            mat.params.coverage = cover;
            mat.params.density = DENSITY * w.density * (1.0 + (NIGHT_DENSITY - 1.0) * n);
            mat.params.edge = EDGE_DAY + (EDGE_NIGHT - EDGE_DAY) * n;
            mat.params.top = BASE + (TOP - BASE) * w.thickness;
            mat.params.ambient = (ambient * (1.0 + (NIGHT_AMBIENT - 1.0) * n)).extend(0.0);
            mat.params.light_dir = dir.normalize_or(Vec3::Y).extend(0.0);
            mat.params.light = light.extend(0.0);
            mat.params.output = output_gain(hl_light_enabled());
        }
    }
    // The coverage moved (weather): rebuild the caster's mask off the main thread (~2.3 ms, 68k
    // vertices), in steps of 0.05 coverage (a weather ramp crosses ~2); timed on the log.
    if pending.is_none()
        && let Some(mut s) = shape.filter(|s| (s.caster_cover - cover).abs() > 0.05)
    {
        s.caster_cover = cover;
        let shape = s.shape.clone();
        *pending = Some(AsyncComputeTaskPool::get().spawn(async move {
            let t0 = std::time::Instant::now();
            let m = shadow_mesh(&shadow_mask(&shape, cover), 512);
            info!("clouds: shadow caster rebuilt at coverage {cover:.3} in {:.2} ms (async)", t0.elapsed().as_secs_f64() * 1000.0);
            m
        }));
    }
    let rebuild = pending.as_mut().and_then(|t| block_on(future::poll_once(t)));
    if rebuild.is_some() {
        *pending = None;
    }
    // The shader samples noise at (xz + scroll) / TILE, so the caster (built in
    // noise space) moves by −scroll, wrapped to one tile (it spans 3×3 tiles).
    let off = (-*scroll).rem_euclid(Vec2::splat(TILE));
    // Shift by whole tiles so the 3-tile span always covers ±TILE/2 around the origin.
    let shift = |o: f32| if o > TILE * 0.5 { o - 2.0 * TILE } else { o - TILE };
    for (mut tf, mesh) in &mut shadow {
        tf.translation.x = shift(off.x);
        tf.translation.z = shift(off.y);
        if let Some(m) = &rebuild {
            let _ = meshes.insert(mesh.0.id(), m.clone());
        }
    }
}

/// Rebakes the cookie (off the main thread, in row bands) when the weather moves its coverage or
/// HL's `CloudShadowMinMax` remap (shade / lit) by a visible step, or (RC32) when the camera, the
/// wind drift, the sun or the shade height have moved the projection ([`CookieWindow`]); swaps the
/// texels and the window in together.
#[allow(clippy::too_many_arguments)]
fn update_cookie(
    cookie: Option<ResMut<CloudCookie>>,
    weather: Option<Res<crate::weather::cloud_presets::CloudSky>>,
    fx: Option<Res<super::postfx::Weather>>,
    wl: Option<Res<crate::weather::lighting::WeatherLighting>>,
    suns: Query<&Transform, With<crate::world::LevelSun>>,
    moons: Query<&Transform, (With<crate::daynight::MoonLight>, Without<crate::world::LevelSun>)>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut images: ResMut<Assets<Image>>,
) {
    use bevy::tasks::{AsyncComputeTaskPool, block_on, futures_lite::future};
    use crate::weather::lighting::cloud_shadow_factor;
    let Some(mut c) = cookie else { return };
    let c = &mut *c;
    if let Some(p) = c.pending.as_mut() {
        let PendingBake { bands, done, .. } = p;
        bands.retain_mut(|(idx, task)| match block_on(future::poll_once(task)) {
            Some(rows) => {
                done.push((*idx, rows));
                false
            }
            None => true,
        });
        if bands.is_empty()
            && let Some(mut p) = c.pending.take()
        {
            p.done.sort_by_key(|d| d.0);
            let texels: Vec<u8> = p.done.into_iter().flat_map(|d| d.1).collect();
            c.built = p.built;
            c.window = Some(p.window);
            if let Some(mut img) = images.get_mut(&c.image) {
                img.data = Some(texels);
            }
            let ms = p.t0.elapsed().as_secs_f64() * 1000.0;
            if p.why == "weather" || p.why == "first" {
                info!("clouds: cookie baked ({}) at mask coverage {:.3}, shade/lit {:.3}, {}² in {ms:.1} ms (async)", p.why, p.built.0, p.built.1, c.size);
            } else {
                debug!("clouds: cookie rebaked ({}) in {ms:.1} ms (async)", p.why);
            }
        }
    }
    if c.pending.is_some() {
        return;
    }
    let w = weather.map(|w| *w).unwrap_or_default();
    let overcast = fx.map_or(0.0, |f| f.overcast);
    let Some(sun) = suns.iter().next() else { return };
    // RC45: under the moon the cookie is baked along the moon (`cookie_on_moon`).
    let moon = moons.iter().next().map(|t| t.rotation);
    let on_moon = cookie_on_moon(Some(sun.rotation), moon);
    // Day pass 2026-10-29: on the moon the cookie takes the moon's own range (HL's overcast
    // blendable sets the sun's only; `OPENHL_WEATHER_MOON=sun` = the sun's, as RC45-RC54).
    let mm = wl.as_deref().map_or(crate::weather::lighting::CLEAR_CLOUD_SHADOW_MIN_MAX, |l| if on_moon { l.moon_cloud_shadow } else { l.cloud_shadow });
    // rc89 atmos2: the light the cookie multiplies is the weather's applied sun (the weather map's
    // mean, `weather::lighting` item 3), so the drawn clouds' shade lands at its absolute
    // `CloudShadowMinMax` value whatever the mean; with `OPENHL_WEATHER_SUN=gap` that is the lit
    // value, as rc88.
    let lit = wl.as_deref().map_or_else(|| cloud_shadow_factor(mm, 1.0), |l| if on_moon { l.moon } else { l.sun });
    let ratio = (cloud_shadow_factor(mm, 0.0) / lit.max(1e-4)).min(1.0);
    let cover = cookie_cover(&c.sorted, (coverage() * w.cover).clamp(0.0, 1.0), HL_LEVEL_COVERAGE * w.cover, if cookie_hl_cover() { overcast } else { 0.0 });
    let key = if on_moon { moon.unwrap_or(sun.rotation) } else { sun.rotation };
    let Some(cam) = cams.iter().find(|(_, k)| k.is_active).map(|(t, _)| t.translation().as_dvec3()) else { return };
    let rot = cookie_rotation(key);
    let why = match &c.window {
        None => "first",
        Some(_) if (cover - c.built.0).abs() >= 0.01 || (ratio - c.built.1).abs() >= 0.005 => "weather",
        Some(win) if DVec2::new(cam.x - win.cam.x, cam.z - win.cam.z).length() > REBAKE_MOVE => "camera",
        Some(win) if (c.drift - win.drift).length() > REBAKE_DRIFT => "wind",
        // Below the horizon the sun lights nothing: no rebakes while it turns there.
        Some(win) if (rot * Vec3::Z).y > 0.0 && win.rot.angle_between(rot).to_degrees() > REBAKE_SUN_DEG => "sun",
        Some(win) if (c.height - win.height).abs() > REBAKE_HEIGHT => "height",
        Some(_) => return,
    };
    let live = c.window.map(|w| w.translation(c.drift).as_dvec3());
    let window = cookie_window(key, cam, live, c.size, c.drift, c.height);
    let n = c.size;
    let rows = n.div_ceil(BAKE_BANDS);
    let pool = AsyncComputeTaskPool::get();
    let bands = (0..BAKE_BANDS)
        .map(|b| {
            let shape = c.shape.clone();
            let r = (b * rows).min(n)..((b + 1) * rows).min(n);
            let depth = cookie_depth_mode();
            (b, pool.spawn(async move { bake_cookie_rows(&shape, 512, &window, n, cover, ratio, depth, r) }))
        })
        .collect();
    c.pending = Some(PendingBake { bands, done: Vec::new(), built: (cover, ratio), window, why, t0: std::time::Instant::now() });
}

/// `OPENHL_MOON_CLOUD_SHADOW=0`: the cookie stays on the level sun at night (RC31-RC44: the moon
/// had no cloud shadow at all). Default on (RC45): while the sun is below the horizon and the moon
/// above it, the moon carries the cookie, baked along the moon. HL's moon (`Dir2`) has the same
/// cloud light function (`Dir2.Advanced.CloudShadowMinMax`, e.g. the forest's `ForestClouds` (0, 0)).
pub fn moon_cloud_shadow() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_MOON_CLOUD_SHADOW").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// Whether the cloud cookie belongs on the moon: the sun (Bevy light rotation; it shines along its
/// −Z) below the horizon and the moon above it. Without a moon, or with the escape, the sun keeps it.
pub fn cookie_on_moon(sun: Option<Quat>, moon: Option<Quat>) -> bool {
    let up = |q: Quat| (q * Vec3::Z).y;
    moon_cloud_shadow() && moon_above(sun.map(up), moon.map(up))
}

/// [`cookie_on_moon`]'s test on the lights' heights (`y` of the direction towards each light).
pub fn moon_above(sun_up: Option<f32>, moon_up: Option<f32>) -> bool {
    matches!((sun_up, moon_up), (s, Some(m)) if m > 0.0 && s.is_none_or(|s| s <= 0.0))
}

/// The cookie on the level sun (on the moon at night, [`cookie_on_moon`]): inserted (or removed
/// with the clouds), and the light's scale and offset (RC32: the baked window, slid against the wind
/// drift since the bake) set every frame after `daynight::drive_lights` re-aims it (it rewrites the
/// transform).
#[allow(clippy::type_complexity)]
fn place_cookie(
    mut commands: Commands,
    cookie: Option<Res<CloudCookie>>,
    mut suns: Query<(Entity, &mut Transform, Option<&bevy::light::DirectionalLightTexture>), With<crate::world::LevelSun>>,
    mut moons: Query<(Entity, &mut Transform, Option<&bevy::light::DirectionalLightTexture>), (With<crate::daynight::MoonLight>, Without<crate::world::LevelSun>)>,
) {
    let sun_rot = suns.iter().next().map(|(_, t, _)| t.rotation);
    let moon_rot = moons.iter().next().map(|(_, t, _)| t.rotation);
    let on_moon = cookie_on_moon(sun_rot, moon_rot);
    for (is_moon, (e, mut tf, tex)) in suns.iter_mut().map(|x| (false, x)).chain(moons.iter_mut().map(|x| (true, x))) {
        let has = tex.is_some();
        match cookie.as_deref() {
            Some(c) if is_moon == on_moon => {
                // New, or the clouds were rebuilt (quality change) with a new image.
                if tex.is_none_or(|t| t.image != c.image) {
                    commands.entity(e).try_insert(bevy::light::DirectionalLightTexture { image: c.image.clone(), tiled: true });
                }
                let rotation = cookie_rotation(tf.rotation);
                let (scale, t) = match &c.window {
                    Some(w) => (w.scale.extend(1.0), w.translation(c.drift)),
                    None => (Vec3::new(COOKIE_HALF, COOKIE_HALF, 1.0), Vec3::ZERO),
                };
                if tf.scale != scale || tf.translation != t || tf.rotation != rotation {
                    *tf = Transform { translation: t, rotation, scale };
                }
            }
            _ if has => {
                commands.entity(e).try_remove::<bevy::light::DirectionalLightTexture>();
                tf.scale = Vec3::ONE;
                tf.translation = Vec3::ZERO;
            }
            _ => {}
        }
    }
}

/// The shadow caster's mask at `cover`: the shader's coverage edge (mid-slab, no erosion).
fn shadow_mask(shape: &[f32], cover: f32) -> Vec<f32> {
    shape.iter().map(|&v| mask_at(v, cover)).collect()
}

/// `OPENHL_CLOUD_COOKIE_DEPTH=mask`: the cookie is the drawn clouds' coverage edge as a near-binary
/// mask (smoothstep over 0.25 of the shape value), so every cloud cast the light function's full
/// shade (2 % of the sun under a clear range, 7 % under heavy overcast), RC31-RC54. Default (day
/// pass 2, 2026-10-29): the light function's input is the drawn cloud's own density, 0 at its edge
/// and 1 at the densest core ([`depth_at`]). HL's `M_CloudsLightFunction` reads the weather map's
/// coverage channel, the same value that scales the cloud march's density (`GenerateWeatherMapCS`
/// `Coverage`, the shape remap `Remap(noise, 1 - coverage, 1, 0, 1)` of the march), so a thin
/// fair-weather cloud casts a light shade and only a dense core the full one.
pub fn cookie_depth_mode() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_CLOUD_COOKIE_DEPTH").is_ok_and(|v| v.trim().eq_ignore_ascii_case("mask")))
}

/// The drawn cloud's normalised density at shape value `v` under the coverage threshold `1 - cover`:
/// `saturate((v - (1 - cover)) / cover)` (the coverage remap of the march, before erosion).
pub fn depth_at(v: f32, cover: f32) -> f32 {
    ((v - (1.0 - cover)) / cover.max(1e-3)).clamp(0.0, 1.0)
}

/// The cookie's occlusion (0 lit .. 1 full light-function shade) for one shape value.
pub fn cookie_occlusion(v: f32, cover: f32, depth: bool) -> f32 {
    if depth { depth_at(v, cover) } else { mask_at(v, cover) }
}

/// `OPENHL_CLOUD_DRIFT_FROZEN=0`: the clouds and their shadow drift with real time even when the
/// game clock is frozen (`--time-scale 0`), as RC54, so two identical captures put the cloud
/// shadows in different places (Hogsmeade mid tones 32-54 between runs). Default (day pass 2): with
/// the clock frozen the wind scroll holds at its start, so a frozen-clock run is repeatable.
pub fn drift_frozen(clock_scale: Option<f32>) -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *V.get_or_init(|| !std::env::var("OPENHL_CLOUD_DRIFT_FROZEN").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")));
    on && clock_scale.is_some_and(|s| s <= 0.0)
}

/// One shape value's shadow mask at `cover` (`shadow_mask`).
fn mask_at(v: f32, cover: f32) -> f32 {
    let t = ((v - (1.0 - cover)) / 0.25).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Opaque quads (one per run of covered texels per row) over 3×3 noise tiles
/// starting at the origin; `mask` is `n`×`n`, row-major (v, u).
fn shadow_mesh(mask: &[f32], n: usize) -> Mesh {
    let cell = TILE / n as f32;
    let (mut pos, mut idx) = (Vec::<[f32; 3]>::new(), Vec::<u32>::new());
    for ty in 0..3 {
        for tx in 0..3 {
            let (ox, oz) = (tx as f32 * TILE, ty as f32 * TILE);
            for v in 0..n {
                let mut u = 0;
                while u < n {
                    if mask[v * n + u] < 0.5 {
                        u += 1;
                        continue;
                    }
                    let start = u;
                    while u < n && mask[v * n + u] >= 0.5 {
                        u += 1;
                    }
                    let (x0, x1) = (ox + start as f32 * cell, ox + u as f32 * cell);
                    let (z0, z1) = (oz + v as f32 * cell, oz + (v + 1) as f32 * cell);
                    let b = pos.len() as u32;
                    pos.extend([[x0, 0.0, z0], [x1, 0.0, z0], [x1, 0.0, z1], [x0, 0.0, z1]]);
                    idx.extend([b, b + 2, b + 1, b, b + 3, b + 2]);
                }
            }
        }
    }
    let n_verts = pos.len();
    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, -1.0, 0.0]; n_verts])
        .with_inserted_indices(Indices::U32(idx))
}

/// Quad at y = 0 (the entity sets the height) with UV = world xz / TILE.
fn plane_mesh() -> Mesh {
    let s = HALF_SIZE;
    let pos = vec![[-s, 0.0, -s], [s, 0.0, -s], [s, 0.0, s], [-s, 0.0, s]];
    let uv: Vec<[f32; 2]> = pos.iter().map(|p| [p[0] / TILE, p[2] / TILE]).collect();
    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, -1.0, 0.0]; 4])
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uv)
        .with_inserted_indices(Indices::U32(vec![0, 2, 1, 0, 3, 2]))
}

// ---------------------------------------------------------------------------
// Tileable noise: R = cloud shape (fBm + inverted Worley), G = detail fBm,
// A = shadow mask (R past the coverage threshold).
// ---------------------------------------------------------------------------

fn hash2(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0xff_ffff) as f32 / 16_777_215.0
}

fn value_noise(u: f32, v: f32, period: i32, seed: u32) -> f32 {
    let (x, y) = (u * period as f32, v * period as f32);
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let w = |a: i32| a.rem_euclid(period);
    let h = |a: i32, b: i32| hash2(w(a), w(b), seed);
    let a = h(x0, y0) + (h(x0 + 1, y0) - h(x0, y0)) * s(fx);
    let b = h(x0, y0 + 1) + (h(x0 + 1, y0 + 1) - h(x0, y0 + 1)) * s(fx);
    a + (b - a) * s(fy)
}

fn fbm(u: f32, v: f32, base_period: i32, octaves: u32, seed: u32) -> f32 {
    let (mut sum, mut amp, mut norm) = (0.0, 0.5, 0.0);
    for o in 0..octaves {
        sum += value_noise(u, v, base_period << o, seed + o) * amp;
        norm += amp;
        amp *= 0.5;
    }
    sum / norm
}

fn worley(u: f32, v: f32, period: i32, seed: u32) -> f32 {
    let (x, y) = (u * period as f32, v * period as f32);
    let (cx, cy) = (x.floor() as i32, y.floor() as i32);
    let mut best = f32::MAX;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let (gx, gy) = (cx + dx, cy + dy);
            let (wx, wy) = (gx.rem_euclid(period), gy.rem_euclid(period));
            let px = gx as f32 + hash2(wx, wy, seed);
            let py = gy as f32 + hash2(wx, wy, seed + 17);
            best = best.min((px - x).powi(2) + (py - y).powi(2));
        }
    }
    1.0 - best.sqrt().min(1.0)
}

/// The noise texture and its shape channel (0..1, row-major).
fn noise_image(size: u32) -> (Image, Vec<f32>) {
    let n = size as usize;
    let mut shape = vec![0f32; n * n];
    let mut detail = vec![0f32; n * n];
    for y in 0..n {
        for x in 0..n {
            let (u, v) = (x as f32 / size as f32, y as f32 / size as f32);
            let f = fbm(u, v, 4, 5, 1);
            let w = 0.6 * worley(u, v, 6, 7) + 0.4 * worley(u, v, 14, 11);
            shape[y * n + x] = 0.55 * f + 0.45 * w;
            detail[y * n + x] = fbm(u, v, 16, 4, 23);
        }
    }
    let norm = |v: &mut Vec<f32>| {
        let (lo, hi) = v.iter().fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
        v.iter_mut().for_each(|x| *x = (*x - lo) / (hi - lo).max(1e-6));
    };
    norm(&mut shape);
    norm(&mut detail);
    let mask = shadow_mask(&shape, coverage());
    let mut data = Vec::with_capacity(n * n * 4);
    for i in 0..n * n {
        data.extend_from_slice(&[(shape[i] * 255.0) as u8, (detail[i] * 255.0) as u8, 0, (mask[i] * 255.0) as u8]);
    }
    let mut img = Image::new(
        Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
        address_mode_u: bevy::image::ImageAddressMode::Repeat,
        address_mode_v: bevy::image::ImageAddressMode::Repeat,
        mag_filter: bevy::image::ImageFilterMode::Linear,
        min_filter: bevy::image::ImageFilterMode::Linear,
        ..default()
    });
    (img, shape)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC45: the cloud cookie moves to the moon only while the sun is down and the moon up.
    #[test]
    fn cookie_follows_the_moon_at_night() {
        assert!(moon_above(Some(-0.6), Some(0.6)));
        assert!(!moon_above(Some(0.6), Some(-0.6)));
        assert!(!moon_above(Some(-0.1), Some(-0.1)), "both down: the sun keeps it");
        assert!(!moon_above(Some(0.2), None));
        assert!(moon_above(None, Some(0.3)));
    }

    /// `update_cookie` and `place_cookie` (sun and moon queries, disjoint) run in a World.
    #[test]
    fn cookie_systems_initialise_in_world() {
        let mut world = World::new();
        world.init_resource::<Assets<Image>>();
        let a = world.register_system(update_cookie);
        world.run_system(a).unwrap();
        let b = world.register_system(place_cookie);
        world.run_system(b).unwrap();
    }

    /// The weather-driven caster rebuild (atmos v7): mask follows coverage, and one rebuild's
    /// cost is printed (`--nocapture`) for the main-thread budget.
    #[test]
    fn caster_rebuild_follows_coverage() {
        let (_, shape) = noise_image(512);
        let lo = shadow_mask(&shape, 0.40).iter().filter(|m| **m >= 0.5).count();
        let hi = shadow_mask(&shape, 0.50).iter().filter(|m| **m >= 0.5).count();
        assert!(hi > lo, "{lo} {hi}");
        let t0 = std::time::Instant::now();
        let m = shadow_mesh(&shadow_mask(&shape, 0.50), 512);
        println!("caster rebuild: {:.2} ms, {} vertices", t0.elapsed().as_secs_f64() * 1000.0, m.count_vertices());
    }

    /// A test sun (altitude, azimuth in degrees) as the light's rotation `drive_lights` gives it.
    fn sun(alt: f32, az: f32) -> Quat {
        let (a, z) = (alt.to_radians(), az.to_radians());
        Transform::IDENTITY.looking_to(-Vec3::new(a.cos() * z.cos(), a.sin(), a.cos() * z.sin()), Vec3::Y).rotation
    }

    /// The baked light's `local_from_world` lookup (`pbr_lighting` directional cookie): world point
    /// to texture uv, for the light at `translation`.
    fn cookie_uv(w: &CookieWindow, rot: Quat, translation: Vec3, p: DVec3) -> DVec2 {
        let m = Transform { translation, rotation: rot, scale: w.scale.extend(1.0) }.to_matrix().as_dmat4().inverse();
        let l = m.transform_point3(p);
        DVec2::new(-0.5 * l.x + 0.5, 0.5 * l.y + 0.5)
    }

    /// overcast-2 item 2: the cookie's mean direct sun is HL's (research §1.2 table: Overcast_01
    /// 0.38, Windy 0.35, LightRain 0.34, Misty 0.34, Heavy 0.25), with the lit-gap factor applied
    /// globally (`weather::lighting`); a clear day keeps the drawn clouds' coverage. RC32: checked on
    /// the windowed projection the sun really carries (the unfaded core around the camera), at a
    /// high and a low sun, as well as on one noise tile.
    #[test]
    fn cookie_mean_sun_is_hls() {
        use crate::weather::lighting::{cloud_shadow_factor, cloud_shadow_min_max};
        let (_, shape) = noise_image(512);
        let mut sorted = shape.clone();
        sorted.sort_by(f32::total_cmp);
        let n = 512;
        // (overcast, HL preset coverage, HL mean)
        for (w, cov, want) in [(0.2, 0.62, 0.38), (0.5, 0.62, 0.35), (0.7, 0.62, 0.34), (1.0, 0.571, 0.34), (1.0, 0.715, 0.25)] {
            let mm = cloud_shadow_min_max(w);
            let (lit, shade) = (cloud_shadow_factor(mm, 1.0), cloud_shadow_factor(mm, 0.0));
            let cover = cookie_cover(&sorted, COVERAGE * cov / HL_LEVEL_COVERAGE, cov, w);
            let t = cookie_texels(&shape, cover, shade / lit, false);
            let tile = lit * t.iter().map(|x| *x as f32 / 255.0).sum::<f32>() / t.len() as f32;
            assert!((tile - want).abs() < 0.04, "tile: overcast {w} coverage {cov}: {tile} vs {want}");
            for (alt, az) in [(55.0, 30.0), (14.0, 250.0)] {
                let win = cookie_window(sun(alt, az), DVec3::new(123.0, 40.0, -456.0), None, n, DVec2::new(777.0, -3_210.0), 523.5);
                let baked = bake_cookie_rows(&shape, 512, &win, n, cover, shade / lit, false, 0..n);
                let (mut sum, mut count) = (0.0f64, 0usize);
                for j in 0..n {
                    for i in 0..n {
                        if win.texel(n, i, j).1 == 0.0 {
                            sum += baked[j * n + i] as f64 / 255.0;
                            count += 1;
                        }
                    }
                }
                let mean = lit * (sum / count as f64) as f32;
                println!("overcast {w} coverage {cov} sun {alt}/{az}: mask cover {cover:.3}, mean direct sun {mean:.3} in the window core ({count} texels), {tile:.3} per tile (HL {want})");
                assert!((mean - want).abs() < 0.04, "window: overcast {w} coverage {cov} sun {alt}: {mean} vs {want}");
            }
        }
        // Clear: the drawn clouds' coverage, as the caster had.
        assert_eq!(cookie_cover(&sorted, COVERAGE, HL_LEVEL_COVERAGE, 0.0), COVERAGE);
        // Monotonic in overcast up to Overcast_01's 0.2.
        let a = cookie_cover(&sorted, COVERAGE, HL_LEVEL_COVERAGE, 0.05);
        let b = cookie_cover(&sorted, COVERAGE, HL_LEVEL_COVERAGE, 0.15);
        assert!(COVERAGE <= a && a <= b, "{a} {b}");
    }

    /// RC32 (Q2): the cookie is the drawn clouds projected along the sun. (a) A texel's ray hits the
    /// cloud plane at `c`, and the light's own lookup maps `c` and the ray's ground point back to
    /// that texel; (b) the baked value is the drawn clouds' mask of the same noise at `c` (x =
    /// column, z = row, wind drift and height lean as `clouds.wgsl`); (c) a wind drift moves the
    /// pattern by exactly that drift; (d) it is exactly unshadowed from the 10 km fade outwards.
    #[test]
    fn cookie_is_the_drawn_clouds_projected() {
        let (_, shape) = noise_image(512);
        let n = 256;
        for (alt, az) in [(62.0f32, 40.0f32), (20.0, 200.0), (6.0, 300.0)] {
            let rot = sun(alt, az);
            let to_sun = (rot * Vec3::Z).as_dvec3();
            let cam = DVec3::new(-1_234.0, 55.0, 4_321.0);
            let drift = DVec2::new(12_345.0, -678.0);
            let win = cookie_window(rot, cam, None, n, drift, 520.0);
            let baked = bake_cookie_rows(&shape, 512, &win, n, 0.55, 0.3, true, 0..n);
            let t0 = win.translation(drift);
            for (i, j) in [(n / 2, n / 2), (n / 2 + 7, n / 2 - 11), (n / 3, n / 2 + 20)] {
                let (c, fade) = win.texel(n, i, j);
                let want = DVec2::new((i as f64 + 0.5) / n as f64, (j as f64 + 0.5) / n as f64);
                // (a) the cloud-plane point and a ground point on the same ray read this texel.
                let cp = DVec3::new(c.x, 520.0, c.y);
                let ground = cp - to_sun * ((520.0 - 3.0) / to_sun.y.max(0.05));
                for p in [cp, ground] {
                    let uv = cookie_uv(&win, win.rot, t0, p);
                    assert!((uv - want).length() < 1e-4, "alt {alt}: {uv} vs {want}");
                }
                // (b) the drawn clouds' mask of the same noise at c (bounded by the 2x2 texels the
                // shader's bilinear fetch blends), unfaded near the camera.
                assert_eq!(fade, 0.0, "alt {alt}: texel ({i}, {j}) faded");
                let uv = (c + drift) / TILE as f64 + LEAN * SHADE_H;
                let (x, y) = (uv.x.rem_euclid(1.0) * 512.0 - 0.5, uv.y.rem_euclid(1.0) * 512.0 - 0.5);
                let w = |a: f64| (a.floor() as i64).rem_euclid(512) as usize;
                let corners = [(w(x), w(y)), (w(x + 1.0), w(y)), (w(x), w(y + 1.0)), (w(x + 1.0), w(y + 1.0))];
                let tex = cookie_texels(&shape, 0.55, 0.3, true);
                let (lo, hi) = corners.iter().fold((255u8, 0u8), |(lo, hi), (cx, cy)| {
                    let v = tex[cy * 512 + cx];
                    (lo.min(v), hi.max(v))
                });
                let b = baked[j * n + i];
                assert!(lo.saturating_sub(1) <= b && b <= hi.saturating_add(1), "alt {alt}: baked {b} outside the drawn texels {lo}..{hi}");
            }
            // (c) after a drift step, a point reads what the bake had at that point + the step.
            let step = DVec2::new(310.0, -95.0);
            let t1 = win.translation(drift + step);
            let p = DVec3::new(cam.x + 800.0, 30.0, cam.z - 450.0);
            let a = cookie_uv(&win, win.rot, t1, p);
            let b = cookie_uv(&win, win.rot, t0, p + DVec3::new(step.x, 0.0, step.y));
            assert!((a - b).length() < 1e-6, "alt {alt}: {a} vs {b}");
            // (d) unshadowed at and beyond the fade radius, including the whole border (seamless wrap).
            for j in 0..n {
                for i in 0..n {
                    if win.texel(n, i, j).1 >= 1.0 || i == 0 || j == 0 || i == n - 1 || j == n - 1 {
                        assert_eq!(baked[j * n + i], 255, "alt {alt}: texel ({i}, {j})");
                    }
                }
            }
        }
    }

    /// RC32: a rebake re-centres the window on the camera on the current texel lattice (so the
    /// pattern does not jump), and only within half a texel of the camera.
    #[test]
    fn cookie_rebake_keeps_the_lattice() {
        let n = 1024;
        let rot = sun(40.0, 75.0);
        let w0 = cookie_window(rot, DVec3::new(10.0, 20.0, 30.0), None, n, DVec2::ZERO, 520.0);
        let live = w0.translation(DVec2::new(400.0, 170.0)).as_dvec3();
        let cam = DVec3::new(2_500.0, 35.0, -1_800.0);
        let w1 = cookie_window(rot, cam, Some(live), n, DVec2::new(400.0, 170.0), 520.0);
        let (ex, ey, _) = w1.axes();
        for (e, s) in [(ex, w1.scale.x), (ey, w1.scale.y)] {
            let texel = 2.0 * s as f64 / n as f64;
            let k = (w1.t - live).dot(e) / texel;
            // `live` went through the light's f32 translation (mm, against ~20 m texels).
            assert!((k - k.round()).abs() < 1e-3, "{k}");
            assert!((cam - w1.t).dot(e).abs() <= texel * 0.5 + 1e-6);
        }
    }

    /// v29: the night rig's cloud look follows the moon in, never by day.
    #[test]
    fn night_cloud_look_follows_dayness() {
        assert_eq!(night_weight(Some(1.0)), 0.0);
        assert_eq!(night_weight(Some(0.0)), 1.0);
        assert_eq!(night_weight(None), 0.0);
        let d = DENSITY * (1.0 + (NIGHT_DENSITY - 1.0) * night_weight(Some(0.0)));
        assert!((d - DENSITY * 0.5).abs() < 1e-6);
    }

    #[test]
    fn noise_tiles() {
        // Periodic lattice: values at u and u+1 match.
        for i in 0..20 {
            let u = i as f32 * 0.037;
            assert!((value_noise(u, 0.3, 8, 1) - value_noise(u + 1.0, 0.3, 8, 1)).abs() < 1e-4);
            assert!((worley(u, 0.3, 6, 7) - worley(u + 1.0, 0.3, 6, 7)).abs() < 1e-4);
        }
    }
}

#[cfg(test)]
mod day_pass_tests {
    use super::*;

    /// Day pass 2: the light function's input is the drawn cloud's density (0 at the coverage edge,
    /// 1 at the densest core), so a clear sky's cookie lets far more sun through than the old mask,
    /// and under a cloud core it still reaches the full shade.
    #[test]
    fn cookie_depth_follows_the_drawn_density() {
        assert_eq!(depth_at(0.4, 0.5), 0.0);
        assert!((depth_at(0.75, 0.5) - 0.5).abs() < 1e-6);
        assert_eq!(depth_at(1.0, 0.5), 1.0);
        let (_, shape) = noise_image(512);
        let clear = cloud_shadow_factor_ratio((0.0, 1.0));
        let mean = |depth: bool| {
            let t = cookie_texels(&shape, COVERAGE, clear, depth);
            t.iter().map(|x| *x as f32 / 255.0).sum::<f32>() / t.len() as f32
        };
        let (m_mask, m_depth) = (mean(false), mean(true));
        println!("clear-sky cookie mean: mask {m_mask:.3}, density {m_depth:.3}");
        assert!(m_depth > m_mask + 0.05, "{m_depth} vs {m_mask}");
        // Same footprint: where the mask is fully clear the density is 0 too.
        for &v in shape.iter().step_by(97) {
            if mask_at(v, COVERAGE) == 0.0 {
                assert_eq!(depth_at(v, COVERAGE), 0.0);
            }
        }
    }

    fn cloud_shadow_factor_ratio(mm: (f32, f32)) -> f32 {
        use crate::weather::lighting::cloud_shadow_factor;
        cloud_shadow_factor(mm, 0.0) / cloud_shadow_factor(mm, 1.0)
    }

    /// A frozen game clock holds the wind scroll (unless escaped); a running or absent clock drifts.
    #[test]
    fn frozen_clock_freezes_the_drift() {
        if std::env::var("OPENHL_CLOUD_DRIFT_FROZEN").is_err() {
            assert!(drift_frozen(Some(0.0)));
        }
        assert!(!drift_frozen(Some(0.5)));
        assert!(!drift_frozen(None));
    }
}
