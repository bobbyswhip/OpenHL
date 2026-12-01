//! Static mesh → LOD glbs + the world-pool sidecar (M2 + M2.5 `lods` +
//! `ue_bounds`), with simple collision from the BodySetup's `AggGeom`
//! converted to glTF space (hlconv `LevelExport.Collision`).

use anyhow::Result;
use serde_json::{Value, json};

use super::glb;
use crate::decode::math::{D3, DQ, Xf, gl};
use crate::decode::staticmesh::StaticMesh;
use crate::props::{Properties, Value as PV};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

#[derive(Default, Debug, Clone)]
pub struct CollisionStats {
    pub boxes: usize,
    pub spheres: usize,
    pub capsules: usize,
    pub convex: usize,
    pub tapered_ignored: usize,
    pub convex_without_verts: usize,
}

/// What collision HL cooked for a static mesh, from its BodySetup: the sidecar's `collision.body` (rc179).
/// HL's project sets `DefaultShapeComplexity = CTF_UseSimpleAsComplex` (Phoenix DefaultEngine.ini,
/// PhysicsSettings), so a BodySetup without `AggGeom` elements and without its own `CollisionTraceFlag`
/// (or with `CTF_UseSimpleAsComplex`), or a mesh without a BodySetup, has no collision geometry at all:
/// UE cooks no triangles for it (its BodySetup's cooked physics is an empty 84-byte container: all 5,540
/// such meshes of the build), so nothing in HL can stand on it or bump into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    /// `AggGeom` holds shapes (exported, or unreadable: the trimesh fallback stands in for them).
    Simple,
    /// `CTF_UseComplexAsSimple`: the triangles are the simple collision (HL's `_COL` floors).
    ComplexAsSimple,
    /// An explicit `CTF_UseSimpleAndComplex` without simple shapes: HL cooked its triangles (complex traces;
    /// the Hogsmeade shops' floors and stair collision meshes are authored so). Kept solid.
    ComplexOnly,
    /// No simple shapes and no cooked triangles (or no BodySetup at all): no collision in HL.
    NoSimple,
}

impl BodyKind {
    /// The sidecar's `collision.body` value.
    pub fn as_str(self) -> &'static str {
        match self {
            BodyKind::Simple => "simple",
            BodyKind::ComplexAsSimple => "complex_as_simple",
            BodyKind::ComplexOnly => "complex_only",
            BodyKind::NoSimple => "no_simple",
        }
    }

    /// From a BodySetup's properties (`None`: the mesh has no BodySetup).
    pub fn of(body_setup: Option<&Properties>) -> BodyKind {
        let Some(bs) = body_setup else { return BodyKind::NoSimple };
        let flag = bs.name("CollisionTraceFlag").unwrap_or("");
        if flag.ends_with("UseComplexAsSimple") {
            return BodyKind::ComplexAsSimple;
        }
        const ELEMS: [&str; 5] = ["BoxElems", "SphereElems", "SphylElems", "ConvexElems", "TaperedCapsuleElems"];
        let agg = bs.strukt("AggGeom");
        if agg.is_some_and(|a| ELEMS.iter().any(|k| a.array(k).is_some_and(|e| !e.is_empty()))) {
            BodyKind::Simple
        } else if flag.ends_with("UseSimpleAndComplex") {
            BodyKind::ComplexOnly
        } else {
            BodyKind::NoSimple
        }
    }
}

/// (shapes, use_trimesh, body kind; `None` = the BodySetup could not be read, so the kind is unknown)
pub fn collision(p: &Provider, mesh: &StaticMesh, stats: &mut CollisionStats) -> (Vec<Value>, bool, Option<BodyKind>) {
    let mut shapes = vec![];
    let bs = match mesh.body_setup {
        r @ ObjRef::Export { .. } => match Object::load_ref(p, r) {
            Ok(o) => o,
            Err(_) => return (shapes, true, None),
        },
        _ => return (shapes, true, Some(BodyKind::NoSimple)),
    };
    let kind = BodyKind::of(Some(&bs.props));
    let complex = kind == BodyKind::ComplexAsSimple;
    if !complex && let Some(agg) = bs.props.strukt("AggGeom") {
        let elems = |k: &str| agg.array(k).unwrap_or(&[]).iter().filter_map(PV::as_struct).cloned().collect::<Vec<Properties>>();
        let center = |e: &Properties| D3::from_f32(e.vector("Center").unwrap_or([0.0; 3]));
        let rot = |e: &Properties| {
            let r = e.rotator("Rotation").unwrap_or([0.0; 3]);
            DQ::from_rotator(r[0] as f64, r[1] as f64, r[2] as f64)
        };
        let f = |e: &Properties, k: &str| e.f32(k).unwrap_or(0.0) as f64;
        for b in elems("BoxElems") {
            let he = gl::dir(D3::new(f(&b, "X"), f(&b, "Y"), f(&b, "Z"))).scale(0.005);
            shapes.push(json!({"type": "box", "center": gl::arr(gl::pos(center(&b)), 5), "rotation": gl::qarr(gl::rot(rot(&b))), "half_extents": gl::arr(he, 5)}));
            stats.boxes += 1;
        }
        for s in elems("SphereElems") {
            shapes.push(json!({"type": "sphere", "center": gl::arr(gl::pos(center(&s)), 5), "radius": gl::r(f(&s, "Radius") * 0.01, 5)}));
            stats.spheres += 1;
        }
        for c in elems("SphylElems") {
            shapes.push(json!({
                "type": "capsule",
                "center": gl::arr(gl::pos(center(&c)), 5),
                "rotation": gl::qarr(gl::rot(rot(&c))),
                "radius": gl::r(f(&c, "Radius") * 0.01, 5),
                "half_height": gl::r(f(&c, "Length") * 0.005, 5),
            }));
            stats.capsules += 1;
        }
        for cv in elems("ConvexElems") {
            let verts: Vec<[f32; 3]> = cv.array("VertexData").unwrap_or(&[]).iter().filter_map(PV::as_vector).collect();
            if verts.is_empty() {
                stats.convex_without_verts += 1;
                continue;
            }
            let mut t = cv.strukt("Transform").map_or(Xf::IDENTITY, |t| {
                let q = match t.get("Rotation") {
                    Some(PV::Quat(q)) => *q,
                    _ => [0.0, 0.0, 0.0, 0.0],
                };
                Xf::from_quat_parts(t.vector("Translation").unwrap_or([0.0; 3]), q, t.vector("Scale3D").unwrap_or([0.0; 3]))
            });
            if t.s.len() < 1e-6 {
                t.s = D3::ONE;
            }
            let pts: Vec<[f64; 3]> = verts.iter().map(|v| gl::arr(gl::pos(t.apply(D3::from_f32(*v))), 4)).collect();
            shapes.push(json!({"type": "convex", "points": pts}));
            stats.convex += 1;
        }
        stats.tapered_ignored += agg.array("TaperedCapsuleElems").map_or(0, <[PV]>::len);
    }
    let trimesh = shapes.is_empty();
    (shapes, trimesh, Some(kind))
}

/// The sidecar `collision` block: shapes, the trimesh fallback flag and (when known) the body kind.
pub fn collision_json(shapes: Vec<Value>, use_trimesh: bool, kind: Option<BodyKind>) -> Value {
    let mut c = json!({"shapes": shapes, "use_trimesh": use_trimesh});
    if let Some(k) = kind {
        c["body"] = json!(k.as_str());
    }
    c
}

/// The body kind of the static mesh package `path` (a bent spline segment's `<mesh>#spline{..}` path: its
/// base mesh's), from its BodySetup alone (no LOD buffers read): what [`collision`] would write.
pub fn body_kind_of(p: &Provider, path: &str) -> Result<BodyKind> {
    // HL's cable components (`decode::cablemesh`, generated meshes) have no BodySetup.
    if path.starts_with(crate::decode::cablemesh::PACKAGE) {
        return Ok(BodyKind::NoSimple);
    }
    let (pkg, _) = crate::decode::splinemesh::SplineParams::split(path);
    let mesh = crate::decode::staticmesh::decode_summary(p, pkg)?;
    match mesh.body_setup {
        r @ ObjRef::Export { .. } => Ok(BodyKind::of(Some(&Object::load_ref(p, r)?.props))),
        _ => Ok(BodyKind::NoSimple),
    }
}

/// Material slot names as the sidecar lists them (material object name, "" if none).
pub fn material_slots(mesh: &StaticMesh) -> Vec<String> {
    mesh.materials.iter().map(|m| m.material_name.clone()).collect()
}

/// LOD glbs (file name, bytes) + the world-pool sidecar for pool key `key`.
pub fn export(p: &Provider, mesh: &StaticMesh, key: &str, stats: &mut CollisionStats) -> Result<(super::Files, Value)> {
    let (shapes, use_trimesh, kind) = collision(p, mesh, stats);
    let mut files = vec![];
    let mut lods = vec![];
    for (i, lod) in mesh.lods.iter().filter(|l| !l.positions.is_empty() && !l.indices.is_empty()).enumerate() {
        let name = if i == 0 { format!("{key}.glb") } else { format!("{key}_LOD{}.glb", lod.index) };
        files.push((name.clone(), glb::write_lod(mesh, lod, key)));
        let ss = mesh.screen_sizes.get(lod.index as usize).copied().unwrap_or(0.0) as f64;
        lods.push(json!({"index": lod.index, "screen_size": gl::r(ss, 5), "glb": format!("meshes/{name}"), "tris": lod.indices.len() / 3}));
    }
    anyhow::ensure!(!files.is_empty(), "static mesh has no LODs with data");
    let o = D3::from_f32(mesh.origin);
    let e = D3::from_f32(mesh.extent);
    let sidecar = json!({
        "path": mesh.path,
        "bounds": {"min": gl::arr(gl::pos(o.sub(e)), 5), "max": gl::arr(gl::pos(o.add(e)), 5)},
        "material_slots": material_slots(mesh),
        "collision": collision_json(shapes, use_trimesh, kind),
        "lods": lods,
        "ue_bounds": {"origin": gl::arr(o, 4), "extent": gl::arr(e, 4), "sphere_radius": gl::r(mesh.radius as f64, 4)},
    });
    Ok((files, sidecar))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::Property;

    fn prop(name: &str, value: PV) -> Property {
        Property { name: name.into(), array_index: 0, value }
    }

    fn agg(elems: &str, n: usize) -> Property {
        let elem = PV::Struct { ty: "KConvexElem".into(), props: Properties::default() };
        prop("AggGeom", PV::Struct { ty: "KAggregateGeom".into(), props: Properties(vec![prop(elems, PV::Array(vec![elem; n]))]) })
    }

    fn trace(flag: &str) -> Property {
        prop("CollisionTraceFlag", PV::Name(format!("ECollisionTraceFlag::{flag}")))
    }

    /// rc179: the BodySetup decides what HL cooked: shapes, complex-as-simple, triangles for complex traces, or
    /// nothing (no `AggGeom` elements under HL's `CTF_UseSimpleAsComplex` project default; no BodySetup).
    #[test]
    fn body_kind_reads_the_body_setup() {
        assert_eq!(BodyKind::of(None), BodyKind::NoSimple, "no BodySetup: no collision at all");
        assert_eq!(BodyKind::of(Some(&Properties::default())), BodyKind::NoSimple, "HL's SM_HW_SD_SealedDoor_Ceiling: DefaultInstance only");
        assert_eq!(BodyKind::of(Some(&Properties(vec![agg("BoxElems", 0)]))), BodyKind::NoSimple, "empty AggGeom");
        assert_eq!(BodyKind::of(Some(&Properties(vec![agg("ConvexElems", 1)]))), BodyKind::Simple);
        assert_eq!(BodyKind::of(Some(&Properties(vec![agg("TaperedCapsuleElems", 2)]))), BodyKind::Simple, "shapes we cannot export still count");
        assert_eq!(BodyKind::of(Some(&Properties(vec![trace("CTF_UseComplexAsSimple")]))), BodyKind::ComplexAsSimple);
        assert_eq!(BodyKind::of(Some(&Properties(vec![trace("CTF_UseComplexAsSimple"), agg("BoxElems", 3)]))), BodyKind::ComplexAsSimple, "the flag wins over AggGeom");
        assert_eq!(BodyKind::of(Some(&Properties(vec![trace("CTF_UseSimpleAndComplex")]))), BodyKind::ComplexOnly, "triangles cooked (the Hogsmeade shop floors)");
        assert_eq!(BodyKind::of(Some(&Properties(vec![trace("CTF_UseSimpleAsComplex")]))), BodyKind::NoSimple, "the project default spelled out: nothing cooked");
        assert_eq!(BodyKind::of(Some(&Properties(vec![trace("CTF_UseSimpleAsComplex"), agg("SphylElems", 1)]))), BodyKind::Simple);
    }

    /// The sidecar carries `body` when the kind is known, and nothing (an older sidecar's shape) when not.
    #[test]
    fn collision_json_carries_the_body_kind() {
        let c = collision_json(vec![], true, Some(BodyKind::NoSimple));
        assert_eq!(c, json!({"shapes": [], "use_trimesh": true, "body": "no_simple"}));
        assert_eq!(collision_json(vec![], true, Some(BodyKind::ComplexAsSimple))["body"], "complex_as_simple");
        assert_eq!(collision_json(vec![], true, Some(BodyKind::ComplexOnly))["body"], "complex_only");
        assert_eq!(collision_json(vec![], true, None), json!({"shapes": [], "use_trimesh": true}));
    }

    /// Real install (skipped without one): the Hufflepuff barrel tunnel's meshes as HL ships them.
    #[test]
    fn hl_body_kinds_round_the_hufflepuff_barrel() {
        let Ok(install) = crate::locate::find_install() else {
            eprintln!("no HL install: skipped");
            return;
        };
        let p = Provider::for_install(&install).expect("provider");
        let kind = |path: &str| body_kind_of(&p, path).unwrap_or_else(|e| panic!("{path}: {e:#}"));
        // The ceiling whose render triangles crossed the tunnel: no simple collision.
        assert_eq!(kind("/Game/Environment/Hogwarts/SUB_SlytherinDungeon/Static_Mesh/Kit_INT/SM_HW_SD_SealedDoor_Ceiling"), BodyKind::NoSimple);
        // The barrel itself: simple shapes (the tunnel floor, ramp and walls).
        assert_eq!(kind("/Game/Environment/Hogwarts/SUB_HufflepuffBasement/Static_Mesh/SM_HW_HB_Barrel_Entrance"), BodyKind::Simple);
        // A `_COL` floor: complex as simple.
        assert_eq!(kind("/Game/Environment/BanditCamps/CampB/meshes/Tents/Components/SM_COL_CampB_TentA"), BodyKind::ComplexAsSimple);
        assert_eq!(kind(&format!("{}#cable{{}}", crate::decode::cablemesh::PACKAGE)), BodyKind::NoSimple, "cables have no BodySetup");
        // The music shop's floors: no simple shapes, but HL cooked their triangles (`CTF_UseSimpleAndComplex`).
        assert_eq!(kind("/Game/Environment/Hogsmeade/BLDG_Music/Meshes/SM_HM_Music_Int_Floors"), BodyKind::ComplexOnly);
    }
}
