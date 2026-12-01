//! HL's deferred decals (`UDecalComponent`: stains, soot, moss, lichen, wetness, wet sand, cliff
//! decals, the library's number plates — docs/design/asset-gaps.md), from each tier's
//! `decals.json` layer (`hlassets::export::world`).
//!
//! Each decal is its projector box: a unit cube (±1 m, scaled to `DecalSize` by the exported
//! transform) drawn with the decal's own HL material through the projected twin of the
//! surfaces material (`hlmaterial::surfaces::ProjectedDecal`, `F_PROJECTED`): back faces, no
//! depth test, the shader rebuilds the covered surface from the depth prepass and maps it into
//! the box (UE `DeferredDecal`). The material families (atlas cells, HL's opacity curves, stain
//! multiply) are the mesh-decal ones already in `surfaces.wgsl`.
//!
//! Decals stream by distance like HL fades them: a decal exists while the camera is within
//! `k · radius / FadeScreenSize` (UE's screen-size rule, capped to [`MAX_REACH_M`]), spawning
//! nearest first under a per-frame budget. `OPENHL_DECALS=0` turns the layer off; `OPENHL_DECAL_DEBUG=1`
//! draws every projected texel magenta. Needs the camera's depth prepass (TAA / SSAO presets); without
//! one no decal is spawned.

use std::path::PathBuf;

use bevy::{
    gltf::GltfMaterialName,
    light::NotShadowCaster,
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use serde::Deserialize;

use crate::hlmaterial::surfaces::ProjectedDecal;
use crate::world::{
    LevelEntity,
    tier::{LayerReady, LoadLayer, TierId, TierLayerAppExt, TierMember, UnloadLayer},
};

pub const LAYER_FILE: &str = "decals.json";
/// Farthest a decal is drawn (m), whatever its fade screen size.
const MAX_REACH_M: f32 = 120.0;
/// Nearest a decal's reach is clamped to (m).
const MIN_REACH_M: f32 = 8.0;
/// New decal entities per frame.
const SPAWN_PER_FRAME: usize = 150;

#[derive(Deserialize)]
struct DecalsJson {
    #[serde(default)]
    decals: Vec<DecalJson>,
}

#[derive(Deserialize)]
struct DecalJson {
    m: String,
    t: Vec<f32>,
    #[serde(default)]
    r: f32,
    #[serde(default)]
    fade: f32,
}

struct Decal {
    material: String,
    tf: Transform,
    reach: f32,
    live: Option<Entity>,
}

struct TierDecals {
    tier: TierId,
    task: Option<Task<anyhow::Result<Vec<DecalJson>>>>,
    decals: Vec<Decal>,
}

#[derive(Resource, Default)]
struct Decals {
    tiers: Vec<TierDecals>,
    cube: Option<Handle<Mesh>>,
}

pub struct DecalsPlugin;

impl Plugin for DecalsPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("OPENHL_DECALS").is_ok_and(|v| v == "0") {
            return;
        }
        app.init_resource::<Decals>()
            .add_message::<LayerReady>()
            .register_tier_layer(LAYER_FILE)
            .add_observer(on_load)
            .add_observer(on_unload)
            .add_systems(Update, (poll, stream).chain());
    }
}

fn on_load(ev: On<LoadLayer>, mut decals: ResMut<Decals>) {
    if ev.name != LAYER_FILE {
        return;
    }
    let file: PathBuf = ev.file.clone();
    let task = AsyncComputeTaskPool::get().spawn(async move {
        let j: DecalsJson = serde_json::from_slice(&std::fs::read(&file)?)?;
        Ok(j.decals)
    });
    decals.tiers.retain(|t| t.tier != ev.tier);
    decals.tiers.push(TierDecals { tier: ev.tier, task: Some(task), decals: vec![] });
}

fn on_unload(ev: On<UnloadLayer>, mut decals: ResMut<Decals>) {
    if ev.name == LAYER_FILE {
        // The tier despawns its `TierMember` entities itself.
        decals.tiers.retain(|t| t.tier != ev.tier);
    }
}

fn poll(mut decals: ResMut<Decals>, cams: Query<&Projection, With<Camera3d>>, mut ready: MessageWriter<LayerReady>) {
    let k = cams
        .iter()
        .find_map(|p| match p {
            Projection::Perspective(pp) => Some(1.0 / (pp.fov * 0.5).tan()),
            _ => None,
        })
        .unwrap_or(1.3);
    for t in decals.tiers.iter_mut() {
        let Some(task) = t.task.as_mut() else { continue };
        let Some(res) = block_on(future::poll_once(task)) else { continue };
        t.task = None;
        match res {
            Ok(list) => {
                t.decals = list
                    .into_iter()
                    .filter(|d| d.t.len() == 10)
                    .map(|d| {
                        let x = &d.t;
                        let tf = Transform { translation: Vec3::new(x[0], x[1], x[2]), rotation: Quat::from_xyzw(x[3], x[4], x[5], x[6]), scale: Vec3::new(x[7], x[8], x[9]) };
                        // UE: fades out below FadeScreenSize (screen size = k · r / d).
                        let reach = if d.fade > 1e-4 { k * d.r.max(0.05) / d.fade } else { MAX_REACH_M };
                        Decal { material: d.m, tf, reach: reach.clamp(MIN_REACH_M, MAX_REACH_M), live: None }
                    })
                    .collect();
            }
            Err(e) => warn!("decals: tier {:?}: {e:#}", t.tier),
        }
        ready.write(LayerReady { tier: t.tier, name: LAYER_FILE.to_owned() });
    }
}

/// Spawns the decals coming within reach of the camera (nearest first, budgeted) and despawns the
/// ones beyond reach + 20 %.
fn stream(
    mut commands: Commands,
    mut decals: ResMut<Decals>,
    mut meshes: ResMut<Assets<Mesh>>,
    cams: Query<(&GlobalTransform, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    mut last: Local<Option<Vec3>>,
) {
    // Projection needs the depth prepass (TAA / SSAO presets have it); without it a box would only
    // discard: draw none. The camera with the prepass, not the first `Camera3d`: the HUD minimap's
    // camera (`hlui::map3d`, no prepass, same pose) is also one, and once it came first in the query
    // no decal spawned (RC9 after every /tp: the main camera changed archetype and fell behind it).
    let Some(cam) = cams.iter().find(|(_, p)| *p).map(|(t, _)| t.translation()) else { return };
    // Re-evaluate after 1 m of movement (and every frame while spawning is pending).
    let cube = decals.cube.get_or_insert_with(|| meshes.add(Cuboid::new(2.0, 2.0, 2.0).mesh().build().with_generated_tangents().unwrap_or_else(|_| Cuboid::new(2.0, 2.0, 2.0).mesh().build()))).clone();
    let moved = last.is_none_or(|l| l.distance(cam) > 1.0);
    let mut want: Vec<(f32, usize, usize)> = vec![];
    for (ti, t) in decals.tiers.iter_mut().enumerate() {
        for (di, d) in t.decals.iter_mut().enumerate() {
            let dist = d.tf.translation.distance(cam);
            match d.live {
                None if dist <= d.reach => want.push((dist, ti, di)),
                Some(e) if moved && dist > d.reach * 1.2 => {
                    commands.entity(e).try_despawn();
                    d.live = None;
                }
                _ => {}
            }
        }
    }
    if moved {
        *last = Some(cam);
    }
    want.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, ti, di) in want.into_iter().take(SPAWN_PER_FRAME) {
        let tier = decals.tiers[ti].tier;
        let d = &mut decals.tiers[ti].decals[di];
        let e = commands
            .spawn((LevelEntity, TierMember(tier), Mesh3d(cube.clone()), GltfMaterialName(d.material.clone()), d.tf, ProjectedDecal, NotShadowCaster, Name::new("decal")))
            .id();
        d.live = Some(e);
    }
}
