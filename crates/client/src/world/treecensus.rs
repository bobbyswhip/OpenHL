//! Tree census (RC35 missing-trees hunt, off by default): `OPENHL_TREE_CENSUS=x,z,r[,substr|substr..]`
//! logs, every 3 s, the tier parts within `r` m (horizontal) of the Bevy point `x,z` whose material
//! name contains one of the substrings (default: trees: pine, ash, birch, spruce, tree): per
//! (material, state) counts, where state = parked (`Disabled`) / `Visibility` / inherited /
//! `ViewVisibility` / range contains the camera distance / material applied / `Aabb`. The nearest
//! [`SAMPLES`] in-range parts in front of the camera also go to the render world, which reports per
//! part: render mesh instance, LOD index in `RenderVisibilityRanges`, material instance, pipeline
//! state and phase bins (`tree probe:` lines; same checks as `terrain::probe`).

use std::collections::BTreeMap;

use bevy::{
    camera::{primitives::Aabb, visibility::VisibilityRange},
    core_pipeline::{
        core_3d::{AlphaMask3d, Opaque3d},
        prepass::Opaque3dPrepass,
    },
    ecs::{entity_disabling::Disabled, query::Allow},
    gltf::GltfMaterialName,
    pbr::{RenderMaterialInstances, RenderMeshInstances, SpecializedMaterialPipelineCache},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        extract_resource::{ExtractResource, ExtractResourcePlugin},
        render_phase::{BinnedPhaseItem, ViewBinnedRenderPhases},
        render_resource::{CachedPipelineState, PipelineCache},
        sync_world::MainEntity,
        view::RenderVisibilityRanges,
    },
};

use super::tier::TierMember;
use crate::hlmaterial::HlApplied;

/// Parts sent to the render world per census.
const SAMPLES: usize = 24;

/// (x, z, radius, material substrings) from `OPENHL_TREE_CENSUS`.
fn config() -> Option<&'static (f32, f32, f32, Vec<String>)> {
    static V: std::sync::OnceLock<Option<(f32, f32, f32, Vec<String>)>> = std::sync::OnceLock::new();
    V.get_or_init(|| parse(&std::env::var("OPENHL_TREE_CENSUS").ok()?)).as_ref()
}

fn parse(s: &str) -> Option<(f32, f32, f32, Vec<String>)> {
    let mut it = s.split(',');
    let x = it.next()?.trim().parse().ok()?;
    let z = it.next()?.trim().parse().ok()?;
    let r = it.next()?.trim().parse().ok()?;
    let subs: Vec<String> = it.next().map_or_else(
        || ["pine", "ash", "birch", "spruce", "tree"].map(str::to_owned).to_vec(),
        |s| s.split('|').map(|x| x.trim().to_ascii_lowercase()).filter(|x| !x.is_empty()).collect(),
    );
    Some((x, z, r, subs))
}

/// The parts the last census sampled (main world -> render world).
#[derive(Resource, Clone, Default, ExtractResource)]
pub struct TreeProbe {
    pub generation: u32,
    pub parts: Vec<(Entity, String)>,
}

pub(super) fn build(app: &mut App) {
    if config().is_none() {
        return;
    }
    app.init_resource::<TreeProbe>().add_plugins(ExtractResourcePlugin::<TreeProbe>::default()).add_systems(PostUpdate, census.after(bevy::camera::visibility::VisibilitySystems::CheckVisibility));
    if let Some(r) = app.get_sub_app_mut(RenderApp) {
        r.add_systems(Render, report.in_set(RenderSystems::Cleanup));
    }
}

type Parts<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static GlobalTransform,
        &'static GltfMaterialName,
        Option<&'static VisibilityRange>,
        &'static Visibility,
        &'static InheritedVisibility,
        &'static ViewVisibility,
        Has<Disabled>,
        Has<HlApplied>,
        Option<&'static Aabb>,
    ),
    (With<TierMember>, With<Mesh3d>, Allow<Disabled>),
>;

fn census(parts: Parts, cams: Query<&GlobalTransform, With<Camera3d>>, time: Res<Time<Real>>, mut at: Local<f32>, mut probe: ResMut<TreeProbe>) {
    let Some((x, z, r, subs)) = config() else { return };
    let now = time.elapsed_secs();
    if now - *at < 3.0 {
        return;
    }
    *at = now;
    let Some(cam) = cams.iter().next() else { return };
    let (cp, fwd) = (cam.translation(), cam.forward().as_vec3());
    let mut groups: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut samples: Vec<(f32, Entity, String)> = vec![];
    for (e, tf, name, range, vis, inh, view, parked, applied, aabb) in &parts {
        let p = tf.translation();
        if Vec2::new(p.x - x, p.z - z).length() > *r {
            continue;
        }
        let lname = name.0.to_ascii_lowercase();
        if !subs.iter().any(|s| lname.contains(s.as_str())) {
            continue;
        }
        let d = p.distance(cp);
        let in_range = range.is_none_or(|r| d >= r.start_margin.start && d <= r.end_margin.end);
        let state = format!(
            "{} vis {:?} inh {} view {} in_range {} mat {} aabb {}",
            if parked { "PARKED" } else { "live" },
            vis,
            inh.get(),
            view.get(),
            in_range,
            applied,
            aabb.is_some()
        );
        *groups.entry((name.0.clone(), state)).or_default() += 1;
        if !parked && in_range && (p - cp).dot(fwd) > 0.0 {
            let ab = aabb.map_or("-".to_owned(), |a| format!("c {:.1?} h {:.1?}", Vec3::from(a.center), Vec3::from(a.half_extents)));
            samples.push((d, e, format!("{} d {d:.0} range {:?} view {} aabb {ab}", name.0, range.map(|r| (r.start_margin.clone(), r.end_margin.clone())), view.get())));
        }
    }
    info!("tree census: cam ({:.1}, {:.1}, {:.1}) fwd ({:.2}, {:.2}, {:.2}), {} group(s)", cp.x, cp.y, cp.z, fwd.x, fwd.y, fwd.z, groups.len());
    for ((m, s), n) in &groups {
        info!("tree census:   {n:5} {m} | {s}");
    }
    samples.sort_by(|a, b| a.0.total_cmp(&b.0));
    probe.generation = probe.generation.wrapping_add(1);
    probe.parts = samples.into_iter().take(SAMPLES).map(|(_, e, s)| (e, s)).collect();
}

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
    probe: Option<Res<TreeProbe>>,
    mut seen: Local<u32>,
    meshes: Option<Res<RenderMeshInstances>>,
    ranges: Option<Res<RenderVisibilityRanges>>,
    materials: Option<Res<RenderMaterialInstances>>,
    pipelines: (Option<Res<SpecializedMaterialPipelineCache>>, Option<Res<PipelineCache>>),
    phases: (Option<Res<ViewBinnedRenderPhases<Opaque3d>>>, Option<Res<ViewBinnedRenderPhases<AlphaMask3d>>>, Option<Res<ViewBinnedRenderPhases<Opaque3dPrepass>>>),
) {
    let Some(probe) = probe else { return };
    if probe.generation == *seen {
        return;
    }
    *seen = probe.generation;
    let (spec, cache) = pipelines;
    let (opaque, mask, pre) = phases;
    for (e, what) in &probe.parts {
        let me = MainEntity::from(*e);
        let mesh = meshes.as_ref().and_then(|m| m.mesh_asset_id(me)).map_or("NO render mesh instance".to_owned(), |id| format!("mesh {id:?}"));
        let lod = ranges.as_ref().map_or("-".to_owned(), |r| format!("{:?} crossfade {}", r.lod_index_for_entity(me), r.entity_has_crossfading_visibility_ranges(me)));
        let mat = materials.as_ref().and_then(|m| m.instances.get(&me)).map_or("NO material instance", |_| "material ok");
        let pipe: Vec<String> = spec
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
        info!(
            "tree probe: {what} ({e}): {mesh}; lod {lod}; {mat}; pipelines [{}]; {}; {}; {}",
            pipe.join(", "),
            binned("Opaque3d", opaque.as_deref(), &me),
            binned("AlphaMask3d", mask.as_deref(), &me),
            binned("Opaque3dPrepass", pre.as_deref(), &me),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config() {
        let (x, z, r, s) = parse("-131.4,-1107.5,120").unwrap();
        assert_eq!((x, z, r), (-131.4, -1107.5, 120.0));
        assert!(s.contains(&"pine".to_owned()));
        assert_eq!(parse("1,2,3,LargePine|Ash").unwrap().3, vec!["largepine".to_owned(), "ash".to_owned()]);
        assert!(parse("1,2").is_none());
    }

    #[test]
    fn census_initialises() {
        let mut world = World::new();
        world.init_resource::<TreeProbe>();
        world.init_resource::<Time<Real>>();
        let mut s = Schedule::default();
        s.add_systems(census);
        s.initialize(&mut world).expect("census initialises");
        s.run(&mut world);
    }
}
