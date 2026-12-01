//! Asset-gap audit (`openhl assets audit`, docs/design/asset-gaps.md): what HL places in the
//! levels around the castle against what the runtime world exports and the client draws, per
//! area, with the reasons and the names behind every gap.
//!
//! - **Coverage**: every world map of the install (castle, Hogsmeade, Overland) that no region of
//!   the world index streams, with its content and why it isn't streamed (World Composition
//!   layer, index skip, or nothing streams it).
//! - **Placement**: each region's detail levels gathered exactly like a tier export
//!   ([`crate::decode::level::Gatherer`] in audit mode): components placed, instances exported,
//!   instances the client never draws by design (`MM_Invisible`, volume fog), and every
//!   render-relevant skip by reason with its top names (decal materials, bent spline meshes,
//!   skeletal meshes, child-actor classes, meshes that fail to decode).
//! - **Decode** (`--decode`): every mesh the audited regions export, fully decoded (all LODs).
//!
//! Metadata only: nothing is written to the cache.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;

use crate::decode::level::{Gatherer, Options as LevelOptions};
use crate::decode::math::{D3, DQ, Xf};
use crate::provider::Provider;
use crate::worldindex::{Region, WorldIndex};
use crate::zen::ObjRef;

/// Skip reasons that hide content HL itself hides (expected, not gaps).
pub const HIDDEN_BY_HL: &[&str] = &["hidden_in_game", "not_visible", "render_in_main_pass_false", "below_killz", "hlod_lodactor", "decal_hidden"];

/// Skip reasons that leave HL render content out of the export (gaps).
pub const GAP_REASONS: &[&str] = &[
    "decal_component",
    "decal_no_material",
    "spline_mesh_bend_too_large",
    "spline_mesh_unparsed",
    "ism_without_instances",
    "no_static_mesh",
    "unresolvable_mesh",
    "mesh_decode_error",
    "text_render_component",
    "component:SkeletalMeshComponent",
    "component:PoseableMeshComponent",
    "component:CableComponent",
    "component:MaterialBillboardComponent",
    "component:InstancedSkinnedMeshComponent",
];

/// Render components another layer draws (objects / world FX / terrain), reported apart.
pub const OTHER_LAYERS: &[&str] = &["component:ParticleSystemComponent", "component:NiagaraComponent", "component:LandscapeComponent"];

/// Masters the client never draws by design (docs/design/render-performance.md, visuals.md). The
/// `MM_OL_[Coast_]VirtualTexturingPaths*` ribbons are HL's runtime-virtual-texture path painters,
/// never in its main pass (client `world/tier.rs` `VT_PATH_MASTER`, render lead v29).
const NEVER_DRAWN: &[&str] = &["MM_Invisible", "MM_VolFog_3D", "MM_WaterOccluder", "MM_OL_VirtualTexturingPaths", "MM_OL_Coast_VirtualTexturingPaths"];

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Region key / kind / area substrings to audit (empty = all).
    pub filters: Vec<String>,
    /// Names listed per reason.
    pub top: usize,
    /// Fully decode every exported mesh (all LODs).
    pub decode: bool,
    /// Skip the unreferenced-map coverage pass.
    pub no_coverage: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RegionReport {
    pub key: String,
    pub kind: String,
    pub area: String,
    pub levels: usize,
    /// Mesh instances + render components HL places (incl. the ones it hides itself).
    pub placed: usize,
    /// Instances written to the tier (level.json).
    pub exported: usize,
    /// Exported instances the client draws (exported minus never-drawn helper materials).
    pub spawned: usize,
    pub hidden_by_hl: usize,
    /// Gap reason → count.
    pub failed: BTreeMap<String, usize>,
    /// Other layers (objects / VFX / terrain) → count.
    pub other_layers: BTreeMap<String, usize>,
    /// Instances in this region's `_Tech` maps that are read for objects only (geometry not drawn).
    pub objects_only_geometry: usize,
    pub missing_levels: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AreaReport {
    pub area: String,
    pub regions: usize,
    pub levels: usize,
    pub placed: usize,
    pub exported: usize,
    pub spawned: usize,
    pub hidden_by_hl: usize,
    pub failed: BTreeMap<String, usize>,
    pub other_layers: BTreeMap<String, usize>,
    pub objects_only_geometry: usize,
    /// Reason → top names (name, count).
    pub top: BTreeMap<String, Vec<(String, usize)>>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct UnreferencedMap {
    pub map: String,
    /// Why no region streams it (`wc_layer:<layer>`, `index_skip:<why>`, `not_streamed`).
    pub reason: String,
    pub instances: usize,
    pub meshes: usize,
    pub lights: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DecodeFailure {
    pub mesh: String,
    pub error: String,
    pub instances: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub build: String,
    pub areas: Vec<AreaReport>,
    pub regions: Vec<RegionReport>,
    pub unreferenced: Vec<UnreferencedMap>,
    /// Reason → (maps, instances).
    pub unreferenced_by_reason: BTreeMap<String, (usize, usize)>,
    pub decode_checked: usize,
    pub decode_failures: Vec<DecodeFailure>,
    pub ms: f64,
}

/// Audit area of a region kind.
pub fn area_of(kind: &str) -> &'static str {
    match kind {
        "castle_wing" | "shell" => "castle_exterior",
        "interior" => "castle_interiors",
        "town" | "town_interior" => "hogsmeade",
        "overland_tile" => "overland_tiles",
        "feature" | "overland_interior" => "overland_features",
        "farfoliage" => "far_foliage",
        "global" => "global",
        "meal" => "castle_interiors",
        _ => "other",
    }
}

fn origin_of(ix: &WorldIndex) -> D3 {
    D3::new(ix.origin_ue_cm[0], ix.origin_ue_cm[1], ix.origin_ue_cm[2])
}

/// A gatherer set up like [`crate::export::world::RtWorld::ensure_tier`] for `r`'s `sources`.
fn gatherer_for<'p>(p: &'p Provider, ix: &WorldIndex, r: &Region, sources: &[String]) -> Gatherer<'p> {
    let opts = LevelOptions { world_mode: true, radius_cm: None, origin: origin_of(ix), no_placement: false };
    let mut g = Gatherer::new(p, opts);
    g.audit = true;
    g.streamer_hints = ix.hints();
    if (r.kind.starts_with("town") || r.kind == "meal")
        && let Some((t, q, s)) = r.streaming.first().and_then(|s| s.placement)
    {
        let x = Xf { t: D3::new(t[0], t[1], t[2]), r: DQ::new(q[0], q[1], q[2], q[3]), s: D3::new(s[0], s[1], s[2]) };
        for l in r.detail.iter().chain(&r.proxy).chain(&r.proxy_lod2) {
            g.set_placement(l, x);
        }
    }
    for s in sources {
        if let Some(sib) = ix.placement_like.get(&s.to_lowercase()) {
            let x = g.resolve_placement(sib, 0);
            g.set_placement(s, x);
        }
    }
    g
}

/// Material names along `m`'s parent chain (self first).
fn material_chain(g: &mut Gatherer, m: ObjRef, memo: &mut HashMap<ObjRef, Vec<String>>) -> Vec<String> {
    if let Some(v) = memo.get(&m) {
        return v.clone();
    }
    let mut out = vec![];
    let mut cur = m;
    for _ in 0..8 {
        let Some(n) = g.p.obj_name(cur) else { break };
        out.push(n);
        match g.prop_obj(cur, "Parent") {
            Some(next @ ObjRef::Export { .. }) if next != cur => cur = next,
            _ => break,
        }
    }
    memo.insert(m, out.clone());
    out
}

/// Skip reason → name → count.
type NameCounts = BTreeMap<String, BTreeMap<String, usize>>;

struct RegionOut {
    report: RegionReport,
    names: NameCounts,
    meshes: Vec<(String, usize)>,
}

fn audit_region(p: &Provider, ix: &WorldIndex, r: &Region) -> RegionOut {
    let area = area_of(&r.kind);
    let sources: Vec<String> = r.detail.clone();
    let mut g = gatherer_for(p, ix, r, &sources);
    for s in &sources {
        g.gather(s);
    }
    g.finish();
    let mut rep = RegionReport { key: r.key.clone(), kind: r.kind.clone(), area: area.to_owned(), levels: sources.len(), ..Default::default() };
    rep.missing_levels = g.out.missing.clone();
    // Exported / spawned.
    let mut memo: HashMap<ObjRef, Vec<String>> = HashMap::new();
    let mut never: HashMap<(String, Vec<Option<ObjRef>>), bool> = HashMap::new();
    let insts = std::mem::take(&mut g.out.instances);
    let mut per_mesh: HashMap<String, usize> = HashMap::new();
    for i in &insts {
        let n = i.world.len();
        if n == 0 {
            continue;
        }
        rep.exported += n;
        *per_mesh.entry(g.out.meshes.get(&i.mesh).map_or(i.mesh.clone(), |m| m.path.clone())).or_default() += n;
        let key = (i.mesh.clone(), i.overrides.clone());
        let hidden = match never.get(&key) {
            Some(h) => *h,
            None => {
                let slots: Vec<ObjRef> = g.out.meshes.get(&i.mesh).map(|m| m.slot_refs.clone()).unwrap_or_default();
                let mats: Vec<ObjRef> = (0..slots.len().max(i.overrides.len()))
                    .filter_map(|s| i.overrides.get(s).copied().flatten().or_else(|| slots.get(s).copied()))
                    .filter(|m| matches!(m, ObjRef::Export { .. }))
                    .collect();
                // Never drawn when every slot is a helper material.
                let h = !mats.is_empty() && mats.iter().all(|m| material_chain(&mut g, *m, &mut memo).iter().any(|c| NEVER_DRAWN.iter().any(|x| c.starts_with(x))));
                never.insert(key, h);
                h
            }
        };
        if !hidden {
            rep.spawned += n;
        }
    }
    // Deferred decals are exported as the decals.json layer (projector boxes).
    rep.exported += g.out.decals.len();
    rep.spawned += g.out.decals.len();
    for (k, v) in &g.out.skipped {
        if HIDDEN_BY_HL.contains(&k.as_str()) {
            rep.hidden_by_hl += v;
        } else if GAP_REASONS.contains(&k.as_str()) || k.starts_with("ism_instance_data_error") {
            *rep.failed.entry(k.clone()).or_default() += v;
        } else if OTHER_LAYERS.contains(&k.as_str()) {
            *rep.other_layers.entry(k.clone()).or_default() += v;
        }
    }
    rep.placed = rep.exported + rep.hidden_by_hl + rep.failed.values().sum::<usize>();
    let mut names = std::mem::take(&mut g.out.skipped_names);
    // `_Tech` maps read for objects only: their geometry is not drawn.
    if !r.objects_only.is_empty() {
        let mut gt = gatherer_for(p, ix, r, &r.objects_only);
        for s in &r.objects_only {
            gt.gather(s);
        }
        gt.finish();
        for i in &gt.out.instances {
            let n = i.world.len();
            if n == 0 {
                continue;
            }
            rep.objects_only_geometry += n;
            let name = gt.out.meshes.get(&i.mesh).map_or(i.mesh.clone(), |m| m.path.rsplit('/').next().unwrap_or(&m.path).to_owned());
            *names.entry("objects_only_geometry".into()).or_default().entry(name).or_default() += n;
        }
    }
    RegionOut { report: rep, names, meshes: per_mesh.into_iter().collect() }
}

/// Map path (lowercase) → why the index doesn't stream it.
fn unreferenced_reason(ix: &WorldIndex) -> (HashSet<String>, HashMap<String, String>) {
    let mut refd: HashSet<String> = HashSet::new();
    let mut why: HashMap<String, String> = HashMap::new();
    for r in &ix.regions {
        for l in r.detail.iter().chain(&r.proxy).chain(&r.proxy_lod2).chain(r.seasonal.values().flatten()).chain(r.seasonal_proxy.values().flatten()).chain(&r.objects_only) {
            refd.insert(l.to_ascii_lowercase());
        }
        for s in &r.skipped {
            let (lvl, reason) = s.split_once(' ').unwrap_or((s, ""));
            why.entry(lvl.to_ascii_lowercase()).or_insert_with(|| format!("index_skip:{}", reason.trim_matches(|c| c == '(' || c == ')')));
        }
    }
    for t in &ix.wc_tiles {
        why.entry(t.package.to_ascii_lowercase()).or_insert_with(|| format!("wc_layer:{}", t.layer));
    }
    // Dungeon worlds (`DungeonEntrances`): separate worlds the dungeons layer streams on entry; every
    // map under the folder named like the dungeon.
    for e in &ix.dungeon_entrances {
        let Some(key) = e.get("DungeonName").and_then(serde_json::Value::as_str) else { continue };
        let k = format!("/{}/", key.to_ascii_lowercase());
        why.insert(format!("dungeon:{k}"), format!("separate_world:{key}"));
    }
    (refd, why)
}

const WORLD_FOLDERS: &[&str] = &["/Game/Environment/Hogwarts/", "/Game/Environment/Hogsmeade/", "/Game/Levels/Overland/"];

fn coverage(p: &Provider, ix: &WorldIndex) -> Vec<UnreferencedMap> {
    let (refd, why) = unreferenced_reason(ix);
    let maps: Vec<String> = p
        .packages()
        .filter(|(_, path, m)| *m && WORLD_FOLDERS.iter().any(|f| path.starts_with(f)) && !refd.contains(&path.to_ascii_lowercase()))
        .map(|(_, path, _)| path.to_owned())
        .collect();
    let empty = Region::default();
    let mut out: Vec<UnreferencedMap> = maps
        .par_iter()
        .map(|m| {
            let mut g = gatherer_for(p, ix, &empty, std::slice::from_ref(m));
            g.audit = false;
            g.gather(m);
            UnreferencedMap {
                map: m.clone(),
                reason: why
                    .get(&m.to_ascii_lowercase())
                    .cloned()
                    .or_else(|| why.iter().find(|(k, _)| k.strip_prefix("dungeon:").is_some_and(|d| m.to_ascii_lowercase().contains(d))).map(|(_, v)| v.clone()))
                    .unwrap_or_else(|| "not_streamed".into()),
                instances: g.out.instances.iter().map(|i| i.world.len()).sum(),
                meshes: g.out.meshes.len(),
                lights: g.out.lights.len(),
            }
        })
        .collect();
    out.sort_by(|a, b| b.instances.cmp(&a.instances).then_with(|| a.map.cmp(&b.map)));
    out
}

/// Runs the audit over the index's regions (see the module docs).
pub fn run(p: &Provider, ix: &WorldIndex, build: &str, opts: &Options) -> Result<Report> {
    let t0 = std::time::Instant::now();
    let want = |r: &Region| {
        r.kind != "farfoliage"
            && (opts.filters.is_empty()
                || opts.filters.iter().any(|f| {
                    let f = f.to_ascii_lowercase();
                    r.key.contains(&f) || r.kind == f || area_of(&r.kind) == f
                }))
    };
    let regions: Vec<&Region> = ix.regions.iter().filter(|r| want(r)).collect();
    let outs: Vec<RegionOut> = regions.par_iter().map(|r| audit_region(p, ix, r)).collect();
    let mut areas: BTreeMap<String, (AreaReport, NameCounts)> = BTreeMap::new();
    let mut mesh_use: HashMap<String, usize> = HashMap::new();
    let mut report = Report { build: build.to_owned(), ..Default::default() };
    for o in outs {
        let r = &o.report;
        let (a, names) = areas.entry(r.area.clone()).or_insert_with(|| (AreaReport { area: r.area.clone(), ..Default::default() }, BTreeMap::new()));
        a.regions += 1;
        a.levels += r.levels;
        a.placed += r.placed;
        a.exported += r.exported;
        a.spawned += r.spawned;
        a.hidden_by_hl += r.hidden_by_hl;
        a.objects_only_geometry += r.objects_only_geometry;
        for (k, v) in &r.failed {
            *a.failed.entry(k.clone()).or_default() += v;
        }
        for (k, v) in &r.other_layers {
            *a.other_layers.entry(k.clone()).or_default() += v;
        }
        for (why, m) in o.names {
            let e = names.entry(why).or_default();
            for (n, c) in m {
                *e.entry(n).or_default() += c;
            }
        }
        for (m, n) in o.meshes {
            *mesh_use.entry(m).or_default() += n;
        }
        report.regions.push(o.report);
    }
    for (_, (mut a, names)) in areas {
        for (why, m) in names {
            if HIDDEN_BY_HL.contains(&why.as_str()) && why != "hidden_in_game" {
                continue;
            }
            let mut v: Vec<(String, usize)> = m.into_iter().collect();
            v.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
            v.truncate(opts.top.max(1));
            a.top.insert(why, v);
        }
        report.areas.push(a);
    }
    report.regions.sort_by(|a, b| b.failed.values().sum::<usize>().cmp(&a.failed.values().sum::<usize>()).then_with(|| a.key.cmp(&b.key)));
    if !opts.no_coverage {
        report.unreferenced = coverage(p, ix);
        for u in &report.unreferenced {
            let e = report.unreferenced_by_reason.entry(u.reason.clone()).or_default();
            e.0 += 1;
            e.1 += u.instances;
        }
    }
    if opts.decode {
        let meshes: Vec<(String, usize)> = mesh_use.into_iter().collect();
        report.decode_checked = meshes.len();
        let mut fails: Vec<DecodeFailure> = meshes
            .par_iter()
            .filter_map(|(m, n)| {
                let err = match crate::decode::splinemesh::decode(p, m) {
                    Err(e) => format!("{e:#}"),
                    Ok(sm) if sm.lods.is_empty() => "no LODs".into(),
                    Ok(sm) if sm.lods[0].indices.is_empty() || sm.lods[0].positions.is_empty() => "LOD0 empty".into(),
                    Ok(sm) => {
                        let slots = sm.materials.len() as i32;
                        match sm.lods.iter().flat_map(|l| &l.sections).find(|s| s.material_index < 0 || s.material_index >= slots) {
                            Some(s) => format!("section material index {} of {slots} slots", s.material_index),
                            None => return None,
                        }
                    }
                };
                Some(DecodeFailure { mesh: m.clone(), error: err, instances: *n })
            })
            .collect();
        fails.sort_by_key(|a| std::cmp::Reverse(a.instances));
        report.decode_failures = fails;
    }
    report.ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok(report)
}

/// Plain-text summary of a report.
pub fn summary(r: &Report, top: usize) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let _ = writeln!(s, "asset audit, build {} ({:.1} s)", r.build, r.ms / 1000.0);
    let _ = writeln!(s, "\n{:<18} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}", "area", "regions", "placed", "exported", "spawned", "hidden", "gaps", "tech_geo");
    for a in &r.areas {
        let gaps: usize = a.failed.values().sum();
        let _ = writeln!(s, "{:<18} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}", a.area, a.regions, a.placed, a.exported, a.spawned, a.hidden_by_hl, gaps, a.objects_only_geometry);
    }
    for a in &r.areas {
        let _ = writeln!(s, "\n== {} ==", a.area);
        let mut f: Vec<(&String, &usize)> = a.failed.iter().collect();
        f.sort_by(|x, y| y.1.cmp(x.1));
        for (k, v) in f {
            let names: Vec<String> = a.top.get(k).into_iter().flatten().take(top).map(|(n, c)| format!("{n} ({c})")).collect();
            let _ = writeln!(s, "  {v:>7} {k}: {}", names.join(", "));
        }
        if a.objects_only_geometry > 0 {
            let names: Vec<String> = a.top.get("objects_only_geometry").into_iter().flatten().take(top).map(|(n, c)| format!("{n} ({c})")).collect();
            let _ = writeln!(s, "  {:>7} objects_only_geometry (tech maps, not drawn): {}", a.objects_only_geometry, names.join(", "));
        }
        for (k, v) in &a.other_layers {
            let _ = writeln!(s, "  {v:>7} {k} (other layer)");
        }
    }
    if !r.unreferenced_by_reason.is_empty() {
        let _ = writeln!(s, "\n== unreferenced world maps (no region streams them) ==");
        let mut v: Vec<(&String, &(usize, usize))> = r.unreferenced_by_reason.iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1.1));
        for (k, (maps, inst)) in v {
            let ex: Vec<String> = r.unreferenced.iter().filter(|u| &u.reason == k && u.instances > 0).take(top.min(5)).map(|u| format!("{} ({})", u.map.rsplit('/').next().unwrap_or(&u.map), u.instances)).collect();
            let _ = writeln!(s, "  {inst:>7} instances in {maps:>4} maps  {k}: {}", ex.join(", "));
        }
    }
    if r.decode_checked > 0 {
        let _ = writeln!(s, "\n== mesh decode: {} checked, {} failed ==", r.decode_checked, r.decode_failures.len());
        for f in r.decode_failures.iter().take(top) {
            let _ = writeln!(s, "  {:>6} inst  {}: {}", f.instances, f.mesh, f.error);
        }
    }
    s
}

/// Regions of `ix` that hold a level (lowercase path).
pub fn regions_with_level<'a>(ix: &'a WorldIndex, level: &str) -> Vec<&'a str> {
    let l = level.to_ascii_lowercase();
    ix.regions
        .iter()
        .filter(|r| r.detail.iter().chain(&r.proxy).chain(&r.objects_only).any(|x| x.to_ascii_lowercase() == l))
        .map(|r| r.key.as_str())
        .collect()
}
