// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(feature = "host")]

use packs::host::{asset_path, parse_pack_toml};
use packs::manifest::Collision;
use packs::{Kind, Limits, Rule};

const L: Limits = Limits::DEFAULT;

#[test]
fn pack_toml_parses() {
    let t = parse_pack_toml(
        r#"
[pack]
id = "hogsmeade-fair"
version = "1.2.0"

[models."fair/carousel"]
collision = "box"

[[place]]
model = "fair/carousel"
pos = [12.0, 3.5, -40.0]
yaw = 90.0
collide = true

[[region_music]]
region = "hogsmeade"
track = "fair/theme"
"#,
        &L,
    )
    .unwrap();
    assert_eq!(t.pack.id, "hogsmeade-fair");
    assert_eq!(t.models["fair/carousel"].collision, Collision::Box);
    assert_eq!(t.place[0].pos, [12.0, 3.5, -40.0]);
    assert_eq!(t.region_music[0].track, "fair/theme");
    assert!(parse_pack_toml("[pack]\nid = \"a\"\nversion = \"1\"\n", &L).unwrap().place.is_empty());
}

#[test]
fn pack_toml_is_strict() {
    let bad = [
        ("[pack]\nid = \"a\"\nversion = \"1\"\nscript = \"x\"\n", Rule::ManifestField),
        ("[pack]\nid = \"A\"\nversion = \"1\"\n", Rule::ManifestId),
        ("[pack]\nid = \"a\"\nversion = \"1\\n\"\n", Rule::ManifestField),
        ("[pack]\nid = \"a\"\nversion = \"1\"\n[models.\"../x\"]\n", Rule::ManifestName),
        ("[pack]\nid = \"a\"\nversion = \"1\"\n[models.x]\ncollision = \"mesh\"\n", Rule::ManifestField),
        ("[pack]\nid = \"a\"\nversion = \"1\"\n[[place]]\nmodel = \"x\"\npos = [nan, 0.0, 0.0]\n", Rule::ManifestField),
        ("[pack]\nid = \"a\"\nversion = \"1\"\n[[region_music]]\nregion = \"r\"\ntrack = \"Bad\"\n", Rule::ManifestName),
        ("not toml", Rule::ManifestField),
    ];
    for (text, rule) in bad {
        assert_eq!(parse_pack_toml(text, &L).unwrap_err().rule, rule, "{text:?}");
    }
}

#[test]
fn folder_decides_kind_and_name() {
    assert_eq!(asset_path("models/fair/carousel.glb").unwrap(), Some((Kind::Model, "fair/carousel".into())));
    assert_eq!(asset_path("sounds/bell.ogg").unwrap(), Some((Kind::Sound, "bell".into())));
    assert_eq!(asset_path("music/theme.ogg").unwrap(), Some((Kind::Music, "theme".into())));
    assert_eq!(asset_path("images/ticket.png").unwrap(), Some((Kind::Image, "ticket".into())));
    assert_eq!(asset_path("pack.toml").unwrap(), None);
    assert_eq!(asset_path("notes/readme.txt").unwrap(), None);
    for bad in ["sounds/bell.wav", "models/Fair/x.glb", "images/a/../b.png", "models/.glb", "images/x.PNG", "music/a/b/c/d/e.ogg", "sounds/con.ogg"] {
        assert_eq!(asset_path(bad).unwrap_err().rule, Rule::PackPath, "{bad}");
    }
}
