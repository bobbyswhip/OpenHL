//! `USkeleton` and `FReferenceSkeleton` (UE4.27 cooked, HL build) → bone names, parents,
//! reference (bind) pose, sockets and per-bone translation-retargeting modes.
//!
//! Native layout after the tagged properties (UE4.27 `USkeleton::Serialize`,
//! CUE4Parse `FReferenceSkeleton`, reimplemented): `FReferenceSkeleton` = TArray of
//! `FMeshBoneInfo` (FName, parent i32), TArray of `FTransform` (quat, translation, scale),
//! TMap<FName, i32> name → index. The same struct is embedded in every `USkeletalMesh`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, ensure};

use super::acl::Xform;
use crate::props::Value;
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object};

#[derive(Clone, Debug)]
pub struct Bone {
    pub name: String,
    pub parent: i32,
}

#[derive(Clone, Debug, Default)]
pub struct RefSkeleton {
    pub bones: Vec<Bone>,
    /// Local bind pose per bone (UE space, cm).
    pub pose: Vec<Xform>,
}

impl RefSkeleton {
    pub fn len(&self) -> usize {
        self.bones.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name.eq_ignore_ascii_case(name))
    }
}

/// Reads an `FReferenceSkeleton`.
pub fn read_ref_skeleton(r: &mut Reader, names: &[String]) -> Result<RefSkeleton> {
    let n = r.count(12)?;
    let mut bones = Vec::with_capacity(n);
    for _ in 0..n {
        let name = crate::props::read_fname(r, names)?;
        let parent = r.i32()?;
        bones.push(Bone { name, parent });
    }
    let np = r.count(40)?;
    ensure!(np == n, "reference pose has {np} transforms for {n} bones");
    let mut pose = Vec::with_capacity(np);
    for _ in 0..np {
        let q = r.vec4()?;
        let t = r.vec3()?;
        let s = r.vec3()?;
        pose.push(Xform { rot: q, trans: t, scale: s });
    }
    let nm = r.count(12)?;
    r.skip(nm * 12)?;
    for (i, b) in bones.iter().enumerate() {
        ensure!(b.parent < i as i32 && (i == 0) == (b.parent < 0), "bone {i} {} has parent {}", b.name, b.parent);
    }
    Ok(RefSkeleton { bones, pose })
}

/// A `USkeletalMeshSocket` (skeleton or mesh).
#[derive(Clone, Debug)]
pub struct Socket {
    pub name: String,
    pub bone: String,
    pub location: [f32; 3],
    /// Pitch, yaw, roll (degrees).
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
}

/// Reads the socket objects of a `Sockets` property.
pub fn read_sockets(p: &Provider, o: &Object) -> Vec<Socket> {
    let mut out = vec![];
    for v in o.props.array("Sockets").unwrap_or(&[]) {
        let Value::Object(i) = v else { continue };
        let Ok(s) = Object::load_ref(p, o.resolve(p, *i)) else { continue };
        out.push(Socket {
            name: s.props.name("SocketName").unwrap_or(s.name()).to_owned(),
            bone: s.props.name("BoneName").unwrap_or("None").to_owned(),
            location: s.props.vector("RelativeLocation").unwrap_or([0.0; 3]),
            rotation: s.props.rotator("RelativeRotation").unwrap_or([0.0; 3]),
            scale: s.props.vector("RelativeScale").unwrap_or([1.0; 3]),
        });
    }
    out
}

#[derive(Clone, Debug)]
pub struct Skeleton {
    /// Package path (`/Game/...`).
    pub path: String,
    pub name: String,
    pub refs: RefSkeleton,
    pub sockets: Vec<Socket>,
    /// `BoneTree[i].TranslationRetargetingMode` (`EBoneTranslationRetargetingMode::…`, "" = Animation).
    pub retarget_modes: Vec<String>,
}

impl Skeleton {
    /// `<path>.<name>` (what sidecars record as `skeleton`).
    pub fn object_path(&self) -> String {
        format!("{}.{}", self.path, self.name)
    }
}

fn cache() -> &'static Mutex<HashMap<String, Arc<Skeleton>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<Skeleton>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Decodes the `Skeleton` of a package (cached per process).
pub fn decode(p: &Provider, path: &str) -> Result<Arc<Skeleton>> {
    let key = path.split('.').next().unwrap_or(path).to_ascii_lowercase();
    if let Some(s) = cache().lock().unwrap().get(&key) {
        return Ok(s.clone());
    }
    let h = p.header_by_path(path.split('.').next().unwrap_or(path))?;
    let idx = (0..h.exports.len()).find(|&i| p.class_name(&h, i) == "Skeleton").context("no Skeleton export")?;
    let o = Object::load(p, h, idx)?;
    let s = Arc::new(decode_object(p, &o)?);
    cache().lock().unwrap().insert(key, s.clone());
    Ok(s)
}

/// Decodes a skeleton by object reference (e.g. a mesh's or an animation's `Skeleton`).
pub fn decode_ref(p: &Provider, r: ObjRef) -> Result<Arc<Skeleton>> {
    let path = p.obj_package_path(r).context("skeleton reference does not resolve")?;
    decode(p, &path)
}

pub fn decode_object(p: &Provider, o: &Object) -> Result<Skeleton> {
    let mut r = Reader::at(&o.bytes, o.native_pos);
    let refs = read_ref_skeleton(&mut r, &o.header.names).with_context(|| format!("{}: reference skeleton", o.header.path))?;
    let mut retarget_modes = vec![String::new(); refs.len()];
    if let Some(tree) = o.props.array("BoneTree") {
        for (i, n) in tree.iter().enumerate().take(refs.len()) {
            if let Some(m) = n.as_struct().and_then(|s| s.name("TranslationRetargetingMode")) {
                retarget_modes[i] = m.to_owned();
            }
        }
    }
    Ok(Skeleton { path: o.header.path.clone(), name: o.name().to_owned(), refs, sockets: read_sockets(p, o), retarget_modes })
}
