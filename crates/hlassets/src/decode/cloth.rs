//! HL's robe cloth: the Chaos clothing on a skeletal mesh (`UClothingAssetCommon` exports listed by the
//! mesh's `MeshClothingAssets`), the configs that parameterise it (`ChaosClothConfig`,
//! `ChaosClothSharedSimConfig`) and the collision bodies of its physics asset.
//!
//! Research (2026-10-20, `examples/cloth_probe.rs` on `SK_hum_f_robe_sturobe01_master_clothjoint`): a
//! student robe carries three clothing assets, `hood` (54 sim vertices), `robe` (266: the skirt and
//! coat tails) and `sleeves_0`. Each render section that is cloth (`FSkelMeshRenderSection::
//! ClothMappingData`, read by `skeletalmesh`) names its asset (`CorrespondClothAssetIndex`) and maps
//! every render vertex onto a sim-mesh triangle (barycentric position / normal / tangent plus a
//! distance along the interpolated normal). The sim mesh is skinned to `UsedBoneNames` (up to 12
//! influences, `BoneData`), and its per-vertex weight maps (`WeightMaps`, keyed by
//! `EWeightMapTargetCommon`): 1 `MaxDistance` (cm a particle may leave its skinned position; 0 =
//! kinematic), 2 `BackstopDistance`, 3 `BackstopRadius`, 4 `AnimDriveStiffness` multiplier.
//! Collision is the clothing's own physics asset (`F_Robe_StuRobe01_PhysicsAsset`: capsules on Hips,
//! Spine1/2, forearms, up-legs and legs), plus `CollisionData` (empty on HL's robes).
//!
//! Values are returned as authored: UE space (left-handed, Z up), centimetres, the mesh's component
//! space for sim vertices and the body's bone space for collision shapes.

use anyhow::{Context, Result};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::Object;

/// `UChaosClothConfig` (UE4.27 defaults where HL leaves a field unset) plus the shared sim config.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothConfig {
    /// kg/m² (`Density`), uniform-mass mode.
    pub density: f32,
    pub edge_stiffness: f32,
    pub bending_stiffness: f32,
    /// `TetherStiffness` (Low, High), weighted by the max-distance map.
    pub tether_stiffness: [f32; 2],
    /// `LimitScale`: tether slack.
    pub limit_scale: f32,
    /// cm.
    pub collision_thickness: f32,
    pub friction: f32,
    pub damping: f32,
    pub gravity_scale: f32,
    /// `AnimDriveStiffness` (Low, High), weighted by the anim-drive map.
    pub anim_drive_stiffness: [f32; 2],
    pub linear_velocity_scale: [f32; 3],
    pub angular_velocity_scale: f32,
    pub fictitious_angular_scale: f32,
    /// `ChaosClothSharedSimConfig`.
    pub iterations: u32,
    pub max_iterations: u32,
    pub subdivisions: u32,
}

impl Default for ClothConfig {
    fn default() -> Self {
        ClothConfig {
            density: 0.35,
            edge_stiffness: 1.0,
            bending_stiffness: 1.0,
            tether_stiffness: [1.0, 1.0],
            limit_scale: 1.0,
            collision_thickness: 1.0,
            friction: 0.2,
            damping: 0.01,
            gravity_scale: 1.0,
            anim_drive_stiffness: [0.0, 1.0],
            linear_velocity_scale: [0.75; 3],
            angular_velocity_scale: 0.75,
            fictitious_angular_scale: 1.0,
            iterations: 1,
            max_iterations: 10,
            subdivisions: 1,
        }
    }
}

/// One collision body: a capsule (`a`..`b`, radii `ra` / `rb`) or a sphere (`a == b`), bone space, cm.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothCollider {
    pub bone: String,
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub ra: f32,
    pub rb: f32,
}

/// The simulation mesh of one clothing LOD.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClothSimMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// Per vertex, cm (0 = kinematic).
    pub max_distance: Vec<f32>,
    pub backstop_distance: Vec<f32>,
    pub backstop_radius: Vec<f32>,
    pub anim_drive: Vec<f32>,
    /// Per vertex: (index into [`ClothAsset::bones`], weight), weights summing to ~1.
    pub influences: Vec<Vec<(u16, f32)>>,
}

/// One `UClothingAssetCommon`.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothAsset {
    pub name: String,
    /// `UsedBoneNames`: what the sim mesh is skinned to.
    pub bones: Vec<String>,
    /// The bone the simulation's local space follows (`ReferenceBoneIndex`, a mesh bone index).
    pub reference_bone: i32,
    pub config: ClothConfig,
    pub physics_asset: Option<String>,
    pub colliders: Vec<ClothCollider>,
    /// LOD 0 (HL authors the same sim mesh on every LOD).
    pub lod0: ClothSimMesh,
}

/// The clothing of a skeletal mesh, in `MeshClothingAssets` order (a section's
/// `cloth_asset` indexes this).
pub fn for_mesh(p: &Provider, mesh_package: &str) -> Result<Vec<ClothAsset>> {
    let h = p.header_by_path(mesh_package)?;
    let mi = (0..h.exports.len()).find(|&i| p.class_name(&h, i) == "SkeletalMesh").context("no SkeletalMesh export")?;
    let mesh = Object::load(p, h.clone(), mi)?;
    let Some(list) = mesh.props.array("MeshClothingAssets") else { return Ok(vec![]) };
    let mut out = vec![];
    for v in list {
        let Some(idx) = v.as_object().filter(|&i| i != 0) else { continue };
        let o = Object::load_ref(p, mesh.resolve(p, idx))?;
        let name = o.header.exports[o.index].name.clone();
        out.push(read_asset(p, &o, name)?);
    }
    Ok(out)
}

fn f(props: &Properties, name: &str) -> Option<f32> {
    props.f32(name)
}

fn weighted(props: &Properties, name: &str, def: [f32; 2]) -> [f32; 2] {
    match props.strukt(name) {
        Some(s) => [s.f32("Low").unwrap_or(def[0]), s.f32("High").unwrap_or(def[1])],
        None => def,
    }
}

fn floats(v: Option<&Value>) -> Vec<f32> {
    v.and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_f32().unwrap_or(0.0)).collect()).unwrap_or_default()
}

fn vectors(v: Option<&Value>) -> Vec<[f32; 3]> {
    v.and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_vector().unwrap_or([0.0; 3])).collect()).unwrap_or_default()
}

fn uint(v: &Value) -> Option<u64> {
    match v {
        Value::UInt(u) => Some(*u),
        Value::Int(i) if *i >= 0 => Some(*i as u64),
        Value::Byte(b) => Some(*b as u64),
        _ => None,
    }
}

/// `ChaosClothConfig` / `ChaosClothSharedSimConfig` properties over the defaults.
pub fn apply_config(c: &mut ClothConfig, props: &Properties) {
    if let Some(v) = f(props, "Density") {
        c.density = v;
    }
    if let Some(v) = f(props, "EdgeStiffness") {
        c.edge_stiffness = v;
    }
    if let Some(v) = f(props, "BendingStiffness") {
        c.bending_stiffness = v;
    }
    c.tether_stiffness = weighted(props, "TetherStiffness", c.tether_stiffness);
    if let Some(v) = f(props, "LimitScale") {
        c.limit_scale = v;
    }
    if let Some(v) = f(props, "CollisionThickness") {
        c.collision_thickness = v;
    }
    if let Some(v) = f(props, "FrictionCoefficient") {
        c.friction = v;
    }
    if let Some(v) = f(props, "DampingCoefficient") {
        c.damping = v;
    }
    if let Some(v) = f(props, "GravityScale") {
        c.gravity_scale = v;
    }
    c.anim_drive_stiffness = weighted(props, "AnimDriveStiffness", c.anim_drive_stiffness);
    if let Some(v) = props.vector("LinearVelocityScale") {
        c.linear_velocity_scale = v;
    }
    if let Some(v) = f(props, "AngularVelocityScale") {
        c.angular_velocity_scale = v;
    }
    if let Some(v) = f(props, "FictitiousAngularScale") {
        c.fictitious_angular_scale = v;
    }
    if let Some(v) = props.i32("IterationCount") {
        c.iterations = v.max(1) as u32;
    }
    if let Some(v) = props.i32("MaxIterationCount") {
        c.max_iterations = v.max(1) as u32;
    }
    if let Some(v) = props.i32("SubdivisionCount") {
        c.subdivisions = v.max(1) as u32;
    }
}

/// `FClothPhysicalMeshData` → [`ClothSimMesh`].
pub fn read_sim_mesh(pm: &Properties) -> ClothSimMesh {
    let positions = vectors(pm.get("Vertices"));
    let n = positions.len();
    let mut m = ClothSimMesh {
        normals: vectors(pm.get("Normals")),
        indices: pm.array("Indices").map(|a| a.iter().filter_map(uint).map(|u| u as u32).collect()).unwrap_or_default(),
        positions,
        ..Default::default()
    };
    if let Some(Value::Map(maps)) = pm.get("WeightMaps") {
        for (k, v) in maps {
            let vals = floats(v.as_struct().and_then(|s| s.get("Values")));
            if vals.len() != n {
                continue;
            }
            match uint(k) {
                Some(1) => m.max_distance = vals,
                Some(2) => m.backstop_distance = vals,
                Some(3) => m.backstop_radius = vals,
                Some(4) => m.anim_drive = vals,
                _ => {}
            }
        }
    }
    for list in [&mut m.max_distance, &mut m.backstop_distance, &mut m.backstop_radius, &mut m.anim_drive] {
        if list.len() != n {
            *list = vec![0.0; n];
        }
    }
    m.influences = pm
        .array("BoneData")
        .map(|a| {
            a.iter()
                .map(|b| {
                    let Some(s) = b.as_struct() else { return vec![] };
                    let k = s.i32("NumInfluences").unwrap_or(0).clamp(0, 12);
                    let mut inf: Vec<(u16, f32)> = (0..k)
                        .filter_map(|i| {
                            let bi = s.get_indexed("BoneIndices", i).and_then(uint)?;
                            let w = s.get_indexed("BoneWeights", i).and_then(Value::as_f32)?;
                            (w > 0.0).then_some((bi as u16, w))
                        })
                        .collect();
                    let sum: f32 = inf.iter().map(|x| x.1).sum();
                    if sum > 0.0 {
                        for x in &mut inf {
                            x.1 /= sum;
                        }
                    }
                    inf
                })
                .collect()
        })
        .unwrap_or_default();
    m.influences.resize(n, vec![]);
    m
}

fn read_asset(p: &Provider, o: &Object, name: String) -> Result<ClothAsset> {
    let props = &o.props;
    let bones: Vec<String> = props.array("UsedBoneNames").map(|a| a.iter().filter_map(|v| v.as_name().map(str::to_owned)).collect()).unwrap_or_default();
    let mut config = ClothConfig::default();
    if let Some(Value::Map(cfgs)) = props.get("ClothConfigs") {
        // The shared config first: the per-asset one is read over it.
        let mut cfgs: Vec<&(Value, Value)> = cfgs.iter().collect();
        cfgs.sort_by_key(|(k, _)| k.as_name() != Some("ChaosClothSharedSimConfig"));
        for (_, v) in cfgs {
            let Some(idx) = v.as_object().filter(|&i| i != 0) else { continue };
            if let Ok(c) = Object::load_ref(p, o.resolve(p, idx)) {
                apply_config(&mut config, &c.props);
            }
        }
    }
    let lod0 = props
        .array("LodData")
        .and_then(|a| a.first())
        .and_then(Value::as_struct)
        .and_then(|l| l.strukt("PhysicalMeshData"))
        .map(read_sim_mesh)
        .unwrap_or_default();
    let (physics_asset, colliders) = match props.object("PhysicsAsset").filter(|&i| i != 0) {
        Some(pa) => {
            let r = o.resolve(p, pa);
            let pkg = p.obj_package_path(r);
            let colliders = pkg.as_deref().map(|pk| physics_colliders(p, pk).unwrap_or_default()).unwrap_or_default();
            (pkg, colliders)
        }
        None => (None, vec![]),
    };
    Ok(ClothAsset { name, bones, reference_bone: props.i32("ReferenceBoneIndex").unwrap_or(0), config, physics_asset, colliders, lod0 })
}

/// The spheres, capsules and tapered capsules of a physics asset's bodies (bone space, cm).
pub fn physics_colliders(p: &Provider, package: &str) -> Result<Vec<ClothCollider>> {
    let h = p.header_by_path(package)?;
    let mut out = vec![];
    for j in 0..h.exports.len() {
        if p.class_name(&h, j) != "SkeletalBodySetup" {
            continue;
        }
        let b = Object::load(p, h.clone(), j)?;
        let Some(bone) = b.props.name("BoneName") else { continue };
        let Some(agg) = b.props.strukt("AggGeom") else { continue };
        out.extend(colliders_of(bone, agg));
    }
    Ok(out)
}

/// One body's `KAggregateGeom` → colliders.
pub fn colliders_of(bone: &str, agg: &Properties) -> Vec<ClothCollider> {
    let mut out = vec![];
    let elems = |name: &str| agg.array(name).unwrap_or(&[]).iter().filter_map(Value::as_struct).cloned().collect::<Vec<Properties>>();
    for s in elems("SphereElems") {
        let c = s.vector("Center").unwrap_or([0.0; 3]);
        let r = s.f32("Radius").unwrap_or(0.0);
        out.push(ClothCollider { bone: bone.to_owned(), a: c, b: c, ra: r, rb: r });
    }
    for (list, tapered) in [("SphylElems", false), ("TaperedCapsuleElems", true)] {
        for s in elems(list) {
            let c = s.vector("Center").unwrap_or([0.0; 3]);
            let rot = s.rotator("Rotation").unwrap_or([0.0; 3]);
            let len = s.f32("Length").unwrap_or(0.0);
            let (ra, rb) = if tapered { (s.f32("Radius0").unwrap_or(0.0), s.f32("Radius1").unwrap_or(0.0)) } else { (s.f32("Radius").unwrap_or(0.0), s.f32("Radius").unwrap_or(0.0)) };
            // The capsule's axis is its element frame's Z.
            let q = crate::cascade::sim::rotator_quat(rot[0], rot[1], rot[2]);
            let z = rotate(q, [0.0, 0.0, 1.0]);
            let h = len * 0.5;
            out.push(ClothCollider {
                bone: bone.to_owned(),
                a: [c[0] - z[0] * h, c[1] - z[1] * h, c[2] - z[2] * h],
                b: [c[0] + z[0] * h, c[1] + z[1] * h, c[2] + z[2] * h],
                ra,
                rb,
            });
        }
    }
    out
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let t = [2.0 * (y * v[2] - z * v[1]), 2.0 * (z * v[0] - x * v[2]), 2.0 * (x * v[1] - y * v[0])];
    [v[0] + w * t[0] + (y * t[2] - z * t[1]), v[1] + w * t[1] + (z * t[0] - x * t[2]), v[2] + w * t[2] + (x * t[1] - y * t[0])]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::Property;

    fn prop(name: &str, value: Value) -> Property {
        Property { name: name.into(), array_index: 0, value }
    }
    fn idx(name: &str, i: i32, value: Value) -> Property {
        Property { name: name.into(), array_index: i, value }
    }

    #[test]
    fn config_over_defaults() {
        let mut c = ClothConfig::default();
        let shared = Properties(vec![prop("IterationCount", Value::Int(1)), prop("MaxIterationCount", Value::Int(2)), prop("SubdivisionCount", Value::Int(2))]);
        let robe = Properties(vec![
            prop("BendingStiffness", Value::Float(0.0)),
            prop("TetherStiffness", Value::Struct { ty: "ChaosClothWeightedValue".into(), props: Properties(vec![prop("Low", Value::Float(0.7))]) }),
            prop("CollisionThickness", Value::Float(2.0)),
            prop("DampingCoefficient", Value::Float(0.2)),
        ]);
        apply_config(&mut c, &shared);
        apply_config(&mut c, &robe);
        assert_eq!((c.iterations, c.max_iterations, c.subdivisions), (1, 2, 2));
        assert_eq!(c.bending_stiffness, 0.0);
        assert_eq!(c.tether_stiffness, [0.7, 1.0], "High keeps its default");
        assert_eq!((c.collision_thickness, c.damping, c.edge_stiffness), (2.0, 0.2, 1.0));
    }

    #[test]
    fn sim_mesh_weight_maps_and_bones() {
        let wm = |vals: &[f32]| Value::Struct { ty: String::new(), props: Properties(vec![prop("Values", Value::Array(vals.iter().map(|v| Value::Float(*v)).collect()))]) };
        let bone = |a: u64, wa: f32, b: u64, wb: f32| Value::Struct {
            ty: "ClothVertBoneData".into(),
            props: Properties(vec![prop("NumInfluences", Value::Int(2)), idx("BoneIndices", 0, Value::UInt(a)), idx("BoneIndices", 1, Value::UInt(b)), idx("BoneWeights", 0, Value::Float(wa)), idx("BoneWeights", 1, Value::Float(wb))]),
        };
        let pm = Properties(vec![
            prop("Vertices", Value::Array(vec![Value::Vector([0.0; 3]), Value::Vector([1.0, 0.0, 0.0]), Value::Vector([0.0, 1.0, 0.0])])),
            prop("Indices", Value::Array(vec![Value::UInt(0), Value::UInt(1), Value::UInt(2)])),
            prop("WeightMaps", Value::Map(vec![(Value::UInt(1), wm(&[0.0, 10.0, 20.0])), (Value::UInt(2), wm(&[]))])),
            prop("BoneData", Value::Array(vec![bone(0, 1.0, 1, 0.0), bone(0, 0.6, 1, 0.2), bone(1, 1.0, 0, 0.0)])),
        ]);
        let m = read_sim_mesh(&pm);
        assert_eq!(m.positions.len(), 3);
        assert_eq!(m.indices, vec![0, 1, 2]);
        assert_eq!(m.max_distance, vec![0.0, 10.0, 20.0]);
        assert_eq!(m.backstop_distance, vec![0.0; 3], "an empty map reads as zeros");
        assert_eq!(m.influences[0], vec![(0, 1.0)]);
        assert!((m.influences[1][0].1 - 0.75).abs() < 1e-6, "weights renormalised: {:?}", m.influences[1]);
    }

    #[test]
    fn capsule_axis_is_element_z() {
        let agg = Properties(vec![prop(
            "SphylElems",
            Value::Array(vec![Value::Struct {
                ty: "KSphylElem".into(),
                props: Properties(vec![prop("Center", Value::Vector([10.0, 0.0, 0.0])), prop("Rotation", Value::Rotator([90.0, 0.0, 0.0])), prop("Radius", Value::Float(5.0)), prop("Length", Value::Float(20.0))]),
            }]),
        )]);
        let c = colliders_of("LeftUpLeg", &agg);
        assert_eq!(c.len(), 1);
        // Pitch 90: Z turns onto X.
        let d = [c[0].b[0] - c[0].a[0], c[0].b[1] - c[0].a[1], c[0].b[2] - c[0].a[2]];
        assert!((d[0].abs() - 20.0).abs() < 1e-3 && d[1].abs() < 1e-3 && d[2].abs() < 1e-3, "{d:?}");
        assert_eq!((c[0].ra, c[0].rb), (5.0, 5.0));
    }
}
