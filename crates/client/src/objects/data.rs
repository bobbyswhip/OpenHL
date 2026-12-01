//! `objects.json` (docs/design/objects-format.md) â†’ typed records, plus the small
//! pieces of HL data the behaviours evaluate (FRichCurve keys).

use std::{collections::HashMap, path::Path};

use anyhow::Context;
use bevy::prelude::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, Debug, Default)]
#[allow(dead_code)] // format fields not every consumer reads
pub struct ObjectsJson {
    #[serde(default)]
    pub format: u32,
    #[serde(default)]
    pub asset_root: Option<String>,
    #[serde(default)]
    pub meshes: HashMap<String, AssetRef>,
    #[serde(default)]
    pub skeletal: HashMap<String, AssetRef>,
    #[serde(default)]
    pub anims: HashMap<String, AssetRef>,
    #[serde(default)]
    pub curves: HashMap<String, CurveJson>,
    /// HL `PhysicalResponseConfig`s (`DA_PhysResponse_*`) by package path (`params.wobble`).
    #[serde(default)]
    pub phys_responses: HashMap<String, PhysResponseJson>,
    #[serde(default)]
    pub vfx: HashMap<String, VfxSystemJson>,
    #[serde(default)]
    pub wind: HashMap<String, WindJson>,
    #[serde(default)]
    pub objects: Vec<ObjectJson>,
    /// HL's stations and ambient-life markers (objects format 9; the server's `stations.rs`
    /// reads the same list). The client only looks at them for the bot's `sit` step.
    #[serde(default)]
    pub markers: Vec<Value>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct AssetRef {
    pub glb: String,
    #[serde(default)]
    pub sidecar: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct CurveJson {
    /// `[time, value, arrive tangent, leave tangent, "cubic"|"linear"|"constant"]`.
    #[serde(default)]
    pub keys: Vec<(f32, f32, f32, f32, String)>,
}

impl CurveJson {
    /// UE `FRichCurve::Eval`: Hermite between cubic keys (tangent weights ignored),
    /// linear / constant as marked, clamped outside the key range.
    pub fn eval(&self, t: f32) -> f32 {
        let k = &self.keys;
        match k.len() {
            0 => return t.clamp(0.0, 1.0),
            1 => return k[0].1,
            _ => {}
        }
        if t <= k[0].0 {
            return k[0].1;
        }
        let last = k.len() - 1;
        if t >= k[last].0 {
            return k[last].1;
        }
        let i = k.iter().rposition(|x| x.0 <= t).unwrap_or(0).min(last - 1);
        let (a, b) = (&k[i], &k[i + 1]);
        let dt = (b.0 - a.0).max(1e-6);
        let s = (t - a.0) / dt;
        match a.4.as_str() {
            "constant" => a.1,
            "linear" => a.1 + (b.1 - a.1) * s,
            _ => {
                let (s2, s3) = (s * s, s * s * s);
                let h00 = 2.0 * s3 - 3.0 * s2 + 1.0;
                let h10 = s3 - 2.0 * s2 + s;
                let h01 = -2.0 * s3 + 3.0 * s2;
                let h11 = s3 - s2;
                h00 * a.1 + h10 * dt * a.3 + h01 * b.1 + h11 * dt * b.2
            }
        }
    }

    pub fn duration(&self) -> f32 {
        self.keys.last().map_or(1.0, |k| k.0).max(1e-3)
    }
}

pub type CurveKeys = Vec<(f32, f32, f32, f32, String)>;

/// One `PhysicalResponseConfig` (hlassets `Ctx::phys_response`): curves as raw keys, the UE
/// local-axis locks, falloff over distance (cm), random ranges, the mass curves at mass 0.
#[derive(Deserialize, Debug, Clone)]
pub struct PhysResponseJson {
    #[serde(default)]
    pub rotation: Option<CurveKeys>,
    #[serde(default)]
    pub translation: Option<CurveKeys>,
    #[serde(default)]
    pub add_rotation: Option<Vec<Option<CurveKeys>>>,
    #[serde(default)]
    pub add_translation: Option<Vec<Option<CurveKeys>>>,
    #[serde(default)]
    pub falloff: Option<CurveKeys>,
    #[serde(default)]
    pub locks: Vec<String>,
    #[serde(default)]
    pub random_rotation: Option<[f32; 3]>,
    #[serde(default = "one2")]
    pub random_magnitude: [f32; 2],
    #[serde(default = "one2")]
    pub random_time: [f32; 2],
    #[serde(default = "one")]
    pub magnitude_at_mass0: f32,
    #[serde(default = "one")]
    pub time_at_mass0: f32,
}

fn one() -> f32 {
    1.0
}
fn one2() -> [f32; 2] {
    [1.0, 1.0]
}

#[derive(Deserialize, Debug, Clone, Default)]
#[allow(dead_code)] // format fields
pub struct VfxSystemJson {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub emitters: Vec<EmitterJson>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[allow(dead_code)] // format fields
pub struct EmitterJson {
    #[serde(default)]
    pub emitter: Option<String>,
    #[serde(default)]
    pub renderer: String,
    #[serde(default)]
    pub material: Option<String>,
    #[serde(default)]
    pub sub_image: Option<[f32; 2]>,
    #[serde(default)]
    pub pivot_uv: Option<[f32; 2]>,
    #[serde(default)]
    pub alignment: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct WindJson {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub intensity: Option<f32>,
    #[serde(default)]
    pub speed: Option<f32>,
    #[serde(default)]
    pub weight: Option<f32>,
    #[serde(default)]
    pub max_wind_speed: Option<f32>,
    #[serde(default)]
    pub distant_only: Option<bool>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ObjectJson {
    pub id: String,
    #[serde(default)]
    pub class: String,
    pub family: String,
    pub t: Vec<f32>,
    #[serde(default)]
    pub parts: Vec<PartJson>,
    #[serde(default)]
    pub params: Value,
}

#[derive(Deserialize, Debug, Clone)]
#[allow(dead_code)] // format fields
pub struct PartJson {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub t: Vec<f32>,
    #[serde(default = "yes")]
    pub visible: bool,
    #[serde(default)]
    pub mesh: Option<String>,
    #[serde(default)]
    pub materials: Vec<Option<String>>,
    #[serde(default)]
    pub mids: Vec<Option<MidJson>>,
    #[serde(default)]
    pub collision: bool,
    #[serde(default)]
    pub in_level: bool,
    #[serde(default)]
    pub level_t: Option<Vec<f32>>,
    #[serde(default)]
    pub skeletal: Option<String>,
    #[serde(default)]
    pub anim: Option<String>,
    #[serde(default)]
    pub moves: bool,
    /// Spell ↔ world interactions (docs/design/spell-world-interactions.md): the object draws the
    /// part, but the tier's collider at `level_t` is not taken over (`worldfx` disables it when
    /// the server says the object is gone).
    #[serde(default)]
    pub keep_collider: bool,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[allow(dead_code)] // format fields
pub struct MidJson {
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub scalars: HashMap<String, f32>,
    #[serde(default)]
    pub vectors: HashMap<String, [f32; 4]>,
    #[serde(default)]
    pub textures: HashMap<String, String>,
}

fn yes() -> bool {
    true
}

/// A portrait that is a doorway (`gates::is_portrait_passage`: the Fat Lady).
fn is_portrait_door(o: &ObjectJson) -> bool {
    o.family == "painting" && crate::world::tier::gates::is_portrait_passage(&o.class)
}

/// The parts of a portrait hole that swing: the frame (its pivot is the hinge) and the painting.
pub(super) const PORTRAIT_LEAF: &str = "Frame";
pub(super) const PORTRAIT_PLANE: &str = "PaintingPlane";

/// RC84: HL swings the Fat Lady open as you walk up; exported as a painting it stood shut, its
/// level copy collided, and the Gryffindor common room had no way out. It becomes a door: the
/// frame is the leaf (`params.door.portrait`: `spawn_object` hangs the painting on it), both are
/// drawn by the object (the level's static copies are taken over), with the level copies'
/// materials (the painting's own background MID). Their collision is off on every side
/// (`gates::record_is_portrait_passage`). Returns how many.
pub(super) fn portrait_doors(objects: &mut [ObjectJson], level: Option<&Value>) -> usize {
    let mats_of = |source: &str| -> Option<Vec<Option<String>>> {
        let inst = level?.get("instances")?.as_array()?.iter().find(|i| i.get("source").and_then(Value::as_str) == Some(source))?;
        Some(inst.get("materials")?.as_array()?.iter().map(|m| m.as_str().map(str::to_owned)).collect())
    };
    let mut n = 0;
    for o in objects.iter_mut().filter(|o| is_portrait_door(o)) {
        o.family = "door".into();
        if !o.params.is_object() {
            o.params = Value::Object(Default::default());
        }
        if let Some(m) = o.params.as_object_mut() {
            m.insert("door".into(), serde_json::json!({ "leaf": PORTRAIT_LEAF, "portrait": true }));
        }
        let id = o.id.clone();
        for p in o.parts.iter_mut().filter(|p| p.name == PORTRAIT_LEAF || p.name == PORTRAIT_PLANE) {
            p.moves = true;
            p.collision = false;
            if let Some(m) = mats_of(&format!("{id}.{}", p.name)).filter(|m| m.iter().any(Option::is_some)) {
                p.materials = m;
            }
        }
        n += 1;
    }
    n
}

/// Everything read off disk for one layer (background task).
pub struct Loaded {
    pub json: ObjectsJson,
    /// Mesh key â†’ material slot names (from the pool sidecars).
    pub slots: HashMap<String, Vec<String>>,
    /// Mesh key â†’ collision shapes (sidecar `collision.shapes`) for parts that need colliders.
    pub shapes: HashMap<String, Vec<crate::world::colliders::Shape>>,
    /// Mesh key â†’ unit-scale base trimesh of a flying-stair `_COL` proxy whose sidecar has no
    /// simple shapes (HL's `_COL` meshes are complex-as-simple). Built here, off the main thread,
    /// from the pooled glb with `shared::worldcol` (the server builds the same proxy the same way).
    pub trimeshes: HashMap<String, avian3d::prelude::Collider>,
    /// Mesh key â†’ local bounds (min, max) from the sidecar.
    pub bounds: HashMap<String, (Vec3, Vec3)>,
    /// Material name â†’ its JSON (VFX / painting / wind materials the behaviours read).
    pub materials: HashMap<String, Value>,
    pub bytes: usize,
    pub ms: f32,
}

pub fn load(file: &Path, asset_dir: &Path) -> anyhow::Result<Loaded> {
    let t0 = std::time::Instant::now();
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    // Moving dungeon parts (`shared::movers`): a tier with a mover is rewritten so this layer draws
    // every moving piece itself (the level's static copies are taken over like a door leaf's).
    let mut json: ObjectsJson = if shared::movers::on() && [shared::movers::CONTROLLED, shared::movers::RAISE, shared::movers::PULL].iter().any(|c| text.contains(c)) {
        let mut v: Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        let level: Option<Value> = std::fs::read(file.with_file_name("level.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let n = shared::movers::augment(&mut v, level.as_ref());
        if n > 0 {
            info!("objects: {} moving part(s) in {}", n, file.display());
        }
        serde_json::from_value(v).with_context(|| format!("parsing {}", file.display()))?
    } else {
        serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?
    };
    if json.objects.iter().any(is_portrait_door) {
        let level: Option<Value> = std::fs::read(file.with_file_name("level.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let n = portrait_doors(&mut json.objects, level.as_ref());
        info!("objects: {n} portrait hole(s) swing open as doors in {}", file.display());
    }
    let mut slots = HashMap::new();
    let mut shapes = HashMap::new();
    let mut bounds = HashMap::new();
    for (key, m) in &json.meshes {
        let Some(sc) = &m.sidecar else { continue };
        let Ok(v) = std::fs::read_to_string(asset_dir.join(sc)).map_err(|_| ()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|_| ()))
        else {
            continue;
        };
        let s: Vec<String> = v
            .get("material_slots")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_owned()).collect())
            .unwrap_or_default();
        slots.insert(key.clone(), s);
        let v3 = |p: &str| -> Option<Vec3> {
            let a = v.pointer(p)?.as_array()?;
            let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
            Some(Vec3::new(f(0)?, f(1)?, f(2)?))
        };
        if let (Some(lo), Some(hi)) = (v3("/bounds/min"), v3("/bounds/max")) {
            bounds.insert(key.clone(), (lo, hi));
        }
        let sh: Vec<_> = v
            .pointer("/collision/shapes")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| crate::world::colliders::Shape::parse(x).ok()).collect())
            .unwrap_or_default();
        shapes.insert(key.clone(), sh);
    }
    // Flying-stair `_COL` proxies without simple shapes: their glb's trimesh (RC23, render-132 part
    // 5: shapes alone left every Grand Staircase flight without collision on both sides). Only the
    // staircase family's `_COL` parts; the direct world materialises a missing glb first.
    let mut trimeshes = HashMap::new();
    for key in json
        .objects
        .iter()
        .filter(|o| o.family == "staircase")
        .flat_map(|o| o.parts.iter())
        .filter_map(|p| p.mesh.as_deref())
        .filter(|m| m.to_ascii_uppercase().ends_with("_COL"))
    {
        if trimeshes.contains_key(key) || shapes.get(key).is_some_and(|s: &Vec<_>| !s.is_empty()) {
            continue;
        }
        let Some(glb) = json.meshes.get(key).map(|m| m.glb.as_str()).filter(|g| !g.is_empty()) else { continue };
        let path = asset_dir.join(glb);
        if !path.is_file()
            && let Err(e) = crate::world::direct::ensure_mesh_file(&path)
        {
            warn!("objects: stair proxy {key}: {e:#}");
        }
        match shared::worldcol::glb_trimesh_data(&path).map(|(v, i)| shared::worldcol::colliders::trimesh(v, i)) {
            Ok(Some(c)) => {
                trimeshes.insert(key.to_owned(), c);
            }
            Ok(None) => warn!("objects: stair proxy {key}: the glb has no triangles"),
            Err(e) => warn!("objects: stair proxy {key}: {e}"),
        }
    }
    // Materials the behaviours read directly (VFX renderers, billboard flames, painting canvases).
    let mut want: Vec<String> = json.vfx.values().flat_map(|s| s.emitters.iter().filter_map(|e| e.material.clone())).collect();
    for o in &json.objects {
        if let Some(v) = o.params.get("vfx").and_then(Value::as_array) {
            want.extend(v.iter().filter_map(|x| x.get("material").and_then(Value::as_str).map(str::to_owned)));
        }
    }
    let mut materials = HashMap::new();
    for m in want {
        if materials.contains_key(&m) {
            continue;
        }
        if let Ok(v) = std::fs::read_to_string(asset_dir.join("materials").join(format!("{m}.json")))
            .map_err(|_| ())
            .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|_| ()))
        {
            materials.insert(m, v);
        }
    }
    Ok(Loaded { json, slots, shapes, trimeshes, bounds, materials, bytes: text.len(), ms: t0.elapsed().as_secs_f32() * 1000.0 })
}

/// `[tx,ty,tz, qx,qy,qz,qw, sx,sy,sz]` â†’ Transform (same as level.json).
pub fn tf(t: &[f32]) -> Transform {
    crate::world::parse_tf(t).unwrap_or_default()
}

/// Material-JSON helpers (the merged parameter maps hlconv writes).
pub fn mat_scalar(m: &Value, name: &str) -> Option<f32> {
    m.get("scalars")?.get(name)?.get("value")?.as_f64().map(|x| x as f32)
}

pub fn mat_vector(m: &Value, name: &str) -> Option<[f32; 4]> {
    let a = m.get("vectors")?.get(name)?.get("value")?.as_array()?;
    let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32;
    Some([f(0), f(1), f(2), f(3)])
}

/// Object name (last path component) of a material's texture parameter.
pub fn mat_texture(m: &Value, name: &str) -> Option<String> {
    let p = m.get("textures")?.get(name)?.get("texture")?.as_str()?;
    Some(p.rsplit('/').next().unwrap_or(p).split('.').next().unwrap_or(p).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn door_curve_reaches_one() {
        // C_Door_Open from the retail pak.
        let c = CurveJson {
            keys: vec![
                (0.0, 0.0, 0.0629, 0.0629, "cubic".into()),
                (0.5, 0.9, 0.877, 0.877, "cubic".into()),
                (1.0, 1.0, 0.0424, 0.0424, "cubic".into()),
            ],
        };
        assert!(c.eval(0.0).abs() < 1e-4);
        assert!((c.eval(0.5) - 0.9).abs() < 1e-4);
        assert!((c.eval(1.0) - 1.0).abs() < 1e-4);
        assert!(c.eval(0.25) > 0.2 && c.eval(0.25) < 0.8);
    }

    /// RC84: the Fat Lady becomes a door whose frame is the leaf; both swinging parts are drawn by
    /// the object with the level copies' materials and never collide; other paintings are untouched.
    #[test]
    fn the_fat_lady_swings_open_as_a_door() {
        let id = "SUB_GryffindorCommonRoom_INT:ChildActor_GEN_VARIABLE_VFX_BP_PortraitPainting_FatLady_C_CAT_0";
        let part = |name: &str| serde_json::json!({"name": name, "type": "StaticMeshComponent", "t": [0, 0, 0, 0, 0, 0, 1], "mesh": "M", "collision": true, "in_level": true});
        let obj = |class: &str, id: &str| -> ObjectJson {
            serde_json::from_value(serde_json::json!({"id": id, "class": class, "family": "painting", "t": [0, 0, 0, 0, 0, 0, 1], "parts": [part("Frame"), part("PaintingPlane")], "params": {}})).unwrap()
        };
        let mut objects = vec![obj("VFX_BP_PortraitPainting_FatLady_C", id), obj("VFX_BP_AmbientPainting_Frame_C", "SUB_X:VFX_BP_AmbientPainting_Frame14")];
        let level = serde_json::json!({"instances": [{"source": format!("{id}.PaintingPlane"), "materials": ["VFX_MI_PaintingPlane_Base__midf2a82599"]}]});
        assert_eq!(portrait_doors(&mut objects, Some(&level)), 1);
        let fat = &objects[0];
        assert_eq!(fat.family, "door");
        assert_eq!(fat.params.pointer("/door/leaf").and_then(Value::as_str), Some(PORTRAIT_LEAF));
        assert!(fat.parts.iter().all(|p| p.moves && !p.collision));
        assert_eq!(fat.parts[1].materials, vec![Some("VFX_MI_PaintingPlane_Base__midf2a82599".to_owned())]);
        assert_eq!(objects[1].family, "painting");
        assert!(objects[1].parts.iter().all(|p| !p.moves && p.collision));
    }
}
