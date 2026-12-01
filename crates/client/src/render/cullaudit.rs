//! Renderer-side "invisible, not missing" diagnostics (docs/design/asset-gaps.md):
//!
//! - `OPENHL_NO_FRUSTUM_CULL=1`: every mesh entity gets `NoFrustumCulling` (stale / bind-pose
//!   AABBs of skinned meshes, merged cells, offset pivots can't cull it).
//! - `OPENHL_NO_VIS_RANGE=1`: every `VisibilityRange` is removed (LOD / HL cull distances never
//!   hide anything; all LODs of a mesh then draw at once — diagnostic only).
//! - `OPENHL_CULL_AUDIT=1`: every 5 s, logs the mesh entities within 40 m in front of the camera
//!   that are visible by hierarchy (`InheritedVisibility`) but were not drawn this frame
//!   (`ViewVisibility` false), by material / name, with whether they carry a `VisibilityRange`.

use bevy::camera::visibility::{NoFrustumCulling, VisibilityRange};
use bevy::gltf::GltfMaterialName;
use bevy::prelude::*;

fn env_on(k: &str) -> bool {
    std::env::var(k).is_ok_and(|v| v == "1")
}

pub struct CullAuditPlugin;

impl Plugin for CullAuditPlugin {
    fn build(&self, app: &mut App) {
        if env_on("OPENHL_NO_FRUSTUM_CULL") {
            info!("render: OPENHL_NO_FRUSTUM_CULL=1 (no frustum culling on any mesh)");
            app.add_systems(PostUpdate, no_frustum_cull);
        }
        if env_on("OPENHL_NO_VIS_RANGE") {
            info!("render: OPENHL_NO_VIS_RANGE=1 (visibility ranges removed)");
            app.add_systems(PostUpdate, no_vis_range);
        }
        if env_on("OPENHL_CULL_AUDIT") {
            app.add_systems(Last, cull_audit);
        }
    }
}

fn no_frustum_cull(mut commands: Commands, q: Query<Entity, (Added<Mesh3d>, Without<NoFrustumCulling>)>) {
    for e in &q {
        commands.entity(e).insert(NoFrustumCulling);
    }
}

fn no_vis_range(mut commands: Commands, q: Query<Entity, Added<VisibilityRange>>) {
    for e in &q {
        commands.entity(e).remove::<VisibilityRange>();
    }
}

type AuditItem<'a> = (
    &'a GlobalTransform,
    &'a InheritedVisibility,
    &'a ViewVisibility,
    Option<&'a GltfMaterialName>,
    Option<&'a Name>,
    Option<&'a VisibilityRange>,
);

fn cull_audit(cams: Query<(&GlobalTransform, &Projection), With<Camera3d>>, q: Query<AuditItem, With<Mesh3d>>, mut last: Local<Option<f32>>, time: Res<Time>) {
    let now = time.elapsed_secs();
    if last.is_some_and(|t| now - t < 5.0) {
        return;
    }
    *last = Some(now);
    let Some((cam, proj)) = cams.iter().next() else { return };
    let half = match proj {
        Projection::Perspective(p) => (p.fov * 0.5 * p.aspect_ratio.max(1.0)).min(1.5),
        _ => 0.8,
    };
    let (pos, fwd) = (cam.translation(), cam.forward().as_vec3());
    let mut hidden: std::collections::BTreeMap<String, usize> = Default::default();
    let (mut n, mut ranged) = (0usize, 0usize);
    for (tf, inh, view, mat, name, range) in &q {
        let d = tf.translation() - pos;
        let dist = d.length();
        if !inh.get() || view.get() || dist > 40.0 || (dist > 2.0 && d.normalize().dot(fwd) < half.cos()) {
            continue;
        }
        // Another LOD's range (or HL's cull distance) excludes this distance: legitimately not drawn.
        if let Some(r) = range
            && (dist < r.start_margin.start || dist > r.end_margin.end)
        {
            continue;
        }
        n += 1;
        ranged += range.is_some() as usize;
        let label = mat.map(|m| m.0.clone()).or_else(|| name.map(|n| n.to_string())).unwrap_or_else(|| "?".into());
        *hidden.entry(label).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = hidden.into_iter().collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.1));
    info!("cull audit: {n} mesh(es) in view within 40 m not drawn although inside their visibility range ({ranged} ranged): {:?}", v.iter().take(12).collect::<Vec<_>>());
}
