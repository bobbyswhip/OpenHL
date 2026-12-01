//! Render-world half of the terrain census (`terrain::census`): for the terrain chunks near the
//! camera, whether the render world holds what a draw needs — the render mesh instance, the GPU
//! mesh and its allocator slices, the material instance and its prepared bind group, then (r37)
//! the specialized pipeline per view and its compile state, and which phase bins the entity sits
//! in. render-32..36 A: `ol_hn_bg` LandscapeComponent_60 is visible, culled in and fully resident
//! in both worlds (the vendored mesh re-extract fix did not change it), yet nothing of it is on
//! screen, at any LOD.

use bevy::{
    core_pipeline::{
        core_3d::{AlphaMask3d, Opaque3d, Transparent3d},
        prepass::Opaque3dPrepass,
    },
    pbr::{PreparedMaterial, RenderMaterialInstances, RenderMeshInstances, SpecializedMaterialPipelineCache},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        erased_render_asset::ErasedRenderAssets,
        extract_resource::{ExtractResource, ExtractResourcePlugin},
        mesh::{RenderMesh, allocator::MeshAllocator},
        render_asset::RenderAssets,
        render_phase::{BinnedPhaseItem, ViewBinnedRenderPhases, ViewSortedRenderPhases},
        render_resource::{CachedPipelineState, PipelineCache},
        sync_world::MainEntity,
    },
};

/// The chunks the last census looked at (main world → render world).
#[derive(Resource, Clone, Default, ExtractResource)]
pub struct TerrainProbe {
    /// Bumped by every census; the render world reports once per generation.
    pub generation: u32,
    pub chunks: Vec<(Entity, String)>,
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<TerrainProbe>().add_plugins(ExtractResourcePlugin::<TerrainProbe>::default());
    if let Some(r) = app.get_sub_app_mut(RenderApp) {
        r.add_systems(Render, report.in_set(RenderSystems::Cleanup));
    }
}

/// `name: <state per view>` of one binned phase for `me` (cached with a bin, cached without one,
/// or absent).
fn binned<B: BinnedPhaseItem>(name: &str, phases: Option<&ViewBinnedRenderPhases<B>>, me: &MainEntity) -> String {
    let Some(p) = phases else { return format!("{name} -") };
    let states: Vec<String> = p
        .values()
        .map(|ph| match ph.openhl_bin_state(me) {
            None => "absent".to_owned(),
            Some(None) => "NO BIN".to_owned(),
            Some(Some(t)) => format!("{t:?}"),
        })
        .collect();
    format!("{name} [{}]", states.join(", "))
}

#[allow(clippy::too_many_arguments)]
fn report(
    probe: Option<Res<TerrainProbe>>,
    mut seen: Local<u32>,
    meshes: Option<Res<RenderMeshInstances>>,
    gpu_meshes: Option<Res<RenderAssets<RenderMesh>>>,
    allocator: Option<Res<MeshAllocator>>,
    materials: Option<Res<RenderMaterialInstances>>,
    prepared: Option<Res<ErasedRenderAssets<PreparedMaterial>>>,
    pipelines: (Option<Res<SpecializedMaterialPipelineCache>>, Option<Res<PipelineCache>>),
    phases: (Option<Res<ViewBinnedRenderPhases<Opaque3d>>>, Option<Res<ViewBinnedRenderPhases<AlphaMask3d>>>, Option<Res<ViewBinnedRenderPhases<Opaque3dPrepass>>>, Option<Res<ViewSortedRenderPhases<Transparent3d>>>),
) {
    let Some(probe) = probe else { return };
    if probe.generation == *seen {
        return;
    }
    *seen = probe.generation;
    let (spec, cache) = pipelines;
    let (opaque, mask, pre, transparent) = phases;
    for (e, name) in &probe.chunks {
        let me = MainEntity::from(*e);
        let mesh_id = meshes.as_ref().and_then(|m| m.mesh_asset_id(me));
        let mesh_s = match mesh_id {
            None => "NO render mesh instance".to_owned(),
            Some(id) => {
                let gpu = gpu_meshes.as_ref().and_then(|g| g.get(id)).map_or("NO RenderMesh".to_owned(), |m| format!("{} verts", m.vertex_count));
                let (v, i) = allocator.as_ref().map_or((None, None), |a| (a.mesh_vertex_slice(&id).map(|s| s.range), a.mesh_index_slice(&id).map(|s| s.range)));
                format!("mesh {gpu}, vertex slice {v:?}, index slice {i:?}")
            }
        };
        let mat_s = match materials.as_ref().and_then(|m| m.instances.get(&me)) {
            None => "NO material instance".to_owned(),
            Some(inst) => {
                let ready = prepared.as_ref().is_some_and(|p| p.get(inst.asset_id).is_some());
                format!("material prepared {ready}")
            }
        };
        // The specialized pipeline per view, and whether it compiled.
        let pipe_s: Vec<String> = spec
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
        let in_transparent = transparent.as_ref().map_or(0, |t| t.values().filter(|p| p.items.keys().any(|(_, m)| *m == me)).count());
        info!(
            "terrain probe: {name} ({e}): {mesh_s}; {mat_s}; pipelines [{}]; {}; {}; {}; Transparent3d in {in_transparent} view(s)",
            pipe_s.join(", "),
            binned("Opaque3d", opaque.as_deref(), &me),
            binned("AlphaMask3d", mask.as_deref(), &me),
            binned("Opaque3dPrepass", pre.as_deref(), &me),
        );
    }
}
