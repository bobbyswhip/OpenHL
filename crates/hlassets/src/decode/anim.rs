//! `UAnimSequence` (UE4.27 cooked, HL build) → per-bone local poses at every frame
//! (ACL or UE's classic key codecs), additive clips baked onto their base pose, and the
//! float curves (FACS morph weights for lip-sync) decoded from `CompressedRichCurve`.
//!
//! Native layout after the tagged properties (UE4.27 `UAnimSequence::Serialize`,
//! `FCompressedAnimSequence::SerializeCompressedData`; CUE4Parse as the reference,
//! reimplemented): HL GUID (16 bytes) · strip flags · bSerializeCompressedData ·
//! CompressedRawDataSize · CompressedTrackToSkeletonMapTable · CompressedCurveNames ·
//! NumBytes + bUseBulkDataForLoad + CompressedByteStream · BoneCodecDDCHandle ·
//! CurveCodecPath · curve bytes · codec data (CompressedNumberOfFrames; the UE codec adds key
//! and component formats and the offset-table / stream sizes) · bUseRawDataOnly.

use anyhow::{Context, Result, bail, ensure};

use super::acl::{self, Xform};
use super::skeleton::{self, Skeleton};
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object};

/// How a curve key interpolates to the next one (`ERichCurveInterpMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interp {
    Linear,
    Constant,
    Cubic,
}

#[derive(Clone, Copy, Debug)]
pub struct CurveKey {
    pub time: f32,
    pub value: f32,
    pub interp: Interp,
}

#[derive(Clone, Debug)]
pub struct Curve {
    pub name: String,
    pub keys: Vec<CurveKey>,
}

impl Curve {
    /// hlconv's evaluation: constant before the first key / after the last / on constant keys,
    /// linear otherwise (HL's facial curves are baked at the clip rate).
    pub fn sample(&self, t: f32) -> f32 {
        let k = &self.keys;
        if k.is_empty() {
            return 0.0;
        }
        let mut i = 0;
        while i + 1 < k.len() && k[i + 1].time <= t {
            i += 1;
        }
        if t <= k[0].time || i + 1 >= k.len() || k[i].interp == Interp::Constant {
            return if t <= k[0].time { k[0].value } else { k[i].value };
        }
        let (a, b) = (k[i], k[i + 1]);
        let u = if b.time > a.time { (t - a.time) / (b.time - a.time) } else { 0.0 };
        a.value + (b.value - a.value) * u
    }
}

/// UE's classic (non-ACL) compressed data (`FUECompressedAnimData`).
#[derive(Clone, Debug, Default)]
pub struct UeData {
    pub key_format: u8,
    pub trans_format: u8,
    pub rot_format: u8,
    pub scale_format: u8,
    pub track_offsets: Vec<i32>,
    pub scale_offsets: Vec<i32>,
    pub scale_strip: usize,
    pub stream: Vec<u8>,
}

#[derive(Clone, Debug)]
pub enum BoneData {
    Acl(Vec<u8>),
    Ue(UeData),
    None,
}

#[derive(Clone, Debug)]
pub struct AnimSequence {
    pub path: String,
    pub name: String,
    pub skeleton: ObjRef,
    pub skeleton_path: Option<String>,
    /// Keys per track (UE4.27 `NumFrames` counts keys: a 1 s clip at 30 fps has 31).
    pub num_frames: usize,
    pub sequence_length: f32,
    pub rate_scale: f32,
    pub additive_type: String,
    pub ref_pose_type: String,
    pub ref_pose_seq: ObjRef,
    pub ref_frame_index: i32,
    pub root_motion: bool,
    pub root_lock: Option<String>,
    pub force_root_lock: bool,
    pub interpolation: String,
    /// `FACLCompressedAnimData` / `FUECompressedAnimData` (hlconv sidecar `compression`).
    pub compression: &'static str,
    pub bone_codec: String,
    pub track_to_bone: Vec<i32>,
    pub bone_data: BoneData,
    pub curves: Vec<Curve>,
}

impl AnimSequence {
    pub fn is_additive(&self) -> bool {
        !self.additive_type.is_empty() && self.additive_type != "AAT_None"
    }
    /// Seconds between keys.
    pub fn dt(&self) -> f32 {
        if self.num_frames > 1 { self.sequence_length / (self.num_frames - 1) as f32 } else { 0.0 }
    }
}

fn enum_tail(s: &str) -> String {
    s.rsplit("::").next().unwrap_or(s).to_owned()
}

/// Decodes the main `AnimSequence` export of a package (headers, codec data and curves;
/// poses come from [`decode_pose`]).
pub fn decode(p: &Provider, path: &str) -> Result<AnimSequence> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("no exports")?;
    let class = p.class_name(&h, idx);
    ensure!(class == "AnimSequence", "{path}: main export is a {class}, not an AnimSequence");
    let o = Object::load(p, h, idx)?;
    decode_object(p, &o)
}

pub fn decode_object(p: &Provider, o: &Object) -> Result<AnimSequence> {
    let h = &o.header;
    let names = &h.names;
    let mut r = Reader::at(&o.bytes, o.native_pos);
    r.skip(16)?; // HL: a GUID before UAnimSequence's own data
    let _strip = r.u16()?;
    ensure!(r.bool32()?, "no compressed data serialized");
    let _raw_size = r.u32()?;
    let n = r.count(4)?;
    let track_to_bone: Vec<i32> = (0..n).map(|_| r.i32()).collect::<Result<_>>()?;
    let nc = r.count(8)?;
    let curve_names: Vec<String> = (0..nc).map(|_| crate::props::read_fname(&mut r, names)).collect::<Result<_>>()?;
    let nbytes = r.count(1)?;
    ensure!(!r.bool32()?, "compressed data in bulk data is not supported");
    let stream = r.take(nbytes)?.to_vec();
    let bone_codec = r.fstring()?;
    let _curve_codec = r.fstring()?;
    let ncb = r.count(1)?;
    let curve_bytes = r.take(ncb)?.to_vec();
    let num_frames = r.i32()?.max(0) as usize;
    let is_acl = stream.len() >= 12 && stream[8..12] == [0x11, 0xAC, 0x11, 0xAC];
    let (compression, bone_data) = if stream.is_empty() {
        ("", BoneData::None)
    } else if is_acl {
        ("FACLCompressedAnimData", BoneData::Acl(stream))
    } else {
        let key_format = r.u8()?;
        let (trans_format, rot_format, scale_format) = (r.u8()?, r.u8()?, r.u8()?);
        let byte_stream_num = r.count(0)?;
        let track_num = r.count(0)?;
        let scale_num = r.count(0)?;
        let scale_strip = r.i32()?.max(0) as usize;
        let need = (track_num + scale_num) * 4 + byte_stream_num;
        ensure!(need <= stream.len(), "UE codec views need {need} bytes, stream has {}", stream.len());
        let ints = |from: usize, n: usize| -> Vec<i32> { (0..n).map(|i| i32::from_le_bytes(stream[from + i * 4..from + i * 4 + 4].try_into().unwrap())).collect() };
        let track_offsets = ints(0, track_num);
        let scale_offsets = ints(track_num * 4, scale_num);
        let bs = (track_num + scale_num) * 4;
        let data = UeData { key_format, trans_format, rot_format, scale_format, track_offsets, scale_offsets, scale_strip, stream: stream[bs..bs + byte_stream_num].to_vec() };
        ("FUECompressedAnimData", BoneData::Ue(data))
    };
    let props = &o.props;
    let skeleton = props.object("Skeleton").map_or(ObjRef::Null, |i| o.resolve(p, i));
    let skeleton_path = p.obj_package_path(skeleton).and_then(|pk| Some(format!("{pk}.{}", p.obj_name(skeleton)?)));
    let curves = decode_curves(&curve_bytes, &curve_names).with_context(|| format!("{}: curves", h.path))?;
    Ok(AnimSequence {
        path: h.path.clone(),
        name: o.name().to_owned(),
        skeleton,
        skeleton_path,
        num_frames,
        sequence_length: props.f32("SequenceLength").unwrap_or(0.0),
        rate_scale: props.f32("RateScale").unwrap_or(1.0),
        additive_type: props.name("AdditiveAnimType").map_or("AAT_None".into(), enum_tail),
        ref_pose_type: props.name("RefPoseType").map_or("ABPT_None".into(), enum_tail),
        ref_pose_seq: props.object("RefPoseSeq").map_or(ObjRef::Null, |i| o.resolve(p, i)),
        ref_frame_index: props.i32("RefFrameIndex").unwrap_or(0),
        root_motion: props.bool("bEnableRootMotion").unwrap_or(false),
        root_lock: props.name("RootMotionRootLock").map(enum_tail),
        force_root_lock: props.bool("bForceRootLock").unwrap_or(false),
        interpolation: props.name("Interpolation").map_or("Linear".into(), enum_tail),
        compression,
        bone_codec,
        track_to_bone,
        bone_data,
        curves,
    })
}

// ------------------------------------------------------------------ curves

/// `AnimCurveCompressionCodec_CompressedRichCurve`: one 12-byte descriptor per curve
/// (compression format, key-time format, pre/post extrapolation, constant value or key count,
/// key data offset), then each curve's keys: [interp modes (mixed) · align 4] · key times
/// (float, or min/range + u16) · align 4 · values (1 float per key when linear, value +
/// arrive/leave tangents otherwise).
fn decode_curves(bytes: &[u8], names: &[String]) -> Result<Vec<Curve>> {
    if bytes.is_empty() || names.is_empty() {
        return Ok(vec![]);
    }
    ensure!(bytes.len() >= names.len() * 12, "curve buffer {} bytes for {} curves", bytes.len(), names.len());
    let f = |o: usize| -> Result<f32> { Ok(f32::from_le_bytes(bytes.get(o..o + 4).context("curve data short")?.try_into()?)) };
    let align4 = |o: usize| o.div_ceil(4) * 4;
    let mut out = vec![];
    for (i, name) in names.iter().enumerate() {
        let d = &bytes[i * 12..i * 12 + 12];
        let (format, time_format) = (d[0], d[1]);
        let cv = &d[4..8];
        let offset = i32::from_le_bytes(d[8..12].try_into()?) as usize;
        let keys = match format {
            0 => vec![],
            1 => vec![CurveKey { time: 0.0, value: f32::from_le_bytes(cv.try_into()?), interp: Interp::Constant }],
            2..=5 => {
                let n = i32::from_le_bytes(cv.try_into()?).max(0) as usize;
                let mut o = offset;
                let modes: Vec<u8> = if format == 4 || format == 5 {
                    let m = bytes.get(o..o + n).context("curve interp modes short")?.to_vec();
                    o = align4(o + n);
                    m
                } else {
                    vec![if format == 2 { 0 } else { 2 }; n]
                };
                let mut times = Vec::with_capacity(n);
                if time_format == 1 {
                    for k in 0..n {
                        times.push(f(o + 4 * k)?);
                    }
                    o += 4 * n;
                } else {
                    let (min, range) = (f(o)?, f(o + 4)?);
                    o += 8;
                    for k in 0..n {
                        let q = u16::from_le_bytes(bytes.get(o + 2 * k..o + 2 * k + 2).context("curve times short")?.try_into()?);
                        times.push(min + range * (q as f32 / 65535.0));
                    }
                    o = align4(o + 2 * n);
                }
                let per = match format {
                    2 => 1,
                    5 => 7,
                    _ => 3,
                };
                let mut keys = Vec::with_capacity(n);
                for k in 0..n {
                    let interp = match modes[k] {
                        1 => Interp::Constant,
                        2 => Interp::Cubic,
                        _ => Interp::Linear,
                    };
                    keys.push(CurveKey { time: times[k], value: f(o + 4 * per * k)?, interp });
                }
                keys
            }
            x => bail!("curve {name}: unknown compression format {x}"),
        };
        out.push(Curve { name: name.clone(), keys });
    }
    Ok(out)
}

// ------------------------------------------------------------------ poses

/// A decoded clip: `tracks[bone]` = the bone's local transform at every frame, `None` for
/// bones without a track (they stay at the bind pose). Additive clips are baked onto their
/// base pose. UE space (cm).
#[derive(Clone, Debug)]
pub struct Clip {
    pub frames: usize,
    pub tracks: Vec<Option<Vec<Xform>>>,
}

impl Clip {
    pub fn animated_bones(&self) -> usize {
        self.tracks.iter().filter(|t| t.is_some()).count()
    }
}

/// Decodes every track of `seq` against `skel` (the anim's own skeleton unless overridden).
pub fn decode_pose(p: &Provider, seq: &AnimSequence, skel: &Skeleton) -> Result<Clip> {
    let frames = seq.num_frames.max(1);
    let nb = skel.refs.len();
    // Per compressed track: keys (uniform over the clip, or at explicit frames).
    let raw: Vec<Option<TrackKeys>> = match &seq.bone_data {
        BoneData::None => vec![],
        BoneData::Acl(bytes) => {
            let mut t = acl::Tracks::new(bytes)?;
            t.fix_default_scale(seq.is_additive());
            let bind: Vec<Xform> = seq.track_to_bone.iter().map(|&b| skel.refs.pose.get(b as usize).copied().unwrap_or(Xform::IDENTITY)).collect();
            ensure!(t.info.num_tracks == bind.len(), "ACL has {} tracks, the map {}", t.info.num_tracks, bind.len());
            t.decode_pose(&bind)?
                .into_iter()
                .map(|samples| {
                    Some(TrackKeys {
                        rot: samples.iter().map(|x| x.rot).collect(),
                        trans: samples.iter().map(|x| x.trans).collect(),
                        scale: Some(samples.iter().map(|x| x.scale).collect()),
                        wrap: true,
                        ..Default::default()
                    })
                })
                .collect()
        }
        BoneData::Ue(d) => decode_ue(d, seq.track_to_bone.len(), frames)?,
    };
    let mut tracks: Vec<Option<Vec<Xform>>> = vec![None; nb];
    for (ti, keys) in raw.into_iter().enumerate() {
        let Some(keys) = keys else { continue };
        let Some(&bone) = seq.track_to_bone.get(ti) else { continue };
        let Ok(bone) = usize::try_from(bone) else { continue };
        if bone >= nb {
            continue; // virtual bones
        }
        // Components a UE-codec track doesn't store are identity: for an additive clip that is a
        // zero delta (scale 0), not the bind pose.
        let bind = if seq.is_additive() && matches!(seq.bone_data, BoneData::Ue(_)) {
            Xform { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0; 3], scale: [0.0; 3] }
        } else {
            skel.refs.pose[bone]
        };
        let mut out = Vec::with_capacity(frames);
        for f in 0..frames {
            let mut x = bind;
            keys.sample(f, frames, &mut x);
            out.push(x);
        }
        tracks[bone] = Some(out);
    }
    if seq.is_additive() {
        bake_additive(p, seq, skel, &mut tracks)?;
    }
    Ok(Clip { frames, tracks })
}

/// Additive deltas onto the base pose (UE local-space additive: rotation `delta * base`,
/// translation `base + delta`, scale `base * (1 + delta)`).
fn bake_additive(p: &Provider, seq: &AnimSequence, skel: &Skeleton, tracks: &mut [Option<Vec<Xform>>]) -> Result<()> {
    let base: Vec<Xform> = match seq.ref_pose_type.as_str() {
        "ABPT_AnimFrame" | "ABPT_AnimScaled" if seq.ref_pose_seq != ObjRef::Null => {
            let path = p.obj_package_path(seq.ref_pose_seq).context("RefPoseSeq does not resolve")?;
            let base_seq = decode(p, &path)?;
            let clip = decode_pose(p, &base_seq, skel)?;
            let f = if seq.ref_pose_type == "ABPT_AnimFrame" { (seq.ref_frame_index.max(0) as usize).min(clip.frames - 1) } else { 0 };
            (0..skel.refs.len()).map(|b| clip.tracks[b].as_ref().map_or(skel.refs.pose[b], |t| t[f])).collect()
        }
        _ => skel.refs.pose.clone(),
    };
    let frames = tracks.iter().flatten().map(Vec::len).max().unwrap_or(1).max(1);
    if seq.additive_type == "AAT_RotationOffsetMeshSpace" {
        // UE `AccumulateMeshSpaceRotationAdditiveToLocalPose`: the base pose's rotations go to
        // mesh space (parents first), the deltas apply there (translation / scale stay local),
        // then the rotations come back to local space.
        let parents: Vec<i32> = skel.refs.bones.iter().map(|b| b.parent).collect();
        let n = parents.len();
        let zero = Xform { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0; 3], scale: [0.0; 3] };
        let mut out: Vec<Vec<Xform>> = vec![Vec::with_capacity(frames); n];
        for f in 0..frames {
            let mut pose = base.clone();
            for b in 0..n {
                if parents[b] >= 0 {
                    pose[b].rot = qnorm(qmul(pose[parents[b] as usize].rot, pose[b].rot));
                }
            }
            for (b, x) in pose.iter_mut().enumerate() {
                let d = tracks[b].as_ref().map_or(zero, |t| t[f.min(t.len() - 1)]);
                x.rot = qnorm(qmul(d.rot, x.rot));
                x.trans = [x.trans[0] + d.trans[0], x.trans[1] + d.trans[1], x.trans[2] + d.trans[2]];
                x.scale = [x.scale[0] * (1.0 + d.scale[0]), x.scale[1] * (1.0 + d.scale[1]), x.scale[2] * (1.0 + d.scale[2])];
            }
            for b in (0..n).rev() {
                if parents[b] >= 0 {
                    let pr = pose[parents[b] as usize].rot;
                    pose[b].rot = qnorm(qmul([-pr[0], -pr[1], -pr[2], pr[3]], pose[b].rot));
                }
            }
            for (b, x) in pose.into_iter().enumerate() {
                out[b].push(x);
            }
        }
        for (t, o) in tracks.iter_mut().zip(out) {
            *t = Some(o);
        }
        return Ok(());
    }
    for (b, t) in tracks.iter_mut().enumerate() {
        // Like upstream's converter, every bone of an additive clip gets a track: bones the clip
        // doesn't store hold their base pose.
        let Some(t) = t else {
            *t = Some(vec![base[b]; frames]);
            continue;
        };
        let bp = base[b];
        for x in t.iter_mut() {
            let r = qmul(x.rot, bp.rot);
            *x = Xform {
                rot: qnorm(r),
                trans: [bp.trans[0] + x.trans[0], bp.trans[1] + x.trans[1], bp.trans[2] + x.trans[2]],
                scale: [bp.scale[0] * (1.0 + x.scale[0]), bp.scale[1] * (1.0 + x.scale[1]), bp.scale[2] * (1.0 + x.scale[2])],
            };
        }
    }
    Ok(())
}

pub fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub fn qnorm(q: [f32; 4]) -> [f32; 4] {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n > 1e-8 { [q[0] / n, q[1] / n, q[2] / n, q[3] / n] } else { [0.0, 0.0, 0.0, 1.0] }
}

/// One track's keys; empty component = not animated (keeps the bind value).
#[derive(Clone, Debug, Default)]
struct TrackKeys {
    rot: Vec<[f32; 4]>,
    rot_times: Vec<u32>,
    trans: Vec<[f32; 3]>,
    trans_times: Vec<u32>,
    scale: Option<Vec<[f32; 3]>>,
    scale_times: Vec<u32>,
    /// ACL samples at `i / rate`: frame f is sample f; a looping clip whose last sample was
    /// stripped (samples = frames - 1) wraps to sample 0 (upstream does the same).
    wrap: bool,
}

/// Index pair + alpha for frame `f` of `frames` over `n` keys (uniform or at `times`).
fn key_at(f: usize, frames: usize, n: usize, times: &[u32], wrap: bool) -> (usize, usize, f32) {
    if n <= 1 {
        return (0, 0, 0.0);
    }
    if wrap {
        return (f % n, f % n, 0.0);
    }
    if !times.is_empty() {
        let fr = f as u32;
        let hi = times.iter().position(|&t| t >= fr).unwrap_or(n - 1);
        if times[hi] <= fr || hi == 0 {
            return (hi, hi, 0.0);
        }
        let lo = hi - 1;
        let a = (f as f32 - times[lo] as f32) / (times[hi] as f32 - times[lo] as f32);
        return (lo, hi, a);
    }
    if n == frames {
        return (f, f, 0.0);
    }
    let pos = if frames > 1 { f as f32 * (n - 1) as f32 / (frames - 1) as f32 } else { 0.0 };
    let lo = (pos.floor() as usize).min(n - 1);
    let hi = (lo + 1).min(n - 1);
    (lo, hi, pos - lo as f32)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

impl TrackKeys {
    fn sample(&self, f: usize, frames: usize, x: &mut Xform) {
        if !self.rot.is_empty() {
            let (a, b, t) = key_at(f, frames, self.rot.len(), &self.rot_times, self.wrap);
            let (qa, mut qb) = (self.rot[a], self.rot[b]);
            if t == 0.0 {
                x.rot = qa;
            } else {
                if qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3] < 0.0 {
                    qb = [-qb[0], -qb[1], -qb[2], -qb[3]];
                }
                x.rot = qnorm([qa[0] + (qb[0] - qa[0]) * t, qa[1] + (qb[1] - qa[1]) * t, qa[2] + (qb[2] - qa[2]) * t, qa[3] + (qb[3] - qa[3]) * t]);
            }
        }
        if !self.trans.is_empty() {
            let (a, b, t) = key_at(f, frames, self.trans.len(), &self.trans_times, self.wrap);
            x.trans = lerp3(self.trans[a], self.trans[b], t);
        }
        if let Some(s) = &self.scale
            && !s.is_empty()
        {
            let (a, b, t) = key_at(f, frames, s.len(), &self.scale_times, self.wrap);
            x.scale = lerp3(s[a], s[b], t);
        }
    }
}

// ------------------------------------------------------------------ UE classic codecs

const ACF_NONE: u8 = 0;
const ACF_FLOAT96: u8 = 1;
const ACF_FIXED48: u8 = 2;
const ACF_INTERVAL_FIXED32: u8 = 3;
const ACF_FIXED32: u8 = 4;
const ACF_FLOAT32: u8 = 5;
const ACF_IDENTITY: u8 = 6;

struct Stream<'a> {
    b: &'a [u8],
}

impl Stream<'_> {
    fn f(&self, o: usize) -> Result<f32> {
        Ok(f32::from_le_bytes(self.b.get(o..o + 4).context("anim stream short")?.try_into()?))
    }
    fn u16(&self, o: usize) -> Result<u16> {
        Ok(u16::from_le_bytes(self.b.get(o..o + 2).context("anim stream short")?.try_into()?))
    }
    fn u32(&self, o: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.b.get(o..o + 4).context("anim stream short")?.try_into()?))
    }
}

fn w_of(x: f32, y: f32, z: f32) -> f32 {
    let s = 1.0 - (x * x + y * y + z * z);
    if s > 0.0 { s.sqrt() } else { 0.0 }
}

/// 11/11/10-bit packed components, `DecodeFixed` (value − half) / half.
fn unpack_1110(p: u32) -> [f32; 3] {
    let x = (p >> 21) as i32;
    let y = ((p >> 10) & 0x7FF) as i32;
    let z = (p & 0x3FF) as i32;
    [(x - 1023) as f32 / 1023.0, (y - 1023) as f32 / 1023.0, (z - 511) as f32 / 511.0]
}

/// UE `FQuatFloat32NoW`: 11/11/10-bit mini floats.
fn unpack_float32_now(p: u32) -> [f32; 3] {
    fn mini(bits: u32, mant_bits: u32) -> f32 {
        // sign(1) exponent(3) mantissa(rest); UE's TFloatPacker<3, mant, true>.
        let total = 1 + 3 + mant_bits;
        let sign = (bits >> (total - 1)) & 1;
        let exp = (bits >> mant_bits) & 0x7;
        let mant = bits & ((1 << mant_bits) - 1);
        if exp == 0 && mant == 0 {
            return 0.0;
        }
        let e = exp as i32 - 3 + 127;
        let v = f32::from_bits(((e as u32) << 23) | (mant << (23 - mant_bits)));
        if sign == 1 { -v } else { v }
    }
    [mini(p >> 21, 7), mini((p >> 10) & 0x7FF, 7), mini(p & 0x3FF, 6)]
}

/// Decodes one component vector (`comps` = component mask, 7 = xyz) in `format` at `o`.
/// Returns the vector and the bytes consumed. `ranges` = (mins, extents) for interval formats.
fn read_vec(s: &Stream, o: usize, format: u8, comps: u8, ranges: ([f32; 3], [f32; 3]), rotation: bool, per_track: bool) -> Result<([f32; 3], usize)> {
    let has = |c: u8| comps & (1 << c) != 0;
    Ok(match format {
        ACF_NONE | ACF_FLOAT96 => {
            let mut v = [0f32; 3];
            let mut k = 0;
            for (c, x) in v.iter_mut().enumerate() {
                if has(c as u8) {
                    *x = s.f(o + 4 * k)?;
                    k += 1;
                }
            }
            (v, 4 * k)
        }
        ACF_FIXED48 => {
            let mut v = [0f32; 3];
            let mut k = 0;
            for (c, x) in v.iter_mut().enumerate() {
                if has(c as u8) {
                    let u = s.u16(o + 2 * k)? as i32;
                    // Per-track vectors: UE's DecodeFixed48_PerTrackComponent<7> ((v - 255) / 1).
                    *x = if rotation {
                        (u - 32767) as f32 / 32767.0
                    } else if per_track {
                        (u - 255) as f32
                    } else {
                        (u - 32767) as f32 / 32767.0 * 128.0
                    };
                    k += 1;
                }
            }
            (v, 2 * k)
        }
        ACF_INTERVAL_FIXED32 => {
            // Quaternions pack X in the top 11 bits; vectors pack Z there and X in the low 10.
            let u = unpack_1110(s.u32(o)?);
            let u = if rotation { u } else { [u[2], u[1], u[0]] };
            let (mins, ext) = ranges;
            let mut v = [0f32; 3];
            for c in 0..3 {
                if has(c as u8) {
                    v[c] = u[c] * ext[c] + mins[c];
                }
            }
            (v, 4)
        }
        ACF_FIXED32 => (unpack_1110(s.u32(o)?), 4),
        ACF_FLOAT32 => (unpack_float32_now(s.u32(o)?), 4),
        ACF_IDENTITY => ([0.0; 3], 0),
        x => bail!("unknown compression format {x}"),
    })
}

fn to_quat(v: [f32; 3]) -> [f32; 4] {
    [v[0], v[1], v[2], w_of(v[0], v[1], v[2])]
}

fn frame_table(s: &Stream, o: usize, n: usize, frames: usize) -> Result<Vec<u32>> {
    let o = o.div_ceil(4) * 4;
    (0..n).map(|k| if frames < 256 { Ok(*s.b.get(o + k).context("frame table short")? as u32) } else { s.u16(o + 2 * k).map(|v| v as u32) }).collect()
}

/// Keys of one component track in the constant/variable key-lerp layouts.
fn read_lerp_track(s: &Stream, off: i32, n: i32, format: u8, frames: usize, variable: bool, rotation: bool) -> Result<(Vec<[f32; 3]>, Vec<u32>)> {
    if off < 0 || n <= 0 {
        return Ok((vec![], vec![]));
    }
    let (mut o, n) = (off as usize, n as usize);
    // One key is stored uncompressed (Float96).
    let format = if n == 1 { ACF_FLOAT96 } else { format };
    let mut ranges = ([0f32; 3], [0f32; 3]);
    if format == ACF_INTERVAL_FIXED32 {
        ranges = ([s.f(o)?, s.f(o + 4)?, s.f(o + 8)?], [s.f(o + 12)?, s.f(o + 16)?, s.f(o + 20)?]);
        o += 24;
    }
    let mut keys = Vec::with_capacity(n);
    for _ in 0..n {
        let (v, used) = read_vec(s, o, format, 7, ranges, rotation, false)?;
        keys.push(v);
        o += used;
    }
    let times = if variable && n > 1 && n < frames { frame_table(s, o, n, frames)? } else { vec![] };
    Ok((keys, times))
}

/// Keys of one per-track-compressed component track (header: format, flags, key count).
fn read_per_track(s: &Stream, off: i32, frames: usize, rotation: bool) -> Result<(Vec<[f32; 3]>, Vec<u32>)> {
    if off < 0 {
        return Ok((vec![], vec![]));
    }
    let mut o = off as usize;
    let header = s.u32(o)?;
    o += 4;
    let format = ((header >> 28) & 0xF) as u8;
    let flags = ((header >> 24) & 0xF) as u8;
    let n = (header & 0x00FF_FFFF) as usize;
    let comps = if flags & 7 == 0 { 7 } else { flags & 7 };
    let mut ranges = ([0f32; 3], [0f32; 3]);
    if format == ACF_INTERVAL_FIXED32 {
        for c in 0..3 {
            if comps & (1 << c) != 0 {
                ranges.0[c] = s.f(o)?;
                ranges.1[c] = s.f(o + 4)?;
                o += 8;
            }
        }
    }
    let mut keys = Vec::with_capacity(n);
    for _ in 0..n {
        let (v, used) = read_vec(s, o, format, comps, ranges, rotation, true)?;
        keys.push(v);
        o += used;
    }
    let times = if flags & 8 != 0 && n > 1 { frame_table(s, o, n, frames)? } else { vec![] };
    Ok((keys, times))
}

fn decode_ue(d: &UeData, ntracks: usize, frames: usize) -> Result<Vec<Option<TrackKeys>>> {
    let s = Stream { b: &d.stream };
    let mut out = Vec::with_capacity(ntracks);
    for t in 0..ntracks {
        let mut k = TrackKeys::default();
        let (tr, rt, sc) = match d.key_format {
            2 => {
                let to = d.track_offsets.get(2 * t).copied().unwrap_or(-1);
                let ro = d.track_offsets.get(2 * t + 1).copied().unwrap_or(-1);
                let so = if d.scale_strip > 0 { d.scale_offsets.get(t * d.scale_strip).copied().unwrap_or(-1) } else { -1 };
                (read_per_track(&s, to, frames, false)?, read_per_track(&s, ro, frames, true)?, if d.scale_offsets.is_empty() { (vec![], vec![]) } else { read_per_track(&s, so, frames, false)? })
            }
            0 | 1 => {
                let variable = d.key_format == 1;
                let g = |i: usize| d.track_offsets.get(4 * t + i).copied().unwrap_or(-1);
                let tr = read_lerp_track(&s, g(0), g(1), d.trans_format, frames, variable, false)?;
                let rt = read_lerp_track(&s, g(2), g(3), d.rot_format, frames, variable, true)?;
                let sc = if d.scale_strip >= 2 && !d.scale_offsets.is_empty() {
                    let so = d.scale_offsets.get(t * d.scale_strip).copied().unwrap_or(-1);
                    let sn = d.scale_offsets.get(t * d.scale_strip + 1).copied().unwrap_or(0);
                    read_lerp_track(&s, so, sn, d.scale_format, frames, variable, false)?
                } else {
                    (vec![], vec![])
                };
                (tr, rt, sc)
            }
            x => bail!("unknown key encoding format {x}"),
        };
        k.trans = tr.0;
        k.trans_times = tr.1;
        k.rot = rt.0.into_iter().map(to_quat).collect();
        k.rot_times = rt.1;
        if !sc.0.is_empty() {
            k.scale = Some(sc.0);
            k.scale_times = sc.1;
        }
        // A track with nothing stored (identity everywhere) still animates to identity in UE.
        if k.rot.is_empty() {
            k.rot = vec![[0.0, 0.0, 0.0, 1.0]];
        }
        if k.trans.is_empty() {
            k.trans = vec![[0.0; 3]];
        }
        out.push(Some(k));
    }
    Ok(out)
}

/// Decodes an anim and its skeleton (or `skeleton_override`) in one go.
pub fn decode_with_skeleton(p: &Provider, path: &str, skeleton_override: Option<&str>) -> Result<(AnimSequence, std::sync::Arc<Skeleton>, Clip)> {
    let seq = decode(p, path)?;
    let skel = match skeleton_override {
        Some(s) => skeleton::decode(p, s)?,
        None => skeleton::decode_ref(p, seq.skeleton).with_context(|| format!("{path}: skeleton"))?,
    };
    let clip = decode_pose(p, &seq, &skel)?;
    Ok((seq, skel, clip))
}
