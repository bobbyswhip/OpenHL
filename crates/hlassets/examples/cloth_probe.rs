//! Dev-only (robe cloth): `cloth_probe [mesh package]` dumps a skeletal mesh's Chaos clothing: the
//! `ClothingAssetCommon` exports (LOD data shape, weight maps, configs), the render sections' cloth
//! mapping, and the physics asset's collision bodies. Default: HL's female student robe.
use std::sync::Arc;

use hlassets::{locate, props::Value, provider::Provider, zen::Object};

fn short(v: &Value, depth: usize) -> String {
    let pad = "  ".repeat(depth);
    match v {
        Value::Array(a) if a.len() > 4 => format!("[{} items; first: {}]", a.len(), short(&a[0], depth + 1)),
        Value::Array(a) => format!("[{}]", a.iter().map(|x| short(x, depth + 1)).collect::<Vec<_>>().join(", ")),
        Value::Map(m) => format!("{{map {} entries: {}}}", m.len(), m.iter().take(8).map(|(k, v)| format!("{k:?} => {}", short(v, depth + 1))).collect::<Vec<_>>().join("; ")),
        Value::Struct { ty, props } => {
            let mut s = format!("{ty} {{");
            for p in props.0.iter() {
                s += &format!("\n{pad}  {}[{}] = {}", p.name, p.array_index, short(&p.value, depth + 1));
            }
            s + "}"
        }
        other => format!("{other:?}"),
    }
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let pkg = std::env::args().nth(1).unwrap_or_else(|| "/Game/RiggedObjects/Characters/Human/Clothing/Robe_F/Robe01/SK_hum_f_robe_sturobe01_master_clothjoint".into());
    let h = p.header_by_path(&pkg)?;
    for i in 0..h.exports.len() {
        let class = p.class_name(&h, i);
        if !matches!(class.as_str(), "ClothingAssetCommon" | "ChaosClothConfig" | "ChaosClothSharedSimConfig") {
            continue;
        }
        let o = Object::load(&p, h.clone(), i)?;
        println!("=== #{i} {} ({class}) outer {:?}", h.exports[i].name, h.exports[i].outer);
        for pr in o.props.0.iter() {
            println!("  {}[{}] = {}", pr.name, pr.array_index, short(&pr.value, 1));
        }
    }
    let mesh = hlassets::decode::skeletalmesh::decode(&p, &pkg, hlassets::decode::skeletalmesh::Options { lod0_only: true, morphs: false })?;
    for l in &mesh.lods {
        println!("LOD{} verts {}", l.index, l.mesh.positions.len());
        for (si, s) in l.sections.iter().enumerate() {
            let m = hlassets::export::skeletal::material_name(&mesh, hlassets::export::skeletal::section_material(l, si));
            println!("  section {si} {m}: verts {} tris {} disabled {} cloth_asset {} mapping {}{}", s.num_vertices, s.num_triangles, s.disabled, s.cloth_asset, s.cloth_mapping.len(), s.cloth_mapping.first().map(|m| format!(" first {m:?}")).unwrap_or_default());
        }
    }
    for (i, b) in mesh.refs.bones.iter().enumerate().take(130) {
        if b.name.contains("Cloth") || i == 13 { println!("bone {i} {} parent {}", b.name, b.parent); }
    }
    // Physics assets referenced by the clothing.
    let mut seen = std::collections::HashSet::new();
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "ClothingAssetCommon" { continue }
        let o = Object::load(&p, h.clone(), i)?;
        let Some(pa) = o.props.object("PhysicsAsset") else { continue };
        let r = o.resolve(&p, pa);
        let Some(pkg) = p.obj_package_path(r) else { continue };
        if !seen.insert(pkg.clone()) { continue }
        println!("=== physics asset {pkg}");
        let ph = p.header_by_path(&pkg)?;
        for j in 0..ph.exports.len() {
            let c = p.class_name(&ph, j);
            if c != "SkeletalBodySetup" { continue }
            let b = Object::load(&p, ph.clone(), j)?;
            println!("  body {}: bone {:?} agg {}", ph.exports[j].name, b.props.name("BoneName"), b.props.get("AggGeom").map(|v| short(v, 2)).unwrap_or_default());
        }
    }
    for a in hlassets::decode::cloth::for_mesh(&p, &pkg)? {
        let m = &a.lod0;
        let md = |v: &[f32]| (v.iter().cloned().fold(f32::MAX, f32::min), v.iter().cloned().fold(f32::MIN, f32::max), v.iter().filter(|x| **x <= 0.0).count());
        println!("asset {}: {} verts {} tris, bones {:?} ref {}, maxdist {:?} backstop {:?} radius {:?} drive {:?}
  config {:?}
  colliders {}", a.name, m.positions.len(), m.indices.len() / 3, a.bones, a.reference_bone, md(&m.max_distance), md(&m.backstop_distance), md(&m.backstop_radius), md(&m.anim_drive), a.config, a.colliders.len());
        for c in &a.colliders { println!("    {c:?}"); }
    }
    Ok(())
}
