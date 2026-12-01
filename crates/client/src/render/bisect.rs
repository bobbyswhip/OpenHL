//! Dev-only dungeon light bisect (RC41 render-152 follow-up): `OPENHL_DUNGEON_BISECT=1`.
//!
//! The caves still metered about UE EV100 13.7 with the Overland GI hidden and the fallback ambient
//! at HL's probe level. On entering a separate world this runs a timed sequence in one session:
//! each step hides ONE category of light contributors (cards, custom materials, translucent
//! materials, emissive, water, local lights, the clear colour, probes / env map / ambient), then
//! all of them, then nothing again. At the end of each step it logs the pre-clamp meter, the
//! histogram (UE EV100 percentiles), the applied exposure, and takes a screenshot. The first step
//! also logs the brightest contributors near the camera (emissive materials by luminance, local
//! lights by illuminance at the camera with their lumens / range). Everything it touched is
//! restored after each step. Off by default; nothing here runs without the variable.
//! `OPENHL_DUNGEON_BISECT_STEP_S` = seconds per step (default 6), `OPENHL_DUNGEON_BISECT_DIR` =
//! screenshot folder (default `OPENHL_CAPTURE_DIR`, else the working directory).
//!
//! RC45 night pass: `OPENHL_OVERLAND_BISECT=1` runs [`OVERLAND_STEPS`] on the Overland as well,
//! once per camera teleport (a jump of more than [`TELEPORT_M`] in one frame starts the next
//! sequence `ov1`, `ov2`, ...). The auto exposure stays ON in every step (the night black level
//! is what the player sees after the meter): baseline, bloom off, bloom without Bevy's
//! low-frequency boost, the froxel fog box hidden, the own-colour `DistanceFog` cleared, probes /
//! env map / ambient off, film grain off, bloom + both fogs off, baseline again.
//! `OPENHL_OVERLAND_BISECT=day` runs [`OVERLAND_DAY_STEPS`] by day instead (the sun, probes, env map,
//! local lights, the mood cards, and the cards alone over the sky); `all` runs both, by the hour.

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::{
    light::{AtmosphereEnvironmentMapLight, GeneratedEnvironmentMapLight, IrradianceVolume},
    prelude::*,
};

use super::fogcards::FogCardMaterial;

/// One step's hidden category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cat {
    None,
    /// Fog sheets / godrays / sky cards (`FogCardMaterial`).
    Cards,
    /// Meshes drawn with any material other than `StandardMaterial` / `FogCardMaterial`
    /// (VFX instances, ground fog, water, decals, extended HL materials).
    Custom,
    /// `StandardMaterial`s with a blended / additive alpha mode.
    Translucent,
    /// `StandardMaterial` emissive (set to black).
    Emissive,
    /// Water surface chunks.
    Water,
    /// Point / spot lights (intensity 0).
    Lights,
    /// The camera's clear colour (black).
    Clear,
    /// Irradiance volumes, environment maps and the global ambient.
    Probes,
    /// Meshes whose glTF material is an HL sky card (`MI_SkyCard*`, scene-referred HDR backdrop).
    SkyCards,
    /// The camera's bloom (intensity 0).
    Bloom,
    /// Auto exposure pinned at 0 stops (`AutoExposure::range` 0..=0): a meter that moves with
    /// this step alone, the scene unchanged, is reading the exposed image.
    AePinned,
    /// The camera renders no layer (only the clear colour and full-screen passes remain).
    NoMeshes,
    /// The camera's environment map (diffuse + specular) and every reflection probe.
    EnvMap,
    /// Fog volumes (the interior volumetric box and any other `FogVolume`).
    Fog,
    /// The camera's `AutoExposure` component removed for the step (a fixed exposure at the camera's
    /// EV100 + the grading): the frame becomes a readable image of whatever sits far above HL's
    /// dungeon design, instead of a white field at the clamp. Not part of `All`.
    AeOff,
    /// TAA (and its jitter / mip bias) removed for the step: a non-finite HDR texel (f16 overflow)
    /// spreads through TAA's history; without it the frame shows the source alone. Not part of `All`.
    Taa,
    /// Meshes drawn with an opaque / alpha-masked `StandardMaterial` (props, sky cards, proxies).
    StdOpaque,
    /// The camera's bloom with Bevy's `low_frequency_boost` 0 (the additive mode's wide mips then
    /// weigh `intensity` each, as UE's intensity-scaled kernels).
    BloomLf,
    /// The world camera's `DistanceFog` (HL's own-colour height fog, `ppv::heightfog`) at alpha 0.
    DistFog,
    /// The camera's film grain (`FilmGrain`) at intensity / jitter 0.
    Grain,
    /// Every directional light (sun, moon) at illuminance 0.
    Sun,
    All,
}

impl Cat {
    fn name(self) -> &'static str {
        match self {
            Cat::None => "baseline",
            Cat::Cards => "cards",
            Cat::Custom => "custom-materials",
            Cat::Translucent => "translucent",
            Cat::Emissive => "emissive",
            Cat::Water => "water",
            Cat::Lights => "lights",
            Cat::Clear => "clear-colour",
            Cat::Probes => "probes-env-ambient",
            Cat::SkyCards => "sky-cards",
            Cat::Bloom => "bloom",
            Cat::AePinned => "ae-pinned-0",
            Cat::NoMeshes => "render-nothing",
            Cat::EnvMap => "envmap-reflections",
            Cat::Fog => "fog-volumes",
            Cat::AeOff => "ae-off",
            Cat::Taa => "no-taa",
            Cat::StdOpaque => "std-opaque",
            Cat::BloomLf => "bloom-no-lf-boost",
            Cat::DistFog => "own-colour-fog",
            Cat::Grain => "grain",
            Cat::Sun => "sun-moon",
            Cat::All => "all",
        }
    }
    fn hides(self, c: Cat) -> bool {
        self == c || (self == Cat::All && !matches!(c, Cat::None | Cat::AePinned | Cat::NoMeshes | Cat::AeOff | Cat::Taa | Cat::BloomLf))
    }
}

/// A step's categories (all applied together).
pub type Step = &'static [Cat];

/// The sequence (dungeon-render round 2026-10-16: the floor survived every single category, so every
/// step after the auto-exposure baseline runs with the auto exposure OFF, as a readable image):
/// baseline, the fixed-exposure view, then each category over it, all of them, baseline again.
/// A non-finite HDR texel (f16 overflow) is carried over the whole frame by TAA's history (its 3x3
/// variance clip keeps a NaN history for good) and by bloom's mip chain, so the source steps run with
/// both carriers off: whatever stays white there is the source itself.
pub const STEPS: &[Step] = &[
    &[Cat::None],
    &[Cat::AeOff],
    &[Cat::AeOff, Cat::Taa],
    &[Cat::AeOff, Cat::Bloom],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Lights],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Emissive],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Cards],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::SkyCards],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Custom],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::StdOpaque],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Translucent],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Probes],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::Fog],
    &[Cat::AeOff, Cat::Taa, Cat::Bloom, Cat::All],
    &[Cat::None],
];

/// The Overland night sequence (`OPENHL_OVERLAND_BISECT=1`): the auto exposure stays on.
pub const OVERLAND_STEPS: &[Step] = &[
    &[Cat::None],
    &[Cat::Bloom],
    &[Cat::BloomLf],
    &[Cat::Fog],
    &[Cat::DistFog],
    &[Cat::Probes],
    &[Cat::Grain],
    &[Cat::Bloom, Cat::Fog, Cat::DistFog],
    &[Cat::None],
];

/// The Overland day sequence (`OPENHL_OVERLAND_BISECT=day|all`): the sun, the probes, the env map,
/// the local lights, the mood cards, then the cards alone (every opaque StandardMaterial and every
/// custom material hidden: trees, terrain, buildings), auto exposure on.
pub const OVERLAND_DAY_STEPS: &[Step] = &[
    &[Cat::None],
    &[Cat::Sun],
    &[Cat::Probes],
    &[Cat::EnvMap],
    &[Cat::Lights],
    &[Cat::Cards],
    &[Cat::StdOpaque, Cat::Custom],
    &[Cat::None],
];

/// A camera jump (m, one frame) that starts the next Overland sequence.
pub const TELEPORT_M: f32 = 40.0;

/// Whether a step hides category `c`.
pub fn step_hides(step: Step, c: Cat) -> bool {
    step.iter().any(|s| s.hides(c))
}

/// A step's name for the log / screenshot (`ae-off+lights`).
pub fn step_name(step: Step) -> String {
    step.iter().map(|c| c.name()).collect::<Vec<_>>().join("+")
}

/// Seconds between the step's screenshot request and its restore (the shot is queued for a later frame).
const SHOT_SETTLE_S: f32 = 0.4;

/// Seconds after the world swap before the first step (the curtain, streaming, texture fill).
const START_DELAY_S: f32 = 12.0;

pub fn enabled() -> bool {
    std::env::var("OPENHL_DUNGEON_BISECT").is_ok_and(|v| v == "1")
}

/// `OPENHL_OVERLAND_BISECT=1` (dev): [`OVERLAND_STEPS`] after every Overland teleport at night;
/// `day`: [`OVERLAND_DAY_STEPS`] by day; `all`: both.
pub fn overland_enabled() -> bool {
    overland_mode().0 || overland_mode().1
}

/// (night, day) sequences of `OPENHL_OVERLAND_BISECT`.
pub fn overland_mode() -> (bool, bool) {
    match std::env::var("OPENHL_OVERLAND_BISECT").ok().as_deref().map(str::trim) {
        Some("1" | "night") => (true, false),
        Some("day") => (false, true),
        Some("all") => (true, true),
        _ => (false, false),
    }
}

fn step_s() -> f32 {
    std::env::var("OPENHL_DUNGEON_BISECT_STEP_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 2.0).unwrap_or(6.0)
}

fn shot_dir() -> PathBuf {
    std::env::var("OPENHL_DUNGEON_BISECT_DIR").or_else(|_| std::env::var("OPENHL_CAPTURE_DIR")).map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
}

#[derive(Resource, Default)]
struct Bisect {
    world: Option<String>,
    entered_at: f32,
    step: Option<usize>,
    step_at: f32,
    done: bool,
    vis: HashMap<Entity, Visibility>,
    light: HashMap<Entity, f32>,
    emissive: HashMap<AssetId<StandardMaterial>, LinearRgba>,
    layers_weight: HashMap<AssetId<crate::hlmaterial::layers::LayersMaterial>, f32>,
    clear: Option<ClearColorConfig>,
    ambient: Option<f32>,
    bloom: Option<f32>,
    ae_range: Option<std::ops::RangeInclusive<f32>>,
    layers: Option<Vec<(Entity, Option<bevy::camera::visibility::RenderLayers>)>>,
    env: HashMap<(u32, u8), f32>,
    last_emissive_pass: f32,
    /// `AeOff`: the cameras' `AutoExposure` components taken off, put back on restore.
    ae_saved: Vec<(Entity, bevy::post_process::auto_exposure::AutoExposure)>,
    /// `Taa`: the cameras whose TAA was taken off.
    taa_saved: Vec<Entity>,
    /// The step's screenshot was requested at this time; restore follows [`SHOT_SETTLE_S`] later.
    shot_at: Option<f32>,
    /// Overland mode: the camera's last position and the teleport count (`ov<n>`).
    last_cam: Option<Vec3>,
    teleports: u32,
    bloom_lf: Option<f32>,
    dist_fog: Option<f32>,
    grain: Option<(f32, f32)>,
}

pub struct BisectPlugin;

impl Plugin for BisectPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() && !overland_enabled() {
            return;
        }
        info!("bisect: (dev) dungeon {} / overland {} light bisect armed, {:.0} s per step", enabled(), overland_enabled(), step_s());
        app.init_resource::<Bisect>().add_systems(Last, run);
    }
}

#[allow(clippy::type_complexity)]
#[derive(bevy::ecs::system::SystemParam)]
struct Targets<'w, 's> {
    cards: Query<'w, 's, Entity, With<MeshMaterial3d<FogCardMaterial>>>,
    meshes: Query<'w, 's, (Entity, Option<&'static MeshMaterial3d<StandardMaterial>>, Has<MeshMaterial3d<FogCardMaterial>>), With<Mesh3d>>,
    names: Query<'w, 's, (Option<&'static Name>, Option<&'static bevy::gltf::GltfMaterialName>, Option<&'static ChildOf>)>,
    mesh_h: Query<'w, 's, &'static Mesh3d>,
    asset_server: Res<'w, AssetServer>,
    blooms: Query<'w, 's, &'static mut bevy::post_process::bloom::Bloom, With<Camera3d>>,
    aes: Query<'w, 's, (Entity, &'static mut bevy::post_process::auto_exposure::AutoExposure), With<Camera3d>>,
    taas: Query<'w, 's, Entity, (With<Camera3d>, With<bevy::anti_alias::taa::TemporalAntiAliasing>)>,
    layers: Option<ResMut<'w, Assets<crate::hlmaterial::layers::LayersMaterial>>>,
    cam_layers: Query<'w, 's, (Entity, Option<&'static bevy::camera::visibility::RenderLayers>), With<Camera3d>>,
    refl: Query<'w, 's, Entity, (With<bevy::light::LightProbe>, With<EnvironmentMapLight>, Without<Camera>)>,
    fogs: Query<'w, 's, Entity, With<bevy::light::FogVolume>>,
    water: Query<'w, 's, Entity, With<crate::water::WaterChunk>>,
    vols: Query<'w, 's, Entity, With<IrradianceVolume>>,
    vis: Query<'w, 's, &'static mut Visibility>,
    points: Query<'w, 's, (Entity, &'static mut PointLight)>,
    spots: Query<'w, 's, (Entity, &'static mut SpotLight)>,
    cams: Query<'w, 's, (&'static mut Camera, &'static GlobalTransform, Option<&'static mut EnvironmentMapLight>, Option<&'static mut GeneratedEnvironmentMapLight>, Option<&'static mut AtmosphereEnvironmentMapLight>), With<Camera3d>>,
    dist_fogs: Query<'w, 's, &'static mut bevy::pbr::DistanceFog, With<Camera3d>>,
    suns: Query<'w, 's, (Entity, &'static mut DirectionalLight)>,
    grains: Query<'w, 's, &'static mut bevy::post_process::effect_stack::FilmGrain, With<Camera3d>>,
}

fn run(
    mut commands: Commands,
    time: Res<Time<Real>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    mut st: ResMut<Bisect>,
    mut t: Targets,
    mut mats: ResMut<Assets<StandardMaterial>>,
    mut ambient: ResMut<GlobalAmbientLight>,
    transforms: Query<&GlobalTransform>,
    dn: Option<Res<crate::daynight::DayNight>>,
) {
    let now = time.elapsed_secs();
    let in_dungeon = matches!(world.as_deref(), Some(crate::dungeons::travel::CurrentWorld::Dungeon(_)));
    let key = match world.as_deref() {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) if enabled() => Some(k.clone()),
        _ if !in_dungeon && overland_enabled() => {
            // A teleport starts the next Overland sequence (the camera's own motion never does).
            let cam = t.cams.iter().find(|(c, ..)| c.is_active).map(|(_, g, ..)| g.translation());
            if let (Some(c), Some(l)) = (cam, st.last_cam)
                && c.distance(l) > TELEPORT_M
            {
                st.teleports += 1;
            }
            if cam.is_some() {
                st.last_cam = cam;
            }
            // `OPENHL_OVERLAND_BISECT_LAST=<n>`: only the first n teleports run a sequence.
            let last = std::env::var("OPENHL_OVERLAND_BISECT_LAST").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(u32::MAX);
            // By the hour (`overland_mode`); a teleport outside it counts but runs nothing.
            let night = dn.as_deref().is_none_or(|d| d.dayness < 0.5);
            let (want_night, want_day) = overland_mode();
            let run = if night { want_night } else { want_day };
            (st.teleports > 0 && st.teleports <= last && run).then(|| format!("{}{}", if night { "ov" } else { "dv" }, st.teleports))
        }
        _ => None,
    };
    let steps: &[Step] = if in_dungeon {
        STEPS
    } else if key.as_deref().is_some_and(|k| k.starts_with("dv")) {
        OVERLAND_DAY_STEPS
    } else {
        OVERLAND_STEPS
    };
    if key != st.world {
        if st.step.is_some() {
            info!("bisect: world changed mid-sequence; restoring");
            restore(&mut commands, &mut st, &mut t, &mut mats, &mut ambient);
        }
        st.world = key.clone();
        st.entered_at = now;
        st.step = None;
        st.shot_at = None;
        st.done = false;
        return;
    }
    let Some(key) = key else { return };
    // `OPENHL_OVERLAND_BISECT_DELAY_S`: the Overland's wait after a teleport (streaming, the reveal).
    let delay = if in_dungeon { START_DELAY_S } else { std::env::var("OPENHL_OVERLAND_BISECT_DELAY_S").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(START_DELAY_S) };
    if st.done || now - st.entered_at < delay {
        return;
    }
    let dur = step_s();
    let i = match st.step {
        None => {
            st.step = Some(0);
            st.step_at = now;
            let cam = t.cams.iter().find(|(c, ..)| c.is_active).map(|(_, g, ..)| g.translation());
            info!("bisect: {key}: step 0 {} ({:.0} s each, {} steps) camera {cam:?}", step_name(steps[0]), dur, steps.len());
            contributors(&key, &t, &mats, &ambient, &transforms);
            0
        }
        Some(i) => i,
    };
    let step = steps[i];
    // The shot was requested: it is taken on a later frame, so the step stays applied until it settles.
    if let Some(shot_at) = st.shot_at {
        if now - shot_at < SHOT_SETTLE_S {
            for cat in step {
                apply(&mut commands, &mut st, &mut t, &mut mats, &mut ambient, *cat, now);
            }
            return;
        }
        st.shot_at = None;
        restore(&mut commands, &mut st, &mut t, &mut mats, &mut ambient);
        if i + 1 >= steps.len() {
            st.done = true;
            info!("bisect: {key}: sequence done");
            return;
        }
        st.step = Some(i + 1);
        st.step_at = now + 0.5;
        info!("bisect: {key}: step {} {}", i + 1, step_name(steps[i + 1]));
        return;
    }
    for cat in step {
        apply(&mut commands, &mut st, &mut t, &mut mats, &mut ambient, *cat, now);
    }
    if now - st.step_at < dur {
        return;
    }
    // End of the step: log the meter and shoot; the restore follows once the shot is in.
    log_meter(&key, i, step);
    let path = shot_dir().join(format!("bisect_{key}_{i:02}_{}.png", step_name(step)));
    crate::shot::request(&mut commands, path, |_| {});
    st.shot_at = Some(now);
}

fn hide(st: &mut Bisect, vis: &mut Query<&mut Visibility>, e: Entity) {
    if let Ok(mut v) = vis.get_mut(e) {
        st.vis.entry(e).or_insert(*v);
        if *v != Visibility::Hidden {
            *v = Visibility::Hidden;
        }
    }
}

fn apply(commands: &mut Commands, st: &mut Bisect, t: &mut Targets, mats: &mut Assets<StandardMaterial>, ambient: &mut GlobalAmbientLight, cat: Cat, now: f32) {
    if cat == Cat::AePinned {
        for (_, mut a) in &mut t.aes {
            if a.range != (0.0..=0.0) {
                st.ae_range.get_or_insert(a.range.clone());
                a.range = 0.0..=0.0;
            }
        }
    }
    if cat == Cat::AeOff {
        // Taken off through commands: next frame the query is empty, so this runs once per step.
        let saved: Vec<(Entity, bevy::post_process::auto_exposure::AutoExposure)> = t.aes.iter().map(|(e, a)| (e, a.clone())).collect();
        for (e, a) in saved {
            commands.entity(e).remove::<bevy::post_process::auto_exposure::AutoExposure>();
            st.ae_saved.push((e, a));
        }
    }
    if cat == Cat::Taa {
        let es: Vec<Entity> = t.taas.iter().collect();
        for e in es {
            // What `render::apply_cameras` takes off when a preset has no TAA.
            commands.entity(e).remove::<(bevy::anti_alias::taa::TemporalAntiAliasing, bevy::render::camera::TemporalJitter, bevy::render::camera::MipBias)>();
            st.taa_saved.push(e);
        }
    }
    if cat.hides(Cat::StdOpaque) {
        let es: Vec<(Entity, Option<AssetId<StandardMaterial>>)> = t.meshes.iter().map(|(e, m, _)| (e, m.map(|m| m.0.id()))).collect();
        for (e, m) in es {
            if let Some(id) = m
                && mats.get(id).is_some_and(|m| matches!(m.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_)))
            {
                hide(st, &mut t.vis, e);
            }
        }
    }
    if cat == Cat::NoMeshes {
        if st.layers.is_none() {
            let cams: Vec<(Entity, Option<bevy::camera::visibility::RenderLayers>)> = t.cam_layers.iter().map(|(e, l)| (e, l.cloned())).collect();
            for (e, _) in &cams {
                commands.entity(*e).insert(bevy::camera::visibility::RenderLayers::none());
            }
            st.layers = Some(cams);
        }
    }
    if cat.hides(Cat::EnvMap) {
        let es: Vec<Entity> = t.refl.iter().collect();
        for e in es {
            hide(st, &mut t.vis, e);
        }
        let mut cam_i = 0u32;
        for (_, _, env, _, _) in &mut t.cams {
            if let Some(mut x) = env
                && x.intensity != 0.0
            {
                st.env.entry((cam_i, 9)).or_insert(x.intensity);
                x.intensity = 0.0;
            }
            cam_i += 1;
        }
    }
    if cat.hides(Cat::Fog) {
        let es: Vec<Entity> = t.fogs.iter().collect();
        for e in es {
            hide(st, &mut t.vis, e);
        }
    }
    if cat.hides(Cat::Cards) {
        let es: Vec<Entity> = t.cards.iter().collect();
        for e in es {
            hide(st, &mut t.vis, e);
        }
    }
    if cat.hides(Cat::Custom) || cat.hides(Cat::Translucent) {
        let es: Vec<(Entity, Option<AssetId<StandardMaterial>>, bool)> = t.meshes.iter().map(|(e, m, card)| (e, m.map(|m| m.0.id()), card)).collect();
        for (e, m, card) in es {
            let hit = match m {
                None => cat.hides(Cat::Custom) && !card,
                Some(id) => cat.hides(Cat::Translucent) && mats.get(id).is_some_and(|m| !matches!(m.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_))),
            };
            if hit {
                hide(st, &mut t.vis, e);
            }
        }
    }
    if cat.hides(Cat::SkyCards) {
        let es: Vec<Entity> = t.meshes.iter().map(|(e, ..)| e).filter(|e| t.names.get(*e).ok().and_then(|(_, g, _)| g).is_some_and(|g| g.0.contains("SkyCard"))).collect();
        for e in es {
            hide(st, &mut t.vis, e);
        }
    }
    if cat.hides(Cat::Bloom) {
        for mut b in &mut t.blooms {
            if b.intensity != 0.0 {
                st.bloom.get_or_insert(b.intensity);
                b.intensity = 0.0;
            }
        }
    }
    if cat == Cat::BloomLf {
        for mut b in &mut t.blooms {
            if b.low_frequency_boost != 0.0 {
                st.bloom_lf.get_or_insert(b.low_frequency_boost);
                b.low_frequency_boost = 0.0;
            }
        }
    }
    if cat.hides(Cat::DistFog) {
        for mut f in &mut t.dist_fogs {
            let a = f.color.alpha();
            if a != 0.0 {
                st.dist_fog.get_or_insert(a);
                f.color.set_alpha(0.0);
            }
        }
    }
    if cat.hides(Cat::Grain) {
        for mut g in &mut t.grains {
            if g.intensity != 0.0 || g.jitter != 0.0 {
                st.grain.get_or_insert((g.intensity, g.jitter));
                g.intensity = 0.0;
                g.jitter = 0.0;
            }
        }
    }
    if cat.hides(Cat::Water) {
        let es: Vec<Entity> = t.water.iter().collect();
        for e in es {
            hide(st, &mut t.vis, e);
        }
    }
    if cat.hides(Cat::Emissive) && (st.emissive.is_empty() || now - st.last_emissive_pass > 2.0) {
        st.last_emissive_pass = now;
        // Layers materials (HL's display-referred masters): weight 1 = scene-referred, x ~1e-3.
        if let Some(lm) = t.layers.as_mut() {
            let ids: Vec<AssetId<crate::hlmaterial::layers::LayersMaterial>> = lm.iter().filter(|(_, m)| m.base.emissive_exposure_weight != 1.0).map(|(id, _)| id).collect();
            for id in ids {
                if let Some(mut m) = lm.get_mut(id) {
                    st.layers_weight.entry(id).or_insert(m.base.emissive_exposure_weight);
                    m.base.emissive_exposure_weight = 1.0;
                }
            }
        }
        let ids: Vec<AssetId<StandardMaterial>> = mats.iter().filter(|(_, m)| lum(m.emissive) > 0.0).map(|(id, _)| id).collect();
        for id in ids {
            if let Some(mut m) = mats.get_mut(id) {
                st.emissive.entry(id).or_insert(m.emissive);
                m.emissive = LinearRgba::BLACK;
            }
        }
    }
    if cat.hides(Cat::Lights) {
        for (e, mut l) in &mut t.points {
            if l.intensity != 0.0 {
                st.light.entry(e).or_insert(l.intensity);
                l.intensity = 0.0;
            }
        }
        for (e, mut l) in &mut t.spots {
            if l.intensity != 0.0 {
                st.light.entry(e).or_insert(l.intensity);
                l.intensity = 0.0;
            }
        }
    }
    if cat.hides(Cat::Sun) {
        for (e, mut l) in &mut t.suns {
            if l.illuminance != 0.0 {
                st.light.entry(e).or_insert(l.illuminance);
                l.illuminance = 0.0;
            }
        }
    }
    if cat.hides(Cat::Clear) {
        for (mut c, ..) in &mut t.cams {
            if st.clear.is_none() {
                st.clear = Some(c.clear_color.clone());
            }
            if !matches!(c.clear_color, ClearColorConfig::Custom(col) if col == Color::BLACK) {
                c.clear_color = ClearColorConfig::Custom(Color::BLACK);
            }
        }
    }
    if cat.hides(Cat::Probes) {
        let es: Vec<Entity> = t.vols.iter().collect();
        for e in es {
            hide(st, &mut t.vis, e);
        }
        if ambient.brightness != 0.0 {
            st.ambient.get_or_insert(ambient.brightness);
            ambient.brightness = 0.0;
        }
        let mut cam_i = 0u32;
        for (_, _, env, gen_env, atmo) in &mut t.cams {
            let slot = |k: u8| (cam_i, k);
            if let Some(mut x) = env
                && x.intensity != 0.0
            {
                st.env.entry(slot(0)).or_insert(x.intensity);
                x.intensity = 0.0;
            }
            if let Some(mut x) = gen_env
                && x.intensity != 0.0
            {
                st.env.entry(slot(1)).or_insert(x.intensity);
                x.intensity = 0.0;
            }
            if let Some(mut x) = atmo
                && x.intensity != 0.0
            {
                st.env.entry(slot(2)).or_insert(x.intensity);
                x.intensity = 0.0;
            }
            cam_i += 1;
        }
    }
}

fn restore(commands: &mut Commands, st: &mut Bisect, t: &mut Targets, mats: &mut Assets<StandardMaterial>, ambient: &mut GlobalAmbientLight) {
    if let Some(r) = st.ae_range.take() {
        for (_, mut a) in &mut t.aes {
            a.range = r.clone();
        }
    }
    for (e, a) in st.ae_saved.drain(..) {
        commands.entity(e).try_insert(a);
    }
    for e in st.taa_saved.drain(..) {
        // Its requires (jitter, mip bias, the prepasses) come back with it.
        commands.entity(e).try_insert(bevy::anti_alias::taa::TemporalAntiAliasing::default());
    }
    for (e, l) in st.layers.take().unwrap_or_default() {
        match l {
            Some(l) => {
                commands.entity(e).try_insert(l);
            }
            None => {
                commands.entity(e).try_remove::<bevy::camera::visibility::RenderLayers>();
            }
        }
    }
    for (e, v) in st.vis.drain() {
        if let Ok(mut cur) = t.vis.get_mut(e) {
            *cur = v;
        }
    }
    for (e, i) in st.light.drain() {
        if let Ok((_, mut l)) = t.points.get_mut(e) {
            l.intensity = i;
        } else if let Ok((_, mut l)) = t.spots.get_mut(e) {
            l.intensity = i;
        } else if let Ok((_, mut l)) = t.suns.get_mut(e) {
            l.illuminance = i;
        }
    }
    if let Some(lm) = t.layers.as_mut() {
        for (id, w) in st.layers_weight.drain() {
            if let Some(mut m) = lm.get_mut(id) {
                m.base.emissive_exposure_weight = w;
            }
        }
    }
    for (id, em) in st.emissive.drain() {
        if let Some(mut m) = mats.get_mut(id) {
            m.emissive = em;
        }
    }
    if let Some(c) = st.clear.take() {
        for (mut cam, ..) in &mut t.cams {
            cam.clear_color = c.clone();
        }
    }
    if let Some(a) = st.ambient.take() {
        ambient.brightness = a;
    }
    if let Some(b) = st.bloom.take() {
        for mut x in &mut t.blooms {
            x.intensity = b;
        }
    }
    if let Some(b) = st.bloom_lf.take() {
        for mut x in &mut t.blooms {
            x.low_frequency_boost = b;
        }
    }
    if let Some(a) = st.dist_fog.take() {
        for mut f in &mut t.dist_fogs {
            if f.color.alpha() == 0.0 {
                f.color.set_alpha(a);
            }
        }
    }
    if let Some((i, j)) = st.grain.take() {
        for mut g in &mut t.grains {
            g.intensity = i;
            g.jitter = j;
        }
    }
    let env = std::mem::take(&mut st.env);
    let mut cam_i = 0u32;
    for (_, _, e1, e2, e3) in &mut t.cams {
        let slot = |k: u8| (cam_i, k);
        if let (Some(mut x), Some(v)) = (e1, env.get(&slot(0)).or_else(|| env.get(&slot(9)))) {
            x.intensity = *v;
        }
        if let (Some(mut x), Some(v)) = (e2, env.get(&slot(1))) {
            x.intensity = *v;
        }
        if let (Some(mut x), Some(v)) = (e3, env.get(&slot(2))) {
            x.intensity = *v;
        }
        cam_i += 1;
    }
}

/// A light's `Name` and its parent's (RC45: which light lit the Room of Requirement corridor).
fn light_name(t: &Targets, e: Entity) -> String {
    let (n, _, parent) = t.names.get(e).unwrap_or((None, None, None));
    let pn = parent.and_then(|p| t.names.get(p.parent()).ok()).and_then(|(n, ..)| n).map(|n| n.to_string());
    format!("{:?} < {:?}", n.map(|n| n.to_string()), pn)
}

fn lum(c: LinearRgba) -> f32 {
    0.2126 * c.red + 0.7152 * c.green + 0.0722 * c.blue
}

/// UE EV100 of each histogram bin's centre (bin 0 = below range).
pub fn bin_ev(i: usize, min_log: f32, range: f32, offset: f32) -> f32 {
    (i.max(1) as f32 - 1.0) / 62.0 * range + min_log + offset
}

/// `(p10, p50, p90, p99)` UE EV100 over the lit bins, and the share in the top bin.
pub fn percentiles(bins: &[u32], min_log: f32, range: f32, offset: f32) -> Option<([f32; 4], f32)> {
    let lit: u64 = bins.iter().skip(1).map(|&b| b as u64).sum();
    let total: u64 = bins.iter().map(|&b| b as u64).sum();
    if lit == 0 || total == 0 {
        return None;
    }
    let mut out = [0.0; 4];
    for (k, q) in [0.10, 0.50, 0.90, 0.99].iter().enumerate() {
        let want = (*q * lit as f64).ceil() as u64;
        let mut acc = 0u64;
        for (i, &b) in bins.iter().enumerate().skip(1) {
            acc += b as u64;
            if acc >= want.max(1) {
                out[k] = bin_ev(i, min_log, range, offset);
                break;
            }
        }
    }
    Some((out, *bins.last().unwrap_or(&0) as f32 / total as f32))
}

fn log_meter(key: &str, i: usize, step: Step) {
    let off = super::sky::ue_ev100_offset();
    let meter = bevy::post_process::auto_exposure::openhl_meter();
    let exp = bevy::post_process::auto_exposure::openhl_exposure();
    let hist = bevy::post_process::auto_exposure::openhl_histogram();
    let pct = hist.as_ref().and_then(|(b, lo, r)| percentiles(b, *lo, *r, off));
    let bins = hist.as_ref().map_or(String::new(), |(b, lo, r)| {
        let total: u32 = b.iter().sum::<u32>().max(1);
        b.iter()
            .enumerate()
            .filter(|(_, n)| **n as f32 / total as f32 >= 0.01)
            .map(|(j, n)| format!("{:.1}:{:.0}%", bin_ev(j, *lo, *r, off), *n as f32 * 100.0 / total as f32))
            .collect::<Vec<_>>()
            .join(" ")
    });
    info!(
        "bisect: {key}: step {i} hide {:<20} pre-clamp meter UE EV100 {} (below {} / top {}) | p10/p50/p90/p99 {} | exposure {} | bins(EV:share>=1%) {bins}",
        step_name(step),
        meter.map_or("-".into(), |m| format!("{:.2}", m.0 + off)),
        meter.map_or("-".into(), |m| format!("{:.0}%", m.1 * 100.0)),
        meter.map_or("-".into(), |m| format!("{:.0}%", m.2 * 100.0)),
        pct.map_or("-".into(), |(p, _)| format!("{:.1}/{:.1}/{:.1}/{:.1}", p[0], p[1], p[2], p[3])),
        exp.map_or("-".into(), |e| format!("{e:+.2} stops")),
    );
}

/// The brightest contributors near the camera, once per world.
fn contributors(key: &str, t: &Targets, mats: &Assets<StandardMaterial>, ambient: &GlobalAmbientLight, transforms: &Query<&GlobalTransform>) {
    let Some((cam, cam_t, cam_fwd)) = t.cams.iter().find(|(c, ..)| c.is_active).map(|(c, g, ..)| (c, g.translation(), *g.forward())) else { return };
    // Emissive / translucent StandardMaterials in front of the camera, ranked by on-screen weight:
    // luminance (scene-referred ones x the applied exposure) x rough screen coverage (size / distance)^2.
    let stops = bevy::post_process::auto_exposure::openhl_exposure().unwrap_or(0.0);
    let mut by_mat: HashMap<AssetId<StandardMaterial>, (f32, u32, String, f32)> = HashMap::new();
    let mut custom_near = 0u32;
    for (e, m, card) in &t.meshes {
        let Ok(g) = transforms.get(e) else { continue };
        // Anything in front of the camera, at any distance (Cairn's white area was beyond 60 m).
        let to = g.translation() - cam_t;
        if to.dot(cam_fwd) <= 0.0 {
            continue;
        }
        match m {
            Some(m) => {
                if let Some(mat) = mats.get(m.0.id()) {
                    let l = lum(mat.emissive);
                    let blend = !matches!(mat.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_));
                    if l > 0.0 || blend {
                        let d = by_mat.entry(m.0.id()).or_insert_with(|| {
                            // Which mesh / material / parent this is (names for the fix).
                            let (n, gm, parent) = t.names.get(e).unwrap_or((None, None, None));
                            // The parent chain's names (up to 5) and the mesh / material asset paths.
                            let mut chain = vec![];
                            let mut cur = parent.map(|p| p.parent());
                            while let Some(pe) = cur {
                                if chain.len() >= 5 {
                                    break;
                                }
                                let Ok((pnm, _, pp)) = t.names.get(pe) else { break };
                                chain.push(pnm.map_or_else(|| format!("{pe:?}"), |n| n.to_string()));
                                cur = pp.map(|p| p.parent());
                            }
                            let pn = chain.join(" < ");
                            let mesh_path = t.mesh_h.get(e).ok().and_then(|h| t.asset_server.get_path(h.0.id())).map(|p| p.to_string());
                            let mat_path = t.asset_server.get_path(m.0.id()).map(|p| p.to_string());
                            let size = g.compute_transform().scale;
                            (l, 0, format!("{:?} unlit {} exposure_weight {:.2} emissive_map {} | mesh {:?} material {:?} parent {pn:?} scale {size:.1} at {:.1} | mesh asset {mesh_path:?} material asset {mat_path:?} emissive texture {:?}", mat.alpha_mode, mat.unlit, mat.emissive_exposure_weight, mat.emissive_texture.is_some(), n.map(|n| n.to_string()), gm.map(|g| g.0.clone()), g.translation(), mat.emissive_texture.as_ref().and_then(|h| t.asset_server.get_path(h.id())).map(|p| p.to_string())), 0.0)
                        });
                        d.1 += 1;
                        let sc = g.compute_transform().scale.abs().max_element();
                        let dist = to.length().max(0.5);
                        let on_screen = l * if mat.emissive_exposure_weight > 0.5 { 2f32.powf(stops) * 1e-3 } else { 1.0 };
                        d.3 += on_screen * (sc / dist).powi(2).min(1.0);
                    }
                }
            }
            None if !card => custom_near += 1,
            None => {}
        }
    }
    let mut v: Vec<_> = by_mat.into_iter().collect();
    v.sort_by(|a, b| b.1.3.total_cmp(&a.1.3));
    for (id, (l, n, desc, w)) in v.iter().take(12) {
        info!("bisect: {key}: material {id:?}: screen weight {w:.4}, emissive luminance {l:.3} on {n} mesh(es) in view ({desc})");
    }
    // Local lights by illuminance at the camera (lm / (4 pi d^2) as a ranking).
    let mut ls: Vec<(f32, String)> = vec![];
    for (e, l) in &t.points {
        if let Ok(g) = transforms.get(e) {
            let d = g.translation().distance(cam_t).max(0.5);
            ls.push((l.intensity / (4.0 * std::f32::consts::PI * d * d), format!("point {e:?} {} {:.0} lm range {:.1} m at {d:.1} m", light_name(t, e), l.intensity, l.range)));
        }
    }
    for (e, l) in &t.spots {
        if let Ok(g) = transforms.get(e) {
            let d = g.translation().distance(cam_t).max(0.5);
            ls.push((l.intensity / (4.0 * std::f32::consts::PI * d * d), format!("spot {e:?} {} {:.0} lm range {:.1} m at {d:.1} m", light_name(t, e), l.intensity, l.range)));
        }
    }
    ls.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (lx, d) in ls.iter().take(8) {
        info!("bisect: {key}: light {d}: ~{lx:.2} lux at the camera");
    }
    let env: Vec<String> = t
        .cams
        .iter()
        .map(|(c, _, a, b, d)| format!("active {} clear {:?} env {:?} generated {:?} atmosphere {:?}", c.is_active, c.clear_color, a.map(|x| x.intensity), b.map(|x| x.intensity), d.map(|x| x.intensity)))
        .collect();
    info!(
        "bisect: {key}: {} card(s), {custom_near} custom-material mesh(es) within 60 m, {} water chunk(s), {} irradiance volume(s), {} point / {} spot light(s), ambient {:.3} cd/m2 | camera {:?} | {env:?}",
        t.cards.iter().count(),
        t.water.iter().count(),
        t.vols.iter().count(),
        t.points.iter().count(),
        t.spots.iter().count(),
        ambient.brightness,
        cam.clear_color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_cover_every_category_once_then_all() {
        for c in [Cat::Cards, Cat::Custom, Cat::Translucent, Cat::Emissive, Cat::Water, Cat::Lights, Cat::Clear, Cat::Probes, Cat::SkyCards, Cat::Bloom, Cat::StdOpaque] {
            assert!(Cat::All.hides(c) && c.hides(c) && !Cat::None.hides(c));
        }
        assert!(!Cat::All.hides(Cat::AePinned) && !Cat::All.hides(Cat::NoMeshes) && !Cat::All.hides(Cat::AeOff) && !Cat::All.hides(Cat::Taa));
        assert_eq!((STEPS[0], STEPS[STEPS.len() - 1]), (&[Cat::None][..], &[Cat::None][..]));
        assert!(!Cat::Cards.hides(Cat::Water));
        assert!(step_hides(&[Cat::AeOff, Cat::Lights], Cat::Lights) && !step_hides(&[Cat::AeOff, Cat::Lights], Cat::Cards));
        assert_eq!(step_name(&[Cat::AeOff, Cat::Taa]), "ae-off+no-taa");
        // Every step after the auto-exposure baseline is an image with the auto exposure off.
        assert!(STEPS[1..STEPS.len() - 1].iter().all(|s| s.contains(&Cat::AeOff)));
        // The Overland night sequence keeps the auto exposure on (what the player sees) and starts
        // and ends on the baseline; the low-frequency-boost step is not part of `All`.
        assert_eq!((OVERLAND_STEPS[0], OVERLAND_STEPS[OVERLAND_STEPS.len() - 1]), (&[Cat::None][..], &[Cat::None][..]));
        assert!(OVERLAND_STEPS.iter().all(|s| !s.contains(&Cat::AeOff) && !s.contains(&Cat::AePinned)));
        assert!(!Cat::All.hides(Cat::BloomLf) && Cat::All.hides(Cat::DistFog) && Cat::All.hides(Cat::Grain));
        assert_eq!((OVERLAND_DAY_STEPS[0], OVERLAND_DAY_STEPS[OVERLAND_DAY_STEPS.len() - 1]), (&[Cat::None][..], &[Cat::None][..]));
        // The cards-alone step hides everything opaque or custom but never the cards themselves.
        let alone: Step = &[Cat::StdOpaque, Cat::Custom];
        assert!(step_hides(alone, Cat::Custom) && !step_hides(alone, Cat::Cards));
    }

    #[test]
    fn run_system_has_no_access_conflict() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default()))
            .init_asset::<StandardMaterial>()
            .init_asset::<FogCardMaterial>()
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<Bisect>()
            .add_systems(Update, run);
        app.update();
        app.update();
    }

    #[test]
    fn histogram_percentiles() {
        let mut bins = vec![0u32; 64];
        bins[1] = 50; // EV min
        bins[63] = 50; // EV max
        let (p, top) = percentiles(&bins, -8.0, 16.0, 0.0).unwrap();
        assert_eq!(p[0], -8.0);
        assert_eq!(p[1], -8.0);
        assert_eq!(p[2], 8.0);
        assert!((top - 0.5).abs() < 1e-6);
        assert!(percentiles(&[0; 64], 0.0, 1.0, 0.0).is_none());
    }
}
