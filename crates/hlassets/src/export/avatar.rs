//! The M4 character-creator catalog (docs/design/M4-customization.md), built straight from the
//! install: a port of `hlconv avatar`'s catalog logic (tools/hlconv/src/AvatarExport.cs), so a
//! player's client needs no hlconv export to build any character.
//!
//! **Output** (`<rt>/avatar/`): `catalog.json` in exactly hlconv's schema (the client's
//! `appearance::catalog` reads either), plus `index.json`: every mesh and texture the catalog
//! names, leaf name → package path. Unlike hlconv, nothing else is exported up front: the
//! client decodes each skeletal mesh (with its material JSONs) and each texture into
//! `<rt>/avatar/assets/` the first time it is asked for (`client::skel_native`), so every gear
//! appearance is available, not just a starter set, and a first launch writes only what it
//! shows.
//!
//! **Same ids as hlconv.** `shared::Appearance` stores 1-based positions in the catalog's
//! per-gender preset lists and per-slot gear lists, so saved characters and the server's
//! persisted looks depend on the ordering: presets sorted by row name (OrdinalIgnoreCase),
//! gear by `GearAppearanceID` (ordinal), the dye palette built by the same ranking and hue
//! order. `openhl assets avatar --compare <hlconv catalog.json>` checks a build against an
//! hlconv export.
//!
//! What it reads (read-only): `DT_AvatarPresets` + every preset DataAsset
//! (`AvatarPresetDefinition.CharacterItems`), the `CharacterPiece` DAs they and the gear point
//! at (default mesh, rule-based mesh overrides, enum props), `DT_AvatarFullbodyPresets`, every
//! `DA_GA_*` gear appearance (`OutfitItems` + per-house params), `DT_AvatarCreatorGlassesTable`
//! and the head mask textures under `Heads/Textures`. `VectorOverrides` maps decode through the
//! property reader's `MAP_VALUE_STRUCTS` hint (`TMap<FName, FLinearColor>`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::decode::datatable;
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::Object;

/// Bump when `catalog.json` / `index.json` change (a stale `index.json` makes the catalog rebuild).
pub const AVATAR_FORMAT: u32 = 2;

const PRESET_TABLE: &str = "/Game/Data/AvatarPresets/DT_AvatarPresets";
const FULLBODY_TABLE: &str = "/Game/Data/DT_AvatarFullbodyPresets";
const GLASSES_TABLE: &str = "/Game/Data/GearAppearances/DT_AvatarCreatorGlassesTable";
const GEAR_DIR: &str = "/game/data/gearappearances/";
const HEAD_TEXTURES: &str = "/game/riggedobjects/characters/human/heads/textures/";
/// The rig every avatar part binds to.
pub const SKELETON: &str = "/Game/RiggedObjects/Characters/Biped_Skeleton";
const ARMS: [(&str, &str); 2] = [
    ("male", "/Game/RiggedObjects/Characters/Human/Body/Arms_M/Arms01/DA_HUM_M_Body_Arms01_Master"),
    ("female", "/Game/RiggedObjects/Characters/Human/Body/Arms_F/Arms01/DA_HUM_F_Body_Arms01_Master"),
];

/// What the catalog names, leaf name → package path (the client's on-demand decoders key on it).
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Index {
    pub hlassets_avatar: u32,
    /// Skeleton leaf name (`Biped_Skeleton`).
    pub skeleton: String,
    /// Skeletal meshes (and the skeleton), by package leaf name.
    pub meshes: BTreeMap<String, String>,
    /// Textures named by preset / gear parameters and the complexion masks.
    pub textures: BTreeMap<String, String>,
    /// Head meshes (their morph targets drive lip-sync).
    pub morph_meshes: BTreeSet<String>,
}

/// A built catalog: `catalog.json`'s content, its index, and what failed to read.
pub struct Built {
    pub catalog: Json,
    pub index: Index,
    pub failed: Vec<String>,
}

/// The index of a complete, current catalog already in `dir` (no install needed).
pub fn load(dir: &Path) -> Option<Index> {
    if !dir.join("catalog.json").is_file() {
        return None;
    }
    let ix: Index = serde_json::from_slice(&std::fs::read(dir.join("index.json")).ok()?).ok()?;
    (ix.hlassets_avatar == AVATAR_FORMAT).then_some(ix)
}

/// The catalog in `dir` (`catalog.json` + `index.json`), built from the install first when it is
/// missing or of an older [`AVATAR_FORMAT`]. Returns its index.
pub fn load_or_build(p: &Provider, dir: &Path) -> Result<Index> {
    if let Some(ix) = load(dir) {
        return Ok(ix);
    }
    let ix_file = dir.join("index.json");
    let t = std::time::Instant::now();
    let b = build(p)?;
    std::fs::create_dir_all(dir.join("assets")).with_context(|| format!("creating {}", dir.display()))?;
    write_atomic(&dir.join("catalog.json"), &serde_json::to_vec(&b.catalog)?)?;
    // The index last: its presence marks the catalog complete.
    write_atomic(&ix_file, &serde_json::to_vec_pretty(&b.index)?)?;
    eprintln!(
        "avatar: catalog built from the install in {:.1} s ({} meshes, {} textures, {} unreadable) -> {}",
        t.elapsed().as_secs_f32(),
        b.index.meshes.len(),
        b.index.textures.len(),
        b.failed.len(),
        dir.display()
    );
    for f in b.failed.iter().take(20) {
        eprintln!("avatar:   {f}");
    }
    Ok(b.index)
}

/// [`super::world::write_atomic`]: a temp name unique per process + write (a shared `.part` name let
/// the client and a local server, or two threads, truncate each other's temp mid-rename: a torn file).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    super::world::write_atomic(path, bytes).map(|_| ())
}

// ---------------------------------------------------------------------------
// Small helpers mirroring AvatarExport.cs
// ---------------------------------------------------------------------------

/// "/Game/A/B.C" → "/Game/A/B".
fn strip(p: &str) -> &str {
    let slash = p.rfind('/').map_or(0, |i| i + 1);
    match p[slash..].find('.') {
        Some(d) => &p[..slash + d],
        None => p,
    }
}

fn leaf(p: &str) -> String {
    let s = strip(p);
    s[s.rfind('/').map_or(0, |i| i + 1)..].to_owned()
}

/// "EAvatarPresetType::HAIRSTYLE" → "HAIRSTYLE".
fn enum_tail(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    Some(s[s.rfind(':').map_or(0, |i| i + 1)..].to_owned())
}

fn gender(v: Option<&Value>) -> Option<&'static str> {
    match enum_tail(v)?.as_str() {
        "GENDER_MALE" => Some("male"),
        "GENDER_FEMALE" => Some("female"),
        _ => None,
    }
}

/// .NET `Math.Round(x, digits)` (round half to even after scaling).
fn round_to(x: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (x * p).round_ties_even() / p
}

/// A tagged float as hlconv sees it: CUE4Parse/Newtonsoft print an `f32` as its shortest
/// decimal and read that back as a double (so `0.23125f32` rounds like 0.23125, not like
/// 0.231249995...).
fn as_decimal(v: &Value) -> Option<f64> {
    match v {
        Value::Float(f) => format!("{f}").parse().ok(),
        v => v.as_f64(),
    }
}

/// Map keys are FNames, or structs like `{Type: "Head"}`.
fn key_name(k: &Value) -> Option<String> {
    match k {
        Value::Struct { props, .. } => props.get("Type").or_else(|| props.0.first().map(|p| &p.value)).and_then(Value::as_str).map(str::to_owned),
        v => v.as_str().map(str::to_owned),
    }
}

/// A soft object path ("None" / empty → None), stripped of its object name.
fn soft_path(v: Option<&Value>) -> Option<String> {
    let p = v?.as_soft()?;
    (p.starts_with('/') && p != "None").then(|| strip(p).to_owned())
}

/// .NET `OrdinalIgnoreCase` ordering (upper-cased ordinal comparison).
fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.chars().map(|c| c.to_ascii_uppercase()).cmp(b.chars().map(|c| c.to_ascii_uppercase()))
}

/// Newtonsoft's compact double formatting ("R", always with a '.' or exponent).
fn fmt_num(x: f64) -> String {
    let s = format!("{x}");
    if s.contains(['.', 'e', 'E']) || s.contains("inf") || s.contains("NaN") { s } else { format!("{s}.0") }
}

// ---------------------------------------------------------------------------
// The builder
// ---------------------------------------------------------------------------

struct Builder<'a> {
    p: &'a Provider,
    objs: Mutex<HashMap<String, Arc<Object>>>,
    /// Piece DA leaf (lower-case) → (leaf as first seen, piece JSON).
    pieces: HashMap<String, (String, Json)>,
    /// Piece DA leaf (lower-case) → every mesh package it can show.
    piece_meshes: HashMap<String, Vec<String>>,
    index: Index,
    failed: Vec<String>,
}

pub fn build(p: &Provider) -> Result<Built> {
    let mut b = Builder { p, objs: Mutex::new(HashMap::new()), pieces: HashMap::new(), piece_meshes: HashMap::new(), index: Index::default(), failed: vec![] };
    b.index.hlassets_avatar = AVATAR_FORMAT;
    b.index.skeleton = leaf(SKELETON);
    b.index.meshes.insert(leaf(SKELETON), SKELETON.to_owned());

    let presets = b.read_presets()?;
    let fullbody = b.read_fullbody();
    let mut arms = Map::new();
    for (g, path) in ARMS {
        match b.piece_ref(path) {
            Ok(name) => {
                arms.insert(g.into(), json!(name));
            }
            Err(e) => b.failed.push(format!("arms {path}: {e:#}")),
        }
    }
    let (gear, dyes) = b.read_gear();
    let glasses = b.read_glasses();
    let complexion = b.read_complexion();

    let mut pieces: Vec<(String, Json)> = b.pieces.values().cloned().collect();
    pieces.sort_by(|a, b| a.0.cmp(&b.0));
    let catalog = json!({
        "version": 1,
        "generated_by": "hlassets (crates/hlassets/src/export/avatar.rs)",
        "hlassets_avatar": AVATAR_FORMAT,
        "skeleton": leaf(SKELETON),
        "assets_dir": "assets",
        "presets": presets,
        "fullbody": fullbody,
        "arms": arms,
        "pieces": pieces.into_iter().collect::<Map<String, Json>>(),
        "gear": gear,
        "dyes": dyes,
        "glasses": glasses,
        "complexion": complexion,
        // DB SocialHeritageStatuses (research A.1): flavour only, no render effect.
        "heritage": ["Halfblood", "Muggleborn", "Pureblood", "Squib"],
        "houses": ["gryffindor", "hufflepuff", "ravenclaw", "slytherin"],
    });
    Ok(Built { catalog, index: b.index, failed: b.failed })
}

impl Builder<'_> {
    /// The main export of a package (cached).
    fn load(&self, path: &str) -> Result<Arc<Object>> {
        let key = strip(path).to_ascii_lowercase();
        if let Some(o) = self.objs.lock().unwrap().get(&key) {
            return Ok(o.clone());
        }
        let h = self.p.header_by_path(strip(path))?;
        let i = h.main_export().context("no exports")?;
        let o = Arc::new(Object::load(self.p, h, i)?);
        self.objs.lock().unwrap().insert(key, o.clone());
        Ok(o)
    }

    /// Loads many packages in parallel (their headers and properties), ignoring failures.
    fn prefetch(&self, paths: &[String]) {
        use rayon::prelude::*;
        paths.par_iter().for_each(|p| {
            let _ = self.load(p);
        });
    }

    /// An object reference property → the referenced package path.
    fn obj_path(&self, o: &Object, v: Option<&Value>) -> Option<String> {
        let i = v?.as_object()?;
        if i == 0 {
            return None;
        }
        let r = o.resolve(self.p, i);
        self.p.obj_package_path(r).filter(|s| s.starts_with('/'))
    }

    fn add_mesh(&mut self, path: &str) {
        self.index.meshes.entry(leaf(path)).or_insert_with(|| strip(path).to_owned());
    }

    // ------------------------------------------------------------ presets

    /// DT_AvatarPresets → { CATEGORY: { male: [option], female: [option] } }.
    fn read_presets(&mut self) -> Result<Json> {
        let rows = datatable::rows(self.p, PRESET_TABLE).context("DT_AvatarPresets")?;
        let das: Vec<String> = rows.iter().filter_map(|(_, v)| soft_path(v.get("AvatarPresetDefinition"))).collect();
        self.prefetch(&das);
        let mut by_cat: BTreeMap<String, [Vec<Json>; 2]> = BTreeMap::new();
        for (row, v) in &rows {
            let (Some(cat), Some(g), Some(da)) = (enum_tail(v.get("PresetType")), gender(v.get("Gender")), soft_path(v.get("AvatarPresetDefinition"))) else { continue };
            let items = match self.load(&da) {
                Ok(o) => self.preset_items(&o, o.props.get("CharacterItems")),
                Err(e) => {
                    self.failed.push(format!("preset {row} ({da}): {e:#}"));
                    continue;
                }
            };
            let opt = json!({
                "row": row,
                "da": leaf(&da),
                "sort": v.get("SortOrder").and_then(Value::as_f64),
                "display": v.get("DisplayInEditor").and_then(Value::as_bool),
                "items": items,
            });
            by_cat.entry(cat).or_default()[(g == "female") as usize].push(opt);
        }
        let mut out = Map::new();
        for (cat, mut lists) in by_cat {
            for l in &mut lists {
                l.sort_by(|a, b| cmp_ignore_case(a["row"].as_str().unwrap_or(""), b["row"].as_str().unwrap_or("")));
            }
            let [male, female] = lists;
            out.insert(cat, json!({"male": male, "female": female}));
        }
        Ok(Json::Object(out))
    }

    /// CharacterItems map → { ItemType: { piece?, set_even_if_none, scalars, vectors, textures } }.
    fn preset_items(&mut self, o: &Object, items: Option<&Value>) -> Json {
        let mut out = Map::new();
        let Some(Value::Map(m)) = items else { return Json::Object(out) };
        for (k, v) in m {
            let (Some(key), Some(v)) = (key_name(k), v.as_struct()) else { continue };
            let mut item = self.params(o, Some(v));
            if let Some(piece) = self.obj_path(o, v.get("CharacterPiece")) {
                match self.piece_ref(&piece) {
                    Ok(name) => {
                        if key == "Head" {
                            for m in self.piece_meshes.get(&name.to_ascii_lowercase()).cloned().unwrap_or_default() {
                                self.index.morph_meshes.insert(leaf(&m));
                            }
                        }
                        item.insert("piece".into(), json!(name));
                    }
                    Err(e) => self.failed.push(format!("piece {piece}: {e:#}")),
                }
            }
            if v.bool("bSetCharacterPieceEvenIfNone") == Some(true) {
                item.insert("set_even_if_none".into(), json!(true));
            }
            out.insert(key, Json::Object(item));
        }
        Json::Object(out)
    }

    /// Scalar / vector / texture override maps → plain JSON (textures recorded in the index).
    fn params(&mut self, o: &Object, v: Option<&Properties>) -> Map<String, Json> {
        let mut out = Map::new();
        let Some(v) = v else { return out };
        let mut sc = Map::new();
        if let Some(Value::Map(m)) = v.get("ScalarOverrides") {
            for (k, x) in m {
                if let Some(k) = key_name(k) {
                    sc.insert(k, json!(round_to(as_decimal(x).unwrap_or(0.0), 4)));
                }
            }
        }
        let mut vc = Map::new();
        if let Some(Value::Map(m)) = v.get("VectorOverrides") {
            for (k, x) in m {
                if let (Some(k), Some(c)) = (key_name(k), x.as_linear_color()) {
                    vc.insert(k, json!(c.map(|f| round_to(format!("{f}").parse::<f64>().unwrap_or(f as f64), 4))));
                }
            }
        }
        let mut tx = Map::new();
        if let Some(Value::Map(m)) = v.get("TextureOverrides") {
            for (k, x) in m {
                if let Some(k) = key_name(k) {
                    let p = self.obj_path(o, Some(x));
                    if let Some(p) = &p {
                        self.index.textures.entry(leaf(p)).or_insert_with(|| p.clone());
                    }
                    tx.insert(k, p.map_or(Json::Null, |p| json!(leaf(&p))));
                }
            }
        }
        if !sc.is_empty() {
            out.insert("scalars".into(), Json::Object(sc));
        }
        if !vc.is_empty() {
            out.insert("vectors".into(), Json::Object(vc));
        }
        if !tx.is_empty() {
            out.insert("textures".into(), Json::Object(tx));
        }
        out
    }

    /// A CharacterPiece DA: recorded once in "pieces", its meshes indexed; returns the DA name.
    fn piece_ref(&mut self, path: &str) -> Result<String> {
        let name = leaf(path);
        let key = name.to_ascii_lowercase();
        if let Some((n, _)) = self.pieces.get(&key) {
            return Ok(n.clone());
        }
        let o = self.load(path)?;
        let p = &o.props;
        let mut piece = Map::new();
        piece.insert("type".into(), p.strukt("CharacterPieceType").and_then(|t| t.get("Type")).and_then(Value::as_str).map_or(Json::Null, |s| json!(s)));
        piece.insert("gender".into(), gender(p.get("Gender")).map_or(Json::Null, |g| json!(g)));
        let mut meshes = vec![];
        if let Some(mesh) = self.obj_path(&o, p.get("DefaultMesh")) {
            piece.insert("mesh".into(), json!(leaf(&mesh)));
            meshes.push(mesh);
        }
        // The piece's own tags that other pieces' rules test (sleeve length, hat type, robe type...).
        let mut props = Map::new();
        for prop in &p.0 {
            if let Value::Name(s) = &prop.value
                && prop.name != "Gender"
                && s.contains("::")
            {
                props.insert(prop.name.clone(), json!(enum_tail(Some(&prop.value))));
            }
        }
        if !props.is_empty() {
            piece.insert("props".into(), Json::Object(props));
        }
        if let Some(regions) = p.array("RegionNames") {
            piece.insert("region_names".into(), Json::Array(regions.iter().map(|r| r.as_str().map_or(Json::Null, |s| json!(s))).collect()));
        }
        let mut variants = vec![];
        for ov in p.array("MeshOverrides").unwrap_or(&[]) {
            let Some(ov) = ov.as_struct() else { continue };
            let mut rules = vec![];
            for r in ov.array("Rules").unwrap_or(&[]) {
                let Some(r) = r.as_struct() else { continue };
                let ty = r.get("RuleType").and_then(Value::as_str).map(str::to_owned);
                // Each rule compares ONE field, named by RuleType; the rest of the struct is default noise.
                let value = match ty.as_deref() {
                    // `Robe` / `Upper` (and `Lower`, `Hat`, `Head`, `Scarf`, `Gloves`, `Mask`...) are IDENTITY
                    // rules (the equipped piece is this CharacterPiece DA, the fall-through below);
                    // their `SleeveLength` field is struct-default noise (always LONG). Reading it made
                    // every robe look alike, so a pair of trousers hidden under ONE specific robe hid
                    // under all of them (or, once that was noticed, under none).
                    Some("Sleeve Length") => enum_tail(r.get("SleeveLength")),
                    Some("Hat Type") => enum_tail(r.get("HatType")),
                    Some("Robe Type") => enum_tail(r.get("RobeType")),
                    Some("Glove Type") => enum_tail(r.get("GloveType")),
                    Some("Shoe Height") => enum_tail(r.get("ShoeHeight")),
                    Some("Pant Length") => enum_tail(r.get("PantLength")),
                    Some("Robe Shoulder Type") => enum_tail(r.get("RobeShoulderType")),
                    Some("Gender") => enum_tail(r.get("Gender")),
                    Some("Tags") => Some(match r.get("Tags") {
                        Some(Value::Names(n)) => n.join(","),
                        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(","),
                        _ => String::new(),
                    }),
                    _ => soft_path(r.get("CharacterPiece")).map(|cp| leaf(&cp)),
                };
                rules.push(json!({"type": ty, "value": value, "cmp": enum_tail(r.get("Comparison"))}));
            }
            let m = self.obj_path(&o, ov.get("Mesh"));
            if let Some(m) = &m {
                meshes.push(m.clone());
            }
            variants.push(json!({"rules": rules, "mesh": m.map(|m| leaf(&m))}));
        }
        if !variants.is_empty() {
            piece.insert("variants".into(), Json::Array(variants));
        }
        for m in &meshes {
            self.add_mesh(m);
        }
        self.pieces.insert(key.clone(), (name.clone(), Json::Object(piece)));
        self.piece_meshes.insert(key, meshes);
        Ok(name)
    }

    /// DT_AvatarFullbodyPresets → [{ row, gender, das: { CATEGORY: preset row } }].
    fn read_fullbody(&mut self) -> Json {
        let mut rows = match datatable::rows(self.p, FULLBODY_TABLE) {
            Ok(r) => r,
            Err(e) => {
                self.failed.push(format!("DT_AvatarFullbodyPresets: {e:#}"));
                return json!([]);
            }
        };
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = vec![];
        for (row, v) in rows {
            let mut sel = Map::new();
            if let Some(Value::Map(m)) = v.get("AvatarPresetDefinitions") {
                for (k, val) in m {
                    if let (Some(cat), Some(da)) = (enum_tail(Some(k)), soft_path(Some(val))) {
                        let l = leaf(&da);
                        // DA_HairMale014 -> row HairMale014 (resolved by "da" on the client)
                        sel.insert(cat, json!(l.strip_prefix("DA_").map(str::to_owned).unwrap_or(l)));
                    }
                }
            }
            out.push(json!({"row": row, "gender": gender(v.get("Gender")), "das": sel}));
        }
        Json::Array(out)
    }

    // ------------------------------------------------------------ gear

    /// Every GearAppearanceItemDefinition → { GA id: { slot, male, female } } + the dye palette.
    fn read_gear(&mut self) -> (Json, Json) {
        let mut files: Vec<String> = self
            .p
            .packages()
            .filter(|(_, path, is_map)| {
                let l = path.to_ascii_lowercase();
                !is_map && l.starts_with(GEAR_DIR) && l.rsplit('/').next().is_some_and(|n| n.starts_with("da_ga_"))
            })
            .map(|(_, path, _)| path.to_owned())
            .collect();
        files.sort_by(|a, b| cmp_ignore_case(a, b));
        self.prefetch(&files);
        let mut gear: BTreeMap<String, Map<String, Json>> = BTreeMap::new();
        let mut dyes: HashMap<String, (usize, [[f64; 3]; 2])> = HashMap::new();
        for f in &files {
            let o = match self.load(f) {
                Ok(o) => o,
                Err(e) => {
                    self.failed.push(format!("{f}: {e:#}"));
                    continue;
                }
            };
            let p = o.props.clone();
            let Some(id) = p.get("GearAppearanceID").and_then(Value::as_str).map(str::to_owned) else { continue };
            let stem = leaf(f);
            let up = stem.to_ascii_uppercase();
            let g = if up.ends_with("_F") {
                "female"
            } else if up.ends_with("_M") {
                "male"
            } else {
                continue;
            };
            // GearSlot is omitted when it is the enum default (HEAD).
            let slot = enum_tail(p.get("GearSlot")).map_or_else(
                || "Head".to_owned(),
                |s| {
                    let mut c = s.chars();
                    c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase())
                },
            );
            let ga = gear.entry(id).or_insert_with(|| {
                let mut m = Map::new();
                m.insert("slot".into(), json!(slot));
                m
            });
            let mut items = Map::new();
            let mut exported = true;
            if let Some(Value::Map(m)) = p.get("OutfitItems") {
                for (k, v) in m {
                    let (Some(item_type), Some(v)) = (key_name(k), v.as_struct()) else { continue };
                    let mut item = Map::new();
                    if let Some(piece) = self.obj_path(&o, v.get("CharacterPiece")) {
                        match self.piece_ref(&piece) {
                            Ok(name) => {
                                let mesh = self.pieces.get(&name.to_ascii_lowercase()).and_then(|(_, j)| j.get("mesh").cloned()).unwrap_or(Json::Null);
                                if let Some(m) = mesh.as_str() {
                                    exported &= self.index.meshes.contains_key(m);
                                }
                                item.insert("piece".into(), json!(name));
                                item.insert("mesh".into(), mesh);
                            }
                            Err(e) => {
                                self.failed.push(format!("piece {piece}: {e:#}"));
                                exported = false;
                            }
                        }
                    }
                    let params = self.params(&o, v.strukt("MaterialParams"));
                    let mut house = Map::new();
                    if let Some(Value::Map(hm)) = v.get("HouseMaterialParams") {
                        for (hk, hv) in hm {
                            if let Some(hk) = enum_tail(Some(hk))
                                && let Some(rest) = hk.strip_prefix("HOUSE_")
                            {
                                let hp = self.params(&o, hv.as_struct());
                                let d = diff(&params, &hp);
                                if !d.is_empty() {
                                    house.insert(rest.to_lowercase(), Json::Object(d));
                                }
                            }
                        }
                    }
                    item.insert("params".into(), Json::Object(params));
                    if !house.is_empty() {
                        item.insert("house".into(), Json::Object(house));
                    }
                    collect_dyes(&item, &mut dyes);
                    items.insert(item_type, Json::Object(item));
                }
            }
            ga.insert(g.into(), json!({"da": stem, "items": items, "exported": exported}));
        }
        let gear: Map<String, Json> = gear.into_iter().map(|(k, v)| (k, Json::Object(v))).collect();
        (Json::Object(gear), palette(dyes))
    }

    fn read_glasses(&mut self) -> Json {
        let mut out = vec![];
        match datatable::rows(self.p, GLASSES_TABLE) {
            Ok(rows) => {
                for (_, v) in rows {
                    for prop in &v.0 {
                        if let Some(s) = prop.value.as_str()
                            && s != "None"
                        {
                            out.push(json!(s));
                        }
                    }
                }
            }
            Err(e) => self.failed.push(format!("DT_AvatarCreatorGlassesTable: {e:#}")),
        }
        Json::Array(out)
    }

    /// The raw head masks (complexion / scars / freckles / moles), research A.4.
    fn read_complexion(&mut self) -> Json {
        let mut found: Vec<(String, String)> = self
            .p
            .packages()
            .filter(|(_, path, is_map)| !is_map && path.to_ascii_lowercase().starts_with(HEAD_TEXTURES))
            .map(|(_, path, _)| (leaf(path), path.to_owned()))
            .collect();
        found.sort_by(|a, b| cmp_ignore_case(&a.0, &b.0));
        let mut out = vec![];
        for (n, path) in found {
            let l = n.to_lowercase();
            let kind = if l.contains("_scar") {
                "scar"
            } else if l.contains("freckle") {
                "freckles"
            } else if l.contains("mole") {
                "mole"
            } else if l.contains("acne") {
                "acne"
            } else if l.contains("complexion_red") {
                "redness"
            } else if l.contains("undereye") {
                "undereye"
            } else if l.contains("powder") {
                "powder"
            } else if l.contains("complexion") {
                "complexion"
            } else {
                continue;
            };
            // Scars 01-03 ship _D/_N/_MSK/_SRXO; the head material takes the diffuse + mask.
            if l.ends_with("_srxo") {
                continue;
            }
            let ch = if l.ends_with("_msk") {
                "mask"
            } else if l.ends_with("_n") {
                "normal"
            } else if l.ends_with("_d") {
                "diffuse"
            } else {
                continue;
            };
            self.index.textures.entry(n.clone()).or_insert(path);
            out.push(json!({"texture": n, "kind": kind, "channel": ch}));
        }
        Json::Array(out)
    }
}

/// The entries of `house` that differ from `base` (house colours are a few region overrides on
/// top of the item's own params).
fn diff(base: &Map<String, Json>, house: &Map<String, Json>) -> Map<String, Json> {
    let mut o = Map::new();
    for group in ["scalars", "vectors", "textures"] {
        let Some(Json::Object(h)) = house.get(group) else { continue };
        let b = base.get(group).and_then(Json::as_object);
        let d: Map<String, Json> = h.iter().filter(|(k, v)| b.and_then(|b| b.get(*k)) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        if !d.is_empty() {
            o.insert(group.into(), Json::Object(d));
        }
    }
    o
}

/// rgb quantised to 1/50 so near-identical authored tints share a palette entry.
fn quant(c: &Json) -> Option<[f64; 3]> {
    let a = c.as_array()?;
    let f = |i: usize| a.get(i).and_then(Json::as_f64).map(|x| round_to(round_to(x * 50.0, 0) / 50.0, 2));
    Some([f(0)?, f(1)?, f(2)?])
}

/// Distinct (Color_Tint_Low[N], Color_Tint_High[N]) pairs over all gear, counted.
fn collect_dyes(item: &Map<String, Json>, dyes: &mut HashMap<String, (usize, [[f64; 3]; 2])>) {
    let mut from = |prm: Option<&Json>| {
        let Some(v) = prm.and_then(|p| p.get("vectors")).and_then(Json::as_object) else { return };
        for (k, lo) in v {
            if !k.starts_with("Color_Tint_Low[") {
                continue;
            }
            let Some(hi) = v.get(&k.replace("Low", "High")) else { continue };
            let (Some(l), Some(h)) = (quant(lo), quant(hi)) else { continue };
            let key = format!("[[{}],[{}]]", l.map(fmt_num).join(","), h.map(fmt_num).join(","));
            dyes.entry(key).or_insert((0, [l, h])).0 += 1;
        }
    };
    from(item.get("params"));
    if let Some(h) = item.get("house").and_then(Json::as_object) {
        for v in h.values() {
            from(Some(v));
        }
    }
}

/// The dye palette (`Appearance` stores 1-based indices, 0 = the item's own colour): up to 255
/// of HL's own swatch tint pairs, most used first but each clearly different from the ones
/// already taken, then ordered by hue (greys first, dark to light) — as hlconv's `Palette`.
fn palette(counts: HashMap<String, (usize, [[f64; 3]; 2])>) -> Json {
    let mut ranked: Vec<(String, usize, [[f64; 3]; 2])> = counts.into_iter().map(|(k, (n, p))| (k, n, p)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let dist = |a: &[[f64; 3]; 2], b: &[[f64; 3]; 2]| (0..2).map(|i| (0..3).map(|c| (a[i][c] - b[i][c]).abs()).fold(0.0, f64::max)).fold(0.0, f64::max);
    let mut picked: Vec<[[f64; 3]; 2]> = vec![];
    for min in [0.1, 0.05, 0.0] {
        for (_, _, d) in &ranked {
            if picked.len() >= 255 {
                break;
            }
            if picked.iter().all(|p| dist(p, d) > min) {
                picked.push(*d);
            }
        }
    }
    let hue = |pair: &[[f64; 3]; 2]| -> (f64, f64) {
        let c = pair[1];
        let max = c[0].max(c[1]).max(c[2]);
        let min = c[0].min(c[1]).min(c[2]);
        let d = max - min;
        if d < 0.04 {
            return (-1.0, max);
        }
        let h = if max == c[0] {
            (c[1] - c[2]) / d % 6.0
        } else if max == c[1] {
            (c[2] - c[0]) / d + 2.0
        } else {
            (c[0] - c[1]) / d + 4.0
        };
        ((h + 6.0) % 6.0, max)
    };
    // Stable, as LINQ's OrderBy/ThenBy.
    picked.sort_by(|a, b| {
        let (ha, va) = hue(a);
        let (hb, vb) = hue(b);
        ha.partial_cmp(&hb).unwrap_or(std::cmp::Ordering::Equal).then(va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal))
    });
    json!(picked)
}

/// Where the runtime catalog lives under a runtime cache dir (`<rt>/avatar`).
pub fn dir_in(rt: &Path) -> PathBuf {
    rt.join("avatar")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_match_hlconv() {
        assert_eq!(strip("/Game/A/B.B"), "/Game/A/B");
        assert_eq!(strip("/Game/A.x/B"), "/Game/A.x/B");
        assert_eq!(leaf("/Game/A/DA_X.DA_X"), "DA_X");
        assert_eq!(round_to(0.123456, 4), 0.1235);
        assert_eq!(round_to(2.5, 0), 2.0, "half to even, as .NET Math.Round");
        assert_eq!(round_to(3.5, 0), 4.0);
        assert_eq!(fmt_num(0.0), "0.0");
        assert_eq!(fmt_num(0.52), "0.52");
        assert_eq!(fmt_num(-0.0), "-0.0");
        assert_eq!(cmp_ignore_case("A_B", "AB"), std::cmp::Ordering::Greater, "'_' sorts after upper-cased letters");
        let v = Value::Name("EAvatarPresetType::HAIRSTYLE".into());
        assert_eq!(enum_tail(Some(&v)).as_deref(), Some("HAIRSTYLE"));
    }

    #[test]
    fn palette_orders_greys_first_then_hue() {
        let mut c = HashMap::new();
        c.insert("r".into(), (3, [[0.5, 0.0, 0.0], [1.0, 0.0, 0.0]]));
        c.insert("g".into(), (2, [[0.0, 0.5, 0.0], [0.0, 1.0, 0.0]]));
        c.insert("k".into(), (1, [[0.2, 0.2, 0.2], [0.3, 0.3, 0.3]]));
        let p = palette(c);
        let highs: Vec<Json> = p.as_array().unwrap().iter().map(|x| x[1].clone()).collect();
        assert_eq!(highs, vec![json!([0.3, 0.3, 0.3]), json!([1.0, 0.0, 0.0]), json!([0.0, 1.0, 0.0])]);
    }
}
