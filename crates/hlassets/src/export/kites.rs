//! Magic Kite Battle (`WE_MAGIC_KITE_BATTLE`), hand port (docs/design/polish-ledger.md "World life").
//!
//! HL's event is a Blueprint (`BP_WE_MagicKiteBattle`: four `BP_StationMagicKite` stations, a student at each, one
//! `BP_WE_MagicKiteBattle_Kite_<House>` per flyer) whose K2 graph we do not decode. Its data we do: the kite Blueprint
//! holds the three spline sets the kite flies (`Deploy*`, `Loop*`, `Return*`), the timelines that move it along them
//! (`MoveKiteToSpline` 4 s, `MoveAlongSpline` looping every 12 s) and its deploy / loop / return durations; each house
//! subclass names its mesh; HL's animation folders hold the kite's Deploy / Idle / Retract clips and the flyer's
//! Into / Battle / Out-Of clips. [`build`] bakes one flight cycle per station into a solved [`Timeline`] (flyers are
//! student NPC bodies, `asset = "student:<House>"`; kites are creatures), which the generic vignette player runs.
//! Not modelled: the rope ribbon (`VFX_NS_Kite_Rope`), the deploy particles, the townie kites, Return splines (the kite
//! flies straight back to the wand over `KiteReturnDuration`).

use anyhow::{Context, Result};

use super::bpdata::{read_splines, read_timelines};
use super::scenerig::{Action, Actor, Key, Timeline};
use crate::props::Value;
use crate::provider::Provider;
use crate::zen::Object;

const KITE_BP: &str = "/Game/Levels/WorldEvents/Blueprints/MagicKiteBattle/BP_WE_MagicKiteBattle_Kite";
const HOUSES: [&str; 4] = ["Gryffindor", "Hufflepuff", "Ravenclaw", "Slytherin"];
const KITE_ANIMS: &str = "/Game/Animation/Props/World_Events/Magic_Kite_Battle/";
const FLYER_ANIMS: &str = "/Game/Animation/Human/WorldEvents/Magic_Kite_Battle/";
/// Where the kite leaves the flyer's hand, in the station's frame (UE cm: forward, right, up). Our estimate: HL
/// reads the wand socket at run time.
const WAND: [f32; 3] = [40.0, 20.0, 130.0];
/// Loop cycles flown per run (one cycle = `KiteLoopDuration`).
const LOOPS: f32 = 2.0;
const STEP: f32 = 0.1;

/// (deploy, idle, retract) clip names of a kite mesh.
fn clips_of(mesh: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match mesh {
        m if m.ends_with("_Lion") => ("SK_WEA_MKB_Gryffindor_Lion_Deploy_anm", "SK_WEA_MKB_Gryffindor_Lion_Idle_anm", "SK_WEA_MKB_Gryffindor_Lion_Retract_anm"),
        m if m.ends_with("_Badger") => ("SK_WEA_MKB_Badger_Deploy_anm", "SK_WEA_MKB_Badger_Idle_01_anm", "SK_WEA_MKB_Badger_Retract_anm"),
        m if m.ends_with("_Ravenclaw") => ("SK_WEA_MKB_Ravenclaw_Deploy_anm", "SK_WEA_MKB_Ravensclaw_Idle_01_anm", "SK_WEA_MKB_Ravenclaw_Retract_anm"),
        m if m.ends_with("_Slitherin") => ("SK_WEA_MKB_Slytherin_Deploy_anm", "SK_WEA_MKB_Slytherin_Idle_anm", "SK_WEA_MKB_Slytherin_Retract_anm"),
        _ => return None,
    })
}

fn clip_len(p: &Provider, path: &str) -> Result<f32> {
    Ok(crate::decode::anim::decode(p, path).with_context(|| format!("clip {path}"))?.sequence_length)
}

/// (mesh package leaf, scale) of a house kite subclass.
fn house_kite(p: &Provider, house: &str) -> Result<(String, f32)> {
    let path = format!("/Game/Levels/WorldEvents/Blueprints/MagicKiteBattle/BP_WE_MagicKiteBattle_Kite_{house}");
    let h = p.header_by_path(&path)?;
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "SkeletalMeshComponent" {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        let Some(Value::Object(r)) = o.props.get("SkeletalMesh") else { continue };
        let leaf = p.obj_name(p.resolve_package_index(&h, *r)).unwrap_or_default();
        let scale = o.props.vector("RelativeScale3D").map_or(1.0, |v| v[0]);
        return Ok((leaf, scale));
    }
    anyhow::bail!("{path}: no skeletal mesh component")
}

/// Station frames of the event map: (location UE cm, yaw degrees), one per `BP_StationMagicKite_C`'s root component.
fn stations(p: &Provider, map_path: &str) -> Result<Vec<([f32; 3], f32)>> {
    let h = p.header_by_path(map_path)?;
    let mut roots = vec![];
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "BP_StationMagicKite_C" {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        if let Some(Value::Object(r)) = o.props.get("RootComponent")
            && let crate::zen::ObjRef::Export { pkg, index } = p.resolve_package_index(&h, *r)
            && pkg == h.id
        {
            let c = Object::load(p, h.clone(), index as usize)?;
            roots.push((c.props.vector("RelativeLocation").unwrap_or([0.0; 3]), c.props.rotator("RelativeRotation").map_or(0.0, |r| r[1])));
        }
    }
    // Stable order: along the row of stations.
    roots.sort_by(|a, b| a.0[1].total_cmp(&b.0[1]));
    Ok(roots)
}

/// One flight cycle per station, as a solved timeline.
pub fn build(p: &Provider, map_path: &str) -> Result<Timeline> {
    let kite_h = p.header_by_path(KITE_BP)?;
    let splines = read_splines(p, &kite_h);
    let tls = read_timelines(p, &kite_h);
    let deploy_tl = tls.get("MoveKiteToSpline").context("no MoveKiteToSpline timeline")?;
    let deploy_alpha = deploy_tl.floats.get("Alpha").context("no deploy alpha")?;
    let loop_tl = tls.get("MoveAlongSpline").context("no MoveAlongSpline timeline")?;
    let loop_alpha = loop_tl.floats.get("Alpha").context("no loop alpha")?;
    let return_alpha = tls.get("MoveKiteBackToWand").and_then(|t| t.floats.get("Alpha")).context("no return alpha")?;
    // Durations (the Blueprint's defaults).
    let main = Object::load(p, kite_h.clone(), kite_h.exports.iter().position(|e| e.name == "Default__BP_WE_MagicKiteBattle_Kite_C").context("no CDO")?)?;
    let (deploy_s, loop_s, return_s) = (main.props.f32("KiteDeployDuration").unwrap_or(4.0), main.props.f32("KiteLoopDuration").unwrap_or(12.0), main.props.f32("KiteReturnDuration").unwrap_or(0.75));
    let st = stations(p, map_path)?;
    anyhow::ensure!(!st.is_empty(), "no kite stations in {map_path}");

    let into = format!("{FLYER_ANIMS}HU_M_WE_Magic_Kite_Battle_Into_anm");
    let battle = format!("{FLYER_ANIMS}Hu_M_WE_Magic_Kite_Battle_anm");
    let out = format!("{FLYER_ANIMS}HU_M_WE_Magic_Kite_Battle_Out_Of_anm");
    let (l_into, l_out) = (clip_len(p, &into)?, clip_len(p, &out)?);

    let mut actors = vec![];
    let mut duration = 0.0f32;
    for (i, (loc, yaw)) in st.iter().enumerate().take(HOUSES.len()) {
        let house = HOUSES[i];
        let (mesh, scale) = house_kite(p, house)?;
        let (c_deploy, c_idle, c_retract) = clips_of(&mesh).with_context(|| format!("no kite clips for {mesh}"))?;
        let (c_deploy, c_idle, c_retract) = (format!("{KITE_ANIMS}{c_deploy}"), format!("{KITE_ANIMS}{c_idle}"), format!("{KITE_ANIMS}{c_retract}"));
        let l_retract = clip_len(p, &c_retract)?;
        let t0 = i as f32 * 1.5;
        let td = t0 + l_into * 0.5;
        let tl_start = td + deploy_s;
        let tr = tl_start + loop_s * LOOPS;
        let end_kite = tr + return_s.max(l_retract);
        let end = end_kite.max(tr + l_out) + 0.5;
        duration = duration.max(end);
        let anim = |clip: &String, start: f32, end: f32| Action::Animation { clip: clip.clone(), layer: "Base".into(), start, end, blend_in: 0.2 };
        // Flyer: Into, the held battle pose, Out-Of.
        actors.push(Actor {
            id: (i * 2) as u32,
            name: format!("Flyer {house}"),
            spawn_class: "Spawn_Student".into(),
            asset: format!("student:{house}"),
            actions: vec![anim(&into, t0, t0 + l_into), anim(&battle, t0 + l_into, tr), anim(&out, tr, tr + l_out)],
            origin: *loc,
            yaw_deg: *yaw,
            scale: 0.0,
        });
        // Kite: baked flight in the kite's own frame (x forward along the station's facing), relative to its origin (the station).
        let deploy_sp = splines.get(["Deploy", "Deploy1", "Deploy2"][i % 3]).context("no deploy spline")?;
        let loop_sp = splines.get(["Loop", "Loop1"][i % 2]).context("no loop spline")?;
        let wand = [WAND[0], WAND[1], WAND[2]];
        let add = |a: [f32; 3], b: [f32; 3]| [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
        let loop_pos = |t: f32| {
            let cyc = ((t / loop_s).fract()).max(0.0);
            add(wand, loop_sp.at_distance(loop_alpha.eval(cyc * loop_alpha.end_time().max(1.0)) * loop_sp.length()))
        };
        let mut keys: [Vec<Key>; 3] = [vec![], vec![], vec![]];
        let mut tt = 0.0;
        while tt <= end_kite + STEP {
            let pos = if tt < td {
                wand
            } else if tt < tl_start {
                let a = deploy_alpha.eval(((tt - td) / deploy_s) * deploy_tl.length.max(deploy_alpha.end_time()));
                add(wand, deploy_sp.at_distance(a * deploy_sp.length()))
            } else if tt < tr {
                loop_pos(tt - tl_start)
            } else {
                let a = return_alpha.eval(((tt - tr) / return_s).clamp(0.0, 1.0) * return_alpha.end_time().max(1.0));
                let from = loop_pos(tr - tl_start);
                [from[0] + (wand[0] - from[0]) * a, from[1] + (wand[1] - from[1]) * a, from[2] + (wand[2] - from[2]) * a]
            };
            // The actor's own frame (UE x forward along the station's facing), as every creature vignette actor's curves.
            for k in 0..3 {
                keys[k].push((tt, pos[k], 1));
            }
            tt += STEP;
        }
        actors.push(Actor {
            id: (i * 2 + 1) as u32,
            name: format!("Kite {house}"),
            spawn_class: "Spawn_BySkeletalMesh".into(),
            asset: format!("/Game/RiggedObjects/Props/World_Events/MagicKiteBattle/{mesh}"),
            actions: vec![
                Action::Hide { start: 0.0, end: td },
                Action::Hide { start: end_kite, end },
                anim(&c_deploy, td, tl_start),
                anim(&c_idle, tl_start, tr),
                anim(&c_retract, tr, end_kite),
                Action::Transform { start: 0.0, end, translate: keys, rotate: Default::default(), scale: Default::default() },
            ],
            origin: *loc,
            yaw_deg: *yaw,
            scale,
        });
    }
    Ok(Timeline { rig: "/Game/Levels/WorldEvents/Blueprints/MagicKiteBattle/KiteFlight".into(), duration, actors, ..Default::default() })
}
