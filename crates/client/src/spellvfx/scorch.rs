//! Spell impact scorch decals (docs/design/polish-ledger.md area 4).
//!
//! HL's spell tools carry `DecalMaterial` / `DecalSize` / `DecalLifeSpan` / `DecalFadeTime`: a dark
//! scorch projected onto the surface a bolt hits (Stupefy, the basic cast, Confringo, Expulso,
//! Ancient Magic). The materials are `M_Decals_ScorchBlack_Magic` (kit graph: `SubUV_Function` of
//! `VFX_T_ScorchBlack_D` on a 2x2 grid at `Frame` 3 -> BaseColor, its alpha x `DecalLifetimeOpacity`
//! -> Opacity). Here that is a `ProjectedDecal` box (`crate::decals`' machinery, drawn through
//! `hlmaterial::surfaces`' projected decal twin) with the install's own texture at that atlas cell;
//! the lifetime opacity is the box's base-colour alpha. Nothing is exported: the texture is decoded
//! from the install on first use.
//!
//! Deviations (ours): Confringo / Expulso's HL decal is the animated lava one
//! (`VFX_MM_Decal_Animated`, curve-driven emissive): we draw the black scorch with their timings
//! (0.5 s + 3.5 s fade). Spells whose tool names no decal material (Expelliarmus, Diffindo's
//! `Finisher` scorch is long and thin: skipped) get none. Spells without a `DecalLifeSpan` use
//! [`DEFAULT_HOLD_S`] / [`DEFAULT_FADE_S`] (HL's default is not in the data we read). The box
//! projects into the surface along the hit normal the event carries (protocol 002c; HL's decal
//! uses `Hit.Normal`), along the bolt only when there is none (`net::combat` fills `dir`).
//! Needs the camera's depth prepass, like every projected decal. `OPENHL_SCORCH=0` turns it off.

use std::collections::VecDeque;

use bevy::{
    core_pipeline::prepass::DepthPrepass,
    gltf::GltfMaterialName,
    light::NotShadowCaster,
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use shared::combat::Spell;

use crate::hlmaterial::surfaces::{MODE_DECAL, ProjectedDecal, SurfaceParams, SurfaceSpec, SurfaceSpecs};

/// The spec / material name of our scorches (never an HL material name).
const KEY: &str = "OpenHL_Scorch_Magic";
const TEXTURE: &str = "/Game/VFX/Textures/Decals/VFX_T_ScorchBlack_D";
/// Live scorches kept (oldest removed first).
const MAX_LIVE: usize = 24;
/// A new scorch within this distance of a live one is skipped (rapid fire at one spot).
const MERGE_M: f32 = 0.3;
/// A request waits this long for the texture before it is dropped.
const WAIT_S: f32 = 8.0;
pub const DEFAULT_HOLD_S: f32 = 6.0;
pub const DEFAULT_FADE_S: f32 = 4.0;

/// What a spell leaves: (half extent across the surface, half depth, hold s, fade s) in metres
/// (the tool's `DecalSize` is (depth, width, height) half extents in cm).
pub fn scorch_of(spell: Spell) -> Option<(f32, f32, f32, f32)> {
    match spell {
        Spell::BasicCast | Spell::Stupefy => Some((0.25, 0.25, DEFAULT_HOLD_S, DEFAULT_FADE_S)),
        Spell::Confringo | Spell::Bombarda => Some((0.5, 0.15, 0.5, 3.5)),
        Spell::AncientFinisher | Spell::AncientThrow => Some((1.2, 1.2, DEFAULT_HOLD_S, DEFAULT_FADE_S)),
        _ => None,
    }
}

/// Spawned by `net::combat` on a terrain impact; consumed by [`spawn_scorch`].
#[derive(Component)]
pub struct ScorchRequest {
    pub spell: Spell,
    pub pos: Vec3,
    pub dir: Vec3,
    pub waited: f32,
}

#[derive(Component)]
struct Scorch {
    material: Handle<StandardMaterial>,
    age: f32,
    hold: f32,
    fade: f32,
    last_alpha: f32,
    pos: Vec3,
}

#[derive(Resource, Default)]
struct ScorchLib {
    task: Option<Task<Option<crate::ui_theme::TexData>>>,
    started: bool,
    texture: Option<Handle<Image>>,
}

pub struct ScorchPlugin;

impl Plugin for ScorchPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("OPENHL_SCORCH").is_ok_and(|v| v == "0") {
            return;
        }
        app.init_resource::<ScorchLib>().add_systems(Update, (spawn_scorch, fade_scorch).chain());
    }
}

fn spawn_scorch(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut lib: ResMut<ScorchLib>,
    mut images: ResMut<Assets<Image>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut specs: ResMut<SurfaceSpecs>,
    mut reqs: Query<(Entity, &mut ScorchRequest)>,
    cams: Query<Has<DepthPrepass>, With<Camera3d>>,
    live: Query<(Entity, &Scorch)>,
    mut order: Local<VecDeque<Entity>>,
    mut cube: Local<Option<Handle<Mesh>>>,
) {
    if reqs.is_empty() {
        return;
    }
    // Poll the texture decode (started by the first request).
    if let Some(task) = lib.task.as_mut()
        && let Some(res) = block_on(future::poll_once(task))
    {
        lib.task = None;
        match res {
            Some(t) => {
                let mut img = t.into_image();
                img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor { mag_filter: bevy::image::ImageFilterMode::Linear, min_filter: bevy::image::ImageFilterMode::Linear, mipmap_filter: bevy::image::ImageFilterMode::Linear, ..default() });
                lib.texture = Some(images.add(img));
            }
            None => warn!("scorch: {TEXTURE} could not be decoded; no spell scorch decals"),
        }
    }
    if !lib.started {
        lib.started = true;
        lib.task = Some(AsyncComputeTaskPool::get().spawn(async {
            let p = crate::world::direct::shared_provider().ok()?;
            crate::ui_theme::load_tex(&p, TEXTURE, 1024).ok()
        }));
    }
    let dt = time.delta_secs();
    let has_prepass = cams.iter().any(|p| p);
    for (e, mut r) in &mut reqs {
        let Some(tex) = lib.texture.clone() else {
            r.waited += dt;
            if r.waited > WAIT_S || (lib.task.is_none() && lib.started) {
                commands.entity(e).despawn();
            }
            continue;
        };
        commands.entity(e).despawn();
        let Some((half, depth, hold, fade)) = scorch_of(r.spell) else { continue };
        // Projected decals need the depth prepass; and one scorch per spot.
        if !has_prepass || live.iter().any(|(_, s)| s.pos.distance(r.pos) < MERGE_M) {
            continue;
        }
        let spec = specs.by_name.entry(KEY.to_owned()).or_insert_with(|| {
            // `M_P_Decal_Simple`'s mapping (hlmaterial `DecalKind::Simple`): white tint over the
            // texture, opacity = its alpha.
            let mut p = SurfaceParams { mode: MODE_DECAL, ..default() };
            p.v[0] = Vec4::new(1.0, 1.0, 1.0, 0.0);
            p.v[1] = Vec4::new(1.0, 0.0, 0.0, 1.0);
            p.v[4] = Vec4::new(0.0, -1.0, 0.0, 0.0);
            SurfaceSpec { hidden: false, params: Some(p) }
        });
        let _ = spec;
        let material = mats.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: Some(tex),
            alpha_mode: AlphaMode::Blend,
            perceptual_roughness: 1.0,
            reflectance: 0.0,
            // The graph's `SubUV_Function` on a 2x2 grid at Frame 3: the bottom-right cell.
            uv_transform: bevy::math::Affine2::from_scale_angle_translation(Vec2::splat(0.5), 0.0, Vec2::splat(0.5)),
            ..default()
        });
        let mesh = cube.get_or_insert_with(|| meshes.add(Cuboid::new(2.0, 2.0, 2.0).mesh().build().with_generated_tangents().unwrap_or_else(|_| Cuboid::new(2.0, 2.0, 2.0).mesh().build()))).clone();
        let d = r.dir.normalize_or(Vec3::NEG_Y);
        // Box local +X is the projection axis; a stable pseudo-random roll about it.
        let roll = ((r.pos.x * 12.9898 + r.pos.z * 78.233).sin() * 43758.5453).fract() * std::f32::consts::TAU;
        let rot = Quat::from_rotation_arc(Vec3::X, d) * Quat::from_rotation_x(roll);
        let ent = commands
            .spawn((
                Mesh3d(mesh),
                MeshMaterial3d(material.clone()),
                GltfMaterialName(KEY.to_owned()),
                // hlmaterial must not rebuild this as an HL material of that name.
                crate::hlmaterial::HlApplied,
                Transform { translation: r.pos, rotation: rot, scale: Vec3::new(depth, half, half) },
                ProjectedDecal,
                NotShadowCaster,
                Scorch { material, age: 0.0, hold, fade, last_alpha: 1.0, pos: r.pos },
                Name::new("spell scorch"),
            ))
            .id();
        order.push_back(ent);
        while order.len() > MAX_LIVE {
            if let Some(old) = order.pop_front() {
                commands.entity(old).try_despawn();
            }
        }
    }
}

/// `DecalLifetimeOpacity`: full for `hold` seconds, then a linear fade over `fade`.
fn fade_scorch(mut commands: Commands, time: Res<Time<Real>>, mut mats: ResMut<Assets<StandardMaterial>>, mut q: Query<(Entity, &mut Scorch)>) {
    let dt = time.delta_secs();
    for (e, mut s) in &mut q {
        s.age += dt;
        if s.age >= s.hold + s.fade {
            commands.entity(e).try_despawn();
            continue;
        }
        let a = if s.age <= s.hold { 1.0 } else { 1.0 - (s.age - s.hold) / s.fade.max(0.01) };
        // Asset writes re-sync the twin material: only on a visible step.
        if (s.last_alpha - a).abs() > 0.04
            && let Some(mut m) = mats.get_mut(&s.material)
        {
            m.base_color = Color::srgba(1.0, 1.0, 1.0, a);
            s.last_alpha = a;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::IntoSystem;

    /// The systems' queries are valid together (no startup conflict), and HL's decal sizes map.
    #[test]
    fn scorch_systems_initialise_and_sizes_map() {
        let mut world = World::new();
        IntoSystem::into_system(spawn_scorch).initialize(&mut world);
        IntoSystem::into_system(fade_scorch).initialize(&mut world);
        assert_eq!(scorch_of(Spell::Stupefy).map(|s| s.0), Some(0.25));
        assert_eq!(scorch_of(Spell::Bombarda).map(|s| (s.0, s.1)), Some((0.5, 0.15)));
        assert!(scorch_of(Spell::Expelliarmus).is_none());
    }
}
