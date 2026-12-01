//! M4b (docs/design/M4b-enemies.md): HL's spawn volumes, the placed `DynamicObjectVolume`
//! actors. The game DB's `EncounterSpawnZones` (1,745 rows) names each volume by its
//! `DOVGUID` and says what may spawn there (count, melee / ranged, size cap, card cost),
//! but carries no position: the position lives only on the actor in its level. This sweep
//! finds every such actor in every umap and resolves its world transform the same way the
//! level loader does (component chain + HL's streaming placement).
//!
//! The sweep reads ~30k map headers once (uncached, so the provider's header cache doesn't
//! grow) and is cached as JSON by the caller ([`load_or_scan`]).
//!
//! Bandit camps (2026-10-21, docs/properties/env-escapes.md "Bandit camps"): HL's camps are `EncounterLocationCreator`
//! actors (`HS_AG_GC_S_1`, ...) whose spawners are ordinary `DynamicObjectVolume`s *renamed* after
//! their station (`HS_AG_GC_S_1_LOC_Patrol_1_DOV_0`) and whose encounters are renamed
//! `EncounterVolume`s (`HS_AG_GC_S_1_EV`). The export-name pre-filter used to miss every one of
//! them; a native `DynamicObjectVolume` / `EncounterVolume` class now admits an export whatever
//! its name. A camp spawner also carries its camp (`ScheduleSearchFilter`), its station
//! (`CurrentSchedule[0].ScheduleLocation`, a `Locations` row) and each group's placed
//! `SpawnLocations`.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, Xf};
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object, PackageHeader};

/// Bump when the record layout or the sweep's rules change (invalidates caches). v4 (rc144): the Pensieve tombs'
/// levels placed by their root ([`crate::worldindex::shared_levels`]). v5 (rc146): also the levels of a world whose
/// root moves some of them ([`crate::worldindex::root_placed_levels`]: Hogwarts_Dungeon_02's `_Tech` volumes).
pub const VERSION: u32 = 5;

/// One placed spawn volume.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Dov {
    /// The umap it is placed in.
    pub level: String,
    /// Actor name (`DynamicObjectVolume32`).
    pub name: String,
    /// Actor class (`DynamicObjectVolume`, `EncounterVolume`, ...).
    pub class: String,
    /// `DOVGUID` as HL's DB writes it (32 upper-case hex digits).
    pub guid: String,
    /// World centre, UE centimetres.
    pub center_ue: [f64; 3],
    pub yaw_deg: f64,
    /// Half extents (UE cm, `StoredVolumeExtents` × the actor's scale).
    pub extent_ue: [f64; 3],
    /// Players within this distance (cm) activate the volume (`TriggerDistance`).
    pub trigger_cm: f32,
    /// `ItemsToSpawn`, with their `SpawnGroups` actor counts.
    pub items: Vec<Item>,
    /// A camp spawner's camp (`ScheduleSearchFilter`, the `EncounterLocationCreator`'s name, e.g.
    /// `HS_AG_GC_S_1`); empty for an ordinary volume.
    #[serde(default)]
    pub camp: String,
    /// A camp spawner's station (`CurrentSchedule[0].ScheduleLocation`: a `Locations` row whose
    /// volume is the patrol area, e.g. `HS_AG_GC_S_1_LOC_Patrol_1`); empty otherwise.
    #[serde(default)]
    pub station: String,
}

/// One spawnable entry of a volume.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Item {
    /// `EnemyDefinition`, `CreatureDefinition`, `SpawnGroupDefinition`, ...
    pub ty: String,
    /// The row id in that table (`DW_Poacher_Grunt`, `Deer`, `WE_EnemyEncounter_Troll_Medium`).
    pub name: String,
    /// Actor count range (`MinActorCount` / `MaxActorCount`).
    pub min: u32,
    pub max: u32,
    /// The group's placed `SpawnLocations` (world centre, UE cm); empty = anywhere in the volume.
    #[serde(default)]
    pub points: Vec<[f64; 3]>,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    dovs: Vec<Dov>,
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::Name(s) | Value::Str(s) | Value::Text(s) => Some(s.clone()),
        Value::Guid(g) => Some(g.iter().map(|b| format!("{b:02X}")).collect()),
        _ => None,
    }
}

/// `ItemsToSpawn` with their `SpawnGroups` counts; `point` resolves a group's `SpawnLocations`
/// object reference to a world position (UE cm).
fn items_of(props: &Properties, point: &mut dyn FnMut(i32) -> Option<[f64; 3]>) -> Vec<Item> {
    // `SpawnGroups`: item name → its spawn rules (actor counts, placed spawn points).
    let mut counts: Vec<(String, u32, u32, Vec<[f64; 3]>)> = vec![];
    if let Some(Value::Map(m)) = props.get("SpawnGroups") {
        for (k, v) in m {
            let (Some(k), Some(s)) = (text(k), v.as_struct()) else { continue };
            let n = |f: &str| s.i32(f).unwrap_or(1).max(0) as u32;
            let points = s.array("SpawnLocations").unwrap_or(&[]).iter().filter_map(|v| v.as_object()).filter(|&i| i != 0).filter_map(&mut *point).collect();
            counts.push((k, n("MinActorCount"), n("MaxActorCount"), points));
        }
    }
    let mut out = vec![];
    for it in props.array("ItemsToSpawn").unwrap_or(&[]) {
        let Some(s) = it.as_struct() else { continue };
        let ty = s.get("ObjectType").and_then(text).unwrap_or_default();
        let obj = s.get("ObjectToSpawn").and_then(text).filter(|n| !n.is_empty() && n != "None");
        let group = s.get("GroupName").and_then(text).filter(|n| !n.is_empty() && n != "None");
        let Some(name) = obj.or(group.clone()) else { continue };
        let key = group.unwrap_or_else(|| name.clone());
        let (min, max, points) = counts.iter().find(|c| c.0.eq_ignore_ascii_case(&key) || c.0.eq_ignore_ascii_case(&name)).map_or((1, 1, vec![]), |c| (c.1, c.2.max(c.1), c.3.clone()));
        out.push(Item { ty, name, min, max, points });
    }
    out
}

/// Is export `i` of a native `DynamicObjectVolume` / `EncounterVolume` class (whatever the actor
/// is named: a bandit camp's renamed `*_DOV_0` / `*_EV`)? Only script classes are looked at, so
/// this never loads another package's header (the sweep's pass 1 stays uncached).
fn native_volume_class(p: &Provider, h: &PackageHeader, i: usize) -> bool {
    if !camp_volumes_on() {
        return false;
    }
    let c = h.exports[i].class;
    if c >> 62 != 1 {
        return false;
    }
    p.obj_name(p.resolve(h, c)).is_some_and(|n| is_volume_class(&n))
}

fn is_volume_class(n: &str) -> bool {
    n == "DynamicObjectVolume" || n == "EncounterVolume"
}

/// `OPENHL_BANDIT_CAMPS=0`: the sweep admits volumes by actor name only, as before (HL's bandit
/// camps' renamed spawners are not found and their camps stay empty). The cache file is shared,
/// so re-sweep (`openhl assets encounters --force`) after flipping it.
pub fn camp_volumes_on() -> bool {
    std::env::var("OPENHL_BANDIT_CAMPS").map_or(true, |v| v != "0")
}

/// Sweeps every map for `DynamicObjectVolume` actors.
pub fn scan(p: &Provider) -> Result<Vec<Dov>> {
    use rayon::prelude::*;
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, is_map)| *is_map).map(|(id, path, _)| (id, path.to_owned())).collect();
    // Pass 1 (parallel, uncached headers): which maps hold volumes, and which exports.
    let hits: Vec<(u64, String, Vec<u32>)> = maps
        .par_iter()
        .filter_map(|(id, path)| {
            let h = p.header_uncached(*id).ok()?;
            let idx: Vec<u32> = (0..h.exports.len())
                .filter(|&i| {
                    let e = &h.exports[i];
                    !e.is_template() && e.data_offset != u64::MAX && (e.name.contains("ObjectVolume") || e.name.contains("EncounterVolume") || native_volume_class(p, &h, i))
                })
                .filter(|&i| p.class_chain(&h, i).iter().any(|c| c.contains("DynamicObjectVolume") || c.contains("Encounter")))
                .map(|i| i as u32)
                .collect();
            (!idx.is_empty()).then(|| (*id, path.clone(), idx))
        })
        .collect();
    // Pass 2 (one gatherer: shared placement cache): transforms and properties.
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    // rc144 (v4): a level nothing else places, in a world with shared levels (the Pensieve tombs), is placed by
    // that world's root, as its tier is (`Pensieve_Tomb_2_Tech`'s `LevelTransform`). rc146 (v5): the same for a
    // world whose root moves some of its own levels (the hints of `shared_levels` cover both).
    let mut keys: Vec<String> = hits.iter().filter_map(|(_, level, _)| crate::worldindex::dungeon_key_for_level(level).filter(|k| p.package_id(&format!("{}/{k}", level.rsplit_once('/').map_or("", |d| d.0))).is_some())).collect();
    keys.sort();
    keys.dedup();
    let mut by_root = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    for k in keys {
        by_root.streamer_hints.extend(crate::worldindex::shared_levels(p, &k).1);
    }
    let mut out = vec![];
    for (pkg, level, idx) in hits {
        let mut placement = g.resolve_placement(&level, 0);
        let lower = level.to_ascii_lowercase();
        if by_root.streamer_hints.contains_key(&lower) && g.out.placement.get(&lower).is_some_and(Vec::is_empty) {
            placement = by_root.resolve_placement(&level, 0);
        }
        for i in idx {
            let r = ObjRef::Export { pkg, index: i };
            let Ok(o) = Object::load_ref(p, r) else { continue };
            let class = p.header(pkg).map(|h| p.class_name(&h, i as usize)).unwrap_or_default();
            let guid = o.props.get("DOVGUID").and_then(text).filter(|s| !s.is_empty()).unwrap_or_default();
            let root = g.prop_obj(r, "RootComponent").filter(|c| matches!(c, ObjRef::Export { .. }));
            let local = match root {
                Some(c) if g.obj(c).is_some() => g.component_level_xf(c, 0),
                _ => Xf::IDENTITY,
            };
            let world = Xf::compose(local, placement);
            let ext = o.props.vector("StoredVolumeExtents").map_or(D3::new(200.0, 200.0, 200.0), D3::from_f32);
            // A group's placed `SpawnLocations` (actors in this level): their root component's
            // world position, else the location the spawn tool stored on them.
            let header = p.header(pkg).ok();
            let mut point = |i: i32| -> Option<[f64; 3]> {
                let r = p.resolve_package_index(header.as_ref()?, i);
                if !matches!(r, ObjRef::Export { .. }) {
                    return None;
                }
                match g.prop_obj(r, "RootComponent").filter(|c| matches!(c, ObjRef::Export { .. })) {
                    Some(c) if g.obj(c).is_some() => Some(Xf::compose(g.component_level_xf(c, 0), placement).t.arr()),
                    _ => g.obj(r)?.props.vector("StoredVolumeLocation").map(|v| [v[0] as f64, v[1] as f64, v[2] as f64]),
                }
            };
            let items = items_of(&o.props, &mut point);
            let station = o
                .props
                .array("CurrentSchedule")
                .and_then(|a| a.first())
                .and_then(|v| v.as_struct())
                .and_then(|s| s.get("ScheduleLocation"))
                .and_then(text)
                .filter(|s| !s.is_empty() && s != "None")
                .unwrap_or_default();
            let camp = o.props.get("ScheduleSearchFilter").and_then(text).filter(|s| !s.is_empty() && s != "None").unwrap_or_default();
            out.push(Dov {
                level: level.clone(),
                name: o.name().to_owned(),
                class,
                guid: guid.to_ascii_uppercase(),
                center_ue: world.t.arr(),
                yaw_deg: world.r.yaw_deg(),
                extent_ue: ext.mul(world.s).arr().map(f64::abs),
                trigger_cm: o.props.f32("TriggerDistance").unwrap_or(0.0),
                items,
                camp,
                station,
            });
        }
    }
    out.sort_by(|a, b| a.guid.cmp(&b.guid).then(a.level.cmp(&b.level)));
    Ok(out)
}

/// The cached sweep at `cache`, or a fresh one (written there).
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<(Vec<Dov>, bool)> {
    if let Ok(bytes) = std::fs::read(cache)
        && let Ok(c) = serde_json::from_slice::<Cache>(&bytes)
        && c.version == VERSION
    {
        return Ok((c.dovs, true));
    }
    let dovs = scan(p)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, dovs: dovs.clone() })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((dovs, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::Property;

    fn prop(name: &str, value: Value) -> Property {
        Property { name: name.into(), array_index: 0, value }
    }

    fn strukt(props: Vec<Property>) -> Value {
        Value::Struct { ty: String::new(), props: Properties(props) }
    }

    /// A bandit camp's spawner (HL `HS_AG_GC_S_1_LOC_Patrol_1_DOV_0`): two groups, one with placed
    /// spawn points, counts from `SpawnGroups`.
    #[test]
    fn camp_items_carry_counts_and_points() {
        let item = |o: &str| strukt(vec![prop("ObjectType", Value::Str("EnemyDefinition".into())), prop("ObjectToSpawn", Value::Str(o.into())), prop("GroupName", Value::Str(o.into()))]);
        let group = |min: i64, max: i64, locs: Vec<i32>| {
            strukt(vec![
                prop("SpawnLocations", Value::Array(locs.into_iter().map(Value::Object).collect())),
                prop("MinActorCount", Value::Int(min)),
                prop("MaxActorCount", Value::Int(max)),
            ])
        };
        let props = Properties(vec![
            prop("ItemsToSpawn", Value::Array(vec![item("GoblinAssassin"), item("GoblinMage")])),
            prop(
                "SpawnGroups",
                Value::Map(vec![(Value::Name("GoblinAssassin".into()), group(1, 1, vec![7])), (Value::Name("GoblinMage".into()), group(2, 2, vec![8, 0, 9]))]),
            ),
        ]);
        let mut point = |i: i32| (i != 9).then_some([i as f64, 0.0, 0.0]);
        let items = items_of(&props, &mut point);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].name.as_str(), items[0].min, items[0].max), ("GoblinAssassin", 1, 1));
        assert_eq!(items[0].points, vec![[7.0, 0.0, 0.0]]);
        // A null reference (0) and an unresolvable one are dropped.
        assert_eq!((items[1].min, items[1].max), (2, 2));
        assert_eq!(items[1].points, vec![[8.0, 0.0, 0.0]]);
    }

    #[test]
    fn native_volume_classes() {
        assert!(is_volume_class("DynamicObjectVolume"));
        assert!(is_volume_class("EncounterVolume"));
        assert!(!is_volume_class("EncounterLocationCreator"));
        assert!(!is_volume_class("AmbientCreatureSpawnVolume"));
    }

    /// Caches written before the camp fields still parse (serde defaults).
    #[test]
    fn old_records_load() {
        let j = r#"{"level":"/Game/L","name":"DynamicObjectVolume3","class":"DynamicObjectVolume","guid":"AB","center_ue":[0,0,0],"yaw_deg":0,"extent_ue":[1,1,1],"trigger_cm":0,"items":[{"ty":"EnemyDefinition","name":"Wolf","min":1,"max":2}]}"#;
        let d: Dov = serde_json::from_str(j).unwrap();
        assert!(d.camp.is_empty() && d.station.is_empty() && d.items[0].points.is_empty());
    }
}
