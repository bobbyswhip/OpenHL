//! HL's acoustic rooms (polish ledger "AkRoom reverb"): every `AkSpatialAudioVolume` actor is an
//! oriented brush box whose `LateReverb` component names a Wwise aux bus
//! (`/Game/WWise/AuxBus/IndoorHogwartsLarge`) and whose `Room` component carries a priority. The
//! client picks the room around the listener and drives its reverb send from the bus's own data
//! ([`crate::reverb`]). Same sweep shape as [`super::ambient_audio`].
//!
//! rc109 (room acoustics): the sweep also keeps what Wwise Spatial Audio uses to carry sound
//! between spaces: each volume's `Room` component (enabled, priority, `WallOcclusion` = the
//! transmission loss through its walls) and `LateReverb` send level, and every
//! `AkAcousticPortal` (the doorway's oriented box and its portal component's `InitialState`).
//! rc110: each portal also records the HL door actor (`BP_Door_Template*`, the objects layer's
//! `door` family) standing in it, so a doorway HL starts `Closed` with no door to open it (a
//! player walks straight through) is not left shut for good.
//! Unset properties take the Wwise UE integration's defaults (room and reverb enabled,
//! `WallOcclusion` 1, `SendLevel` 1, portal open): HL only ever serialises the other values.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, Xf};
use crate::props::Value;
use crate::provider::Provider;
use crate::zen::ObjRef;

/// Bump when the record layout or the sweep's rules change (invalidates caches).
pub const VERSION: u32 = 4;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Room {
    /// Aux bus short name (`IndoorHogwartsLarge`).
    pub bus: String,
    pub level: String,
    /// World position of the box centre, UE centimetres.
    pub ue: [f64; 3],
    /// UE quaternion (x, y, z, w) of the box.
    pub rot: [f64; 4],
    /// Half extents along the box's own axes, cm.
    pub half_cm: [f64; 3],
    pub priority: f32,
    /// rc109: the `Room` component is enabled (a Wwise room: it separates space). `false` = a
    /// reverb-only volume (HL turns the room off on 672 of 1,581).
    #[serde(default = "yes")]
    pub room: bool,
    /// The `Room` component's priority (where rooms overlap, the highest wins).
    #[serde(default)]
    pub room_priority: f32,
    /// `WallOcclusion`: transmission loss through this room's walls, 0 (none) ..1 (full).
    #[serde(default = "one")]
    pub wall_occlusion: f32,
    /// `LateReverb.SendLevel` (linear) and whether the late reverb is enabled.
    #[serde(default = "one")]
    pub send: f32,
    #[serde(default = "yes")]
    pub reverb: bool,
}

fn yes() -> bool {
    true
}

fn one() -> f32 {
    1.0
}

/// rc109: one `AkAcousticPortal` (a doorway between rooms, or between a room and outdoors).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Portal {
    pub level: String,
    pub name: String,
    /// Box centre (UE cm), rotation (x, y, z, w) and half extents (cm). Wwise: local X is the
    /// portal's front / back axis, Y and Z span the opening.
    pub ue: [f64; 3],
    pub rot: [f64; 4],
    pub half_cm: [f64; 3],
    /// The portal component's `InitialState` is `Closed`.
    pub closed: bool,
    /// rc110: the HL door actor (`<level>:<actor>`, as `objects.json` ids) standing in the
    /// portal's box (within [`DOOR_PAD_CM`]); `None` = an empty doorway.
    #[serde(default)]
    pub door: Option<String>,
}

/// A door this close to a portal's box (cm) stands in it (the client's door link uses the same).
pub const DOOR_PAD_CM: f64 = 120.0;

impl Portal {
    /// Whether UE point `p` (cm) is within `pad` of the box.
    pub fn near(&self, p: [f64; 3], pad: f64) -> bool {
        let q = crate::decode::math::DQ { x: self.rot[0], y: self.rot[1], z: self.rot[2], w: self.rot[3] };
        let l = q.conj().rotate(D3::new(p[0] - self.ue[0], p[1] - self.ue[1], p[2] - self.ue[2]));
        l.x.abs() <= self.half_cm[0] + pad && l.y.abs() <= self.half_cm[1] + pad && l.z.abs() <= self.half_cm[2] + pad
    }
}

impl Room {
    /// Whether the UE-space point `p` (cm) is inside the box.
    pub fn contains(&self, p: [f64; 3]) -> bool {
        let q = crate::decode::math::DQ { x: self.rot[0], y: self.rot[1], z: self.rot[2], w: self.rot[3] };
        let d = D3::new(p[0] - self.ue[0], p[1] - self.ue[1], p[2] - self.ue[2]);
        let l = q.conj().rotate(d);
        l.x.abs() <= self.half_cm[0] && l.y.abs() <= self.half_cm[1] && l.z.abs() <= self.half_cm[2]
    }

    pub fn volume(&self) -> f64 {
        8.0 * self.half_cm[0] * self.half_cm[1] * self.half_cm[2]
    }
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    rooms: Vec<Room>,
    #[serde(default)]
    portals: Vec<Portal>,
    /// rc111: how many streaming hints placed the sweep ([`streamer_hints`]); 0 = none.
    #[serde(default)]
    hints: usize,
}

/// rc111: which map streams which (lower-case level path -> its streamer), from the Overland's
/// world index (`<rt>/index.json` `streamer_of`), so a level HL streams in with a transform
/// (the Grand Staircase, the Restricted Library, every Hogsmeade shop interior: 32 levels) is
/// placed where HL places it. Without them the sweep left those levels' rooms and portals at
/// their own local coordinates, kilometres from the castle. Empty when the index is not built.
pub fn streamer_hints(rt: &Path) -> std::collections::HashMap<String, String> {
    let Some(v) = std::fs::read(rt.join("index.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return Default::default() };
    v.get("streamer_of").and_then(|m| m.as_object()).map_or_else(Default::default, |m| m.iter().filter_map(|(k, v)| Some((k.to_ascii_lowercase(), v.as_str()?.to_owned()))).collect())
}

/// Sweeps every map for acoustic rooms (every `AkSpatialAudioVolume` that is a room or names a
/// late-reverb bus; `bus` is empty when it names none) and acoustic portals.
pub fn scan(p: &Provider) -> Result<(Vec<Room>, Vec<Portal>)> {
    scan_placed(p, Default::default())
}

/// [`scan`] with the world index's streaming hints ([`streamer_hints`]).
pub fn scan_placed(p: &Provider, hints: std::collections::HashMap<String, String>) -> Result<(Vec<Room>, Vec<Portal>)> {
    use rayon::prelude::*;
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, is_map)| *is_map).map(|(id, path, _)| (id, path.to_owned())).collect();
    let hits: Vec<(u64, String, Vec<u32>)> = maps
        .par_iter()
        .filter_map(|(id, path)| {
            let h = p.header_uncached(*id).ok()?;
            let idx: Vec<u32> = (0..h.exports.len())
                .filter(|&i| {
                    let e = &h.exports[i];
                    let c = p.class_name(&h, i);
                    !e.is_template() && e.data_offset != u64::MAX && (matches!(c.as_str(), "AkSpatialAudioVolume" | "AkAcousticPortal") || c.starts_with("BP_Door_Template"))
                })
                .map(|i| i as u32)
                .collect();
            (!idx.is_empty()).then(|| (*id, path.clone(), idx))
        })
        .collect();
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    g.streamer_hints = hints;
    let mut out = vec![];
    let mut portals = vec![];
    let mut doors: Vec<(String, [f64; 3])> = vec![];
    for (pkg, level, idx) in hits {
        let placement = g.resolve_placement(&level, 0);
        let level_name = level.rsplit('/').next().unwrap_or(&level).to_owned();
        let h = p.header_uncached(pkg)?;
        for i in idx {
            let r = ObjRef::Export { pkg, index: i };
            if g.obj(r).is_none() {
                continue;
            }
            let cls = p.class_name(&h, i as usize);
            if cls.starts_with("BP_Door_Template") {
                // The door actor's root (the objects layer's door position).
                if let Some(root) = g.prop_obj(r, "RootComponent").filter(|x| matches!(x, ObjRef::Export { .. }))
                    && g.obj(root).is_some()
                {
                    let w = Xf::compose(g.component_level_xf(root, 0), placement);
                    doors.push((format!("{level_name}:{}", h.exports[i as usize].name), w.t.arr()));
                }
                continue;
            }
            if cls == "AkAcousticPortal" {
                let comp = g.prop_obj(r, "Portal").filter(|x| matches!(x, ObjRef::Export { .. }));
                let state = comp.and_then(|c| g.prop(c, "InitialState", |_, v| v.as_name().map(str::to_owned)));
                let Some((ue, rot, half_cm)) = brush_box(&mut g, r, placement) else { continue };
                let closed = state.is_some_and(|s| s.ends_with("Closed"));
                portals.push(Portal { level: level_name.clone(), name: h.exports[i as usize].name.clone(), ue, rot, half_cm, closed, door: None });
                continue;
            }
            let Some(late) = g.prop_obj(r, "LateReverb").filter(|x| matches!(x, ObjRef::Export { .. })) else { continue };
            let bus = g.prop_obj(late, "AuxBus").or_else(|| g.prop_obj(late, "AuxBusManual")).and_then(|b| p.obj_package_path(b));
            let bus = bus.and_then(|b| b.rsplit('/').next().map(str::to_owned)).unwrap_or_default();
            let priority = g.prop_f32(late, "Priority").unwrap_or(0.0);
            let send = g.prop_f32(late, "SendLevel").unwrap_or(1.0);
            let reverb = g.prop_bool(late, "bEnable").unwrap_or(true) && !bus.is_empty();
            let rc = g.prop_obj(r, "Room").filter(|x| matches!(x, ObjRef::Export { .. }));
            let (room, room_priority, wall_occlusion) = match rc {
                Some(c) => (g.prop_bool(c, "bEnable").unwrap_or(true), g.prop_f32(c, "Priority").unwrap_or(0.0), g.prop_f32(c, "WallOcclusion").unwrap_or(1.0)),
                None => (false, 0.0, 1.0),
            };
            if bus.is_empty() && !room {
                continue;
            }
            let Some((ue, rot, half_cm)) = brush_box(&mut g, r, placement) else { continue };
            out.push(Room { bus, level: level_name.clone(), ue, rot, half_cm, priority, room, room_priority, wall_occlusion, send, reverb });
        }
    }
    out.sort_by(|a, b| (a.level.as_str(), a.bus.as_str(), a.ue[0].to_bits(), a.ue[1].to_bits()).cmp(&(b.level.as_str(), b.bus.as_str(), b.ue[0].to_bits(), b.ue[1].to_bits())));
    out.dedup();
    portals.sort_by(|a, b| (a.level.as_str(), a.name.as_str(), a.ue[0].to_bits()).cmp(&(b.level.as_str(), b.name.as_str(), b.ue[0].to_bits())));
    portals.dedup();
    for q in &mut portals {
        q.door = doors.iter().filter(|(_, at)| q.near(*at, DOOR_PAD_CM)).min_by(|a, b| dist2(a.1, q.ue).total_cmp(&dist2(b.1, q.ue))).map(|d| d.0.clone());
    }
    Ok((out, portals))
}

fn dist2(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// A brush volume actor's oriented box in the world: (centre UE cm, rotation quaternion, half
/// extents cm), from its root brush component's convex hull (actor-local AABB, scaled).
pub(crate) fn brush_box(g: &mut Gatherer, actor: ObjRef, placement: Xf) -> Option<([f64; 3], [f64; 4], [f64; 3])> {
    let root = g.prop_obj(actor, "RootComponent").filter(|x| matches!(x, ObjRef::Export { .. }))?;
    g.obj(root)?;
    let w = Xf::compose(g.component_level_xf(root, 0), placement);
    let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
    if let Some(bs) = g.prop_obj(root, "BrushBodySetup").and_then(|b| g.obj(b))
        && let Some(agg) = bs.props.strukt("AggGeom")
    {
        for cv in agg.array("ConvexElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            for v in cv.array("VertexData").unwrap_or(&[]).iter().filter_map(Value::as_vector) {
                let q = D3::from_f32(v);
                lo = lo.min(q);
                hi = hi.max(q);
            }
        }
    }
    if lo.x > hi.x {
        return None;
    }
    let mid = D3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, (lo.z + hi.z) * 0.5);
    let centre = w.apply(mid);
    let half = [(hi.x - lo.x) * 0.5 * w.s.x.abs(), (hi.y - lo.y) * 0.5 * w.s.y.abs(), (hi.z - lo.z) * 0.5 * w.s.z.abs()];
    Some((centre.arr(), [w.r.x, w.r.y, w.r.z, w.r.w], half))
}

/// The cached sweep at `cache`, or a fresh one (written there): rooms and portals.
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<((Vec<Room>, Vec<Portal>), bool)> {
    if let Some(r) = load_cached(cache) {
        return Ok((r, true));
    }
    let hints = cache.parent().map(streamer_hints).unwrap_or_default();
    let n = hints.len();
    let (rooms, portals) = scan_placed(p, hints)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, rooms: rooms.clone(), portals: portals.clone(), hints: n })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok(((rooms, portals), false))
}

/// The cached sweep (rooms, portals) if it is current.
pub fn load_cached(cache: &Path) -> Option<(Vec<Room>, Vec<Portal>)> {
    let c = serde_json::from_slice::<Cache>(&std::fs::read(cache).ok()?).ok()?;
    // rc111: swept before the world index existed: again, now that it can place every level.
    let unplaced = c.hints == 0 && cache.with_file_name("index.json").exists();
    (c.version == VERSION && !unplaced).then_some((c.rooms, c.portals))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_box_contains() {
        // 90 degrees about Z: local X now points along world Y.
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let r = Room { bus: "X".into(), level: "L".into(), ue: [100.0, 0.0, 0.0], rot: [0.0, 0.0, s, s], half_cm: [500.0, 100.0, 100.0], priority: 0.0, room: true, room_priority: 0.0, wall_occlusion: 1.0, send: 1.0, reverb: true };
        assert!(r.contains([100.0, 400.0, 0.0]));
        assert!(!r.contains([400.0, 0.0, 0.0]));
        assert!(r.volume() > 0.0);
    }

    #[test]
    fn old_records_take_the_wwise_defaults() {
        let j = r#"{"bus":"B","level":"L","ue":[0,0,0],"rot":[0,0,0,1],"half_cm":[1,1,1],"priority":2}"#;
        let r: Room = serde_json::from_str(j).unwrap();
        assert!(r.room && r.reverb);
        assert_eq!((r.wall_occlusion, r.send), (1.0, 1.0));
    }

    #[test]
    fn a_door_within_the_pad_stands_in_the_portal() {
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let p = Portal { level: "L".into(), name: "P".into(), ue: [0.0, 0.0, 0.0], rot: [0.0, 0.0, s, s], half_cm: [20.0, 80.0, 120.0], closed: true, door: None };
        // Local Y (80 cm) lies along world -X after the turn: a door pivot at the jamb is in it.
        assert!(p.near([80.0 + DOOR_PAD_CM - 1.0, 0.0, -120.0], DOOR_PAD_CM));
        assert!(!p.near([80.0 + DOOR_PAD_CM + 1.0, 0.0, 0.0], DOOR_PAD_CM));
        // An old record (no `door`) reads as an empty doorway.
        let j = r#"{"level":"L","name":"P","ue":[0,0,0],"rot":[0,0,0,1],"half_cm":[1,1,1],"closed":true}"#;
        assert_eq!(serde_json::from_str::<Portal>(j).unwrap().door, None);
    }
}
