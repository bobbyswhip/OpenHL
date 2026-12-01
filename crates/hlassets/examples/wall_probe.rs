//! Dev probe for invisible walls (docs/design/asset-gaps.md, "Invisible walls: gated blockers"):
//! - `exports <package> <substr>`: exports whose name contains `substr` (index, class chain, outer);
//! - `comp <package> <export index>`: a component's render / collision flags and its owner actor's
//!   flags and tags, plus every export in the package that refers to the owner actor;
//! - `census [region substr]`: every blocker and collision-only / engine-shape collider the world
//!   export keeps (per region detail tier, as `export::world` gathers it), one TSV line each with
//!   the level, actor, class, tags, layers, hidden / collision flags and the gate verdict
//!   (`decode::level::blocker_gate`).
//!
//! Read-only: the HL install plus the cached world index.
use std::collections::BTreeMap;

use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::D3;
use hlassets::provider::Provider;
use hlassets::props::Value;
use hlassets::zen::ObjRef;

fn names(g: &mut Gatherer, r: ObjRef, prop: &str) -> Vec<String> {
    g.prop(r, prop, |_, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_name().map(str::to_owned)).collect::<Vec<_>>())).unwrap_or_default()
}

fn flags(g: &mut Gatherer, r: ObjRef, keys: &[&str]) -> String {
    let mut s = vec![];
    for k in keys {
        if let Some(b) = g.prop_bool(r, k) {
            s.push(format!("{k}={b}"));
        }
    }
    s.join(" ")
}

const COMP_FLAGS: &[&str] = &["bHiddenInGame", "bVisible", "bRenderInMainPass", "CastShadow", "bCastHiddenShadow", "bUseDefaultCollision", "bGenerateOverlapEvents", "bAffectDynamicIndirectLighting"];
const ACTOR_FLAGS: &[&str] = &["bHidden", "bActorEnableCollision", "bIsEditorOnlyActor", "bStartActive", "bEnabled", "bStartEnabled", "bActive"];

fn body(g: &mut Gatherer, r: ObjRef) -> String {
    let Some(b) = g.prop_struct(r, "BodyInstance") else { return "body=default".into() };
    let enabled = b.name("CollisionEnabled").unwrap_or("").to_owned();
    let profile = b.name("CollisionProfileName").unwrap_or("").to_owned();
    let pawn = b
        .strukt("CollisionResponses")
        .and_then(|c| c.array("ResponseArray"))
        .and_then(|a| a.iter().filter_map(Value::as_struct).find(|x| x.name("Channel") == Some("Pawn")).and_then(|x| x.name("Response").map(str::to_owned)))
        .unwrap_or_default();
    format!("enabled={enabled} profile={profile} pawn={pawn}")
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    match args.first().map(String::as_str).unwrap_or("") {
        "exports" => {
            let h = p.header_by_path(&args[1])?;
            let want = args.get(2).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if !e.name.to_ascii_lowercase().contains(&want) {
                    continue;
                }
                let outer = p.resolve(&h, e.outer);
                println!("#{i} {} [{}] outer {:?} {}", e.name, p.class_chain(&h, i).join("<"), outer, p.obj_name(outer).unwrap_or_default());
            }
        }
        "comp" => {
            let h = p.header_by_path(&args[1])?;
            let i: usize = args[2].parse()?;
            let opts = Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: true };
            let mut g = Gatherer::new(&p, opts);
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let mesh = g.prop_obj(r, "StaticMesh").and_then(|m| p.obj_package_path(m)).unwrap_or_default();
            let mats: Vec<String> = g
                .prop(r, "OverrideMaterials", |o, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_object().map(|i| o.resolve(&p, i))).collect::<Vec<_>>()))
                .unwrap_or_default()
                .into_iter()
                .map(|m| p.obj_package_path(m).unwrap_or_default())
                .collect();
            println!("comp #{i} {} [{}] mesh {mesh} mats {mats:?}", h.exports[i].name, p.class_chain(&h, i).join("<"));
            println!("  {} | {} | tags {:?}", flags(&mut g, r, COMP_FLAGS), body(&mut g, r), names(&mut g, r, "ComponentTags"));
            let x = g.component_level_xf(r, 0);
            println!("  level xf t {:?} s {:?}", x.t, x.s);
            let actor = p.resolve(&h, h.exports[i].outer);
            if let ObjRef::Export { index, .. } = actor {
                println!("actor #{index} {} [{}] {} | tags {:?} layers {:?}", p.obj_name(actor).unwrap_or_default(), p.class_chain(&h, index as usize).join("<"), flags(&mut g, actor, ACTOR_FLAGS), names(&mut g, actor, "Tags"), names(&mut g, actor, "Layers"));
                // Who refers to the actor (level script, mission / state actors, sequences)?
                let mut refs: BTreeMap<String, usize> = BTreeMap::new();
                for j in 0..h.exports.len() {
                    if j == index as usize || p.resolve(&h, h.exports[j].outer) == actor || h.exports[j].is_template() {
                        continue;
                    }
                    let Ok(bytes) = p.export_bytes(&h, j) else { continue };
                    let needle = (index as i32 + 1).to_le_bytes();
                    if bytes.windows(4).any(|w| w == needle) {
                        *refs.entry(format!("{} [{}]", h.exports[j].name, p.class_name(&h, j))).or_default() += 1;
                    }
                }
                println!("  exports whose bytes hold the actor's package index (rough): {refs:?}");
            }
        }
        "census" => {
            let want = args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let ix_path = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?.join("index.json");
            let ix: hlassets::worldindex::WorldIndex = serde_json::from_slice(&std::fs::read(ix_path)?)?;
            let o = ix.origin_ue_cm;
            let origin = D3::new(o[0], o[1], o[2]);
            println!("region\tlevel\tactor\tcomp\tclass\tverdict\tcentre_bevy\tsize_m\tactor_tags\tcomp_tags\tactor_flags\tcomp_flags\tbody\tactor_props\trefs");
            let mut done = std::collections::HashSet::new();
            for r in &ix.regions {
                if !r.key.contains(&want) {
                    continue;
                }
                let mut levels: Vec<String> = r.detail.clone();
                for v in r.seasonal.values() {
                    levels.extend(v.iter().cloned());
                }
                let opts = Options { world_mode: true, radius_cm: None, origin, no_placement: false };
                let mut g = Gatherer::new(&p, opts);
                g.audit = true;
                g.streamer_hints = ix.hints();
                for l in &levels {
                    if !done.insert(l.to_ascii_lowercase()) {
                        continue;
                    }
                    let before = g.out.blockers.len();
                    let before_gated = g.out.gated_blockers.len();
                    g.gather(l);
                    let Ok(h) = p.header_by_path(l) else { continue };
                    let fresh: Vec<_> = g.out.blockers[before..].iter().map(|b| (b.clone(), "keep".to_owned())).chain(g.out.gated_blockers[before_gated..].iter().map(|(b, why)| (b.clone(), format!("drop:{why}")))).collect();
                    for (b, verdict) in fresh {
                        let (lo, hi) = b.world_aabb();
                        let c = lo.add(hi).scale(0.5).sub(origin);
                        let sz = hi.sub(lo).scale(0.01);
                        let comp_name = b.source.rsplit('.').next().unwrap_or("").to_owned();
                        let actor_name = b.actor.clone();
                        let actor_i = (0..h.exports.len()).find(|&i| h.exports[i].name == actor_name && !h.exports[i].is_template());
                        let comp_i = actor_i.and_then(|ai| (0..h.exports.len()).find(|&i| h.exports[i].name == comp_name && p.resolve(&h, h.exports[i].outer) == ObjRef::Export { pkg: h.id, index: ai as u32 }));
                        let (mut atags, mut ctags, mut af, mut cf, mut bd, mut aprops, mut refs) = Default::default();
                        if let Some(ai) = actor_i {
                            let ar = ObjRef::Export { pkg: h.id, index: ai as u32 };
                            atags = format!("{:?}", names(&mut g, ar, "Tags"));
                            af = flags(&mut g, ar, ACTOR_FLAGS);
                            if let Some(o) = g.obj(ar) {
                                aprops = o
                                    .props
                                    .0
                                    .iter()
                                    .filter(|p| !matches!(p.name.as_str(), "RootComponent" | "Tags" | "BlueprintCreatedComponents" | "InstanceComponents" | "ActorLabel"))
                                    .map(|p| match &p.value {
                                        Value::Bool(b) => format!("{}={b}", p.name),
                                        Value::Name(n) | Value::Str(n) | Value::Text(n) => format!("{}={n}", p.name),
                                        Value::Int(i) => format!("{}={i}", p.name),
                                        Value::Float(f) => format!("{}={f}", p.name),
                                        Value::Object(i) => format!("{}=@{i}", p.name),
                                        _ => p.name.clone(),
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" ");
                            }
                            let mut n = 0;
                            let needle = (ai as i32 + 1).to_le_bytes();
                            for j in 0..h.exports.len() {
                                if j == ai || p.resolve(&h, h.exports[j].outer) == (ObjRef::Export { pkg: h.id, index: ai as u32 }) || h.exports[j].is_template() {
                                    continue;
                                }
                                if let Ok(bytes) = p.export_bytes(&h, j)
                                    && bytes.windows(4).any(|w| w == needle)
                                {
                                    n += 1;
                                    refs = format!("{refs}{}[{}] ", h.exports[j].name, p.class_name(&h, j));
                                    if n > 4 {
                                        break;
                                    }
                                }
                            }
                        }
                        if let Some(ci) = comp_i {
                            let cr = ObjRef::Export { pkg: h.id, index: ci as u32 };
                            ctags = format!("{:?}", names(&mut g, cr, "ComponentTags"));
                            cf = flags(&mut g, cr, COMP_FLAGS);
                            bd = body(&mut g, cr);
                        }
                        println!("{}\t{}\t{actor_name}\t{comp_name}\t{}\t{verdict}\t{:.2},{:.2},{:.2}\t{:.1}x{:.1}x{:.1}\t{atags}\t{ctags}\t{af}\t{cf}\t{bd}\t{aprops}\t{refs}", r.key, b.level, b.class, c.x / 100.0, c.z / 100.0, c.y / 100.0, sz.x, sz.y, sz.z);
                    }
                }
                eprintln!("{}: {} kept, {} gated", r.key, g.out.blockers.len(), g.out.gated_blockers.len());
            }
        }
        _ => anyhow::bail!("modes: exports | comp | census"),
    }
    Ok(())
}
