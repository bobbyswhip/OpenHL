// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test inputs for other crates' tests (feature `testkit`; never in a shipped build): the
//! generators of `tests/common` plus a small self-made sample pack. Everything is generated at
//! test time; nothing comes from any game or third party.

#[path = "../tests/common/mod.rs"]
pub mod common;

use serde_json::json;

use common::{Gltf, f32s, png_rgba};

/// A unit cube (1 m, centred on the origin, +Y up) with normals, UVs and an embedded 8x8 PNG
/// base-colour texture: the smallest "real" prop.
pub fn cube_glb() -> Vec<u8> {
    let mut pos = vec![];
    let mut nrm = vec![];
    let mut uv = vec![];
    let mut idx: Vec<u16> = vec![];
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
        ([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        ([0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0]),
        ([0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
        ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
        ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]),
    ];
    for (n, up, right) in faces {
        let base = (pos.len() / 3) as u16;
        for (u, v) in [(-0.5f32, -0.5f32), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            for c in 0..3 {
                pos.push(n[c] * 0.5 + right[c] * u + up[c] * v);
                nrm.push(n[c]);
            }
            uv.push(u + 0.5);
            uv.push(0.5 - v);
        }
        // Counter-clockwise seen from outside (right x up = normal).
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let mut g = Gltf {
        json: json!({
            "asset": {"version": "2.0", "generator": "openhl testkit"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2}, "indices": 3, "material": 0}]}],
            "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0], "baseColorTexture": {"index": 0}, "metallicFactor": 0.0, "roughnessFactor": 0.8}}],
            "textures": [{"source": 0}],
            "accessors": [],
            "bufferViews": [],
        }),
        bin: Vec::new(),
    };
    let p = g.view(&f32s(&pos));
    let n = g.view(&f32s(&nrm));
    let t = g.view(&f32s(&uv));
    let i = g.view(&idx.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>());
    let a = g.accessor(p, 5126, 24, "VEC3");
    g.json["accessors"][a]["min"] = json!([-0.5, -0.5, -0.5]);
    g.json["accessors"][a]["max"] = json!([0.5, 0.5, 0.5]);
    g.accessor(n, 5126, 24, "VEC3");
    g.accessor(t, 5126, 24, "VEC2");
    g.accessor(i, 5123, 36, "SCALAR");
    let img = g.view(&png_rgba(8, 8));
    g.json["images"] = json!([{"bufferView": img, "mimeType": "image/png"}]);
    g.build()
}

/// A short valid Ogg Vorbis file (`seconds` long at 22050 Hz stereo).
pub fn ogg(seconds: f32, seed: u64) -> Vec<u8> {
    // Short blocks of 2^8 = 256 samples: 128 frames per packet after the first.
    let packets = ((seconds * 22050.0 / 128.0).ceil() as usize).max(2) + 1;
    common::vorbis_file(&common::VorbisSpec { packets, seed, ..Default::default() })
}

/// The sample pack's files (relative path, bytes): `pack.toml`, two images, a sound, a music
/// track and a model, plus one placement and one region-music line.
pub fn sample_pack(id: &str) -> Vec<(String, Vec<u8>)> {
    let toml = format!(
        "[pack]\nid = \"{id}\"\nversion = \"1.0.0\"\n\n[models.\"props/crate\"]\ncollision = \"box\"\n\n[[place]]\nmodel = \"props/crate\"\npos = [2.0, 0.5, 3.0]\nyaw = 45.0\ncollide = true\n\n[[region_music]]\nregion = \"test_region\"\ntrack = \"theme\"\n"
    );
    vec![
        ("pack.toml".into(), toml.into_bytes()),
        ("images/ticket.png".into(), png_rgba(16, 16)),
        ("images/icons/star.png".into(), png_rgba(32, 32)),
        ("sounds/bell.ogg".into(), ogg(0.5, 3)),
        ("music/theme.ogg".into(), ogg(2.0, 5)),
        ("models/props/crate.glb".into(), cube_glb()),
    ]
}
