//! The avatar catalog (`<rt>\avatar\catalog.json`, built from the install by
//! `hlassets::export::avatar`, a port of tools/hlconv/src/AvatarExport.cs; an `hlconv avatar`
//! export still loads through `OPENHL_AVATAR_DIR`) and the resolution of a `shared::Appearance`
//! into concrete pieces: which meshes to show and which material parameters to
//! push onto each one.
//!
//! HL's model, kept as is: every preset DataAsset lists, per body-part item type
//! (`Head`, `Hair`, `Arms`...), an optional piece (a mesh swap) and parameter
//! overrides for that item's materials. So the head's parameters are the head
//! entries of every picked preset merged in category order, then applied over each
//! head material's own instance parameters (its hlconv material JSON). Gear works
//! the same way per outfit item, plus per-house diffs and our dyes.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use anyhow::Context;
use bevy::prelude::*;
use serde::Deserialize;
use serde_json::Value;
use shared::appearance::{Appearance, DYE_CHANNELS, Gender, GearSlot, House, MAKEUP_CATEGORIES, MARKING_CATEGORIES, Marking};

// ---------------------------------------------------------------------------
// catalog.json model (only what the client uses)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone, Debug)]
pub struct Params {
    #[serde(default)]
    pub scalars: HashMap<String, f32>,
    #[serde(default)]
    pub vectors: HashMap<String, [f32; 4]>,
    #[serde(default)]
    pub textures: HashMap<String, Option<String>>,
}

impl Params {
    /// `other` wins.
    pub fn overlay(&mut self, other: &Params) {
        self.scalars.extend(other.scalars.iter().map(|(k, v)| (k.clone(), *v)));
        self.vectors.extend(other.vectors.iter().map(|(k, v)| (k.clone(), *v)));
        self.textures.extend(other.textures.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    /// An hlconv material JSON's merged parameters (`textures.<p>.texture` = game path).
    pub fn from_material_json(v: &Value) -> Params {
        let mut p = Params::default();
        let obj = |k: &str| v.get(k).and_then(Value::as_object).cloned().unwrap_or_default();
        for (k, t) in obj("textures") {
            let leaf = t.get("texture").and_then(Value::as_str).map(|s| s.rsplit('/').next().unwrap_or(s).to_owned());
            p.textures.insert(k, leaf);
        }
        for (k, s) in obj("scalars") {
            if let Some(x) = s.get("value").and_then(Value::as_f64) {
                p.scalars.insert(k, x as f32);
            }
        }
        // Static switches as 0/1 scalars under `static <name>` (e.g. `static Enable Wrinkle Map`).
        for (k, s) in obj("static_switches") {
            if let Some(x) = s.get("value").and_then(Value::as_bool) {
                p.scalars.insert(format!("static {k}"), if x { 1.0 } else { 0.0 });
            }
        }
        for (k, s) in obj("vectors") {
            if let Some(a) = s.get("value").and_then(Value::as_array) {
                let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32;
                p.vectors.insert(k, [f(0), f(1), f(2), f(3)]);
            }
        }
        p
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct PerGender<T> {
    pub male: T,
    pub female: T,
}

impl<T> PerGender<T> {
    pub fn get(&self, g: Gender) -> &T {
        match g {
            Gender::Male => &self.male,
            Gender::Female => &self.female,
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct Item {
    #[serde(default)]
    pub piece: Option<String>,
    #[serde(flatten)]
    pub params: Params,
}

#[derive(Deserialize, Clone, Debug)]
pub struct PresetOption {
    pub row: String,
    #[serde(default)]
    pub items: HashMap<String, Item>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Fullbody {
    pub gender: Option<String>,
    /// Category → preset row (e.g. `HAIRSTYLE` → `HairFemale014`).
    pub das: HashMap<String, String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Rule {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub value: Option<String>,
    /// `COMP_EQUAL` (default) or `COMP_NOTEQUAL` — see `rule_holds`.
    pub cmp: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Variant {
    pub rules: Vec<Rule>,
    pub mesh: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Piece {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub mesh: Option<String>,
    #[serde(default)]
    pub props: HashMap<String, String>,
    #[serde(default)]
    pub variants: Vec<Variant>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct GearItem {
    pub piece: Option<String>,
    pub mesh: Option<String>,
    #[serde(default)]
    pub params: Params,
    #[serde(default)]
    pub house: HashMap<String, Params>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct GearVariant {
    #[serde(default)]
    pub exported: bool,
    #[serde(default)]
    pub items: BTreeMap<String, GearItem>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct GearEntry {
    pub slot: String,
    pub male: Option<GearVariant>,
    pub female: Option<GearVariant>,
}

impl GearEntry {
    pub fn variant(&self, g: Gender) -> Option<&GearVariant> {
        match g {
            Gender::Male => self.male.as_ref(),
            Gender::Female => self.female.as_ref(),
        }
    }
}

#[derive(Deserialize, Debug)]
struct CatalogJson {
    skeleton: String,
    presets: HashMap<String, PerGender<Vec<PresetOption>>>,
    #[serde(default)]
    fullbody: Vec<Fullbody>,
    arms: PerGender<String>,
    pieces: HashMap<String, Piece>,
    gear: BTreeMap<String, GearEntry>,
    #[serde(default)]
    dyes: Vec<[[f32; 3]; 2]>,
    #[serde(default)]
    glasses: Vec<String>,
    #[serde(default)]
    heritage: Vec<String>,
}

/// The loaded catalog plus lookups.
#[derive(Resource, Debug)]
pub struct Catalog {
    /// The `assets` dir next to catalog.json (glb / json / ktx2).
    pub assets: PathBuf,
    pub skeleton: String,
    pub presets: HashMap<String, PerGender<Vec<PresetOption>>>,
    pub fullbody: PerGender<Vec<Fullbody>>,
    pub arms: PerGender<String>,
    pub pieces: HashMap<String, Piece>,
    pub gear: BTreeMap<String, GearEntry>,
    /// Per slot ([`GearSlot::ALL`] order): every GA id of that slot, sorted — the id space.
    pub gear_by_slot: [Vec<String>; 6],
    pub dyes: Vec<[[f32; 3]; 2]>,
    pub glasses: Vec<String>,
    pub heritage: Vec<String>,
    /// Native catalog: every mesh it names (lower-case), decodable on demand even before its
    /// glb is on disk. Empty for an hlconv export (`OPENHL_AVATAR_DIR`), whose files are all there.
    pub known_meshes: std::collections::HashSet<String>,
}

impl Catalog {
    /// Where the catalog is: `OPENHL_AVATAR_DIR` (dev: an `hlconv avatar` export), else the
    /// native one in the runtime cache (`<rt>\avatar`), built from the install on first use
    /// (`hlassets::export::avatar`). With the native one comes its index (what to decode
    /// each mesh / texture from).
    pub fn locate() -> anyhow::Result<(PathBuf, Option<hlassets::export::avatar::Index>)> {
        if let Some(d) = std::env::var_os("OPENHL_AVATAR_DIR") {
            return Ok((PathBuf::from(d), None));
        }
        let rt = crate::skel_native::rt_root().context("no Hogwarts Legacy install to build the character catalog from")?;
        let dir = hlassets::export::avatar::dir_in(&rt);
        let index = match hlassets::export::avatar::load(&dir) {
            Some(ix) => ix,
            None => {
                info!("appearance: building the character catalog from the install (first launch of this game build)");
                let p = crate::world::direct::shared_provider().context("opening the game install")?;
                hlassets::export::avatar::load_or_build(&p, &dir)?
            }
        };
        Ok((dir, Some(index)))
    }

    /// Whether `mesh` (a glb stem in [`Self::assets`]) can be shown: on disk, or named by the
    /// native catalog (decoded when first loaded).
    pub fn has_mesh(&self, mesh: &str) -> bool {
        self.known_meshes.contains(&mesh.to_ascii_lowercase()) || self.assets.join(format!("{mesh}.glb")).is_file()
    }

    pub fn load(root: &Path) -> anyhow::Result<Catalog> {
        let file = root.join("catalog.json");
        let text = std::fs::read_to_string(&file).with_context(|| {
            format!("{} (the native catalog is built there from the install; an `OPENHL_AVATAR_DIR` needs `hlconv avatar --out {}`)", file.display(), root.display())
        })?;
        let c: CatalogJson = serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        let mut gear_by_slot: [Vec<String>; 6] = Default::default();
        for (id, e) in &c.gear {
            if let Some(i) = GearSlot::ALL.iter().position(|s| s.key() == e.slot) {
                gear_by_slot[i].push(id.clone());
            }
        }
        let mut fb = PerGender { male: vec![], female: vec![] };
        for f in c.fullbody {
            match f.gender.as_deref() {
                Some("female") => fb.female.push(f),
                _ => fb.male.push(f),
            }
        }
        Ok(Catalog {
            assets: root.join("assets"),
            skeleton: c.skeleton,
            presets: c.presets,
            fullbody: fb,
            arms: c.arms,
            pieces: c.pieces,
            gear: c.gear,
            gear_by_slot,
            dyes: c.dyes,
            glasses: c.glasses,
            heritage: c.heritage,
            known_meshes: Default::default(),
        })
    }

    /// The per-gender option list of a preset category (empty if unknown).
    pub fn options(&self, cat: &str, g: Gender) -> &[PresetOption] {
        self.presets.get(cat).map_or(&[], |p| p.get(g).as_slice())
    }

    /// Option `id` (1-based; 0 / out of range → `None`).
    pub fn option(&self, cat: &str, g: Gender, id: u8) -> Option<&PresetOption> {
        (id > 0).then(|| self.options(cat, g).get(id as usize - 1)).flatten()
    }

    /// A required pick: 0 or out of range clamps into the list.
    pub fn required(&self, cat: &str, g: Gender, id: u8) -> Option<&PresetOption> {
        let l = self.options(cat, g);
        (!l.is_empty()).then(|| &l[(id.max(1) as usize - 1).min(l.len() - 1)])
    }

    /// The makeup category's "none" preset id (HL's `Makeup*Color001`, a colour with alpha 0), or 0. Off with
    /// `OPENHL_MAKEUP_NONE_PRESET=0` (RC45: no preset, the head MI's white defaults).
    pub fn makeup_none_id(&self, cat: &str, g: Gender) -> u8 {
        if std::env::var("OPENHL_MAKEUP_NONE_PRESET").is_ok_and(|v| v.trim() == "0") {
            return 0;
        }
        self.options(cat, g).iter().position(|o| o.row.ends_with("Color001")).map_or(0, |i| (i + 1).min(255) as u8)
    }

    /// 1-based id of a preset row in its category list.
    pub fn id_of(&self, cat: &str, g: Gender, row: &str) -> u8 {
        self.options(cat, g).iter().position(|o| o.row.eq_ignore_ascii_case(row)).map_or(0, |i| (i + 1).min(255) as u8)
    }

    /// The options of `cat` that HL's own full-body presets use (1-based ids, ascending): the
    /// game's palette for ordinary students, e.g. HAIRCOLOR = black, dark brown, brown, auburn
    /// (the creator's whole list also has grey, ash, silver-white and the fantasy dyes).
    /// Weighted: one entry per preset using it (HL's females: black x8, dark brown x4, brown x2,
    /// ginger x1), so a crowd drawn from it has HL's mix, not a quarter of it ginger.
    pub fn preset_palette(&self, cat: &str, g: Gender) -> Vec<u8> {
        let mut ids: Vec<u8> = self.fullbody.get(g).iter().filter_map(|f| f.das.get(cat)).map(|row| self.id_of(cat, g, row)).filter(|i| *i > 0).collect();
        ids.sort_unstable();
        ids
    }

    /// An NPC crowd look's `cat` option drawn from HL's own presets ([`Self::preset_palette`],
    /// weighted), keyed by `key` (stable per NPC: its hashed appearance ids); `fallback` if the
    /// presets name none.
    pub fn crowd_pick(&self, cat: &str, g: Gender, key: u64, fallback: u8) -> u8 {
        let p = self.preset_palette(cat, g);
        if p.is_empty() { fallback } else { p[(key % p.len() as u64) as usize] }
    }

    /// GA id of a slot's gear id (1-based).
    pub fn gear_id(&self, slot: GearSlot, id: u16) -> Option<&str> {
        (id > 0).then(|| self.gear_by_slot[slot as usize].get(id as usize - 1).map(String::as_str)).flatten()
    }

    /// 1-based gear id of a GA id in its slot (0 = unknown).
    pub fn gear_index(&self, slot: GearSlot, ga: &str) -> u16 {
        self.gear_by_slot[slot as usize].iter().position(|g| g == ga).map_or(0, |i| (i + 1) as u16)
    }

    /// Gear ids of a slot that have assets for the gender (what the creator offers).
    pub fn available_gear(&self, slot: GearSlot, g: Gender) -> Vec<u16> {
        self.gear_by_slot[slot as usize]
            .iter()
            .enumerate()
            .filter(|(_, ga)| self.gear.get(*ga).and_then(|e| e.variant(g)).is_some_and(|v| v.exported))
            .map(|(i, _)| (i + 1) as u16)
            .collect()
    }

    /// A look from quick preset `n` (1-based within the gender), school uniform + robe.
    pub fn preset_look(&self, g: Gender, n: u8) -> Appearance {
        let mut a = Appearance { gender: g, ..default() };
        let list = self.fullbody.get(g);
        if list.is_empty() {
            return a;
        }
        let idx = (n.max(1) as usize - 1) % list.len();
        let f = &list[idx];
        a.body_preset = (idx + 1) as u8;
        let id = |cat: &str| f.das.get(cat).map_or(1, |row| self.id_of(cat, g, row).max(1));
        a.head = id("HEADSTYLE");
        a.skin = id("SKINCOLOR");
        a.eye_color = id("EYECOLOR");
        a.brow_shape = id("EYEBROWSHAPE");
        a.brow_color = id("EYEBROWCOLOR");
        a.hair_style = id("HAIRSTYLE");
        a.hair_color = id("HAIRCOLOR");
        for (i, cat) in MARKING_CATEGORIES.iter().enumerate() {
            let m = f.das.get(*cat).map_or(0, |row| self.id_of(cat, g, row));
            a.markings[i] = Marking { id: m, opacity: 255 };
        }
        a.set_gear(GearSlot::Outfit, self.gear_index(GearSlot::Outfit, "GA_Outfit_003"));
        a.set_gear(GearSlot::Back, self.gear_index(GearSlot::Back, "GA_Back_001"));
        a
    }
}

// ---------------------------------------------------------------------------
// Resolution: Appearance → pieces to show
// ---------------------------------------------------------------------------

/// What a piece is, for material selection and debugging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartRole {
    Head,
    Hair,
    Arms,
    Gear { slot: GearSlot, item: String },
}

/// One mesh of a built character, with the parameters for its materials
/// (applied over each material's own instance parameters).
#[derive(Clone, Debug)]
pub struct PartSpec {
    /// glb stem in the catalog's `assets` dir.
    pub mesh: String,
    pub role: PartRole,
    pub params: Params,
}

/// Categories whose `Head` entries build the head's parameter set, in merge order.
const HEAD_ORDER: [&str; 7] = ["SKINCOLOR", "HEADSTYLE", "EYECOLOR", "EYEBROWSHAPE", "EYEBROWCOLOR", "HAIRSTYLE", "HAIRCOLOR"];

impl Catalog {
    /// Everything `a` shows, in spawn order (head first). Missing assets are
    /// skipped with a log line, never fatal.
    pub fn resolve(&self, a: &Appearance) -> Vec<PartSpec> {
        let g = a.gender;
        let pick = |cat: &str, id: u8| self.required(cat, g, id);
        let picks: [(&str, Option<&PresetOption>); 7] = [
            ("SKINCOLOR", pick("SKINCOLOR", a.skin)),
            ("HEADSTYLE", pick("HEADSTYLE", a.head)),
            ("EYECOLOR", pick("EYECOLOR", a.eye_color)),
            ("EYEBROWSHAPE", pick("EYEBROWSHAPE", a.brow_shape)),
            ("EYEBROWCOLOR", pick("EYEBROWCOLOR", a.brow_color)),
            ("HAIRSTYLE", pick("HAIRSTYLE", a.hair_style)),
            ("HAIRCOLOR", pick("HAIRCOLOR", a.hair_color)),
        ];
        debug_assert_eq!(picks.map(|p| p.0), HEAD_ORDER);
        // Per item type (Head, Hair, Arms, Legs): merged params + the piece to show.
        let mut items: HashMap<String, (Option<String>, Params)> = HashMap::new();
        let mut apply = |opt: &PresetOption, scale: Option<f32>| {
            for (key, it) in &opt.items {
                let e = items.entry(key.clone()).or_default();
                if let Some(p) = &it.piece {
                    e.0 = Some(p.clone());
                }
                let mut p = it.params.clone();
                if let Some(s) = scale {
                    for (k, v) in p.scalars.iter_mut() {
                        if k.ends_with("Opacity") {
                            *v *= s;
                        }
                    }
                }
                e.1.overlay(&p);
            }
        };
        for (_, o) in picks.iter() {
            if let Some(o) = o {
                apply(o, None);
            }
        }
        for (i, cat) in MARKING_CATEGORIES.iter().enumerate() {
            let m = a.markings[i];
            if let Some(o) = self.option(cat, g, m.id) {
                apply(o, Some(m.opacity as f32 / 255.0));
            }
        }
        for (i, cat) in MAKEUP_CATEGORIES.iter().enumerate() {
            // RC45b: "no makeup" (id 0) is HL's own "none" preset (`Makeup*Color001`: white, alpha 0), as HL's
            // creator always applies one. Without it the head MI's defaults (blush / eyeliner white, alpha 1)
            // painted any face marking's makeup mask white (gallery_4: white patches under the eyes).
            let id = if a.makeup[i] == 0 { self.makeup_none_id(cat, g) } else { a.makeup[i] };
            if let Some(o) = self.option(cat, g, id) {
                apply(o, None);
            }
        }
        // OpenHL-only knob for the feature (scar) layer, which HL has no opacity scalar for.
        if let Some(e) = items.get_mut("Head") {
            e.1.scalars.insert("OpenHL Feature Opacity".into(), if a.markings[2].id > 0 { a.markings[2].opacity as f32 / 255.0 } else { 0.0 });
        }

        let mut parts = vec![];
        let mesh_of = |piece: &str| self.pieces.get(piece).and_then(|p| p.mesh.clone());

        // What is worn, by piece kind: every piece's variant rules (HL's whole layering mechanism,
        // see `Wardrobe`) compare against it, so it is built from ALL slots before any piece picks a
        // variant. A hat (Head slot) or scarf (Neck) is resolved before the robe (Back) that decides
        // its look, and the outfit (last) after it, so no slot order can hide a rule's input.
        let mut wardrobe = Wardrobe::default();
        let mut gear_items: Vec<(GearSlot, &String, &GearItem)> = vec![];
        for slot in GearSlot::ALL {
            let mut id = a.gear(slot);
            if slot == GearSlot::Outfit && id == 0 {
                id = self.gear_index(slot, "GA_Outfit_003");
            }
            let Some(ga) = self.gear_id(slot, id) else { continue };
            let Some(v) = self.gear.get(ga).and_then(|e| e.variant(g)) else {
                warn!("appearance: {ga} has no {} variant", g.key());
                continue;
            };
            if !v.exported {
                warn!("appearance: {ga} ({}) has no mesh in this catalog; skipped", g.key());
                continue;
            }
            for (item, gi) in &v.items {
                wardrobe.wear(self, gi.piece.as_deref());
                gear_items.push((slot, item, gi));
            }
        }
        if let Some((Some(piece), _)) = items.get("Head") {
            wardrobe.wear(self, Some(piece));
        }
        if let Some((Some(piece), _)) = items.get("Hair") {
            wardrobe.wear(self, Some(piece));
        }

        let mut gear_parts = vec![];
        for (slot, item, gi) in gear_items {
            let Some(mut mesh) = gi.mesh.clone() else { continue };
            if let Some(p) = gi.piece.as_deref().and_then(|p| self.pieces.get(p)) {
                match pick_variant(p, &wardrobe) {
                    Pick::Default => {}
                    Pick::Mesh(m) => mesh = m,
                    Pick::Hide => continue,
                }
            }
            let mut params = gi.params.clone();
            if let Some(h) = gi.house.get(house_key(a.house)) {
                params.overlay(h);
            }
            apply_dyes(&mut params, a.dyes(slot), &self.dyes);
            gear_parts.push(PartSpec { mesh, role: PartRole::Gear { slot, item: item.clone() }, params });
        }

        // Head.
        if let Some((Some(piece), params)) = items.get("Head")
            && let Some(mesh) = mesh_of(piece)
        {
            parts.push(PartSpec { mesh, role: PartRole::Head, params: params.clone() });
        }
        // Hair (HL swaps to a flattened mesh, or none, under a hat or hood).
        if let Some((Some(piece), params)) = items.get("Hair")
            && let Some(p) = self.pieces.get(piece)
        {
            let mesh = match pick_variant(p, &wardrobe) {
                Pick::Default => p.mesh.clone(),
                Pick::Mesh(m) => Some(m),
                Pick::Hide => None,
            };
            if let Some(mesh) = mesh {
                parts.push(PartSpec { mesh, role: PartRole::Hair, params: params.clone() });
            }
        }
        // Arms: the sleeve-length / glove / robe variant of the arms piece (a robe that covers the
        // arms hides them), else the bare arms.
        let arms_piece = self.arms.get(g);
        if let Some(p) = self.pieces.get(arms_piece) {
            let base = p.mesh.clone().unwrap_or_default();
            let mesh = match pick_variant(p, &wardrobe) {
                Pick::Default => base,
                Pick::Mesh(m) if self.has_mesh(&m) => m,
                Pick::Mesh(_) => base,
                Pick::Hide => String::new(),
            };
            let params = items.get("Arms").map(|e| e.1.clone()).unwrap_or_default();
            if !mesh.is_empty() {
                parts.push(PartSpec { mesh, role: PartRole::Arms, params });
            }
        }
        parts.extend(gear_parts);
        parts.retain(|p| {
            let ok = self.has_mesh(&p.mesh);
            if !ok {
                warn!("appearance: mesh {} not in {}; skipped", p.mesh, self.assets.display());
            }
            ok
        });
        parts
    }
}

fn house_key(h: House) -> &'static str {
    h.key()
}

/// What a character wears, by piece kind (`CharacterPieceType`: Robe, Upper, Lower, Hat, Scarf,
/// Gloves, Mask, Shoes, Socks, Glasses, plus the Head and Hair pieces).
///
/// This is HL's entire clothing-layering mechanism (research: docs/design/M4-customization.md,
/// "Clothing layering (HL's method)"): there are no per-garment body masks or opacity masks;
/// every `CharacterPiece` data asset carries `MeshOverrides`, a list of (rules -> mesh | none)
/// that swap the piece's mesh for a trimmed variant, or hide it, depending on what ELSE is
/// worn. A rule names a piece kind and compares either that worn piece's identity (`Robe` =
/// this exact robe DA; no DA = the slot is empty) or one of its enum properties (`Robe Type`,
/// `Sleeve Length` of the worn Upper, `Hat Type`, `Pant Length`, `Shoe Height`, `Glove Type`,
/// `Robe Shoulder Type`), or a state tag (`CC.Rules.HoodUp`).
#[derive(Default)]
struct Wardrobe<'a> {
    by_kind: HashMap<&'a str, (&'a str, &'a Piece)>,
}

impl<'a> Wardrobe<'a> {
    /// Records piece DA `name` (if the catalog knows it) as worn.
    fn wear(&mut self, c: &'a Catalog, name: Option<&str>) {
        if let Some((da, p)) = name.and_then(|n| c.pieces.get_key_value(n))
            && let Some(kind) = p.kind.as_deref()
        {
            self.by_kind.insert(kind, (da.as_str(), p));
        }
    }

    /// Enum property `prop` of the worn piece of `kind` (the enum's first value when the piece
    /// leaves it unset, as UE defaults it); `None` when nothing of that kind is worn.
    fn enum_of(&self, kind: &str, prop: &str, default: &'static str) -> Option<&str> {
        let (_, p) = self.by_kind.get(kind)?;
        Some(p.props.get(prop).map_or(default, String::as_str))
    }
}

/// Outcome of a piece's mesh overrides against the wardrobe.
#[derive(Debug, PartialEq, Eq)]
enum Pick {
    /// No variant applies: the piece's own mesh.
    Default,
    Mesh(String),
    /// The piece isn't drawn.
    Hide,
}

/// Whether one rule holds. A comparison against a property of a piece kind that isn't worn is
/// false for both `COMP_EQUAL` and `COMP_NOTEQUAL` (nothing to compare); identity rules against
/// an empty slot compare "no piece" (so `Scarf != none` means a scarf is worn). A rule kind we
/// don't track (`Character ID`, `Character Type`, `CharacterPieceTags`, `Gender`) never holds.
fn rule_holds(rule: &Rule, w: &Wardrobe) -> bool {
    let Some(kind) = rule.kind.as_deref() else { return false };
    let ne = rule.cmp.as_deref() == Some("COMP_NOTEQUAL");
    let value = rule.value.as_deref();
    let enum_rule = |piece: &str, prop: &str, default: &'static str| w.enum_of(piece, prop, default).is_some_and(|f| (Some(f) == value) != ne);
    match kind {
        "Robe Type" => enum_rule("Robe", "RobeType", "ROBE_TYPE_A"),
        "Robe Shoulder Type" => enum_rule("Robe", "RobeShoulderType", "ROBE_SHOULDER_TYPE_BULKY"),
        "Sleeve Length" => enum_rule("Upper", "SleeveLength", "SLEEVE_LENGTH_LONG"),
        "Hat Type" => enum_rule("Hat", "HatType", "HAT_TYPE_A"),
        "Pant Length" => enum_rule("Lower", "PantLength", "PANT_LENGTH_DRESS"),
        "Shoe Height" => enum_rule("Shoes", "ShoeHeight", "SHOE_HEIGHT_SLIPPER"),
        "Glove Type" => enum_rule("Gloves", "GloveType", "GLOVE_TYPE_NORMAL"),
        // No state tag is ever raised here (`CC.Rules.HoodUp`: hoods are down).
        "Tags" => ne,
        "Robe" | "Upper" | "Lower" | "Hat" | "Head" | "Scarf" | "Gloves" | "Mask" | "Shoes" | "Socks" | "Glasses" | "Hair" => {
            let worn = w.by_kind.get(kind).map(|(da, _)| *da);
            let same = match (worn, value) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => false,
            };
            same != ne
        }
        _ => false,
    }
}

/// The first of `piece`'s mesh overrides whose rules ALL hold (a rule-less override never does).
fn pick_variant(piece: &Piece, w: &Wardrobe) -> Pick {
    for v in &piece.variants {
        if !v.rules.is_empty() && v.rules.iter().all(|r| rule_holds(r, w)) {
            return match &v.mesh {
                Some(m) => Pick::Mesh(m.clone()),
                None => Pick::Hide,
            };
        }
    }
    Pick::Default
}

/// Dye channel c → the item's swatch region c + 1: tint low/high from the palette.
fn apply_dyes(p: &mut Params, dyes: [u8; DYE_CHANNELS], palette: &[[[f32; 3]; 2]]) {
    for (c, &d) in dyes.iter().enumerate() {
        let Some(pair) = (d > 0).then(|| palette.get(d as usize - 1)).flatten() else { continue };
        let r = c + 1;
        let v = |c: [f32; 3]| [c[0], c[1], c[2], 1.0];
        p.vectors.insert(format!("Color_Tint_Low[{r}]"), v(pair[0]));
        p.vectors.insert(format!("Color_Tint_High[{r}]"), v(pair[1]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A catalog holding only `pieces` (name -> piece JSON), enough for variant rules.
    fn catalog(pieces: &[(&str, Value)]) -> Catalog {
        Catalog {
            assets: PathBuf::new(),
            skeleton: String::new(),
            presets: HashMap::new(),
            fullbody: PerGender { male: vec![], female: vec![] },
            arms: PerGender { male: String::new(), female: String::new() },
            pieces: pieces.iter().map(|(n, p)| (n.to_string(), serde_json::from_value(p.clone()).unwrap())).collect(),
            gear: BTreeMap::new(),
            gear_by_slot: Default::default(),
            dyes: vec![],
            glasses: vec![],
            heritage: vec![],
            known_meshes: Default::default(),
        }
    }

    /// RC45b: makeup id 0 resolves to HL's "none" preset (`Makeup*Color001`), not to nothing.
    #[test]
    fn no_makeup_is_hls_none_preset() {
        let mut c = catalog(&[]);
        let opt = |row: &str| PresetOption { row: row.into(), items: HashMap::new() };
        c.presets.insert("MAKEUP_BLUSH".into(), PerGender { male: vec![], female: vec![opt("MakeupBlushFemaleColor001"), opt("MakeupBlushFemaleColor002")] });
        assert_eq!(c.makeup_none_id("MAKEUP_BLUSH", Gender::Female), 1);
        assert_eq!(c.makeup_none_id("MAKEUP_BLUSH", Gender::Male), 0);
        assert_eq!(c.makeup_none_id("MAKEUP_LIP", Gender::Female), 0);
    }

    fn rule(kind: &str, value: Option<&str>, cmp: &str) -> Value {
        json!({"type": kind, "value": value, "cmp": cmp})
    }

    fn worn<'a>(c: &'a Catalog, names: &[&str]) -> Wardrobe<'a> {
        let mut w = Wardrobe::default();
        for n in names {
            w.wear(c, Some(n));
        }
        w
    }

    /// HL's `ArcanePants01`: hidden under three specific robes, and ONLY those (its data lists a
    /// `Robe` identity rule per robe; the old reading of the rule's struct-default `SleeveLength`
    /// made them all alike).
    #[test]
    fn trousers_hide_under_their_named_robe_only() {
        let c = catalog(&[
            (
                "DA_Pants",
                json!({"type": "Lower", "mesh": "SK_Pants", "variants": [
                    {"rules": [rule("Robe", Some("DA_ProfessorBlack"), "COMP_EQUAL")], "mesh": null},
                    {"rules": [rule("Robe", Some("DA_Deathly"), "COMP_EQUAL")], "mesh": null}]}),
            ),
            ("DA_ProfessorBlack", json!({"type": "Robe"})),
            ("DA_SchoolRobe", json!({"type": "Robe"})),
        ]);
        let pants = &c.pieces["DA_Pants"];
        assert_eq!(pick_variant(pants, &worn(&c, &["DA_Pants", "DA_ProfessorBlack"])), Pick::Hide);
        assert_eq!(pick_variant(pants, &worn(&c, &["DA_Pants", "DA_SchoolRobe"])), Pick::Default);
        assert_eq!(pick_variant(pants, &worn(&c, &["DA_Pants"])), Pick::Default);
    }

    /// The arms piece: the worn Upper's sleeve length picks the sleeve variant; gloves (an identity
    /// rule against "none") pick the glove variants; a robe that covers the arms hides them.
    #[test]
    fn arms_follow_the_upper_and_gloves() {
        let c = catalog(&[
            (
                "DA_Arms",
                json!({"type": "Arms", "mesh": "Arms", "variants": [
                    {"rules": [rule("Robe", Some("DA_Sleeved"), "COMP_EQUAL")], "mesh": null},
                    {"rules": [rule("Sleeve Length", Some("SLEEVE_LENGTH_SHORT"), "COMP_EQUAL"), rule("Gloves", None, "COMP_EQUAL")], "mesh": "Arms_Short"},
                    {"rules": [rule("Sleeve Length", Some("SLEEVE_LENGTH_LONG"), "COMP_EQUAL"), rule("Gloves", None, "COMP_NOTEQUAL"), rule("Glove Type", Some("GLOVE_TYPE_NORMAL"), "COMP_EQUAL")], "mesh": null}]}),
            ),
            ("DA_Short", json!({"type": "Upper", "props": {"SleeveLength": "SLEEVE_LENGTH_SHORT"}})),
            ("DA_Long", json!({"type": "Upper"})),
            ("DA_Gloves", json!({"type": "Gloves"})),
            ("DA_Sleeved", json!({"type": "Robe"})),
        ]);
        let arms = &c.pieces["DA_Arms"];
        assert_eq!(pick_variant(arms, &worn(&c, &["DA_Short"])), Pick::Mesh("Arms_Short".into()));
        assert_eq!(pick_variant(arms, &worn(&c, &[])), Pick::Default, "no upper: bare arms");
        assert_eq!(pick_variant(arms, &worn(&c, &["DA_Long", "DA_Gloves"])), Pick::Hide, "long sleeves + gloves: the glove variant (no bare arms)");
        assert_eq!(pick_variant(arms, &worn(&c, &["DA_Short", "DA_Sleeved"])), Pick::Hide, "robe with its own sleeves");
    }

    /// The rules read the wardrobe, not slot order: a hat decides the hair variant whichever slot
    /// came first, and an enum rule against a kind that isn't worn matches neither way.
    #[test]
    fn hair_under_hats_and_missing_kinds() {
        let c = catalog(&[
            (
                "DA_Hair",
                json!({"type": "Hair", "mesh": "Hair", "variants": [
                    {"rules": [rule("Hat Type", Some("HAT_TYPE_D"), "COMP_EQUAL")], "mesh": null},
                    {"rules": [rule("Hat Type", Some("HAT_TYPE_A"), "COMP_EQUAL")], "mesh": "Hair_HatA"}]}),
            ),
            ("DA_HoodHat", json!({"type": "Hat", "props": {"HatType": "HAT_TYPE_D"}})),
            ("DA_Fedora", json!({"type": "Hat"})),
        ]);
        let hair = &c.pieces["DA_Hair"];
        assert_eq!(pick_variant(hair, &worn(&c, &["DA_HoodHat"])), Pick::Hide);
        assert_eq!(pick_variant(hair, &worn(&c, &["DA_Fedora"])), Pick::Mesh("Hair_HatA".into()), "unset HatType = the enum default A");
        assert_eq!(pick_variant(hair, &worn(&c, &[])), Pick::Default);
        let ne = Rule { kind: Some("Hat Type".into()), value: Some("HAT_TYPE_A".into()), cmp: Some("COMP_NOTEQUAL".into()) };
        assert!(!rule_holds(&ne, &worn(&c, &[])), "nothing to compare against");
    }
}
