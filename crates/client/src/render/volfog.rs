//! Volumetric fog inside the castle: HL's light shafts (docs/design/render-fidelity-plan.md item 11).
//!
//! HL runs UE volumetric fog everywhere at High: `r.VolumetricFog=1`, WB grid 64 × 64 × 128, the
//! height fog's volumetric scattering with g 0.2 and albedo 1. Outdoors our atmosphere already
//! carries the height fog (render/sky.rs). Indoors, where HL's fog shows as sunbeams through the
//! windows (the Great Hall, the Clock Tower), we had nothing.
//!
//! This adds Bevy's volumetric fog in interiors only:
//! - one fog box (60 × 30 × 60 m, about UE's volumetric-fog range) following the camera;
//! - its density eases in over a second when the area context is Interior / DeepInterior, and out
//!   when leaving;
//! - the sun (and moon) cast volumetric light through their cascades, so shafts follow the windows;
//! - TAA presets only (the raymarch is jittered); 32 steps on High, 48 on Ultra.
//!
//! `OPENHL_VOLFOG=0` = off; `OPENHL_VOLFOG_DENSITY=<x>` scales the density (A/B, calibration).

use bevy::{
    light::{FogVolume, VolumetricFog, VolumetricLight},
    prelude::*,
};

use super::{Aa, Quality, RenderSettings};

/// Interior fog density (Bevy `density_factor`), tuned to read as HL's faint interior dust.
const DENSITY: f32 = 0.015;
/// HL's volumetric fog phase g (`VolumetricFogScatteringDistribution` 0.2).
const ASYMMETRY: f32 = 0.2;
const BOX_M: Vec3 = Vec3::new(60.0, 30.0, 60.0);

pub struct VolFogPlugin;

impl Plugin for VolFogPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("OPENHL_VOLFOG").is_ok_and(|v| v == "0") {
            return;
        }
        app.add_systems(PostUpdate, (cameras, follow).before(bevy::transform::TransformSystems::Propagate));
        app.add_systems(Update, log_inscatter);
        if fixture_scatter() {
            app.add_systems(Update, assign_fixture_scatter);
        }
    }
}

/// A point / spot light's HL `VolumetricScatteringIntensity` (0 = never lights the fog).
#[derive(Component, Clone, Copy, Debug)]
pub struct LightScatter(pub f32);

/// Fixtures lighting the fog (WP-H step 2): the nearest [`MAX_SCATTER_LIGHTS`] lit point / spot
/// lights with scattering ≥ 1 within [`SCATTER_RANGE_M`] get `VolumetricLight`, so candle and
/// brazier glow shows in the interior fog (HL lights every fixture into its froxel grid; Bevy
/// raymarches per light, hence the cap). HL's per-light factor (3, 20 on the braziers) goes in
/// through the vendored `VolumetricLightScale`; Bevy's fog normally needs a shadow-mapped light,
/// the vendored patch lifts that. `OPENHL_FIXTURE_SCATTER=0` = off.
fn fixture_scatter() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FIXTURE_SCATTER").map_or(true, |v| v != "0"))
}

const MAX_SCATTER_LIGHTS: usize = 16;
const SCATTER_RANGE_M: f32 = 40.0;

/// Whether HL's volumetric fog box also runs outdoors in regions whose fog takes its colour off
/// the sky (`OPENHL_REGIONAL_VOLFOG`, default on).
fn regional_fog() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_REGIONAL_VOLFOG").map_or(true, |v| v != "0"))
}

/// Whether the box runs over the whole Overland (HL: `r.VolumetricFog=1` everywhere, the Overland
/// rig's `bVolumetricFog` on, 500 m): the sun's shafts and depth haze outside the mood areas too
/// (forest-mood 2026-10-16; in-scatter only, the medium keeps the extinction).
/// `OPENHL_OVERLAND_VOLFOG=0` = the regional areas only (RC32-RC43).
fn overland_fog() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_OVERLAND_VOLFOG").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// `OPENHL_VOLFOG_STEPS=<n>`: the march's step count (default 32 on High, 48 on Ultra, 24 on Medium).
fn step_count(quality: Quality) -> u32 {
    static V: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let env = *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_STEPS").ok().and_then(|v| v.trim().parse::<u32>().ok()).map(|n| n.clamp(4, 128)));
    env.unwrap_or(match quality {
        Quality::Ultra => 48,
        Quality::High => 32,
        _ => 24,
    })
}

/// `OPENHL_VOLFOG_MEDIUM=1`: the Medium preset (SMAA, no TAA) gets the fog box too, at 24 steps
/// without jitter (no temporal smoothing: banding instead of noise). Default off.
fn medium_fog() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_MEDIUM").is_ok_and(|v| v.trim() == "1"))
}

#[allow(clippy::type_complexity)]
fn assign_fixture_scatter(
    mut commands: Commands,
    time: Res<Time>,
    mut next: Local<f32>,
    cams: Query<&GlobalTransform, (With<Camera3d>, With<VolumetricFog>)>,
    mut lights: Query<(Entity, &GlobalTransform, &LightScatter, &InheritedVisibility, Option<&mut PointLight>, Option<&mut SpotLight>, Has<VolumetricLight>)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else {
        for (e, .., has) in &lights {
            if has {
                commands.entity(e).try_remove::<(VolumetricLight, bevy::light::VolumetricLightScale)>();
            }
        }
        return;
    };
    let mut near: Vec<(f32, Entity)> = lights
        .iter()
        .filter(|(_, _, s, vis, p, sp, _)| {
            let lit = p.as_ref().map_or(0.0, |p| p.intensity) + sp.as_ref().map_or(0.0, |s| s.intensity) > 0.0;
            s.0 >= 1.0 && vis.get() && lit
        })
        .map(|(e, t, ..)| (t.translation().distance(cam), e))
        .filter(|(d, _)| *d <= SCATTER_RANGE_M)
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    near.truncate(MAX_SCATTER_LIGHTS);
    for (e, _, s, _, p, sp, has) in &mut lights {
        let want = near.iter().any(|n| n.1 == e);
        if want && !has {
            commands.entity(e).try_insert((VolumetricLight, bevy::light::VolumetricLightScale(s.0.min(31.875))));
            // Interiors pass: re-extract with the light too (the scale is read at extraction and
            // is not in Bevy's change filter), as the removal below does.
            if let Some(mut p) = p {
                p.set_changed();
            }
            if let Some(mut sp) = sp {
                sp.set_changed();
            }
        } else if !want && has {
            commands.entity(e).try_remove::<(VolumetricLight, bevy::light::VolumetricLightScale)>();
            // Bevy re-extracts a light only on a change it watches (not on this removal).
            if let Some(mut p) = p {
                p.set_changed();
            }
            if let Some(mut sp) = sp {
                sp.set_changed();
            }
        }
    }
}

#[derive(Component)]
struct InteriorFog;

/// HL's level fog boxes (`MM_VolFog_3D`, e.g. the 11 over Hogsmeade's high street) as Bevy fog
/// volumes: `OPENHL_VOLFOG=0` or `OPENHL_VOLFOG_BOXES=0` turns them off (they stay hidden).
pub fn fog_boxes() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_VOLFOG").is_ok_and(|v| v == "0") && !std::env::var("OPENHL_VOLFOG_BOXES").is_ok_and(|v| v == "0"))
}

/// The fog of one HL volume-fog box. `MI_VolFog_3D_Cube`: Opacity Amount 0.124 with a noise
/// remap, read as a thin, slightly denser-than-interior bank.
pub fn hl_fog_volume() -> FogVolume {
    FogVolume { density_factor: 0.04 * density_scale(), absorption: 0.05, scattering: 0.5, scattering_asymmetry: ASYMMETRY, ..default() }
}

fn density_scale() -> f32 {
    std::env::var("OPENHL_VOLFOG_DENSITY").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0f32).max(0.0)
}

/// Volumetric fog on the window TAA camera(s), volumetric light on the sun / moon. Bevy draws one
/// raymarch pass per (camera, fog volume): image-target cameras (map, thumbnails, previews) get
/// none, as HL renders its volumetric fog for the scene view only.
fn cameras(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    cams: Query<(Entity, Has<VolumetricFog>, Option<&bevy::camera::RenderTarget>), With<Camera3d>>,
    suns: Query<Entity, (With<DirectionalLight>, Without<VolumetricLight>)>,
) {
    let p = settings.quality.preset();
    let taa = p.aa == Aa::Taa;
    // Medium (SMAA) opts in with `OPENHL_VOLFOG_MEDIUM=1`: no jitter (nothing accumulates it).
    let medium = settings.quality == Quality::Medium && medium_fog();
    let run = taa || medium;
    for (e, has, target) in &cams {
        let on = run && (target.is_none_or(|t| matches!(t, bevy::camera::RenderTarget::Window(_))) || crate::cine::is_capture_target(target));
        if on && (!has || settings.is_changed()) {
            let steps = step_count(settings.quality);
            commands.entity(e).try_insert(VolumetricFog { ambient_intensity: 0.0, jitter: if taa { 0.5 } else { 0.0 }, step_count: steps, ..default() });
        } else if !on && has {
            commands.entity(e).try_remove::<VolumetricFog>();
        }
    }
    if run {
        for s in &suns {
            commands.entity(s).try_insert(VolumetricLight);
        }
    }
}

/// `VolumetricFogEmissive` (UE) → per-metre emissive. Units [I, atmos v6]: HL's shaders write `GlobalEmissive` into the froxel grid raw
/// (`VolumetricFog.usf` MaterialSetupCS) while material emissive is scaled per m → per cm
/// (`VolumetricFogVoxelization.usf` UnitScale 1/100); the C++ scale for `VolumetricFogEmissive`
/// isn't readable. Read as per cm (×100 per m) it alone meters Sealed Door at EV100 ~9 (atmos-2b:
/// 0.02 over 10–60 m = 20–120 UE nits), yet HL's own RenderSettingsVolumes clamp exactly the rooms
/// that carry it (Sealed Door, Slytherin dungeon, Library storage) to AutoExposureMaxBrightness
/// EV100 1, which would blow them white. Per metre (0.2–1.2 nits) matches the designers' clamp.
pub const EMISSIVE_PER_M: f32 = 1.0;

/// `OPENHL_VOLFOG_LEGACY_BOX=1`: the RC32-RC43 box (60 × 30 × 60 m at most, uniform steps, the sun
/// dark outside its cascades, Bevy's bounding-radius light self-shadowing, the fog's extinction
/// also applied outdoors). Default off: UE 4.27's froxel-grid behaviour (`ue_froxel_terms`).
fn legacy_box() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_LEGACY_BOX").is_ok_and(|v| v.trim() == "1"))
}

/// `OPENHL_VOLFOG_REACH_M=<m>`: caps the box's reach below HL's `VolumetricFogDistance` (500 m
/// by default; a room's own value, e.g. Potions 35 m, still wins when shorter).
fn reach_cap_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_REACH_M").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(f32::INFINITY, |m| m.max(1.0)))
}

/// `OPENHL_VOLFOG_DEPTH_SCALE=<s>`: UE's `r.VolumetricFog.DepthDistributionScale` for the march
/// (default 32, UE 4.27's; `0` = uniform steps).
fn depth_scale() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_DEPTH_SCALE").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(UE_DEPTH_DISTRIBUTION_SCALE, |s| s.max(0.0)))
}

/// UE 4.27 `GVolumetricFogDepthDistributionScale` (VolumetricFog.cpp).
pub const UE_DEPTH_DISTRIBUTION_SCALE: f32 = 32.0;

/// `OPENHL_VOLFOG_EXTINCTION=1`: the box also extinguishes the background outdoors (stock). Default:
/// outdoors the atmosphere medium (and the area's own-colour height fog) already carry the same
/// fog's extinction, so the box adds in-scatter only; indoors, where the medium is off, the box
/// owns it (`extinction_share` 1).
fn outdoor_extinction() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_EXTINCTION").is_ok_and(|v| v.trim() == "1"))
}

/// `OPENHL_VOLFOG_SUN_OUTSIDE=0`: a march sample beyond the sun's cascades is dark (stock Bevy);
/// default lit, as UE ("treat as unshadowed if the voxel is outside of the shadow map").
fn sun_outside_lit() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_VOLFOG_SUN_OUTSIDE").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_VOLFOG_SELF_SHADOW=1`: Bevy's `exp(−σ · bounding radius)` dimming of the light reaching a
/// sample (stock); default off, as UE's froxel fog.
fn light_self_shadow() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_SELF_SHADOW").is_ok_and(|v| v.trim() == "1"))
}

/// The box's half-extent (m) for HL's `VolumetricFogDistance`: the full distance (a cube the camera
/// is always inside, so the hull is a full-screen quad and the ray ends at the scene depth or at
/// the distance), the legacy 30 × 15 × 30 m with [`legacy_box`].
pub fn box_half_m(distance_m: f32, legacy: bool, cap_m: f32) -> Vec3 {
    if legacy {
        let h = distance_m.clamp(1.0, BOX_M.x * 0.5);
        Vec3::new(h, h.min(BOX_M.y * 0.5), h)
    } else {
        Vec3::splat(distance_m.min(cap_m).max(1.0))
    }
}

/// HL's volumetric fog at the camera ([`crate::render::ppv::areafog::VolFogTerms`]) as the box's
/// Bevy terms: extinction = density (absorption + scattering = 1), scattering = the albedo's
/// luminance with its chroma in `fog_color`, HL's g, the box reaching `VolumetricFogDistance`
/// ([`box_half_m`]), and the vendored terms in Bevy light units (UE × `EXPOSURE_GAIN`; emissive ×
/// [`EMISSIVE_PER_M`]): ambient / emissive / near fade, HL's directional in-scatter and density
/// noise (offset = the wind's accumulated drift, UE cm), and UE's march terms (`ue_froxel_terms`).
/// `outdoors`: the atmosphere medium carries the fog's extinction, the box adds in-scatter only.
pub fn hl_box(t: &crate::render::ppv::areafog::VolFogTerms, outdoors: bool, noise_offset_cm: Vec3) -> (FogVolume, Vec3, bevy::light::OpenhlFogVolumeTerms) {
    let gain = crate::world::light_units::EXPOSURE_GAIN;
    let a = Vec3::from(t.albedo).clamp(Vec3::ZERO, Vec3::ONE);
    let sc = (0.2126 * a.x + 0.7152 * a.y + 0.0722 * a.z).clamp(1e-3, 1.0);
    let fog = FogVolume {
        density_factor: t.extinction_m,
        absorption: 1.0 - sc,
        scattering: sc,
        scattering_asymmetry: t.g,
        fog_color: Color::linear_rgb(a.x / sc, a.y / sc, a.z / sc),
        ..default()
    };
    let legacy = legacy_box();
    let size = 2.0 * box_half_m(t.distance_m, legacy, reach_cap_m());
    let march = if legacy { LegacyMarch } else { ue_froxel_terms(outdoors && !outdoor_extinction(), depth_scale(), sun_outside_lit(), !light_self_shadow()) };
    let noise_on = t.noise_tiling_cm > 0.0 && (t.noise_min_max[0] != 1.0 || t.noise_min_max[1] != 1.0);
    let terms = bevy::light::OpenhlFogVolumeTerms {
        ambient: Vec3::from(t.ambient) * gain,
        emissive: Vec3::from(t.emissive) * EMISSIVE_PER_M * gain,
        near_fade: Vec2::from(t.near_m),
        depth_scale: march.depth_scale,
        extinction_share: march.extinction_share,
        sun_outside_cascades_lit: march.sun_outside_cascades_lit,
        no_light_self_shadow: march.no_light_self_shadow,
        dir_inscatter: Vec3::from(t.dir_inscatter) * gain,
        noise: Vec4::new(t.noise_min_max[0], t.noise_min_max[1], t.noise_tiling_cm, noise_on as u8 as f32),
        noise_offset: if noise_on { noise_offset_cm } else { Vec3::ZERO },
        // HL's StepMin / StepMax defaults are not in the data: the raw 0..1 noise [I].
        noise_step: Vec2::new(0.0, 1.0),
        march_floor_m: if legacy { 0.0 } else { march_floor_m() },
    };
    (fog, size, terms)
}

/// `OPENHL_VOLFOG_FLOOR_M=<m>`: the march's slices are spread over each pixel's ray to the scene,
/// floored at this distance (default 60 m, the RC43 box) and capped at the hull. Run 3 (the Great
/// Hall) showed the 500 m distribution leaving ~8 of 32 steps inside a 30 m room (0.5 ms, 4 m
/// steps); UE's 128 slices resolve that, 32 do not. `0` = each pixel's own ray.
fn march_floor_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOLFOG_FLOOR_M").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(60.0, |m| m.max(0.0)))
}

/// UE's march terms for the vendored shader (`bevy_light::OpenhlFogVolumeTerms`), as a struct so the
/// legacy and UE paths read side by side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarchTerms {
    pub depth_scale: f32,
    pub extinction_share: f32,
    pub sun_outside_cascades_lit: f32,
    pub no_light_self_shadow: f32,
}

/// Stock Bevy: uniform steps, full extinction, dark outside the cascades, self-shadowed light.
#[allow(non_upper_case_globals)]
pub const LegacyMarch: MarchTerms = MarchTerms { depth_scale: 0.0, extinction_share: 1.0, sun_outside_cascades_lit: 0.0, no_light_self_shadow: 0.0 };

/// UE 4.27's froxel-grid behaviour (kit `VolumetricFog.usf`, `ForwardShadowingCommon.ush`):
/// `in_scatter_only` = another medium carries the extinction (outdoors).
pub fn ue_froxel_terms(in_scatter_only: bool, depth_scale: f32, sun_outside_lit: bool, no_self_shadow: bool) -> MarchTerms {
    MarchTerms {
        depth_scale,
        extinction_share: if in_scatter_only { 0.0 } else { 1.0 },
        sun_outside_cascades_lit: sun_outside_lit as u8 as f32,
        no_light_self_shadow: no_self_shadow as u8 as f32,
    }
}

/// UE's `ComputeDepthFromZSlice` for slice `u` ∈ 0..1 of a grid reaching `far` m with a 9.5 cm
/// near offset (`GetVolumetricFogGridZParams`): the CPU twin of the shader's `openhl_ue_depth`.
pub fn ue_slice_depth(u: f32, far: f32, scale: f32) -> f32 {
    let n = 0.095f32;
    let f = far.max(n + 1e-3);
    let e = 2f32.powf(127.0 / scale);
    let o = (f - n * e) / (f - n);
    let b = (1.0 - o) / n;
    ((2f32.powf(u * 127.0 / scale) - o) / b).clamp(0.0, f) - n
}

/// The interior fog box: follows the camera, eases its density with the area context. With HL's
/// global lighting volumes (`render::ppv::areafog`) it carries their volumetric fog at the camera;
/// without them, the legacy constant interior dust.
#[allow(clippy::type_complexity)]
fn follow(
    mut commands: Commands,
    time: Res<Time>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    area_lighting: Option<Res<crate::render::ppv::areafog::AreaLighting>>,
    cams: Query<(&GlobalTransform, &Camera, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    mut fog: Query<(Entity, &mut Transform, &mut FogVolume, &mut Visibility, Option<&bevy::light::OpenhlFogVolumeTerms>), With<InteriorFog>>,
    mut noise_offset: Local<Vec3>,
    sky: Option<Res<crate::render::SkyState>>,
    weather: Option<Res<crate::render::postfx::Weather>>,
) {
    use crate::world::areas::AreaContext;
    // The world camera, not the HUD minimap's (`ppv::mood::world_camera`).
    let Some(cam) = crate::render::ppv::mood::world_camera(cams.iter().map(|(g, c, p)| (c.is_active, p, g.translation()))) else { return };
    let inside = areas.as_deref().is_some_and(|a| matches!(a.context, AreaContext::Interior | AreaContext::DeepInterior));
    // Regional mood (docs/design/regional-mood.md): HL runs its volumetric fog outdoors too. Where
    // a regional volume takes the fog's colour off the sky (the Forbidden Forest's
    // `HeightFogContribution` 0, `bVolumetricFog` on) the box runs outdoors as well, scaled by
    // the volume's blend weight (`regional_share_factor`), so the sun's shafts fall through the
    // canopy blockers and the murk is lit by the volume's own inscattering colour, not the sky's.
    // `OPENHL_REGIONAL_VOLFOG=0` = off.
    let share = (crate::render::ppv::mood::enabled() && regional_fog()).then(|| area_lighting.as_deref().and_then(|a| a.own_fog).map_or(0.0, |o| o.share)).unwrap_or(0.0);
    let regional_k = regional_share_factor(inside, share, regional_ramp());
    // Forest-mood: the Overland outside the mood areas runs HL's froxel fog too (the sun's shafts
    // and depth haze with the Overland's own density; `OPENHL_OVERLAND_VOLFOG=0` = the regional
    // areas only, as RC32-RC43). The in-scatter-only mode keeps the atmosphere medium as the one
    // extinction, so nothing washes out twice.
    let overland_k = if !inside && overland_fog() && crate::render::ppv::mood::enabled() { 1.0 } else { 0.0 };
    let outdoors = !inside;
    let inside = inside || regional_k > 0.0 || overland_k > 0.0;
    let hl = area_lighting.as_deref().and_then(|a| a.vol);
    // HL `AddWindVelocity`: the noise field drifts with the wind (UE cm/s, accumulated).
    if let Some(t) = &hl
        && t.noise_tiling_cm > 0.0
    {
        let w = Vec3::from(t.noise_wind_cm_s);
        *noise_offset += w * time.delta_secs();
        // Keep the offset bounded (the noise repeats every 1000 tilings in UE; a wrap is invisible).
        let wrap = t.noise_tiling_cm * 1000.0;
        *noise_offset = noise_offset.map(|x| x.rem_euclid(wrap.max(1.0)));
    }
    let Ok((e, mut tf, mut vol, mut vis, terms)) = fog.single_mut() else {
        commands.spawn((
            Name::new("interior volumetric fog"),
            InteriorFog,
            FogVolume { density_factor: 0.0, absorption: 0.05, scattering: 0.6, scattering_asymmetry: ASYMMETRY, ..default() },
            Transform::from_translation(cam).with_scale(BOX_M),
            Visibility::Hidden,
        ));
        return;
    };
    let target = match &hl {
        None => {
            if inside {
                DENSITY * density_scale()
            } else {
                0.0
            }
        }
        Some(t) => {
            let (want, size, want_terms) = hl_box(t, outdoors, *noise_offset);
            if (vol.absorption, vol.scattering, vol.scattering_asymmetry, vol.fog_color) != (want.absorption, want.scattering, want.scattering_asymmetry, want.fog_color) {
                vol.absorption = want.absorption;
                vol.scattering = want.scattering;
                vol.scattering_asymmetry = want.scattering_asymmetry;
                vol.fog_color = want.fog_color;
            }
            if tf.scale != size {
                tf.scale = size;
            }
            if terms != Some(&want_terms) {
                commands.entity(e).try_insert(want_terms);
            }
            // Interiors and the open Overland run the full blended density; the regional ramp
            // (RC33) thickens the forest's box with the volume weight only where the Overland box
            // is off (`OPENHL_OVERLAND_VOLFOG=0`).
            let k = if !outdoors || overland_k > 0.0 { 1.0 } else { regional_k };
            // RC45: outdoors the box follows the same time-of-day and weather fog ratios as the
            // atmosphere medium (HL's rig `C_HW_ExpHeightFog_FogDensity`: 0.05 by day, 0.0025 at
            // night), except the share a regional volume `Set`s (the forest's own density holds).
            let dn = if outdoors && daynight_fog() {
                let own = area_lighting.as_deref().and_then(|a| a.own_fog).map_or(0.0, |o| o.share);
                outdoor_fog_k(sky.as_deref().map_or(1.0, |s| s.fog), weather.as_deref().map_or(1.0, |w| w.fog_ratio), own)
            } else {
                1.0
            };
            if inside && t.on { want.density_factor * density_scale() * k * dn } else { 0.0 }
        }
    };
    if hl.is_none() && terms.is_some() {
        commands.entity(e).try_remove::<bevy::light::OpenhlFogVolumeTerms>();
    }
    let k = (time.delta_secs() * 1.5).min(1.0);
    let d = vol.density_factor + (target - vol.density_factor) * k;
    // HL's extinctions are ~1e-4 /m: relative steps there (the legacy constant keeps its own).
    let (step, floor) = if hl.is_some() { (1e-3 * target.max(vol.density_factor), 1e-3 * target.max(1e-8)) } else { (1e-6, 1e-5) };
    if (d - vol.density_factor).abs() > step {
        vol.density_factor = if d < floor { 0.0 } else { d };
    } else if hl.is_some() && vol.density_factor != target && (target - vol.density_factor).abs() <= step {
        vol.density_factor = target;
    }
    let want = if vol.density_factor > 0.0 { Visibility::Inherited } else { Visibility::Hidden };
    if *vis != want {
        *vis = want;
    }
    if tf.translation.distance_squared(cam) > 0.25 {
        tf.translation = cam;
    }
}

/// `OPENHL_VOLFOG_DAYNIGHT=0`: the outdoor box keeps its daytime density at night and in every
/// weather (RC44). Default on (RC45 night pass): it follows the medium's ratios.
fn daynight_fog() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_VOLFOG_DAYNIGHT").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// The outdoor box's density factor: the rig's time-of-day fog ratio (`SkyState::fog`, HL
/// `C_HW_ExpHeightFog_FogDensity` over its day value: 1 by day, 0.05 at night) × the weather's
/// (`postfx::Weather::fog_ratio`), on the Overland's share of the fog only. `own_share` is the share
/// a regional volume `Set`s itself (the Forbidden Forest's `FogDensity` 0.015 overrides the rig's
/// curve in HL, so it holds at night). RC44 left the box at its daytime density after dark: the
/// moon in-scattered through 500 m of day fog, a flat blue veil over every distant pixel.
pub fn outdoor_fog_k(sky_fog: f32, weather_fog: f32, own_share: f32) -> f32 {
    let curve = (sky_fog * weather_fog).clamp(0.0, 8.0);
    let s = own_share.clamp(0.0, 1.0);
    curve + (1.0 - curve) * s
}

/// `OPENHL_REGIONAL_VOLFOG_RAMP=0`: RC32's outdoor gate (the box switches on at an own-colour share
/// of ½ and eases in at 1.5/s) instead of HL's spatial ramp.
fn regional_ramp() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_REGIONAL_VOLFOG_RAMP").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// How much of the HL volume's volumetric fog the box carries: all of it in an interior region;
/// outdoors the regional volume's own-colour share, which is the volume's blend weight (RC33: HL's
/// fog density, `HeightFogContribution` and `bVolumetricFog` all follow the forest volume's
/// `1 − d / BlendRadius` ramp, so its froxel fog thickens over the 50 m instead of switching on
/// half-way). `ramp` off: RC32's step at ½.
pub fn regional_share_factor(interior: bool, share: f32, ramp: bool) -> f32 {
    if interior {
        1.0
    } else if ramp {
        share.clamp(0.0, 1.0)
    } else {
        (share >= 0.5) as u8 as f32
    }
}

/// In-scatter radiance of the homogeneous fog box over a path of `d` m (extinction `sigma` /m):
/// (ambient term, emissive term) in Bevy scene luminance (cd/m², pre-exposure), the box's own
/// terms as the vendored shader adds them: ambient × albedo × σ per metre and emissive per metre
/// inside the medium, both × transmittance.
pub fn inscatter_radiance(ambient_lum: f32, albedo_lum: f32, emissive_lum: f32, sigma: f32, d: f32) -> (f32, f32) {
    let filled = if sigma > 1e-9 { (1.0 - (-sigma * d).exp()) / sigma } else { d };
    (ambient_lum * albedo_lum * sigma * filled, emissive_lum * filled)
}

/// `volfog in-scatter:` every 10 s while the camera is in an interior region with HL's volume
/// terms (Sealed Door white-out, render-49 E): what each of the box's terms adds to the view at
/// 10 m and at the box's reach, in scene luminance and log2 (same scale as the `exposure:`
/// meter's log2 luminance), plus the gates that decide whether Bevy's medium keeps the outdoor
/// key (`camera_indoors` = interior region AND covered). Directional / local-light in-scatter
/// is GPU-only (shadowed); the line gives the light scale instead. Diagnostic only.
#[allow(clippy::too_many_arguments)]
fn log_inscatter(
    time: Res<Time<Real>>,
    area: Option<Res<crate::render::ppv::areafog::AreaLighting>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    fog: Query<&FogVolume, With<InteriorFog>>,
    mut next: Local<f32>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    let Some(t) = area.as_deref().and_then(|a| a.vol) else { return };
    let inside_area = areas.as_deref().is_some_and(|a| matches!(a.context, crate::world::areas::AreaContext::Interior | crate::world::areas::AreaContext::DeepInterior));
    // Also logged outdoors while a regional volume runs the box (the Forbidden Forest).
    if !inside_area && !fog.iter().any(|f| f.density_factor > 0.0) {
        return;
    }
    *next = now + 10.0;
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation());
    let covered = shelter.as_deref().is_some_and(|s| s.covered);
    let indoors = crate::render::rainocc::camera_indoors(ws.as_deref(), cam, shelter.as_deref());
    let (_, size, terms) = hl_box(&t, !inside_area, Vec3::ZERO);
    let sigma = fog.iter().next().map_or(0.0, |f| f.density_factor);
    let lum = |v: Vec3| 0.2126 * v.x + 0.7152 * v.y + 0.0722 * v.z;
    let albedo = lum(Vec3::from(t.albedo).clamp(Vec3::ZERO, Vec3::ONE));
    let reach = t.distance_m.min(size.x * 0.5).max(1.0);
    let at = |d: f32| inscatter_radiance(lum(terms.ambient), albedo, lum(terms.emissive), sigma, d);
    let (a10, e10) = at(10.0);
    let (ar, er) = at(reach);
    // The `exposure:` meter's log2 luminance is after the camera's base exposure
    // (1 / (1.2 × 2^DEFAULT_EV100)); its EV100 adds `sky::ue_ev100_offset`.
    let base = super::DEFAULT_EV100 + 1.2f32.log2();
    let off = super::sky::ue_ev100_offset();
    let l2 = |x: f32| x.max(1e-12).log2() - base;
    let a = area.as_deref().copied().unwrap_or_default();
    info!(
        "volfog in-scatter: camera indoors {indoors} (region interior {inside_area}, covered {covered}); medium fog x{:.2} applies only when not indoors; box sigma {sigma:.5}/m albedo {albedo:.2} reach {reach:.0} m; ambient {:.4} cd/m2 (meter log2 {:.2}) @10 m, {:.4} (log2 {:.2}, alone EV100 {:.1}) @reach; emissive {:.4} (log2 {:.2}) @10 m, {:.4} (log2 {:.2}, alone EV100 {:.1}) @reach; sun x{:.2} scatter {:.2}, moon x{:.2} scatter {:.2} (dir/local in-scatter: GPU only)",
        a.fog, a10, l2(a10), ar, l2(ar), l2(ar) + off, e10, l2(e10), er, l2(er), l2(er) + off, a.sun, a.sun_scatter, a.moon, a.moon_scatter
    );
}

#[cfg(test)]
mod inscatter_tests {
    use bevy::prelude::{Vec3, Vec4};

    #[test]
    fn regional_box_follows_the_volume_weight() {
        use super::regional_share_factor as k;
        // The forest's 50 m ramp: 25 m in → half the volume's fog (RC32: nothing until ½, then all).
        assert_eq!(k(false, 0.25, true), 0.25);
        assert_eq!(k(false, 0.25, false), 0.0);
        assert_eq!(k(false, 0.5, false), 1.0);
        assert_eq!(k(false, 1.0, true), 1.0);
        assert_eq!(k(false, 0.0, true), 0.0);
        // Interiors keep the whole box either way.
        assert_eq!(k(true, 0.0, true), 1.0);
    }

    /// Forest-mood: UE 4.27's froxel slice distribution (`GetVolumetricFogGridZParams`, S 32, 128
    /// slices) over a 500 m grid: slice 0 at the near offset, slice 32 at ~35 m, 64 at ~100 m, 127 at
    /// the far distance; the shader's `openhl_ue_depth` is the same function.
    #[test]
    fn ue_slice_distribution_matches_4_27() {
        use super::{UE_DEPTH_DISTRIBUTION_SCALE as S, ue_slice_depth as d};
        assert!(d(0.0, 500.0, S).abs() < 1e-3);
        assert!((d(1.0, 500.0, S) - (500.0 - 0.095)).abs() < 0.05, "{}", d(1.0, 500.0, S));
        let at = |slice: f32| d(slice / 127.0, 500.0, S);
        assert!((at(32.0) - 35.0).abs() < 2.0, "{}", at(32.0));
        assert!((at(64.0) - 103.0).abs() < 4.0, "{}", at(64.0));
        assert!((at(96.0) - 239.0).abs() < 6.0, "{}", at(96.0));
        // Monotonic, and the first 32-step segment is a few metres (not 500 / 32).
        let mut prev = -1.0;
        for i in 0..=32 {
            let x = d(i as f32 / 32.0, 500.0, S);
            assert!(x > prev, "{i}: {x} <= {prev}");
            prev = x;
        }
        assert!(d(1.0 / 32.0, 500.0, S) < 4.0 && d(1.0 / 32.0, 500.0, S) > 2.0, "{}", d(1.0 / 32.0, 500.0, S));
        // A room's 35 m distance keeps the same shape.
        assert!((d(1.0, 35.0, S) - (35.0 - 0.095)).abs() < 0.01);
    }

    #[test]
    fn box_reach_and_march_terms() {
        use super::{LegacyMarch, box_half_m, ue_froxel_terms};
        // HL's 500 m reach: a 500 m half cube; the legacy clamp 30 × 15 × 30 m; a room's 35 m as is.
        assert_eq!(box_half_m(500.0, false, f32::INFINITY), Vec3::splat(500.0));
        assert_eq!(box_half_m(500.0, true, f32::INFINITY), Vec3::new(30.0, 15.0, 30.0));
        assert_eq!(box_half_m(35.0, false, f32::INFINITY), Vec3::splat(35.0));
        assert_eq!(box_half_m(500.0, false, 120.0), Vec3::splat(120.0));
        // Outdoors: in-scatter only; indoors: the box owns the extinction. Stock terms are the legacy.
        let out = ue_froxel_terms(true, 32.0, true, true);
        assert_eq!((out.depth_scale, out.extinction_share, out.sun_outside_cascades_lit, out.no_light_self_shadow), (32.0, 0.0, 1.0, 1.0));
        let inn = ue_froxel_terms(false, 32.0, true, true);
        assert_eq!(inn.extinction_share, 1.0);
        assert_eq!((LegacyMarch.depth_scale, LegacyMarch.extinction_share, LegacyMarch.sun_outside_cascades_lit, LegacyMarch.no_light_self_shadow), (0.0, 1.0, 0.0, 0.0));
    }

    /// The forest's blended terms as the box carries them: HL's teal inscatter colour as the ambient
    /// term, the noise off (the forest sets none), the 500 m reach.
    #[test]
    fn forest_terms_reach_the_box() {
        let t = crate::render::ppv::areafog::VolFogTerms {
            on: true,
            extinction_m: 0.00049,
            albedo: [1.0; 3],
            g: 0.2,
            near_m: [0.0, 0.0],
            distance_m: 500.0,
            emissive: [0.0; 3],
            ambient: [0.120771, 0.149469, 0.155208],
            dir_inscatter: [0.0; 3],
            noise_min_max: [1.0, 1.0],
            noise_tiling_cm: 0.0,
            noise_wind_cm_s: [0.0; 3],
        };
        let (fog, size, terms) = super::hl_box(&t, true, Vec3::ZERO);
        assert!((fog.density_factor - 0.00049).abs() < 1e-7 && (fog.scattering - 1.0).abs() < 1e-6);
        assert_eq!(size, Vec3::splat(1000.0));
        assert_eq!(terms.noise.w, 0.0);
        assert!(terms.ambient.y > terms.ambient.x && terms.dir_inscatter == Vec3::ZERO);
        // A room that sets Potions' noise: on, with the tiling and the drift offset.
        let mut p = t;
        p.noise_min_max = [0.0, 1.0];
        p.noise_tiling_cm = 200.0;
        let (_, _, pt) = super::hl_box(&p, false, Vec3::new(5.0, 10.0, 20.0));
        assert_eq!(pt.noise, Vec4::new(0.0, 1.0, 200.0, 1.0));
        assert_eq!(pt.noise_offset, Vec3::new(5.0, 10.0, 20.0));
    }

    /// RC45 night: the Overland box thins with HL's night fog curve (0.0025 / 0.05), the forest's
    /// own `Set` density holds, the day is unchanged.
    #[test]
    fn outdoor_box_follows_the_night_fog_curve() {
        use super::outdoor_fog_k as k;
        assert_eq!(k(1.0, 1.0, 0.0), 1.0);
        assert!((k(0.05, 1.0, 0.0) - 0.05).abs() < 1e-6);
        assert_eq!(k(0.05, 1.0, 1.0), 1.0);
        assert!((k(0.05, 1.0, 0.5) - 0.525).abs() < 1e-6);
        // Misty weather thickens it by day, as the medium.
        assert!((k(1.0, 1.1, 0.0) - 1.1).abs() < 1e-6);
    }

    #[test]
    fn inscatter_matches_beer_integral() {
        // Thin medium: ambient ≈ A × albedo × σ d; emissive ≈ E × d.
        let (a, e) = super::inscatter_radiance(1.0, 0.5, 0.02, 0.001, 10.0);
        assert!((a - 0.5 * 0.001 * 10.0).abs() < 1e-4 && (e - 0.2).abs() < 1e-3, "{a} {e}");
        // Thick medium: ambient saturates at A × albedo.
        let (a, _) = super::inscatter_radiance(1.0, 0.5, 0.0, 10.0, 100.0);
        assert!((a - 0.5).abs() < 1e-4, "{a}");
    }

    /// `follow` initialises and runs in a World (no camera: a no-op).
    #[test]
    fn follow_initialises_in_world() {
        use bevy::prelude::*;
        let mut world = World::new();
        world.init_resource::<Time>();
        let id = world.register_system(super::follow);
        world.run_system(id).unwrap();
    }

    #[test]
    fn log_inscatter_initialises_in_world() {
        use bevy::prelude::*;
        let mut world = World::new();
        world.init_resource::<Time<Real>>();
        let id = world.register_system(super::log_inscatter);
        world.run_system(id).unwrap();
    }
}
