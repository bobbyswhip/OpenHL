//! Water census and render probe (rc87, owner playtest of rc86: "all the water was missing" at
//! the lake; the log showed every body loaded and nothing else, so it could not say where the
//! draw stopped).
//!
//! Every 10 s while the world camera is within [`NEAR_M`] of a loaded body, `water census:` logs
//! the chunks' state in the main world (total, shown, in view, LOD mix, the camera's sky light and
//! whether it is under a surface), and the render world answers for the two nearest chunks in view
//! with `water probe:` (render mesh instance, prepared material, pipeline state per view, which
//! views queued it in `Transparent3d`), so the next report names the stage that dropped it.
//! `OPENHL_WATER_PROBE=0`: off.

use bevy::{
    camera::RenderTarget,
    core_pipeline::core_3d::Transparent3d,
    light::EnvironmentMapLight,
    pbr::{PreparedMaterial, RenderMaterialInstances, RenderMeshInstances, SpecializedMaterialPipelineCache},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        erased_render_asset::ErasedRenderAssets,
        extract_resource::{ExtractResource, ExtractResourcePlugin},
        render_phase::ViewSortedRenderPhases,
        render_resource::{CachedPipelineState, PipelineCache},
        sync_world::MainEntity,
    },
};

use super::{WaterChunk, Waters};

/// The census runs while the camera is this close to a loaded body's surface rect (m).
pub const NEAR_M: f32 = 400.0;
/// Seconds between censuses.
const EVERY_S: f32 = 10.0;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WATER_PROBE").is_ok_and(|v| v.trim() == "0"))
}

/// The chunks the last census picked (main world → render world).
#[derive(Resource, Clone, Default, ExtractResource)]
pub struct WaterProbe {
    /// Bumped by every census; the render world reports once per generation.
    pub generation: u32,
    pub chunks: Vec<(Entity, String)>,
}

pub(super) fn build(app: &mut App) {
    if !enabled() {
        return;
    }
    app.init_resource::<WaterProbe>().add_plugins(ExtractResourcePlugin::<WaterProbe>::default()).add_systems(Update, census);
    if let Some(r) = app.get_sub_app_mut(RenderApp) {
        r.add_systems(Render, report.in_set(RenderSystems::Cleanup));
    }
}

type CensusCams<'w, 's> = Query<
    'w,
    's,
    (&'static GlobalTransform, &'static Camera, Option<&'static RenderTarget>, Option<&'static EnvironmentMapLight>, Has<crate::hlui::map3d::MapCam>, Has<crate::render::TierWarmCamera>),
    With<Camera3d>,
>;

fn census(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    waters: Res<Waters>,
    cams: CensusCams,
    chunks: Query<(Entity, &WaterChunk, &InheritedVisibility, &ViewVisibility)>,
    mut probe: ResMut<WaterProbe>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + EVERY_S;
    let Some((cam, env)) = cams.iter().find(|(_, c, t, _, map, warm)| super::is_world_camera(c, *t, *map, *warm)).map(|(gt, _, _, env, ..)| (gt.translation(), env.map(|e| e.intensity))) else {
        return;
    };
    // The nearest loaded body (distance from the camera's XZ to its surface rect).
    let near = waters
        .items
        .iter()
        .flat_map(|w| w.bodies.iter().map(move |b| (w, b)))
        .map(|(w, b)| {
            let d = ((Vec2::new(cam.x, cam.z) - Vec2::from(b.json.center_xz)).abs() - Vec2::from(b.json.half_extents_xz)).max(Vec2::ZERO).length();
            (d, w, b)
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    let Some((d, w, b)) = near else { return };
    if d > NEAR_M {
        return;
    }
    let (mut total, mut shown, mut in_view) = (0usize, 0usize, 0usize);
    let mut lods = [0usize; 3];
    let mut nearest: Vec<(f32, Entity, usize)> = vec![];
    for (e, c, inh, view) in &chunks {
        total += 1;
        shown += inh.get() as usize;
        lods[c.lod.min(2)] += 1;
        if view.get() {
            in_view += 1;
            nearest.push((c.center.distance(cam), e, c.body));
        }
    }
    nearest.sort_by(|a, b| a.0.total_cmp(&b.0));
    probe.generation = probe.generation.wrapping_add(1);
    probe.chunks.clear();
    for (dist, e, body) in nearest.iter().take(2) {
        let name = waters.items.iter().flat_map(|w| w.bodies.get(*body)).next().map_or("?", |b| b.json.name.as_str());
        probe.chunks.push((*e, format!("{name} chunk {dist:.0} m")));
    }
    info!(
        "water census: camera ({:.0}, {:.1}, {:.0}) {:.0} m from {} (surface y {:.2}, {}), world {:?} | chunks {total}, shown {shown}, in view {in_view}, LOD {}/{}/{} | sky light {} | {} layer(s), phase {:?}",
        cam.x,
        cam.y,
        cam.z,
        d,
        b.json.name,
        b.json.surface_y,
        if cam.y < b.json.surface_y { "camera BELOW it" } else { "camera above" },
        w.world,
        lods[0],
        lods[1],
        lods[2],
        env.map_or("none".to_owned(), |i| format!("{i:.0}")),
        waters.items.len(),
        w.phase,
    );
}

#[allow(clippy::too_many_arguments)]
fn report(
    probe: Option<Res<WaterProbe>>,
    mut seen: Local<u32>,
    meshes: Option<Res<RenderMeshInstances>>,
    materials: Option<Res<RenderMaterialInstances>>,
    prepared: Option<Res<ErasedRenderAssets<PreparedMaterial>>>,
    spec: Option<Res<SpecializedMaterialPipelineCache>>,
    cache: Option<Res<PipelineCache>>,
    transparent: Option<Res<ViewSortedRenderPhases<Transparent3d>>>,
) {
    let Some(probe) = probe else { return };
    if probe.generation == *seen {
        return;
    }
    *seen = probe.generation;
    for (e, name) in &probe.chunks {
        let me = MainEntity::from(*e);
        let mesh_s = if meshes.as_ref().and_then(|m| m.mesh_asset_id(me)).is_some() { "render mesh ok" } else { "NO render mesh instance" };
        let mat_s = match materials.as_ref().and_then(|m| m.instances.get(&me)) {
            None => "NO material instance".to_owned(),
            Some(inst) => format!("material prepared {}", prepared.as_ref().is_some_and(|p| p.get(inst.asset_id).is_some())),
        };
        let pipes: Vec<String> = spec
            .as_ref()
            .map(|s| {
                s.values()
                    .filter_map(|view| view.get(&me))
                    .map(|id| match cache.as_ref().map(|c| c.get_render_pipeline_state(*id)) {
                        Some(CachedPipelineState::Ok(_)) => "ok".to_owned(),
                        Some(CachedPipelineState::Err(err)) => format!("ERR {err}"),
                        Some(CachedPipelineState::Queued) => "queued".to_owned(),
                        Some(CachedPipelineState::Creating(_)) => "creating".to_owned(),
                        None => "?".to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let views = transparent.as_ref().map_or(0, |t| t.values().count());
        let queued = transparent.as_ref().map_or(0, |t| t.values().filter(|p| p.items.keys().any(|(_, m)| *m == me)).count());
        info!("water probe: {name} ({e}): {mesh_s}; {mat_s}; pipelines [{}]; Transparent3d in {queued} of {views} view(s)", pipes.join(", "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The census initialises in a World without query conflicts and runs with nothing loaded.
    #[test]
    fn census_initialises() {
        let mut world = World::new();
        world.init_resource::<Time<Real>>();
        world.init_resource::<Waters>();
        world.init_resource::<WaterProbe>();
        let mut schedule = Schedule::default();
        schedule.add_systems(census);
        schedule.initialize(&mut world).expect("census initialises");
        schedule.run(&mut world);
        assert!(world.resource::<WaterProbe>().chunks.is_empty());
    }
}
