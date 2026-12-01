//! HL's facial pose assets (`SK_*_Head_Master_Facial_Anim_PoseAsset`, class `PoseAsset`): the table
//! that turns a viseme/pose curve (`Pose_AON`, `Pose_PBM`, `Pose_Blink`, ...) into the head's FACS
//! morph-target weights (`jaw_drop_mid`, `lips_pinch`, ...). HL's `ABP_CC_Facial` feeds these through a
//! `PoseBlendNode`; many lip-sync clips (the tier-3 ambient voices, a share of the adult archetypes)
//! carry only `Pose_*` curves, so without this table those lines move no morph at all.
//!
//! Read from the asset's tagged properties: `PoseContainer.{PoseNames, Poses[].CurveData, Curves}`
//! (each pose's `CurveData[i]` is the value of `Curves[i]`), `bAdditivePose`, `BasePoseIndex`.
//!
//! Bone poses: each pose's `LocalSpacePose` is a SPARSE list (only the tracks the pose moves, in the
//! container's `Tracks` order; the cooked `TrackToBufferIndex` map is empty). Two facts are read from it
//! (2026-10-27, `facial_probe FACIAL_POSE_DUMP`, Adult_M table):
//! - the jaw: every mouth viseme ends in the pair `tongue_jaw` (track 66), `teeth_lwr` (track 73) with
//!   one equal rotation about the bone's X axis (`Pose_AON` 3.65 deg, `Pose_AAA` 4.4 deg). HL's rig opens
//!   the mouth with those two bones (the `jaw` bone itself never moves in HL's facial clips), so a line
//!   that carries only `Pose_*` curves (tier-3 students / townspeople, some player lines) opens its jaw
//!   only through this table. [`FacePoses::jaw_deg`].
//! - lid-follows-gaze: `Pose_Eye_Left_Pitch_Pos` turns `eye_left` 45 deg and `eye_lid_left` 11.25 deg
//!   (`_Neg`: 31.4 / 7.8), so HL's upper lid follows the eye's pitch at 1/4. [`FacePoses::lid_follow`].
//! The lip / tongue translations (< 0.4 cm) and the head / eye aim poses (driven by HL's aim code,
//! not lip-sync) are not read.

use anyhow::{Context, Result};

use crate::props::Value;
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// One pose asset: per pose, the morph curves it sets (zero entries dropped).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FacePoses {
    pub path: String,
    /// `(pose name, [(curve name, value)])`; for an additive asset the values are deltas from the base pose.
    pub poses: Vec<(String, Vec<(String, f32)>)>,
    pub additive: bool,
    /// `(pose name, jaw opening in degrees about the bone's UE X axis)` for the poses that turn the
    /// `tongue_jaw` / `teeth_lwr` pair (see the module doc). Empty when the table has no bone poses.
    pub jaw_deg: Vec<(String, f32)>,
    /// HL's upper-lid share of the eye's pitch (`eye_lid_*` / `eye_*` in the eye pitch poses).
    pub lid_follow: Option<f32>,
}

impl FacePoses {
    /// The FACS weights a set of pose-curve values gives: `sum(pose weight * pose curve value)` for
    /// every `(name, weight)` in `pose_weights` that names one of this asset's poses (others are ignored).
    pub fn evaluate<'a>(&self, pose_weights: impl IntoIterator<Item = (&'a str, f32)>, mut out: impl FnMut(&str, f32)) {
        for (name, w) in pose_weights {
            if w.abs() < 1e-4 {
                continue;
            }
            if let Some((_, curves)) = self.poses.iter().find(|(n, _)| n == name) {
                for (c, v) in curves {
                    out(c, w * v);
                }
            }
        }
    }

    /// The jaw opening (degrees about the bone's UE X axis, HL's sign) that a set of pose-curve
    /// values gives: `sum(pose weight * pose jaw angle)`.
    pub fn jaw<'a>(&self, pose_weights: impl IntoIterator<Item = (&'a str, f32)>) -> f32 {
        let mut a = 0.0;
        for (name, w) in pose_weights {
            if let Some((_, d)) = self.jaw_deg.iter().find(|(n, _)| n == name) {
                a += w * d;
            }
        }
        a
    }
}

/// `(axis x component, angle deg)` of a UE quaternion that is a pure rotation about X (else `None`).
fn x_rotation(q: [f32; 4]) -> Option<f32> {
    let [x, y, z, w] = q;
    if y.abs() > 1e-3 || z.abs() > 1e-3 || x.abs() < 1e-4 {
        return None;
    }
    Some(2.0 * x.atan2(w).to_degrees())
}

/// A transform's rotation in a pose's `LocalSpacePose`.
fn rot_of(v: &Value) -> Option<[f32; 4]> {
    let s = v.as_struct()?;
    match s.get("Rotation")? {
        Value::Quat(q) => Some(*q),
        _ => None,
    }
}

/// The jaw angle of one pose's sparse bone list: its last two rotations are the equal
/// `tongue_jaw` / `teeth_lwr` pair (an X rotation), as in every mouth viseme of HL's tables.
pub fn jaw_of(rots: &[[f32; 4]]) -> Option<f32> {
    let [.., a, b] = rots else { return None };
    let (ja, jb) = (x_rotation(*a)?, x_rotation(*b)?);
    ((ja - jb).abs() < 0.05 && ja.abs() > 0.05).then_some(ja)
}

/// Reads the pose asset at `path` (e.g.
/// `/Game/RiggedObjects/Characters/Human/Heads/Adult_M/Facial/SK_Adult_M_Head_Master_Facial_Anim_PoseAsset`).
pub fn read(p: &Provider, path: &str) -> Result<FacePoses> {
    let h = p.header_by_path(path).with_context(|| format!("package {path}"))?;
    let i = h.main_export().context("no main export")?;
    let class = p.class_name(&h, i);
    anyhow::ensure!(class == "PoseAsset", "{path}: main export is a {class}, not a PoseAsset");
    let o = Object::load_ref(p, ObjRef::Export { pkg: h.id, index: i as u32 })?;
    let pc = o.props.strukt("PoseContainer").context("PoseContainer")?;
    let names: Vec<&str> = pc.array("PoseNames").context("PoseNames")?.iter().filter_map(Value::as_name).collect();
    let curves: Vec<&str> = pc.array("Curves").context("Curves")?.iter().filter_map(|c| c.as_struct()?.name("Name")).collect();
    let poses = pc.array("Poses").context("Poses")?;
    let additive = o.props.bool("bAdditivePose").unwrap_or(false);
    let base = o.props.i32("BasePoseIndex").unwrap_or(-1);
    let data: Vec<Vec<f32>> = poses
        .iter()
        .map(|pd| pd.as_struct().and_then(|s| s.array("CurveData")).map(|a| a.iter().map(|v| v.as_f32().unwrap_or(0.0)).collect()).unwrap_or_default())
        .collect();
    let mut out = FacePoses { path: path.to_owned(), poses: vec![], additive, ..Default::default() };
    // Bone poses (module doc): the jaw pair of each viseme, the lid share of the eye pitch poses.
    let bone_rots: Vec<Vec<[f32; 4]>> = poses
        .iter()
        .map(|pd| pd.as_struct().and_then(|s| s.array("LocalSpacePose")).map(|a| a.iter().filter_map(rot_of).collect()).unwrap_or_default())
        .collect();
    for (k, name) in names.iter().enumerate() {
        let Some(rots) = bone_rots.get(k) else { continue };
        if name.starts_with("Pose_Eye") || name.starts_with("Pose_Head") {
            if name.starts_with("Pose_Eye_Left_Pitch") && rots.len() == 2 && out.lid_follow.is_none() {
                // `eye_left` (track 56) before `eye_lid_left` (track 76).
                if let (Some(e), Some(l)) = (x_rotation(rots[0]), x_rotation(rots[1]))
                    && e.abs() > 1.0
                {
                    out.lid_follow = Some(l / e);
                }
            }
            continue;
        }
        if let Some(j) = jaw_of(rots) {
            out.jaw_deg.push(((*name).to_owned(), j));
        }
    }
    for (k, name) in names.iter().enumerate() {
        let Some(d) = data.get(k) else { continue };
        // A non-additive asset stores absolute poses: take the base pose off so poses add.
        let base_d = (!additive && base >= 0 && base as usize != k).then(|| data.get(base as usize)).flatten();
        let mut cs = vec![];
        for (ci, v) in d.iter().enumerate() {
            let v = v - base_d.and_then(|b| b.get(ci)).copied().unwrap_or(0.0);
            // Pose-name curves (`Pose_*`) are the driver channels, not morph targets.
            if let Some(c) = curves.get(ci)
                && v.abs() > 1e-4
                && !c.starts_with("Pose_")
            {
                cs.push(((*c).to_owned(), v));
            }
        }
        out.poses.push(((*name).to_owned(), cs));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_sums_weighted_poses() {
        let fp = FacePoses {
            path: String::new(),
            additive: true,
            poses: vec![("Pose_AON".into(), vec![("jaw_drop_mid".into(), 0.8), ("o".into(), 0.5)]), ("Pose_PBM".into(), vec![("mm".into(), 1.0)])],
            jaw_deg: vec![("Pose_AON".into(), -3.65)],
            ..Default::default()
        };
        assert!((fp.jaw([("Pose_AON", 0.5), ("Pose_PBM", 1.0)]) + 1.825).abs() < 1e-5);
        let mut got = std::collections::HashMap::<String, f32>::new();
        fp.evaluate([("Pose_AON", 0.5), ("Pose_PBM", 1.0), ("Pose_Unknown", 1.0)], |c, v| *got.entry(c.to_owned()).or_default() += v);
        assert_eq!(got["jaw_drop_mid"], 0.4);
        assert_eq!(got["o"], 0.25);
        assert_eq!(got["mm"], 1.0);
        assert_eq!(got.len(), 3);
    }

    /// HL's Adult_M `Pose_AON` bone list (2026-10-27 dump): the equal tongue_jaw / teeth_lwr pair.
    #[test]
    fn jaw_pair_is_read_and_lip_only_lists_are_not() {
        let q = [-0.031819224, 0.0, 0.0, 0.99949366];
        let j = jaw_of(&[q, q]).unwrap();
        assert!((j + 3.647).abs() < 0.01, "{j}");
        let id = [0.0, 0.0, 0.0, 1.0];
        assert!(jaw_of(&[id, id, id, q, q]).is_some(), "lips first, then the jaw pair");
        assert!(jaw_of(&[id, id]).is_none(), "no turn");
        assert!(jaw_of(&[q]).is_none(), "one bone is an aim pose");
        assert!(jaw_of(&[[0.0, 0.38, 0.0, 0.92], [0.0, 0.38, 0.0, 0.92]]).is_none(), "not about X");
    }
}
