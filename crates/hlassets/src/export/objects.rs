//! The "living world" tier layer, `objects.json` (docs/design/objects-format.md), a port of
//! hlconv's `ObjectsExport`: every placed actor that moves, reacts, glows or burns (doors,
//! gates, clocks, the Grand Staircase's flying stairs, chests, fixtures, emitters, paintings)
//! with its parts (component world transforms, meshes, materials, MIDs), behaviour data
//! (timelines + curves, padlock, flicker, lights, rotation rates, Niagara renderer layouts)
//! and the tier's wind-sway materials.
//!
//! Engine-neutral: [`export`] gathers; the caller ([`super::world::RtWorld`]) names meshes and
//! materials per package, writes the pooled assets and the file.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value as J, json};

use crate::decode::level::Gatherer;
use crate::decode::math::{D3, DQ, Xf, gl};
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object, PackageHeader};

/// A part the tier's level.json already draws: `Level:Actor.Component` → (mesh key, transform, collision).
pub type LevelIndex = HashMap<String, (String, [f64; 10], bool)>;

/// What [`export`] found, for the caller to materialise.
#[derive(Default)]
pub struct Objects {
    /// objects.json minus `meshes`/`skeletal`/`anims`/`wind` (filled by the caller).
    pub json: J,
    /// Static mesh package paths the parts use (the caller keys them like level.json meshes).
    pub mesh_paths: Vec<String>,
    /// Materials the pool pipeline must export (overrides, MID parents, skeletal/VFX materials).
    pub materials: Vec<ObjRef>,
    /// Textures referenced directly (MID parameters).
    pub textures: Vec<ObjRef>,
    pub skeletal: Vec<String>,
    pub anims: Vec<String>,
    pub families: BTreeMap<String, usize>,
}

struct Part {
    name: String,
    ty: String,
    r: ObjRef,
    parent: Option<String>,
    socket: Option<String>,
    world: Xf,
    visible: bool,
    mesh: Option<String>,
    overrides: Vec<Option<String>>,
    mids: Vec<Option<J>>,
    collision: bool,
    skeletal: Option<String>,
    anim: Option<String>,
    in_level: Option<[f64; 10]>,
}

struct Rec {
    id: String,
    class: String,
    family: &'static str,
    actor: ObjRef,
    root: Xf,
    parts: Vec<Part>,
    params: Map<String, J>,
    moving: HashSet<String>,
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// `SkName`: file stem of a skeletal mesh / anim path.
pub fn sk_name(path: &str) -> String {
    sanitize(path.rsplit('/').next().unwrap_or(path))
}

/// Behaviour family (hlconv `Family`): HL class first, then its component set.
fn family(cls: &str, types: &HashSet<String>) -> Option<&'static str> {
    let has = |t: &str| types.contains(t);
    let has_like = |t: &str| types.iter().any(|x| x.starts_with(t));
    Some(if cls.contains("FlyingStairManager") {
        "staircase"
    } else if cls.starts_with("BP_Door_Template") {
        "door"
    } else if cls.contains("Portcullis") {
        "gate"
    } else if cls == "BP_GM_PullPlatform_C" {
        // Goblin-mine pull platforms (docs/design/dungeons-open-world.md §10.1): the server reads
        // `params.hl` (`Dock_A`/`Dock_B`, `PlatformSpeed`, `bStartDockA`) and moves it between its
        // docks on Accio (`shared::movers`). Drew nothing as an object before (the level draws it).
        "mover"
    } else if cls == "VFX_BP_GH_MagicalCeiling_Stars_Constant_C" {
        // The Great Hall's enchanted ceiling: its Blueprint swaps the sky dome's materials with the
        // time of day (`Scheduler` time events + `IsDay`); the level only keeps the daylight set.
        "ceiling"
    } else if cls == "BP_HousePointsHourglass_C" {
        // The Entrance Hall's House Cup hourglass: four jewel columns that follow the standings.
        "houseglass"
    } else if cls == "BP_Banner_C" && banners_enabled() {
        // The Great Hall's house banners: the Blueprint sets the `Banner` mesh to the leading house's
        // (`houseToMeshA` / `houseToMeshB` by `useVariationA`) at run time, so the level holds none.
        "banner"
    } else if cls == "BP_SelfArrangingBooks_C" {
        // Castle magic (docs/design/castle-magic.md): a row of books that lift off the shelf, fly a
        // spline and tumble, then fly back next time.
        "selfarrange"
    } else if cls == "BP_Clock_C" {
        "clock"
    } else if has("LootDropComponent") {
        "chest"
    } else if cls.contains("AmbientPainting") || cls.contains("PortraitPainting") {
        "painting"
    // World interactivity (backlog item 6, docs/design/collectibles.md): best-effort class-name
    // matches, not confirmed against a live `hlconv props` dump (no .NET 10 runtime on this pass
    // — see the design doc's "Confidence" section). Verify before trusting exported counts.
    } else if cls.contains("Demiguise") {
        "demiguise"
    } else if cls.contains("Investigatable") {
        // BP_Knowledge_Investigatable_Object_C: Field Guide pages, moth paintings and the
        // astronomy telescope all share this one "ghost page hint" class (world-objects.md §1a);
        // the server disambiguates by matching position against KnowledgeInvestigatable.
        "collectible"
    } else if cls.contains("FlyingBroom") && cls.contains("Balloon") {
        "balloon"
    } else if cls.contains("Brazier") && !cls.contains("FastTravel") {
        // Confirmed live 2026-10-01 (docs/design/collectibles.md "Confidence"): `BP_FastTravel_Brazier_C`
        // is the decorative prop at every Floo point, not Incendio-lightable — excluded. The real
        // hit is `BP_Brazier_Incendio_Dragon_C` (Astronomy Tower, Clock Tower).
        "brazier"
    } else if cls.contains("Sphinx") && cls.contains("Lumos") {
        "trial_lumos"
    } else if cls.contains("Sphinx") && cls.contains("Pulley") {
        "trial_pulley"
    } else if cls == "BP_DepulsoDoor_C" || cls == "BP_TrickWall_C" || cls == "BP_StatueHiddenDoor_C" || cls == "BP_Cairn_HiddenDoor_C" || cls == "BP_HW_RevelioSlidingDoor_C" || puzzle_door(cls).is_some() {
        // Doors a spell opens (docs/design/spell-world-interactions.md "Spell doors"): Depulso
        // pushes a Cairn door's leaves open; Revelio reveals hidden ways (trick walls, statue
        // doors, Cairn hidden doors, the Revelio sliding door).
        "spell_door"
    } else if let Some(f) = react_family(cls, has("ObjectStateComponent")) {
        f
    } else if has("PhysicalResponseComponent") {
        // Spell-reactive clutter (crate stacks, quills, bells, cages, book rows, trash piles):
        // pieces under a `PhysicalResponseComponent` play its authored wobble on a nearby hit.
        "wobble"
    } else if has("RotatingMovementComponent") {
        "rotator"
    } else if cls.contains("SwingingLight") {
        "swing"
    } else if cls.contains("FloatingLantern") {
        "float"
    } else if has("AnimatedLightComponent") {
        "light"
    } else if has("NiagaraComponent") || has("ParticleSystemComponent") || has("MaterialBillboardComponent") {
        "vfx"
    } else if puzzle_kind(cls).is_some() && !has("NiagaraComponent") && !has("ParticleSystemComponent") && !has_like("SkeletalMeshComponent") {
        // Dungeon puzzle pieces with nothing of their own to draw (Accio rings / switches, moth
        // targets, levers, runes, raised platforms; docs/design/dungeons-open-world.md §4): the level
        // draws their meshes; the server reads `params.puzzle` + `params.hl` to gate doors.
        "puzzle"
    } else if has_like("SkeletalMeshComponent")
        && ((cls.starts_with("BP_") && !cls.contains("Knowledge") && (!cls.contains("FastTravel") || cls.contains("Statue"))) || cls == "SkeletalMeshActor")
    {
        // Plain `SkeletalMeshActor`s (rag fences / windows, 252 in 65 maps) and the Floo toad
        // statues (`BP_FastTravel_Statue_Toad_C`) were drawn by nothing (docs/design/asset-gaps.md).
        "animated"
    } else {
        return None;
    })
}

/// Doors a dungeon puzzle opens (docs/design/dungeons-open-world.md §4): exported as `spell_door`
/// with this trigger, so the client's spell-door code animates them and lifts their colliders.
pub fn puzzle_door(cls: &str) -> Option<&'static str> {
    Some(match cls {
        "BP_MothDoor2_C" | "BP_MothDoor_C" => "moth",
        "BP_CastleDoor_MagicPuzzle_C" | "BP_MagicJailDoor_C" | "BP_CairnRuneDoor_C" | "BP_SanctumDUN_Puzzle3Wall_C" => "puzzle",
        _ => return None,
    })
}

/// A dungeon puzzle piece and how it is solved (docs/design/dungeons-open-world.md §4): `moth`
/// (a Lumos-lit wand nearby), `accio` (Accio), `levioso` (Levioso / Wingardium), `switch` (any
/// spell), `rune` (any spell or Revelio), `cube` (its own element: Incendio / Glacius / Levioso).
pub fn puzzle_kind(cls: &str) -> Option<&'static str> {
    let c = cls.to_ascii_lowercase();
    let any = |ks: &[&str]| ks.iter().any(|k| c.contains(k));
    Some(if any(&["mothtarget", "mothtorch", "mothspinner"]) {
        "moth"
    } else if any(&["accioring", "accioswitch", "pullplatformdock"]) {
        "accio"
    } else if any(&["raiseactors", "platformd", "reparo_leviosa", "floatingplatform", "leviosa_statue"]) {
        "levioso"
    } else if c.starts_with("bp_puzzlecube") {
        "cube"
    } else if c.starts_with("bp_rune") || any(&["bridgestage", "footsteppuzzle", "pathpuzzle"]) {
        "rune"
    } else if any(&["lever", "elevatorswitch", "magicswitch", "switchgrid", "pressureplate", "pillar_puzzle", "stackkey", "merlinblocks", "barrelpuzzle", "puzzlestone"]) && c.starts_with("bp_") {
        "switch"
    } else {
        return None;
    })
}

/// NPC schedules / ambient life (docs/design/npc-schedules.md, ambient-life.md): actors written
/// to `markers` instead of `objects`. Stations are HL's NPC activity points (`BP_Station*`,
/// `*Station_C`: 6,772 `StationComponent`s in 528 maps); the rest are ambient-life spawners.
/// Owl stations / perches stay objects (their owl meshes are drawn by the objects layer).
pub fn marker_kind(cls: &str) -> Option<&'static str> {
    let c = cls.to_ascii_lowercase();
    Some(if c.contains("ghostspawner") {
        "ghost_spawner"
    } else if c.contains("mealmanager") {
        "meal"
    } else if c == "bp_worldeventlocator_c" {
        // HL's world-event spawn points (docs/design/polish-ledger.md "World life"): which events may run here
        // (`LocationDescriptors`), stream distances and the sockets the event's actors attach to.
        "we_locator"
    } else if c.contains("station") && !c.contains("fasttravel") && !c.contains("knowledge") && !c.contains("trainstation") && !c.contains("owl") && c.starts_with("bp_") {
        "station"
    } else {
        return None;
    })
}

/// Participants of a station class (`..._2P_..`, `Stand4PStation`): the digit before `p`.
fn marker_slots(cls: &str) -> u32 {
    let b = cls.to_ascii_lowercase().into_bytes();
    (1..b.len())
        .filter(|&i| b[i] == b'p' && b[i - 1].is_ascii_digit() && (i < 2 || !b[i - 2].is_ascii_digit()) && b.get(i + 1).is_none_or(|n| !n.is_ascii_lowercase() || *n == b's'))
        .map(|i| (b[i - 1] - b'0') as u32)
        .find(|n| (1..=8).contains(n))
        .unwrap_or(1)
}

/// Spell ↔ world interactions (docs/design/spell-world-interactions.md): HL's spell-reactive
/// actors, all built on `ObjectStateComponent` (+ its `MaterialPropertyData`), grouped by what a
/// spell does to them. Matched on HL's own class names, counted world-wide by `openhl assets
/// census` (webs 309, vines/briars 193, egg sacs 279, breakables 5,032, explosive barrels 140,
/// puddles 74, spell cubes 43).
pub fn react_family(cls: &str, has_object_state: bool) -> Option<&'static str> {
    let c = cls.to_ascii_lowercase();
    let any = |ks: &[&str]| ks.iter().any(|k| c.contains(k));
    Some(if c.starts_with("bp_puddle") || c.contains("dynamicpuddle") {
        // No ObjectStateComponent: a water plane Glacius freezes (HL `Water` property type).
        "puddle"
    } else if !has_object_state {
        return None;
    } else if any(&["spiderweb", "cobweb", "treeweb", "burnablevines", "breakablebriar", "breakableroots", "eggsack", "hangingspidersack", "spidereggs", "spidereggpile"]) {
        "burnable"
    } else if c.contains("explosivebarrel") || c.contains("explosivecolumn") {
        "explosive"
    } else if c.starts_with("bp_puzzlecube_") {
        "spellcube"
    } else if c.starts_with("bp_opp_") {
        // Oppugno / Levioso / Accio / Depulso throwables (rocks, crates, barrels, sacks, anvils,
        // urns): `bCanBecomeMovable`, damagable, burn by their MPD.
        "throwable"
    } else if any(&["breakable", "destructible", "destructable"])
        // Bandit-camp / cairn / goblin-crate props (`BP_Int_BCProps_CloseCrate_*`, `_Jug_`, `_Pot_`, `_Bucket_`,
        // `_WoodPile_`, `BP_Int_Cairn_Vessel_*`, `BP_Int_GoblinCrates_*`, ...): children of `BP_Breakable_Persistent`
        // with an `ObjectStateComponent` carrying their own `DeathFX2` (~9,000 placements; the census counted them
        // as `BP_Int_*`). Same family as barrels and Cavern jugs; the event relays / interact markers have no state.
        || (c.starts_with("bp_int_") && !any(&["eventrelay", "bp_int_interact", "pensieve", "campshelf"]))
    {
        "breakable"
    } else {
        return None;
    })
}

fn vfx_family(sys: &str) -> &'static str {
    let n = sys.rsplit('/').next().unwrap_or(sys).to_lowercase();
    if n.contains("candle") {
        "candle"
    } else if ["fire", "torch", "brazier", "campfire", "flame"].iter().any(|k| n.contains(k)) {
        "fire"
    } else if ["smoke", "steam", "chimney"].iter().any(|k| n.contains(k)) {
        "smoke"
    } else if n.contains("dust") || n.contains("mote") {
        "dust"
    } else if ["twinkle", "sparkle", "glint"].iter().any(|k| n.contains(k)) {
        "sparkle"
    } else {
        "other"
    }
}

/// Values as CUE4Parse's JSON shows them, simplified (hlconv `Simplify`).
fn simplify(p: &Provider, owner: &Object, v: &Value, depth: u32) -> Option<J> {
    Some(match v {
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::UInt(u) => json!(u),
        Value::Float(f) => json!(sh(*f)),
        Value::Double(d) => json!(d),
        Value::Byte(b) => json!(b),
        Value::Name(n) | Value::Str(n) | Value::Text(n) => {
            if n.len() > 200 {
                return None;
            }
            json!(n)
        }
        Value::Guid(g) => json!(guid_str(g)),
        Value::Object(i) => {
            let r = owner.resolve(p, *i);
            if r == ObjRef::Null {
                return None;
            }
            let path = p.obj_package_path(r).unwrap_or_default();
            json!(format!("{path}:{}", p.obj_name(r).unwrap_or_default()))
        }
        Value::SoftObject { path, sub } => {
            let pkg = path.split('.').next().unwrap_or(path);
            let name = path.rsplit('.').next().unwrap_or(path);
            json!(format!("{pkg}:{}", if sub.is_empty() { name } else { sub }))
        }
        Value::Vector(a) => json!({"X": sh(a[0]), "Y": sh(a[1]), "Z": sh(a[2])}),
        Value::Rotator(a) => json!({"Pitch": sh(a[0]), "Yaw": sh(a[1]), "Roll": sh(a[2])}),
        Value::Vector2D(a) => json!({"X": sh(a[0]), "Y": sh(a[1])}),
        Value::LinearColor(a) => json!({"R": sh(a[0]), "G": sh(a[1]), "B": sh(a[2]), "A": sh(a[3])}),
        Value::Color(c) => json!({"B": c[2], "G": c[1], "R": c[0], "A": c[3]}),
        Value::Struct { props, .. } if depth < 2 && props.0.len() <= 12 => {
            let mut m = Map::new();
            for pr in &props.0 {
                if let Some(x) = simplify(p, owner, &pr.value, depth + 1) {
                    m.insert(pr.name.clone(), x);
                }
            }
            if m.is_empty() {
                return None;
            }
            J::Object(m)
        }
        // Maps as CUE4Parse writes them: [{Key, Value}], scalar keys as strings.
        Value::Map(m) if depth < 2 && m.len() <= 16 => {
            let l: Vec<J> = m
                .iter()
                .map(|(k, v)| {
                    let key = match simplify(p, owner, k, depth + 1) {
                        Some(J::String(s)) => J::String(s),
                        Some(J::Number(n)) => J::String(n.to_string().trim_end_matches(".0").to_owned()),
                        Some(J::Bool(b)) => J::String(b.to_string()),
                        Some(x) => x,
                        None => J::Null,
                    };
                    json!({"Key": key, "Value": simplify(p, owner, v, depth + 1)})
                })
                .collect();
            if l.is_empty() {
                return None;
            }
            J::Array(l)
        }
        Value::Array(a) if depth < 2 && a.len() <= 16 => {
            let l: Vec<J> = a.iter().map(|x| simplify(p, owner, x, depth + 1).unwrap_or(J::Null)).collect();
            if l.is_empty() || l.iter().all(J::is_null) {
                return None;
            }
            J::Array(l)
        }
        _ => return None,
    })
}

/// f32 → f64 through its shortest decimal form (as the JSON hlconv reads).
fn sh(x: f32) -> f64 {
    format!("{x}").parse().unwrap_or(x as f64)
}

fn guid_str(g: &[u8; 16]) -> String {
    // FGuid = 4 × u32 (A, B, C, D), printed as CUE4Parse does: 4 groups of 8 hex digits.
    (0..4).map(|i| format!("{:08X}", u32::from_le_bytes([g[i * 4], g[i * 4 + 1], g[i * 4 + 2], g[i * 4 + 3]]))).collect::<Vec<_>>().join("-")
}

struct Ctx<'a, 'p> {
    p: &'p Provider,
    g: &'a mut Gatherer<'p>,
    origin: D3,
    level_index: &'a LevelIndex,
    /// Material object → its pool file name (per-package key).
    name_mat: &'a dyn Fn(ObjRef) -> Option<String>,
    out: Objects,
    curves: Map<String, J>,
    /// `PhysicalResponseConfig` assets by package path (`phys_responses` in objects.json).
    phys: Map<String, J>,
    vfx_systems: BTreeMap<String, &'static str>,
    sockets: HashMap<String, HashMap<String, Xf>>,
    mesh_set: HashSet<String>,
    mat_set: HashSet<ObjRef>,
    tex_set: HashSet<ObjRef>,
    /// `markers` (stations and ambient-life spawners; see [`marker_kind`]).
    markers: Vec<J>,
}

impl Ctx<'_, '_> {
    fn chain(&mut self, r: ObjRef) -> Vec<Arc<Object>> {
        self.g.chain(r)
    }
    fn get(&mut self, r: ObjRef, name: &str) -> Option<(Arc<Object>, Value)> {
        self.chain(r).into_iter().find_map(|o| o.props.get(name).cloned().map(|v| (o.clone(), v)))
    }
    fn obj_prop(&mut self, r: ObjRef, name: &str) -> Option<ObjRef> {
        self.g.prop_obj(r, name).filter(|x| *x != ObjRef::Null)
    }
    fn bool_or(&mut self, r: ObjRef, name: &str, d: bool) -> bool {
        self.g.prop_bool(r, name).unwrap_or(d)
    }
    fn f32_or(&mut self, r: ObjRef, name: &str, d: f32) -> f32 {
        self.g.prop_f32(r, name).unwrap_or(d)
    }
    fn name_of(&self, r: ObjRef) -> Option<String> {
        self.p.obj_name(r)
    }
    fn path_of(&self, r: ObjRef) -> Option<String> {
        self.p.obj_package_path(r)
    }
    fn mat_name(&self, r: ObjRef) -> Option<String> {
        (self.name_mat)(r).or_else(|| self.p.obj_name(r))
    }
    fn add_mat(&mut self, r: ObjRef) {
        if matches!(r, ObjRef::Export { .. }) {
            self.mat_set.insert(r);
        }
    }

    /// Archetype-merged simple properties (CDO first, the instance last).
    fn merged_simple(&mut self, r: ObjRef) -> Map<String, J> {
        let mut out = Map::new();
        let chain = self.chain(r);
        for o in chain.iter().rev() {
            for pr in &o.props.0 {
                if matches!(pr.name.as_str(), "UCSModifiedProperties" | "BlueprintCreatedComponents" | "UberGraphFrame" | "RootComponent" | "InstanceComponents") {
                    continue;
                }
                if let Some(s) = simplify(self.p, o, &pr.value, 0) {
                    out.insert(pr.name.clone(), s);
                }
            }
        }
        out
    }

    fn rel_xf(&mut self, c: ObjRef) -> Xf {
        let loc = self.g.prop(c, "RelativeLocation", |_, v| v.as_vector());
        let rot = self.g.prop(c, "RelativeRotation", |_, v| v.as_rotator()).or_else(|| self.g.native_rotation(c));
        let scl = self.g.prop(c, "RelativeScale3D", |_, v| v.as_vector());
        Xf::from_parts(loc, rot, scl)
    }

    /// hlconv `ObjComponentXf`: the level transform with static-mesh sockets honoured.
    fn comp_xf(&mut self, c: ObjRef, depth: u32) -> Xf {
        let rel = self.rel_xf(c);
        if depth >= 32 {
            return rel;
        }
        let Some(parent) = self.obj_prop(c, "AttachParent").filter(|x| matches!(x, ObjRef::Export { .. }) && *x != c) else { return rel };
        if self.g.obj(parent).is_none() {
            return rel;
        }
        let mut pw = self.comp_xf(parent, depth + 1);
        if let Some(sock) = self.g.prop(c, "AttachSocketName", |_, v| v.as_name().map(str::to_owned)).filter(|s| s != "None")
            && let Some(sx) = self.socket_xf(parent, &sock)
        {
            pw = Xf::compose(sx, pw);
        }
        let (al, ar, asc) = (self.bool_or(c, "bAbsoluteLocation", false), self.bool_or(c, "bAbsoluteRotation", false), self.bool_or(c, "bAbsoluteScale", false));
        let mut out = Xf::compose(rel, pw);
        if al || ar || asc {
            out = Xf { t: if al { rel.t } else { out.t }, r: if ar { rel.r } else { out.r }, s: if asc { rel.s } else { out.s } };
        }
        out
    }

    fn socket_xf(&mut self, parent: ObjRef, socket: &str) -> Option<Xf> {
        if self.g.export_type(parent) != "StaticMeshComponent" {
            return None;
        }
        let mesh = self.obj_prop(parent, "StaticMesh")?;
        let path = self.path_of(mesh)?;
        if !self.sockets.contains_key(&path) {
            let mut map = HashMap::new();
            if let Some(mo) = self.g.obj(mesh) {
                for v in mo.props.array("Sockets").unwrap_or(&[]) {
                    let Some(i) = v.as_object() else { continue };
                    let sr = mo.resolve(self.p, i);
                    let Some(so) = self.g.obj(sr) else { continue };
                    let Some(n) = so.props.name("SocketName") else { continue };
                    let x = Xf::from_parts(so.props.vector("RelativeLocation"), so.props.get("RelativeRotation").and_then(Value::as_rotator), so.props.vector("RelativeScale"));
                    map.insert(n.to_lowercase(), x);
                }
            }
            self.sockets.insert(path.clone(), map);
        }
        self.sockets[&path].get(&socket.to_lowercase()).copied()
    }

    fn glt(&self, w: &Xf) -> [f64; 10] {
        let t = gl::pos(w.t.sub(self.origin));
        let q = gl::rot(w.r);
        let s = gl::dir(w.s);
        [gl::r(t.x, 4), gl::r(t.y, 4), gl::r(t.z, 4), gl::r(q.x, 6), gl::r(q.y, 6), gl::r(q.z, 6), gl::r(q.w, 6), gl::r(s.x, 5), gl::r(s.y, 5), gl::r(s.z, 5)]
    }

    /// A CurveFloat → its key in the curves table (keys copied once).
    fn curve_ref(&mut self, r: Option<ObjRef>) -> J {
        let Some(r) = r.filter(|r| *r != ObjRef::Null) else { return J::Null };
        let Some(name) = self.name_of(r) else { return J::Null };
        let key = match self.path_of(r) {
            Some(pkg) if pkg.rsplit('/').next().is_some_and(|l| l.eq_ignore_ascii_case(&name)) => format!("{pkg}.{name}"),
            Some(pkg) => {
                // Blueprint sub-object: Package.Outer:Name (UE path name).
                let outer = match r {
                    ObjRef::Export { pkg: id, index } => self.p.header(id).ok().and_then(|h| self.p.obj_name(self.p.resolve(&h, h.exports[index as usize].outer))),
                    _ => None,
                };
                match outer {
                    Some(o) if !pkg.ends_with(&format!("/{o}")) => format!("{pkg}.{o}:{name}"),
                    _ => format!("{pkg}.{name}"),
                }
            }
            None => return J::Null,
        };
        if self.curves.contains_key(&key) {
            return json!(key);
        }
        let Some(o) = self.g.obj(r) else { return J::Null };
        let keys: Vec<J> = o
            .props
            .strukt("FloatCurve")
            .and_then(|c| c.array("Keys"))
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_struct)
            .map(|k| {
                let f = |n: &str| k.f32(n).map_or(0.0, sh);
                let interp = k.name("InterpMode").unwrap_or("RCIM_Cubic");
                let interp = interp.rsplit("::").next().unwrap_or(interp).replace("RCIM_", "").to_lowercase();
                json!([f("Time"), f("Value"), f("ArriveTangent"), f("LeaveTangent"), interp])
            })
            .collect();
        self.curves.insert(key.clone(), json!({"keys": keys}));
        json!(key)
    }

    /// A `PhysicalResponseConfig` (`DA_PhysResponse_*`) → its key in the `phys_responses` table:
    /// the response curves (rotation deg / translation cm, plus the per-axis additive vector
    /// curves), the axis locks, `DistanceFalloff` (cm), the random ranges and the mass curves
    /// read at mass 0 (no per-piece mass is serialised).
    fn phys_response(&mut self, r: Option<ObjRef>) -> J {
        let Some(r) = r.filter(|r| *r != ObjRef::Null) else { return J::Null };
        let Some(key) = self.path_of(r) else { return J::Null };
        if self.phys.contains_key(&key) {
            return json!(key);
        }
        let Some(o) = self.g.obj(r) else { return J::Null };
        let keys_of = |c: Option<&Properties>| -> Option<J> {
            let ks: Vec<J> = c?
                .array("Keys")?
                .iter()
                .filter_map(Value::as_struct)
                .map(|k| {
                    let f = |n: &str| k.f32(n).map_or(0.0, sh);
                    let interp = k.name("InterpMode").unwrap_or("RCIM_Cubic");
                    let interp = interp.rsplit("::").next().unwrap_or(interp).replace("RCIM_", "").to_lowercase();
                    json!([f("Time"), f("Value"), f("ArriveTangent"), f("LeaveTangent"), interp])
                })
                .collect();
            (!ks.is_empty()).then(|| json!(ks))
        };
        let rich = |n: &str| keys_of(o.props.strukt(n).and_then(|s| s.strukt("EditorCurveData")));
        let vector = |n: &str| -> J {
            let Some(s) = o.props.strukt(n) else { return J::Null };
            let axes: Vec<J> = (0..3).map(|i| keys_of(s.get_indexed("VectorCurves", i).and_then(Value::as_struct)).unwrap_or(J::Null)).collect();
            if axes.iter().all(J::is_null) { J::Null } else { json!(axes) }
        };
        let at0 = |n: &str, d: f64| -> f64 {
            o.props.strukt(n).and_then(|s| s.strukt("EditorCurveData")).and_then(|s| s.array("Keys")).and_then(|a| a.first()).and_then(Value::as_struct).and_then(|k| k.f32("Value")).map_or(d, sh)
        };
        let v2 = |n: &str, d: [f64; 2]| match o.props.get(n) {
            Some(Value::Vector2D(a)) => [sh(a[0]), sh(a[1])],
            _ => d,
        };
        let mut locks = vec![];
        for l in ["XRotationPositive", "XRotationNegative", "YRotationPositive", "YRotationNegative", "ZRotationPositive", "ZRotationNegative", "XTranslation", "YTranslation", "ZTranslationUp", "ZTranslationDown"] {
            if o.props.bool(&format!("bLock{l}")) == Some(true) {
                locks.push(json!(l));
            }
        }
        let d = json!({
            "rotation": rich("RotationCurve"),
            "translation": rich("TranslationCurve"),
            "add_rotation": vector("AdditiveRotationCurve"),
            "add_translation": vector("AdditiveTranslationCurve"),
            "falloff": rich("DistanceFalloff"),
            "locks": locks,
            "random_rotation": o.props.rotator("RandomRotationRange").map(|a| a.map(sh)),
            "random_magnitude": v2("RandomMagnitudeFactor", [1.0, 1.0]),
            "random_time": v2("RandomTimeFactor", [1.0, 1.0]),
            "magnitude_at_mass0": at0("MagnitudeFromMass", 1.0),
            "time_at_mass0": at0("TimeFactorFromMass", 1.0),
        });
        self.phys.insert(key.clone(), d);
        json!(key)
    }

    fn describe_mid(&mut self, mid: ObjRef) -> J {
        let Some(o) = self.g.obj(mid) else { return J::Null };
        let parent = o.props.object("Parent").map(|i| o.resolve(self.p, i)).filter(|r| *r != ObjRef::Null);
        if let Some(pr) = parent {
            self.add_mat(pr);
        }
        let pname = |pv: &Properties| pv.strukt("ParameterInfo").and_then(|i| i.name("Name")).unwrap_or("?").to_owned();
        let mut scalars = Map::new();
        for v in o.props.array("ScalarParameterValues").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            scalars.insert(pname(v), v.f32("ParameterValue").map_or(J::Null, |x| json!(sh(x))));
        }
        let mut vectors = Map::new();
        for v in o.props.array("VectorParameterValues").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let c = v.get("ParameterValue").and_then(Value::as_linear_color).unwrap_or([0.0; 4]);
            vectors.insert(pname(v), json!(c.map(sh)));
        }
        let mut textures = Map::new();
        for v in o.props.array("TextureParameterValues").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let Some(t) = v.object("ParameterValue").map(|i| o.resolve(self.p, i)).filter(|r| *r != ObjRef::Null) else { continue };
            let Some(n) = self.name_of(t) else { continue };
            textures.insert(pname(v), json!(n));
            if matches!(t, ObjRef::Export { .. }) {
                self.tex_set.insert(t);
            }
        }
        json!({"parent": parent.and_then(|r| self.mat_name(r)), "scalars": scalars, "vectors": vectors, "textures": textures})
    }
}

/// Gathers the objects of `umaps` (already placed through `g`'s streamer hints).
pub fn export<'p>(g: &mut Gatherer<'p>, umaps: &[String], origin: D3, level_index: &LevelIndex, name_mat: &dyn Fn(ObjRef) -> Option<String>) -> Objects {
    let p: &'p Provider = g.p;
    let mut cx = Ctx {
        p,
        g,
        origin,
        level_index,
        name_mat,
        out: Objects::default(),
        curves: Map::new(),
        phys: Map::new(),
        vfx_systems: BTreeMap::new(),
        sockets: HashMap::new(),
        mesh_set: HashSet::new(),
        mat_set: HashSet::new(),
        tex_set: HashSet::new(),
        markers: vec![],
    };
    let mut recs = vec![];
    let mut sources = vec![];
    for u in umaps {
        let Ok(h) = p.header_by_path(u) else { continue };
        sources.push(format!("{}.umap", h.path));
        let placement = cx.g.resolve_placement(&h.path, 0);
        gather(&mut cx, &h, placement, &mut recs);
    }
    let vfx = describe_vfx(&mut cx);
    let objects: Vec<J> = recs.iter().map(|r| write_object(&cx, r)).collect();
    for r in &recs {
        *cx.out.families.entry(r.family.to_owned()).or_default() += 1;
    }
    cx.out.mesh_paths = { let mut v: Vec<String> = cx.mesh_set.iter().cloned().collect(); v.sort(); v };
    cx.out.materials = cx.mat_set.iter().copied().collect();
    cx.out.textures = cx.tex_set.iter().copied().collect();
    cx.out.skeletal.sort();
    cx.out.skeletal.dedup();
    cx.out.anims.sort();
    cx.out.anims.dedup();
    cx.out.json = json!({
        "format": 1,
        "origin_ue_cm": gl::arr(origin, 3),
        "asset_root": "../../..",
        "sources": sources,
        "curves": cx.curves,
        "phys_responses": cx.phys,
        "vfx": vfx,
        "objects": objects,
        "markers": std::mem::take(&mut cx.markers),
        "direct": true,
    });
    cx.out
}

/// The `"door"`-family object nearest a world's local origin, from an already-written
/// `objects.json` (docs/design/dungeons.md "Next" — a separate world has no handcrafted exit
/// placement yet, so this stands in for one). `t`'s first three floats are the object's root
/// translation, already in that world's own local Bevy-space frame — the same convention
/// `client::objects::data::tf`/`world::parse_tf` read it with — so the caller needs no further
/// conversion. Pure disk read, callable from both the client (its exit marker) and the server
/// (`DungeonEnterRequest`'s "take me out" reach check): both land on the identical point because
/// both read the identical cached file, the same way `DungeonEntrances` data already does.
pub fn nearest_door(path: &std::path::Path) -> Option<[f32; 3]> {
    let bytes = std::fs::read(path).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    v.get("objects")?
        .as_array()?
        .iter()
        .filter(|o| o.get("family").and_then(|f| f.as_str()) == Some("door"))
        .filter_map(|o| {
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i)?.as_f64().map(|x| x as f32);
            Some([f(0)?, f(1)?, f(2)?])
        })
        .min_by(|a, b| {
            let d2 = |p: &[f32; 3]| p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
            d2(a).total_cmp(&d2(b))
        })
}

fn gather(cx: &mut Ctx, h: &Arc<PackageHeader>, placement: Xf, recs: &mut Vec<Rec>) {
    let p = cx.p;
    let level_name = h.path.rsplit('/').next().unwrap_or(&h.path).to_owned();
    let class_of = |i: usize| p.class_name(h, i);
    let is_level = |r: ObjRef| matches!(r, ObjRef::Export { index, .. } if class_of(index as usize) == "Level");
    let mut actors = vec![];
    let mut by_actor: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..h.exports.len() {
        let e = &h.exports[i];
        if e.is_template() || e.data_offset == u64::MAX {
            continue;
        }
        let outer = p.resolve(h, e.outer);
        if is_level(outer) {
            actors.push(i);
            continue;
        }
        let ObjRef::Export { index: oi, .. } = outer else { continue };
        if is_level(p.resolve(h, h.exports[oi as usize].outer)) {
            by_actor.entry(oi as usize).or_default().push(i);
        }
    }
    for a in actors {
        let comps = by_actor.remove(&a).unwrap_or_default();
        let cls = class_of(a);
        // NPC schedules / ambient life (docs/design/npc-schedules.md): stations, ghost spawners,
        // owl perches and meal managers are written as bare markers (class + root transform), in
        // their own `markers` list the client never draws; the server places NPCs on them.
        if let Some(kind) = marker_kind(&cls) {
            let ar = ObjRef::Export { pkg: h.id, index: a as u32 };
            let root = cx.obj_prop(ar, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }));
            let xf = match root {
                Some(rr) if cx.g.obj(rr).is_some() => Xf::compose(cx.comp_xf(rr, 0), placement),
                _ => placement,
            };
            let mut m = json!({"id": format!("{level_name}:{}", h.exports[a].name), "class": cls, "kind": kind, "slots": marker_slots(&cls), "t": cx.glt(&xf)});
            if kind == "we_locator" {
                let names = |cx: &mut Ctx, r: ObjRef, prop: &str| -> Vec<String> {
                    match cx.get(r, prop) {
                        Some((_, Value::Names(n))) => n,
                        _ => vec![],
                    }
                };
                m["descriptors"] = json!(names(cx, ar, "LocationDescriptors"));
                m["stream_in_cm"] = json!(cx.f32_or(ar, "StreamInDistance", 0.0));
                m["stream_out_cm"] = json!(cx.f32_or(ar, "StreamOutDistance", 0.0));
                let mut sockets = vec![];
                for &c in &comps {
                    if class_of(c) != "WorldEventSocketComponent" {
                        continue;
                    }
                    let cr = ObjRef::Export { pkg: h.id, index: c as u32 };
                    let sx = Xf::compose(cx.comp_xf(cr, 0), placement);
                    sockets.push(json!({"tags": names(cx, cr, "SocketDescriptors"), "t": cx.glt(&sx)}));
                }
                m["sockets"] = json!(sockets);
            }
            cx.markers.push(m);
            continue;
        }
        let types: HashSet<String> = comps.iter().map(|&c| class_of(c)).collect();
        let Some(fam) = family(&cls, &types) else { continue };
        let ar = ObjRef::Export { pkg: h.id, index: a as u32 };
        let actor_name = h.exports[a].name.clone();
        let root = cx.obj_prop(ar, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }));
        let root_xf = match root {
            Some(rr) if cx.g.obj(rr).is_some() => Xf::compose(cx.comp_xf(rr, 0), placement),
            _ => placement,
        };
        let mut rec = Rec {
            id: format!("{level_name}:{actor_name}"),
            class: cls.clone(),
            family: fam,
            actor: ar,
            root: root_xf,
            parts: vec![],
            params: Map::new(),
            moving: HashSet::new(),
        };
        for &c in &comps {
            add_component(cx, &mut rec, h, c, placement, &level_name, &actor_name);
        }
        behaviour(cx, &mut rec, h, &comps);
        if rec.parts.is_empty() && rec.params.is_empty() {
            continue;
        }
        recs.push(rec);
    }
}

/// HL's suits of armour (`BP_HW_Armor_Kit_C`): the construction script poses the skeletal mesh
/// with the animation its `ArmorPoseMap` (`E_ArmorPose` → `STR_ArmorAnimation`) gives the
/// instance's `ArmorPose`; without it the armour stands in its bind (T) pose. The struct's `Pose`
/// (e.g. `ARM_STN_HndDwn_Idle_Pose_anm`) is used, else its first idle, else any animation.
fn armour_pose(cx: &mut Ctx, actor: ObjRef) -> Option<String> {
    let p = cx.p;
    let pose = cx.g.prop(actor, "ArmorPose", |_, v| v.as_name().map(str::to_owned))?;
    let anim = cx.g.prop(actor, "ArmorPoseMap", |o, v| {
        let Value::Map(m) = v else { return None };
        let s = m.iter().find(|(k, _)| k.as_name() == Some(pose.as_str()))?.1.as_struct()?;
        let objs: Vec<(String, ObjRef)> = s
            .0
            .iter()
            .filter_map(|pr| {
                // `Pose` is one animation, `Idles` / `Attention` / `Reaction` arrays of them.
                let first = pr.value.as_object().or_else(|| pr.value.as_array().and_then(|a| a.iter().find_map(Value::as_object)))?;
                Some((pr.name.to_ascii_lowercase(), o.resolve(p, first)))
            })
            .filter(|(_, r)| *r != ObjRef::Null)
            .collect();
        ["pose", "idle"]
            .iter()
            .find_map(|w| objs.iter().find(|(n, _)| n.contains(w)))
            .or(objs.first())
            .map(|(_, r)| *r)
    })?;
    cx.path_of(anim)
}

/// HL's looping ambient clips for props its Blueprints animate through an AnimBP (so the actor has
/// no `AnimToPlay`): docs/design/castle-magic.md. The clip names come from the AnimBP's own
/// sequence references (`ABP_Sanc_FreeStandingClock_Dwiz`, `ABP_Sanc_TableTopGameWizardingChess`).
pub fn ambient_clip(cls: &str) -> Option<&'static str> {
    Some(match cls {
        "BP_HW_FreeStandingClock_Dwiz_C" => "/Game/Animation/Environment/Sanctuary/StandingClocks/StandingClock_Dwiz_PendulumLoop_anm",
        "BP_HW_FreeStandingClock_Hbgst_C" => "/Game/Animation/Environment/Sanctuary/StandingClocks/StandingClock_Hbgst_WorkingLoop_anm",
        "BP_Sanc_TableTopGameWizardingChess_01A_C" => "/Game/Animation/Environment/Sanctuary/TableGames/WizardChess_Play01_anm",
        // Hogsmeade shop-window toys whose AnimBPs (`ABP_NifflerTightropeToy`,
        // `ABP_Cotton_Candy_Stick_Window`) hold only these clips: they play in turn ([`ambient_cycle`]).
        "BP_NifflerToy_C" => "/Game/Animation/Props/NifflerTightrope/Niffler_Tightrope_A_anm",
        "BP_CottonCandyStick_C" => "/Game/Animation/Props/CottonCandyStickWindow/CottonCandy_Window_A_anm",
        _ => return None,
    })
}

/// The clips after the first that an ambient toy plays in turn (`params.cycle.clips`).
pub fn ambient_cycle(cls: &str) -> &'static [&'static str] {
    match cls {
        "BP_NifflerToy_C" => &[
            "/Game/Animation/Props/NifflerTightrope/Niffler_Tightrope_B_anm",
            "/Game/Animation/Props/NifflerTightrope/Niffler_Tightrope_C_anm",
            "/Game/Animation/Props/NifflerTightrope/Niffler_Tightrope_D_anm",
        ],
        "BP_CottonCandyStick_C" => &["/Game/Animation/Props/CottonCandyStickWindow/CottonCandy_Window_B_anm", "/Game/Animation/Props/CottonCandyStickWindow/CottonCandy_Window_C_anm"],
        _ => &[],
    }
}

/// The armour's idle-break clips for its pose (`ArmorPoseMap[pose].Idles`): fidgets and brushes
/// that start and end in the pose. The sleep slouches are left out (they end slumped).
fn armour_idles(cx: &mut Ctx, actor: ObjRef) -> Vec<String> {
    let p = cx.p;
    let Some(pose) = cx.g.prop(actor, "ArmorPose", |_, v| v.as_name().map(str::to_owned)) else { return vec![] };
    let paths: Vec<ObjRef> = cx
        .g
        .prop(actor, "ArmorPoseMap", |o, v| {
            let Value::Map(m) = v else { return None };
            let s = m.iter().find(|(k, _)| k.as_name() == Some(pose.as_str()))?.1.as_struct()?;
            let mut out = vec![];
            for pr in s.0.iter().filter(|pr| pr.name.to_ascii_lowercase().starts_with("idles")) {
                for i in pr.value.as_array().unwrap_or(&[]).iter().filter_map(Value::as_object) {
                    out.push(o.resolve(p, i));
                }
            }
            Some(out)
        })
        .unwrap_or_default();
    let mut out: Vec<String> = vec![];
    for r in paths.into_iter().filter(|r| *r != ObjRef::Null) {
        let Some(path) = cx.path_of(r) else { continue };
        let l = path.to_ascii_lowercase();
        if (l.contains("figit") || l.contains("fidget") || l.contains("brush")) && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

fn add_component(cx: &mut Ctx, rec: &mut Rec, h: &Arc<PackageHeader>, c: usize, placement: Xf, level_name: &str, actor_name: &str) {
    let p = cx.p;
    let ty = p.class_name(h, c);
    let is_static = ty == "StaticMeshComponent";
    let is_skel = ty.starts_with("SkeletalMeshComponent");
    let interesting = is_static
        || is_skel
        || matches!(
            ty.as_str(),
            "PointLightComponent" | "SpotLightComponent" | "NiagaraComponent" | "ParticleSystemComponent" | "MaterialBillboardComponent" | "SceneComponent" | "AnimatedLightComponent" | "RotatingMovementComponent" | "TimelineComponent" | "PadlockComponent" | "LootDropComponent" | "PhysicalResponseComponent" | "AkComponent"
        );
    if !interesting {
        return;
    }
    let r = ObjRef::Export { pkg: h.id, index: c as u32 };
    let name = h.exports[c].name.clone();
    let world = Xf::compose(cx.comp_xf(r, 0), placement);
    let visible = cx.bool_or(r, "bVisible", true) && !cx.bool_or(r, "bHiddenInGame", false);
    let parent = cx.obj_prop(r, "AttachParent").and_then(|x| cx.name_of(x));
    let socket = cx.g.prop(r, "AttachSocketName", |_, v| v.as_name().map(str::to_owned)).filter(|s| s != "None");
    let mut part = Part { name: name.clone(), ty: ty.clone(), r, parent, socket, world, visible, mesh: None, overrides: vec![], mids: vec![], collision: false, skeletal: None, anim: None, in_level: None };
    if is_static && rec.family == "banner" && name == "Banner" {
        banner_parts(cx, rec, &part);
        return;
    }
    if is_static {
        let Some(mesh) = cx.obj_prop(r, "StaticMesh").and_then(|m| cx.path_of(m)) else { return };
        cx.mesh_set.insert(mesh.clone());
        part.mesh = Some(mesh);
        let ov: Vec<ObjRef> = match cx.get(r, "OverrideMaterials") {
            Some((o, Value::Array(a))) => a.iter().map(|v| v.as_object().map_or(ObjRef::Null, |i| o.resolve(p, i))).collect(),
            _ => vec![],
        };
        for m in &ov {
            if *m == ObjRef::Null {
                part.mids.push(None);
                part.overrides.push(None);
                continue;
            }
            if cx.g.export_type(*m) == "MaterialInstanceDynamic" {
                let d = cx.describe_mid(*m);
                part.overrides.push(d.get("parent").and_then(J::as_str).map(str::to_owned));
                part.mids.push(Some(d));
            } else {
                cx.add_mat(*m);
                part.overrides.push(cx.mat_name(*m));
                part.mids.push(None);
            }
        }
        part.collision = cx.g.component_blocks_pawn(r);
        let src = format!("{level_name}:{actor_name}.{name}");
        if let Some((_, t, _)) = cx.level_index.get(&src) {
            part.in_level = Some(*t);
        }
    } else if is_skel {
        let Some(sk) = cx.obj_prop(r, "SkeletalMesh").and_then(|m| cx.path_of(m)) else { return };
        let anim = armour_pose(cx, rec.actor)
            .or_else(|| ambient_clip(&rec.class).map(str::to_owned).filter(|a| p.package_id(a).is_some()))
            .or_else(|| {
                cx.g.prop(r, "AnimationData", |o, v| v.as_struct().and_then(|s| s.object("AnimToPlay")).map(|i| o.resolve(p, i)))
                    .filter(|x| *x != ObjRef::Null)
                    .and_then(|x| cx.path_of(x))
            })
            .or_else(|| {
                let conv = format!("{sk}_Anim");
                p.package_id(&conv).map(|_| conv)
            });
        if let Some(a) = &anim {
            cx.out.anims.push(a.clone());
        }
        cx.out.skeletal.push(sk.clone());
        // Its materials go through the pool (hlconv: skeletal slots → extra materials).
        if let Some(h2) = p.header_by_path(&sk).ok()
            && let Some(mi) = h2.main_export()
        {
            let skr = ObjRef::Export { pkg: h2.id, index: mi as u32 };
            for m in skeletal_materials(p, skr) {
                cx.add_mat(m);
            }
        }
        part.skeletal = Some(sk);
        part.anim = anim;
    }
    rec.parts.push(part);
}

/// `OPENHL_BANNERS=0`: the house banners are not exported (they drew nothing before 2026-10-16).
pub fn banners_enabled() -> bool {
    std::env::var("OPENHL_BANNERS").map_or(true, |v| v != "0")
}

/// `BP_Banner_C` (the Great Hall's house banners): its `Banner` component has no mesh in the level;
/// the Blueprint's `UpdateBanner` sets it to the leading house's (`HouseLeader` from the social
/// reactor) out of `houseToMeshA` when the instance's `useVariationA`, else `houseToMeshB`. One part
/// per house (`Banner_<House>`, the component's transform), all drawn by the object; the client
/// shows the one the server's House Cup leader picks.
fn banner_parts(cx: &mut Ctx, rec: &mut Rec, base: &Part) {
    let p = cx.p;
    let prop = if cx.bool_or(rec.actor, "useVariationA", false) { "houseToMeshA" } else { "houseToMeshB" };
    let meshes: Vec<(String, ObjRef)> = cx
        .g
        .prop(rec.actor, prop, |o, v| {
            let Value::Map(m) = v else { return None };
            Some(m.iter().filter_map(|(k, v)| Some((k.as_name()?.to_owned(), o.resolve(p, v.as_object()?)))).collect())
        })
        .unwrap_or_default();
    for (house, mr) in meshes {
        let Some(path) = cx.path_of(mr) else { continue };
        cx.mesh_set.insert(path.clone());
        let name = format!("Banner_{house}");
        rec.moving.insert(name.clone());
        rec.parts.push(Part {
            name,
            ty: base.ty.clone(),
            r: base.r,
            parent: base.parent.clone(),
            socket: base.socket.clone(),
            world: base.world,
            visible: base.visible,
            mesh: Some(path),
            overrides: vec![],
            mids: vec![],
            collision: false,
            skeletal: None,
            anim: None,
            in_level: None,
        });
    }
}

/// Material slots of a skeletal mesh. Cooked UE 4.27 serialises `Materials` natively, right after
/// the import bounds (`decode::skeletalmesh::decode_object`), not as a tagged property: reading
/// only the tagged array found none, so every skeletal prop of the objects layer (the Clock Tower's
/// giant clock and pendulum, gears, owls, chests, braziers...) drew with the neutral fallback
/// material — grey / white (docs/design/asset-gaps.md). The tagged array stays a fallback.
fn skeletal_materials(p: &Provider, r: ObjRef) -> Vec<ObjRef> {
    let Ok(o) = Object::load_ref(p, r) else { return vec![] };
    let native = || -> anyhow::Result<Vec<ObjRef>> {
        let mut rd = crate::reader::Reader::at(&o.bytes, o.native_pos);
        let (_g, _c) = (rd.u8()?, rd.u8()?);
        let (_origin, _extent, _radius) = (rd.vec3()?, rd.vec3()?, rd.f32()?);
        let n = rd.count(40)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let mi = rd.i32()?;
            crate::props::read_fname(&mut rd, &o.header.names)?;
            if rd.bool32()? {
                crate::props::read_fname(&mut rd, &o.header.names)?;
            }
            rd.skip(24)?;
            out.push(o.resolve(p, mi));
        }
        Ok(out)
    };
    let mut mats: Vec<ObjRef> = native().unwrap_or_default();
    if mats.is_empty() {
        mats = o.props.array("Materials").unwrap_or(&[]).iter().filter_map(|v| v.as_struct().and_then(|s| s.object("MaterialInterface")).map(|i| o.resolve(p, i))).collect();
    }
    mats.retain(|m| matches!(m, ObjRef::Export { .. }));
    mats
}

fn behaviour(cx: &mut Ctx, rec: &mut Rec, h: &Arc<PackageHeader>, comps: &[usize]) {
    let p = cx.p;
    let comp_of = |ty: &str| comps.iter().find(|&&c| p.class_name(h, c) == ty).map(|&c| ObjRef::Export { pkg: h.id, index: c as u32 });
    let a = rec.actor;
    let hl = cx.merged_simple(a);
    rec.params.insert("hl".into(), J::Object(hl));
    if rec.class == "BP_HW_Armor_Kit_C" {
        let idles = armour_idles(cx, a);
        if !idles.is_empty() {
            let names: Vec<String> = idles.iter().map(|x| sk_name(x)).collect();
            cx.out.anims.extend(idles);
            rec.params.insert("armor".into(), json!({"idles": names}));
        }
    }
    let cyc: Vec<String> = ambient_cycle(&rec.class).iter().filter(|a| p.package_id(a).is_some()).map(|a| a.to_string()).collect();
    if !cyc.is_empty() {
        let names: Vec<String> = cyc.iter().map(|x| sk_name(x)).collect();
        cx.out.anims.extend(cyc);
        rec.params.insert("cycle".into(), json!({"clips": names}));
    }
    // Timelines.
    let mut timelines = Map::new();
    for &c in comps {
        if p.class_name(h, c) != "TimelineComponent" {
            continue;
        }
        let r = ObjRef::Export { pkg: h.id, index: c as u32 };
        let Some((o, Value::Struct { props: tl, .. })) = cx.get(r, "TheTimeline") else { continue };
        let mut tracks = Map::new();
        for f in tl.array("InterpFloats").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let track = f.name("TrackName").map_or_else(|| format!("track{}", tracks.len()), str::to_owned);
            let cr = f.object("FloatCurve").map(|i| o.resolve(p, i));
            let k = cx.curve_ref(cr);
            tracks.insert(track, k);
        }
        timelines.insert(h.exports[c].name.clone(), json!({"length_s": tl.f32("Length").map_or(5.0, sh), "tracks": tracks}));
    }
    if !timelines.is_empty() {
        rec.params.insert("timelines".into(), J::Object(timelines.clone()));
    }
    if let Some(pad) = comp_of("PadlockComponent") {
        let m = cx.merged_simple(pad);
        let short = |v: Option<&J>| v.and_then(J::as_str).map(|s| s.rsplit("::").next().unwrap_or(s).to_owned());
        rec.params.insert(
            "lock".into(),
            json!({
                "difficulty": short(m.get("LockDifficulty")).unwrap_or_else(|| "Default".into()),
                "locked": m.get("Locked").and_then(J::as_bool).unwrap_or(false),
                "show_lock": m.get("ShowLock").and_then(J::as_bool).unwrap_or(true),
                "reverse": m.get("ReverseLock").and_then(J::as_bool).unwrap_or(false),
                "guid": m.get("Guid").cloned().unwrap_or(J::Null),
            }),
        );
    }
    let comp_name_prop = |cx: &mut Ctx, prop: &str| cx.obj_prop(a, prop).and_then(|r| cx.name_of(r));
    // Lumos (docs/design/spell-world-interactions.md "Lumos"): the pieces HL's light drives, with
    // their Blueprint numbers (cm / cm/s / s). Moths and Merlin glowbugs follow a lit wand; a moth
    // delivered to its picture frame dissolves it; glowbugs led into a crystal light it.
    let lumos = match rec.class.as_str() {
        "BP_Moth_C" => Some(json!({"role": "moth", "attract_cm": cx.g.prop_f32(a, "MaxDistanceCheck").unwrap_or(1500.0), "speed_cm_s": cx.g.prop_f32(a, "Interp Speed").unwrap_or(700.0), "min_light_s": cx.g.prop_f32(a, "MinDurationInLight").unwrap_or(2.0)})),
        "BP_MothPictureFrame_C" => Some(json!({"role": "frame"})),
        "BP_Sphinx_Puzzle_A_GlowBugs_C" => Some(json!({"role": "glowbugs", "retreat_delay_s": cx.g.prop_f32(a, "RetreatDelay").unwrap_or(20.0), "retreat_cm_s": cx.g.prop_f32(a, "RetreatSpeed").unwrap_or(400.0)})),
        "BP_Sphinx_Puzzle_A_Crystal_C" => Some(json!({"role": "crystal", "radius_cm": 200.0, "height_cm": 150.0})),
        _ => None,
    };
    if let Some(l) = lumos {
        rec.params.insert("lumos".into(), l);
    }
    if let Some(k) = puzzle_kind(&rec.class) {
        rec.params.insert("puzzle".into(), json!({"kind": k}));
    }
    if rec.family == "spell_door" {
        // What opens it and what each piece does (hinges by part name; offsets in glTF metres).
        // Depulso doors: the leaves swing HL's ±90° (`PositiveOpenValue` / `NegativeOpenValue`)
        // about their hinge components. Revelio ways: the statue / wall slabs sink into the floor,
        // the trick wall fades away, the sliding door's panels part.
        let vis_mesh = |x: &Part| x.visible && (x.mesh.is_some() || x.skeletal.is_some());
        let mut pieces = vec![];
        let trigger = if rec.class == "BP_DepulsoDoor_C" { "depulso" } else { puzzle_door(&rec.class).unwrap_or("revelio") };
        match rec.class.as_str() {
            "BP_DepulsoDoor_C" => {
                for (leaf, hinge, sign) in [("LeftDoor", "LeftHinge", 1.0), ("RightDoor", "RightHinge", -1.0)] {
                    if rec.parts.iter().any(|x| x.name == hinge) && rec.parts.iter().any(|x| x.name == leaf) {
                        pieces.push(json!({"part": leaf, "hinge": hinge, "yaw_deg": 90.0 * sign}));
                    }
                }
            }
            "BP_TrickWall_C" => {
                for x in rec.parts.iter().filter(|x| x.skeletal.is_some() && x.visible) {
                    pieces.push(json!({"part": x.name, "hide": true}));
                }
            }
            "BP_StatueHiddenDoor_C" => {
                for x in rec.parts.iter().filter(|x| vis_mesh(x) && x.mesh.as_deref().is_some_and(|m| m.contains("Statue"))) {
                    pieces.push(json!({"part": x.name, "offset": [0.0, -3.2, 0.0]}));
                }
            }
            "BP_Cairn_HiddenDoor_C" => {
                for x in rec.parts.iter().filter(|x| vis_mesh(x) && x.mesh.as_deref().is_some_and(|m| m.contains("Wall"))) {
                    pieces.push(json!({"part": x.name, "offset": [0.0, -4.0, 0.0]}));
                }
            }
            // Moth doors: the two leaves swing HL's `LeftDoorOpenAngle` / `RightDoorOpenAngle`.
            "BP_MothDoor2_C" | "BP_MothDoor_C" => {
                for (leaf, sign) in [("LeftDoor", 1.0), ("RightDoor", -1.0)] {
                    if rec.parts.iter().any(|x| x.name == leaf) {
                        pieces.push(json!({"part": leaf, "hinge": leaf, "yaw_deg": 100.0 * sign}));
                    }
                }
            }
            // Other puzzle doors (castle magic doors, jail doors, Cairn rune doors): every visible
            // piece sinks out of the way.
            c if puzzle_door(c).is_some() => {
                for x in rec.parts.iter().filter(|x| vis_mesh(x)) {
                    pieces.push(json!({"part": x.name, "offset": [0.0, -4.0, 0.0]}));
                }
            }
            _ => {
                // BP_HW_RevelioSlidingDoor: the two map panels slide apart along their own X.
                for (n, s) in [("SM_HW_Door_SlidingPannel_Map_Left", -1.2), ("SM_HW_Door_SlidingPannel_Map_Right", 1.2)] {
                    if rec.parts.iter().any(|x| x.name == n) {
                        pieces.push(json!({"part": n, "local_offset": [s, 0.0, 0.0]}));
                    }
                }
            }
        }
        for n in pieces.iter().filter_map(|p| p["part"].as_str()).map(str::to_owned).collect::<Vec<_>>() {
            rec.moving.insert(n);
        }
        rec.params.insert("spell_door".into(), json!({"trigger": trigger, "pieces": pieces}));
    }
    // HL's `PhysicalResponseComponent`: a pivot whose attached meshes play a curve-driven wobble
    // (`ObjectPhysicalResponseImpact`) when a spell lands near them. Not on chests / doors / gates
    // (their own behaviours drive those parts).
    if !matches!(rec.family, "chest" | "door" | "gate" | "staircase" | "clock") {
        let mut wobble = vec![];
        for &c in comps {
            if p.class_name(h, c) != "PhysicalResponseComponent" {
                continue;
            }
            let pr = ObjRef::Export { pkg: h.id, index: c as u32 };
            let pivot = h.exports[c].name.clone();
            let cfg = match cx.get(pr, "Responses") {
                Some((o, Value::Array(v))) => v.first().and_then(Value::as_object).map(|i| o.resolve(p, i)),
                _ => None,
            };
            let response = cx.phys_response(cfg);
            if response.is_null() {
                continue;
            }
            // The meshes attached (directly or through other parts) under this pivot.
            let parent_of: HashMap<&str, &str> = rec.parts.iter().filter_map(|x| x.parent.as_deref().map(|pp| (x.name.as_str(), pp))).collect();
            let under = |name: &str| {
                let mut cur = name;
                for _ in 0..16 {
                    match parent_of.get(cur) {
                        Some(&pp) if pp == pivot => return true,
                        Some(&pp) => cur = pp,
                        None => return false,
                    }
                }
                false
            };
            let pieces: Vec<String> = rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent" && x.visible && x.mesh.is_some() && under(&x.name)).map(|x| x.name.clone()).collect();
            if pieces.is_empty() {
                continue;
            }
            wobble.push(json!({"pivot": pivot, "response": response, "pieces": pieces}));
        }
        if !wobble.is_empty() {
            for w in &wobble {
                for n in w["pieces"].as_array().into_iter().flatten().filter_map(J::as_str) {
                    rec.moving.insert(n.to_owned());
                }
            }
            rec.params.insert("wobble".into(), J::Array(wobble));
        }
    }
    if matches!(rec.family, "burnable" | "breakable" | "explosive" | "spellcube" | "puddle" | "throwable") {
        let react = react_params(cx, comp_of("ObjectStateComponent"));
        rec.params.insert("react".into(), react);
        // Drawn by the object (it burns away / shatters / thaws under its own overlay), never by a
        // merged static; the tier's collider stays until the server says it is gone (`keep_collider`).
        // Puddles never go away: the tier keeps drawing them (with its water shader) and the client
        // lays the ice over the plane.
        if rec.family != "puddle" {
            for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent" && x.visible) {
                rec.moving.insert(pt.name.clone());
            }
        }
    }
    match rec.family {
        "door" => {
            let leaf = comp_name_prop(cx, "DoorMesh").unwrap_or_else(|| "DoorMesh".into());
            rec.moving.insert(leaf.clone());
            let frame = comp_name_prop(cx, "FrameMesh");
            let oc = cx.obj_prop(a, "OpenCurve");
            let cc = cx.obj_prop(a, "CloseCurve");
            let (oc, cc) = (cx.curve_ref(oc), cx.curve_ref(cc));
            let fe = cx.bool_or(a, "FrontIsExterior", false);
            // rc90: the leaf's transform already carries ADoor's native quarter turn
            // (`gates::door_native_rotator`): consumers drop the RC27 frameless-leaf turn.
            let leaf_r = rec.parts.iter().find(|x| x.name == leaf).map(|x| x.r);
            let native_turn = leaf_r.is_some_and(|r| cx.g.prop(r, "RelativeRotation", |_, v| v.as_rotator()).is_none() && cx.g.native_rotation(r).is_some());
            rec.params.insert("door".into(), json!({"leaf": leaf, "frame": frame, "open_curve": oc, "close_curve": cc, "front_is_exterior": fe, "native_turn": native_turn}));
        }
        "gate" => {
            for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent" && !x.name.to_lowercase().contains("frame")) {
                rec.moving.insert(pt.name.clone());
            }
            let mut moving: Vec<&String> = rec.moving.iter().collect();
            moving.sort();
            rec.params.insert("gate".into(), json!({"moving": moving, "open_timeline": timelines.keys().next()}));
        }
        "clock" => {
            let hands: Vec<usize> = rec.parts.iter().enumerate().filter(|(_, x)| x.ty == "StaticMeshComponent" && x.name.to_lowercase().contains("hand")).map(|(i, _)| i).collect();
            let root_name = comp_name_prop(cx, "RootComponent");
            let root_roll = rec
                .parts
                .iter()
                .find(|x| Some(&x.name) == root_name.as_ref())
                .map(|x| x.r)
                .and_then(|r| cx.g.prop(r, "RelativeRotation", |_, v| v.as_rotator()))
                .map_or(0.0, |r| sh(r[2]));
            let mut hm = Map::new();
            for &i in &hands {
                let part = &rec.parts[i];
                rec.moving.insert(part.name.clone());
                let n = part.name.to_lowercase();
                let unit = if n.contains("hour") { "hour" } else if n.contains("minute") { "minute" } else { "second" };
                let (axis, placed) = roll_axis_gl(cx, part);
                hm.insert(part.name.clone(), json!({"unit": unit, "roll_axis_gl": axis, "placed_roll_deg": placed}));
            }
            rec.params.insert("clock".into(), json!({"roll_at_12_deg": gl::r(-root_roll, 3), "hands": hm}));
        }
        "staircase" => {
            let names = |cx: &mut Ctx, prop: &str| -> Vec<J> {
                match cx.get(a, prop) {
                    Some((o, Value::Array(v))) => v.iter().map(|x| x.as_object().map(|i| o.resolve(p, i)).and_then(|r| p.obj_name(r)).map_or(J::Null, |n| json!(n))).collect(),
                    _ => vec![],
                }
            };
            let num = cx.g.prop_i32(a, "numSections").unwrap_or(0);
            let cw = cx.bool_or(a, "buildClockwise", false);
            let inner_default = rec.id.to_lowercase().contains("inner");
            let inner = cx.bool_or(a, "isInner", inner_default);
            let up = names(cx, "StairsUp");
            let down = names(cx, "StairsDown");
            let trigger = comp_name_prop(cx, "InTrigger");
            rec.params.insert("staircase".into(), json!({"num_sections": num, "build_clockwise": cw, "is_inner": inner, "stairs_up": up, "stairs_down": down, "trigger": trigger}));
            for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent") {
                rec.moving.insert(pt.name.clone());
            }
        }
        "chest" => {
            let lid = rec.parts.iter().find(|x| x.ty == "StaticMeshComponent" && x.name.to_lowercase().contains("lid")).map(|x| x.name.clone());
            if let Some(l) = &lid {
                rec.moving.insert(l.clone());
            }
            let lt = timelines.keys().find(|k| k.to_lowercase().contains("lid")).or(timelines.keys().next()).cloned();
            let loot = comp_of("LootDropComponent").map(|r| J::Object(cx.merged_simple(r)));
            rec.params.insert("chest".into(), json!({"lid": lid, "lid_timeline": lt, "loot_drop": loot}));
        }
        "painting" => {
            let row = |cx: &mut Ctx, prop: &str| cx.g.prop(a, prop, |_, v| v.as_struct().and_then(|s| s.name("RowName")).map(str::to_owned));
            let atlas = row(cx, "AtlasHandle");
            let prow = row(cx, "PaintingHandle");
            let cell = rec.parts.iter().flat_map(|x| x.mids.iter().flatten()).find_map(|m| m.get("vectors").and_then(|v| v.get("FrameScaleOffset")).cloned());
            let poster = rec.parts.iter().flat_map(|x| x.mids.iter().flatten()).find_map(|m| m.get("textures").and_then(|v| v.get("PosterTexture")).cloned());
            rec.params.insert("painting".into(), json!({"atlas": atlas, "movie": atlas.as_ref().map(|a| format!("Movies/Atlas/{a}.bk2")), "row": prow, "cell": cell, "poster": poster}));
        }
        "selfarrange" => {
            // The books are the actor's UCS-made static meshes (rest pose = their placed transform);
            // `SplineArray` holds two flight paths in the actor's local frame (UE cm -> glTF m).
            for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent") {
                rec.moving.insert(pt.name.clone());
            }
            let mut splines = vec![];
            for &c in comps {
                if p.class_name(h, c) != "SplineComponent" {
                    continue;
                }
                let r = ObjRef::Export { pkg: h.id, index: c as u32 };
                if let Some((_, Value::Struct { props, .. })) = cx.get(r, "SplineCurves") {
                    splines.extend(spline_json(&props, &h.exports[c].name));
                }
            }
            if splines.is_empty() {
                // Shelves spawned as child actors of a bookcase Blueprint have no serialised splines
                // (the construction script makes them at run time); borrow the flight paths HL
                // authored for the Tomes shelf (the same actor class, same book spacing).
                splines = tomes_splines(p);
            }
            let seed = cx.g.prop(a, "RandomStream", |_, v| v.as_struct().and_then(|s| s.i32("InitialSeed")));
            let path = cx.obj_prop(a, "PathCurve");
            let path = cx.curve_ref(path);
            let mut rot = vec![];
            for n in ["Rot1Curve", "Rot2Curve", "Rot3Curve", "Rot4Curve"] {
                let c = cx.obj_prop(a, n);
                rot.push(cx.curve_ref(c));
            }
            let f = |cx: &mut Ctx, n: &str, d: f32| gl::r(sh(cx.f32_or(a, n, d)), 4);
            let books = json!({
                "splines": splines, "seed": seed.unwrap_or(0), "path_curve": path, "rot_curves": rot,
                "random_timer_s": f(cx, "RandomTimer", 3.0), "min_delay_s": f(cx, "MinTimerDelay", 5.0), "max_delay_s": f(cx, "MaxTimerDelay", 20.0),
                "play_rate": f(cx, "PlayRate", 1.3), "near_cm": f(cx, "DistanceLoadInArea", 2100.0),
            });
            rec.params.insert("books".into(), books);
        }
        "ceiling" => {
            // Night set from the Blueprint's own material references: clouds + stars mask in the
            // dome's slots 2 and 3 (day: clouds + daylight sky). A second dome part carries it.
            let night = ["/Game/VFX/MasterMaterials/VFX_MI_GH_SkyDome_CloudsNight", "/Game/VFX/MasterMaterials/VFX_MI_GH_SkyDome_StarsMask"];
            let mut names = vec![None, None];
            for path in night {
                let r = p.header_by_path(path).ok().and_then(|hh| hh.main_export().map(|i| ObjRef::Export { pkg: hh.id, index: i as u32 }));
                if let Some(r) = r {
                    cx.add_mat(r);
                    names.push(cx.mat_name(r));
                } else {
                    names.push(None);
                }
            }
            if let Some(i) = rec.parts.iter().position(|x| x.name == "Skydome" && x.mesh.is_some()) {
                rec.moving.insert("Skydome".into());
                let d = &rec.parts[i];
                let n = Part { name: "Skydome_Night".into(), ty: d.ty.clone(), r: d.r, parent: d.parent.clone(), socket: d.socket.clone(), world: d.world, visible: d.visible, mesh: d.mesh.clone(), overrides: names, mids: vec![], collision: false, skeletal: None, anim: None, in_level: None };
                rec.moving.insert("Skydome_Night".into());
                rec.parts.push(n);
            }
        }
        "houseglass" => {
            // `<House>Points` columns are the ones HL's native `CheckHousesScore` drives.
            for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent" && x.name.ends_with("Points")) {
                rec.moving.insert(pt.name.clone());
            }
        }
        "swing" | "float" => {
            for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent") {
                rec.moving.insert(pt.name.clone());
            }
        }
        _ => {}
    }
    // Rotating movement.
    if let Some(rot) = comp_of("RotatingMovementComponent") {
        let rate = cx.g.prop(rot, "RotationRate", |_, v| v.as_rotator()).map_or([0.0, 180.0, 0.0], |r| [sh(r[0]), sh(r[1]), sh(r[2])]);
        let (axis, deg_s) = rate_axis_gl(rate);
        let target = cx.obj_prop(rot, "UpdatedComponent").and_then(|r| cx.name_of(r)).or_else(|| rec.parts.iter().find(|x| x.ty == "SceneComponent" || x.ty == "StaticMeshComponent").map(|x| x.name.clone()));
        for pt in rec.parts.iter().filter(|x| x.ty == "StaticMeshComponent") {
            rec.moving.insert(pt.name.clone());
        }
        let local = cx.bool_or(rot, "bRotationInLocalSpace", true);
        let pivot = cx.g.prop(rot, "PivotTranslation", |_, v| v.as_vector()).map(|v| gl::arr(D3::from_f32(v), 3));
        rec.params.insert("rotator".into(), json!({"rate_ue_deg_s": rate, "axis_gl": gl::arr(axis, 5), "deg_s": gl::r(deg_s, 4), "local_space": local, "pivot_ue": pivot, "target": target}));
    }
    // Lights (+ flicker).
    let mut lights = vec![];
    for i in 0..rec.parts.len() {
        let (r, ty, name, visible) = (rec.parts[i].r, rec.parts[i].ty.clone(), rec.parts[i].name.clone(), rec.parts[i].visible);
        if ty != "PointLightComponent" && ty != "SpotLightComponent" {
            continue;
        }
        let units = cx.g.prop(r, "IntensityUnits", |_, v| v.as_name().map(|n| n.rsplit("::").next().unwrap_or(n).to_owned())).unwrap_or_else(|| "Unitless".into());
        let temp = if cx.bool_or(r, "bUseTemperature", false) || cx.g.prop_f32(r, "Temperature").is_some() { Some(sh(cx.f32_or(r, "Temperature", 6500.0))) } else { None };
        let mut d = json!({
            "name": name,
            "type": if ty == "SpotLightComponent" { "spot" } else { "point" },
            "intensity": gl::r(sh(cx.f32_or(r, "Intensity", 5000.0)), 4),
            "units": units,
            "radius_m": gl::r(sh(cx.f32_or(r, "AttenuationRadius", 1000.0)) * 0.01, 3),
            "temperature_k": temp,
            "shadows": cx.bool_or(r, "CastShadows", true),
            "visible": visible,
            // WP-H (render-gap-analysis.md §2.3): fog scattering (1 most, 3, 20 on the Great Hall
            // braziers), indirect intensity and source radius, UE defaults when unset.
            "volumetric_scattering": gl::r(sh(cx.f32_or(r, "VolumetricScatteringIntensity", 1.0)), 3),
            "indirect_intensity": gl::r(sh(cx.f32_or(r, "IndirectLightingIntensity", 1.0)), 3),
            "source_radius_m": gl::r(sh(cx.f32_or(r, "SourceRadius", 0.0)) * 0.01, 4),
        });
        if let Some(c) = cx.g.prop(r, "LightColor", |_, v| v.as_color()) {
            d["color"] = json!([gl::r(c[0] as f64 / 255.0, 4), gl::r(c[1] as f64 / 255.0, 4), gl::r(c[2] as f64 / 255.0, 4)]);
        }
        if ty == "SpotLightComponent" {
            d["inner_deg"] = json!(sh(cx.f32_or(r, "InnerConeAngle", 0.0)));
            d["outer_deg"] = json!(sh(cx.f32_or(r, "OuterConeAngle", 44.0)));
        }
        lights.push(d);
    }
    if !lights.is_empty() {
        rec.params.insert("lights".into(), json!(lights));
    }
    if let Some(fl) = comp_of("AnimatedLightComponent") {
        let m = cx.merged_simple(fl);
        let g = |k: &str| m.get(k).cloned().unwrap_or(J::Null);
        rec.params.insert(
            "flicker".into(),
            json!({"wave_speed1": g("WaveSpeed1"), "wave_speed2": g("WaveSpeed2"), "min_intensity": g("MinIntensity"), "math_based": g("UseMathBased"), "enabled": m.get("bEnabled").cloned().unwrap_or(json!(true))}),
        );
    }
    // VFX.
    let mut vfx = vec![];
    for i in 0..rec.parts.len() {
        let (r, ty, name) = (rec.parts[i].r, rec.parts[i].ty.clone(), rec.parts[i].name.clone());
        if ty == "NiagaraComponent" || ty == "ParticleSystemComponent" {
            let prop = if ty == "NiagaraComponent" { "Asset" } else { "Template" };
            let Some(sys) = cx.obj_prop(r, prop).and_then(|x| cx.path_of(x)) else { continue };
            let kind = if ty == "NiagaraComponent" { "niagara" } else { "cascade" };
            cx.vfx_systems.entry(sys.clone()).or_insert(kind);
            let mut e = json!({"name": name, "system": sys.rsplit('/').next().unwrap_or(&sys), "kind": kind, "family": vfx_family(&sys)});
            // An emitter its Blueprint triggers (`bAutoActivate` off: the banners' leader-change
            // burst) is listed but marked, so the client doesn't play it as a constant flame.
            if !cx.bool_or(r, "bAutoActivate", true) {
                e["auto"] = json!(false);
            }
            vfx.push(e);
        } else if ty == "MaterialBillboardComponent" {
            let Some((o, Value::Array(els))) = cx.get(r, "Elements") else { continue };
            let Some(el) = els.first().and_then(Value::as_struct).cloned() else { continue };
            let (mut mat, mut mid) = (J::Null, J::Null);
            if let Some(mr) = el.object("Material").map(|i| o.resolve(p, i)).filter(|x| *x != ObjRef::Null) {
                if cx.g.export_type(mr) == "MaterialInstanceDynamic" {
                    mid = cx.describe_mid(mr);
                    mat = mid.get("parent").cloned().unwrap_or(J::Null);
                } else {
                    mat = cx.mat_name(mr).map_or(J::Null, |n| json!(n));
                    cx.add_mat(mr);
                }
            }
            let f = |n: &str, d: f32| el.f32(n).map_or(sh(d), sh);
            vfx.push(json!({
                "name": name, "kind": "billboard", "family": "candle", "material": mat, "mid": mid,
                "size_m": [gl::r(f("BaseSizeX", 32.0) * 0.01, 4), gl::r(f("BaseSizeY", 32.0) * 0.01, 4)],
                "pivot": [f("PivotOffsetX", 0.0), f("PivotOffsetY", 0.0)],
            }));
        }
    }
    if !vfx.is_empty() {
        rec.params.insert("vfx".into(), json!(vfx));
    }
}

/// A `SplineCurves` struct as the objects format's spline (`points`: InVal, position, tangents in
/// glTF metres of the owner's local frame).
fn spline_json(props: &crate::props::Properties, name: &str) -> Option<J> {
    let pos = props.strukt("Position")?;
    let pts: Vec<J> = pos
        .array("Points")
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_struct)
        .map(|k| {
            let v = |n: &str| k.vector(n).map_or(D3::new(0.0, 0.0, 0.0), D3::from_f32);
            json!({"t": k.f32("InVal").map_or(0.0, sh), "p": gl::arr(gl::pos(v("OutVal")), 5), "a": gl::arr(gl::pos(v("ArriveTangent")), 5), "l": gl::arr(gl::pos(v("LeaveTangent")), 5), "mode": k.name("InterpMode").unwrap_or("CIM_Linear")})
        })
        .collect();
    (pts.len() >= 2).then(|| json!({"name": name, "points": pts}))
}

/// The two flight splines of the Tomes bookshop's `BP_SelfArrangingBooks2_2` (castle-magic fallback).
fn tomes_splines(p: &Provider) -> Vec<J> {
    let Ok(h) = p.header_by_path("/Game/Environment/Hogsmeade/SUB_Tomes/SUB_Tomes_FX") else { return vec![] };
    let mut out = vec![];
    for i in 0..h.exports.len() {
        if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX || p.class_name(&h, i) != "SplineComponent" {
            continue;
        }
        let owner = match p.resolve(&h, h.exports[i].outer) {
            ObjRef::Export { index, .. } => h.exports[index as usize].name.clone(),
            _ => continue,
        };
        if owner != "BP_SelfArrangingBooks2_2" {
            continue;
        }
        if let Ok(o) = Object::load(p, h.clone(), i)
            && let Some(sc) = o.props.strukt("SplineCurves")
            && let Some(j) = spline_json(sc, &h.exports[i].name)
        {
            out.push(j);
        }
    }
    out
}

/// One struct property merged field by field down an archetype chain (CDO first, the instance
/// last): cooked instances only serialise the fields that differ from their archetype.
fn merged_struct(cx: &mut Ctx, r: ObjRef, name: &str) -> Vec<(String, Arc<Object>, Value)> {
    let mut out: Vec<(String, Arc<Object>, Value)> = vec![];
    for o in cx.chain(r).iter().rev() {
        let Some(s) = o.props.strukt(name) else { continue };
        for pr in &s.0 {
            match out.iter_mut().find(|x| x.0 == pr.name) {
                Some(x) => *x = (pr.name.clone(), o.clone(), pr.value.clone()),
                None => out.push((pr.name.clone(), o.clone(), pr.value.clone())),
            }
        }
    }
    out
}

/// Every Niagara system HL's spell-reactive objects play: the `RepairData.DeathFX2` bundle of
/// each reactive class's `ObjectStateComponent` template and every `MaterialPropertyData`
/// asset's `FireFX2` (docs/design/spell-world-interactions.md). The client loads these with its
/// spell library at startup, so a barrel breaks / a web burns with HL's own effect even the first
/// time.
pub fn react_fx_systems(p: &Provider) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    let pkgs: Vec<String> = p
        .packages()
        .filter(|(_, path, is_map)| !*is_map && (path.starts_with("/Game/Data/MaterialPropertyData/") || path.rsplit('/').next().is_some_and(|n| n.starts_with("BP_") && react_family(&format!("{n}_C"), true).is_some())))
        .map(|(_, path, _)| path.to_owned())
        .collect();
    for path in pkgs {
        let Ok(h) = p.header_by_path(&path) else { continue };
        for i in 0..h.exports.len() {
            let class = p.class_name(&h, i);
            if class != "ObjectStateComponent" && class != "MaterialPropertyData" {
                continue;
            }
            let Ok(o) = Object::load(p, h.clone(), i) else { continue };
            let mut take = |v: Option<&Value>| {
                if let Some(v) = v {
                    out.extend(multifx_paths(p, &o, v).0);
                }
            };
            take(o.props.strukt("RepairData").and_then(|r| r.get("DeathFX2")));
            take(o.props.get("FireFX2"));
            take(o.props.strukt("MaterialPropertyOverrideData").and_then(|r| r.get("FireFX2")));
        }
    }
    out.into_iter().collect()
}

/// [`multifx_paths`] for a placed instance: its `MultiFX2_*` copies in the level often hold only
/// what differs from the Blueprint's, so the asset is looked up along the archetype chain.
fn multifx_paths_chain(cx: &mut Ctx, owner: &Object, v: &Value) -> (Vec<String>, Vec<String>) {
    let p = cx.p;
    let (mut sys, mut sfx) = (vec![], vec![]);
    for it in v.as_array().unwrap_or(&[]) {
        let Some(i) = it.as_object().filter(|i| *i != 0) else { continue };
        let r = owner.resolve(p, i);
        let ObjRef::Export { pkg, index } = r else { continue };
        let class = p.header(pkg).map(|h| p.class_name(&h, index as usize)).unwrap_or_default();
        let key = match class.as_str() {
            "MultiFX2_NiagraVfx" => "NiagaraVfx",
            "MultiFX2_Vfx" => "Vfx",
            "MultiFX2_Sfx" => "Sfx",
            _ => continue,
        };
        let Some(path) = cx.obj_prop(r, key).and_then(|x| cx.path_of(x)) else { continue };
        if key == "Sfx" { sfx.push(path) } else { sys.push(path) }
    }
    (sys, sfx)
}

/// A `MultiFX2_*` bundle list (`DeathFX2`, `FireFX2`) → (Niagara system paths, Wwise event paths).
fn multifx_paths(p: &Provider, owner: &Object, v: &Value) -> (Vec<String>, Vec<String>) {
    let (mut sys, mut sfx) = (vec![], vec![]);
    for it in v.as_array().unwrap_or(&[]) {
        let Some(i) = it.as_object().filter(|i| *i != 0) else { continue };
        let r = owner.resolve(p, i);
        let Ok(o) = Object::load_ref(p, r) else { continue };
        let pick = |key: &str| o.props.object(key).map(|i| o.resolve(p, i)).filter(|x| *x != ObjRef::Null).and_then(|x| p.obj_package_path(x));
        match p.class_name(&o.header, o.index).as_str() {
            "MultiFX2_NiagraVfx" => sys.extend(pick("NiagaraVfx")),
            "MultiFX2_Vfx" => sys.extend(pick("Vfx")),
            "MultiFX2_Sfx" => sfx.extend(pick("Sfx")),
            _ => {}
        }
    }
    (sys, sfx)
}

/// `params.react`: what HL's `ObjectStateComponent` says a spell does to this object — its
/// `ObjectStateData` (health, persistence, damage rules), its `MaterialPropertyData` asset
/// (`DA_*_MPD`: fire/ice behaviour, burn front speed and width, burn/char materials, fire FX)
/// with the component's `MaterialPropertyOverrideData` on top, and the `RepairData.DeathFX2`
/// break/burn-away bundle. Fields HL leaves at its C++ defaults are written as `null` (the
/// server/client apply the defaults documented in docs/design/spell-world-interactions.md).
fn react_params(cx: &mut Ctx, osc: Option<ObjRef>) -> J {
    let p = cx.p;
    let mut out = Map::new();
    let Some(osc) = osc else { return J::Object(out) };
    let num = |v: &Value| v.as_f32().map(|x| json!(sh(x)));
    for (k, _, v) in merged_struct(cx, osc, "ObjectStateData") {
        let key = match k.as_str() {
            "m_baseHealth" => "health",
            "bIsPersistent" => "persistent",
            "bDamagable" => "damagable",
            "bExplodeOnFire" => "explode_on_fire",
            "m_minDamageThreshold" => "min_damage",
            "bCanBecomeMovable" => "movable",
            "bTransformable" => "transformable",
            _ => continue,
        };
        if let Some(x) = v.as_bool().map(J::Bool).or_else(|| num(&v)) {
            out.insert(key.into(), x);
        }
    }
    // Material properties: the data asset, then the component's overrides on top.
    let mut mp: Vec<(String, Arc<Object>, Value)> = vec![];
    let mpd = cx.obj_prop(osc, "MaterialPropertyData");
    if let Some(m) = mpd
        && let Ok(o) = Object::load_ref(p, m)
    {
        let o = Arc::new(o);
        out.insert("mpd".into(), json!(p.obj_name(m)));
        for pr in &o.props.0 {
            mp.push((pr.name.clone(), o.clone(), pr.value.clone()));
        }
    }
    if cx.bool_or(osc, "bOverrideMaterialProperties", false) {
        for (k, o, v) in merged_struct(cx, osc, "MaterialPropertyOverrideData") {
            if k.starts_with("bOverride") {
                continue;
            }
            match mp.iter_mut().find(|x| x.0 == k) {
                Some(x) => *x = (k, o, v),
                None => mp.push((k, o, v)),
            }
        }
    }
    for (k, o, v) in &mp {
        let key = match k.as_str() {
            "ObjectPropertyType" => {
                out.insert("property_type".into(), json!(v.as_name().map(|n| n.rsplit("::").next().unwrap_or(n))));
                continue;
            }
            "bWaterproof" => "waterproof",
            "bImmuneToFireDamage" => "immune_to_fire",
            "bFreezable" => "freezable",
            "bDamagableWhenCharred" => "damagable_when_charred",
            "bDamagableWhenFrozen" => "damagable_when_frozen",
            "bDestroyWhenCharred" => "destroy_when_charred",
            "bDestroyWhenCharredDelay" => "destroy_delay_s",
            "bOverlayBurn" => "overlay_burn",
            "FireDamagePerSecond" => "fire_dps",
            "BurnRate" => "burn_rate_cm_s",
            "BurnRingWidth" => "burn_ring_cm",
            "CharredPercent" => "charred_pct",
            "FireJumpDistance" => "fire_jump_cm",
            "CharredDamageMultiplier" => "charred_damage_mul",
            "FrozenDamageMultiplier" => "frozen_damage_mul",
            "BurnMaterial" | "CharredMaterial" => {
                let path = v.as_object().map(|i| o.resolve(p, i)).filter(|x| *x != ObjRef::Null).and_then(|x| p.obj_package_path(x));
                out.insert(if k == "BurnMaterial" { "burn_material" } else { "charred_material" }.into(), json!(path));
                continue;
            }
            "FireFX2" => {
                let (sys, sfx) = multifx_paths(p, o, v);
                out.insert("fire_fx".into(), json!(sys));
                out.insert("fire_sfx".into(), json!(sfx));
                continue;
            }
            _ => continue,
        };
        if let Some(x) = v.as_bool().map(J::Bool).or_else(|| num(v)) {
            out.insert(key.into(), x);
        }
    }
    // Break / burn-away bundle and the hit sound.
    for (k, o, v) in merged_struct(cx, osc, "RepairData") {
        if k == "DeathFX2" {
            let (sys, sfx) = multifx_paths_chain(cx, &o, &v);
            out.insert("death_fx".into(), json!(sys));
            out.insert("death_sfx".into(), json!(sfx));
        }
    }
    for (k, o, v) in merged_struct(cx, osc, "ObjectStateData") {
        if k == "HitSfx"
            && let Some(path) = v.as_object().map(|i| o.resolve(p, i)).filter(|x| *x != ObjRef::Null).and_then(|x| p.obj_package_path(x))
        {
            out.insert("hit_sfx".into(), json!(path));
        }
    }
    J::Object(out)
}

/// glTF axis of +1 degree of UE relative Roll for a part (hlconv `RollAxisGl`), and its placed roll.
fn roll_axis_gl(cx: &mut Ctx, part: &Part) -> (Vec<f64>, f64) {
    let rr = cx.g.prop(part.r, "RelativeRotation", |_, v| v.as_rotator()).unwrap_or([0.0; 3]);
    let (pitch, yaw, roll) = (sh(rr[0]), sh(rr[1]), sh(rr[2]));
    let rel = DQ::from_rotator(pitch, yaw, roll);
    let rel1 = DQ::from_rotator(pitch, yaw, roll + 1.0);
    let parent_r = part.world.r.mul(rel.conj());
    let q0 = gl::rot(parent_r.mul(rel));
    let q1 = gl::rot(parent_r.mul(rel1));
    let d = q1.mul(q0.conj()).normalized();
    let s = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let axis = if s < 1e-9 {
        vec![1.0, 0.0, 0.0]
    } else {
        let sign = if d.w >= 0.0 { 1.0 } else { -1.0 };
        vec![gl::r(sign * d.x / s, 5), gl::r(sign * d.y / s, 5), gl::r(sign * d.z / s, 5)]
    };
    (axis, gl::r(roll, 3))
}

/// RotatingMovement RotationRate (UE deg/s) → (glTF axis, deg/s) (hlconv `RateAxisGl`).
fn rate_axis_gl(rate: [f64; 3]) -> (D3, f64) {
    let dt = 1.0 / 64.0;
    let q = gl::rot(DQ::from_rotator(rate[0] * dt, rate[1] * dt, rate[2] * dt));
    let s = (q.x * q.x + q.y * q.y + q.z * q.z).sqrt();
    if s < 1e-12 {
        return (D3::new(0.0, 1.0, 0.0), 0.0);
    }
    let ang = 2.0 * s.atan2(q.w) * 180.0 / std::f64::consts::PI;
    (D3::new(q.x / s, q.y / s, q.z / s), ang / dt)
}

/// Niagara systems' emitter renderer layouts; Cascade listed by path only.
fn describe_vfx(cx: &mut Ctx) -> J {
    let p = cx.p;
    let mut out = Map::new();
    let systems: Vec<(String, &'static str)> = cx.vfx_systems.iter().map(|(k, v)| (k.clone(), *v)).collect();
    for (path, kind) in systems {
        let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
        let mut d = json!({"path": path, "kind": kind, "family": vfx_family(&path)});
        if kind == "niagara" {
            match p.header_by_path(&path) {
                Ok(h) => {
                    let mut emitters = vec![];
                    for i in 0..h.exports.len() {
                        let cls = p.class_name(&h, i);
                        if cls != "NiagaraSpriteRendererProperties" && cls != "NiagaraMeshRendererProperties" {
                            continue;
                        }
                        let Ok(o) = Object::load(p, h.clone(), i) else { continue };
                        let emitter = p.obj_name(p.resolve(&h, h.exports[i].outer));
                        let mut e = json!({"emitter": emitter, "renderer": if cls == "NiagaraSpriteRendererProperties" { "sprite" } else { "mesh" }});
                        if cls == "NiagaraSpriteRendererProperties" {
                            if let Some(m) = o.props.object("Material").map(|x| o.resolve(p, x)).filter(|x| *x != ObjRef::Null) {
                                e["material"] = json!(cx.mat_name(m));
                                cx.add_mat(m);
                            }
                            if let Some(Value::Vector2D(v)) = o.props.get("SubImageSize") {
                                e["sub_image"] = json!([sh(v[0]), sh(v[1])]);
                            }
                            if let Some(Value::Vector2D(v)) = o.props.get("PivotInUVSpace") {
                                e["pivot_uv"] = json!([sh(v[0]), sh(v[1])]);
                            }
                            let short = |v: &str| v.rsplit("::").next().unwrap_or(v).to_owned();
                            if let Some(a) = o.props.name("Alignment") {
                                e["alignment"] = json!(short(a));
                            }
                            if let Some(f) = o.props.name("FacingMode") {
                                e["facing"] = json!(short(f));
                            }
                        } else {
                            let meshes: Vec<J> = o
                                .props
                                .array("Meshes")
                                .unwrap_or(&[])
                                .iter()
                                .filter_map(Value::as_struct)
                                .map(|m| m.object("Mesh").map(|x| o.resolve(p, x)).and_then(|r| p.obj_package_path(r)).map_or(J::Null, |s| json!(s)))
                                .collect();
                            e["meshes"] = json!(meshes);
                            let mut mats = vec![];
                            for om in o.props.array("OverrideMaterials").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                                if let Some(m) = om.object("ExplicitMat").map(|x| o.resolve(p, x)).filter(|x| *x != ObjRef::Null) {
                                    mats.push(json!(cx.mat_name(m)));
                                    cx.add_mat(m);
                                }
                            }
                            e["materials"] = json!(mats);
                        }
                        emitters.push(e);
                    }
                    d["emitters"] = json!(emitters);
                }
                Err(e) => d["error"] = json!(format!("{e:#}")),
            }
        }
        out.insert(name, d);
    }
    J::Object(out)
}

fn write_object(cx: &Ctx, r: &Rec) -> J {
    let mut parts = vec![];
    for c in &r.parts {
        let mut d = json!({"name": c.name, "type": c.ty, "parent": c.parent, "socket": c.socket, "t": cx.glt(&c.world)});
        if !c.visible {
            d["visible"] = json!(false);
        }
        if let Some(m) = &c.mesh {
            // `mesh` holds the package path here; the caller swaps in the pool key.
            d["mesh"] = json!(m);
            if c.overrides.iter().any(Option::is_some) {
                d["materials"] = json!(c.overrides);
            }
            if c.mids.iter().any(Option::is_some) {
                d["mids"] = json!(c.mids);
            }
            d["collision"] = json!(c.collision);
            if let Some(t) = c.in_level {
                d["in_level"] = json!(true);
                d["level_t"] = json!(t);
            }
        } else if c.ty == "StaticMeshComponent" {
            continue;
        }
        if let Some(s) = &c.skeletal {
            d["skeletal"] = json!(sk_name(s));
            if let Some(a) = &c.anim {
                d["anim"] = json!(sk_name(a));
            }
        }
        if r.moving.contains(&c.name) {
            d["moves"] = json!(true);
            // Spell-reactive objects (docs/design/spell-world-interactions.md): the object draws
            // the part, but the tier's collider stays until the server removes it.
            // Wobbling pieces too: the wobble is a few cm / degrees and always returns to rest.
            if matches!(r.family, "burnable" | "breakable" | "explosive" | "spellcube" | "puddle" | "throwable" | "wobble" | "spell_door") || r.params.contains_key("wobble") {
                d["keep_collider"] = json!(true);
            }
        }
        parts.push(d);
    }
    json!({"id": r.id, "class": r.class, "family": r.family, "t": cx.glt(&r.root), "parts": parts, "params": r.params})
}

/// Wind-sway materials among `names` (hlconv `ScanWind`), read from the pool's material JSONs.
pub fn scan_wind(mat_dir: &std::path::Path, names: &BTreeMap<String, ()>) -> J {
    let mut out = Map::new();
    for n in names.keys().filter(|n| !n.is_empty()) {
        let Some(j) = std::fs::read(mat_dir.join(format!("{n}.json"))).ok().and_then(|b| serde_json::from_slice::<J>(&b).ok()) else { continue };
        let chain: Vec<String> = j["chain"].as_array().into_iter().flatten().map(|c| c["name"].as_str().unwrap_or("").to_owned()).collect();
        let sc = |k: &str| j["scalars"][k]["value"].as_f64();
        let sw = |k: &str| j["static_switches"][k]["value"].as_bool();
        let has = |x: &str| chain.iter().any(|c| c == x);
        let kind = if has("MM_ClothMasked") || chain.iter().any(|c| c.starts_with("MM_Cloth")) {
            (sw("Use Wind Feature") == Some(true)).then_some("cloth")
        } else if has("MM_TreeLeaves") {
            Some("leaves")
        } else if has("MM_Foliage_Master") || has("MM_CombinedCrosshatch_Fixed_Normals") {
            let simple_rot = j["scalars"].as_object().is_some_and(|o| o.keys().any(|k| k.starts_with("SimpleWind_Max_Rotation")));
            if sw("Disable Wind") == Some(true) {
                None
            } else if sw("Use_Grass_Wind") == Some(true) && !simple_rot {
                Some("grass")
            } else if simple_rot || sc("Max Wind Speed").is_some() || sc("Simple_Wind_Intensity").is_some() {
                Some("simple")
            } else {
                None
            }
        } else {
            None
        };
        let Some(kind) = kind else { continue };
        out.insert(
            n.clone(),
            json!({
                "kind": kind, "intensity": sc("Wind Intensity").or(sc("Simple_Wind_Intensity")), "speed": sc("Wind Speed"),
                "weight": sc("Wind Weight"), "max_wind_speed": sc("Max Wind Speed"), "noise_size": sc("Wind Noise Size"),
                "distant_only": sw("Distant Wind Only"), "master": chain.last(),
            }),
        );
    }
    J::Object(out)
}

#[cfg(test)]
mod worldlife_tests {
    use super::*;

    #[test]
    fn bp_int_props_are_breakable_and_markers_are_not() {
        for c in ["BP_Int_BCProps_CloseCrate_Medium_001_C", "BP_Int_Cairn_Vessel_G_W_C", "BP_Int_GoblinCrates_Red_LG_W_C", "BP_Prop_Barrel_Breakable_A_C"] {
            assert_eq!(react_family(c, true), Some("breakable"), "{c}");
        }
        for c in ["BP_INT_EventRelay_C", "BP_INT_Interact_C", "BP_INT_PensieveVault_C", "BP_Int_CampShelf_A_C"] {
            assert_eq!(react_family(c, true), None, "{c}");
        }
        assert_eq!(react_family("BP_Int_BCProps_Jug_001_W_C", false), None);
        assert_eq!(marker_kind("BP_WorldEventLocator_C"), Some("we_locator"));
    }

    #[test]
    fn great_hall_banners_are_their_own_family() {
        // The banner carries a Cascade burst and an ObjectStateComponent; it must not fall through
        // to `vfx` (a constant emitter, no banner) or a spell-reactive family.
        let types: HashSet<String> = ["SceneComponent", "StaticMeshComponent", "ParticleSystemComponent", "ObjectStateComponent"].iter().map(|s| s.to_string()).collect();
        assert_eq!(family("BP_Banner_C", &types), Some("banner"));
        assert_eq!(react_family("BP_Banner_C", true), None);
    }
}
