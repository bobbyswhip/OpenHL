// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;

use common::*;
use packs::model::{AlphaMode, MagFilter, MinFilter, Model, Wrap};
use packs::{Deadline, Info, Kind, Limits, Loaded, Rule, disarm, load_canonical};
use serde_json::json;

const L: Limits = Limits::DEFAULT;

fn run(bytes: &[u8]) -> Result<packs::Canonical, packs::Reject> {
    disarm(Kind::Model, bytes, &L, &Deadline::none())
}

fn rule(bytes: &[u8]) -> Rule {
    match run(bytes) {
        Ok(_) => panic!("accepted a model that must be rejected"),
        Err(e) => e.rule,
    }
}

fn err(bytes: &[u8]) -> packs::Reject {
    run(bytes).expect_err("accepted a model that must be rejected")
}

fn model(bytes: &[u8]) -> (packs::Canonical, Model) {
    let c = run(bytes).unwrap_or_else(|e| panic!("rejected: {e}"));
    let Loaded::Model(m) = load_canonical(Kind::Model, &c.bytes, &L).unwrap() else { unreachable!() };
    (c, m)
}

#[test]
fn triangle_round_trip() {
    let (c, m) = model(&triangle().build());
    let Info::Model { vertices, triangles, primitives, materials, images, bounds, ignored_extensions } = c.info.clone() else { unreachable!() };
    assert_eq!((vertices, triangles, primitives, materials, images), (3, 1, 1, 1, 0));
    assert_eq!(bounds, [[0.0, 0.0, 0.0], [1.0, 1.0, 0.0]]);
    assert!(ignored_extensions.is_empty());
    assert_eq!(m.primitives[0].positions, [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
    assert_eq!(m.primitives[0].normals, [[0.0, 0.0, 1.0]; 3]);
    assert_eq!(m.primitives[0].uvs, [[0.0, 0.0]; 3]);
    assert_eq!(m.primitives[0].indices, [0, 1, 2]);
    assert_eq!(m.primitives[0].material, Some(0));
    assert_eq!(m.materials[0].base_color, [1.0, 0.5, 0.25, 1.0]);
    assert_eq!(m.materials[0].metallic, 0.0);
    assert_eq!(m.materials[0].alpha_mode, AlphaMode::Opaque);
    // The canonical form is a fixed point: encode(load(x)) == x.
    assert_eq!(packs::model::encode(&m).unwrap(), c.payload());
}

#[test]
fn textured_model_keeps_a_canonical_image() {
    let (c, m) = model(&textured_triangle().build());
    assert_eq!(m.images.len(), 1);
    assert_eq!((m.images[0].width, m.images[0].height), (4, 4));
    assert_eq!(m.images[0].pixels, rgba_pattern(4, 4));
    let t = m.materials[0].base_color_texture.unwrap();
    assert_eq!(t.image, 0);
    assert_eq!((t.sampler.mag, t.sampler.min, t.sampler.wrap_s, t.sampler.wrap_t), (MagFilter::Nearest, MinFilter::LinearMipmapLinear, Wrap::ClampToEdge, Wrap::Repeat));
    assert_eq!(m.primitives[0].uvs, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
    assert_eq!(packs::model::encode(&m).unwrap(), c.payload());
}

#[test]
fn materials_and_extensions() {
    let mut g = triangle();
    g.json["extensionsUsed"] = json!(["KHR_materials_unlit", "KHR_materials_emissive_strength", "KHR_materials_specular", "KHR_texture_transform"]);
    g.json["materials"][0]["alphaMode"] = json!("MASK");
    g.json["materials"][0]["alphaCutoff"] = json!(0.25);
    g.json["materials"][0]["doubleSided"] = json!(true);
    g.json["materials"][0]["emissiveFactor"] = json!([1.0, 0.5, 0.0]);
    g.json["materials"][0]["extensions"] = json!({"KHR_materials_unlit": {}, "KHR_materials_emissive_strength": {"emissiveStrength": 4.0}, "KHR_materials_specular": {"specularFactor": 0.3}});
    let (c, m) = model(&g.build());
    let mat = &m.materials[0];
    assert_eq!((mat.alpha_mode, mat.alpha_cutoff, mat.double_sided, mat.unlit, mat.emissive_strength), (AlphaMode::Mask, 0.25, true, true, 4.0));
    let Info::Model { ignored_extensions, .. } = c.info else { unreachable!() };
    assert_eq!(ignored_extensions, ["KHR_materials_specular", "KHR_texture_transform"]);
}

#[test]
fn node_transforms_flatten_into_model_space() {
    // Translation + scale: positions move, normals stay unit length.
    let mut g = triangle();
    g.json["nodes"][0]["translation"] = json!([10.0, 0.0, 0.0]);
    g.json["nodes"][0]["scale"] = json!([2.0, 2.0, 2.0]);
    let (_, m) = model(&g.build());
    assert_eq!(m.primitives[0].positions, [[10.0, 0.0, 0.0], [12.0, 0.0, 0.0], [10.0, 2.0, 0.0]]);
    assert_eq!(m.primitives[0].normals[0], [0.0, 0.0, 1.0]);
    assert_eq!(m.bounds, [[10.0, 0.0, 0.0], [12.0, 2.0, 0.0]]);
    // A mirroring scale flips the winding so front faces stay front faces.
    let mut g = triangle();
    g.json["nodes"][0]["scale"] = json!([-1.0, 1.0, 1.0]);
    let (_, m) = model(&g.build());
    assert_eq!(m.primitives[0].indices, [0, 2, 1]);
    assert_eq!(m.primitives[0].normals[0], [0.0, 0.0, 1.0]);
    // Parent matrix x child TRS, and instancing: two nodes share mesh 0 -> two draws.
    let mut g = triangle();
    g.json["nodes"] = json!([
        {"matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,5,0,1], "children": [1, 2]},
        {"mesh": 0},
        {"mesh": 0, "translation": [0, 0, -3]}
    ]);
    let (c, m) = model(&g.build());
    assert_eq!(m.primitives.len(), 2);
    assert_eq!(m.primitives[1].positions[0], [0.0, 5.0, -3.0]);
    let Info::Model { triangles, .. } = c.info else { unreachable!() };
    assert_eq!(triangles, 2);
    // A 90 degree rotation about Y turns the +Z normal into +X.
    let mut g = triangle();
    let h = std::f32::consts::FRAC_1_SQRT_2;
    g.json["nodes"][0]["rotation"] = json!([0.0, h, 0.0, h]);
    let (_, m) = model(&g.build());
    let n = m.primitives[0].normals[0];
    assert!((n[0] - 1.0).abs() < 1e-6 && n[1].abs() < 1e-6 && n[2].abs() < 1e-6, "{n:?}");
}

#[test]
fn quantized_attributes_need_the_extension() {
    let mut g = triangle();
    // POSITION as normalized i16, NORMAL as normalized i8 (padded to 4 bytes per element).
    let pos: Vec<u8> = [[0i16, 0, 0, 0], [32767, 0, 0, 0], [0, 32767, 0, 0]].iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
    let nrm: Vec<u8> = [[0i8, 0, 127, 0]; 3].iter().flatten().map(|&v| v as u8).collect();
    let pv = g.view(&pos);
    let nv = g.view(&nrm);
    g.json["bufferViews"][pv]["byteStride"] = json!(8);
    g.json["bufferViews"][nv]["byteStride"] = json!(4);
    g.json["accessors"][0] = json!({"bufferView": pv, "componentType": 5122, "normalized": true, "count": 3, "type": "VEC3"});
    g.json["accessors"][1] = json!({"bufferView": nv, "componentType": 5120, "normalized": true, "count": 3, "type": "VEC3"});
    assert_eq!(rule(&g.build()), Rule::GltfAttribute);
    g.json["extensionsUsed"] = json!(["KHR_mesh_quantization"]);
    g.json["extensionsRequired"] = json!(["KHR_mesh_quantization"]);
    let (_, m) = model(&g.build());
    assert_eq!(m.primitives[0].positions[1], [1.0, 0.0, 0.0]);
    assert_eq!(m.primitives[0].normals[0], [0.0, 0.0, 1.0]);
}

#[test]
fn non_indexed_and_zero_area_are_fine() {
    let mut g = triangle();
    g.json["meshes"][0]["primitives"][0].as_object_mut().unwrap().remove("indices");
    let (_, m) = model(&g.build());
    assert_eq!(m.primitives[0].indices, [0, 1, 2]);
    // Degenerate (zero-area) triangle: harmless, accepted.
    let mut g = triangle();
    let i = g.view(&[0, 0, 0, 0, 0, 0]);
    g.json["accessors"][2]["bufferView"] = json!(i);
    assert!(run(&g.build()).is_ok());
}

#[test]
fn truncated_at_every_prefix_is_rejected() {
    let src = textured_triangle().build();
    for n in 0..src.len() {
        assert!(run(&src[..n]).is_err(), "prefix {n} accepted");
    }
}

#[test]
fn container_attacks() {
    let good = triangle().build();
    // Header length != file size; trailing bytes (GLB polyglot tail).
    let mut b = good.clone();
    b.extend_from_slice(b"PK\x05\x06");
    assert_eq!(rule(&b), Rule::GlbHeader);
    let mut b = good.clone();
    b[8..12].copy_from_slice(&((good.len() as u32) - 4).to_le_bytes());
    assert_eq!(rule(&b), Rule::GlbHeader);
    // Same tail with the header length fixed up: an extra chunk.
    let mut b = good.clone();
    b.extend_from_slice(&4u32.to_le_bytes());
    b.extend_from_slice(b"XTRA");
    b.extend_from_slice(b"abcd");
    let n = b.len() as u32;
    b[8..12].copy_from_slice(&n.to_le_bytes());
    assert_eq!(rule(&b), Rule::GlbChunk);
    // Magic, version.
    let mut b = good.clone();
    b[0] = b'G';
    assert_eq!(rule(&b), Rule::GlbHeader);
    let mut b = good.clone();
    b[4] = 1;
    assert_eq!(rule(&b), Rule::GlbHeader);
    // Chunk types swapped / missing BIN / JSON not a multiple of 4.
    let g = triangle();
    let json = serde_json::to_vec(&{
        let mut j = g.json.clone();
        j["buffers"] = json!([{"byteLength": g.bin.len()}]);
        j
    })
    .unwrap();
    let mut j4 = json.clone();
    while j4.len() % 4 != 0 {
        j4.push(b' ');
    }
    let mut swapped = glb_padded(&j4, &g.bin);
    swapped[16..20].copy_from_slice(b"BIN\0");
    assert_eq!(rule(&swapped), Rule::GlbChunk);
    let mut only_json = Vec::new();
    only_json.extend_from_slice(b"glTF");
    only_json.extend_from_slice(&2u32.to_le_bytes());
    only_json.extend_from_slice(&((20 + j4.len()) as u32).to_le_bytes());
    only_json.extend_from_slice(&(j4.len() as u32).to_le_bytes());
    only_json.extend_from_slice(b"JSON");
    only_json.extend_from_slice(&j4);
    assert_eq!(rule(&only_json), Rule::GlbChunk);
    if json.len() % 4 != 0 {
        assert_eq!(rule(&glb_raw(&json, &g.bin)), Rule::GlbChunk);
    }
    // A PNG is not a model; a model file over the limit.
    assert_eq!(rule(&png_rgba(2, 2)), Rule::GlbHeader);
    assert_eq!(rule(&vec![0u8; (L.model_file_max + 1) as usize]), Rule::FileTooLarge);
}

#[test]
fn json_attacks() {
    // Nesting bomb inside an ignored field: serde_json's recursion limit stops it.
    let mut g = triangle();
    g.json["extras"] = json!(null);
    let base = serde_json::to_string(&{
        let mut j = g.json.clone();
        j["buffers"] = json!([{"byteLength": g.bin.len()}]);
        j
    })
    .unwrap();
    let bomb = format!("{}{}{}", "[".repeat(10_000), "0", "]".repeat(10_000));
    let json = base.replacen("\"extras\":null", &format!("\"extras\":{bomb}"), 1);
    let e = err(&glb_padded(json.as_bytes(), &g.bin));
    assert_eq!(e.rule, Rule::GltfJson, "{e}");
    // Same bomb in an object tree.
    let bomb = format!("{}0{}", "{\"a\":".repeat(10_000), "}".repeat(10_000));
    let json = base.replacen("\"extras\":null", &format!("\"extras\":{bomb}"), 1);
    assert_eq!(rule(&glb_padded(json.as_bytes(), &g.bin)), Rule::GltfJson);
    // Not UTF-8 / not JSON / wrong types / asset version.
    assert_eq!(rule(&glb_padded(b"\xFF\xFE\xFD\xFC", &g.bin)), Rule::GltfJson);
    let mut g2 = triangle();
    g2.json["nodes"][0]["mesh"] = json!(-1);
    assert_eq!(rule(&g2.build()), Rule::GltfJson);
    let mut g2 = triangle();
    g2.json["asset"]["version"] = json!("1.0");
    assert_eq!(rule(&g2.build()), Rule::GltfJson);
    // JSON chunk over 2 MiB.
    let mut g2 = triangle();
    g2.json["extras"] = json!("x".repeat(2 << 20));
    assert_eq!(rule(&g2.build()), Rule::GlbChunk);
}

#[test]
fn node_graph_attacks() {
    let mut g = triangle();
    g.json["nodes"] = json!([{"mesh": 0, "children": [1]}, {"children": [0]}]);
    assert_eq!(rule(&g.build()), Rule::GltfNode);
    let mut g = triangle();
    g.json["nodes"] = json!([{"mesh": 0, "children": [0]}]);
    assert_eq!(rule(&g.build()), Rule::GltfNode);
    // Pure cycle unreachable from any root.
    let mut g = triangle();
    g.json["nodes"] = json!([{"mesh": 0}, {"children": [2]}, {"children": [1]}]);
    assert_eq!(rule(&g.build()), Rule::GltfNode);
    // Two parents.
    let mut g = triangle();
    g.json["nodes"] = json!([{"children": [2]}, {"children": [2]}, {"mesh": 0}]);
    g.json["scenes"] = json!([{"nodes": [0, 1]}]);
    assert_eq!(rule(&g.build()), Rule::GltfNode);
    // Depth 16 is fine, 17 is not.
    for (depth, ok) in [(16usize, true), (17, false)] {
        let mut g = triangle();
        let nodes: Vec<_> = (0..depth).map(|i| if i + 1 < depth { json!({"children": [i + 1]}) } else { json!({"mesh": 0}) }).collect();
        g.json["nodes"] = json!(nodes);
        assert_eq!(run(&g.build()).is_ok(), ok, "depth {depth}");
    }
    // Out-of-range references.
    let mut g = triangle();
    g.json["nodes"][0]["children"] = json!([7]);
    assert_eq!(rule(&g.build()), Rule::GltfIndex);
    let mut g = triangle();
    g.json["nodes"][0]["mesh"] = json!(3);
    assert_eq!(rule(&g.build()), Rule::GltfIndex);
    let mut g = triangle();
    g.json["scene"] = json!(4);
    assert_eq!(rule(&g.build()), Rule::GltfIndex);
    // A scene root with a parent; a scene listing a node twice.
    let mut g = triangle();
    g.json["nodes"] = json!([{"children": [1]}, {"mesh": 0}]);
    g.json["scenes"] = json!([{"nodes": [1]}]);
    assert_eq!(rule(&g.build()), Rule::GltfNode);
    let mut g = triangle();
    g.json["scenes"] = json!([{"nodes": [0, 0]}]);
    assert_eq!(rule(&g.build()), Rule::GltfNode);
    // Transforms: zero scale, huge scale, matrix + TRS, non-affine, NaN via overflow, bad quaternion.
    for node in [
        json!({"mesh": 0, "scale": [0.0, 1.0, 1.0]}),
        json!({"mesh": 0, "scale": [1001.0, 1.0, 1.0]}),
        json!({"mesh": 0, "matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1], "translation": [1, 0, 0]}),
        json!({"mesh": 0, "matrix": [1,0,0,1, 0,1,0,0, 0,0,1,0, 0,0,0,1]}),
        json!({"mesh": 0, "matrix": [0,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1]}),
        json!({"mesh": 0, "rotation": [0.0, 0.0, 0.0, 2.0]}),
        json!({"mesh": 0, "translation": [1e39, 0.0, 0.0]}),
    ] {
        let mut g = triangle();
        g.json["nodes"] = json!([node]);
        assert_eq!(rule(&g.build()), Rule::GltfNode, "{}", g.json["nodes"]);
    }
    // Scale that is legal per node but pushes vertices past +-128 m.
    let mut g = triangle();
    g.json["nodes"][0]["scale"] = json!([200.0, 1.0, 1.0]);
    assert_eq!(rule(&g.build()), Rule::GltfValue);
}

#[test]
fn accessor_and_view_attacks() {
    // Index out of range.
    let mut g = triangle();
    let i = g.view(&[0, 0, 1, 0, 9, 0]);
    g.json["accessors"][2]["bufferView"] = json!(i);
    let e = err(&g.build());
    assert_eq!(e.rule, Rule::GltfIndex, "{e}");
    assert!(e.detail.contains("index 2 is 9"), "{e}");
    // Accessor past the end of its view: the host-facing message names both.
    let mut g = triangle();
    g.json["accessors"][0]["count"] = json!(4);
    g.json["accessors"][1]["count"] = json!(4);
    let e = err(&g.build());
    assert_eq!(e.rule, Rule::GltfAccessor);
    assert!(e.detail.contains("accessor 0 reads past the end of buffer view 0"), "{e}");
    let mut g = triangle();
    g.json["accessors"][0]["byteOffset"] = json!(4);
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
    // A view past the buffer, a zero-length view, a view naming buffer 1.
    let mut g = triangle();
    g.json["bufferViews"][0]["byteLength"] = json!(100_000);
    assert_eq!(rule(&g.build()), Rule::GltfBufferView);
    let mut g = triangle();
    g.json["bufferViews"][0]["byteOffset"] = json!(u64::MAX - 1);
    assert_eq!(rule(&g.build()), Rule::GltfBufferView);
    let mut g = triangle();
    g.json["bufferViews"][0]["buffer"] = json!(1);
    assert_eq!(rule(&g.build()), Rule::GltfIndex);
    // Stride 0, 256, 6.
    for s in [0, 256, 6] {
        let mut g = triangle();
        g.json["bufferViews"][0]["byteStride"] = json!(s);
        assert_eq!(rule(&g.build()), Rule::GltfBufferView, "stride {s}");
    }
    // Stride narrower than the element.
    let mut g = triangle();
    g.json["bufferViews"][0]["byteStride"] = json!(8);
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
    // Overlapping views are legal glTF and harmless here (every read is bounds-checked):
    // positions and normals read the same bytes through two views.
    let mut g = triangle();
    let v = g.view(&f32s(&[0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0]));
    let dup = g.json["bufferViews"][v].clone();
    g.json["bufferViews"].as_array_mut().unwrap().push(dup);
    g.json["accessors"][0]["bufferView"] = json!(v);
    g.json["accessors"][1]["bufferView"] = json!(v + 1);
    let (_, m) = model(&g.build());
    assert_eq!(m.primitives[0].positions[1], [1.0, 0.0, 1.0]);
    // Sparse accessors, matrix types, unknown component types, misalignment.
    let mut g = triangle();
    g.json["accessors"][0]["sparse"] = json!({"count": 1, "indices": {}, "values": {}});
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    let mut g = triangle();
    g.json["accessors"][0]["type"] = json!("MAT4");
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    let mut g = triangle();
    g.json["accessors"][0]["componentType"] = json!(5130);
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
    let mut g = triangle();
    g.json["accessors"][0]["byteOffset"] = json!(1);
    g.json["accessors"][0]["count"] = json!(2);
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
    // No buffer view; huge count; zero count.
    let mut g = triangle();
    g.json["accessors"][0].as_object_mut().unwrap().remove("bufferView");
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
    let mut g = triangle();
    g.json["accessors"][0]["count"] = json!(2_000_000);
    assert_eq!(rule(&g.build()), Rule::GltfLimit);
    let mut g = triangle();
    g.json["accessors"][0]["count"] = json!(0);
    assert_eq!(rule(&g.build()), Rule::GltfLimit);
    // Index count not a multiple of 3; index accessor with normalized or float type.
    let mut g = triangle();
    g.json["accessors"][2]["count"] = json!(2);
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
    let mut g = triangle();
    g.json["accessors"][2]["componentType"] = json!(5126);
    g.json["accessors"][2]["count"] = json!(1);
    assert_eq!(rule(&g.build()), Rule::GltfAccessor);
}

#[test]
fn value_attacks() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut g = triangle();
        let p = g.view(&f32s(&[0.0, 0.0, 0.0, bad, 0.0, 0.0, 0.0, 1.0, 0.0]));
        g.json["accessors"][0]["bufferView"] = json!(p);
        let e = err(&g.build());
        assert_eq!(e.rule, Rule::GltfValue, "{bad}: {e}");
    }
    // Position outside +-128 m.
    let mut g = triangle();
    let p = g.view(&f32s(&[0.0, 0.0, 0.0, 129.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
    g.json["accessors"][0]["bufferView"] = json!(p);
    assert_eq!(rule(&g.build()), Rule::GltfValue);
    // Zero normal.
    let mut g = triangle();
    let n = g.view(&f32s(&[0.0; 9]));
    g.json["accessors"][1]["bufferView"] = json!(n);
    assert_eq!(rule(&g.build()), Rule::GltfValue);
    // UV out of range.
    let mut g = textured_triangle();
    let uv = g.view(&f32s(&[0.0, 0.0, 5000.0, 0.0, 0.0, 1.0]));
    let a = g.json["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"].as_u64().unwrap() as usize;
    g.json["accessors"][a]["bufferView"] = json!(uv);
    assert_eq!(rule(&g.build()), Rule::GltfValue);
    // Material factors out of range; unknown alpha mode; TEXCOORD_1 texture.
    let mut g = triangle();
    g.json["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"] = json!([2.0, 0.0, 0.0, 1.0]);
    assert_eq!(rule(&g.build()), Rule::GltfMaterial);
    let mut g = triangle();
    g.json["materials"][0]["alphaMode"] = json!("ADDITIVE");
    assert_eq!(rule(&g.build()), Rule::GltfMaterial);
    let mut g = textured_triangle();
    g.json["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["texCoord"] = json!(1);
    assert_eq!(rule(&g.build()), Rule::GltfMaterial);
    let mut g = triangle();
    g.json["materials"][0]["extensions"] = json!({"KHR_materials_emissive_strength": {"emissiveStrength": 1e9}});
    assert_eq!(rule(&g.build()), Rule::GltfMaterial);
    let mut g = textured_triangle();
    g.json["samplers"][0]["wrapS"] = json!(1234);
    assert_eq!(rule(&g.build()), Rule::GltfValue);
}

#[test]
fn uri_image_and_extension_attacks() {
    let g = triangle();
    let mut j = g.json.clone();
    j["buffers"] = json!([{"byteLength": g.bin.len(), "uri": "model.bin"}]);
    let e = err(&glb(&j, &g.bin));
    assert_eq!(e.rule, Rule::GltfUri);
    assert!(e.detail.contains("external URI"), "{e}");
    j["buffers"] = json!([{"byteLength": g.bin.len(), "uri": "data:application/octet-stream;base64,AAAA"}]);
    assert!(err(&glb(&j, &g.bin)).detail.contains("data: URI"));
    j["buffers"] = json!([{"byteLength": g.bin.len()}, {"byteLength": 4}]);
    assert_eq!(rule(&glb(&j, &g.bin)), Rule::GltfUnsupported);
    // Image by data: URI, by external URI.
    let mut t = textured_triangle();
    t.json["images"] = json!([{"uri": "data:image/png;base64,iVBORw0KGgo="}]);
    let e = err(&t.build());
    assert_eq!(e.rule, Rule::GltfUri);
    assert!(e.detail.contains("data: URI"), "{e}");
    t.json["images"] = json!([{"uri": "C:/Windows/win.ini"}]);
    assert_eq!(rule(&t.build()), Rule::GltfUri);
    // JPEG and KTX2 images in a buffer view.
    let mut t = textured_triangle();
    let jpg = t.view(b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00\xFF\xD9");
    t.json["images"] = json!([{"bufferView": jpg, "mimeType": "image/jpeg"}]);
    assert_eq!(rule(&t.build()), Rule::GltfImage);
    t.json["images"] = json!([{"bufferView": jpg, "mimeType": "image/ktx2"}]);
    assert_eq!(rule(&t.build()), Rule::GltfImage);
    // JPEG bytes labelled image/png: the PNG rules catch them.
    t.json["images"] = json!([{"bufferView": jpg, "mimeType": "image/png"}]);
    let e = err(&t.build());
    assert_eq!(e.rule, Rule::PngSignature);
    assert!(e.detail.starts_with("image 0: "), "{e}");
    // An embedded PNG over the image limits; an APNG.
    let mut t = textured_triangle();
    let big = t.view(&png_raw(ihdr(4096, 1, 8, 6, 0), &[], &[0; 9], &[]));
    t.json["images"] = json!([{"bufferView": big, "mimeType": "image/png"}]);
    assert_eq!(rule(&t.build()), Rule::PngDimensions);
    let apng = t.view(&png_raw(ihdr(1, 1, 8, 6, 0), &[chunk(b"acTL", &[0; 8])], &[0, 1, 2, 3, 4], &[]));
    t.json["images"] = json!([{"bufferView": apng, "mimeType": "image/png"}]);
    assert_eq!(rule(&t.build()), Rule::PngApng);
    // Too many images; extension-only texture (WebP / BasisU without a PNG source).
    let mut t = textured_triangle();
    t.json["images"] = json!((0..9).map(|_| json!({"bufferView": 4, "mimeType": "image/png"})).collect::<Vec<_>>());
    assert_eq!(rule(&t.build()), Rule::GltfLimit);
    let mut t = textured_triangle();
    t.json["textures"] = json!([{"extensions": {"EXT_texture_webp": {"source": 0}}}]);
    assert_eq!(rule(&t.build()), Rule::GltfImage);
    // Required extensions outside the allow-list.
    for ext in ["KHR_draco_mesh_compression", "EXT_meshopt_compression", "KHR_texture_basisu", "KHR_materials_variants"] {
        let mut g = triangle();
        g.json["extensionsUsed"] = json!([ext]);
        g.json["extensionsRequired"] = json!([ext]);
        let e = err(&g.build());
        assert_eq!(e.rule, Rule::GltfExtension, "{ext}");
        assert!(e.detail.contains(ext));
    }
}

#[test]
fn unsupported_features() {
    let mut g = triangle();
    g.json["skins"] = json!([{"joints": [0]}]);
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    let mut g = triangle();
    g.json["animations"] = json!([{"channels": [], "samplers": []}]);
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    let mut g = triangle();
    g.json["meshes"][0]["primitives"][0]["targets"] = json!([{"POSITION": 0}]);
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    for mode in [0, 1, 2, 3, 5, 6, 7] {
        let mut g = triangle();
        g.json["meshes"][0]["primitives"][0]["mode"] = json!(mode);
        assert_eq!(rule(&g.build()), Rule::GltfUnsupported, "mode {mode}");
    }
    let mut g = triangle();
    g.json["meshes"][0]["primitives"][0]["attributes"]["JOINTS_0"] = json!(0);
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    let mut g = triangle();
    g.json["meshes"][0]["primitives"][0]["attributes"].as_object_mut().unwrap().remove("NORMAL");
    assert_eq!(rule(&g.build()), Rule::GltfAttribute);
    let mut g = triangle();
    g.json["nodes"][0]["skin"] = json!(0);
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
    // A scene with no meshes.
    let mut g = triangle();
    g.json["nodes"][0].as_object_mut().unwrap().remove("mesh");
    assert_eq!(rule(&g.build()), Rule::GltfUnsupported);
}

#[test]
fn counts_after_instancing() {
    // 2000 (zero-area) triangles instanced by 126 nodes = 252 000 triangles: over 250 000.
    let mut g = triangle();
    let idx: Vec<u8> = (0..6000u32).flat_map(|i| ((i % 3) as u16).to_le_bytes()).collect();
    let v = g.view(&idx);
    g.json["accessors"][2] = json!({"bufferView": v, "componentType": 5123, "count": 6000, "type": "SCALAR"});
    g.json["nodes"] = json!((0..126).map(|_| json!({"mesh": 0})).collect::<Vec<_>>());
    g.json["scenes"] = json!([{"nodes": (0..126).collect::<Vec<_>>()}]);
    let e = err(&g.build());
    assert_eq!(e.rule, Rule::GltfLimit);
    assert!(e.detail.contains("252000 triangles"), "{e}");
    // 124 nodes = 248 000: fine.
    g.json["nodes"] = json!((0..124).map(|_| json!({"mesh": 0})).collect::<Vec<_>>());
    g.json["scenes"] = json!([{"nodes": (0..124).collect::<Vec<_>>()}]);
    let c = run(&g.build()).unwrap();
    let Info::Model { triangles, primitives, .. } = c.info else { unreachable!() };
    assert_eq!((triangles, primitives), (248_000, 124));
    // 129 draws after instancing.
    let mut g = triangle();
    g.json["nodes"] = json!((0..129).map(|_| json!({"mesh": 0})).collect::<Vec<_>>());
    g.json["scenes"] = json!([{"nodes": (0..129).collect::<Vec<_>>()}]);
    assert_eq!(rule(&g.build()), Rule::GltfLimit);
    // 513 nodes.
    let mut g = triangle();
    g.json["nodes"] = json!((0..513).map(|_| json!({})).collect::<Vec<_>>());
    assert_eq!(rule(&g.build()), Rule::GltfLimit);
    // 33 materials.
    let mut g = triangle();
    g.json["materials"] = json!((0..33).map(|_| json!({})).collect::<Vec<_>>());
    assert_eq!(rule(&g.build()), Rule::GltfLimit);
}

#[test]
fn cache_reader_is_strict() {
    let c = run(&textured_triangle().build()).unwrap();
    assert!(load_canonical(Kind::Model, &c.bytes, &L).is_ok());
    // Tampered bounds.
    let mut b = c.bytes.clone();
    b[16 + 4..16 + 8].copy_from_slice(&(-1.0f32).to_le_bytes());
    assert_eq!(load_canonical(Kind::Model, &b, &L).unwrap_err().rule, Rule::CanonicalHeader);
    // Index out of range in the canonical form.
    let (_, mut m) = model(&triangle().build());
    m.primitives[0].indices[0] = 7;
    let rec = packs::canon::wrap(Kind::Model, &packs::model::encode(&m).unwrap());
    assert_eq!(load_canonical(Kind::Model, &rec, &L).unwrap_err().rule, Rule::CanonicalHeader);
    // Trailing byte.
    let mut b = c.bytes.clone();
    b.push(0);
    assert_eq!(load_canonical(Kind::Model, &b, &L).unwrap_err().rule, Rule::CanonicalHeader);
    // Every truncation of the record is rejected.
    for n in 0..c.bytes.len() {
        assert!(load_canonical(Kind::Model, &c.bytes[..n], &L).is_err(), "prefix {n}");
    }
}
