//! World events (docs/design/polish-ledger.md "World life"): HL's `DT_WorldEventDataTable`, the scheduler's
//! rule book. Each row says which event map runs, at which `BP_WorldEventLocator`s (by descriptor tag), how
//! often, under which conditions (`DA_WE_NighttimeOnly`, `DA_WE_NotRaining`, ...) and how long it rests
//! afterwards. Small enough to export whole; cached as JSON next to `encounters.json` by [`load_or_build`].

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::decode::datatable;
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::Object;

/// Bump when the record layout changes (invalidates caches).
pub const VERSION: u32 = 2;

const TABLE: &str = "/Game/Levels/WorldEvents/DataAssets/DT_WorldEventDataTable";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct WorldEvent {
    /// Row name (`WE_ANIMALS_CHICKENS`).
    pub name: String,
    pub description: String,
    /// `FUNCTIONAL`, `WIP`, ... (`EProductionStatus`).
    pub status: String,
    /// The event level's leaf name (`WE_HM_Chickens`); empty when the row has none.
    pub map: String,
    /// The event map's full package path (`/Game/Levels/WorldEvents/LevelsToCook/...`).
    #[serde(default)]
    pub map_path: Option<String>,
    /// `NumberOfAllowedActiveInstances` (-1 = unlimited).
    pub instances: i32,
    pub persistent: bool,
    pub repeatable: bool,
    /// `EventCooldownTime` and the locator override, seconds.
    pub cooldown_s: f64,
    pub override_locator_cooldown: bool,
    pub locator_cooldown_s: f64,
    /// `PercentChanceOfBeingSelected` (0..100).
    pub chance: f32,
    /// A locator must carry all of these `LocationDescriptors` (almost always exactly one).
    pub required: Vec<String>,
    pub denied: Vec<String>,
    /// `StartTriggerTag` (a socket tag that starts the event when the player enters it); empty = starts on stream-in.
    pub start_trigger: String,
    /// `Conditions` data assets' leaf names (`DA_WE_NighttimeOnly`).
    pub conditions: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    events: Vec<WorldEvent>,
}

fn duration_s(p: &Properties, name: &str) -> f64 {
    let Some(s) = p.strukt(name) else { return 0.0 };
    let n = |f: &str| s.i32(f).unwrap_or(0) as f64;
    n("Days") * 86_400.0 + n("Hours") * 3_600.0 + n("Minutes") * 60.0 + n("Seconds")
}

fn names(p: &Properties, name: &str) -> Vec<String> {
    match p.get(name) {
        Some(Value::Names(n)) => n.clone(),
        _ => vec![],
    }
}

fn leaf(path: &str) -> String {
    let p = path.split('.').next().unwrap_or(path);
    p.rsplit('/').next().unwrap_or(p).to_owned()
}

/// Every row of the table.
pub fn build(p: &Provider) -> Result<Vec<WorldEvent>> {
    let h = p.header_by_path(TABLE).context("DT_WorldEventDataTable")?;
    let owner = Object::load(p, h.clone(), h.main_export().context("data table has no exports")?)?;
    let mut out = vec![];
    for (name, row) in datatable::rows(p, TABLE)? {
        let tag = |f: &str| row.strukt(f).and_then(|s| s.name("TagName")).filter(|t| *t != "None").unwrap_or_default().to_owned();
        let conditions = row
            .array("Conditions")
            .unwrap_or(&[])
            .iter()
            .filter_map(|v| v.as_object())
            .filter_map(|i| {
                let r = owner.resolve(p, i);
                p.obj_package_path(r).map(|s| leaf(&s))
            })
            .collect();
        out.push(WorldEvent {
            description: row.get("EventDescription").and_then(|v| match v {
                Value::Str(s) | Value::Text(s) | Value::Name(s) => Some(s.clone()),
                _ => None,
            }).unwrap_or_default(),
            status: row.name("ProductionStatus").map(|s| s.rsplit("::").next().unwrap_or(s).to_owned()).unwrap_or_default(),
            map: row.soft("WorldEvent").map(leaf).unwrap_or_default(),
            map_path: row.soft("WorldEvent").map(|s| s.split('.').next().unwrap_or(s).to_owned()),
            instances: row.i32("NumberOfAllowedActiveInstances").unwrap_or(-1),
            persistent: row.bool("bPersistentEvent").unwrap_or(false),
            repeatable: row.bool("bRepeatable").unwrap_or(true),
            cooldown_s: duration_s(&row, "EventCooldownTime"),
            override_locator_cooldown: row.bool("bOverrideLocatorCooldown").unwrap_or(false),
            locator_cooldown_s: duration_s(&row, "LocatorCooldownOverride"),
            chance: row.i32("PercentChanceOfBeingSelected").map_or(100.0, |c| c as f32),
            required: names(&row, "LocationRequiredDescriptors"),
            denied: names(&row, "LocationDeniedDescriptors"),
            start_trigger: tag("StartTriggerTag"),
            conditions,
            name,
        });
    }
    Ok(out)
}

pub fn load_cached(cache: &Path) -> Option<Vec<WorldEvent>> {
    let c: Cache = serde_json::from_slice(&std::fs::read(cache).ok()?).ok()?;
    (c.version == VERSION).then_some(c.events)
}

/// The cached table, or one built from the install and cached. Returns `(events, cached)`.
pub fn load_or_build(p: &Provider, cache: &Path) -> Result<(Vec<WorldEvent>, bool)> {
    if let Some(e) = load_cached(cache) {
        return Ok((e, true));
    }
    let events = build(p)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&Cache { version: VERSION, events: events.clone() })?).with_context(|| format!("writing {}", cache.display()))?;
    Ok((events, false))
}
