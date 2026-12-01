//! OpenHL patch (docs/design/render-performance.md, round 5): cached world-space bounding spheres.
//!
//! Bevy's culling passes (camera, sun cascades, each shadowed point / spot light) each walk every
//! mesh entity and rebuild its world bounding sphere from `GlobalTransform` (48 bytes) and `Aabb`
//! (32 bytes) before the first test. With ~200k entities a pass streams ~20 MB, and the passes are
//! bound by memory bandwidth, not arithmetic (`examples/visbench.rs`: 28 threads only ~5× faster
//! than one). UE keeps a packed bounds array per primitive for the same reason. [`CullSphere`] is
//! that array as a 16-byte component, refreshed by [`update_cull_spheres`] when the transform or
//! bounds change; the passes test it first and touch `GlobalTransform` / `Aabb` only for entities
//! that pass (their exact OBB test is unchanged, so results equal Bevy's). An entity whose
//! transform or bounds changed since the pass last ran recomputes the sphere itself, so a stale
//! sphere is never used. Off with [`super::FAST_CULL`] (`OPENHL_BEVY_FAST_CULL=0`).

use bevy_ecs::prelude::*;
use bevy_math::{Vec3A, Vec4};
use bevy_transform::components::GlobalTransform;

use crate::primitives::{Aabb, Sphere};

/// World-space bounding sphere of a mesh entity (xyz = centre, w = radius; w < 0 = not computed).
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct CullSphere(pub Vec4);

impl Default for CullSphere {
    fn default() -> Self {
        CullSphere(Vec4::new(0.0, 0.0, 0.0, -1.0))
    }
}

impl CullSphere {
    /// The sphere Bevy's camera culling derives from `transform` and `aabb`.
    #[inline]
    pub fn compute(transform: &GlobalTransform, aabb: &Aabb) -> Sphere {
        Sphere {
            center: transform.affine().transform_point3a(aabb.center),
            radius: transform.radius_vec3a(aabb.half_extents),
        }
    }

    /// The cached sphere when it is current (`stale` = the transform or bounds changed since the
    /// caller last ran), else a freshly computed one.
    #[inline]
    pub fn get(this: Option<&CullSphere>, stale: bool, transform: &GlobalTransform, aabb: &Aabb) -> Sphere {
        match this {
            Some(s) if !stale && s.0.w >= 0.0 => Sphere { center: Vec3A::from_vec4(s.0), radius: s.0.w },
            _ => Self::compute(transform, aabb),
        }
    }
}

/// Refreshes the [`CullSphere`] of every mesh whose transform or bounds changed (or that just got
/// one). Runs after the bounds are calculated, before any culling pass.
#[allow(clippy::type_complexity)]
pub fn update_cull_spheres(
    mut q: Query<
        (&GlobalTransform, &Aabb, &mut CullSphere),
        Or<(Changed<GlobalTransform>, Changed<Aabb>, Added<CullSphere>)>,
    >,
) {
    // Also while `FAST_CULL` is off, so the cache is current when it is switched back on.
    q.par_iter_mut().for_each(|(transform, aabb, mut sphere)| {
        let s = CullSphere::compute(transform, aabb);
        sphere.0 = s.center.extend(s.radius);
    });
}
