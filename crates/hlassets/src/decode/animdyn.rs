//! HL's secondary motion on character pieces: the `AnimDynamics` nodes of a skeletal mesh's
//! post-process AnimBP (`USkeletalMesh::PostProcessAnimBlueprint`).
//!
//! Research (2026-10-18, `openhl assets props` over all 111 human hair / clothing / hat AnimBPs):
//! hair, hats, dresses, scarves, hoods, tassels, bags and feathers swing through
//! `FAnimNode_AnimDynamics` (483 nodes in 78 AnimBPs; 6 `Trail` and 6 `SpringBone` nodes besides),
//! each on one "dangle" bone (`l_hair_01`, `dress_03_back_right`, `scarfDyn_01_left`,
//! `hair_01_front_left_DYN`...) or a bone chain (`bChain`, to `ChainEnd`). No `RigidBody` nodes.
//! Robes / coats (`*_ClothJoint` meshes) are Chaos cloth instead (`ClothingAssetCommon` exports with
//! `ChaosClothConfig`s on the mesh), which this module does not read.
//!
//! Values are returned exactly as authored: UE space (left-handed, Z up), centimetres and degrees,
//! in the bound bone's local frame. The client converts them (`client::animdyn::params`).

use anyhow::{Context, Result};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::Object;

/// One linear axis of `FAnimPhysConstraintSetup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinearLimit {
    Free,
    Limited,
}

/// `FAnimNode_AnimDynamics`, the fields the simulation uses.
#[derive(Clone, Debug, PartialEq)]
pub struct DynNode {
    /// The AnimGraph node's property name (`AnimGraphNode_AnimDynamics_6`).
    pub node: String,
    pub bound_bone: String,
    /// `bChain`: every bone from `bound_bone` down to this one is a body with the same settings.
    pub chain_end: Option<String>,
    /// Body box size (cm, bone-local): mass 1, inertia from it.
    pub box_extents: [f32; 3],
    /// Joint (pivot) position relative to the body centre (cm, bone-local).
    pub joint_offset: [f32; 3],
    pub gravity_scale: f32,
    /// `bLinearSpring` / `bAngularSpring` (`None` = off).
    pub linear_spring: Option<f32>,
    pub angular_spring: Option<f32>,
    /// `bOverride*` damping / bias (`None` = UE's default).
    pub linear_damping: Option<f32>,
    pub angular_damping: Option<f32>,
    pub angular_bias: Option<f32>,
    pub linear_types: [LinearLimit; 3],
    pub linear_min: [f32; 3],
    pub linear_max: [f32; 3],
    /// `AnimPhysAngularConstraintType::Cone`: the cone half angle (deg); else per-axis limits.
    pub cone: Option<f32>,
    pub angular_min: [f32; 3],
    pub angular_max: [f32; 3],
    /// Fraction of the component's linear acceleration the bodies feel (inertia when the character
    /// starts, stops or turns), clamped per axis to `acc_clamp` (cm/s^2).
    pub acc_scale: [f32; 3],
    pub acc_clamp: [f32; 3],
    /// Node alpha (blend of the simulated pose over the input pose).
    pub alpha: f32,
    /// `AnimPhysSimSpaceType::*` leaf (`Component`, `Actor`, `BoneRelative`, `World`).
    pub sim_space: String,
    pub wind: bool,
    /// `LODThreshold` (-1: every LOD).
    pub lod_threshold: i32,
}

/// What a mesh's post-process AnimBP holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DynSet {
    /// `/Game/...ABP_X.ABP_X_C` (empty: the mesh has none).
    pub anim_bp: String,
    pub nodes: Vec<DynNode>,
    /// Nodes of other secondary-motion kinds that are not returned (`Trail`, `SpringBone`).
    pub unsupported: Vec<String>,
}

fn v3(p: &Properties, k: &str, d: [f32; 3]) -> [f32; 3] {
    p.vector(k).unwrap_or(d)
}

fn bone(p: &Properties, k: &str) -> Option<String> {
    p.strukt(k).and_then(|b| b.name("BoneName")).filter(|n| !n.is_empty() && *n != "None").map(str::to_owned)
}

fn leaf(enum_value: &str) -> &str {
    enum_value.rsplit("::").next().unwrap_or(enum_value)
}

/// One `AnimGraphNode_AnimDynamics_*` struct.
pub fn parse_node(node: &str, p: &Properties) -> Option<DynNode> {
    let bound_bone = bone(p, "BoundBone")?;
    let flag = |k: &str| p.bool(k).unwrap_or(false);
    let c = p.strukt("ConstraintSetup").cloned().unwrap_or_default();
    let lin = |k: &str| match c.name(k).map(leaf) {
        Some("Free") => LinearLimit::Free,
        _ => LinearLimit::Limited,
    };
    let cone = (c.name("AngularConstraintType").map(leaf) == Some("Cone")).then(|| c.f32("ConeAngle").unwrap_or(0.0));
    Some(DynNode {
        node: node.to_owned(),
        chain_end: if flag("bChain") { bone(p, "ChainEnd") } else { None },
        bound_bone,
        box_extents: v3(p, "BoxExtents", [0.0; 3]),
        joint_offset: v3(p, "LocalJointOffset", [0.0; 3]),
        gravity_scale: p.f32("GravityScale").unwrap_or(1.0),
        linear_spring: flag("bLinearSpring").then(|| p.f32("LinearSpringConstant").unwrap_or(0.0)),
        angular_spring: flag("bAngularSpring").then(|| p.f32("AngularSpringConstant").unwrap_or(0.0)),
        linear_damping: flag("bOverrideLinearDamping").then(|| p.f32("LinearDampingOverride").unwrap_or(0.0)),
        angular_damping: flag("bOverrideAngularDamping").then(|| p.f32("AngularDampingOverride").unwrap_or(0.0)),
        angular_bias: flag("bOverrideAngularBias").then(|| p.f32("AngularBiasOverride").unwrap_or(0.0)),
        linear_types: [lin("LinearXLimitType"), lin("LinearYLimitType"), lin("LinearZLimitType")],
        linear_min: v3(&c, "LinearAxesMin", [0.0; 3]),
        linear_max: v3(&c, "LinearAxesMax", [0.0; 3]),
        cone,
        angular_min: v3(&c, "AngularLimitsMin", [0.0; 3]),
        angular_max: v3(&c, "AngularLimitsMax", [0.0; 3]),
        acc_scale: v3(p, "ComponentLinearAccScale", [0.0; 3]),
        acc_clamp: v3(p, "ComponentAppliedLinearAccClamp", [100000.0; 3]),
        alpha: p.f32("Alpha").unwrap_or(1.0),
        sim_space: p.name("SimulationSpace").map(leaf).unwrap_or("Component").to_owned(),
        wind: flag("bEnableWind"),
        lod_threshold: p.i32("LODThreshold").unwrap_or(-1),
    })
}

/// The AnimDynamics nodes of a class default object's AnimGraph.
pub fn parse_cdo(props: &Properties) -> (Vec<DynNode>, Vec<String>) {
    let (mut nodes, mut other) = (vec![], vec![]);
    for prop in &props.0 {
        let Value::Struct { props: p, .. } = &prop.value else { continue };
        if prop.name.starts_with("AnimGraphNode_AnimDynamics") {
            nodes.extend(parse_node(&prop.name, p));
        } else if prop.name.starts_with("AnimGraphNode_Trail") || prop.name.starts_with("AnimGraphNode_SpringBone") {
            other.push(prop.name.clone());
        }
    }
    (nodes, other)
}

/// The dynamics of the skeletal mesh in `mesh_package` (empty when it has no post-process AnimBP).
pub fn for_mesh(p: &Provider, mesh_package: &str) -> Result<DynSet> {
    let h = p.header_by_path(mesh_package)?;
    let i = (0..h.exports.len()).find(|&i| p.class_name(&h, i) == "SkeletalMesh").context("no SkeletalMesh export")?;
    let mesh = Object::load(p, h.clone(), i)?;
    let Some(bp) = mesh.props.object("PostProcessAnimBlueprint").filter(|&r| r != 0) else { return Ok(DynSet::default()) };
    let r = mesh.resolve(p, bp);
    let class = p.obj_name(r).context("PostProcessAnimBlueprint unresolved")?;
    let pkg = p.obj_package_path(r).context("PostProcessAnimBlueprint package")?;
    let bh = p.header_by_path(&pkg)?;
    let cdo = (0..bh.exports.len()).find(|&k| bh.exports[k].is_cdo() && bh.exports[k].name == format!("Default__{class}")).context("AnimBP has no CDO")?;
    let o = Object::load(p, bh, cdo)?;
    let (nodes, unsupported) = parse_cdo(&o.props);
    Ok(DynSet { anim_bp: format!("{pkg}.{class}"), nodes, unsupported })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::Property;

    fn prop(name: &str, value: Value) -> Property {
        Property { name: name.into(), array_index: 0, value }
    }

    #[test]
    fn parses_a_hair_node() {
        let bone_ref = |n: &str| Value::Struct { ty: "BoneReference".into(), props: Properties(vec![prop("BoneName", Value::Name(n.into()))]) };
        let setup = Properties(vec![
            prop("AngularConstraintType", Value::Name("AnimPhysAngularConstraintType::Angular".into())),
            prop("AngularLimitsMin", Value::Vector([-10.0, -5.0, 0.0])),
            prop("AngularLimitsMax", Value::Vector([10.0, 5.0, 0.0])),
            prop("LinearXLimitType", Value::Name("AnimPhysLinearConstraintType::Free".into())),
        ]);
        let node = Properties(vec![
            prop("BoundBone", bone_ref("l_hair_01")),
            prop("ChainEnd", bone_ref("l_hair_03")),
            prop("bChain", Value::Bool(true)),
            prop("LocalJointOffset", Value::Vector([-1.0, 0.0, 0.0])),
            prop("AngularSpringConstant", Value::Float(300.0)),
            prop("bAngularSpring", Value::Bool(true)),
            prop("AngularDampingOverride", Value::Float(0.99)),
            prop("bOverrideAngularDamping", Value::Bool(true)),
            prop("SimulationSpace", Value::Name("AnimPhysSimSpaceType::BoneRelative".into())),
            prop("ConstraintSetup", Value::Struct { ty: "AnimPhysConstraintSetup".into(), props: setup }),
        ]);
        let cdo = Properties(vec![
            prop("AnimGraphNode_AnimDynamics_6", Value::Struct { ty: "AnimNode_AnimDynamics".into(), props: node }),
            prop("AnimGraphNode_Trail_1", Value::Struct { ty: "AnimNode_Trail".into(), props: Properties(vec![]) }),
        ]);
        let (nodes, other) = parse_cdo(&cdo);
        assert_eq!(other, vec!["AnimGraphNode_Trail_1".to_owned()]);
        let n = &nodes[0];
        assert_eq!(n.bound_bone, "l_hair_01");
        assert_eq!(n.chain_end.as_deref(), Some("l_hair_03"));
        assert_eq!(n.angular_spring, Some(300.0));
        assert_eq!(n.linear_spring, None);
        assert_eq!(n.angular_damping, Some(0.99));
        assert_eq!(n.angular_min, [-10.0, -5.0, 0.0]);
        assert_eq!(n.linear_types[0], LinearLimit::Free);
        assert_eq!(n.linear_types[1], LinearLimit::Limited);
        assert_eq!(n.sim_space, "BoneRelative");
        assert_eq!(n.cone, None);
        assert_eq!(n.alpha, 1.0);
    }
}
