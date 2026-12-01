//! A small, GPU-cheap particle system for HL's common ambient effect families
//! (fire / torch / brazier flipbooks + embers, candle flames, sparkles), rebuilt
//! from HL's Niagara renderer layouts and material parameters — no Niagara graph
//! is run. Spawn rates / lifetimes live in HL's compiled scripts, so each family
//! has a preset here.
//!
//! - Particles are **stateless**: every particle's position/size/frame is a function
//!   of (emitter seed, slot, time), so there is nothing to simulate or store.
//! - **One dynamic mesh per material** holds every particle of every emitter within
//!   [`super::ObjectSettings::vfx_radius`] of the camera (rebuilt on the CPU each frame:
//!   a few hundred quads), drawn additively with [`ParticleMaterial`]: HL's sub-UV
//!   flipbook texture, its `AlphaChannel` mask and `Remap BaseColor Min/Max`
//!   (+ `Remap Exp`) colour ramp, or a procedural flame / glow for HL's texture-less
//!   masters (VFX_MM_CandleFlame, VFX_MM_CapsuleSpark). Brightness follows HL's
//!   emissive values through the same exposure normalisation as the lights.
//! - **Colour as HL's masters make it** (rc90, owner: a Hospital Wing flame "blue with
//!   artifacts"). `VFX_MM_Main` (Creator Kit graph): emissive = lerp(`Remap BaseColor Min`,
//!   `Max`, texture.rgb ^ `Remap Exp`) with `Use Texture For Emissive Color` (default on),
//!   opacity = the `AlphaChannel` mask. Before rc90 the ramp was driven by the mask, which is
//!   the same thing for grey flipbooks whose mask is a colour channel (`VFX_T_Flame_Flipbook_LRG_D`)
//!   but not for a separate, dimmer alpha: the Ancient Magic / Floo bowl flames
//!   (`VFX_MI_AncMag_BrazierFire_01`, Min = blue (0, 0.19, 0.87)) sat at the blue end. Also
//!   `VFX_MM_PackedPyro` (lerp(`Emissive Color`, `Emissive Color B`, e ^ `Emissive Remap Exp`)
//!   × e × `Emissive Strength`, e = the `EmissiveChannel`) and `VFX_MM_FireFlipbook_CIN_Dragon_`
//!   (lerp(`Dark`, `Param`, g ^ `Exp_1`) × g). `VFX_MM_Main` also multiplies by the particle
//!   colour, which a few HL flame emitters set (`FLAME_PARTICLE_COLOR`: the Floo flames green,
//!   the Ancient Magic torch warm). `OPENHL_VFX_TEX_COLOR=0`: the mask ramp for all, white.
//! - **Full-resolution flipbooks** (rc90): the cache keeps a texture's ≤64 px mips and leaves
//!   the larger ones in the install (`external_top`); a plain asset load drew every 8 × 8
//!   flipbook from 8 px frames (blocky sprites with the neighbouring frames bleeding in). The
//!   texture now loads through [`crate::texstream::load_capped`] (install levels included) at up
//!   to [`VFX_TEX_MAX`] px; `OPENHL_VFX_TEX_MAX=0` = the cached tail as before.
//! - **HL's own runtime near the camera** (rc93): placed fire systems also play through HL's
//!   Niagara runtime (`super::ambient_fx`), which draws the emitters this layer has no port for
//!   (flame-ring meshes, scrolling flames, real embers, oil-torch flames) with their masters'
//!   graph ports; [`FireLayers`] names the HL emitter behind each CPU layer so only the ones the
//!   runtime can't produce stay here. `OPENHL_VFX_HL_FIRE=0` = CPU only.

use std::collections::HashMap;

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    camera::visibility::NoFrustumCulling,
    light::NotShadowCaster,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
};
use serde_json::Value;

use super::{
    ObjectOwned, ObjectSettings,
    data::{Loaded, mat_scalar, mat_texture, mat_vector},
};

const SHADER: Handle<Shader> = uuid_handle!("7d1c4e2a-9b3f-4a61-8e57-0c2b6f9a3d18");

pub(super) fn build(app: &mut App) {
    let shader = Shader::from_wgsl(include_str!("vfx.wgsl"), "openhl/objects/vfx.wgsl");
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, shader) {
        error!("objects: could not register the particle shader: {e}");
    }
    app.add_plugins(MaterialPlugin::<ParticleMaterial>::default())
        .init_resource::<Batches>()
        .add_systems(PostUpdate, draw_particles.after(TransformSystems::Propagate));
}

// ---------------------------------------------------------------------------
// Material
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct ParticleParams {
    /// Texture channel mask (HL `AlphaChannel`).
    pub channel: Vec4,
    /// HL `Remap BaseColor Min` / `Max` (emissive, UE units).
    pub remap_min: Vec4,
    pub remap_max: Vec4,
    /// x = mode (0 texture, 1 procedural flame, 2 procedural glow), y = remap exponent, z = gain,
    /// w = mode 0's colour source ([`SRC_MASK`], [`SRC_RGB`], [`SRC_CHANNEL`]).
    pub misc: Vec4,
    /// x = the lights' exposure normalisation (`light_units::EXPOSURE_GAIN`), y = the
    /// lowest effective (UE-scale) exposure: HL authors fire for night / interiors
    /// (its fixtures are off by day), so particles never render dimmer than at that EV;
    /// z = [`SRC_CHANNEL`]'s texture channel (0..3).
    pub exposure: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct ParticleMaterial {
    #[uniform(0)]
    pub params: ParticleParams,
    #[texture(1)]
    #[sampler(2)]
    pub texture: Handle<Image>,
}

impl Material for ParticleMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Add
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Emitters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayerKind {
    /// Sub-UV fire sprites rising from the emitter (cylindrical billboards).
    Flipbook,
    /// Small hot sparks drifting up.
    Embers,
    /// A single flickering flame (candle / lantern billboard).
    Flame,
    /// `count` flickering flames at fixed random spots in a box (half extents, m) around
    /// the emitter: HL's floating candles (`VFX_NS_FloatingCandles_*` spawn them over an area).
    FlameField(Vec3),
    /// Twinkling glints.
    Twinkle,
}

#[derive(Clone, Debug)]
pub struct MatSpec {
    /// Batch key.
    pub key: String,
    /// KTX2 asset path of the texture (mode 0).
    pub texture: Option<String>,
    /// The same texture on disk: loaded with the install's top mips ([`VFX_TEX_MAX`]);
    /// `None` = the asset path's cached chain only.
    pub file: Option<std::path::PathBuf>,
    pub params: ParticleParams,
}

/// Mode 0 colour sources (`misc.w`): the ramp's position is the opacity mask (the stand-in
/// for materials whose colour HL takes from the particle, and the pre-rc90 rule for all).
pub const SRC_MASK: f32 = 0.0;
/// `VFX_MM_Main` with `Use Texture For Emissive Color`: per channel, texture.rgb ^ exp.
pub const SRC_RGB: f32 = 1.0;
/// `VFX_MM_PackedPyro`: one texture channel e (`exposure.z`), colour × e.
pub const SRC_CHANNEL: f32 = 2.0;

/// Largest flipbook side loaded (px). HL's fire flipbooks are 1-2k atlases of 8 × 8 frames:
/// 1024 keeps 128 px frames (a torch flame covers fewer pixels than that).
pub const VFX_TEX_MAX: u32 = 1024;

/// `OPENHL_VFX_TEX_MAX=<px>` (default [`VFX_TEX_MAX`]; `0` = the cached ≤64 px chain, before rc90).
pub fn vfx_tex_max() -> u32 {
    static V: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VFX_TEX_MAX").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(VFX_TEX_MAX))
}

/// `OPENHL_VFX_CELL_FADE=0`: no fade at the flipbook cell edges (rc92: the neighbouring frame's
/// filtered edge drew a hard rectangle along a flame's top and sides).
fn cell_fade_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_VFX_CELL_FADE").is_ok_and(|v| v.trim() == "0"))
}

/// The shader's cell-edge fade code for a flipbook `grid` (`vfx.wgsl`: columns + rows × 256; 0 = off).
pub fn cell_fade(grid: UVec2) -> f32 {
    if !cell_fade_enabled() || grid.x * grid.y <= 1 {
        return 0.0;
    }
    grid.x.min(255) as f32 + grid.y.min(255) as f32 * 256.0
}

/// `OPENHL_VFX_TEX_COLOR=0`: every flipbook's colour ramp follows its mask (before rc90).
fn tex_color_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_VFX_TEX_COLOR").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

#[derive(Clone, Debug)]
pub struct LayerSpec {
    pub kind: LayerKind,
    pub mat: MatSpec,
    pub grid: UVec2,
    pub pivot_v: f32,
    /// Base sprite size (m) at scale 1.
    pub size: Vec2,
    pub count: u32,
    pub life: f32,
    pub rise: f32,
    pub spread: f32,
    pub color: Vec4,
}

/// An emitting point (entity with a GlobalTransform: the Niagara / billboard component).
#[derive(Component, Clone, Debug)]
#[allow(dead_code)] // `family`: debugging / future per-family scalability
pub struct VfxEmitter {
    pub family: String,
    pub layers: Vec<LayerSpec>,
    pub seed: f32,
}

/// On a fire part: the HL Niagara emitter each of its [`VfxEmitter`] layers stands for (`None`: no
/// HL emitter), so `ambient_fx` can hand exactly the emitters HL's own runtime draws to it (rc93).
#[derive(Component, Clone, Debug, Default)]
pub struct FireLayers {
    pub emitters: Vec<Option<String>>,
    /// The layer's HL material (the export names some emitters only `NiagaraEmitter`).
    pub materials: Vec<Option<String>>,
}

/// An HL material reference (name or `/Game/...` path, any `.Object` suffix) as a lower-case name.
pub fn material_base(m: &str) -> String {
    let m = m.rsplit('/').next().unwrap_or(m);
    m.split('.').next().unwrap_or(m).to_ascii_lowercase()
}

/// An HL emitter name without the export's `_<n>` suffix, lower case (the objects export writes
/// `VFX_NE_Flame_Spriteless_2`, the system asset `VFX_NE_Flame_Spriteless`).
pub fn emitter_base(name: &str) -> String {
    let base = match name.rsplit_once('_') {
        Some((b, n)) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => name,
    };
    base.to_ascii_lowercase()
}

const EXPOSURE_GAIN: f32 = crate::world::light_units::EXPOSURE_GAIN;

/// UE's exposure scale at `ev100` (1 / (1.2 · 2^EV)).
fn ue_exposure(ev100: f32) -> f32 {
    1.0 / (1.2 * 2f32.powf(ev100))
}

fn exposure_vec() -> Vec4 {
    let ev = std::env::var("OPENHL_VFX_MIN_EV").ok().and_then(|x| x.trim().parse::<f32>().ok()).unwrap_or(7.0);
    Vec4::new(EXPOSURE_GAIN, ue_exposure(ev), 0.0, 0.0)
}

/// The master material at the end of a material JSON's chain.
fn mat_master(m: &Value) -> &str {
    m.get("chain").and_then(Value::as_array).and_then(|c| c.last()).and_then(|c| c.get("name")).and_then(Value::as_str).unwrap_or("")
}

fn mat_switch(m: &Value, name: &str) -> Option<bool> {
    m.get("static_switches")?.get(name)?.get("value")?.as_bool()
}

/// A one-hot channel mask's channel (the largest component).
fn channel_index(c: Vec4) -> f32 {
    let a = c.to_array();
    (0..4).fold(0, |b, i| if a[i] > a[b] { i } else { b }) as f32
}

/// A flipbook material's texture and shading parameters, by its master (module docs).
fn tex_params(m: &Value, gain: f32) -> (Option<String>, ParticleParams) {
    tex_params_with(m, gain, tex_color_enabled())
}

fn tex_params_with(m: &Value, gain: f32, graph: bool) -> (Option<String>, ParticleParams) {
    let tex = mat_texture(m, "Texture SubUV").or_else(|| mat_texture(m, "Texture"));
    let v = |k: &str, d: Vec4| mat_vector(m, k).map_or(d, Vec4::from);
    let channel = v("AlphaChannel", Vec4::X);
    let master = mat_master(m);
    let mut exposure = exposure_vec();
    let (lo, hi, exp, src, channel) = if graph && master == "VFX_MM_PackedPyro" {
        // lerp(Emissive Color, Emissive Color B, e ^ Emissive Remap Exp) × e × Emissive Strength
        // (the emitters' dynamic parameters Emissive Coverage / Strength taken as 1).
        let k = mat_scalar(m, "Emissive Strength").unwrap_or(1.0);
        exposure.z = channel_index(v("EmissiveChannel", Vec4::Y));
        (v("Emissive Color", Vec4::ONE) * k, v("Emissive Color B", Vec4::ONE) * k, mat_scalar(m, "Emissive Remap Exp").unwrap_or(1.0), SRC_CHANNEL, channel)
    } else if graph && master.to_ascii_lowercase().contains("fireflipbook") {
        // VFX_MM_FireFlipbook_CIN_Dragon_: lerp(Dark, Param, g ^ Exp_1) × g, g = the texture's green.
        (v("Dark", Vec4::new(0.442_708, 0.130_491_6, 0.002_305_8, 1.0)), v("Param", Vec4::new(5.0, 0.987_522_3, 0.187_714_1, 1.0)), mat_scalar(m, "Exp_1").unwrap_or(1.0), SRC_MASK, Vec4::Y)
    } else {
        let src = if graph && mat_switch(m, "Use Texture For Emissive Color").unwrap_or(true) { SRC_RGB } else { SRC_MASK };
        let lo = v("Remap BaseColor Min", Vec4::new(2.0, 0.5, 0.1, 1.0));
        let hi = v("Remap BaseColor Max", Vec4::new(60.0, 18.0, 4.0, 1.0));
        (lo, hi, mat_scalar(m, "Remap Exp").unwrap_or(1.0), src, channel)
    };
    (tex, ParticleParams { channel, remap_min: lo, remap_max: hi, misc: Vec4::new(0.0, exp, gain, src), exposure })
}

/// HL's particle colour for the fire flipbooks whose emitter does not leave it white: `VFX_MM_Main`
/// multiplies its emissive by the particle colour, and these emitters set it to a constant (their
/// emitter `Color`, read with `niagara_probe sim <system>`, rc90). The Floo flames are green; the
/// Ancient Magic torch is warm over its blue-to-orange ramp. Every other fire flipbook emitter in
/// the castle / Hogsmeade / camp census (`scratch\rc90\fire\runs\fire_colours.txt`) is white.
const FLAME_PARTICLE_COLOR: &[(&str, &str, [f32; 3])] = &[
    ("VFX_NS_Floo_Bowl_Flames_V2", "VFX_NE_Flame_Spriteless", [0.180_938, 20.0, 3.445_37]),
    ("VFX_NS_Floo_Fireplace_Flames_V2", "VFX_NE_Flame_Spriteless001", [0.0, 5.0, 1.730_54]),
    ("VFX_NS_Floo_Fireplace_Flames_V2", "VFX_NE_Flame_Spriteless_SmFast", [0.0, 10.0, 3.061_08]),
    ("VFX_NS_AncMag_Fire_Torch_Med", "VFX_NE_Flame_Spriteless", [8.0, 6.572_92, 2.291_67]),
    ("VFX_NS_AncMag_Fire_Brazier_Med", "VFX_NE_Flame_Spriteless", [1.0, 0.903_646, 0.614_583]),
];

/// The particle colour of `system`'s flipbook `emitter` (the export's name may carry a `_<n>` suffix).
fn flame_particle_color(system: &str, emitter: &str) -> Option<Vec3> {
    if !tex_color_enabled() {
        return None;
    }
    let base = match emitter.rsplit_once('_') {
        Some((b, n)) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => emitter,
    };
    FLAME_PARTICLE_COLOR.iter().find(|(s, e, _)| *s == system && (*e == base || *e == emitter)).map(|(_, _, c)| Vec3::from(*c))
}

/// CPU reference of `vfx.wgsl` mode 0 (before gain and exposure), for tests and audits.
#[cfg(test)]
fn shade_ref(p: &ParticleParams, s: Vec4) -> Vec3 {
    let m = s.dot(p.channel).clamp(0.0, 1.0);
    let exp = p.misc.y.max(0.01);
    let f = if p.misc.w > 1.5 {
        Vec3::splat(s.to_array()[p.exposure.z as usize].clamp(0.0, 1.0))
    } else if p.misc.w > 0.5 {
        s.truncate().max(Vec3::ZERO)
    } else {
        Vec3::splat(m)
    };
    let r = Vec3::new(f.x.powf(exp), f.y.powf(exp), f.z.powf(exp));
    let c = p.remap_min.truncate() + (p.remap_max.truncate() - p.remap_min.truncate()) * r;
    let e = if p.misc.w > 1.5 { f.x } else { 1.0 };
    c * e * m
}

fn glow_params(color: Vec4, mode: f32, gain: f32) -> ParticleParams {
    ParticleParams { channel: Vec4::X, remap_min: color * 0.2, remap_max: color, misc: Vec4::new(mode, 1.0, gain, 0.0), exposure: exposure_vec() }
}

/// HL's floating candles (`VFX_NS_FloatingCandles_Cheap`, one actor over the Great Hall):
/// candles over the hall's floor plan at the actor's height (the Niagara spawn box isn't
/// exported; this is the hall between its wall lights).
const FLOATING_CANDLES: u32 = 160;
const FLOATING_CANDLES_HALF: Vec3 = Vec3::new(17.0, 1.2, 9.0);

/// Their light: HL's candle particles light the hall; here a 4×2 grid of warm,
/// unshadowed point lights (fixture-culled like every fixture light) standing in for them.
fn floating_candle_lights(commands: &mut Commands, part: Entity) {
    let spec = serde_json::json!({"type": "point", "intensity": 60.0, "units": "Candelas", "radius_m": 16.0, "temperature_k": 1900.0, "shadows": false, "visible": true});
    let settings = ObjectSettings { always_lit: true, ..ObjectSettings::from_env() };
    for i in 0..4 {
        for j in 0..2 {
            let off = Vec3::new((i as f32 - 1.5) / 2.0 * FLOATING_CANDLES_HALF.x * 1.5, 0.0, (j as f32 - 0.5) * FLOATING_CANDLES_HALF.z);
            let e = commands.spawn((Transform::from_translation(off), Visibility::default(), ChildOf(part), ObjectOwned, crate::world::LevelEntity)).id();
            super::light::spawn(commands, e, &spec, None, &settings);
        }
    }
}

/// Builds the emitter for one `params.vfx` entry (see docs/design/objects-format.md).
/// Returns false for families this system does not draw yet (smoke, dust, magic...).
pub(super) fn attach_emitter(commands: &mut Commands, part: Entity, v: &Value, d: &Loaded, prefix: &str, asset_dir: &std::path::Path, settings: &ObjectSettings) -> bool {
    let gain = settings.vfx_gain;
    let name = v.get("name").and_then(Value::as_str).unwrap_or("");
    let seed = name.bytes().chain(prefix.bytes()).fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) as f32 * 0.000_013_7 % 1.0;
    let kind = v.get("kind").and_then(Value::as_str).unwrap_or("");
    let mut layers = vec![];
    // Fire: the HL emitter (and material) behind each layer (rc93, [`FireLayers`]).
    let mut layer_emitters: Vec<Option<String>> = vec![];
    let mut layer_materials: Vec<Option<String>> = vec![];
    let family;
    if kind == "billboard" {
        family = "candle".to_owned();
        let mat_name = v.get("material").and_then(Value::as_str).unwrap_or("");
        let m = d.materials.get(mat_name);
        let color = m.and_then(|m| mat_vector(m, "Emissive Color")).map_or(Vec4::new(1.0, 0.57, 0.48, 1.0), Vec4::from);
        let scale = v
            .pointer("/mid/scalars/Emissive Scale")
            .and_then(Value::as_f64)
            .map(|x| x as f32)
            .or_else(|| m.and_then(|m| mat_scalar(m, "Emissive Scale")))
            .unwrap_or(20.0);
        let size = v.get("size_m").and_then(Value::as_array).map_or(Vec2::new(0.04, 0.02), |a| {
            let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.03) as f32;
            Vec2::new(f(0), f(1))
        });
        let (w, h) = (size.x.min(size.y).max(0.01), size.x.max(size.y).max(0.02) * 1.6);
        layers.push(LayerSpec {
            kind: LayerKind::Flame,
            mat: MatSpec { key: "flame".into(), texture: None, file: None, params: glow_params(Vec4::new(1.0, 0.8, 0.55, 1.0), 1.0, gain) },
            grid: UVec2::ONE,
            pivot_v: 0.85,
            size: Vec2::new(w, h),
            count: 1,
            life: 1.0,
            rise: 0.0,
            spread: 0.0,
            color: Vec4::new(color.x, color.y, color.z, scale),
        });
    } else {
        let sys = v.get("system").and_then(Value::as_str).unwrap_or("");
        let Some(s) = d.json.vfx.get(sys) else { return false };
        // Ambient life (docs/design/ambient-life.md): HL's own Niagara system runs on this part
        // (`super::ambient_fx`); a candle / fire emitter is still built below as its fallback.
        if s.kind == "niagara"
            && let Some(path) = super::ambient_fx::ambient_path(sys)
        {
            commands.entity(part).insert(super::ambient_fx::AmbientNiagara::new(path));
            if !matches!(s.family.as_str(), "fire" | "candle") {
                return true;
            }
        }
        family = s.family.clone();
        match s.family.as_str() {
            "fire" => {
                for e in &s.emitters {
                    if e.renderer != "sprite" {
                        continue; // the panning flame-ring mesh is not drawn (yet)
                    }
                    let m = e.material.as_ref().and_then(|n| d.materials.get(n));
                    match (e.sub_image, m) {
                        (Some(g), Some(m)) if g[0] * g[1] > 1.0 => {
                            let (tex, mut params) = tex_params(m, gain);
                            let Some(tex) = tex else { continue };
                            let grid = UVec2::new(mat_scalar(m, "Columns").unwrap_or(g[0]) as u32, mat_scalar(m, "Rows").unwrap_or(g[1]) as u32).max(UVec2::ONE);
                            params.exposure.w = cell_fade(grid);
                            let file = asset_dir.join("materials").join(format!("{tex}.ktx2"));
                            layers.push(LayerSpec {
                                kind: LayerKind::Flipbook,
                                mat: MatSpec { key: e.material.clone().unwrap_or_default(), texture: Some(format!("{prefix}materials/{tex}.ktx2")), file: Some(file), params },
                                grid,
                                pivot_v: e.pivot_uv.map_or(0.9, |p| p[1]),
                                size: Vec2::new(0.34, 0.46),
                                count: 7,
                                life: 1.05,
                                rise: 0.22,
                                spread: 0.045,
                                color: flame_particle_color(sys, e.emitter.as_deref().unwrap_or("")).map_or(Vec4::ONE, |c| c.extend(1.0)),
                            });
                            layer_emitters.push(e.emitter.clone());
                            layer_materials.push(e.material.clone());
                        }
                        _ if layers.iter().all(|l| l.kind != LayerKind::Embers) => {
                            layers.push(LayerSpec {
                                kind: LayerKind::Embers,
                                mat: MatSpec { key: "glow".into(), texture: None, file: None, params: glow_params(Vec4::new(40.0, 12.0, 2.5, 1.0), 2.0, gain) },
                                grid: UVec2::ONE,
                                pivot_v: 0.5,
                                size: Vec2::splat(0.018),
                                count: 6,
                                life: 1.7,
                                rise: 0.85,
                                spread: 0.08,
                                color: Vec4::ONE,
                            });
                            layer_emitters.push(e.emitter.clone());
                            layer_materials.push(e.material.clone());
                        }
                        _ => {}
                    }
                }
            }
            "candle" if sys.contains("FloatingCandles") => {
                floating_candle_lights(commands, part);
                layers.push(LayerSpec {
                    kind: LayerKind::FlameField(FLOATING_CANDLES_HALF),
                    mat: MatSpec { key: "flame".into(), texture: None, file: None, params: glow_params(Vec4::new(1.0, 0.8, 0.55, 1.0), 1.0, gain) },
                    grid: UVec2::ONE,
                    pivot_v: 0.85,
                    size: Vec2::new(0.035, 0.08),
                    count: FLOATING_CANDLES,
                    life: 1.0,
                    rise: 0.0,
                    spread: 0.0,
                    color: Vec4::new(1.0, 0.57, 0.48, 20.0),
                })
            }
            "candle" => layers.push(LayerSpec {
                kind: LayerKind::Flame,
                mat: MatSpec { key: "flame".into(), texture: None, file: None, params: glow_params(Vec4::new(1.0, 0.8, 0.55, 1.0), 1.0, gain) },
                grid: UVec2::ONE,
                pivot_v: 0.85,
                size: Vec2::new(0.02, 0.05),
                count: 1,
                life: 1.0,
                rise: 0.0,
                spread: 0.0,
                color: Vec4::new(1.0, 0.57, 0.48, 20.0),
            }),
            "sparkle" => layers.push(LayerSpec {
                kind: LayerKind::Twinkle,
                mat: MatSpec { key: "glow".into(), texture: None, file: None, params: glow_params(Vec4::new(30.0, 26.0, 18.0, 1.0), 2.0, gain) },
                grid: UVec2::ONE,
                pivot_v: 0.5,
                size: Vec2::splat(0.035),
                count: 3,
                life: 2.3,
                rise: 0.0,
                spread: 0.25,
                color: Vec4::ONE,
            }),
            _ => {}
        }
    }
    if layers.is_empty() {
        return false;
    }
    if family == "fire" && layer_emitters.len() == layers.len() {
        commands.entity(part).insert(FireLayers { emitters: layer_emitters, materials: layer_materials });
    }
    commands.entity(part).insert(VfxEmitter { family, layers, seed });
    true
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

struct Batch {
    entity: Entity,
    mesh: Handle<Mesh>,
    pos: Vec<[f32; 3]>,
    uv: Vec<[f32; 2]>,
    col: Vec<[f32; 4]>,
    idx: Vec<u32>,
}

#[derive(Resource, Default)]
pub struct Batches {
    batches: HashMap<String, Batch>,
    fallback: Option<Handle<Image>>,
    pub quads: usize,
    pub emitters: usize,
}

/// Integer hash → [0, 1).
fn h01(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// The CPU rebuild + full GPU re-upload below is cheap per particle but runs over every
/// emitter within `vfx_radius` regardless of how far on screen it is; HL doesn't run its own
/// particle sim at render framerate either. Re-run it at most this often — a flame's own
/// flicker already runs on multiple independent sine waves, so a skipped frame or two is
/// imperceptible (docs/design/performance.md "Objects layer, per-subsystem cost").
const REBUILD_HZ: f32 = 24.0;

fn draw_particles(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    mut next: Local<f32>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    emitters: Query<(&VfxEmitter, &GlobalTransform, &InheritedVisibility)>,
    mut batches: ResMut<Batches>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut mats: ResMut<Assets<ParticleMaterial>>,
    mut images: ResMut<Assets<Image>>,
    server: Res<AssetServer>,
    mut vis: Query<(&mut Visibility, &mut Mesh3d)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return; // perf: skip this frame's rebuild (see REBUILD_HZ); last frame's mesh stays up
    }
    *next = now + 1.0 / REBUILD_HZ;
    let Some((cam, _)) = cams.iter().find(|(_, c)| c.is_active) else { return };
    let (cam_pos, cam_right, cam_up) = (cam.translation(), cam.right().as_vec3(), cam.up().as_vec3());
    let t = time.elapsed_secs() * settings.time_scale;
    let b = &mut *batches;
    for batch in b.batches.values_mut() {
        batch.pos.clear();
        batch.uv.clear();
        batch.col.clear();
        batch.idx.clear();
    }
    b.quads = 0;
    b.emitters = 0;
    let r2 = settings.vfx_radius * settings.vfx_radius;
    for (em, gt, iv) in &emitters {
        let origin = gt.translation();
        if !iv.get() || origin.distance_squared(cam_pos) > r2 {
            continue;
        }
        b.emitters += 1;
        let scale = gt.scale().abs().max_element().clamp(0.05, 20.0);
        let seed_u = (em.seed * 1_000_003.0) as u32;
        for (li, l) in em.layers.iter().enumerate() {
            if !b.batches.contains_key(&l.mat.key) {
                let fallback = b.fallback.get_or_insert_with(|| images.add(Image::default())).clone();
                let texture = match (&l.mat.file, &l.mat.texture) {
                    (Some(file), _) if vfx_tex_max() > 0 && file.is_file() => {
                        let (file, max) = (file.clone(), vfx_tex_max());
                        server.add_async(async move {
                            let srgb = tex_srgb(&file).unwrap_or(true);
                            crate::texstream::load_capped(&file, srgb, max).map_err(std::io::Error::other)
                        })
                    }
                    (_, Some(p)) => server.load(p.clone()),
                    _ => fallback,
                };
                let material = mats.add(ParticleMaterial { params: l.mat.params, texture });
                let mesh = meshes.add(placeholder_mesh());
                let entity = commands
                    .spawn((
                        Name::new(format!("particles {}", l.mat.key)),
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(material),
                        Transform::IDENTITY,
                        Visibility::Hidden,
                        NoFrustumCulling,
                        NotShadowCaster,
                        ObjectOwned,
                    ))
                    .id();
                b.batches.insert(l.mat.key.clone(), Batch { entity, mesh, pos: vec![], uv: vec![], col: vec![], idx: vec![] });
            }
            let batch = b.batches.get_mut(&l.mat.key).expect("inserted above");
            let frames = (l.grid.x * l.grid.y).max(1);
            for j in 0..l.count {
                let salt = seed_u.wrapping_add(li as u32 * 7919).wrapping_add(j * 104_729);
                let (pos, size, alpha, frame, facing) = match l.kind {
                    LayerKind::Flipbook | LayerKind::Embers => {
                        let x = t / l.life + j as f32 / l.count as f32 + em.seed;
                        let (cycle, age) = (x.floor() as u32, x.fract());
                        let r = |k: u32| h01(salt ^ cycle.wrapping_mul(0x9e37_79b9) ^ k);
                        let ang = r(1) * std::f32::consts::TAU;
                        let rad = l.spread * r(2).sqrt() * scale;
                        let off = Vec3::new(ang.cos() * rad, 0.0, ang.sin() * rad);
                        if l.kind == LayerKind::Flipbook {
                            let rise = l.rise * scale * age * l.life;
                            let size = l.size * scale * (0.8 + 0.4 * r(3)) * (1.0 - 0.35 * age);
                            let alpha = (age * std::f32::consts::PI).sin().powf(0.6);
                            let frame = ((age * frames as f32) as u32 + (r(4) * 8.0) as u32) % frames;
                            (origin + off + Vec3::Y * rise, size, alpha, frame, true)
                        } else {
                            let swirl = Vec3::new((t * 2.1 + r(5) * 6.0).sin(), 0.0, (t * 1.7 + r(6) * 6.0).cos()) * 0.06 * scale * age;
                            let rise = l.rise * scale * age * l.life * (0.6 + 0.8 * r(3));
                            let alpha = (1.0 - age) * (age * 8.0).min(1.0) * (0.6 + 0.4 * (t * 23.0 + r(7) * 9.0).sin());
                            (origin + off + swirl + Vec3::Y * (rise + 0.08 * scale), l.size * scale, alpha.max(0.0), 0, false)
                        }
                    }
                    LayerKind::Flame => {
                        // Flicker: height and lean from two waves (candles never go out).
                        let ph = em.seed * 37.0;
                        let k = 1.0 + 0.09 * (t * 9.3 + ph).sin() + 0.05 * (t * 17.1 + ph * 2.0).sin();
                        let lean = Vec3::new((t * 3.1 + ph).sin(), 0.0, (t * 2.3 + ph).cos()) * 0.004 * scale;
                        (origin + lean, Vec2::new(l.size.x, l.size.y * k) * scale, 1.0, 0, true)
                    }
                    LayerKind::FlameField(half) => {
                        let r = |k: u32| h01(salt ^ k.wrapping_mul(0x27d4_eb2d));
                        let off = (Vec3::new(r(1), r(2), r(3)) * 2.0 - Vec3::ONE) * half;
                        // Slow bob like HL's floating candles, plus the flame flicker.
                        let ph = r(4) * 40.0;
                        let bob = Vec3::Y * 0.06 * (t * 0.6 + ph).sin();
                        let k = 1.0 + 0.09 * (t * 9.3 + ph).sin() + 0.05 * (t * 17.1 + ph * 2.0).sin();
                        (origin + off + bob, Vec2::new(l.size.x, l.size.y * k), 1.0, 0, true)
                    }
                    LayerKind::Twinkle => {
                        let x = t / l.life + j as f32 / l.count as f32 + em.seed;
                        let (cycle, age) = (x.floor() as u32, x.fract());
                        let r = |k: u32| h01(salt ^ cycle.wrapping_mul(0x85eb_ca6b) ^ k);
                        let off = (Vec3::new(r(1), r(2), r(3)) * 2.0 - Vec3::ONE) * l.spread * scale;
                        let a = (age * std::f32::consts::PI).sin().powi(4);
                        (origin + off, l.size * scale * (0.5 + a), a, 0, false)
                    }
                };
                if alpha <= 0.002 {
                    continue;
                }
                // Cylindrical billboards for flames (stay upright), screen-facing for sparks.
                let (right, up) = if facing {
                    let to_cam = (cam_pos - pos).with_y(0.0).normalize_or(Vec3::Z);
                    (Vec3::Y.cross(to_cam).normalize_or(Vec3::X), Vec3::Y)
                } else {
                    (cam_right, cam_up)
                };
                let (fx, fy) = ((frame % l.grid.x) as f32, (frame / l.grid.x) as f32);
                let (gw, gh) = (1.0 / l.grid.x as f32, 1.0 / l.grid.y as f32);
                let top = up * size.y * l.pivot_v;
                let bottom = -up * size.y * (1.0 - l.pivot_v);
                let hw = right * size.x * 0.5;
                let base = batch.pos.len() as u32;
                for (p, uv) in [
                    (pos + top - hw, [fx * gw, fy * gh]),
                    (pos + top + hw, [(fx + 1.0) * gw, fy * gh]),
                    (pos + bottom + hw, [(fx + 1.0) * gw, (fy + 1.0) * gh]),
                    (pos + bottom - hw, [fx * gw, (fy + 1.0) * gh]),
                ] {
                    batch.pos.push(p.to_array());
                    batch.uv.push(uv);
                    batch.col.push([l.color.x, l.color.y, l.color.z, l.color.w * alpha]);
                }
                // Both windings: particles never back-face cull.
                batch.idx.extend([base, base + 1, base + 2, base, base + 2, base + 3, base, base + 2, base + 1, base, base + 3, base + 2]);
                b.quads += 1;
            }
        }
    }
    for batch in b.batches.values_mut() {
        let empty = batch.idx.is_empty();
        let Ok((mut v, mut mesh3d)) = vis.get_mut(batch.entity) else { continue };
        let want = if empty { Visibility::Hidden } else { Visibility::Visible };
        if *v != want {
            *v = want;
        }
        if empty {
            continue;
        }
            // A new mesh asset per frame, not `get_mut` on the old one: a `Modified` mesh event makes
            // Bevy's `mark_3d_meshes_as_changed_if_their_assets_changed` walk every `Mesh3d` in the
            // world (~200k, ~2 ms per frame in the perf-1 trace); an added asset + this entity's
            // handle swap touch only this batch (docs/design/render-fidelity-plan.md §2.10).
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, std::mem::take(&mut batch.pos));
        m.insert_attribute(Mesh::ATTRIBUTE_UV_0, std::mem::take(&mut batch.uv));
        m.insert_attribute(Mesh::ATTRIBUTE_COLOR, std::mem::take(&mut batch.col));
        m.insert_indices(Indices::U32(std::mem::take(&mut batch.idx)));
        batch.mesh = meshes.add(m);
        mesh3d.0 = batch.mesh.clone();
    }
}

/// UE's sRGB flag of an exported texture (`<stem>.json` next to `<stem>.ktx2`).
fn tex_srgb(ktx: &std::path::Path) -> Option<bool> {
    let v: Value = serde_json::from_slice(&std::fs::read(ktx.with_extension("json")).ok()?).ok()?;
    v.get("srgb")?.as_bool()
}

/// A batch's mesh before its first particles: one degenerate triangle with the batch's
/// attributes. An attribute-less mesh has a 0-byte vertex buffer, which Bevy's mesh allocator
/// skips allocating but still tries to copy ("Use-after-free: attempted to copy element data
/// for an unallocated key", travel-1).
fn placeholder_mesh() -> Mesh {
    let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32; 3]; 3]);
    m.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0f32; 2]; 3]);
    m.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[0.0f32; 4]; 3]);
    m.insert_indices(Indices::U32(vec![0, 1, 2]));
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mat(master: &str, vectors: Value, scalars: Value, switches: Value) -> Value {
        let wrap = |o: Value, f: fn(&Value) -> Value| Value::Object(o.as_object().unwrap().iter().map(|(k, v)| (k.clone(), f(v))).collect());
        json!({
            "chain": [{"name": "MI"}, {"name": master}],
            "textures": {"Texture SubUV": {"texture": "/Game/VFX/Textures/Flipbooks/VFX_T_Test_D"}},
            "vectors": wrap(vectors, |v| json!({"value": v})),
            "scalars": wrap(scalars, |v| json!({"value": v})),
            "static_switches": wrap(switches, |v| json!({"value": v})),
        })
    }

    /// The Floo / Ancient Magic bowl flame (`VFX_MI_AncMag_BrazierFire_01` on `VFX_MM_Main`): a grey
    /// flipbook with a separate, dimmer alpha mask, ramp blue (Min) -> orange (Max). HL's graph
    /// ramps by the texture's colour, so a bright texel with a thin mask is orange; the pre-rc90 rule
    /// (ramp by the mask) put it at the blue end: the owner's blue Hospital Wing flame.
    #[test]
    fn main_ramps_by_texture_colour_not_mask() {
        let m = mat(
            "VFX_MM_Main",
            json!({"AlphaChannel": [0.0, 0.0, 0.0, 1.0], "Remap BaseColor Min": [0.0, 0.189, 0.871, 1.0], "Remap BaseColor Max": [20.0, 11.375, 4.965, 1.0]}),
            json!({"Remap Exp": 2.0}),
            json!({"Use Texture For Emissive Color": true, "Use SubUV Texture": true}),
        );
        let texel = Vec4::new(0.7, 0.7, 0.7, 0.15);
        let (tex, now) = tex_params_with(&m, 1.0, true);
        assert_eq!(tex.as_deref(), Some("VFX_T_Test_D"));
        assert_eq!(now.misc.w, SRC_RGB);
        let c = shade_ref(&now, texel);
        assert!(c.x > c.y && c.y > c.z, "HL: orange, got {c}");
        let (_, before) = tex_params_with(&m, 1.0, false);
        let b = shade_ref(&before, texel);
        assert!(b.z > b.x, "pre-rc90 (mask ramp): blue, got {b}");
    }

    /// Grey flipbooks whose mask is a colour channel (`VFX_MI_Fire_Flipbook_LRG`: mask R, the
    /// common torch / brazier / fireplace fire) shade exactly as before.
    #[test]
    fn grey_flipbooks_with_a_colour_mask_are_unchanged() {
        let m = mat(
            "VFX_MM_Main",
            json!({"AlphaChannel": [1.0, 0.0, 0.0, 0.0], "Remap BaseColor Min": [0.46, 0.023, 0.0, 1.0], "Remap BaseColor Max": [250.0, 45.83, 5.0, 1.0]}),
            json!({"Remap Exp": 1.735}),
            json!({}),
        );
        let (_, now) = tex_params_with(&m, 1.0, true);
        let (_, before) = tex_params_with(&m, 1.0, false);
        for g in [0.05f32, 0.3, 0.6, 1.0] {
            let t = Vec4::new(g, g, g, 1.0);
            assert!((shade_ref(&now, t) - shade_ref(&before, t)).abs().max_element() < 1e-3 * shade_ref(&before, t).max_element().max(1.0));
        }
    }

    /// `Use Texture For Emissive Color` off: HL takes the colour from the particle (not modelled),
    /// so the mask ramp stays the stand-in.
    #[test]
    fn particle_coloured_mains_keep_the_mask_ramp() {
        let m = mat("VFX_MM_Main", json!({"AlphaChannel": [0.0, 1.0, 0.0, 0.0]}), json!({}), json!({"Use Texture For Emissive Color": false}));
        assert_eq!(tex_params_with(&m, 1.0, true).1.misc.w, SRC_MASK);
    }

    /// `VFX_MM_PackedPyro` (`VFX_MI_AncMagFlame_Med`): lerp(Emissive Color, B, e ^ exp) × e ×
    /// strength with e the `EmissiveChannel` (G), opacity the `AlphaChannel` (A).
    #[test]
    fn packed_pyro_follows_its_graph() {
        let m = mat(
            "VFX_MM_PackedPyro",
            json!({"AlphaChannel": [0.0, 0.0, 0.0, 1.0], "EmissiveChannel": [0.0, 1.0, 0.0, 0.0], "Emissive Color": [0.579, 1.005, 2.0, 1.0], "Emissive Color B": [20.0, 8.667, 0.0, 1.0]}),
            json!({"Emissive Strength": 5.0, "Emissive Remap Exp": 1.871}),
            json!({"RemapEmissiveColor": true}),
        );
        let (_, p) = tex_params_with(&m, 1.0, true);
        assert_eq!((p.misc.w, p.exposure.z, p.channel), (SRC_CHANNEL, 1.0, Vec4::W));
        assert!((p.remap_max.x - 100.0).abs() < 1e-3 && (p.remap_min.z - 10.0).abs() < 1e-3, "colours × Emissive Strength");
        let hot = shade_ref(&p, Vec4::new(0.0, 1.0, 0.0, 1.0));
        assert!((hot - Vec3::new(100.0, 43.335, 0.0)).abs().max_element() < 1e-2, "{hot}");
        // The authored blue base: dim texels sit at Emissive Color.
        let dim = shade_ref(&p, Vec4::new(0.0, 0.1, 0.0, 1.0));
        assert!(dim.z > dim.x, "{dim}");
        assert_eq!(shade_ref(&p, Vec4::new(0.0, 1.0, 0.0, 0.0)), Vec3::ZERO, "no opacity, no light");
    }

    /// `VFX_MM_FireFlipbook_CIN_Dragon_` (the stove's licking flame): Dark -> Param by the green.
    #[test]
    fn fire_flipbook_master_uses_dark_and_param() {
        let m = mat("VFX_MM_FireFlipbook_CIN_Dragon_", json!({"Dark": [3.0, 0.5, 0.09, 1.0], "Param": [30.0, 3.5, 0.6, 1.0]}), json!({"Exp_1": 3.93}), json!({}));
        let (_, p) = tex_params_with(&m, 1.0, true);
        assert_eq!((p.channel, p.misc.y, p.remap_max.x), (Vec4::Y, 3.93, 30.0));
        let c = shade_ref(&p, Vec4::new(0.0, 1.0, 0.0, 1.0));
        assert!((c.x - 30.0).abs() < 1e-3);
    }

    /// HL's particle colour (`VFX_MM_Main` × particle.rgb): the Floo bowl burns green, the Ancient
    /// Magic torch warm; white-particle fires get no entry. Export names carry `_<n>` suffixes.
    #[test]
    fn flame_particle_colours_follow_hl_emitters() {
        let floo = flame_particle_color("VFX_NS_Floo_Bowl_Flames_V2", "VFX_NE_Flame_Spriteless").unwrap();
        assert!(floo.y > floo.x * 10.0 && floo.y > floo.z, "green {floo}");
        assert_eq!(flame_particle_color("VFX_NS_Floo_Fireplace_Flames_V2", "VFX_NE_Flame_Spriteless_SmFast_2"), Some(Vec3::new(0.0, 10.0, 3.061_08)));
        assert_eq!(flame_particle_color("VFX_NS_Floo_Fireplace_Flames_V2", "VFX_NE_Flame_Spriteless001_1"), Some(Vec3::new(0.0, 5.0, 1.730_54)));
        assert!(flame_particle_color("VFX_NS_Fire_Uni_Brazier_Med", "VFX_NE_Bonfire_Flipbook_A").is_none());
        // The Ancient Magic torch over its own ramp at a mid texel: orange, not the bare ramp's blue-white.
        let m = mat(
            "VFX_MM_Main",
            json!({"AlphaChannel": [0.0, 0.0, 0.0, 1.0], "Remap BaseColor Min": [0.0, 0.189, 0.871, 1.0], "Remap BaseColor Max": [20.0, 11.375, 4.965, 1.0]}),
            json!({"Remap Exp": 2.0}),
            json!({}),
        );
        let (_, p) = tex_params_with(&m, 1.0, true);
        let tint = flame_particle_color("VFX_NS_AncMag_Fire_Torch_Med", "VFX_NE_Flame_Spriteless").unwrap();
        let c = shade_ref(&p, Vec4::new(0.3, 0.3, 0.3, 0.5)) * tint;
        assert!(c.x > c.y && c.y > c.z, "{c}");
    }

    /// rc93: flipbook layers tell the shader their grid for the cell-edge fade; single images don't.
    #[test]
    fn flipbook_cells_fade_at_their_edges() {
        if cell_fade_enabled() {
            assert_eq!(cell_fade(UVec2::new(8, 8)), 8.0 + 8.0 * 256.0);
            let w = cell_fade(UVec2::new(6, 4));
            assert_eq!((w % 256.0, (w / 256.0).floor()), (6.0, 4.0));
        }
        assert_eq!(cell_fade(UVec2::ONE), 0.0);
    }

    #[test]
    fn channel_index_picks_the_mask() {
        assert_eq!(channel_index(Vec4::X), 0.0);
        assert_eq!(channel_index(Vec4::Y), 1.0);
        assert_eq!(channel_index(Vec4::W), 3.0);
    }

    #[test]
    fn srgb_flag_comes_from_the_sidecar() {
        let dir = std::env::temp_dir().join(format!("openhl_vfx_srgb_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("T_A.json"), r#"{"srgb": false}"#).unwrap();
        assert_eq!(tex_srgb(&dir.join("T_A.ktx2")), Some(false));
        assert_eq!(tex_srgb(&dir.join("T_Missing.ktx2")), None);
        let _ = std::fs::remove_file(dir.join("T_A.json"));
        let _ = std::fs::remove_dir(&dir);
    }

    /// Flipbooks load past the cache's 64 px mip tail unless `OPENHL_VFX_TEX_MAX` says otherwise.
    #[test]
    fn full_resolution_flipbooks_by_default() {
        if std::env::var_os("OPENHL_VFX_TEX_MAX").is_none() {
            assert!(vfx_tex_max() > 64, "{}", vfx_tex_max());
        }
    }

    #[test]
    fn draw_particles_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(draw_particles);
        s.initialize(&mut w);
    }
}
