//! HL's ground fog (audit item #4, docs/research/missed-details.md §6): `BP_GroundFog` boxes and
//! spheres (288 placements, mostly Overland) drawn as HL draws them, an `MD_Volume` material
//! (`MM_VolFog_3D`) voxelized into the volumetric fog.
//!
//! - **Shape:** world::tier spawns each `MI_VolFog_3D_*` part as a box entity with [`HlFogBox`]
//!   (the mesh's affine and local bounds); the drawn ones get the Bevy `FogVolume` here.
//! - **Shading:** the vendored `OPENHL_GROUND_FOG` density mode (bevy_light `OpenhlGroundFog`,
//!   volumetric_fog.wgsl `openhl_ground_fog`) evaluates the material graph per raymarch step,
//!   over HL's own noise volume (`VFX_T_WorleyNoiseVolume01_VT`, exported next to
//!   `look/moodcards.json` as [`NOISE_FILE`]).
//! - **Parameters:** the construction script's `Set*ParameterValue` calls (traced pin by pin from
//!   the kit's `BP_GroundFog`, see [`resolve`]) over the MI's values over the master's defaults.
//! - **Time of day:** the material's density gate is `max(Base Fog Density, Surface Fog
//!   IntensityTOD)`; HL drives the latter from `C_SurfaceFogIntensity` at the hour of day
//!   (`D_EnvironmentalGlobals_Vars`), so most banks show at night and in the morning and are gone
//!   by 10:00.
//! - **Culling:** HL's own: a box shows while the camera is within its largest half-extent +
//!   `Volume Fog Buffer Depth` (BeginPlay + a 5 s timer). Bevy draws every fog volume as its own
//!   pass, so at most [`MAX_VISIBLE`] (the nearest) are shown.
//!
//! Not ported [I]: `Player Interaction` (2 placements; the ripple render target), `Is Weather`
//! (no MI sets it), and `MP_EnvironmentalGlobals.WindOffset` (native-driven; held at 0, so banks
//! drift only by their `Vertical Movement`). `OPENHL_GROUNDFOG=0` = the legacy constant boxes.

use std::path::Path;

use bevy::{
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    light::{FogVolume, OpenhlFogVolumeTerms, OpenhlGroundFog},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

use super::fogcards::{Card, MiParams};
use super::ppv::PpVal;

/// HL's noise volume as `[w, h, d]` u32 LE + RGBA8 texels (x fastest, then rows, then slices).
pub const NOISE_FILE: &str = "groundfog_noise.bin";
pub const NOISE_TEXTURE: &str = "/Game/VFX/Textures/Volume/VFX_T_WorleyNoiseVolume01_VT";

/// Ground-fog volumes drawn at once (each is a full raymarch pass in Bevy).
pub const MAX_VISIBLE: usize = 4;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_GROUNDFOG").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

// ---------------------------------------------------------------------------
// Noise volume export (extraction thread)
// ---------------------------------------------------------------------------

/// Decodes HL's noise volume (mip 0, every slice) to RGBA8 and writes [`NOISE_FILE`] into `dir`.
#[cfg(not(target_arch = "wasm32"))]
pub fn export_noise(p: &hlassets::provider::Provider, dir: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let t = hlassets::decode::texture::decode(p, NOISE_TEXTURE)?;
    let m = t.mips.first().context("no mip")?;
    let slice = hlassets::decode::texture::level_size(&t.pixel_format, m.width, m.height).with_context(|| t.pixel_format.clone())?;
    anyhow::ensure!(m.depth > 0 && m.data.len() >= slice * m.depth as usize, "{}: {} B for {}x{}x{}", t.pixel_format, m.data.len(), m.width, m.height, m.depth);
    let mut out = Vec::with_capacity(12 + (m.width * m.height * m.depth * 4) as usize);
    for v in [m.width, m.height, m.depth] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for z in 0..m.depth as usize {
        let s = &m.data[z * slice..(z + 1) * slice];
        let img = hlassets::decode::bcn::decode_level(&t.pixel_format, m.width, m.height, s).with_context(|| format!("{} slice {z}", t.pixel_format))?;
        out.extend_from_slice(&img.d);
    }
    std::fs::write(dir.join(NOISE_FILE), out)?;
    Ok(())
}

/// The noise volume as a repeat-sampled linear 3D image (UE's `SAMPLERTYPE_LinearColor`, wrap).
pub fn noise_image(bytes: &[u8]) -> Option<Image> {
    let u = |i: usize| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?)) };
    let (w, h, d) = (u(0)?, u(4)?, u(8)?);
    let texels = bytes.get(12..)?;
    if w == 0 || h == 0 || d == 0 || texels.len() != (w * h * d * 4) as usize {
        return None;
    }
    let mut img = Image::new(
        Extent3d { width: w, height: h, depth_or_array_layers: d },
        TextureDimension::D3,
        texels.to_vec(),
        TextureFormat::Rgba8Unorm,
        bevy::asset::RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        address_mode_w: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    Some(img)
}

// ---------------------------------------------------------------------------
// Parameters
// ---------------------------------------------------------------------------

/// `MM_VolFog_3D`'s parameter defaults (kit graph `DefaultValue`s), lower-case names.
const MASTER_DEFAULTS: &[(&str, f32)] = &[
    ("tiling scale", 0.5),
    ("distort uvs amount", 0.5),
    ("distortion texture scale", 0.4),
    ("secondary texture scale", 5.0),
    ("distortion texture scale2", 0.3),
    ("noise density", 2.666667),
    ("noise offset", -0.328571),
    ("opacity amount", 1.0),
    ("secondary noise amount", 0.0),
    ("close noise density", 0.925),
    ("base haze power", 5.0),
    ("haze amount", 0.7),
    ("exponential z falloff1", 0.25),
    ("near camera falloff", 512.0),
    ("distant camera falloff", 60000.0),
    ("distant camera range", 80000.0),
    ("close density", 0.4),
    ("falloff density", 1.0),
    ("power falloff", 2.0),
    ("mask density", 3.0),
    ("vertical movement", -50.0),
    ("global wind influence", 0.05),
    ("wind influence 1", 1.5),
    ("wind influence distort", 3.0),
    ("secondary texture wind influence", 2.0),
    ("shadow strength", 1.0),
    ("close shadow strength", 0.1),
    ("remap color min", 0.0),
    ("remap color max", 1.0),
    ("base fog density", 0.0),
];

/// `MM_VolFog_3D` `Fog Color` default.
const MASTER_FOG_COLOR: [f32; 3] = [0.989583, 1.0, 0.979167];

/// `STR_GroundFog` field defaults (kit struct; `HazeDensity` is unused by the BP).
const STR_DEFAULTS: &[(&str, f32)] = &[
    ("FogDensity", 1.0),
    ("MainNoiseDensity", 2.5),
    ("MainNoiseSoftness", 0.5),
    ("MainNoiseTiling", 0.2),
    ("CloseNoiseAmount", 1.0),
    ("CloseNoiseTiling", 4.0),
    ("DistortFogAmount", 0.5),
    ("MinimumFogDensity", 0.0),
    ("ShadowStrength", 1.0),
    ("ShadowHeight", 0.5),
    ("VerticalNoiseMovement", -50.0),
    ("NearcameraFalloff", 2048.0),
    ("CloseDensity", 0.4),
    ("CloseShadowDensity", 0.1),
];

/// A placement's material parameters as the construction script leaves them.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    /// Lower-case MI parameter → value.
    pub scalars: std::collections::BTreeMap<String, f32>,
    pub fog_color: [f32; 3],
    /// `Enabled` (the UCS hides the mesh otherwise).
    pub enabled: bool,
    /// `Volume Fog Buffer Depth` (cm).
    pub buffer_depth_cm: f32,
}

impl Resolved {
    pub fn s(&self, n: &str) -> f32 {
        self.scalars.get(n).copied().unwrap_or(0.0)
    }
}

fn var_f(card: &Card, k: &str) -> Option<f32> {
    match card.vars.get(k)? {
        PpVal::F(f) => Some(*f),
        _ => None,
    }
}

/// The `BP_GroundFog` construction script (kit graph, traced pin by pin):
/// settings = `Use Manual Settings` ? `Maunal Settings` : `Fog Type Presets[Fog Preset]` (an
/// unknown preset falls back to the enum's first), then
/// - Opacity Amount, Haze Amount = FogDensity × `Fog Density Multiplier`;
/// - Noise Offset = MapRangeClamped(MainNoiseSoftness, 0..1 → −0.5..0);
/// - Noise Density = MainNoiseDensity; Tiling Scale = MainNoiseTiling;
/// - Secondary Noise Amount = CloseNoiseAmount; Secondary Texture Scale = CloseNoiseTiling;
/// - Distort UVs Amount = DistortFogAmount; Near Camera falloff = NearcameraFalloff;
/// - Fog Color = FogColor; Vertical Movement = VerticalNoiseMovement;
/// - Shadow Strength = ShadowStrength; Remap color Min = 1 − ShadowHeight;
/// - Close Density = CloseDensity; Close Shadow Strength = CloseShadowDensity;
/// - Base Fog Density = the saved `Min Density` (UCS: `Override Minimum Fog Density` ?
///   `Minimum Fog Density` : the settings' MinimumFogDensity; BeginPlay applies it).
pub fn resolve(card: Option<&Card>, mi: Option<&MiParams>) -> Resolved {
    let mut scalars: std::collections::BTreeMap<String, f32> = MASTER_DEFAULTS.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect();
    let mut fog_color = MASTER_FOG_COLOR;
    if let Some(mi) = mi {
        for (k, v) in &mi.scalars {
            scalars.insert(k.clone(), *v);
        }
        if let Some(c) = mi.vectors.get("fog color") {
            fog_color = [c[0], c[1], c[2]];
        }
    }
    let Some(card) = card else {
        return Resolved { scalars, fog_color, enabled: true, buffer_depth_cm: 15000.0 };
    };
    let manual = var_f(card, "Use Manual Settings").is_some_and(|v| v != 0.0);
    let preset_of = |p: &str| p.rsplit("::").next().unwrap_or(p).to_owned();
    let preset = match card.vars.get("Fog Preset") {
        Some(PpVal::S(s)) => preset_of(s),
        _ => "NewEnumerator0".into(),
    };
    let preset_key = |p: &str| card.vars.keys().find(|k| k.starts_with("Fog Type Presets[") && k.split(']').next().is_some_and(|h| preset_of(h.trim_start_matches("Fog Type Presets[")) == p)).map(|k| k.split('.').next().unwrap_or("").to_owned());
    let prefix = if manual {
        Some("Maunal Settings".to_owned())
    } else {
        preset_key(&preset).or_else(|| preset_key("NewEnumerator0"))
    };
    let field = |f: &str| -> f32 {
        prefix
            .as_ref()
            .and_then(|p| var_f(card, &format!("{p}.{f}")))
            .unwrap_or_else(|| STR_DEFAULTS.iter().find(|(k, _)| *k == f).map_or(0.0, |(_, v)| *v))
    };
    let mult = var_f(card, "Fog Density Multiplier").unwrap_or(1.0);
    let mut set = |k: &str, v: f32| {
        scalars.insert(k.to_owned(), v);
    };
    set("opacity amount", field("FogDensity") * mult);
    set("haze amount", field("FogDensity") * mult);
    set("noise offset", -0.5 + 0.5 * field("MainNoiseSoftness").clamp(0.0, 1.0));
    set("noise density", field("MainNoiseDensity"));
    set("tiling scale", field("MainNoiseTiling"));
    set("secondary noise amount", field("CloseNoiseAmount"));
    set("secondary texture scale", field("CloseNoiseTiling"));
    set("distort uvs amount", field("DistortFogAmount"));
    set("near camera falloff", field("NearcameraFalloff"));
    set("vertical movement", field("VerticalNoiseMovement"));
    set("shadow strength", field("ShadowStrength"));
    set("remap color min", 1.0 - field("ShadowHeight"));
    set("close density", field("CloseDensity"));
    set("close shadow strength", field("CloseShadowDensity"));
    set("base fog density", var_f(card, "Min Density").unwrap_or(0.0));
    if let Some(PpVal::V(c)) = prefix.as_ref().and_then(|p| card.vars.get(&format!("{p}.FogColor"))) {
        fog_color = [c[0], c[1], c[2]];
    } else {
        fog_color = [1.0; 3];
    }
    Resolved {
        scalars,
        fog_color,
        enabled: var_f(card, "Enabled").is_none_or(|v| v != 0.0),
        buffer_depth_cm: var_f(card, "Volume Fog Buffer Depth").unwrap_or(15000.0),
    }
}

/// Bevy (x, y, z) m → UE (x, z, y) cm about `origin_ue` (the world's UE origin).
fn to_ue(p: Vec3, origin_ue: Vec3) -> Vec3 {
    origin_ue + Vec3::new(p.x, p.z, p.y) * 100.0
}

/// UE-axis cm from Bevy-axis m (a direction or size).
fn swz(v: Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, v.y)
}

/// The material's static geometry inputs for one box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// Bevy world → mesh-local UE cm about the pivot.
    pub local_from_world: Mat4,
    /// Pivot (ObjectPositionWS), Bevy m.
    pub pivot: Vec3,
    /// ObjectBounds: world AABB size, UE axes, cm.
    pub bounds_cm: Vec3,
    /// ObjectScale, UE axes.
    pub scale: Vec3,
    /// Bounding-sphere radius (cm), for sphere-mode voxelization.
    pub radius_cm: f32,
    /// `GetComponentBounds` BoxExtent max element (m).
    pub max_half_extent_m: f32,
    /// World AABB centre (Bevy m). Differs from `pivot` when the cube mesh isn't centred on its
    /// origin (R02 diagnostics: the render-80 `terms:` ray started outside the box in local space).
    pub center: Vec3,
    /// World AABB half height (m).
    pub half_height_m: f32,
}

impl Geometry {
    pub fn of(b: &HlFogBox) -> Geometry {
        let aff = b.mesh_to_world;
        let to_ue_local = Mat4::from_cols(Vec4::new(100.0, 0.0, 0.0, 0.0), Vec4::new(0.0, 0.0, 100.0, 0.0), Vec4::new(0.0, 100.0, 0.0, 0.0), Vec4::W);
        let local_from_world = to_ue_local * Mat4::from(aff.inverse());
        let (scale, _, pivot) = aff.to_scale_rotation_translation();
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for i in 0..8 {
            let s = Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 });
            let w = aff.transform_point3(b.local_center + b.local_half * s);
            lo = lo.min(w);
            hi = hi.max(w);
        }
        let half = (hi - lo) * 0.5;
        Geometry {
            local_from_world,
            pivot,
            bounds_cm: swz(hi - lo) * 100.0,
            scale: swz(scale.abs()),
            radius_cm: (b.local_half * scale.abs()).length() * 100.0,
            max_half_extent_m: half.max_element(),
            center: (lo + hi) * 0.5,
            half_height_m: half.y,
        }
    }
}

/// Dynamic inputs, updated per frame for the drawn boxes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Frame {
    pub origin_ue: Vec3,
    pub player_ue: Vec3,
    /// `Surface Fog IntensityTOD`.
    pub tod: f32,
    /// `MP_Weather_Surface.SurfaceFogIntensity` (RC33, `weather::surface_fog_intensity`; 0 = clear).
    pub weather: f32,
    /// HL's `VolumetricFogDistance` (m).
    pub max_distance_m: f32,
}

/// The `OpenhlGroundFog` params (layout documented on the bevy_light type).
/// `OPENHL_GROUNDFOG_DEBUG=1` (diagnostic view, shader flag bit 2): every drawn box returns solid
/// magenta fog at 0.08/m inside its mask, ignoring the graph. If it doesn't show up (render-83: the
/// log's tau 0.55 along the camera ray was invisible), the volume never reaches the raymarch.
/// `OPENHL_GROUNDFOG_DEBUG=3` (flag bit 4): constant magenta 0.08/m through the raymarch, before
/// the sphere cut / mask / fade (render-92: mode 2 hulls rasterize, mode 1 shows nothing).
/// `OPENHL_GROUNDFOG_DEBUG=2` (flag bit 3): every rasterized hull fragment is solid magenta, before
/// the depth bound, raymarch and mask (does the hull reach the screen at all?).
/// `OPENHL_GROUNDFOG_DEBUG=4` (flag bit 5): the ray bounds per hull fragment: red = a back face was
/// found, green = ray length / 20 m, blue = the scene depth lies in front of the hull face.
fn debug_solid() -> bool {
    debug_mode() == 1
}

fn debug_mode() -> u32 {
    static V: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GROUNDFOG_DEBUG").ok().and_then(|v| v.parse().ok()).filter(|v| *v <= 4).unwrap_or(0))
}

/// `MM_VolFog_3D`'s density gate with `Is Weather` off (`Max_0`): `max(Base Fog Density,
/// max(MP_Weather_Surface.SurfaceFogIntensity, MP_EnvironmentalGlobals.Surface Fog IntensityTOD))`
/// (the Player-Interaction-off branch of `StaticSwitch_6` is the weather term; forest-fog.md §1).
pub fn gate(base: f32, tod: f32, weather: f32) -> f32 {
    base.max(tod).max(weather)
}

/// `OPENHL_GROUNDFOG_GAIN=<x>` (default 1 = HL): scales every drawn box's density (the gate
/// above, a linear factor on the extinction). A dev/look dial; a 0 gate (HL's 10:00-19:00 with no
/// weather and no `Base Fog Density`) stays 0.
pub fn gain() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GROUNDFOG_GAIN").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(1.0))
}

/// `OPENHL_GROUNDFOG_MAX=<n>` (default [`MAX_VISIBLE`], 0..16): boxes drawn at once.
pub fn max_visible() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GROUNDFOG_MAX").ok().and_then(|v| v.parse::<usize>().ok()).map_or(MAX_VISIBLE, |n| n.min(16)))
}

/// `OPENHL_GROUNDFOG_DISTANCE_M=<m>`: the reach a box must start within (default HL's
/// `VolumetricFogDistance` of the area volume, else the global one).
pub fn distance_override_m() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GROUNDFOG_DISTANCE_M").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0))
}

pub fn params(r: &Resolved, g: &Geometry, sphere: bool, map_x: bool, f: &Frame) -> [Vec4; 14] {
    let s = |n: &str| r.s(n);
    let flags = (sphere as u32 | ((map_x as u32) << 1) | ((debug_solid() as u32) << 2) | (((debug_mode() == 2) as u32) << 3) | (((debug_mode() == 3) as u32) << 4) | (((debug_mode() == 4) as u32) << 5)) as f32;
    [
        f.origin_ue.extend(f.max_distance_m),
        to_ue(g.pivot, f.origin_ue).extend(if sphere { g.radius_cm } else { 0.0 }),
        g.bounds_cm.extend(flags),
        g.scale.extend(gate(s("base fog density"), f.tod, f.weather) * gain()),
        f.player_ue.extend(0.0),
        Vec4::ZERO,
        Vec4::new(s("tiling scale"), s("distort uvs amount"), s("distortion texture scale"), s("secondary texture scale")),
        Vec4::new(s("distortion texture scale2"), s("noise density"), s("noise offset"), s("opacity amount")),
        Vec4::new(s("secondary noise amount"), s("close noise density"), s("base haze power"), s("haze amount")),
        Vec4::new(s("exponential z falloff1"), s("near camera falloff"), s("distant camera falloff"), s("distant camera range")),
        Vec4::new(s("close density"), s("falloff density"), s("power falloff"), s("mask density")),
        Vec4::new(s("vertical movement"), s("global wind influence"), s("wind influence 1"), s("wind influence distort")),
        Vec4::new(s("secondary texture wind influence"), s("shadow strength"), s("close shadow strength"), s("remap color min")),
        Vec3::from(r.fog_color).extend(s("remap color max")),
    ]
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// Put by world::tier on each `MI_VolFog_3D_*` fog box it spawns.
#[derive(Component, Clone, Debug)]
pub struct HlFogBox {
    /// The part's HL material instance.
    pub material: String,
    /// Mesh local (Bevy axes, m) → world.
    pub mesh_to_world: bevy::math::Affine3A,
    /// The mesh's local bounds (center, half size).
    pub local_center: Vec3,
    pub local_half: Vec3,
}

/// An adopted box.
#[derive(Component, Clone, Debug)]
struct GroundFog {
    r: Resolved,
    g: Geometry,
    sphere: bool,
    map_x: bool,
}

#[derive(Resource, Default)]
struct Data {
    cards: Vec<Card>,
    tod: Option<crate::daynight::curves::Curve>,
    noise: Option<Handle<Image>>,
    adopted: usize,
    matched: usize,
    log_at: f32,
    /// A fresh cache: the placements are being extracted (`fogcards::fresh`); [`late_load`] takes them.
    waiting: bool,
    /// rc171: a separate world's (a dungeon's) own `BP_GroundFog` placements, read in the background: its tier dir and
    /// the cards once extracted. `moodcards.json` holds the Overland's only.
    world: Option<(std::path::PathBuf, WorldCards)>,
    /// Boxes waiting for [`Data::world`]'s placements.
    pending: Vec<Entity>,
}

type WorldCards = std::sync::Arc<std::sync::Mutex<Option<Vec<Card>>>>;

/// rc171 (found on Cav_Dungeon_06): a dungeon's fog boxes were matched against the Overland's placements. A dungeon
/// shares the Overland's frame around the origin, so 13 of its 23 boxes took the parameters of Overland banks that happen
/// to sit inside them (one at `Opacity` / `Haze Amount` 2.0 where the dungeon's own actor sets 0.05). A separate world
/// now matches its own placements only. `OPENHL_DUNGEON_FOG_PLACEMENTS=0`: the Overland's, as before.
fn world_placements() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DUNGEON_FOG_PLACEMENTS").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off")))
}

/// The `BP_GroundFog` placements of a separate world's own levels (its `index.json` regions' detail levels).
fn read_world_cards(dir: &Path) -> Vec<Card> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::fs::read(dir.join("index.json"))
            .ok()
            .map(|b| super::fogcards::world_levels(&b))
            .filter(|l| !l.is_empty())
            .and_then(|levels| crate::world::direct::shared_provider().ok().map(|p| super::fogcards::extract_levels(&p, &levels, Default::default())))
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.class == "BP_GroundFog_C")
            .collect()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        vec![]
    }
}

impl Data {
    /// The placements to match a box of the world at `dir` against: `Some(None)` = the Overland's ([`Data::cards`]),
    /// `Some(Some(_))` = a separate world's own, `None` while those are still being extracted (started here once per world).
    fn cards_for(&mut self, dir: &Path) -> Option<Option<Vec<Card>>> {
        if !(world_placements() && crate::world::is_separate_world_dir(dir)) {
            return Some(None);
        }
        if !self.world.as_ref().is_some_and(|(d, _)| d == dir) {
            let slot: WorldCards = Default::default();
            self.world = Some((dir.to_path_buf(), slot.clone()));
            let dir = dir.to_path_buf();
            let spawned = std::thread::Builder::new().name("groundfog-world".into()).spawn(move || {
                let cards = read_world_cards(&dir);
                info!("groundfog: {} BP_GroundFog placements in {}", cards.len(), dir.display());
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cards);
            });
            if let (Err(e), Some((_, s))) = (spawned, self.world.as_ref()) {
                warn!("groundfog: could not read the world's placements ({e})");
                *s.lock().unwrap_or_else(|e| e.into_inner()) = Some(vec![]);
            }
        }
        self.world.as_ref().and_then(|(_, s)| s.lock().unwrap_or_else(|e| e.into_inner()).clone()).map(Some)
    }
}

pub struct GroundFogPlugin;

impl Plugin for GroundFogPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() || !crate::render::volfog::fog_boxes() {
            return;
        }
        app.init_resource::<Data>().add_systems(Startup, load).add_systems(Update, (late_load, adopt, update).chain());
    }
}

fn load(mut data: ResMut<Data>, mut images: ResMut<Assets<Image>>) {
    let Some(d) = super::fogcards::load_cached() else {
        data.waiting = super::fogcards::hotswap();
        info!(
            "groundfog: no mood-card data yet (extracted in the background); ground fog boxes {}",
            if data.waiting { "appear once it lands" } else { "stay hidden (OPENHL_MOODCARDS_HOTSWAP=0)" }
        );
        return;
    };
    take(&mut data, &d, &mut images);
}

/// A fresh cache's placements and noise volume, the moment the extraction writes them: every box
/// adopted so far is matched again (the noise gates drawing, so none was drawn before).
fn late_load(mut commands: Commands, mut data: ResMut<Data>, mut images: ResMut<Assets<Image>>, ws: Option<Res<crate::world::stream::WorldStream>>, boxes: Query<(Entity, &HlFogBox)>) {
    if !data.waiting {
        return;
    }
    let Some(d) = super::fogcards::fresh() else { return };
    data.waiting = false;
    take(&mut data, &d, &mut images);
    (data.adopted, data.matched) = (0, 0);
    for (e, b) in &boxes {
        adopt_box(&mut commands, &mut data, ws.as_deref(), e, b);
    }
    info!("groundfog: fresh placements swapped in: {} boxes matched again ({} to a placement)", data.adopted, data.matched);
}

fn take(data: &mut Data, d: &super::fogcards::CardData, images: &mut Assets<Image>) {
    data.cards = d.cards.iter().filter(|c| c.class == "BP_GroundFog_C").cloned().collect();
    data.tod = d.curves.get("surface_fog_tod").cloned();
    let noise = crate::world::default_root().map(|r| r.join("cache").join(&d.build).join("look").join(NOISE_FILE));
    match noise.as_deref().map(std::fs::read) {
        Some(Ok(b)) => match noise_image(&b) {
            Some(img) => data.noise = Some(images.add(img)),
            None => warn!("groundfog: {NOISE_FILE} is malformed"),
        },
        _ => info!("groundfog: no {NOISE_FILE}; ground fog boxes stay hidden"),
    }
    info!("groundfog: {} BP_GroundFog placements, TOD curve {}", data.cards.len(), data.tod.is_some());
}

/// The placement whose root sits inside the box, nearest its pivot.
fn card_for<'a>(cards: &'a [Card], origin_ue: Vec3, b: &HlFogBox) -> Option<&'a Card> {
    let inv = b.mesh_to_world.inverse();
    cards
        .iter()
        .filter_map(|c| {
            let ue = Vec3::new(c.pos_ue[0] as f32, c.pos_ue[1] as f32, c.pos_ue[2] as f32) - origin_ue;
            let p = Vec3::new(ue.x, ue.z, ue.y) * 0.01;
            let l = inv.transform_point3(p);
            let inside = ((l - b.local_center).abs() - b.local_half).max_element() <= 0.05 * b.local_half.max_element().max(0.01);
            inside.then(|| (p.distance_squared(b.mesh_to_world.translation.into()), c))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|x| x.1)
}

#[allow(clippy::type_complexity)]
fn adopt(
    mut commands: Commands,
    mut data: ResMut<Data>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    added: Query<(Entity, &HlFogBox), Added<HlFogBox>>,
    all: Query<&HlFogBox>,
) {
    let mut todo: Vec<Entity> = added.iter().map(|(e, _)| e).collect();
    if !data.pending.is_empty() && data.world.as_ref().is_some_and(|(_, s)| s.lock().unwrap_or_else(|e| e.into_inner()).is_some()) {
        todo.append(&mut data.pending);
    }
    for e in todo {
        if let Ok(b) = all.get(e) {
            adopt_box(&mut commands, &mut data, ws.as_deref(), e, b);
        }
    }
}

fn adopt_box(commands: &mut Commands, data: &mut Data, ws: Option<&crate::world::stream::WorldStream>, e: Entity, b: &HlFogBox) {
    let own = match ws.map(|w| data.cards_for(&w.dir)) {
        Some(None) => {
            // This world's own placements are still being read: adopted once they land.
            data.pending.push(e);
            return;
        }
        Some(Some(c)) => c,
        None => None,
    };
    let origin = ws.and_then(|w| w.world.origin_ue_cm.as_deref()).and_then(|o| <[f32; 3]>::try_from(o).ok()).map(Vec3::from);
    let mi = ws.and_then(|w| super::fogcards::read_mi(&w.dir.join("materials"), &b.material));
    let card = origin.and_then(|o| card_for(own.as_deref().unwrap_or(&data.cards), o, b));
    let matched = card.is_some();
    let r = resolve(card, mi.as_ref());
    data.adopted += 1;
    data.matched += matched as usize;
    let sphere = mi.as_ref().and_then(|m| m.switches.get("use sphere mask").copied()).unwrap_or(false);
    let map_x = mi.as_ref().and_then(|m| m.switches.get("map x falloff 0-1").copied()).unwrap_or(false);
    commands.entity(e).try_insert(GroundFog { r, g: Geometry::of(b), sphere, map_x });
}

/// HL lights its froxel fog with the sky light's SH (`WVolumetricLighting.usf` LightScatteringCS,
/// `ENABLE_SKY_LIGHT`: `EvalulateSkyLightFast` × `EmptyCellSkyOcclusion`, no GI probe outdoors),
/// so outdoor ground fog glows with the sky, not only the sun. Isotropic part of that term:
/// a sky of uniform radiance L over the upper hemisphere gives horizontal illuminance E = πL and
/// in-scatter ∫ L/(4π) dω = L/2 = E/(2π). E = the day/night rig's sky illuminance estimate
/// (`DayNight::e_sky`, UE lux), × the area's SkyLight ratio (`AreaLighting::sky_light`).
/// [I] sky occlusion taken as 1; colour = the clouds' sky-ambient tint (daynight).
pub const SKY_TINT: Vec3 = Vec3::new(0.78, 0.86, 1.0);

pub fn sky_ambient(e_sky_lux: Option<f32>, sky_light: f32) -> Vec3 {
    let Some(e) = e_sky_lux.filter(|e| e.is_finite() && *e > 0.0) else { return Vec3::ZERO };
    SKY_TINT * (e / std::f32::consts::TAU) * sky_light.max(0.0) * crate::world::light_units::EXPOSURE_GAIN
}

/// The material's haze-term extinction (per m) at the box floor away from its side edges, the
/// noise-free floor of `MM_VolFog_3D`: `Base Haze Power`-curve 1 × `Haze Amount` × 0.1 × `Close
/// Density` (player near) × the density gate. For the `groundfog:` diagnostic only.
pub fn floor_haze_per_m(r: &Resolved, tod: f32) -> f32 {
    r.s("haze amount") * 0.1 * r.s("close density") * r.s("base fog density").max(tod)
}

/// One sample of `openhl_ground_fog` (volumetric_fog.wgsl), evaluated on the CPU term by term
/// (R02 diagnosis: which factor zeroes the farm bank). `noise` stands in for every noise read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GfTerms {
    pub extinction: f32,
    pub albedo: f32,
    pub m2: f32,
    pub m36: f32,
    pub mask: f32,
    pub ramp: f32,
    pub fade: f32,
    pub fit11: f32,
    pub zr: f32,
}

/// CPU port of `openhl_ground_fog` (box and sphere modes; time and wind held at 0).
pub fn cpu_ground_fog(g: &[Vec4; 14], local_from_world: &Mat4, p_world: Vec3, cam_world: Vec3, view_depth: f32, noise: f32) -> GfTerms {
    let ue = |p: Vec3| g[0].truncate() + Vec3::new(p.x, p.z, p.y) * 100.0;
    let pw = |x: f32, y: f32| x.abs().max(0.000001).powf(y);
    let flags = g[2].w as u32;
    let (sphere, map_x) = (flags & 1 != 0, flags & 2 != 0);
    let wp = ue(p_world);
    let obj = g[1].truncate();
    if sphere && g[1].w > 0.0 && wp.distance(obj) > g[1].w {
        return GfTerms::default();
    }
    let cam = ue(cam_world);
    let lp = local_from_world.transform_point3(p_world);
    let (bounds, scale, player) = (g[2].truncate(), g[3].truncate(), g[4].truncate());
    let (noise_density, noise_offset, opacity) = (g[7].y, g[7].z, g[7].w);
    let (secondary_amount, close_noise_density, haze_power, haze_amount) = (g[8].x, g[8].y, g[8].z, g[8].w);
    let (z_falloff, near_cam, far_start, far_range) = (g[9].x, g[9].y, g[9].z, g[9].w);
    let (close_density, falloff_density, power_falloff, mask_density) = (g[10].x, g[10].y, g[10].z, g[10].w);
    let (shadow_strength, close_shadow, remap_min, remap_max) = (g[12].y, g[12].z, g[12].w, g[13].w);
    let fog = g[13].truncate();
    let d2 = lp / 50.0;
    let om0 = Vec3::ONE - d2.abs();
    let om4 = Vec3::ONE - (d2 + Vec3::ONE) * 0.5;
    let zr = om4.z;
    let fit4 = 1.0 - ((wp - obj) / scale).length() / 60.0;
    let ssp4 = if sphere { fit4 } else { zr };
    let ssp5 = if sphere { noise } else { noise * pw(zr, z_falloff) };
    let ssp9 = if sphere { player.distance(obj) } else { (player.z - (obj.z - bounds.z * 0.7)).abs() };
    let ssp10 = if sphere { bounds.max_element() } else { bounds.z * 0.7 };
    let fit11 = ((ssp9 - 500.0) / (ssp10 - 500.0)).clamp(0.0, 1.0);
    let cam_d = (wp - cam).length();
    let fit10 = 1.0 - ((cam_d - 5000.0) / 4000.0).clamp(0.0, 1.0);
    let lerp2 = 1.0 + (noise * close_noise_density - 1.0) * secondary_amount;
    let lerp0 = ssp5 * 0.85 + (ssp5 * lerp2 - ssp5 * 0.85) * fit10;
    let m2 = (pw(lerp0, noise_density) + noise_offset).max(0.0) * opacity;
    let m36 = pw(ssp4, haze_power) * haze_amount * 0.1;
    let m16 = (m2 + m36) * (close_density + (1.0 - close_density) * fit11) * g[3].w;
    let fit13 = 3.0 + (1.0 - 3.0) * ((scale.x.max(scale.y) - 100.0) / 900.0).clamp(0.0, 1.0);
    let x_mask = if map_x { om4.x } else { om0.x };
    let mask = if sphere { pw(fit4, power_falloff) * mask_density } else { (x_mask * om0.y * fit13 * falloff_density).clamp(0.0, 1.0) };
    let ramp = (cam_d / near_cam).clamp(0.0, 1.0).min((1.0 - (cam_d - far_start) / far_range).clamp(0.0, 1.0));
    let fade = 1.0 - ((view_depth / g[0].w.max(1.0) - 0.6) / 0.4).clamp(0.0, 1.0);
    let extinction = (m16 * mask * ramp).clamp(0.0, 65000.0) * fade * fade * fade;
    let fit7 = (ssp4 - remap_min) / (remap_max - remap_min);
    let shaded = fog * (1.0 - shadow_strength * (close_shadow + (1.0 - close_shadow) * fit11));
    let albedo = (fog + (shaded - fog) * fit7).clamp(Vec3::ZERO, Vec3::ONE);
    GfTerms { extinction, albedo: albedo.max_element(), m2, m36, mask, ramp, fade, fit11, zr }
}

/// Optical depth and extinction-weighted albedo along `from + dir * t`, t in 0..`len` m (0.25 m
/// steps), seen from `cam`. `noise` as in [`cpu_ground_fog`].
pub fn march(g: &[Vec4; 14], lfw: &Mat4, from: Vec3, dir: Vec3, len: f32, cam: Vec3, noise: f32) -> (f32, f32) {
    let (mut tau, mut wa) = (0.0, 0.0);
    let dt = 0.25;
    let mut t = dt * 0.5;
    while t < len {
        let p = from + dir * t;
        let s = cpu_ground_fog(g, lfw, p, cam, p.distance(cam), noise);
        tau += s.extinction * dt;
        wa += s.extinction * s.albedo * dt;
        t += dt;
    }
    (tau, if tau > 0.0 { wa / tau } else { 0.0 })
}

/// Picks the drawn boxes and feeds them. Visibility stays the tier's (world::areas owns it): a box
/// is a candidate only while its `InheritedVisibility` is on, and drawing = carrying the
/// `FogVolume` bundle (the vendored extraction also skips hidden volumes).
#[allow(clippy::type_complexity)]
fn update(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut data: ResMut<Data>,
    clock: Option<Res<crate::daynight::GameTime>>,
    area: Option<Res<crate::render::ppv::areafog::AreaLighting>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    cams: Query<(&GlobalTransform, &Camera, Option<&bevy::camera::primitives::Frustum>), (With<Camera3d>, With<bevy::light::VolumetricFog>)>,
    player: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    mut boxes: Query<(Entity, &GroundFog, &InheritedVisibility, Option<&mut OpenhlGroundFog>, Option<&mut OpenhlFogVolumeTerms>, Option<&mut FogVolume>)>,
    weather: Option<Res<crate::render::postfx::Weather>>,
) {
    // Only cameras that draw volumetric fog (render::volfog: the window TAA camera).
    let cam = cams.iter().find(|(_, c, _)| c.is_active).map(|(g, _, f)| (g.translation(), f.copied()));
    let cam_fwd = cams.iter().find(|(_, c, _)| c.is_active).map_or(Vec3::NEG_Z, |(g, ..)| g.forward().as_vec3());
    let origin = ws.as_ref().and_then(|w| w.world.origin_ue_cm.as_deref()).and_then(|o| <[f32; 3]>::try_from(o).ok()).map(Vec3::from);
    let ready = data.noise.is_some() && origin.is_some() && cam.is_some();
    let (cam, frustum) = cam.unwrap_or((Vec3::ZERO, None));
    let vol = area.as_deref().and_then(|a| a.vol);
    let hours = clock.as_deref().map_or(12.0, |c| c.hours());
    let tod = data.tod.as_ref().map_or(0.0, |c| c.eval(hours).clamp(0.0, 1.0));
    let surface = weather.as_deref().map_or(0.0, |w| w.surface_fog.max(0.0));
    let max_distance_m = distance_override_m().unwrap_or_else(|| vol.map_or(crate::render::ppv::areafog::volumetric_fog_distance_cm() * 0.01, |v| v.distance_m));
    // A box is drawn only where HL's froxel fog would carry it:
    // - HL's own cull: the camera within max half-extent + Volume Fog Buffer Depth;
    // - inside `VolumetricFogDistance` (beyond it the slice fade is 0);
    // - a density gate above 0 (`max(Base Fog Density, Surface Fog IntensityTOD)`);
    // - in the view frustum;
    // - then the nearest MAX_VISIBLE (each is a full raymarch pass in Bevy).
    let mut near: Vec<(f32, Entity)> = boxes
        .iter()
        .filter(|(_, f, vis, ..)| ready && f.r.enabled && vis.get() && gate(f.r.s("base fog density"), tod, surface) > 0.0)
        .filter_map(|(e, f, ..)| {
            let d = f.g.pivot.distance(cam);
            let r = f.g.radius_cm * 0.01;
            let in_view = frustum.is_none_or(|fr| fr.intersects_sphere(&bevy::camera::primitives::Sphere { center: f.g.pivot.into(), radius: r }, true));
            (d < f.g.max_half_extent_m + f.r.buffer_depth_cm * 0.01 && d - r < max_distance_m && in_view).then_some((d, e))
        })
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    near.truncate(max_visible());
    let frame = Frame {
        origin_ue: origin.unwrap_or_default(),
        player_ue: to_ue(player.iter().next().map_or(cam, GlobalTransform::translation), origin.unwrap_or_default()),
        tod,
        weather: surface,
        max_distance_m,
    };
    let gain = crate::world::light_units::EXPOSURE_GAIN;
    let sky = sky_ambient(dn.as_deref().map(|d| d.e_sky), area.as_deref().map_or(1.0, |a| a.sky_light));
    let terms = OpenhlFogVolumeTerms {
        ambient: vol.map_or(Vec3::ZERO, |v| Vec3::from(v.ambient) * gain) + sky,
        emissive: Vec3::ZERO,
        near_fade: vol.map_or(Vec2::ZERO, |v| Vec2::from(v.near_m)),
        // Forest-mood (2026-10-16, additive): the ground-fog cards keep stock Bevy's march
        // (uniform steps, own extinction); the froxel terms are the camera box's.
        ..Default::default()
    };
    let g_phase = vol.map_or(0.2, |v| v.g);
    let mut shown = 0;
    for (e, f, _, gf, t, fv) in &mut boxes {
        let want = near.iter().any(|n| n.1 == e);
        if !want {
            if fv.is_some() {
                commands.entity(e).try_remove::<(FogVolume, OpenhlGroundFog, OpenhlFogVolumeTerms)>();
            }
            continue;
        }
        shown += 1;
        let p = params(&f.r, &f.g, f.sphere, f.map_x, &frame);
        let want_gf = OpenhlGroundFog { local_from_world: f.g.local_from_world, params: p };
        match (gf, t, fv) {
            (Some(mut gf), Some(mut t), Some(mut fv)) => {
                if *gf != want_gf {
                    *gf = want_gf;
                }
                if *t != terms {
                    *t = terms;
                }
                if fv.scattering_asymmetry != g_phase {
                    fv.scattering_asymmetry = g_phase;
                }
            }
            _ => {
                commands.entity(e).try_insert((
                    FogVolume { density_factor: 1.0, absorption: 0.0, scattering: 1.0, scattering_asymmetry: g_phase, density_texture: data.noise.clone(), ..default() },
                    want_gf,
                    terms,
                ));
            }
        }
    }
    let now = time.elapsed_secs();
    if now >= data.log_at && data.adopted > 0 {
        data.log_at = now + 10.0;
        info!("groundfog: {} boxes adopted ({} matched to placements), {shown} drawn (cap {}), TOD {:.2} at {hours:.1} h, weather {:.2}, gain {:.2}, reach {max_distance_m:.0} m{}", data.adopted, data.matched, max_visible(), frame.tod, frame.weather, self::gain(), match debug_mode() { 1 => " | OPENHL_GROUNDFOG_DEBUG solid magenta ON", 2 => " | OPENHL_GROUNDFOG_DEBUG=2 magenta hulls ON", 3 => " | OPENHL_GROUNDFOG_DEBUG=3 constant magenta raymarch ON", 4 => " | OPENHL_GROUNDFOG_DEBUG=4 ray-bound view ON (R back face found, G ray length /20 m, B scene depth in front of the hull)", _ => "" });
        // Per drawn box: where it sits against the camera and its noise-free floor density.
        for (_, f, ..) in boxes.iter().filter(|b| near.iter().any(|n| n.1 == b.0)) {
            let half_y = f.g.half_height_m;
            info!(
                "groundfog:   box at ({:.1}, {:.1}, {:.1}) d {:.0} m, y {:.1}..{:.1} (camera y {:.1}), size {:.0}x{:.0}x{:.0} m, opacity {:.2} haze {:.2}, floor haze {:.4}/m",
                f.g.center.x,
                f.g.center.y,
                f.g.center.z,
                f.g.center.distance(cam),
                f.g.center.y - half_y,
                f.g.center.y + half_y,
                cam.y,
                f.g.bounds_cm.x * 0.01,
                f.g.bounds_cm.z * 0.01,
                f.g.bounds_cm.y * 0.01,
                f.r.s("opacity amount"),
                f.r.s("haze amount"),
                floor_haze_per_m(&f.r, frame.tod.max(frame.weather))
            );
            // R02: the shader's terms on the CPU (noise 0.6 / 0.0): the camera's centre ray, and a
            // standing player's view (a level ray 1.6 m above the box floor through its pivot).
            let p = params(&f.r, &f.g, f.sphere, f.map_x, &frame);
            let lfw = &f.g.local_from_world;
            // The CPU march is not clipped to the hull (its mask goes positive again outside the box): keep
            // it to the pre-RC33 60 m so the diagnostic stays the box's, not the 500 m froxel reach.
            let diag_m = max_distance_m.min(60.0);
            let (tc, ac) = march(&p, lfw, cam, cam_fwd, diag_m, cam, 0.6);
            let (tc0, _) = march(&p, lfw, cam, cam_fwd, diag_m, cam, 0.0);
            let flat = Vec3::new(cam_fwd.x, 0.0, cam_fwd.z).normalize_or(Vec3::X);
            let eye = Vec3::new(f.g.center.x, f.g.center.y - half_y + 1.6, f.g.center.z) - flat * f.g.max_half_extent_m;
            let (tp, ap) = march(&p, lfw, eye, flat, (2.0 * f.g.max_half_extent_m).min(diag_m), eye, 0.6);
            let mid = cpu_ground_fog(&p, lfw, eye + flat * f.g.max_half_extent_m, eye, f.g.max_half_extent_m, 0.6);
            let pivot_off = f.g.pivot - f.g.center;
            let lp_mid = lfw.transform_point3(eye + flat * f.g.max_half_extent_m);
            info!(
                "groundfog:     frame: pivot - centre ({:.2}, {:.2}, {:.2}) m; local pos at the ray middle ({:.0}, {:.0}, {:.0}) cm (inside = within +-50)",
                pivot_off.x, pivot_off.y, pivot_off.z, lp_mid.x, lp_mid.y, lp_mid.z
            );
            info!(
                "groundfog:     terms: camera ray tau {tc:.3} (noise off {tc0:.3}) albedo {ac:.2} | standing ray 1.6 m up tau {tp:.3} albedo {ap:.2}; at its middle ext {:.4} m2 {:.4} m36 {:.4} mask {:.2} ramp {:.2} fade {:.2} fit11 {:.2} zr {:.2} albedo {:.2}; fog distance {max_distance_m:.0} m",
                mid.extinction, mid.m2, mid.m36, mid.mask, mid.ramp, mid.fade, mid.fit11, mid.zr, mid.albedo
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn card(vars: &[(&str, PpVal)]) -> Card {
        Card { class: "BP_GroundFog_C".into(), level: "l".into(), name: "n".into(), pos_ue: [0.0; 3], vars: vars.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect::<BTreeMap<_, _>>() }
    }

    #[test]
    fn construction_script_preset_and_manual() {
        // Preset 9 (kit CDO): FogDensity 0.1, MainNoiseSoftness 0.75, MinimumFogDensity 1.
        let c = card(&[
            ("Fog Preset", PpVal::S("E_GroundFog::NewEnumerator9".into())),
            ("Fog Density Multiplier", PpVal::F(0.5)),
            ("Fog Type Presets[E_GroundFog::NewEnumerator9].FogDensity", PpVal::F(0.1)),
            ("Fog Type Presets[E_GroundFog::NewEnumerator9].MainNoiseSoftness", PpVal::F(0.75)),
            ("Min Density", PpVal::F(1.0)),
        ]);
        let r = resolve(Some(&c), None);
        assert!((r.s("opacity amount") - 0.05).abs() < 1e-6);
        assert!((r.s("haze amount") - 0.05).abs() < 1e-6);
        assert!((r.s("noise offset") + 0.125).abs() < 1e-6);
        assert_eq!(r.s("base fog density"), 1.0);
        // Missing fields: STR defaults (MainNoiseDensity 2.5, ShadowHeight 0.5 → Remap color Min 0.5).
        assert_eq!(r.s("noise density"), 2.5);
        assert_eq!(r.s("remap color min"), 0.5);
        // Manual settings win over the preset.
        let m = card(&[("Use Manual Settings", PpVal::F(1.0)), ("Maunal Settings.FogDensity", PpVal::F(2.0)), ("Fog Type Presets[E_GroundFog::NewEnumerator0].FogDensity", PpVal::F(9.0))]);
        assert_eq!(resolve(Some(&m), None).s("opacity amount"), 2.0);
        // Untouched MI / master parameters stay.
        assert_eq!(r.s("distant camera range"), 80000.0);
    }

    /// rc171: a separate world's box is matched against that world's own placements, never the Overland's; until they
    /// are read it waits. An Overland dir keeps the Overland's.
    #[test]
    fn a_dungeon_box_never_takes_an_overland_placement() {
        let mut data = Data { cards: vec![card(&[("Min Density", PpVal::F(2.0))])], ..default() };
        let overland = Path::new(r"C:\cache\b\rt\world");
        assert!(matches!(data.cards_for(overland), Some(None)));
        assert!(data.world.is_none(), "no extraction for the Overland");
        let dungeon = Path::new(r"C:\cache\b\rt\worlds\Cav_Dungeon_06");
        // Pretend this world's extraction already finished (with no placements).
        let slot: WorldCards = std::sync::Arc::new(std::sync::Mutex::new(Some(vec![])));
        data.world = Some((dungeon.to_path_buf(), slot.clone()));
        let own = data.cards_for(dungeon).expect("read").expect("its own placements");
        let b = HlFogBox { material: "MI_VolFog_3D_Cube".into(), mesh_to_world: bevy::math::Affine3A::from_scale(Vec3::splat(100.0)), local_center: Vec3::ZERO, local_half: Vec3::splat(0.5) };
        assert!(card_for(&data.cards, Vec3::ZERO, &b).is_some(), "the Overland bank sits inside the dungeon's box");
        assert!(card_for(&own, Vec3::ZERO, &b).is_none());
        *slot.lock().unwrap() = None;
        assert!(data.cards_for(dungeon).is_none(), "still reading: wait");
    }

    #[test]
    fn bp_field_names_lose_their_guid() {
        assert_eq!(crate::render::fogcards::bp_field_name("FogDensity_13_9F572E574294C113AB09E1AA793A27A6"), "FogDensity");
        assert_eq!(crate::render::fogcards::bp_field_name("Fog_Density"), "Fog_Density");
    }

    #[test]
    fn noise_image_round_trips() {
        let mut b = vec![];
        for v in [2u32, 2, 2] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend(std::iter::repeat_n(7u8, 32));
        let img = noise_image(&b).expect("image");
        assert_eq!(img.texture_descriptor.dimension, TextureDimension::D3);
        assert!(noise_image(&b[..20]).is_none());
    }

    #[test]
    fn geometry_maps_the_unit_cube_to_ue_local() {
        // A 100 cm cube (±0.5 m), scaled ×4 and moved: its world corner is UE-local (50, 50, 50).
        let aff = bevy::math::Affine3A::from_scale_rotation_translation(Vec3::splat(4.0), Quat::IDENTITY, Vec3::new(10.0, 2.0, -3.0));
        let b = HlFogBox { material: "MI_VolFog_3D_Cube".into(), mesh_to_world: aff, local_center: Vec3::ZERO, local_half: Vec3::splat(0.5) };
        let g = Geometry::of(&b);
        let l = g.local_from_world.transform_point3(aff.transform_point3(Vec3::new(0.5, 0.25, -0.5)));
        assert!((l - Vec3::new(50.0, -50.0, 25.0)).length() < 1e-3, "{l}");
        assert!((g.bounds_cm - Vec3::splat(400.0)).length() < 1e-3);
        assert_eq!(g.max_half_extent_m, 2.0);
    }

    /// B0001 / world-init: both systems, with a tier-spawned box and a camera, over two frames.
    #[test]
    fn sky_ambient_is_half_the_sky_radiance() {
        use std::f32::consts::PI;
        assert_eq!(super::sky_ambient(None, 1.0), Vec3::ZERO);
        assert_eq!(super::sky_ambient(Some(0.0), 1.0), Vec3::ZERO);
        // Uniform sky L: E = πL, in-scatter L/2.
        let l = 1000.0;
        let a = super::sky_ambient(Some(PI * l), 1.0);
        let want = super::SKY_TINT * (l * 0.5) * crate::world::light_units::EXPOSURE_GAIN;
        assert!((a - want).abs().max_element() < 1e-3 * want.max_element(), "{a} {want}");
        // The area's SkyLight ratio scales it.
        assert!((super::sky_ambient(Some(PI * l), 0.5) - want * 0.5).abs().max_element() < 1e-3 * want.max_element());
    }

    /// RC33: HL's weather term in the density gate (HN_AV `BP_GroundFog_C_0`: Min Density 0.6).
    #[test]
    fn weather_term_raises_the_gate() {
        // Clear 09:00 (TOD 0.13 at 08:40, 0 after 10:00): the card's minimum holds it at 0.6.
        assert_eq!(super::gate(0.6, 0.0, 0.0), 0.6);
        // Misty (HL plateau ≈ 0.81) lifts it ×1.35; a TOD-only card (min 0) shows by day in mist.
        let misty = crate::weather::surface_fog_intensity(shared::weather::WeatherKind::Misty);
        assert!((misty - 0.811).abs() < 2e-3, "{misty}");
        assert!((super::gate(0.6, 0.0, misty) - misty).abs() < 1e-6 && super::gate(0.0, 0.0, misty) == misty);
        assert_eq!(super::gate(0.0, 0.0, crate::weather::surface_fog_intensity(shared::weather::WeatherKind::LightRain)), 0.1);
        assert_eq!(super::gate(0.6, 0.0, crate::weather::surface_fog_intensity(shared::weather::WeatherKind::Overcast)), 0.6);
    }

    /// The CPU port at a box's floor, seen from 30 m: haze only (noise 0), full TOD.
    #[test]
    fn cpu_port_floor_haze() {
        let b = HlFogBox { material: "m".into(), mesh_to_world: bevy::math::Affine3A::from_scale(Vec3::new(40.0, 6.0, 40.0)), local_center: Vec3::ZERO, local_half: Vec3::splat(0.5) };
        let g = Geometry::of(&b);
        let r = resolve(None, None);
        let f = Frame { origin_ue: Vec3::ZERO, player_ue: to_ue(Vec3::new(0.0, -2.9, 0.0), Vec3::ZERO), tod: 1.0, weather: 0.0, max_distance_m: 60.0 };
        let p = params(&r, &g, false, false, &f);
        let cam = Vec3::new(-30.0, -1.4, 0.0);
        let s = cpu_ground_fog(&p, &g.local_from_world, Vec3::new(0.0, -2.9, 0.0), cam, 30.0, 0.0);
        assert!((s.zr - 0.98).abs() < 0.02, "{s:?}");
        assert!(s.mask > 0.9 && s.ramp == 1.0 && s.fade == 1.0, "{s:?}");
        assert!(s.extinction > 0.0 && s.m36 > 0.0, "{s:?}");
        let (tau, _) = march(&p, &g.local_from_world, cam, Vec3::X, 60.0, cam, 0.0);
        assert!(tau > 0.0);
    }

    #[test]
    fn systems_initialise_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(bevy::asset::AssetPlugin::default()).init_asset::<Image>().init_resource::<Data>().add_systems(Update, (late_load, adopt, update).chain());
        app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::default()));
        app.world_mut().spawn((
            HlFogBox { material: "MI_VolFog_3D_Cube".into(), mesh_to_world: bevy::math::Affine3A::IDENTITY, local_center: Vec3::ZERO, local_half: Vec3::splat(0.5) },
            Transform::default(),
            Visibility::default(),
            InheritedVisibility::VISIBLE,
        ));
        app.update();
        app.update();
        let n = app.world_mut().query::<&GroundFog>().iter(app.world()).count();
        assert_eq!(n, 1);
        // No noise volume loaded: nothing is drawn.
        assert_eq!(app.world_mut().query::<&FogVolume>().iter(app.world()).count(), 0);
    }
}
