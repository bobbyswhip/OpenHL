// SPDX-License-Identifier: AGPL-3.0-or-later
use packs::manifest::{Collision, Entry, EntryKind, Manifest, parse, valid_name};
use packs::{Kind, Limits, Rule};
use serde_json::{Value, json};

const L: Limits = Limits::DEFAULT;

fn hash(n: u8) -> String {
    packs::hex(&[n; 32])
}

fn entry(name: &str, kind: &str, n: u8, size: u64) -> Value {
    let mut e = json!({"name": name, "kind": kind, "sha256": hash(n), "size": size});
    if kind == "model" {
        e["bounds"] = json!([[-1.0, 0.0, -1.0], [1.0, 2.0, 1.0]]);
    }
    e
}

fn manifest(entries: Vec<Value>) -> Value {
    let bytes: u64 = entries.iter().map(|e| e["size"].as_u64().unwrap()).sum();
    json!({"format": 1, "validator": 1, "id": "hogsmeade-fair", "version": "1.2.0", "bytes": bytes, "entries": entries})
}

fn rule(v: &Value) -> Rule {
    match parse(&serde_json::to_vec(v).unwrap(), &L) {
        Ok(_) => panic!("accepted a manifest that must be rejected: {v}"),
        Err(e) => e.rule,
    }
}

fn good() -> Value {
    manifest(vec![
        {
            let mut e = entry("fair/carousel", "model", 1, 4_182_016);
            e["collision"] = json!("box");
            e
        },
        entry("fair/theme", "music", 2, 6_120_448),
        entry("fair/ticket", "image", 3, 22_811),
    ])
}

#[test]
fn valid_manifest_parses_and_round_trips() {
    let m = parse(&serde_json::to_vec(&good()).unwrap(), &L).unwrap();
    assert_eq!(m.id, "hogsmeade-fair");
    assert_eq!(m.entries.len(), 3);
    assert_eq!(m.entries[0].kind, EntryKind::Known(Kind::Model));
    assert_eq!(m.entries[0].collision, Collision::Box);
    assert_eq!(m.entries[0].bounds, Some([[-1.0, 0.0, -1.0], [1.0, 2.0, 1.0]]));
    assert_eq!(m.index_of("fair/theme"), Some(1));
    assert_eq!(m.index_of("fair/nope"), None);
    // to_json is canonical: parse(to_json(m)) == m and the bytes are stable.
    let j = m.to_json();
    let back = parse(&j, &L).unwrap();
    assert_eq!(back, m);
    assert_eq!(back.to_json(), j);
}

#[test]
fn build_sorts_and_sums() {
    let e = |name: &str, kind, n, size| Entry { name: name.into(), kind: EntryKind::Known(kind), sha256: [n; 32], size, bounds: None, collision: Collision::None };
    let mut model = e("b/prop", Kind::Model, 9, 100);
    model.bounds = Some([[0.0; 3], [1.0; 3]]);
    let (m, json) = Manifest::build("my-pack", "1", vec![e("z", Kind::Sound, 1, 10), model, e("a", Kind::Image, 2, 5)], &L).unwrap();
    assert_eq!(m.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a", "b/prop", "z"]);
    assert_eq!(m.bytes, 115);
    assert_eq!(m.validator, packs::DISARM_VERSION);
    assert_eq!(parse(&json, &L).unwrap(), m);
    // Building a bad manifest fails with the parser's rule.
    assert_eq!(Manifest::build("Bad Id", "1", vec![], &L).unwrap_err().rule, Rule::ManifestId);
}

#[test]
fn unknown_kinds_keep_their_index() {
    let m = parse(&serde_json::to_vec(&manifest(vec![entry("a", "image", 1, 10), entry("b", "hologram", 2, 10), entry("c", "sound", 3, 10)])).unwrap(), &L).unwrap();
    assert_eq!(m.entries[1].kind, EntryKind::Unknown("hologram".into()));
    assert_eq!(m.entries[1].kind.known(), None);
    assert_eq!(m.index_of("c"), Some(2));
    assert_eq!(rule(&manifest(vec![entry("a", "Bad Kind!", 1, 10)])), Rule::ManifestField);
}

#[test]
fn unknown_and_duplicate_keys() {
    let mut v = good();
    v["extra"] = json!(1);
    assert_eq!(rule(&v), Rule::ManifestJson);
    let mut v = good();
    v["entries"][1]["url"] = json!("http://example.invalid/x");
    assert_eq!(rule(&v), Rule::ManifestJson);
    // A duplicate key (two parsers could disagree on which wins): refused.
    let text = serde_json::to_string(&good()).unwrap().replacen("\"format\":1", "\"format\":1,\"format\":1", 1);
    assert_eq!(parse(text.as_bytes(), &L).unwrap_err().rule, Rule::ManifestJson);
    // Not JSON; wrong types; missing fields.
    assert_eq!(parse(b"\xEF\xBB\xBF{}", &L).unwrap_err().rule, Rule::ManifestJson);
    let mut v = good();
    v["entries"][0]["size"] = json!(-1);
    assert_eq!(rule(&v), Rule::ManifestJson);
    let mut v = good();
    v.as_object_mut().unwrap().remove("id");
    assert_eq!(rule(&v), Rule::ManifestJson);
    let mut v = good();
    v["format"] = json!(2);
    assert_eq!(rule(&v), Rule::ManifestField);
    // Nesting bomb.
    let bomb = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    assert_eq!(parse(bomb.as_bytes(), &L).unwrap_err().rule, Rule::ManifestJson);
}

#[test]
fn name_grammar() {
    for ok in ["a", "0", "fair/carousel", "a_b-c/d/e/f", &"x".repeat(32), &format!("{0}/{0}/{0}/{0}", "y".repeat(32)), "console", "com10", "lpt"] {
        assert!(valid_name(ok), "{ok:?} should be valid");
    }
    let long = "x".repeat(33);
    for bad in [
        "", "..", ".", "a/..", "/a", "a/", "a//b", "A", "fair/Carousel", &long, "a/b/c/d/e", "con", "fair/con", "nul", "com1", "lpt9", "aux",
        "a\0", "a b", "café", "a\u{202E}b", "ａ", "_a", "-a", "a/_b", "a\\b", "a:b", "a.b", "c:", "a\n",
    ] {
        assert!(!valid_name(bad), "{bad:?} should be invalid");
        assert_eq!(rule(&manifest(vec![entry(bad, "image", 1, 10)])), Rule::ManifestName, "{bad:?}");
    }
}

#[test]
fn ordering_and_duplicates() {
    assert_eq!(rule(&manifest(vec![entry("b", "image", 1, 10), entry("a", "image", 2, 10)])), Rule::ManifestOrder);
    assert_eq!(rule(&manifest(vec![entry("a", "image", 1, 10), entry("a", "sound", 2, 10)])), Rule::ManifestOrder);
    // The same file under two kinds; the same hash with two sizes.
    assert_eq!(rule(&manifest(vec![entry("a", "image", 1, 10), entry("b", "sound", 1, 10)])), Rule::ManifestHash);
    assert_eq!(rule(&manifest(vec![entry("a", "image", 1, 10), entry("b", "image", 1, 11)])), Rule::ManifestHash);
    // Two names for one file of one kind: allowed.
    assert!(parse(&serde_json::to_vec(&manifest(vec![entry("a", "image", 1, 10), entry("b", "image", 1, 10)])).unwrap(), &L).is_ok());
    // Hash spelling.
    let mut v = manifest(vec![entry("a", "image", 1, 10)]);
    v["entries"][0]["sha256"] = json!(hash(0xAB).to_uppercase());
    assert_eq!(rule(&v), Rule::ManifestHash);
    v["entries"][0]["sha256"] = json!("abc");
    assert_eq!(rule(&v), Rule::ManifestHash);
}

#[test]
fn sizes_and_limits() {
    // Declared total does not match the entries.
    let mut v = good();
    v["bytes"] = json!(1);
    assert_eq!(rule(&v), Rule::ManifestSize);
    // Zero size; size over the kind's file limit.
    assert_eq!(rule(&manifest(vec![entry("a", "image", 1, 0)])), Rule::ManifestSize);
    assert_eq!(rule(&manifest(vec![entry("a", "image", 1, L.image_file_max + 1)])), Rule::ManifestSize);
    assert_eq!(rule(&manifest(vec![entry("a", "sound", 1, L.sound_file_max + 1)])), Rule::ManifestSize);
    // 1025 entries.
    let many: Vec<Value> = (0..1025).map(|i| entry(&format!("e{i:04}"), "image", (i % 251) as u8, 1)).collect();
    let r = rule(&manifest(many));
    assert!(matches!(r, Rule::ManifestLimit | Rule::ManifestHash), "{r:?}");
    let many: Vec<Value> = (0..1025).map(|i| {
        let mut e = entry(&format!("e{i:04}"), "image", 0, 1);
        e["sha256"] = json!(packs::hex(&packs::sha256(&(i as u32).to_le_bytes())));
        e
    }).collect();
    assert_eq!(rule(&manifest(many)), Rule::ManifestLimit);
    // Sizes summing past 2 GiB.
    let big: Vec<Value> = (0..130).map(|i| {
        let mut e = entry(&format!("m{i:03}"), "music", 0, L.music_file_max);
        e["sha256"] = json!(packs::hex(&packs::sha256(&(i as u32).to_le_bytes())));
        e
    }).collect();
    assert_eq!(rule(&manifest(big)), Rule::ManifestLimit);
    // Over 256 KiB of manifest text.
    let mut v = good();
    v["version"] = json!("x".repeat(300 << 10));
    assert_eq!(parse(&serde_json::to_vec(&v).unwrap(), &L).unwrap_err().rule, Rule::ManifestLimit);
}

#[test]
fn field_rules() {
    // Pack id and version.
    for id in ["", "Hogsmeade", "-fair", "a_b", "a/b", &"a".repeat(49)] {
        let mut v = good();
        v["id"] = json!(id);
        assert_eq!(rule(&v), Rule::ManifestId, "{id:?}");
    }
    for ver in ["", "1.0\n", "1.0\u{202E}", &"1".repeat(33), "v\u{0}"] {
        let mut v = good();
        v["version"] = json!(ver);
        assert_eq!(rule(&v), Rule::ManifestField, "{ver:?}");
    }
    // Models need bounds; other kinds may not carry bounds or collision.
    let mut v = good();
    v["entries"][0].as_object_mut().unwrap().remove("bounds");
    assert_eq!(rule(&v), Rule::ManifestField);
    let mut v = good();
    v["entries"][2]["bounds"] = json!([[0, 0, 0], [1, 1, 1]]);
    assert_eq!(rule(&v), Rule::ManifestField);
    let mut v = good();
    v["entries"][2]["collision"] = json!("box");
    assert_eq!(rule(&v), Rule::ManifestField);
    // Bounds must be ordered and within +-128 m; collision is box or none.
    let mut v = good();
    v["entries"][0]["bounds"] = json!([[1, 0, 0], [0, 1, 1]]);
    assert_eq!(rule(&v), Rule::ManifestField);
    let mut v = good();
    v["entries"][0]["bounds"] = json!([[0, 0, 0], [500, 1, 1]]);
    assert_eq!(rule(&v), Rule::ManifestField);
    let mut v = good();
    v["entries"][0]["collision"] = json!("mesh");
    assert_eq!(rule(&v), Rule::ManifestJson);
}
