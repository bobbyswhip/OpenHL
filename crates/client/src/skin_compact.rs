//! Skins over Bevy's 256-joint limit (`bevy_pbr::MAX_JOINTS`: one 256-matrix
//! uniform per skinned mesh). HL creature rigs exceed it (hippogriff: 263
//! joints), but most of those are sockets / IK / twist helpers that no vertex is
//! weighted to (the hippogriff mesh uses 219). So every over-limit skinned mesh
//! is rewritten once to the joints it actually uses: vertex joint indices are
//! remapped, the inverse bind poses and the joint entity list are cut to match.
//! The rest of the skeleton keeps animating (it is just not uploaded).
//!
//! Results are cached per (mesh, bind poses) asset pair, so every instance of a
//! creature shares one compacted mesh. A mesh that really weights more than 256
//! joints is left alone with a warning (it would need splitting by triangle).

use std::collections::HashMap;

use bevy::{
    asset::AssetId,
    mesh::{
        VertexAttributeValues,
        skinning::{SkinnedMesh, SkinnedMeshInverseBindposes},
    },
    prelude::*,
};

/// Bevy's per-skin joint limit.
pub const MAX_JOINTS: usize = 256;

pub struct SkinCompactPlugin;

impl Plugin for SkinCompactPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CompactCache>().add_systems(PostUpdate, compact_skins.before(bevy::transform::TransformSystems::Propagate));
    }
}

/// Checked (compacted or already within the limit).
#[derive(Component)]
struct SkinChecked;

type Key = (AssetId<Mesh>, AssetId<SkinnedMeshInverseBindposes>);
type Compacted = Option<(Handle<Mesh>, Handle<SkinnedMeshInverseBindposes>, Vec<usize>)>;

#[derive(Resource, Default)]
struct CompactCache {
    /// Compacted mesh + bind poses + kept joint indices; `None` = can't compact.
    done: HashMap<Key, Compacted>,
}

fn compact_skins(
    mut commands: Commands,
    mut cache: ResMut<CompactCache>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut poses: ResMut<Assets<SkinnedMeshInverseBindposes>>,
    mut q: Query<(Entity, &mut SkinnedMesh, &mut Mesh3d), Without<SkinChecked>>,
) {
    for (e, mut skin, mut mesh3d) in &mut q {
        if skin.joints.len() <= MAX_JOINTS {
            commands.entity(e).insert(SkinChecked);
            continue;
        }
        let key = (mesh3d.id(), skin.inverse_bindposes.id());
        if let std::collections::hash_map::Entry::Vacant(slot) = cache.done.entry(key) {
            // Wait for both assets.
            let (Some(mesh), Some(ibp)) = (meshes.get(&mesh3d.0), poses.get(&skin.inverse_bindposes)) else { continue };
            let result = compact(mesh, ibp, skin.joints.len()).map(|(m, p, kept)| (meshes.add(m), poses.add(p), kept));
            match &result {
                Some((_, _, kept)) => info!("skin: {} joints -> {} weighted (compacted for the {MAX_JOINTS}-joint limit)", skin.joints.len(), kept.len()),
                None => warn!("skin: {} joints and more than {MAX_JOINTS} of them weighted; left as is (won't render)", skin.joints.len()),
            }
            slot.insert(result);
        }
        if let Some(Some((m, p, kept))) = cache.done.get(&key) {
            let joints: Vec<Entity> = kept.iter().map(|&i| skin.joints[i]).collect();
            skin.joints = joints;
            skin.inverse_bindposes = p.clone();
            mesh3d.0 = m.clone();
        }
        commands.entity(e).insert(SkinChecked);
    }
}

fn compact(mesh: &Mesh, ibp: &SkinnedMeshInverseBindposes, n_joints: usize) -> Option<(Mesh, SkinnedMeshInverseBindposes, Vec<usize>)> {
    let weights: Vec<[f32; 4]> = match mesh.attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT)? {
        VertexAttributeValues::Float32x4(w) => w.clone(),
        _ => return None,
    };
    let indices: Vec<[u16; 4]> = match mesh.attribute(Mesh::ATTRIBUTE_JOINT_INDEX)? {
        VertexAttributeValues::Uint16x4(j) => j.clone(),
        _ => return None,
    };
    let mut remap = vec![u16::MAX; n_joints];
    let mut kept: Vec<usize> = vec![];
    for (j, w) in indices.iter().zip(&weights) {
        for k in 0..4 {
            let i = j[k] as usize;
            if w[k] > 0.0 && i < n_joints && remap[i] == u16::MAX {
                remap[i] = kept.len() as u16;
                kept.push(i);
            }
        }
    }
    if kept.is_empty() || kept.len() > MAX_JOINTS {
        return None;
    }
    let new_indices: Vec<[u16; 4]> = indices
        .iter()
        .zip(&weights)
        .map(|(j, w)| std::array::from_fn(|k| if w[k] > 0.0 && (j[k] as usize) < n_joints { remap[j[k] as usize] } else { 0 }))
        .collect();
    let mut m = mesh.clone();
    m.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(new_indices));
    let p: Vec<Mat4> = kept.iter().map(|&i| ibp.get(i).copied().unwrap_or(Mat4::IDENTITY)).collect();
    Some((m, SkinnedMeshInverseBindposes::from(p), kept))
}
