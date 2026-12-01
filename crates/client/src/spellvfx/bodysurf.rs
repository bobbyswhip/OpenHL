//! The body surface HL's spawn-on-body emitters sample (stream C, 2026-10-19).
//!
//! HL's skeletal-mesh data interface hands a spell's emitters the character's own skinned mesh:
//! Glacius' `Glacius_OnSkeleton_*` ice, Incendio / Confringo / Flipendo `TargetAttached`, Levioso's
//! `AttachToTarget` spawn on its triangles, along its normals. Our Niagara runtime used to get a
//! strung mesh through the skeleton's joints (`hlassets::niagara::gpu::SkelMesh::new`): particles
//! along the bones, inside the body. Here a subset of the body's real triangles (every skinned mesh
//! under it, shared out by triangle count) is CPU-skinned each frame (linear blend, Bevy's joint
//! matrices) into the effect owner's space, and the DI builds its mesh from those triangles
//! (`SkelMesh::from_surface`).
//!
//! `OPENHL_SPELLVFX_BODY_SURFACE=0`: the joints again. Meshes whose CPU data was dropped after
//! upload (`RENDER_WORLD`-only) are skipped; a body without any falls back to its joints.

use bevy::{
    mesh::{
        Indices, VertexAttributeValues,
        skinning::{SkinnedMesh, SkinnedMeshInverseBindposes},
    },
    prelude::*,
};

/// Triangles sampled per body (all its skinned meshes together).
pub const SURFACE_TRIS: usize = 384;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_BODY_SURFACE").is_ok_and(|v| v.trim() == "0"))
}

/// A surface in the owner's space (UE cm): points, their normals, triangles over the points.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surface {
    pub points: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tris: Vec<[u32; 3]>,
}

/// Every `k`-th of a mesh's `tri_count` triangles so that at most `max` are taken (evenly through
/// the index buffer, so every part of the mesh keeps some).
pub fn pick_triangles(tri_count: usize, max: usize) -> Vec<usize> {
    if tri_count == 0 || max == 0 {
        return vec![];
    }
    let step = tri_count.div_ceil(max).max(1);
    (0..tri_count).step_by(step).take(max).collect()
}

/// Linear-blend skinning of one vertex with Bevy's joint matrices (joint world x inverse bind).
pub fn skin(p: Vec3, n: Vec3, joints: [u16; 4], weights: [f32; 4], mats: &[Mat4]) -> (Vec3, Vec3) {
    let mut m = Mat4::ZERO;
    let mut total = 0.0;
    for (j, w) in joints.iter().zip(weights) {
        if w <= 0.0 {
            continue;
        }
        let Some(jm) = mats.get(*j as usize) else { continue };
        m += *jm * w;
        total += w;
    }
    if total <= 1e-6 {
        return (p, n);
    }
    let m = m * (1.0 / total);
    (m.transform_point3(p), m.transform_vector3(n).normalize_or(n))
}

/// One skinned mesh's share of the surface, in world space (Bevy metres).
fn mesh_part(mesh: &Mesh, mats: &[Mat4], max: usize, out_p: &mut Vec<Vec3>, out_n: &mut Vec<Vec3>, out_t: &mut Vec<[u32; 3]>) -> Option<()> {
    // `RENDER_WORLD`-only meshes have no CPU data (every plain accessor panics on them).
    if mesh.try_contains_attribute(Mesh::ATTRIBUTE_POSITION).is_err() {
        return None;
    }
    let Some(VertexAttributeValues::Float32x3(pos)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION) else { return None };
    let nrm = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(VertexAttributeValues::Float32x3(n)) if n.len() == pos.len() => Some(n),
        _ => None,
    };
    let joints: Vec<[u16; 4]> = match mesh.attribute(Mesh::ATTRIBUTE_JOINT_INDEX)? {
        VertexAttributeValues::Uint16x4(j) => j.clone(),
        VertexAttributeValues::Uint8x4(j) => j.iter().map(|j| j.map(u16::from)).collect(),
        _ => return None,
    };
    let Some(VertexAttributeValues::Float32x4(weights)) = mesh.attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT) else { return None };
    if joints.len() != pos.len() || weights.len() != pos.len() {
        return None;
    }
    let index = |i: usize| -> Option<usize> {
        match mesh.indices()? {
            Indices::U16(v) => v.get(i).map(|x| *x as usize),
            Indices::U32(v) => v.get(i).map(|x| *x as usize),
        }
    };
    let tri_count = mesh.indices().map_or(pos.len() / 3, |i| i.len() / 3);
    let mut remap: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    for t in pick_triangles(tri_count, max) {
        let mut tri = [0u32; 3];
        for (k, slot) in tri.iter_mut().enumerate() {
            let v = if mesh.indices().is_some() { index(t * 3 + k)? } else { t * 3 + k };
            if v >= pos.len() {
                return None;
            }
            *slot = *remap.entry(v).or_insert_with(|| {
                let p = Vec3::from_array(pos[v]);
                let n = nrm.map_or(Vec3::Z, |n| Vec3::from_array(n[v]));
                let (wp, wn) = skin(p, n, joints[v], weights[v], mats);
                out_p.push(wp);
                out_n.push(wn);
                (out_p.len() - 1) as u32
            });
        }
        out_t.push(tri);
    }
    Some(())
}

/// The surface of every skinned mesh under `root` (depth 8), [`SURFACE_TRIS`] triangles shared
/// by triangle count, in the space of an owner at `owner_pos` (UE cm) turned by `owner_rot` (UE
/// quaternion), UE cm. `None` if no mesh under it has CPU data.
pub fn body_surface(
    root: Entity,
    owner_pos: [f32; 3],
    owner_rot: [f32; 4],
    children: &Query<&Children>,
    skins: &Query<(&SkinnedMesh, &Mesh3d)>,
    gts: &Query<&GlobalTransform>,
    meshes: &Assets<Mesh>,
    binds: &Assets<SkinnedMeshInverseBindposes>,
) -> Option<Surface> {
    let mut found: Vec<(&SkinnedMesh, &Mesh, usize)> = vec![];
    let mut stack = vec![(root, 0u32)];
    while let Some((e, depth)) = stack.pop() {
        if let Ok((s, m)) = skins.get(e)
            && let Some(mesh) = meshes.get(&m.0)
            && mesh.try_contains_attribute(Mesh::ATTRIBUTE_POSITION).is_ok()
        {
            let tris = mesh.indices().map_or(mesh.count_vertices() / 3, |i| i.len() / 3);
            if tris > 0 {
                found.push((s, mesh, tris));
            }
        }
        if depth < 8
            && let Ok(c) = children.get(e)
        {
            stack.extend(c.iter().map(|x| (x, depth + 1)));
        }
    }
    let total: usize = found.iter().map(|f| f.2).sum();
    if total == 0 {
        return None;
    }
    let (mut p, mut n, mut t) = (vec![], vec![], vec![]);
    for (skin, mesh, tris) in found {
        let Some(ib) = binds.get(&skin.inverse_bindposes) else { continue };
        let mats: Vec<Mat4> = skin.joints.iter().zip(ib.iter()).map(|(j, b)| gts.get(*j).map_or(Mat4::IDENTITY, |g| g.to_matrix()) * *b).collect();
        let share = ((SURFACE_TRIS * tris) as f32 / total as f32).round().max(1.0) as usize;
        let (base, before) = (p.len() as u32, t.len());
        let (mut mp, mut mn, mut mt) = (vec![], vec![], vec![]);
        if mesh_part(mesh, &mats, share, &mut mp, &mut mn, &mut mt).is_some() {
            p.extend(mp);
            n.extend(mn);
            t.extend(mt.into_iter().map(|tri: [u32; 3]| tri.map(|i| i + base)));
        }
        debug_assert!(t.len() >= before);
    }
    if t.is_empty() || p.len() < 3 {
        return None;
    }
    Some(to_owner(&p, &n, t, owner_pos, owner_rot))
}

/// World (Bevy m) points / normals into an owner's space (UE cm, axes swapped as `to_ue`).
pub fn to_owner(p: &[Vec3], n: &[Vec3], tris: Vec<[u32; 3]>, owner_pos: [f32; 3], owner_rot: [f32; 4]) -> Surface {
    let inv = Quat::from_xyzw(-owner_rot[0], -owner_rot[1], -owner_rot[2], owner_rot[3]);
    let ue = |v: Vec3| Vec3::new(v.x, v.z, v.y);
    let points = p.iter().map(|w| (inv * (ue(*w) * 100.0 - Vec3::from_array(owner_pos))).to_array()).collect();
    let normals = n.iter().map(|w| (inv * ue(*w)).normalize_or(Vec3::Z).to_array()).collect();
    Surface { points, normals, tris }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Triangle picks spread through the buffer and cap at the budget.
    #[test]
    fn picks_evenly() {
        assert_eq!(pick_triangles(10, 4), vec![0, 3, 6, 9]);
        assert_eq!(pick_triangles(3, 100), vec![0, 1, 2]);
        assert!(pick_triangles(0, 10).is_empty());
        let big = pick_triangles(100_000, SURFACE_TRIS);
        assert!(big.len() <= SURFACE_TRIS && big.len() > SURFACE_TRIS - 2 && *big.last().unwrap() > 99_000);
    }

    /// Linear blend: a vertex weighted half to a joint moved 1 m up lands 0.5 m up; normals turn
    /// with the joints; unweighted vertices stay.
    #[test]
    fn skins_like_bevy() {
        let mats = [Mat4::IDENTITY, Mat4::from_translation(Vec3::Y), Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2)];
        let (p, _) = skin(Vec3::ZERO, Vec3::Z, [0, 1, 0, 0], [0.5, 0.5, 0.0, 0.0], &mats);
        assert!(p.distance(Vec3::Y * 0.5) < 1e-6);
        let (_, n) = skin(Vec3::ZERO, Vec3::X, [2, 0, 0, 0], [1.0, 0.0, 0.0, 0.0], &mats);
        assert!(n.distance(Vec3::Y) < 1e-6);
        assert_eq!(skin(Vec3::ONE, Vec3::Z, [0; 4], [0.0; 4], &mats), (Vec3::ONE, Vec3::Z));
    }

    /// A skinned triangle mesh becomes the owner-space surface (UE cm, Z up), its normals out.
    #[test]
    fn mesh_becomes_owner_space_surface() {
        let mut m = Mesh::new(bevy::mesh::PrimitiveTopology::TriangleList, bevy::asset::RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 4]);
        m.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[0, 0, 0, 0]; 4]));
        m.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, vec![[1.0, 0.0, 0.0, 0.0]; 4]);
        m.insert_indices(Indices::U16(vec![0, 1, 2, 0, 2, 3]));
        let (mut p, mut n, mut t) = (vec![], vec![], vec![]);
        // The joint lifts the mesh 2 m.
        mesh_part(&m, &[Mat4::from_translation(Vec3::Y * 2.0)], 10, &mut p, &mut n, &mut t).unwrap();
        assert_eq!(t, vec![[0, 1, 2], [0, 2, 3]]);
        assert_eq!(p.len(), 4);
        let s = to_owner(&p, &n, t, [0.0, 0.0, 100.0], [0.0, 0.0, 0.0, 1.0]);
        // Bevy (0, 2, 0) m = UE (0, 0, 200) cm, minus the owner's 1 m.
        assert!(Vec3::from_array(s.points[0]).distance(Vec3::new(0.0, 0.0, 100.0)) < 1e-3);
        // Bevy +Z normal = UE +Y.
        assert!(Vec3::from_array(s.normals[0]).distance(Vec3::Y) < 1e-6);
        let topo = hlassets::niagara::gpu::BodyTopo { normals: s.normals.clone(), tris: s.tris.clone() };
        assert!(topo.fits(s.points.len()));
        // A render-only mesh (no CPU data) gives nothing.
        let empty = Mesh::new(bevy::mesh::PrimitiveTopology::TriangleList, bevy::asset::RenderAssetUsages::default());
        assert!(mesh_part(&empty, &[], 10, &mut vec![], &mut vec![], &mut vec![]).is_none());
    }
}
