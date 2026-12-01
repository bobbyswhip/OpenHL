//! HL spell master ports beyond the first four (spellvfx stream A, families 18+): each master's
//! Creator Kit graph (`niagara_probe kitmat`, read-only; the resolved DAGs are in
//! `%LOCALAPPDATA%\OpenHL\scratch\spellmat2\census\dag`) as [`super::VfxParams::g`] parameters,
//! static-switch bits and texture slots here, and as a fragment function in `ports.wgsl`.
//! Defaults are the master's own (the graph's parameter `DefaultValue`s) where an instance
//! doesn't override them. The lens flares' per-particle terms that UE computes in the vertex
//! shader (`MF_LensFlare(_v02)`: opacity and world-position offset) run on the CPU in the sprite
//! builder ([`Flare`], [`flare_eval`]).
//!
//! Ranking (2026-10-19 `niagara_probe spellmasters`, duel-spell emitter renderers): LensFlare_Master
//! 111, LensFlare_Master_v02 87, BasicGlow 36, Refraction 27, SplineThicken_Pan 27, ambient_lit 20,
//! GlowSharp 19, Shockwave 19, lit 18, RadialBlurShockwave 18, WispyVapor_darin 15, IceChunks 14,
//! Smoke_FakeLitBloomEA 12, radial_ramp 12, Flash_Soften 11, RadialBlur_Distortion 11,
//! Specks_Cheap 10, FlashAndGlow 9, Ribbon_Zap_Adv 8, WispyVapor_Flippendo 7, TangentSpaceBlur 6,
//! FlameModUVBasic 6, Ice_Deep 5, Panning 5, ...

use bevy::math::{Vec3, Vec4};
use hlassets::provider::Provider;

use super::family;
use super::masters::{GraphMat, Vals};

/// Static switch bits per port family (must match the constants in `ports.wgsl`).
pub mod sw {
    // VFX_MM_LensFlare_Master / _v02 / VFX_MM_FlashAndGlow_Master (family LENSFLARE).
    pub const LF_V02: u32 = 1;
    pub const LF_FLASHGLOW: u32 = 2;
    pub const LF_SOFTEN: u32 = 4;
    pub const LF_SPHERE: u32 = 8;
    pub const LF_SPHERE_CHROMA: u32 = 16;
    pub const LF_RING: u32 = 32;
    pub const LF_RING_RAYS: u32 = 64;
    pub const LF_DIRT: u32 = 128;
    pub const LF_TEX_CHROMA: u32 = 256;
    pub const LF_MUL_ALPHA: u32 = 512;
    /// `MF_LensFlare` opacity on (the CPU writes it per vertex, `sub.w`).
    pub const LF_FLARE_OPACITY: u32 = 1024;

    // VFX_M_BasicGlow / VFX_M_radial_ramp (family GLOWPORT).
    pub const G_RAMP: u32 = 1;

    // VFX_MM_Flash_Soften.
    pub const FS_SPHERE: u32 = 1;

    // VFX_MM_GlowSharp.
    pub const GS_CHROMA: u32 = 1;
    pub const GS_RAYS: u32 = 2;

    // PM_WispyVapor_Ribbon_* (family WISPY2).
    pub const W_FLIP: u32 = 1;
    pub const W_PARTICLE_COLOR: u32 = 2;
    pub const W_ANGLE: u32 = 4;
    pub const W_WPO: u32 = 8;
    pub const W_INVERT: u32 = 16;
    /// `VFX_MI_Patrificuse_AOE_Whispy_Ring`: TexCoord[1], lit, opacity x DepthFade(Opacity).
    pub const W_PATRI: u32 = 32;

    // VFX_MM_FlameModUVBasic (family FLAME).
    pub const FL_PAN: u32 = 1;
    pub const FL_ANGLE: u32 = 2;
    pub const FL_MODUV: u32 = 4;
    pub const FL_WORLD: u32 = 8;
    pub const FL_CHEAP: u32 = 16;

    // VFX_MM_Ribbon_Zap_Adv (family ZAP).
    pub const Z_CUSTOM_TILING: u32 = 1;
    pub const Z_FRESNEL: u32 = 2;

    // VFX_MM_lit / VFX_MM_ambient_lit / VFX_MM_lit_LowDirectionalIntensity (family LITPORT).
    pub const L_SUBUV: u32 = 1;
    pub const L_COLOR_ALPHA: u32 = 2;
    pub const L_SPHERE: u32 = 4;
    pub const L_TEX_COLOR: u32 = 8;
    pub const L_EMISSIVE: u32 = 16;
    pub const L_EROSION: u32 = 32;
    pub const L_ALPHA: u32 = 64;
    pub const L_NORMAL: u32 = 128;
    pub const L_ATLAS: u32 = 256;
    pub const L_REL_TIME: u32 = 512;
    pub const L_HEIGHT: u32 = 1024;
    pub const L_MODUV: u32 = 2048;
    pub const L_REFRACT: u32 = 4096;
    /// rc93: `Use Gradient Remapping` (MF_Gradient_Remapping) / its `Animate Gradient`.
    pub const L_GRADIENT: u32 = 8192;
    pub const L_GRAD_ANIM: u32 = 16384;

    // VFX_MM_Panning (family PANNING).
    pub const PN_MASK_TEX: u32 = 1;
    pub const PN_EROSION: u32 = 2;
    pub const PN_REMAP: u32 = 4;
    pub const PN_EMISSIVE: u32 = 8;

    // VFX_MM_FireFlipbook_CIN_Dragon_ (family FIREFB).
    pub const FF_ATLAS: u32 = 1;
    pub const FF_REL_TIME: u32 = 2;

    // VFX_MM_RibbonBolt (family BOLT).
    pub const B_FLIP: u32 = 1;

    // VFX_MM_Refraction / VFX_MM_RadialBlur_Distortion (family REFRACT).
    pub const RF_UV_DISTORT: u32 = 1;
    pub const RF_RADIAL_BLUR: u32 = 2;
}

/// `OPENHL_SPELLMAT_GRADIENT_REMAP=0`: `VFX_MM_lit`'s `Use Gradient Remapping` is ignored (before
/// rc93: the texture's colour went straight into Remap BaseColor Min / Max: HL's oil torch dark red).
pub fn gradient_remap_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLMAT_GRADIENT_REMAP").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELLMAT_REFRACT_K`: a multiplier on the ports' screen-space refraction offset (default
/// 1 = UE's (IOR - 1) x projection scale; A/B only).
pub fn refract_k() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLMAT_REFRACT_K").ok().and_then(|v| v.trim().parse().ok()).filter(|v: &f32| v.is_finite()).unwrap_or(1.0))
}

/// `MF_LensFlare` (`VFX_MM_LensFlare_Master`) / `MF_LensFlare_v02` inputs: the per-particle terms
/// UE computes in the vertex shader. v1's occlusion (five scene-depth taps around the light source,
/// [`flare_occlusion`]) runs on the CPU against the scene's colliders ([`SceneDepth`]); its flares
/// then draw without the depth test, as HL's masters do (render.rs `flag::NO_DEPTH_TEST`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flare {
    pub v02: bool,
    /// "Use Lens Flare" (v1) / the master's constant true (v02): the opacity term.
    pub opacity: bool,
    /// "Use Offset": the world-position offset (axis offset + size by distance).
    pub wpo: bool,
    /// v1: Light Source Radius (cm).
    pub light_radius: f32,
    /// v1: Axis Offset Multiplier (x the particle's DynamicParameter.r).
    pub axis_offset: f32,
    /// v1: Axis Fade Radius / Hardness (screen UVs).
    pub axis_fade: (f32, f32),
    /// v1: Offscreen Falloff Softness.
    pub offscreen: f32,
    /// v1: Distance Fade Start / Length (cm) / Hardness.
    pub dist_fade: (f32, f32, f32),
    /// v1: Size by Distance (0 normal, 1 constant screen size).
    pub size_by_distance: f32,
    /// v1 with the opacity term: (Occlusion Falloff Softness, Depth Bias (S) cm); the bias adds
    /// DynamicParameter.g.
    pub occl: Option<(f32, f32)>,
}

/// The scene depth MF_LensFlare samples, from ray casts against the scene colliders: `cast(origin,
/// dir, max m)` is the hit distance (m), `None` past `max`. The camera is [`FlareView`]'s.
pub struct SceneDepth<'a> {
    pub view: FlareView,
    pub cast: &'a dyn Fn(Vec3, Vec3, f32) -> Option<f32>,
    /// Per-frame cache: (source position bits, bias bits) -> the five-tap mean.
    cache: std::cell::RefCell<Vec<([u32; 4], f32)>>,
}

impl<'a> SceneDepth<'a> {
    pub fn new(view: FlareView, cast: &'a dyn Fn(Vec3, Vec3, f32) -> Option<f32>) -> Self {
        SceneDepth { view, cast, cache: Default::default() }
    }

    /// UE SceneDepth (view-space depth, cm) at a 0-1 screen UV (y down), looked up to `max_cm`.
    fn depth_at(&self, uv: Vec3, max_cm: f32) -> f32 {
        let v = &self.view;
        let x = (uv.x * 2.0 - 1.0) * v.tan_half_fov * v.aspect;
        let y = (1.0 - uv.y * 2.0) * v.tan_half_fov;
        let dir = (v.fwd + v.right * x + v.up * y).normalize_or(v.fwd);
        let cosz = dir.dot(v.fwd).max(1e-4);
        let reach = max_cm * 0.01 / cosz;
        (self.cast)(v.cam_pos, dir, reach).map_or(f32::MAX, |t| t * cosz * 100.0)
    }
}

/// `MF_LensFlare`'s occlusion (kit graph spellmat4/fn/MF_LensFlare.txt): the source's screen UV
/// plus (aspect-corrected) LightSource_Radius / distance x {(1, 1), (1, 0.25), (-1, 0.25),
/// (-0.25, 1), (0.25, -1)}; each tap saturate(SceneDepth - (source depth + Depth Bias)); the mean
/// ^ Occlusion Falloff Softness. 1 when the flare has no occlusion term.
pub fn flare_occlusion(f: &Flare, d: &SceneDepth, obj: Vec3, dynp: [f32; 4]) -> f32 {
    let Some((softness, bias)) = f.occl.filter(|_| f.opacity && !f.v02) else { return 1.0 };
    let bias = bias + dynp[1];
    let key = [obj.x.to_bits(), obj.y.to_bits(), obj.z.to_bits(), bias.to_bits()];
    if let Some(m) = d.cache.borrow().iter().find(|c| c.0 == key).map(|c| c.1) {
        return m.max(0.0).powf(softness);
    }
    let (uv, depth) = d.view.screen_uv(obj);
    let dist = (obj - d.view.cam_pos).length() * 100.0;
    let r = f.light_radius / dist.max(1e-3);
    // ViewSize.y / ViewSize.x on U (the graph's AppendVector(height / width, 1)).
    let step = Vec3::new(d.view.aspect.recip() * r, r, 0.0);
    let src = depth + bias;
    let mut sum = 0.0;
    for (a, b) in [(1.0, 1.0), (1.0, 0.25), (-1.0, 0.25), (-0.25, 1.0), (0.25, -1.0)] {
        let tap = uv + Vec3::new(step.x * a, step.y * b, 0.0);
        // Only depths up to 1 cm past the source change the clamped term.
        sum += (d.depth_at(tap, src.max(0.0) + 2.0) - src).clamp(0.0, 1.0);
    }
    let m = sum / 5.0;
    d.cache.borrow_mut().push((key, m));
    m.max(0.0).powf(softness)
}

/// The camera, as `flare_eval` projects with it (Bevy world space, metres).
#[derive(Clone, Copy, Debug)]
pub struct FlareView {
    pub cam_pos: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub fwd: Vec3,
    pub tan_half_fov: f32,
    pub aspect: f32,
}

impl FlareView {
    /// UE's screen-aligned 0-1 UV of a world point (y down), and its view depth (cm).
    pub fn screen_uv(&self, p: Vec3) -> (Vec3, f32) {
        let v = p - self.cam_pos;
        let z = v.dot(self.fwd).max(1e-4);
        let x = v.dot(self.right) / (z * self.tan_half_fov * self.aspect);
        let y = v.dot(self.up) / (z * self.tan_half_fov);
        (Vec3::new(x * 0.5 + 0.5, 0.5 - y * 0.5, 0.0), z * 100.0)
    }
}

/// UE's SphereMask on a scalar distance: saturate((1 - d / r) / (1 - hardness)).
fn sphere_mask(d: f32, r: f32, hardness: f32) -> f32 {
    ((1.0 - d / r.max(1e-5)) / (1.0 - hardness).max(1e-5)).clamp(0.0, 1.0)
}

/// The engine's BoxMask-2D (centre 0.5, size 1): 1 - saturate(|max(|uv - 0.5| - 0.5, 0)| / falloff).
fn box_mask(uv: Vec3, falloff: f32) -> f32 {
    let d = Vec3::new(((uv.x - 0.5).abs() - 0.5).max(0.0), ((uv.y - 0.5).abs() - 0.5).max(0.0), 0.0);
    1.0 - (d.length() / falloff.max(1e-5)).clamp(0.0, 1.0)
}

/// One lens-flare particle's vertex-shader terms: (opacity, sprite scale, offset added to every
/// vertex (m)). `obj`: the component's world position (UE's ObjectPositionWS), `pos`: the particle's,
/// `dynp`: its DynamicParameter (v02: AxisOffset, AxisFadeRadius, FadeDistance, DistanceScaling).
/// Opacity <= 0 collapses the sprite in UE (the WPO's `If`); the caller skips it.
pub fn flare_eval(f: &Flare, v: &FlareView, obj: Vec3, pos: Vec3, dynp: [f32; 4]) -> (f32, f32, Vec3) {
    let axis = if f.v02 { dynp[0] } else { f.axis_offset * dynp[0] };
    // Axis offset (TransformPosition world -> camera, lerp to (-x, -y, z), back): the flare slides
    // along the line through the screen centre, mirrored at 1.
    let rel = obj - v.cam_pos;
    let (cx, cy) = (rel.dot(v.right), rel.dot(v.up));
    let shift = if f.wpo { -(v.right * cx + v.up * cy) * 2.0 * axis } else { Vec3::ZERO };
    let (uv_obj, _) = v.screen_uv(obj);
    let mut opacity = 1.0;
    if f.opacity {
        if f.v02 {
            // (1 - saturate(RemapValueRange(distance, 0, FadeDistance))) x SphereMask(|uv - 0.5|, 0,
            // AxisFadeRadius, 0), at the particle.
            let d = (pos - v.cam_pos).length() * 100.0;
            let fade = if dynp[2].abs() < 1e-6 { 1.0 } else { (d / dynp[2]).clamp(0.0, 1.0) };
            let (uv, _) = v.screen_uv(pos);
            let ds = ((uv.x - 0.5).powi(2) + (uv.y - 0.5).powi(2)).sqrt();
            opacity = (1.0 - fade) * sphere_mask(ds, dynp[1], 0.0);
        } else {
            let dist = rel.length() * 100.0;
            // Axis fade: the shifted flare's screen distance from its source.
            let (uv_shift, _) = v.screen_uv(obj + shift);
            let axis_m = sphere_mask((uv_shift - uv_obj).length(), f.axis_fade.0, f.axis_fade.1);
            // Offscreen: BoxMask-2D(source UV, 0.5, 1, Offscreen x 2 x radius / distance).
            let off = box_mask(uv_obj, f.offscreen * 2.0 * f.light_radius / dist.max(1e-3));
            // Distance fade: 1 - CameraDepthFade(start, length)^hardness at the particle.
            let (_, depth) = v.screen_uv(pos);
            let cdf = ((depth - f.dist_fade.0) / f.dist_fade.1.max(1e-3)).clamp(0.0, 1.0);
            let df = (1.0 - cdf.powf(f.dist_fade.2)).clamp(0.0, 1.0);
            opacity = axis_m * off * df;
        }
    }
    let mut scale = 1.0;
    if f.wpo {
        let d = (pos - v.cam_pos).length() * 100.0;
        if f.v02 {
            // lerp(0, (WP - PP) x 0.0025 d x d / 5000 x 8 DSM, DSM) x (1 + 14 DSM |uv - 0.5|).
            let dsm = dynp[3];
            let (uv, _) = v.screen_uv(pos);
            let ds = ((uv.x - 0.5).powi(2) + (uv.y - 0.5).powi(2)).sqrt();
            scale += dsm * (0.0025 * d) * (d / 5000.0 * 8.0 * dsm) * (1.0 + 14.0 * dsm * ds);
        } else {
            // (WP - PP) x clamp(distance, 200, 10000) x 0.01 x Size by Distance.
            scale += d.clamp(200.0, 10_000.0) * 0.01 * f.size_by_distance;
        }
    }
    (opacity, scale, shift)
}

/// `VFX_MM_SplineThicken_Pan`: the width (cm) its `SplineThicken` call adds across the ribbon,
/// RemapValueRange(lerp(1, VertexColor.g, k) x DynamicParameter.b, 0, 1, Width Min, Width Max).
pub fn thicken_width(t: [f32; 3], vertex_g: f32, dyn_b: f32) -> f32 {
    let x = (1.0 + (vertex_g - 1.0) * t[2]) * dyn_b;
    t[0] + (t[1] - t[0]) * x
}

/// `OPENHL_SPELLMAT_PAN_GRADIENT=unclamped`: `VFX_MM_Panning`'s default mask reads
/// `VFX_MF_RadialGradient`'s "Unclamped Gradient" (0 at the centre: the inverted pre-2026-10-28 mask)
/// instead of the graph's "Cheap Gradient" (output 2, 1 at the centre).
pub fn pan_gradient_unclamped() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLMAT_PAN_GRADIENT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("unclamped")))
}

/// Curve-atlas samples a port reads (`g[8..16]`, evenly from time 0 to 1).
pub const CURVE_SLOTS: usize = 8;

/// Row `row` of a `CurveLinearColorAtlas` (its `GradientCurves[row]`, a `CurveLinearColor`, linear
/// keys) at [`CURVE_SLOTS`] even times, as UE's CurveAtlasRowParameter samples the baked atlas.
pub fn atlas_row_samples(p: &Provider, atlas: &str, row: usize) -> Option<[Vec4; CURVE_SLOTS]> {
    use hlassets::{props::Value, zen::Object};
    let load = |pkg: &str| -> Option<Object> {
        let h = p.header_by_path(pkg).ok()?;
        let leaf = pkg.rsplit('/').next().unwrap_or(pkg);
        let i = (0..h.exports.len()).find(|&i| h.exports[i].name.eq_ignore_ascii_case(leaf)).unwrap_or(0);
        Object::load(p, h.clone(), i).ok()
    };
    let a = load(atlas)?;
    let idx = a.props.array("GradientCurves").and_then(|v| v.get(row)).and_then(Value::as_object)?;
    let path = p.obj_package_path(a.resolve(p, idx))?;
    let c = load(&path)?;
    let mut out = [Vec4::ONE; CURVE_SLOTS];
    for ch in 0..4 {
        let keys: Vec<(f32, f32)> = c
            .props
            .get_indexed("FloatCurves", ch as i32)
            .and_then(Value::as_struct)
            .and_then(|s| s.array("Keys"))
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_struct)
            .map(|k| (k.f32("Time").unwrap_or(0.0), k.f32("Value").unwrap_or(0.0)))
            .collect();
        if keys.is_empty() {
            continue;
        }
        for (i, o) in out.iter_mut().enumerate() {
            o[ch] = hlassets::niagara::spells::eval_keys(&keys, i as f32 / (CURVE_SLOTS - 1) as f32);
        }
    }
    Some(out)
}

/// Ports' parameters, filled into `o` (`masters::graph_mat` for families 18+).
pub(super) fn graph_mat(fam: u32, x: &Vals, o: &mut GraphMat) {
    use sw::*;
    let s = |n: &str, d: f32| x.s(n, d);
    match fam {
        family::LENSFLARE => {
            let master = x.0.chain.last().map(|c| c.name.to_ascii_lowercase()).unwrap_or_default();
            let v02 = master.ends_with("_v02");
            let fg = master.contains("flashandglow");
            let mut bits = x.bits(&[
                ("Use Soften and Fade", false, LF_SOFTEN),
                ("Use Sphere Mask", false, LF_SPHERE),
                ("Use Sphere Mask Chromatic Ab", false, LF_SPHERE_CHROMA),
                ("Use Procedural Ring", false, LF_RING),
                ("Use Ring Rays", true, LF_RING_RAYS),
                ("Use Dirt Mask", false, LF_DIRT),
                ("Use Texture Chromatic Ab", true, LF_TEX_CHROMA),
                ("Multiply Texture Alpha", true, LF_MUL_ALPHA),
            ]) as u32;
            if v02 {
                bits |= LF_V02;
            }
            if fg {
                bits |= LF_FLASHGLOW;
                // FlashAndGlow has no procedural ring rays.
                bits &= !LF_RING_RAYS;
            }
            let use_flare = !fg && x.b("Use Lens Flare", true);
            if use_flare {
                bits |= LF_FLARE_OPACITY;
            }
            let soften = bits & LF_SOFTEN != 0;
            o.g[0] = Vec4::new(bits as f32, if soften { s("Emissive Boost", 1.0) } else { 1.0 }, if v02 { 1.0 } else { s("Opacity", 1.0) }, if fg { s("FadeDistance", 0.0) } else { 0.0 });
            o.g[1] = Vec4::new(s("Soften Strength (S)", 1.0), s("Soften Exponent (S)", 1.0), s("Core Boost (S)", 0.0), if v02 || fg { 1.0 } else { s("Soften Exponent", 1.0) });
            o.g[2] = Vec4::new(s("Sphere Mask Radius (S)", 0.5), s("Sphere Mask Hardness", 0.0), s("Chromatic Aberration Strength (0-1) (S)", 1.0), s("Sphere Mask Power Bias", 0.0));
            o.g[3] = Vec4::new(s("Red- Offset U (S)", 0.01), s("Red- Offset V (S)", 0.01), s("Green- Offset U (S)", 0.0), s("Green- Offset V (S)", 0.0));
            o.g[4] = Vec4::new(s("Blue- Offset U (S)", -0.01), s("Blue- Offset V (S)", -0.01), s("Dirt Mask Intensity", 1.0), 0.0);
            o.g[5] = Vec4::new(s("Dirt Mask Tiling U (S)", if v02 { 1.5 } else { 1.0 }), s("Dirt Mask Tiling V (S)", if v02 { 1.7 } else { 1.0 }), s("Ray UV Method", -0.25), s("Ray # Multiplier", 193.3));
            o.g[6] = Vec4::new(s("Ray Chroma", 0.5), s("Ray Opacity", 1.0), s("Ring Chroma", 0.25), s("Ring Contrast", 20.0));
            o.textures[0] = (bits & (LF_SPHERE | LF_RING) == 0).then(|| x.t("Color and Alpha Map", "VFX_T_Flare01_D")).flatten();
            o.textures[1] = (bits & LF_DIRT != 0).then(|| x.t("Dirt Mask Texture", if fg { "T_DirtMask_TEST02_D" } else { "VFX_T_LensFlare_DirtMask_E" })).flatten();
            o.textures[2] = (bits & LF_SPHERE != 0 && bits & LF_SPHERE_CHROMA != 0).then(|| x.t("", "VFX_T_ChromaWheel_E")).flatten();
            if !fg {
                o.flare = Some(Flare {
                    v02,
                    opacity: use_flare,
                    wpo: x.b("Use Offset", true),
                    light_radius: s("Light Source Radius", 2.0),
                    axis_offset: s("Axis Offset Multiplier (Also uses Particle Dynamic Parameter 1)", 1.0),
                    axis_fade: (s("Axis Fade Radius (in Screen UVs)", 1.3), s("Axis Fade Hardness", 0.5)),
                    offscreen: s("Offscreen Falloff Softness", 2.0),
                    dist_fade: (s("Distance Fade Start Distance (S)", 0.0), s("Distance Fade Length", 5000.0), s("Distance Fade Hardness (Higher # = brighter up close)", 0.5)),
                    size_by_distance: s("Size by Distance (0 = normal scale, 1 = constant scale)", 1.0),
                    occl: (!v02 && use_flare).then(|| (s("Occlusion Falloff Softness", 1.701_894), s("Depth Bias (S)", 0.0))),
                });
            }
            // MF_EmissiveAdaptation(_DaytimeBoost)_DEPRECATED / MF_BloomAdaptation's daytime boost.
            o.g[super::ports3::BOOST_SLOT].x = s("EmissAdap Daytime Boost Percent (S)", 0.5);
        }
        family::GLOWPORT => {
            let ramp = x.0.chain.last().is_some_and(|c| c.name.eq_ignore_ascii_case("VFX_M_radial_ramp"));
            o.g[0] = Vec4::new(if ramp { G_RAMP as f32 } else { 0.0 }, if ramp { 4.0 } else { s("SphereMask Power", 1.0) }, s("FadeDistance", 20.0), 0.0);
            if !ramp {
                o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
            }
        }
        family::FLASHSOFT => {
            // Default: the texture's red (VFX_T_Flare02_D); "Use Sphere Mask for Alpha Mask" ->
            // VFX_MF_SphereMaskForSprite(Radius).
            let sphere = x.b("Use Sphere Mask for Alpha Mask", false);
            o.g[0] = Vec4::new(if sphere { FS_SPHERE as f32 } else { 0.0 }, s("Emissive Strength", 1.0), s("Radius (S)", 0.5), s("FadeDistance", 300.0));
            o.g[1] = Vec4::new(s("Soften Strength (S)", 4.0), s("Soften Exponent (S)", 1.314_286), s("CoreBoost", 0.0), 0.0);
            o.textures[0] = (!sphere).then(|| x.t("Alpha Mask", "VFX_T_Flare02_D")).flatten();
            o.g[super::ports3::BOOST_SLOT].x = s("Emissive Adaptation Outdoor Daytime Boost (S)", 1.0);
        }
        family::GLOWSHARP2 => {
            let bits = x.bits(&[("Use Cheap Chromatic Ab", true, GS_CHROMA), ("Use Advanced Rays", false, GS_RAYS)]);
            o.g[0] = Vec4::new(bits, s("MaskSoftenExp", 1.6), s("Chromatic Aberration Strength (0-1) (S)", 0.438_096), s("FadeDistance", 10.0));
            o.g[1] = Vec4::new(s("RayTiling", 1.0), s("RaySpeed", 1.0), s("RaySharpenExp", 1.0), 0.0);
            let b = bits as u32;
            o.textures[0] = (b & GS_RAYS != 0).then(|| x.t("RayTexture", "VFX_T_NoiseCaustics_Chromatic_D")).flatten();
            o.textures[2] = (b & GS_CHROMA != 0 && b & GS_RAYS == 0).then(|| x.t("", "VFX_T_ChromaWheel_E")).flatten();
            o.max_screen = x.b("UseMaxScreenSize", false).then(|| s("MaxScreenSize", 0.1));
            o.g[super::ports3::BOOST_SLOT].x = s("EmissAdap Daytime Boost Percent (S)", 0.5);
        }
        family::REFRACT => {
            let rb = x.0.chain.last().is_some_and(|c| c.name.eq_ignore_ascii_case("VFX_MM_RadialBlur_Distortion"));
            o.distort = true;
            if rb {
                // The refraction half of the radial blur (its HL-only wMotion blur output is not ported).
                o.g[0] = Vec4::new(RF_RADIAL_BLUR as f32, 0.0, 0.0, 0.0);
                o.g[4] = Vec4::new(0.0, refract_k(), 0.0, 0.0);
                o.g[5] = Vec4::new(s("Ray Tiling U (# of rays)", 9.561_748), s("Ray Tiling V (length of rays)", 0.371_429), s("Ray Speed U", 0.476_19), s("Ray Speed V", 1.255_221));
                o.g[6] = Vec4::new(s("Ray Time Offset Strength", 1.0), s("Distortion Normal Intensity", 3.809_525), s("Radius_Outer", 0.7), s("Hardness_Outer", 0.5));
                o.g[7] = Vec4::new(s("Mask_Radius_Inner", 0.057_143), s("Mask_Inner_Hardness", 0.0), s("Mask_Soften_Distortion", 2.895_239), s("Refraction Strength", 0.05));
                o.textures[0] = x.t("Sphere Normal Texture", "VFX_T_Cone_N");
                o.textures[1] = x.t("Ray Time Offset Texture", "VFX_T_Noise04_D");
                o.textures[2] = x.t("", "VFX_T_Noise04_D");
            } else {
                let bits = x.bits(&[("UseUVDistortion", false, RF_UV_DISTORT)]);
                o.g[0] = Vec4::new(bits, s("IndexofRefraction", 1.5), s("FadeDistance", 100.0), s("MaskStrength", 1.0));
                o.g[1] = Vec4::new(s("TileX", 1.0), s("TileY", 1.0), s("PanX", 0.0), s("PanY", 0.0));
                o.g[2] = Vec4::new(s("DistortionTileX", 1.0), s("DistortionTileY", 1.0), s("DistortionPanX", 0.0), s("DistortionPanY", 0.2));
                o.g[3] = Vec4::new(s("DistortionStrengthMin", 0.1), s("DistortionStrengthMax", 0.2), s("Refraction Fade Distance", 2000.0), s("CameraFadeDistance", 0.0));
                o.g[4] = Vec4::new(s("CameraFadePower", 50.0), refract_k(), 0.0, 0.0);
                o.textures[0] = x.t("Normal Map", "VFX_T_RibbonOffset_N");
                o.textures[1] = x.t("Mask", "VFX_T_Circle_Sphere_D");
                o.textures[3] = (bits as u32 & RF_UV_DISTORT != 0).then(|| x.t("DistortionTexture", "VFX_T_RibbonOffset_N")).flatten();
            }
        }
        family::SPLINE => {
            o.g[0] = Vec4::new(s("Tex A Tiling U", 0.407_954) * s("ScaleTiling_U", 1.0), s("Tex A Tiling V", 0.785_089) * s("ScaleTiling_V", 1.0), s("Tex A Speed U", 0.057_143) * s("SpeedScale_All", 1.0), s("Tex A Speed V", 1.016_463) * s("SpeedScale_All", 1.0));
            o.g[1] = Vec4::new(s("PanTex_ColorStrength", 0.0), s("Tex A Minimum Alpha", 0.0), s("Hide Artifacts (Exp)", 4.0), s("Alpha", 1.0));
            o.g[2] = Vec4::new(s("Edge Mask Center U", 0.5), s("Edge Mask Center V", 0.9), s("Edge Mask Width U", 0.0), s("Edge Mask Width V", 0.4));
            let base = x.v("BaseColor", [1.0, 1.0, 1.0, 1.0]);
            o.g[3] = Vec4::new(s("Edge Mask Softness", 2.5), s("Depth Fade Distance", 0.0), s("Distance (S)", 0.0), base.w);
            o.g[4] = x.v("EmissiveColor", [1.0, 1.0, 1.0, 1.0]);
            o.g[5] = x.v("AlphaChannel", [0.0, 0.0, 0.0, 1.0]);
            o.g[6] = Vec4::new(s("Use Vert Color for Opacity", 1.0), 0.0, 0.0, 0.0);
            o.textures[0] = x.t("Texture A", "VFX_T_Noise05_D");
            o.thicken = Some([s("Width Min", 15.0), s("Width Max", 40.0), s("Use Vert Color for Thickness", 1.0)]);
        }
        family::WISPY2 => {
            let name = x.0.chain.last().map(|c| c.name.to_ascii_lowercase()).unwrap_or_default();
            let patri = name == "vfx_mi_patrificuse_aoe_whispy_ring";
            let flip = name == "pm_wispyvapor_ribbon_flippendo_a";
            if patri {
                // VFX_MI_Patrificuse_AOE_Whispy_Ring (kit graph): the Flippendo graph on TexCoord[1]
                // (Rotator 0.002), lit (DefaultLit translucent, BaseColor = particle colour), no angle
                // fade, the world-noise WPO always on; opacity x DepthFade(Opacity) x VertexColor.r.
                let bits = W_FLIP | W_PATRI | W_WPO | W_PARTICLE_COLOR | if x.b("Invert Fresnel (B)_1", false) { W_INVERT } else { 0 };
                o.lit = true;
                o.g[0] = Vec4::new(bits as f32, 0.0, s("Opacity", 1.0), s("FadeDistance", 50.0));
                o.g[1] = Vec4::new(s("Tiling U (S)_3", 1.0), s("Tiling V (S)_3", 1.0), s("Speed U (S)_3", -0.001), s("Speed V (S)_3", 0.005));
                o.g[2] = Vec4::new(1.0, s("Power (S)_1", 0.5), 0.0, 0.0);
                o.g[3] = Vec4::ONE;
                o.g[4] = Vec4::new(s("B_9", 0.04), s("B_8", 0.004), s("B_5", 20.0), 0.0);
                o.g[5] = x.v("Movment", [0.1, 0.1, 0.25, 1.0]);
                o.textures[1] = x.t_or("", "/Game/VFX/Textures/VFX_T_DIST_NRM2_OLD_N");
                o.textures[0] = x.t_or("Texture", "/Game/VFX/Particles/Magic/Stupify/Demo_Textures/VFX_T_Stupify_Wisp_010_D");
                return;
            }
            if flip {
                let mut bits = x.bits(&[("Particle Color", false, W_PARTICLE_COLOR), ("Angle Baised Fade", false, W_ANGLE), ("World Position Offset", true, W_WPO), ("Invert Fresnel (B)", false, W_INVERT)]) as u32;
                bits |= W_FLIP;
                o.g[0] = Vec4::new(bits as f32, 0.0, 1.0, 50.0);
                o.g[1] = Vec4::new(s("Tiling U (S)", 1.0), s("Tiling V (S)", 1.0), s("Speed U (S)", -0.001), s("Speed V (S)", 0.005));
                o.g[2] = Vec4::new(s("Angle Fade Power", 1.0), s("Power (S)", 0.5), 0.0, 0.0);
                o.g[3] = x.v("Color", [2.0, 1.058_772, 0.294_973, 1.0]);
                o.g[4] = Vec4::new(s("B_5", 0.04), s("B_4", 0.004), s("B", 20.0), 0.0);
                o.g[5] = x.v("Movment", [0.1, 0.1, 1.0, 1.0]);
                o.textures[1] = (bits & W_WPO != 0).then(|| x.t("Offset", "VFX_T_DIST_NRM2_OLD_N")).flatten();
            } else {
                let bits = W_PARTICLE_COLOR | W_ANGLE | W_WPO;
                o.g[0] = Vec4::new(bits as f32, s("Rotation Angle (0-1) (S)", 0.0), s("Opacity", 1.0), s("FadeDistance", 50.0));
                o.g[1] = Vec4::new(s("Tiling U (S)_3", 1.0), s("Tiling V (S)_3", 1.0), s("Speed U (S)_3", -0.001), s("Speed V (S)_3", 0.005));
                o.g[2] = Vec4::new(s("Angle Baised Fade Amount", 1.0), 0.0, 0.0, 0.0);
                o.g[4] = Vec4::new(s("B_9", 0.04), s("B_8", 0.004), s("B_5", 20.0), 0.0);
                o.g[5] = x.v("Movment", [0.1, 0.1, 0.25, 1.0]);
                o.textures[1] = (o.g[4].z != 0.0).then(|| x.t("Offset Texture", "VFX_T_DIST_NRM2_OLD_N")).flatten();
            }
            o.textures[0] = x.t("Texture", "VFX_T_Stupify_Wisp_010_D");
        }
        family::FLAME => {
            // VFX_MM_FlameModUVSprite (Incendio's burn-out sprites) is the same graph with no
            // switches: ModUV and the world offset always on, no pan / angle fade / cheap contrast,
            // MF_BloomAdaptation (no daytime boost) instead of the DaytimeBoost adaptation.
            let sprite = x.0.chain.last().is_some_and(|c| c.name.eq_ignore_ascii_case("VFX_MM_FlameModUVSprite"));
            let bits = if sprite { (FL_MODUV | FL_WORLD) as f32 } else { x.bits(&[("Pan Flame Texture", false, FL_PAN), ("Use Angle Based Fade", false, FL_ANGLE), ("UseModUV", true, FL_MODUV), ("UseWorldOffset", true, FL_WORLD), ("Use Cheap contrast (B)", false, FL_CHEAP)]) };
            o.g[super::ports3::BOOST_SLOT].x = if sprite { 0.0 } else { s("Emissive Adaptation Outdoor Daytime Boost (S)", 0.466_666) };
            let b = bits as u32;
            o.g[0] = x.v("Emissive Color", [1.0, 1.0, 1.0, 1.0]);
            o.g[1] = Vec4::new(s("Emissive Strength", 1.0), s("Depth Fade Distance", 1.700_157), s("Alpha", 1.0), bits);
            o.g[2] = Vec4::new(s("Flame Tex Tiling U (S)", 1.0), s("Flame Tex Tiling V (S)", 1.0), s("Flame Tex Speed U (S)", 0.0), s("Flame Tex Speed V (S)", 0.0));
            o.g[3] = Vec4::new(s("ModUV Tiling U (S)", 0.37), s("ModUV Tiling V (S)", 0.5), s("ModUV Speed U (S)", 0.16), s("ModUV Speed V (S)", 1.0));
            o.g[4] = Vec4::new(s("ModUV Strength (S)", 0.2), s("Mod UV Bottom Mask Strength", 1.0), s("Angle Fade Exp (S)", 1.0), s("Cheap contrast dark (S)", 0.0));
            o.g[5] = Vec4::new(s("Cheap contrast bright (S)", 1.0), s("World Offset Bottom Mask Strength", 1.0), s("World Offset Strength", 25.0), 0.0);
            o.g[6] = Vec4::new(s("Offset Tiling U (S)", 0.01), s("Offset Tiling V (S)", 0.01), s("Offset Speed U (S)", 0.03), s("Offset Speed V (S)", 0.05));
            o.g[7] = x.v("World Offset Vector Multiplier", [1.0, 1.0, 2.0, 1.0]);
            o.textures[0] = x.t("Flame Texture (Mask)", "VFX_T_FlameBasic_D");
            o.textures[1] = (b & FL_MODUV != 0).then(|| x.t("ModUV Texture", "T_waterSplashA_N")).flatten();
            o.textures[2] = (b & FL_WORLD != 0).then(|| x.t("World Offset Texture", "VFX_T_Noise_Low_Packed_D")).flatten();
        }
        family::SHOCKWAVE => {
            o.distort = true;
            o.g[0] = Vec4::new(s("UVIndex 1", 1.0), s("UV1 Mask Saturation", 1.0), s("UV1 Mask Strength", 0.0), s("UV1 Scale Tiling", 1.0));
            o.g[1] = Vec4::new(s("UV1 Tiling U", 1.179_642), s("UV1 Tiling V", 1.179_642), s("UV1 Speed U", 0.019_047) * s("UV1 Scale Speed", 1.0), s("UV1 Speed V", -0.082_539) * s("UV1 Scale Speed", 1.0));
            let ms = s("Main Tiling Scale", 1.0);
            let sp = s("Main Speed Scale", 1.0);
            o.g[2] = Vec4::new(s("Tiling U (S)", 2.0) * ms, s("Tiling V (S)", 0.680_084) * ms, s("Speed U (S)", 0.050_794) * sp, s("Speed V (S)", 0.323_809) * sp);
            o.g[3] = Vec4::new(s("Main Mask Saturation", 1.0), s("Main Mask Strength", 0.530_159), s("Invert UV1 Distortion", 0.0), s("UV1 Distortion Strength", 0.546_032));
            o.g[4] = Vec4::new(s("Invert Main Distortion", 0.0), s("Main Distortion Strength", 0.303_175), s("Width", 1.0), s("Edge Bias (0-1)", 0.768_254));
            o.g[5] = x.v("Emissive Color", [1.0, 1.0, 1.0, 1.0]);
            o.g[6] = x.v("Edge Glow Color", [1.0, 0.432_969, 0.0, 1.0]);
            o.g[7] = Vec4::new(s("Emissive Strength", 1.0), s("Edge Glow Tighten", 0.8), s("Soften Edge Glow", 4.0), s("Edge Emissive Strength", 178.362_12) * s("Edge Emissive Scale", 1.0));
            o.g[8] = Vec4::new(s("Alpha", 1.0), s("Depth Fade Distance", 50.0), s("Index of Refraction", 0.967_301), 0.0);
            o.g[4].w = s("Edge Bias (0-1)", 0.768_254);
            o.g[9] = Vec4::new(0.0, super::ports::refract_k(), 0.0, 0.0);
            o.textures[0] = x.t("Main Mask Texture", "VFX_T_Noise05_D");
            o.textures[1] = x.t("UV1 Mask Texture", "VFX_T_Noise05_D");
            o.textures[2] = x.t("Normal Map", "VFX_T_ChromaticCellNoise_N");
        }
        family::ZAP => {
            // Textures (kit dump, import table fixed 2026-10-20; spellmat3/kit/Ribbon_Zap_Adv.txt):
            // TextureSample_0 = /Game/VFX/Textures/Trails/VFX_T_LightningTrail_02_E (core, x particle
            // colour x B), TextureSample_1 = .../VFX_T_LightningTrail_02b_E (glow, x Param2), "ModUV
            // Texture" = /Game/VFX/Textures/Noises/VFX_T_ChromaticCellNoise_N (normal sampler),
            // "Erosion Texture" = /Game/VFX/Textures/Noises/VFX_T_Noise05_D.
            let bits = x.bits(&[("UseCustomTiling", true, Z_CUSTOM_TILING), ("UseFresnel", false, Z_FRESNEL)]);
            o.g[0] = Vec4::new(bits, s("CustomTilingDistance", 100.0), s("Exp", 2.0), s("B", 83.264_63));
            o.g[1] = Vec4::new(s("Center U (S)", 0.5), s("Center V (S)", 0.5), s("Width U (S)", 1.0), s("Width V (S)", 0.5));
            o.g[2] = Vec4::new(s("Emissive Tiling U (S)", 0.257_143), s("Emissive Tiling V (S)", 1.0), s("Emissive Speed U (S)", 0.0), s("Emissive Speed V (S)", 0.0));
            o.g[3] = Vec4::new(s("ModUV Tiling U (S)", 0.307_143), s("ModUV Tiling V (S)", 0.247_62), s("ModUV Speed U (S)", 0.123_81), s("ModUV Speed V (S)", 0.038_096));
            o.g[4] = Vec4::new(s("Swizzle Texture Channels (0-1)", 1.0), s("ModUV Strength", 0.3), s("Scale Strength U (S)", 0.0), s("Scale Strength V (S)", 1.0));
            let p2 = x.v("Param2", [0.040_319_387, 0.055_825_945, 0.208_333_33, 1.0]);
            o.g[5] = Vec4::new(p2.x, p2.y, p2.z, s("C", 1.0));
            o.g[6] = Vec4::new(s("Erosion Tiling U (S)", 1.114_286), s("Erosion Tiling V (S)", 0.599_999), s("Erosion Speed U (S)", 0.05), s("Erosion Speed V (S)", 0.05));
            o.g[7] = Vec4::new(s("Sharpen (0-1) (S)", 0.342_857), s("Cheap contrast dark (S)", 0.0), s("Cheap contrast bright (S)", 1.0), 0.0);
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/Trails/VFX_T_LightningTrail_02_E");
            o.textures[1] = x.t_or("", "/Game/VFX/Textures/Trails/VFX_T_LightningTrail_02b_E");
            o.textures[2] = x.t_or("ModUV Texture", "/Game/VFX/Textures/Noises/VFX_T_ChromaticCellNoise_N");
            o.textures[3] = x.t_or("Erosion Texture", "/Game/VFX/Textures/Noises/VFX_T_Noise05_D");
        }
        family::ICEDEEP => {
            // Opaque MSM_Subsurface (kit graph spellmat2/kit/VFX_MM_Ice_Deep.txt): the bump-offset
            // parallax (camera vector in tangent space, from the pixel's derivative frame), the
            // IceShardA normal map, Roughness, and UE's subsurface BxDF with Opacity = SSAmount.
            o.lit = true;
            o.g[0] = Vec4::new(s("Exp_2", 1.727_456), s("SSAmount", 0.641_27), s("Power (S)", 0.797_716), s("Roughness", 0.069_842));
            o.g[1] = x.v("Subsurface Color", [1.321_966, 1.628_478, 2.0, 0.0]);
            o.g[2] = Vec4::new(s("ParallaxDepth", -0.163_492), s("Exp", 1.398_008), s("ParallaxOffset", 0.126_985), 0.0);
            o.textures[0] = x.t_or("BaseColor", "/Game/VFX/Textures/VFX_T_Ice_D");
            o.textures[1] = x.t_or("", "/Game/VFX/Textures/VFX_T_Ice_R");
            o.textures[2] = x.t_or("Normal", "/Game/VFX/Textures/VFX_T_IceShardA_N");
        }
        family::SMOKEFAKE => {
            // Lit translucent; Use Flipbook off (every spell instance).
            o.lit = true;
            let modv = x.b("Use Mod UV Distortion", true);
            o.g[0] = Vec4::new(if modv { 1.0 } else { 0.0 }, s("Use Fake Sun Direction", 0.723_809), s("Fake Shadow Strength", 1.0), s("FadeDistance", 100.0));
            o.g[1] = Vec4::new(s("ModUV Tiling U (S)", 1.0), s("ModUV Tiling V (S)", 1.0), s("ModUV Pan Speed U (S)", 0.0), s("ModUV Pan Speed V (S)", 0.0));
            o.g[2] = Vec4::new(s("Normal Tiling U", 1.0), s("Normal Tiling V", 1.0), s("Normal Speed U", 0.0), s("Normal Speed V", 0.0));
            o.g[3] = Vec4::new(s("ModUV Strength (S)", 0.0), s("Normal Map Intensity", 0.761_904), 0.0, 0.0);
            let fake = x.v("Fake Light Direction", [0.0, 0.0, -1.0, 1.0]);
            // UE (x, y, z up) -> Bevy (x, z, y).
            o.g[4] = Vec4::new(fake.x, fake.z, fake.y, 0.0);
            o.g[5] = x.v("Alpha Channel", [1.0, 0.0, 0.0, 0.0]);
            o.textures[0] = x.t("Opacity Mask Texture", "VFX_T_smokeCloud_Dal_BPF_D");
            o.textures[1] = x.t("Sphere Normal Map", "VFX_T_Sphere_N");
            o.textures[2] = x.t("Detail Normal Map", "VFX_T_Wavy_N");
            o.textures[3] = modv.then(|| x.t("Mod UV Texture", "VFX_T_RibbonOffset_N")).flatten();
            o.curve_row = Some(("/Game/VFX/CurveAtlas/VFX_CA_CurveAtlasMaterialAnims", s("Fake Shadow Curve", 6.0).max(0.0) as usize));
        }
        family::RBSHOCK => {
            o.distort = true;
            let sp = s("Speed Scale", 3.400_164);
            o.g[0] = Vec4::new(s("Tex 0 Tiling U", 3.0), s("Tex 0 Tiling V", 0.746_651), s("Tex 0 Speed U", 0.095_238) * sp, s("Tex 0 Speed V", 0.330_159) * sp);
            o.g[1] = Vec4::new(s("Tex 1 Tiling U", 2.0), s("Tex 1 Tiling V", 0.415_873), s("Tex 1 Speed U", -0.019_048) * sp, s("Tex 1 Speed V", 0.253_968) * sp);
            o.g[2] = Vec4::new(s("Texture Blend", 0.657_142), s("Glow Erosion Alpha", 0.841_27), s("Glow Erosion Sharpen", 0.241_27), s("Band Distortion", 0.112_857));
            o.g[3] = Vec4::new(s("Band Edge Width", 0.050_794), s("Band Position", 0.4), s("Band Width", 0.828_571), s("Band Bias", 0.897_302));
            o.g[4] = Vec4::new(s("Band Soften Exp", 1.0), s("Colorize", 0.765_079), s("MinVertColor", 0.0), s("Fresnel Contrast Dark", 0.0));
            o.g[5] = Vec4::new(s("Fresnel Contrast Bright", 1.5), s("Fresnel Exponent", 1.0), s("IOR", 0.897_461), if x.b("Use Colorize from Textures", true) { 1.0 } else { 0.0 });
            o.g[9] = Vec4::new(0.0, refract_k(), 0.0, 0.0);
            o.textures[0] = x.t("Texture 0", "VFX_T_SwirlNoise_05_Chroma_D");
            o.textures[1] = x.t("Texture 1", "VFX_T_SwirlNoise_05_Chroma_D");
            o.textures[2] = x.t("Normal Map", "VFX_T_DistortionNoise_N");
        }
        family::SPECKS => {
            o.g[0] = Vec4::new(s("SphereMask Hardness", 0.0), 0.0, 0.0, 0.0);
        }
        family::LITPORT => {
            // Kit graphs (spellmat3/kit/{lit,ambient_lit,lit_LowDirectionalIntensity}.txt): the three
            // share every node on the switch paths HL's spell instances use; they differ in their
            // TranslucencyDirectionalLightingIntensity (1.1 / 0.7 / 0.45, TLM_VolumetricDirectional).
            // 2026-10-20: Use Height Fade (MF_HeightFade: saturate((HeightMask - WorldPosition.z) /
            // HeightBlendDist)), ambient_lit's UseModUV (VFX_MF_ModUV of the Texture's UVs, strength x
            // DynamicParameter.b, the ModUV texture panned from (DynamicParameter.a, random)) and Use
            // Refraction (MF_Refraction(opacity) through the transmissive phase) are ported too (no
            // spell instance sets them). Not ported: Gradient Remapping, ObscureWithCustomDepth (no
            // custom depth), Scale Particle by Camera Distance / near-camera collapse, the rain /
            // interior-volume masks (no interior volumes: x 1), lit_Low's EdgeHighlight.
            let master = x.0.chain.last().map(|c| c.name.to_ascii_lowercase()).unwrap_or_default();
            let dir = if master.contains("lowdirectional") {
                0.45
            } else if master.contains("ambient_lit") {
                0.7
            } else {
                1.1
            };
            let bits = x.bits(&[
                ("Use SubUV Texture", false, L_SUBUV),
                ("Use Color as Alpha", false, L_COLOR_ALPHA),
                ("Use SphereMask", false, L_SPHERE),
                ("Use Texture For Color", true, L_TEX_COLOR),
                ("Use Emissive", false, L_EMISSIVE),
                ("Use Alpha Erosion", false, L_EROSION),
                ("Use Alpha", true, L_ALPHA),
                ("Use Normal Map", false, L_NORMAL),
                ("UseFlipbookAtlas", false, L_ATLAS),
                ("ParticleRelativeTime", false, L_REL_TIME),
                ("Use Height Fade", false, L_HEIGHT),
                ("UseModUV", false, L_MODUV),
                ("Use Refraction", false, L_REFRACT),
                ("Use Gradient Remapping", false, if gradient_remap_enabled() { L_GRADIENT } else { 0 }),
                ("Animate Gradient", false, L_GRAD_ANIM),
            ]);
            let b = bits as u32;
            o.lit = true;
            o.g[0] = Vec4::new(bits, s("FadeDistance", 20.0), s("SphereMask Power", 1.0), s("Alpha Erosion Softness", 1.0));
            o.g[1] = Vec4::new(s("Alpha Erosion Multiplier", 1.0), s("Emissive Threshold", 0.0), s("Emissive Amount", 1.0), s("Normal Strength", 1.0));
            o.g[2] = Vec4::new(s("FlipbookSpeed", 0.0), s("Rows", 1.0), s("Columns", 1.0), dir);
            o.remap_min = x.v("Remap BaseColor Min", [0.0, 0.0, 0.0, 0.0]);
            o.remap_max = x.v("Remap BaseColor Max", [1.0, 1.0, 1.0, 0.0]);
            let sub = b & L_SUBUV != 0;
            o.textures[0] = if sub { x.t_or("Texture SubUV", "/Game/VFX/Textures/Flipbooks/VFX_T_Smoke_8x8_D") } else { x.t_or("Texture", "/Game/VFX/Textures/VFX_T_Wisps_D") };
            if b & L_NORMAL != 0 {
                o.textures[1] = if sub { x.t_or("Normal SubUV", "/Game/VFX/Textures/Flipbooks/VFX_T_Smoke_8x8_01_N") } else { x.t_or("Normal Texture", "/Game/VFX/Textures/VFX_T_Wisps_N") };
            }
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
            o.g[3] = Vec4::new(s("HeightMask", 100_000.0), s("HeightBlendDist", 30.0), s("Refraction Amount", 1.6), s("Refraction Fade Distance", 2000.0));
            o.g[4] = Vec4::new(s("MoUV Tiling U", 1.0), s("ModUV Tiling V", 1.0), s("ModUV Speed U", 0.0), s("ModUV Speed V", 0.0));
            o.g[5] = Vec4::new(s("ModUV Swizzle (0-1)", 1.0), s("ModUV Strength (S)", 0.05), refract_k(), 0.0);
            if b & L_MODUV != 0 && master.contains("ambient_lit") {
                o.textures[2] = x.t_or("ModUV Texture", "/Game/RiggedObjects/MasterMaterials/BaseTexture/T_Blank_N");
            }
            if b & L_REFRACT != 0 {
                o.distort = true;
            }
            // MF_Gradient_Remapping: the colour is the Gradient Texture at (texture red, 0.1 or the
            // particle's relative time), before Remap BaseColor Min / Max (HL's oil torch flame).
            if b & L_GRADIENT != 0 {
                o.textures[3] = x.t_or("Gradient Texture", "/Game/VFX/Textures/TEST/T_FX_Grad_Test_G");
            }
        }
        family::PANNING => {
            // Kit graph spellmat3/kit/Panning.txt (unlit). Not ported: UseRedBlueCutout (custom
            // stencil / rift collection), Scale Particle by Camera Distance, the unused normal map.
            let bits = x.bits(&[("UseMaskTexture", false, PN_MASK_TEX), ("Use Alpha Erosion", false, PN_EROSION), ("Color Remapping", true, PN_REMAP), ("Use Emissive", true, PN_EMISSIVE)]);
            o.g[0] = Vec4::new(s("TextureTileX", 1.0), s("TextureTileY", 1.0), s("TexturePanX", 0.0), s("TexturePanY", 0.2));
            o.g[1] = Vec4::new(bits, s("FadeDistance", 50.0), s("MaskStrength", 1.0), s("Alpha Contrast", 0.0));
            o.g[2] = Vec4::new(s("Alpha Min", 0.05), s("Alpha Softness", 0.25), 0.0, if pan_gradient_unclamped() { 1.0 } else { 0.0 });
            o.g[3] = x.v("AlphaChannel", [0.0, 1.0, 0.0, 0.0]);
            o.g[4] = x.v("MaskChannel", [0.0, 1.0, 0.0, 0.0]);
            o.remap_min = x.v("Remap BaseColor Min", [0.0, 0.0, 0.0, 0.0]);
            o.remap_max = x.v("Remap BaseColor Max", [1.0, 1.0, 1.0, 0.0]);
            o.textures[0] = x.t_or("Texture", "/Game/VFX/Textures/VFX_T_Wisps_2_D");
            o.textures[1] = (bits as u32 & PN_MASK_TEX != 0).then(|| x.t_or("Mask", "/Game/VFX/Textures/Gradients/VFX_T_Circle_LerpMask_D")).flatten();
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
        }
        family::FIREFB => {
            // Kit graph spellmat3/kit/FireFlipbook.txt. VFX_MP_DragonFireCin's defaults (nothing
            // drives the collection in spells): FireAlpha 1, the sphere mask at UE (630910,
            // -671825, -77770) cm, radius 325.5463, hardness 0.7 (6 km away: 1 - mask = 1).
            let bits = x.bits(&[("UseFlipbookAtlas", false, FF_ATLAS), ("ParticleRelativeTime", false, FF_REL_TIME)]);
            o.g[0] = Vec4::new(s("Exp_1", 4.0), s("Exp", 1.0), s("FadeDistance", 17.756_674), bits);
            o.g[1] = x.v("Dark", [0.442_708, 0.130_491_63, 0.002_305_762, 1.0]);
            o.g[2] = x.v("Param", [5.0, 0.987_522_3, 0.187_714_1, 1.0]);
            o.g[3] = Vec4::new(s("FlipbookSpeed", 0.5), s("Rows", 8.0), s("Columns", 8.0), 1.0);
            o.g[4] = x.v("Channel", [0.0, 1.0, 0.0, 0.0]);
            o.g[5] = Vec4::new(630_910.0, -671_825.0, -77_770.0, 325.546_3);
            o.g[6] = Vec4::new(0.7, 0.0, 0.0, 0.0);
            o.textures[0] = x.t_or("Texture", "/Game/Cinematics/Marketing/MKT_Random_DragonFire/VFX/VFX_T_FlamesPaint_D");
        }
        family::BOLT => {
            // Kit graph spellmat3/kit/RibbonBolt.txt + fn/VFX_MF_RibbonBoltUVs.txt.
            let bits = x.bits(&[("Flip Texture Direction", true, B_FLIP)]);
            o.g[0] = Vec4::new(bits, s("Tiling U (S)", 2.0), 0.0, 0.0);
            o.textures[0] = x.t_or("", "/Game/Cinematics/Missions/WET/WET_01/VFX/VFX_T_RibbonBoltA_E");
        }
        family::ICECHUNK => {
            // Kit graph spellmat3/kit/IceChunks.txt: QualitySwitch Low / Medium = DefaultLit (High /
            // Epic: SingleLayerWater); opaque. BaseColor = VFX_T_Ice_D at the ice tiling; Specular,
            // Roughness = max(Ice_D.g ^ Exp, B_2); Normal = MF_NormalIntensity(T_Cairn_RockPile_N)
            // on the pixel's derivative frame; AO = T_Cairn_RockPile_MSK.b; the icicle WPO
            // (instanced meshes: DynamicParameter IcicleScale along the particle-space direction).
            o.lit = true;
            let k = s("Scale Ice Tiling", 2.822_365);
            o.g[0] = Vec4::new(s("Ice Tiling U", 2.0) * k, s("Ice Tiling V", 1.0) * k, s("Specular", 1.0), s("Intensity (S)", 1.0));
            o.g[1] = Vec4::new(s("Exp", 5.0), s("B_2", 0.253_968), s("IcicleSharpness", 2.0), s("IcicleLength", 66.455_09));
            o.textures[0] = x.t_or("", "/Game/VFX/Textures/Meshes/VFX_T_Ice_D");
            o.textures[1] = x.t_or("", "/Game/Environment/Cairn_Dungeon/Textures/Props/T_Cairn_RockPile_N");
            o.textures[2] = x.t_or("", "/Game/Environment/Cairn_Dungeon/Textures/Props/T_Cairn_RockPile_MSK");
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::decode::material::{ChainEntry, Material};

    fn inst(master: &str, scalars: &[(&str, f32)], switches: &[(&str, bool)], textures: &[(&str, &str)], referenced: &[&str]) -> Material {
        Material {
            path: "/Game/Test/MI".into(),
            chain: vec![ChainEntry { path: master.into(), name: master.rsplit('/').next().unwrap_or("").into(), referenced_textures: referenced.iter().map(|s| s.to_string()).collect(), ..Default::default() }],
            scalars: scalars.iter().map(|(n, v)| (n.to_string(), *v, String::new())).collect(),
            switches: switches.iter().map(|(n, v)| (n.to_string(), *v, String::new())).collect(),
            textures: textures.iter().map(|(n, v)| (n.to_string(), Some(v.to_string()), String::new())).collect(),
            ..Default::default()
        }
    }

    fn gm(fam: u32, m: &Material) -> GraphMat {
        super::super::masters::graph_mat(fam, m)
    }

    const LF: &str = "/Game/VFX/MasterMaterials/Particles/VFX_MM_LensFlare_Master";
    const LF2: &str = "/Game/VFX/MasterMaterials/VFX_MM_LensFlare_Master_v02";

    #[test]
    fn lens_flare_switches_textures_and_flare_terms() {
        // VFX_MI_LensFlare_Glow_Depulso: sphere mask, soften, offset; no texture bound.
        let m = inst(
            LF,
            &[("Emissive Boost", 10.0), ("Soften Strength (S)", 782.6354), ("Size by Distance (0 = normal scale, 1 = constant scale)", 0.1), ("Axis Offset Multiplier (Also uses Particle Dynamic Parameter 1)", 0.0)],
            &[("Use Offset", true), ("Use Soften and Fade", true), ("Use Sphere Mask", true)],
            &[("Color and Alpha Map", "/T/Anamorphic")],
            &["/Game/VFX/Textures/VFX_T_Flare01_D", "/Game/VFX/Textures/VFX_T_ChromaWheel_E"],
        );
        let g = gm(family::LENSFLARE, &m);
        let bits = g.g[0].x as u32;
        assert_eq!(bits, sw::LF_SOFTEN | sw::LF_SPHERE | sw::LF_RING_RAYS | sw::LF_TEX_CHROMA | sw::LF_MUL_ALPHA | sw::LF_FLARE_OPACITY, "{bits:#x}");
        assert_eq!(g.g[0].y, 10.0, "Emissive Boost with soften on");
        assert!(g.textures[0].is_none(), "the sphere mask replaces the colour map");
        assert!(g.textures[2].is_none(), "no cheap chromatic sphere");
        let f = g.flare.expect("flare terms");
        assert!(f.wpo && f.opacity && !f.v02);
        assert_eq!((f.size_by_distance, f.axis_offset), (0.1, 0.0));
        // The default path (PMI_LensFlare_Basic07): texture with chromatic aberration, alpha.
        let m = inst(LF, &[], &[], &[("Color and Alpha Map", "/T/Bokeh")], &[]);
        let g = gm(family::LENSFLARE, &m);
        assert_eq!(g.g[0].x as u32 & (sw::LF_SOFTEN | sw::LF_SPHERE | sw::LF_TEX_CHROMA), sw::LF_TEX_CHROMA);
        assert_eq!(g.g[0].y, 1.0, "no boost without soften");
        assert_eq!(g.textures[0].as_deref(), Some("/T/Bokeh"));
        assert_eq!(g.g[1].w, 1.0, "the non-soften Soften Exponent");
        // v02 and FlashAndGlow variants.
        let g = gm(family::LENSFLARE, &inst(LF2, &[], &[("Use Procedural Ring", true)], &[], &[]));
        assert!(g.g[0].x as u32 & sw::LF_V02 != 0 && g.flare.is_some_and(|f| f.v02));
        assert!(g.textures[0].is_none(), "the procedural ring needs no texture");
        assert_eq!((g.g[5].x, g.g[5].y), (1.5, 1.7), "v02's dirt tiling defaults");
        let g = gm(family::LENSFLARE, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_FlashAndGlow_Master", &[("FadeDistance", 25.0)], &[], &[], &["/G/VFX_T_Flare01_D"]));
        assert!(g.g[0].x as u32 & sw::LF_FLASHGLOW != 0 && g.flare.is_none());
        assert_eq!(g.g[0].w, 25.0);
        assert_eq!(g.textures[0].as_deref(), Some("/G/VFX_T_Flare01_D"), "the master's own default map");
    }

    #[test]
    fn refraction_ports_are_distortions_with_their_defaults() {
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Refraction", &[("IndexofRefraction", 0.93), ("TileY", 0.3)], &[("UseUVDistortion", true)], &[("Normal Map", "/T/N")], &["/G/VFX_T_Circle_Sphere_D", "/G/VFX_T_RibbonOffset_N"]);
        let g = gm(family::REFRACT, &m);
        assert!(g.distort);
        assert_eq!(g.g[0], Vec4::new(sw::RF_UV_DISTORT as f32, 0.93, 100.0, 1.0));
        assert_eq!(g.g[1].y, 0.3);
        assert_eq!(g.textures[0].as_deref(), Some("/T/N"));
        assert_eq!(g.textures[1].as_deref(), Some("/G/VFX_T_Circle_Sphere_D"));
        assert_eq!(g.textures[3].as_deref(), Some("/G/VFX_T_RibbonOffset_N"));
        assert_eq!(g.g[4].x, 50.0);
        let m = inst("/Game/VFX/MasterMaterials/VFX_MM_RadialBlur_Distortion", &[("Refraction Strength", 0.0538)], &[], &[], &["/G/VFX_T_Cone_N", "/G/VFX_T_Noise04_D"]);
        let g = gm(family::REFRACT, &m);
        assert!(g.distort && g.g[0].x as u32 == sw::RF_RADIAL_BLUR);
        assert!((g.g[7].w - 0.0538).abs() < 1e-6);
        assert_eq!(g.textures[0].as_deref(), Some("/G/VFX_T_Cone_N"));
    }

    #[test]
    fn spline_thicken_reads_widths_and_edge_mask() {
        let m = inst("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_SplineThicken_Pan", &[("Width Max", 60.0), ("SpeedScale_All", 2.0)], &[("IsParticleMaterial", true)], &[], &["/G/VFX_T_Noise05_D"]);
        let g = gm(family::SPLINE, &m);
        assert_eq!(g.thicken, Some([15.0, 60.0, 1.0]));
        assert!((g.g[0].w - 2.0 * 1.016_463).abs() < 1e-5);
        assert_eq!(g.g[2], Vec4::new(0.5, 0.9, 0.0, 0.4));
        assert_eq!(g.g[5], Vec4::new(0.0, 0.0, 0.0, 1.0));
        assert_eq!(g.textures[0].as_deref(), Some("/G/VFX_T_Noise05_D"));
    }

    /// SplineThicken's offset: half the remapped width either side, along the camera-perpendicular axis.
    #[test]
    fn spline_thicken_width_remap() {
        assert!((thicken_width([15.0, 40.0, 1.0], 0.5, 1.0) - 27.5).abs() < 1e-5);
        assert!((thicken_width([15.0, 40.0, 0.0], 0.5, 1.0) - 40.0).abs() < 1e-5);
        assert!((thicken_width([15.0, 40.0, 1.0], 1.0, 0.0) - 15.0).abs() < 1e-5);
    }

    #[test]
    fn wispy_vapor_variants() {
        let m = inst("/Game/VFX/MasterMaterials/Base_Mat/PM_WispyVapor_Ribbon_darin_Niagara", &[("B_5", 0.0), ("FadeDistance", 10.0), ("Angle Baised Fade Amount", 0.75)], &[], &[("Texture", "/T")], &[]);
        let g = gm(family::WISPY2, &m);
        assert_eq!(g.g[0].x as u32, sw::W_PARTICLE_COLOR | sw::W_ANGLE | sw::W_WPO);
        assert_eq!((g.g[0].w, g.g[2].x), (10.0, 0.75));
        assert!(g.textures[1].is_none(), "B_5 = 0: no offset texture");
        let m = inst("/Game/VFX/MasterMaterials/Base_Mat/PM_WispyVapor_Ribbon_Flippendo_A", &[], &[("Angle Baised Fade", true), ("Particle Color", true), ("World Position Offset", false)], &[("Texture", "/T")], &["/G/VFX_T_DIST_NRM2_OLD_N"]);
        let g = gm(family::WISPY2, &m);
        assert_eq!(g.g[0].x as u32, sw::W_FLIP | sw::W_PARTICLE_COLOR | sw::W_ANGLE);
        assert!(g.textures[1].is_none());
        let g = gm(family::WISPY2, &inst("/Game/VFX/MasterMaterials/Base_Mat/PM_WispyVapor_Ribbon_Flippendo_A", &[], &[], &[], &["/G/VFX_T_DIST_NRM2_OLD_N"]));
        assert_eq!(g.g[0].x as u32, sw::W_FLIP | sw::W_WPO, "defaults: Color, WPO on");
        assert_eq!(g.textures[1].as_deref(), Some("/G/VFX_T_DIST_NRM2_OLD_N"));
        assert_eq!(g.g[3].x, 2.0);
    }

    #[test]
    fn flame_mod_uv_switches() {
        let path = "/Game/VFX/MasterMaterials/Particles/VFX_MM_FlameModUVBasic";
        let g = gm(family::FLAME, &inst(path, &[], &[], &[], &["/G/VFX_T_FlameBasic_D", "/G/T_waterSplashA_N", "/G/VFX_T_Noise_Low_Packed_D"]));
        assert_eq!(g.g[1].w as u32, sw::FL_MODUV | sw::FL_WORLD, "defaults: ModUV + world offset");
        assert_eq!(g.textures[..3], [Some("/G/VFX_T_FlameBasic_D".into()), Some("/G/T_waterSplashA_N".into()), Some("/G/VFX_T_Noise_Low_Packed_D".into())]);
        let m = inst(path, &[("Angle Fade Exp (S)", 2.0), ("Depth Fade Distance", 105.7)], &[("Pan Flame Texture", true), ("UseModUV", false), ("Use Angle Based Fade", true), ("UseWorldOffset", false)], &[("Flame Texture (Mask)", "/F")], &[]);
        let g = gm(family::FLAME, &m);
        assert_eq!(g.g[1].w as u32, sw::FL_PAN | sw::FL_ANGLE);
        assert!(g.textures[1].is_none() && g.textures[2].is_none());
        assert_eq!((g.g[4].z, g.g[1].y), (2.0, 105.7));
    }

    #[test]
    fn shockwave_is_a_refracting_port_with_its_masks() {
        let m = inst("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Shockwave", &[("Width", 0.511_111), ("Main Speed Scale", 2.0), ("Speed V (S)", 0.5)], &[("UseBloomAdaptation", true)], &[], &["/G/VFX_T_Noise05_D", "/G/VFX_T_ChromaticCellNoise_N"]);
        let g = gm(family::SHOCKWAVE, &m);
        assert!(g.distort);
        assert_eq!(g.g[2].w, 1.0, "Speed V x Main Speed Scale");
        assert!((g.g[4].z - 0.511_111).abs() < 1e-6);
        assert_eq!(g.textures[2].as_deref(), Some("/G/VFX_T_ChromaticCellNoise_N"));
        assert_eq!(g.g[6], Vec4::new(1.0, 0.432_969, 0.0, 1.0));
    }

    /// VFX_MF_FadeInAndOut_Biased (width 0): a triangle peaking at the bias.
    #[test]
    fn fade_in_and_out_biased_peaks_at_the_bias() {
        let f = |x: f32, b: f32| (x / b).clamp(0.0, 1.0) * (1.0 - ((x - b) / (1.0 - b)).clamp(0.0, 1.0));
        assert_eq!(f(0.4, 0.4), 1.0);
        assert!((f(0.2, 0.4) - 0.5).abs() < 1e-6 && (f(0.7, 0.4) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn zap_and_ice_deep_defaults() {
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Zap_Adv", &[("CustomTilingDistance", 438.8)], &[], &[], &["/G/VFX_T_ChromaticCellNoise_N", "/G/VFX_T_Noise05_D", "/G/VFX_T_LightningTrail_02_E", "/G/VFX_T_LightningTrail_02b_E"]);
        let g = gm(family::ZAP, &m);
        assert_eq!(g.g[0].x as u32, sw::Z_CUSTOM_TILING);
        assert_eq!(g.g[0].y, 438.8);
        assert_eq!(g.textures, [Some("/G/VFX_T_LightningTrail_02_E".into()), Some("/G/VFX_T_LightningTrail_02b_E".into()), Some("/G/VFX_T_ChromaticCellNoise_N".into()), Some("/G/VFX_T_Noise05_D".into())]);
        // No referenced-texture list: the kit graph's own package paths.
        let g = gm(family::ZAP, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Zap_Adv", &[], &[], &[], &[]));
        assert_eq!(g.textures[0].as_deref(), Some("/Game/VFX/Textures/Trails/VFX_T_LightningTrail_02_E"));
        assert_eq!(g.textures[1].as_deref(), Some("/Game/VFX/Textures/Trails/VFX_T_LightningTrail_02b_E"));
        assert_eq!(g.textures[3].as_deref(), Some("/Game/VFX/Textures/Noises/VFX_T_Noise05_D"));
        let g = gm(family::ICEDEEP, &inst("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Ice_Deep", &[("Exp_2", 1.112_355)], &[], &[("BaseColor", "/B")], &[]));
        assert!(g.lit);
        assert_eq!(g.g[0].x, 1.112_355);
        assert_eq!(g.textures[0].as_deref(), Some("/B"));
    }

    /// Stream A3 (2026-10-20): the lit trio share one port and differ in their directional
    /// lighting intensity; switches, kit defaults and the SubUV / 2D texture slots.
    #[test]
    fn lit_port_masters_and_switches() {
        let lit = |m: &str, sw: &[(&str, bool)], tex: &[(&str, &str)]| gm(family::LITPORT, &inst(m, &[("Emissive Amount", 16.19)], sw, tex, &[]));
        let g = lit("/Game/VFX/MasterMaterials/Particles/VFX_MM_lit", &[("Use SubUV Texture", true), ("Use Normal Map", true), ("Use Emissive", true)], &[("Texture SubUV", "/T/Sub_D"), ("Normal SubUV", "/T/Sub_N"), ("Texture", "/T/Flat_D")]);
        let b = g.g[0].x as u32;
        assert_eq!(b, sw::L_SUBUV | sw::L_NORMAL | sw::L_EMISSIVE | sw::L_TEX_COLOR | sw::L_ALPHA);
        assert!(g.lit);
        assert_eq!(g.g[2].w, 1.1);
        assert_eq!(g.g[0].y, 20.0, "kit FadeDistance");
        assert_eq!(g.g[1].z, 16.19);
        assert_eq!(g.textures[0].as_deref(), Some("/T/Sub_D"));
        assert_eq!(g.textures[1].as_deref(), Some("/T/Sub_N"));
        assert_eq!(g.near_cam, Some((32.0, 256.0)));
        let g = lit("/Game/VFX/MasterMaterials/Particles/VFX_MM_ambient_lit", &[("UseFlipbookAtlas", true)], &[]);
        assert_eq!(g.g[2].w, 0.7);
        assert_eq!(g.g[0].x as u32 & sw::L_ATLAS, sw::L_ATLAS);
        assert_eq!(g.textures[0].as_deref(), Some("/Game/VFX/Textures/VFX_T_Wisps_D"), "kit default texture");
        assert!(g.textures[1].is_none(), "no normal map without the switch");
        assert_eq!(lit("/Game/VFX/World_Events/Announce/DragonFight/VFX_MM_lit_LowDirectionalIntensity", &[], &[]).g[2].w, 0.45);
    }

    #[test]
    fn panning_fire_bolt_and_ice_chunk_defaults() {
        let g = gm(family::PANNING, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Panning", &[("TextureTileX", 0.228_571)], &[], &[], &[]));
        assert_eq!(g.g[1].x as u32, sw::PN_REMAP | sw::PN_EMISSIVE);
        assert_eq!(g.g[0], Vec4::new(0.228_571, 1.0, 0.0, 0.2));
        assert_eq!((g.g[1].y, g.g[2].x, g.g[2].y), (50.0, 0.05, 0.25));
        assert!(g.textures[1].is_none());
        let g = gm(family::PANNING, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Panning", &[], &[("UseMaskTexture", true)], &[("Mask", "/T/M")], &[]));
        assert_eq!(g.textures[1].as_deref(), Some("/T/M"));
        let g = gm(family::FIREFB, &inst("/Game/Cinematics/Marketing/MKT_Random_DragonFire/VFX/VFX_MM_FireFlipbook_CIN_Dragon_", &[("Exp_1", 3.93)], &[], &[("Texture", "/T/F")], &[]));
        assert_eq!(g.g[0].x, 3.93);
        assert_eq!(g.g[0].z, 17.756_674);
        assert_eq!(g.g[4], Vec4::new(0.0, 1.0, 0.0, 0.0), "Channel: green");
        assert_eq!(g.textures[0].as_deref(), Some("/T/F"));
        let g = gm(family::BOLT, &inst("/Game/Cinematics/Missions/WET/WET_01/VFX/VFX_MM_RibbonBolt", &[], &[], &[], &[]));
        assert_eq!((g.g[0].x as u32, g.g[0].y), (sw::B_FLIP, 2.0));
        assert_eq!(g.textures[0].as_deref(), Some("/Game/Cinematics/Missions/WET/WET_01/VFX/VFX_T_RibbonBoltA_E"));
        let g = gm(family::ICECHUNK, &inst("/Game/VFX/Particles/Magic/Glacius/VFX_MM_IceChunks", &[], &[], &[], &[]));
        assert!(g.lit);
        assert!((g.g[0].x - 2.0 * 2.822_365).abs() < 1e-5 && (g.g[0].y - 2.822_365).abs() < 1e-5);
        assert_eq!(g.textures[0].as_deref(), Some("/Game/VFX/Textures/Meshes/VFX_T_Ice_D"));
    }

    #[test]
    fn smoke_fake_lit_reads_its_curve_row() {
        let m = inst("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Smoke_FakeLitBloomEA", &[("Fake Shadow Curve", 7.0), ("Use Fake Sun Direction", 0.504_761)], &[("Use Flipbook", false), ("Use Mod UV Distortion", true)], &[], &[]);
        let g = gm(family::SMOKEFAKE, &m);
        assert!(g.lit);
        assert_eq!(g.curve_row, Some(("/Game/VFX/CurveAtlas/VFX_CA_CurveAtlasMaterialAnims", 7)));
        assert_eq!(g.g[4], Vec4::new(0.0, -1.0, 0.0, 0.0), "fake light straight down");
        assert_eq!(g.g[0].x, 1.0);
    }

    /// Real data: the CloudGrad row decodes (skipped without an HL install).
    #[test]
    fn cloud_grad_row_decodes() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let c = atlas_row_samples(&p, "/Game/VFX/CurveAtlas/VFX_CA_CurveAtlasMaterialAnims", 6).expect("row 6");
        assert!(c.iter().all(|v| v.is_finite()));
        println!("CloudGrad row 6: {c:?}");
    }

    #[test]
    fn rb_shockwave_scales_its_speeds() {
        let m = inst("/Game/VFX/MasterMaterials/VFX_MM_RadialBlurShockwave", &[("Speed Scale", 2.0), ("Tex 0 Speed U", 0.5)], &[("Use Colorize from Textures", false)], &[], &["/G/VFX_T_SwirlNoise_05_Chroma_D", "/G/VFX_T_DistortionNoise_N"]);
        let g = gm(family::RBSHOCK, &m);
        assert!(g.distort);
        assert_eq!(g.g[0].z, 1.0);
        assert_eq!(g.g[5].w, 0.0, "colorize off");
        assert_eq!(g.textures[2].as_deref(), Some("/G/VFX_T_DistortionNoise_N"));
    }

    fn view() -> FlareView {
        FlareView { cam_pos: Vec3::ZERO, right: Vec3::X, up: Vec3::Y, fwd: Vec3::NEG_Z, tan_half_fov: 0.5, aspect: 1.0 }
    }

    #[test]
    fn flare_eval_v1_offscreen_distance_and_size() {
        let f = Flare { v02: false, opacity: true, wpo: true, light_radius: 2.0, axis_offset: 0.0, axis_fade: (1.3, 0.5), offscreen: 2.0, dist_fade: (0.0, 5000.0, 0.5), size_by_distance: 1.0, occl: None };
        let v = view();
        // Centred source 10 m ahead: no axis fade / offscreen loss; distance fade 1 - 0.2^0.5.
        let p = Vec3::new(0.0, 0.0, -10.0);
        let (o, k, shift) = flare_eval(&f, &v, p, p, [1.0; 4]);
        assert!((o - (1.0 - 0.2f32.sqrt())).abs() < 1e-4, "{o}");
        assert!((k - 11.0).abs() < 1e-4, "1 + 1000 x 0.01: {k}");
        assert_eq!(shift, Vec3::ZERO);
        // Off screen to the right (u = 1.5): the box mask is 0 there.
        let off = Vec3::new(10.0, 0.0, -10.0);
        assert_eq!(flare_eval(&f, &v, off, off, [1.0; 4]).0, 0.0);
        // Axis offset 1 mirrors the flare through the screen centre.
        let f1 = Flare { axis_offset: 1.0, ..f };
        let q = Vec3::new(1.0, 0.5, -10.0);
        let (_, _, s) = flare_eval(&f1, &v, q, q, [1.0; 4]);
        assert!((q + s - Vec3::new(-1.0, -0.5, -10.0)).length() < 1e-5, "{s:?}");
    }

    #[test]
    fn flare_eval_v02_reads_the_dynamic_parameter() {
        let f = Flare { v02: true, opacity: true, wpo: true, ..Default::default() };
        let v = view();
        let p = Vec3::new(0.0, 0.0, -2.0);
        // FadeDistance 400 cm at 200 cm: half; centred: axis fade 1.
        let (o, k, _) = flare_eval(&f, &v, p, p, [0.0, 1.3, 400.0, 1.0]);
        assert!((o - 0.5).abs() < 1e-5, "{o}");
        // 1 + (0.0025 x 200) x (200 / 5000 x 8) x 1 = 1.16.
        assert!((k - 1.16).abs() < 1e-4, "{k}");
        // DistanceScaling 0: no growth.
        assert_eq!(flare_eval(&f, &v, p, p, [0.0, 1.3, 400.0, 0.0]).1, 1.0);
    }

    #[test]
    fn glow_ports_read_their_masters() {
        let g = gm(family::GLOWPORT, &inst("/Game/VFX/MasterMaterials/Particles/VFX_M_BasicGlow", &[("SphereMask Power", 4.5), ("FadeDistance", 100.0)], &[], &[], &[]));
        assert_eq!(g.g[0], Vec4::new(0.0, 4.5, 100.0, 0.0));
        assert_eq!(g.near_cam, Some((32.0, 256.0)));
        let g = gm(family::GLOWPORT, &inst("/Game/VFX/MasterMaterials/Base_Mat/VFX_M_radial_ramp", &[], &[], &[], &[]));
        assert_eq!(g.g[0].x as u32, sw::G_RAMP);
        assert!(g.near_cam.is_none(), "radial_ramp has no near-camera fade");
        let g = gm(family::FLASHSOFT, &inst("/Game/VFX/MasterMaterials/VFX_MM_Flash_Soften", &[], &[("Use Sphere Mask for Alpha Mask", true)], &[("Alpha Mask", "/T/F")], &[]));
        assert_eq!(g.g[0].x as u32, sw::FS_SPHERE);
        assert!(g.textures[0].is_none());
        assert_eq!(g.g[1], Vec4::new(4.0, 1.314_286, 0.0, 0.0));
        let g = gm(family::GLOWSHARP2, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_GlowSharp", &[("MaxScreenSize", 0.25)], &[("Use Advanced Rays", true), ("UseMaxScreenSize", true)], &[], &["/G/VFX_T_NoiseCaustics_Chromatic_D", "/G/VFX_T_ChromaWheel_E"]));
        assert_eq!(g.g[0].x as u32, sw::GS_CHROMA | sw::GS_RAYS);
        assert_eq!(g.textures[0].as_deref(), Some("/G/VFX_T_NoiseCaustics_Chromatic_D"));
        assert!(g.textures[2].is_none(), "the rays replace the chroma wheel");
        assert_eq!(g.max_screen, Some(0.25));
    }
}

/// Composes the spell VFX shader (spellvfx.wgsl + ports.wgsl with nodes.wgsl) against Bevy 0.19's
/// own WGSL modules under each vertex path's shader defs and validates it with naga (wgpu-core's
/// flags), so a WGSL error in a port fails `cargo test` instead of the pipeline at runtime.
#[cfg(test)]
mod shader_tests {
    use std::{
        collections::HashMap,
        path::{Path, PathBuf},
    };

    use naga_oil::compose::{ComposableModuleDescriptor, Composer, NagaModuleDescriptor, ShaderDefValue, ShaderLanguage};

    fn wgsl_under(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                wgsl_under(&p, out);
            } else if p.extension().is_some_and(|x| x == "wgsl") {
                out.push(p);
            }
        }
    }

    /// Every importable Bevy / OpenHL WGSL module (vendored crates first, then the registry's).
    fn composer() -> Composer {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut roots: Vec<PathBuf> = vec![repo.join("crates/client/src")];
        let vendored: Vec<String> = std::fs::read_dir(repo.join("vendor")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        roots.extend(vendored.iter().map(|v| repo.join("vendor").join(v).join("src")));
        let home = std::env::var("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()).join(".cargo"));
        for reg in std::fs::read_dir(home.join("registry/src")).into_iter().flatten().flatten() {
            for c in std::fs::read_dir(reg.path()).into_iter().flatten().flatten() {
                let n = c.file_name().to_string_lossy().into_owned();
                if n.starts_with("bevy_") && n.ends_with("-0.19.1") && !vendored.iter().any(|v| n.starts_with(&format!("{v}-"))) {
                    roots.push(c.path().join("src"));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut pending = vec![];
        for r in roots {
            let mut files = vec![];
            wgsl_under(&r, &mut files);
            for f in files {
                let Ok(src) = std::fs::read_to_string(&f) else { continue };
                let Some(path) = src.lines().find_map(|l| l.trim().strip_prefix("#define_import_path").map(|p| p.trim().to_owned())) else { continue };
                if seen.insert(path) {
                    pending.push((f.to_string_lossy().into_owned(), src));
                }
            }
        }
        let mut c = Composer::non_validating().with_capabilities(naga::valid::Capabilities::all());
        loop {
            let before = pending.len();
            pending.retain(|(file, src)| c.add_composable_module(ComposableModuleDescriptor { source: src, file_path: file, language: ShaderLanguage::Wgsl, as_name: None, additional_imports: &[], shader_defs: HashMap::new() }).is_err());
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        c
    }

    fn check(c: &mut Composer, defs: &[&str]) {
        let mut d: HashMap<String, ShaderDefValue> = defs.iter().map(|k| (k.to_string(), ShaderDefValue::Bool(true))).collect();
        for (k, v) in [("MATERIAL_BIND_GROUP", 3u32), ("MAX_DIRECTIONAL_LIGHTS", 10), ("MAX_CASCADES_PER_LIGHT", 4), ("AVAILABLE_STORAGE_BUFFER_BINDINGS", 16), ("MAX_RECT_LIGHTS", 8), ("SCREEN_SPACE_SPECULAR_TRANSMISSION_BLUR_TAPS", 8), ("SORTED_FRAGMENT_MAX_COUNT", 8)] {
            d.insert(k.into(), ShaderDefValue::UInt(v));
        }
        let src = super::super::SHADER_SRC;
        let module = match c.make_naga_module(NagaModuleDescriptor { source: src, file_path: "spellvfx.wgsl", shader_defs: d, ..Default::default() }) {
            Ok(m) => m,
            Err(e) => panic!("spellvfx.wgsl {defs:?}: {}", e.emit_to_string(c)),
        };
        if let Err(e) = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module) {
            panic!("spellvfx.wgsl {defs:?}: validation: {}", e.emit_to_string(src));
        }
    }

    #[test]
    fn spellvfx_wgsl_composes_on_every_vertex_path() {
        let mut c = composer();
        let common = ["VERTEX_POSITIONS", "VERTEX_OUTPUT_INSTANCE_INDEX"];
        check(&mut c, &common);
        check(&mut c, &[common[0], common[1], "VFX_PULL"]);
        check(&mut c, &[common[0], common[1], "VFX_INSTANCED"]);
        check(&mut c, &[common[0], common[1], "VFX_INSTANCED", "VFX_NO_MESH_COLOR"]);
        check(&mut c, &[common[0], common[1], "VFX_INSTANCED", "VFX_MESH_UV1", "DEPTH_PREPASS"]);
        check(&mut c, &[common[0], common[1], "VFX_NO_DYNB", "DEPTH_PREPASS"]);
        check(&mut c, &[common[0], common[1], "VFX_PULL", "DEPTH_PREPASS"]);
        check(&mut c, &[common[0], common[1], "VFX_NO_VCOL", "VFX_NO_DYNB"]);
    }

    /// The avatar shader (whose SkinFX layer carries the Disillusionment / Deepfreeze material
    /// ports, `sfx_*`) composes and validates on its forward path, bound and bindless, with the
    /// transmission texture Disillusionment's refraction reads.
    #[test]
    fn avatar_wgsl_skinfx_composes() {
        let mut c = composer();
        let src = crate::appearance::material::shader_source();
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "SCREEN_SPACE_SPECULAR_TRANSMISSION"];
        for extra in [&[][..], &["BINDLESS"][..]] {
            let mut d: HashMap<String, ShaderDefValue> = base.iter().chain(extra.iter()).map(|k| (k.to_string(), ShaderDefValue::Bool(true))).collect();
            for (k, v) in [("MATERIAL_BIND_GROUP", 3u32), ("MAX_DIRECTIONAL_LIGHTS", 10), ("MAX_CASCADES_PER_LIGHT", 4), ("AVAILABLE_STORAGE_BUFFER_BINDINGS", 16), ("MAX_RECT_LIGHTS", 8), ("SCREEN_SPACE_SPECULAR_TRANSMISSION_BLUR_TAPS", 8), ("SORTED_FRAGMENT_MAX_COUNT", 8), ("BINDLESS_SLAB_RESOURCE_LIMIT", 64)] {
                d.insert(k.into(), ShaderDefValue::UInt(v));
            }
            let module = match c.make_naga_module(NagaModuleDescriptor { source: &src, file_path: "avatar.wgsl", shader_defs: d, ..Default::default() }) {
                Ok(m) => m,
                Err(e) => panic!("avatar.wgsl {extra:?}: {}", e.emit_to_string(&c)),
            };
            if let Err(e) = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module) {
                panic!("avatar.wgsl {extra:?}: validation: {}", e.emit_to_string(&src));
            }
        }
    }

    /// The ports' WGSL switch bits match ports.rs / masters.rs.
    #[test]
    fn port_switch_bits_match_the_shader() {
        let src = super::super::SHADER_SRC;
        let get = |name: &str| -> u32 {
            let l = src.lines().find(|l| l.trim_start().starts_with(&format!("const {name}: u32 ="))).unwrap_or_else(|| panic!("{name} missing"));
            l.split('=').nth(1).unwrap().trim().trim_end_matches(';').trim_end_matches('u').parse().unwrap()
        };
        use super::sw::*;
        for (n, v) in [("LF_V02", LF_V02), ("LF_FLASHGLOW", LF_FLASHGLOW), ("LF_SOFTEN", LF_SOFTEN), ("LF_SPHERE", LF_SPHERE), ("LF_SPHERE_CHROMA", LF_SPHERE_CHROMA), ("LF_RING", LF_RING), ("LF_RING_RAYS", LF_RING_RAYS), ("LF_DIRT", LF_DIRT), ("LF_TEX_CHROMA", LF_TEX_CHROMA), ("LF_MUL_ALPHA", LF_MUL_ALPHA), ("LF_FLARE_OPACITY", LF_FLARE_OPACITY), ("G_RAMP", G_RAMP), ("FS_SPHERE", FS_SPHERE), ("GS_CHROMA", GS_CHROMA), ("GS_RAYS", GS_RAYS), ("RF_UV_DISTORT", RF_UV_DISTORT), ("RF_RADIAL_BLUR", RF_RADIAL_BLUR), ("W_FLIP", W_FLIP), ("W_PARTICLE_COLOR", W_PARTICLE_COLOR), ("W_ANGLE", W_ANGLE), ("W_WPO", W_WPO), ("W_INVERT", W_INVERT), ("FL_PAN", FL_PAN), ("FL_ANGLE", FL_ANGLE), ("FL_MODUV", FL_MODUV), ("FL_WORLD", FL_WORLD), ("FL_CHEAP", FL_CHEAP), ("Z_CUSTOM_TILING", Z_CUSTOM_TILING), ("Z_FRESNEL", Z_FRESNEL), ("L_SUBUV", L_SUBUV), ("L_COLOR_ALPHA", L_COLOR_ALPHA), ("L_SPHERE", L_SPHERE), ("L_TEX_COLOR", L_TEX_COLOR), ("L_EMISSIVE", L_EMISSIVE), ("L_EROSION", L_EROSION), ("L_ALPHA", L_ALPHA), ("L_NORMAL", L_NORMAL), ("L_ATLAS", L_ATLAS), ("L_REL_TIME", L_REL_TIME), ("PN_MASK_TEX", PN_MASK_TEX), ("PN_EROSION", PN_EROSION), ("PN_REMAP", PN_REMAP), ("PN_EMISSIVE", PN_EMISSIVE), ("FF_ATLAS", FF_ATLAS), ("FF_REL_TIME", FF_REL_TIME), ("B_FLIP", B_FLIP)] {
            assert_eq!(get(n), v, "{n}");
        }
        // The families the WGSL dispatch switches on.
        use super::super::family;
        for (case, fam) in [("case 18u", family::LENSFLARE), ("case 19u", family::GLOWPORT), ("case 20u", family::FLASHSOFT), ("case 21u", family::GLOWSHARP2), ("case 22u", family::SPECKS), ("case 32u", family::LITPORT), ("case 33u", family::PANNING), ("case 34u", family::FIREFB), ("case 35u", family::BOLT), ("case 36u", family::ICECHUNK)] {
            assert!(src.contains(case), "{case}");
            assert_eq!(case.trim_start_matches("case ").trim_end_matches('u').parse::<u32>().unwrap(), fam);
        }
    }
}
