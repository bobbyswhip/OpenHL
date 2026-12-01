//! HL's facial clips, read from the install (`/Game/Animation/Human/Facial/...`, decoded by
//! `hlassets::decode::anim`): the per-frame FACS morph curves of the state clips (`Hu_Facial_*`),
//! a few emotions (`Facial_<Emotion>_01`), the generic talking performance
//! (`anim_facial_poses_talking_Noeyes`, viseme pose curves turned into morphs through the pose
//! table) and HL's viseme pose table itself (`SK_Adult_M_Head_Master_Facial_Anim_PoseAsset`; the
//! main human, goblin and troll heads all carry the same table).

use std::{collections::HashMap, sync::Arc};

use bevy::prelude::*;
use hlassets::export::facepose::FacePoses;

/// Curves are resampled to this rate (HL's facial clips are authored at 30 fps).
pub const FPS: f32 = 30.0;
/// An emotion clip is a 32 s performance; an emote plays its most expressive stretch this long.
pub const EMOTION_WINDOW_S: f32 = 3.0;
/// Curves that never move further than this from 0 are dropped.
const MIN_ACTIVE: f32 = 0.02;

/// The synthetic curve [`expand_poses`] adds for a clip's pose-driven jaw opening (degrees about the
/// jaw bones' UE X axis, `FacePoses::jaw_deg`). No morph target has this name.
pub const JAW_CURVE: &str = "__openhl_jaw_deg";

/// The face bones HL's facial clips animate and the face layers drive ([`super::bones`] writes them).
/// The body clips never touch them (`biped.ron` `face_bones` mask group).
pub const FACE_BONES: [&str; 16] = [
    "eye_left",
    "eye_right",
    "eye_lid_left",
    "eye_lid_right",
    "eye_lid_in_left",
    "eye_lid_out_left",
    "eye_lid_in_right",
    "eye_lid_out_right",
    "teeth_lwr",
    "tongue_jaw",
    "jaw",
    "lip_corners",
    "lip_upper",
    "lip_lower",
    "brow_in_left",
    "brow_in_right",
];
/// Indices in [`FACE_BONES`].
pub const EYE_L: usize = 0;
pub const EYE_R: usize = 1;
pub const LID_L: usize = 2;
pub const LID_R: usize = 3;
/// HL opens the mouth with this pair (its `jaw` bone stays still in every facial clip).
pub const JAW_PAIR: [usize; 2] = [8, 9];

/// Mouth bones: a speaking line or a talking player owns them (clip layers leave them alone).
pub fn is_mouth(i: usize) -> bool {
    (8..=13).contains(&i)
}

/// A bone track that never turns further than this (rad) from the bind pose is dropped.
const MIN_BONE_RAD: f32 = 0.3 * std::f32::consts::PI / 180.0;

/// UE (left-handed Z-up) local rotation to the glTF one the rig uses (`hlassets` export: `(x, z, y, -w)`).
/// A homomorphism, so a UE delta `bind^-1 * pose` converts to the glTF delta of the same bones.
pub fn ue_quat(q: [f32; 4]) -> Quat {
    let r = Quat::from_xyzw(q[0], q[2], q[1], -q[3]).normalize();
    // The same rotation with w >= 0 (the short way round: slerps and angles stay small).
    if r.w < 0.0 { -r } else { r }
}

/// HL's jaw opening `deg` (about the bone's UE X axis) as the glTF local rotation of the jaw pair.
pub fn jaw_rot(deg: f32) -> Quat {
    let h = deg.to_radians() * 0.5;
    ue_quat([h.sin(), 0.0, 0.0, h.cos()])
}

/// HL's viseme/pose table (the same across the Adult/Young/Old human, goblin and troll heads).
pub const POSE_ASSET: &str = "/Game/RiggedObjects/Characters/Human/Heads/Adult_M/Facial/SK_Adult_M_Head_Master_Facial_Anim_PoseAsset";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClipId {
    Idle,
    Cmbt,
    Exertion,
    Determination,
    PainLow,
    PainHigh,
    Shock,
    Death,
    Flight,
    Swim,
    Happy,
    Amusement,
    Delight,
    Angry,
    Valor,
    Trust,
    Talking,
}

impl ClipId {
    pub const ALL: [ClipId; 17] = [
        ClipId::Idle,
        ClipId::Cmbt,
        ClipId::Exertion,
        ClipId::Determination,
        ClipId::PainLow,
        ClipId::PainHigh,
        ClipId::Shock,
        ClipId::Death,
        ClipId::Flight,
        ClipId::Swim,
        ClipId::Happy,
        ClipId::Amusement,
        ClipId::Delight,
        ClipId::Angry,
        ClipId::Valor,
        ClipId::Trust,
        ClipId::Talking,
    ];

    pub fn path(self) -> &'static str {
        match self {
            ClipId::Idle => "/Game/Animation/Human/Facial/States/Hu_Facial_Idle_anm",
            ClipId::Cmbt => "/Game/Animation/Human/Facial/States/Hu_Facial_Cmbt_anm",
            ClipId::Exertion => "/Game/Animation/Human/Facial/States/Hu_Facial_Exertion_anm",
            ClipId::Determination => "/Game/Animation/Human/Facial/States/Hu_Facial_Determination_anm",
            ClipId::PainLow => "/Game/Animation/Human/Facial/States/Hu_Facial_Pain_Low_anm",
            ClipId::PainHigh => "/Game/Animation/Human/Facial/States/Hu_Facial_Pain_High_anm",
            ClipId::Shock => "/Game/Animation/Human/Facial/States/Hu_Facial_Shock_anm",
            ClipId::Death => "/Game/Animation/Human/Facial/States/Hu_Facial_Death_anm",
            ClipId::Flight => "/Game/Animation/Human/Facial/States/Hu_Facial_Flight_anm",
            ClipId::Swim => "/Game/Animation/Human/Facial/States/Hu_Facial_Swim_anm",
            ClipId::Happy => "/Game/Animation/Human/Facial/Emotions/Happy/Facial_Happy_01_anm",
            ClipId::Amusement => "/Game/Animation/Human/Facial/Emotions/Amusement/Facial_Amusement_01_anm",
            ClipId::Delight => "/Game/Animation/Human/Facial/Emotions/Delight/Facial_Delight_01_anm",
            ClipId::Angry => "/Game/Animation/Human/Facial/Emotions/Angry/Facial_Angry_01_anm",
            ClipId::Valor => "/Game/Animation/Human/Facial/Emotions/Valor/Facial_Valor_01_anm",
            ClipId::Trust => "/Game/Animation/Human/Facial/Emotions/Trust/Facial_Trust_01_anm",
            ClipId::Talking => "/Game/Animation/Human/Facial/FacialPoseAnims/anim_facial_poses_talking_Noeyes",
        }
    }

    /// `Facial_<Emotion>` clips are additive (`AAT_LocalSpaceBase`): added over the base face.
    pub fn emotion(self) -> bool {
        matches!(self, ClipId::Happy | ClipId::Amusement | ClipId::Delight | ClipId::Angry | ClipId::Valor | ClipId::Trust)
    }

    /// Plays its span once and holds the last frame (Death, the emotion windows, a pain pulse);
    /// the held states (idle, combat, flight...) loop.
    pub fn holds(self) -> bool {
        self.emotion() || matches!(self, ClipId::Death | ClipId::PainLow | ClipId::PainHigh | ClipId::Shock | ClipId::Exertion)
    }

    /// Keeps its own lid curves (squeezed eyes in pain, effort, shock, death). The others leave
    /// blinking to the eyes layer (their baked blinks would double it).
    pub fn keeps_lids(self) -> bool {
        matches!(self, ClipId::PainLow | ClipId::PainHigh | ClipId::Shock | ClipId::Death | ClipId::Exertion)
    }
}

/// A lid curve (left to the eyes layer by clips that don't [`ClipId::keeps_lids`]).
pub fn is_lid(name: &str) -> bool {
    name.starts_with("eye_blink_") || name.starts_with("eye_low_blink_")
}

/// One facial clip: morph curves at [`FPS`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FaceClip {
    pub frames: usize,
    pub curves: Vec<(String, Vec<f32>)>,
    /// The span played (s): the whole clip, or an emotion's most expressive window.
    pub window: (f32, f32),
    /// Face bone tracks (`(FACE_BONES index, local delta from the bind pose per frame at FPS)`), glTF
    /// space: HL's idle and state clips move the eyes (the idle up to 22.6 deg), the upper lids
    /// (following the eyes) and the jaw pair by bones, not by morphs.
    pub bones: Vec<(usize, Vec<Quat>)>,
}

impl FaceClip {
    /// From curves already at [`FPS`]: drops the never-moving curves (and lid curves unless
    /// `keep_lids`), and for an emotion picks its most expressive [`EMOTION_WINDOW_S`].
    pub fn from_curves(curves: Vec<(String, Vec<f32>)>, emotion: bool, keep_lids: bool) -> Self {
        let frames = curves.iter().map(|(_, v)| v.len()).max().unwrap_or(0);
        let curves: Vec<(String, Vec<f32>)> = curves
            .into_iter()
            .filter(|(n, v)| (keep_lids || !is_lid(n)) && !n.starts_with("Pose_") && v.iter().any(|x| x.abs() > MIN_ACTIVE))
            .collect();
        let dur = frames.saturating_sub(1) as f32 / FPS;
        let window = if emotion { best_window(&curves, frames, EMOTION_WINDOW_S) } else { (0.0, dur) };
        Self { frames, curves, window, bones: vec![] }
    }

    /// Bone `k`'s delta (an index into [`Self::bones`]) at fractional frame `f`.
    pub fn bone(&self, k: usize, f: f32) -> Quat {
        let Some((_, v)) = self.bones.get(k) else { return Quat::IDENTITY };
        if v.is_empty() {
            return Quat::IDENTITY;
        }
        let f = f.max(0.0);
        let i = (f as usize).min(v.len() - 1);
        let j = (i + 1).min(v.len() - 1);
        v[i].slerp(v[j], (f - i as f32).clamp(0.0, 1.0))
    }

    /// The index of [`JAW_CURVE`] in [`Self::curves`].
    pub fn jaw_curve(&self) -> Option<usize> {
        self.curves.iter().position(|(n, _)| n == JAW_CURVE)
    }

    pub fn span(&self) -> f32 {
        (self.window.1 - self.window.0).max(1.0 / FPS)
    }

    /// The (fractional) frame shown `t` s after the clip started: the span once and held, or looped.
    pub fn frame_at(&self, t: f32, hold: bool) -> f32 {
        let span = self.span();
        let u = if hold { t.clamp(0.0, span) } else { t.rem_euclid(span) };
        (self.window.0 + u) * FPS
    }

    /// Curve `ci` at fractional frame `f` (linear; clamped to the ends).
    pub fn value(&self, ci: usize, f: f32) -> f32 {
        let Some((_, v)) = self.curves.get(ci) else { return 0.0 };
        if v.is_empty() {
            return 0.0;
        }
        let f = f.max(0.0);
        let i = (f as usize).min(v.len() - 1);
        let j = (i + 1).min(v.len() - 1);
        let u = (f - i as f32).clamp(0.0, 1.0);
        v[i] + (v[j] - v[i]) * u
    }

    /// `(morph index, curve index)` for each of this clip's curves the head has.
    pub fn map_to(&self, names: &[String]) -> Vec<(u16, u16)> {
        self.curves.iter().enumerate().filter_map(|(ci, (n, _))| names.iter().position(|m| m == n).map(|mi| (mi as u16, ci as u16))).collect()
    }
}

/// The `len_s` window with the most total curve movement (lids and neck left out: they don't read
/// as the emotion). `(start, end)` in seconds.
fn best_window(curves: &[(String, Vec<f32>)], frames: usize, len_s: f32) -> (f32, f32) {
    let n = ((len_s * FPS) as usize).max(1);
    if frames <= n {
        return (0.0, frames.saturating_sub(1) as f32 / FPS);
    }
    let mut act = vec![0.0f32; frames];
    for (name, v) in curves {
        if is_lid(name) || name.starts_with("neck_") {
            continue;
        }
        for (a, x) in act.iter_mut().zip(v) {
            *a += x.abs();
        }
    }
    let mut sum: f32 = act[..n].iter().sum();
    let (mut best, mut best_at) = (sum, 0);
    for s in 1..=frames - n {
        sum += act[s + n - 1] - act[s - 1];
        if sum > best {
            best = sum;
            best_at = s;
        }
    }
    (best_at as f32 / FPS, (best_at + n - 1) as f32 / FPS)
}

/// Adds the FACS curves a clip's `Pose_*` curves stand for (HL's `PoseBlendNode` over the head's
/// pose asset), frame by frame, to `curves`. Returns whether there were any pose curves.
pub fn expand_poses(curves: &mut HashMap<String, Vec<f32>>, poses: &FacePoses) -> bool {
    let drivers: Vec<(String, Vec<f32>)> = curves.iter().filter(|(k, _)| k.starts_with("Pose_")).map(|(k, v)| (k.clone(), v.clone())).collect();
    if drivers.is_empty() {
        return false;
    }
    let frames = drivers.iter().map(|(_, v)| v.len()).max().unwrap_or(0);
    let mut add: HashMap<String, Vec<f32>> = HashMap::new();
    for f in 0..frames {
        let ws = drivers.iter().map(|(k, v)| (k.as_str(), v.get(f).or(v.last()).copied().unwrap_or(0.0)));
        poses.evaluate(ws, |c, x| add.entry(c.to_owned()).or_insert_with(|| vec![0.0; frames])[f] += x);
    }
    // The jaw pair's opening from the same pose weights (HL's PoseBlendNode drives the bones too).
    if super::bones::enabled() && !poses.jaw_deg.is_empty() {
        let jaw: Vec<f32> = (0..frames).map(|f| poses.jaw(drivers.iter().map(|(k, v)| (k.as_str(), v.get(f).or(v.last()).copied().unwrap_or(0.0))))).collect();
        if jaw.iter().any(|x| x.abs() > 0.05) {
            add.insert(JAW_CURVE.to_owned(), jaw);
        }
    }
    for (k, v) in add {
        let e = curves.entry(k).or_insert_with(|| vec![0.0; frames]);
        if e.len() < frames {
            let last = e.last().copied().unwrap_or(0.0);
            e.resize(frames, last);
        }
        for (a, b) in e.iter_mut().zip(v) {
            *a += b;
        }
    }
    true
}

/// Everything the face layers play, read once from the install (`face::spawn_loader`).
#[derive(Resource, Default, Clone)]
pub struct FaceLibrary {
    pub clips: HashMap<ClipId, Arc<FaceClip>>,
    pub poses: Option<Arc<FacePoses>>,
}

/// Reads the clips and the pose table (blocking: a worker thread calls it).
pub fn load(p: &hlassets::provider::Provider) -> FaceLibrary {
    let poses = match hlassets::export::facepose::read(p, POSE_ASSET) {
        Ok(fp) => Some(Arc::new(fp)),
        Err(e) => {
            warn!("face: viseme pose table unavailable ({e:#}); pose-curve lip-sync lines stay still");
            None
        }
    };
    let mut clips = HashMap::new();
    for id in ClipId::ALL {
        let decoded = if super::bones::enabled() {
            hlassets::decode::anim::decode_with_skeleton(p, id.path(), None).map(|(seq, skel, clip)| (seq, Some((skel, clip))))
        } else {
            hlassets::decode::anim::decode(p, id.path()).map(|seq| (seq, None))
        };
        match decoded {
            Ok((seq, posed)) => {
                let n = (seq.sequence_length * FPS).round().max(0.0) as usize + 1;
                let mut raw: HashMap<String, Vec<f32>> = seq
                    .curves
                    .iter()
                    .filter(|c| !c.name.is_empty() && c.name != "None" && !c.keys.is_empty())
                    .map(|c| (c.name.clone(), (0..n).map(|f| c.sample(f as f32 / FPS)).collect()))
                    .collect();
                if let Some(fp) = &poses {
                    expand_poses(&mut raw, fp);
                }
                let mut clip = FaceClip::from_curves(raw.into_iter().collect(), id.emotion(), id.keeps_lids());
                if let Some((skel, pose)) = posed {
                    clip.bones = face_tracks(&skel, &pose, seq.sequence_length, n);
                }
                clips.insert(id, Arc::new(clip));
            }
            Err(e) => warn!("face: {}: {e:#}", id.path()),
        }
    }
    FaceLibrary { clips, poses }
}

/// The [`FACE_BONES`] tracks of a decoded clip as glTF local deltas from the bind pose, resampled to
/// `n` frames at [`FPS`]; tracks that stay within [`MIN_BONE_RAD`] of the bind pose are dropped.
pub fn face_tracks(skel: &hlassets::decode::skeleton::Skeleton, pose: &hlassets::decode::anim::Clip, len_s: f32, n: usize) -> Vec<(usize, Vec<Quat>)> {
    let mut out = vec![];
    for (fi, name) in FACE_BONES.iter().enumerate() {
        let Some(bi) = skel.refs.bones.iter().position(|b| b.name == *name) else { continue };
        let Some(Some(track)) = pose.tracks.get(bi) else { continue };
        if track.is_empty() {
            continue;
        }
        let bind_inv = ue_quat(skel.refs.pose[bi].rot).inverse();
        let src: Vec<Quat> = track.iter().map(|x| (bind_inv * ue_quat(x.rot)).normalize()).collect();
        if src.iter().all(|q| q.angle_between(Quat::IDENTITY) < MIN_BONE_RAD) {
            continue;
        }
        let rate = if len_s > 0.0 { src.len().saturating_sub(1) as f32 / len_s } else { FPS };
        let frames = (0..n.max(1))
            .map(|f| {
                let x = (f as f32 / FPS * rate).max(0.0);
                let i = (x as usize).min(src.len() - 1);
                let j = (i + 1).min(src.len() - 1);
                src[i].slerp(src[j], (x - i as f32).clamp(0.0, 1.0))
            })
            .collect();
        out.push((fi, frames));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HL's `Pose_Eye_Left_Yaw_Pos` (UE +45 deg about the eye's Y) turns the gaze (glTF local +Y)
    /// within its local XY plane; a jaw opening of HL's sign turns the pair about local X; and the
    /// UE-to-glTF conversion is a homomorphism (a UE delta converts to the rig's delta).
    #[test]
    fn ue_quats_convert_to_rig_space() {
        let g = ue_quat([0.0, 0.382_683_4, 0.0, 0.923_879_5]) * Vec3::Y;
        assert!(g.z.abs() < 1e-5 && (g.y - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4, "{g}");
        let (axis, a) = jaw_rot(-3.65).to_axis_angle();
        assert!(axis.x.abs() > 0.999 && (a.to_degrees() - 3.65).abs() < 1e-3, "{axis} {a}");
        let x = Quat::from_xyzw(0.1, 0.2, 0.3, 0.9).normalize();
        let y = Quat::from_xyzw(0.0, 0.382_683_4, 0.0, 0.923_879_5);
        let c = |q: Quat| ue_quat([q.x, q.y, q.z, q.w]);
        assert!((c(x) * c(y)).angle_between(c(x * y)) < 1e-4);
    }

    #[test]
    fn every_clip_has_a_path() {
        for id in ClipId::ALL {
            assert!(id.path().starts_with("/Game/Animation/Human/Facial/"), "{id:?}");
        }
    }

    #[test]
    fn from_curves_drops_still_lid_and_pose_curves() {
        let c = FaceClip::from_curves(
            vec![("smile_l".into(), vec![0.0, 0.5]), ("still".into(), vec![0.0, 0.01]), ("eye_blink_l".into(), vec![0.0, 1.0]), ("Pose_AON".into(), vec![1.0, 1.0])],
            false,
            false,
        );
        assert_eq!(c.curves.len(), 1);
        assert_eq!(c.curves[0].0, "smile_l");
        let c = FaceClip::from_curves(vec![("eye_blink_l".into(), vec![0.0, 1.0])], false, true);
        assert_eq!(c.curves.len(), 1, "pain keeps its lids");
    }

    #[test]
    fn frame_at_loops_or_holds() {
        let c = FaceClip { frames: 31, curves: vec![("a".into(), (0..31).map(|i| i as f32 / 30.0).collect())], window: (0.0, 1.0), bones: vec![] };
        assert!((c.frame_at(1.5, false) - 15.0).abs() < 1e-3);
        assert!((c.frame_at(1.5, true) - 30.0).abs() < 1e-3);
        assert!((c.value(0, 15.0) - 0.5).abs() < 1e-5);
        assert!((c.value(0, 7.5) - 0.25).abs() < 1e-5);
    }

    #[test]
    fn emotion_window_finds_the_peak() {
        let mut v = vec![0.0; 300];
        for x in v.iter_mut().skip(200).take(90) {
            *x = 0.8;
        }
        let c = FaceClip::from_curves(vec![("smile_l".into(), v)], true, false);
        assert!((c.window.0 - 200.0 / FPS).abs() < 0.05, "{:?}", c.window);
        assert!((c.span() - (EMOTION_WINDOW_S - 1.0 / FPS)).abs() < 0.05);
    }

    /// Against the installed game (`cargo test ... real_hl_face -- --ignored --nocapture`): the idle
    /// face's eye / lid tracks and the pose table's jaw and lid share load.
    #[test]
    #[ignore]
    fn real_hl_face_bones_load() {
        let install = hlassets::locate::find_install().expect("HL install");
        let p = hlassets::provider::Provider::for_install(&install).expect("provider");
        let lib = load(&p);
        let poses = lib.poses.as_ref().expect("pose table");
        println!("pose table: {} jaw poses {:?}, lid follow {:?}", poses.jaw_deg.len(), &poses.jaw_deg[..poses.jaw_deg.len().min(6)], poses.lid_follow);
        assert!(poses.jaw_deg.len() >= 10 && poses.lid_follow.is_some_and(|l| (l - 0.25).abs() < 0.02));
        for id in [ClipId::Idle, ClipId::Cmbt, ClipId::PainLow, ClipId::Talking] {
            let c = &lib.clips[&id];
            let desc: Vec<String> = c
                .bones
                .iter()
                .map(|(fi, v)| format!("{} max {:.1} deg", FACE_BONES[*fi], v.iter().map(|q| q.angle_between(Quat::IDENTITY).to_degrees()).fold(0.0, f32::max)))
                .collect();
            println!("{id:?}: {} frames, jaw curve {:?}, bones: {}", c.frames, c.jaw_curve().map(|i| c.curves[i].1.iter().copied().fold(0.0f32, |a, b| a.min(b))), desc.join(", "));
        }
        let idle = &lib.clips[&ClipId::Idle];
        let eye = idle.bones.iter().find(|(fi, _)| *fi == EYE_L).expect("idle eye track");
        let max = eye.1.iter().map(|q| q.angle_between(Quat::IDENTITY).to_degrees()).fold(0.0, f32::max);
        assert!((20.0..25.0).contains(&max), "HL idle glances to 22.6 deg: {max}");
        assert!(lib.clips[&ClipId::Talking].jaw_curve().is_some(), "the talking performance opens the jaw through the pose table");
        // Sign: the idle's mouth opening (its teeth_lwr turn coincides with jaw_drop_mid 0.2 at ~8 s)
        // turns the same way as the pose table's visemes do through `jaw_rot`.
        let teeth = idle.bones.iter().find(|(fi, _)| *fi == JAW_PAIR[0]).expect("idle teeth track");
        let open = teeth.1.iter().copied().max_by(|a, b| a.angle_between(Quat::IDENTITY).total_cmp(&b.angle_between(Quat::IDENTITY))).unwrap();
        let viseme = jaw_rot(poses.jaw_deg[0].1);
        println!("idle mouth open {:?} vs viseme {:?}", open.to_axis_angle(), viseme.to_axis_angle());
        assert!(open.to_axis_angle().0.dot(viseme.to_axis_angle().0) > 0.9, "a viseme opens the mouth like HL's own clip does");
    }

    #[test]
    fn map_to_matches_names() {
        let c = FaceClip { frames: 2, curves: vec![("b".into(), vec![1.0; 2]), ("zz".into(), vec![1.0; 2])], window: (0.0, 0.03), bones: vec![] };
        assert_eq!(c.map_to(&["a".into(), "b".into()]), vec![(1, 0)]);
    }

    #[test]
    fn expand_poses_adds_facs() {
        let fp = FacePoses { path: String::new(), additive: true, poses: vec![("Pose_AON".into(), vec![("jaw_drop_mid".into(), 0.4)])], jaw_deg: vec![("Pose_AON".into(), -3.65)], ..Default::default() };
        let mut m: HashMap<String, Vec<f32>> = [("Pose_AON".to_string(), vec![0.0, 1.0]), ("jaw_drop_mid".to_string(), vec![0.1, 0.1])].into_iter().collect();
        assert!(expand_poses(&mut m, &fp));
        assert!((m["jaw_drop_mid"][1] - 0.5).abs() < 1e-6);
        assert!((m["jaw_drop_mid"][0] - 0.1).abs() < 1e-6);
        assert!((m[JAW_CURVE][1] + 3.65).abs() < 1e-5, "the pose's jaw opening rides along");
        assert_eq!(m[JAW_CURVE][0], 0.0);
        let mut none: HashMap<String, Vec<f32>> = [("o".to_string(), vec![1.0])].into_iter().collect();
        assert!(!expand_poses(&mut none, &fp));
    }
}
