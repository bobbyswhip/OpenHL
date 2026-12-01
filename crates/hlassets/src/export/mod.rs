//! The file formats the client already loads (docs/design/M2-level-format.md,
//! M2.5-world-format.md, tools/hlconv/README.md), produced in memory from the
//! decoders: glb meshes + sidecars, KTX2 textures + variants, material JSON,
//! level.json. Used by the direct runtime path ([`world`]) and by [`crate::verify`].

pub mod aimeyes;
pub mod ak_rooms;
pub mod ambient_audio;
pub mod avatar;
pub mod bake;
pub mod bpdata;
pub mod kites;
// HL's audio area volumes (LerpVolume tag interpolants = Wwise states; rc84 audio).
pub mod lerp_volumes;
// Named-character looks (`CustomizableCharacterDefinition`; docs/design/npc-schedules.md).
pub mod cc;
pub mod encounters;
pub mod express;
// Facial pose assets (viseme `Pose_*` curves -> FACS morph weights; client `face`).
pub mod facepose;
pub mod foliage;
pub mod gathering;
// Landscape grass (docs/research/render-gap-analysis.md WP-B).
pub mod grass;
pub mod glb;
pub mod ktx2;
/// Level-placed VFX side layer (`vfx.json`, research missing-content #1).
pub mod levelfx;
pub mod meals;
pub mod merge;
pub mod mesh;
pub mod objects;
pub mod regions;
pub mod skeletal;
pub mod skelcache;
pub mod terrain;
pub mod video;
pub mod texture;
pub mod water;
pub mod scenerig;
pub mod world;
pub mod worldevents;

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};

use crate::decode::level::Gathered;
use crate::decode::material::Material;
use crate::decode::math::{D3, Xf, gl};

/// Output files in memory: (file name relative to the pool dir, bytes).
pub type Files = Vec<(String, Vec<u8>)>;

/// hlconv `LevelExport.Sanitize`: letters, digits, `_`, `-`; everything else → `_`.
pub fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// FNV-1a over the lower-cased UTF-16 code units (hlconv's key suffix).
pub fn fnv(s: &str) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for c in s.to_lowercase().encode_utf16() {
        h ^= c as u32;
        h = h.wrapping_mul(16_777_619);
    }
    h
}

/// Mesh key registry (hlconv `MeshKeyRegistry`): sanitized object name, `_<fnv32>` on a clash.
#[derive(Default, Debug, Clone)]
pub struct MeshKeys {
    /// Lowercased path → (path as first seen, key).
    by_path: HashMap<String, (String, String)>,
    /// Lowercased key → path.
    by_key: HashMap<String, String>,
    pub dirty: bool,
}

impl MeshKeys {
    /// From a `_keys.json` map (path → key).
    pub fn from_map(m: &BTreeMap<String, String>) -> MeshKeys {
        let mut k = MeshKeys::default();
        for (path, key) in m {
            k.by_path.insert(path.to_ascii_lowercase(), (path.clone(), key.clone()));
            k.by_key.insert(key.to_ascii_lowercase(), path.clone());
        }
        k
    }
    pub fn get(&self, path: &str) -> Option<&str> {
        self.by_path.get(&path.to_ascii_lowercase()).map(|(_, k)| k.as_str())
    }
    /// Package path of a key.
    pub fn path_of(&self, key: &str) -> Option<&str> {
        self.by_key.get(&key.to_ascii_lowercase()).map(String::as_str)
    }
    pub fn assign(&mut self, path: &str) -> String {
        if let Some((_, k)) = self.by_path.get(&path.to_ascii_lowercase()) {
            return k.clone();
        }
        // A bent spline segment (`<mesh>#spline{json}`, decode::splinemesh): `<mesh>__spl<fnv>`.
        let mut key = match (path.split_once(crate::decode::splinemesh::TAG), path.contains(crate::decode::cablemesh::TAG)) {
            (_, true) => format!("Cable__cbl{:08x}", fnv(path)),
            (Some((pkg, _)), _) => format!("{}__spl{:08x}", sanitize(pkg.rsplit('/').next().unwrap_or(pkg)), fnv(path)),
            (None, _) => sanitize(path.rsplit('/').next().unwrap_or(path)),
        };
        if let Some(other) = self.by_key.get(&key.to_ascii_lowercase())
            && !other.eq_ignore_ascii_case(path)
        {
            key = format!("{key}_{:08x}", fnv(path));
        }
        self.by_path.insert(path.to_ascii_lowercase(), (path.to_owned(), key.clone()));
        self.by_key.insert(key.to_ascii_lowercase(), path.to_owned());
        self.dirty = true;
        key
    }
    /// Takes the entries of another process's table (`_keys.json` on disk) that this one lacks.
    /// A path this table already has keeps its key; a disk key that names another path here is
    /// skipped (this process's files use it).
    pub fn absorb(&mut self, m: &BTreeMap<String, String>) {
        for (path, key) in m {
            let lp = path.to_ascii_lowercase();
            if self.by_path.contains_key(&lp) || self.by_key.contains_key(&key.to_ascii_lowercase()) {
                continue;
            }
            self.by_path.insert(lp, (path.clone(), key.clone()));
            self.by_key.insert(key.to_ascii_lowercase(), path.clone());
        }
    }
    /// path → key (for `_keys.json`).
    pub fn to_map(&self) -> BTreeMap<String, String> {
        self.by_path.values().cloned().collect()
    }
}

/// Material JSON in hlconv's M1 format.
pub fn material_json(m: &Material) -> Value {
    let chain: Vec<Value> = m
        .chain
        .iter()
        .map(|c| {
            let mut e = Map::new();
            e.insert("path".into(), json!(c.path));
            e.insert("name".into(), json!(c.name));
            e.insert("class".into(), json!(c.class));
            if c.is_instance {
                if !c.overrides.is_empty() {
                    // Real `bOverride_<Key>` values (e.g. BlendMode → BLEND_Translucent for a
                    // decal instance): the client's material classifier reads these under
                    // "overrides" (crates/client/src/hlmaterial.rs, crates/client/src/world/tier.rs).
                    let mut ov = Map::new();
                    for (k, v) in &c.overrides {
                        ov.insert(k.clone(), json!(v));
                    }
                    e.insert("overrides".into(), Value::Object(ov));
                } else if c.has_overrides {
                    e.insert("overrides".into(), json!({}));
                }
                e.insert("parent".into(), json!(c.parent));
            } else {
                for (k, v) in &c.render {
                    e.insert(k.clone(), json!(v));
                }
                e.insert("referenced_textures".into(), json!(c.referenced_textures));
            }
            Value::Object(e)
        })
        .collect();
    let mut textures = Map::new();
    for (k, t, d) in &m.textures {
        textures.insert(k.clone(), json!({"texture": t, "defined_in": d}));
    }
    let mut scalars = Map::new();
    for (k, v, d) in &m.scalars {
        scalars.insert(k.clone(), json!({"value": v, "defined_in": d}));
    }
    let mut vectors = Map::new();
    for (k, v, d) in &m.vectors {
        vectors.insert(k.clone(), json!({"value": v, "defined_in": d}));
    }
    let mut switches = Map::new();
    for (k, v, d) in &m.switches {
        switches.insert(k.clone(), json!({"value": v, "defined_in": d}));
    }
    let mut out = json!({
        "path": m.path,
        "class": m.class,
        "chain": chain,
        "textures": textures,
        "scalars": scalars,
        "vectors": vectors,
        "static_switches": switches,
    });
    if !m.dropped_placeholders.is_empty() {
        out["dropped_placeholder_textures"] = json!(m.dropped_placeholders);
    }
    out
}

/// glTF (translation relative to origin, rotation, scale) of a UE world transform.
pub fn to_gl(w: &Xf, origin: D3) -> [f64; 10] {
    let t = gl::pos(w.t.sub(origin));
    let q = gl::rot(w.r);
    let s = gl::dir(w.s);
    [gl::r(t.x, 4), gl::r(t.y, 4), gl::r(t.z, 4), gl::r(q.x, 6), gl::r(q.y, 6), gl::r(q.z, 6), gl::r(q.w, 6), gl::r(s.x, 5), gl::r(s.y, 5), gl::r(s.z, 5)]
}

/// One level.json `blockers` record: `{c, hulls, class, source}` (glTF metres; hull points relative
/// to `c`, millimetre precision).
pub fn blocker_json(b: &crate::decode::level::Blocker, origin: D3) -> Value {
    let (lo, hi) = b.world_aabb();
    let c = gl::pos(lo.add(hi).scale(0.5).sub(origin));
    let c = D3::new(gl::r(c.x, 3), gl::r(c.y, 3), gl::r(c.z, 3));
    let hulls: Vec<Vec<[f64; 3]>> = b.hulls.iter().map(|h| h.iter().map(|p| gl::arr(gl::pos(p.sub(origin)).sub(c), 3)).collect()).collect();
    json!({"c": [c.x, c.y, c.z], "hulls": hulls, "class": b.class, "source": b.source})
}

/// level.json (M2, plus the M2.5 `asset_root` / `cull` in world mode).
pub fn level_json(g: &Gathered, name: &str, origin: D3, keys: &MeshKeys, world_mode: bool, player_start: Option<[f64; 4]>) -> Value {
    let mut meshes = BTreeMap::new();
    for m in g.meshes.values().filter(|m| m.used && m.error.is_none()) {
        if let Some(k) = keys.get(&m.path) {
            meshes.insert(k.to_owned(), json!({"path": m.path, "glb": format!("meshes/{k}.glb"), "sidecar": format!("meshes/{k}.json")}));
        }
    }
    let mut instances = vec![];
    for i in g.instances.iter().filter(|i| !i.world.is_empty()) {
        let Some(m) = g.meshes.get(&i.mesh) else { continue };
        if m.error.is_some() {
            continue;
        }
        let Some(key) = keys.get(&m.path) else { continue };
        let mut rec = json!({
            "mesh": key,
            "materials": i.materials,
            "transforms": i.world.iter().map(|w| to_gl(w, origin).to_vec()).collect::<Vec<_>>(),
            "collision": i.collision,
            "source": i.source,
        });
        if world_mode && i.cull_end > 0.0 {
            rec["cull"] = json!({"start_m": gl::r(i.cull_start * 0.01, 2), "end_m": gl::r(i.cull_end * 0.01, 2)});
        }
        // HL's invisible collision meshes (`decode::level::Instance::collision_only`): read for
        // collision, never drawn (`render: false`, as the static merge's collision records).
        if i.collision_only {
            rec["render"] = json!(false);
            rec["collision_only"] = json!(true);
        }
        // Meshes of hidden actors (`decode::level::Instance::actor_hidden`): never drawn; the record
        // stays (its transform and source are read, e.g. the vault seals' hallway locators) and its
        // `collision` stands as UE's.
        if i.actor_hidden {
            rec["render"] = json!(false);
            rec["collision_only"] = json!(true);
            rec["actor_hidden"] = json!(true);
        }
        // Absent = casts (the old files): only HL's opt-outs are written.
        if world_mode && !i.cast_shadow {
            rec["shadow"] = json!(false);
        }
        // HL's SeasonSelectorComponent (docs/design/M4d-seasons.md): per-season slot materials and,
        // with seasonal meshes, the seasons each mesh shows in (one record per mesh; seasons the
        // selector leaves out show nothing).
        if world_mode && !i.season_materials.is_empty() {
            let mut sm = Map::new();
            for (season, mats) in &i.season_materials {
                sm.insert(season.clone(), json!(mats));
            }
            rec["season_materials"] = Value::Object(sm);
        }
        if world_mode && !i.season_meshes.is_empty() {
            let mut by_mesh: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for (season, path) in i.season_meshes.iter().filter(|(_, p)| !p.is_empty()) {
                by_mesh.entry(path.to_ascii_lowercase()).or_default().push(season.as_str());
            }
            let placed = m.path.to_ascii_lowercase();
            for (path, seasons) in &by_mesh {
                if *path == placed {
                    continue;
                }
                let Some(alt) = g.meshes.get(path).filter(|x| x.used && x.error.is_none()).and_then(|x| keys.get(&x.path)) else { continue };
                let mut r = rec.clone();
                r["mesh"] = json!(alt);
                r["seasons_only"] = json!(seasons);
                instances.push(r);
            }
            rec["seasons_only"] = json!(by_mesh.get(&placed).cloned().unwrap_or_default());
        }
        instances.push(rec);
    }
    let lights: Vec<Value> = g
        .lights
        .iter()
        .map(|l| {
            let t = to_gl(&l.world, origin);
            json!({
                "type": l.ty,
                "t": &t[..7],
                "color": l.color,
                "intensity": gl::r(l.intensity, 4),
                "intensity_units": "ue",
                "radius": gl::r(l.radius, 3),
                "inner_deg": l.inner,
                "outer_deg": l.outer,
                "shadows": l.shadows,
                "ue_units": l.units,
                "temperature_k": l.temperature,
                "light_function": l.light_function,
                "visible": l.visible,
                "source": l.source,
                "inverse_squared": l.inverse_squared,
                "falloff_exponent": gl::r(l.falloff_exponent, 3),
            })
        })
        .collect();
    let mut out = json!({
        "format": 1,
        "name": name,
        "origin_ue_cm": [origin.x, origin.y, origin.z],
        "sources": g.sources.iter().map(|s| format!("{s}.umap")).collect::<Vec<_>>(),
        "meshes": meshes,
        "instances": instances,
        "lights": lights,
        "player_start": player_start,
    });
    if world_mode {
        out["asset_root"] = json!("../../..");
    }
    // HL's invisible player blockers (`decode::level::Blocker`: BlockingVolumes, `Collision_*_Player`
    // invisible walls): collision only, never drawn. `c` = centre (glTF metres from the origin),
    // each hull's points relative to it.
    if world_mode && !g.blockers.is_empty() {
        out["blockers"] = Value::Array(g.blockers.iter().map(|b| blocker_json(b, origin)).collect());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// level.json `blockers`: centre in glTF metres from the origin, hull points relative to it.
    #[test]
    fn blocker_record_is_centred_gl() {
        use crate::decode::level::Blocker;
        let origin = D3::new(1000.0, 2000.0, 3000.0);
        let mut pts = vec![];
        for x in [0.0, 100.0] {
            for y in [0.0, 200.0] {
                for z in [0.0, 300.0] {
                    pts.push(origin.add(D3::new(x, y, z)));
                }
            }
        }
        let b = Blocker { source: "L:Collision_Box_Player_1.CollisionComp".into(), class: "BP_TriggerBox_C".into(), level: "L".into(), actor: "Collision_Box_Player_1".into(), tags: vec![], hulls: vec![pts] };
        let j = blocker_json(&b, origin);
        // UE (x, y, z) cm -> glTF (x, z, y) m: centre (0.5, 1.5, 1.0).
        assert_eq!(j["c"], json!([0.5, 1.5, 1.0]));
        let h = j["hulls"][0].as_array().unwrap();
        assert_eq!(h.len(), 8);
        assert_eq!(h[0], json!([-0.5, -1.5, -1.0]));
        assert_eq!(h[7], json!([0.5, 1.5, 1.0]));
        assert_eq!(j["class"], "BP_TriggerBox_C");
    }

    /// A hidden actor's mesh (HL's `LOCATOR_*_Connection` cube) is written undrawn but kept (transform
    /// and source read by the vault seals), its collision as gathered; a normal mesh is unchanged.
    #[test]
    fn hidden_actor_meshes_are_written_undrawn() {
        use crate::decode::level::{Gathered, Instance, MeshInfo};
        use crate::decode::math::Xf;
        use crate::zen::ObjRef;
        let mut g = Gathered::default();
        g.meshes.insert("/engine/basicshapes/cube".into(), MeshInfo { path: "/Engine/BasicShapes/Cube".into(), used: true, ..Default::default() });
        let inst = |src: &str, hidden: bool, col: bool| Instance {
            mesh: "/engine/basicshapes/cube".into(),
            source: src.into(),
            level: "L".into(),
            kind: "smc",
            overrides: vec![],
            materials: vec![],
            world: vec![Xf::IDENTITY],
            collision: col,
            comp: ObjRef::Null,
            culled: 0,
            cull_start: 0.0,
            cull_end: 0.0,
            cast_shadow: true,
            season_overrides: vec![],
            season_materials: vec![],
            season_meshes: vec![],
            collision_only: false,
            actor_hidden: hidden,
        };
        g.instances = vec![inst("L:LOCATOR_Vault_Connection.StaticMeshComponent0", true, false), inst("L:Cube_2.StaticMeshComponent0", true, true), inst("L:Rock.StaticMeshComponent0", false, true)];
        let mut keys = MeshKeys::default();
        keys.assign("/Engine/BasicShapes/Cube");
        let j = level_json(&g, "L", D3::ZERO, &keys, true, None);
        let recs = j["instances"].as_array().expect("instances");
        assert_eq!(recs.len(), 3, "hidden actors stay in level.json");
        assert_eq!(recs[0]["render"], json!(false));
        assert_eq!(recs[0]["collision_only"], json!(true));
        assert_eq!(recs[0]["source"], json!("L:LOCATOR_Vault_Connection.StaticMeshComponent0"));
        assert_eq!(recs[1]["collision"], json!(true), "bHidden keeps UE collision");
        assert_eq!(recs[1]["render"], json!(false));
        assert!(recs[2].get("render").is_none() && recs[2].get("actor_hidden").is_none());
    }

    #[test]
    fn keys_clash_gets_hash_suffix() {
        let mut k = MeshKeys::default();
        assert_eq!(k.assign("/Game/A/SM_X"), "SM_X");
        assert_eq!(k.assign("/game/a/sm_x"), "SM_X");
        let b = k.assign("/Game/B/SM_X");
        assert!(b.starts_with("SM_X_") && b.len() == 4 + 1 + 8);
        assert_eq!(sanitize("a.b c"), "a_b_c");
    }
}
