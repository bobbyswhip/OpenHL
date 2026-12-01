//! Dev-only (rider cloth, rc94): `rider_cloth_probe [targets]` lists the mounts' and brooms'
//! `*_Rider_Cloth_Physics` physics assets with their collision bodies (bone space, cm), the packages that
//! import them and those packages' cloth-related properties, and the robe clothing configs, so the
//! rider's robe can collide with the creature under it the way HL's does. `targets`: the cloth-target
//! sockets of the creatures (`*ClothTargetSocket`), the LookAt nodes of `ABP_Robe_ClothJoints_Base`
//! and the brooms' `ClothMountTargets`. `interactor`: who sets the robe's cloth interactor values.
use std::sync::Arc;

use hlassets::{
    decode::{cloth, skeletalmesh, skeleton},
    locate,
    provider::Provider,
    zen::Object,
};

fn targets(p: &Provider) -> anyhow::Result<()> {
    let all: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).collect();
    for name in ["SK_Hippogriff", "SK_Thestral", "SK_Graphorn", "SK_Graphorn_Ancient", "SK_HouseBroom"] {
        for suffix in ["_Skeleton", ""] {
            let leaf = format!("/{name}{suffix}");
            let Some(path) = all.iter().find(|s| s.ends_with(&leaf)) else { continue };
            let sockets = if suffix.is_empty() { skeletalmesh::decode(p, path, skeletalmesh::Options { lod0_only: true, morphs: false }).map(|m| m.sockets) } else { skeleton::decode(p, path).map(|s| s.sockets.clone()) };
            match sockets {
                Ok(ss) => {
                    println!("=== {path}: {} sockets", ss.len());
                    for s in ss.iter().filter(|s| s.name.to_ascii_lowercase().contains("cloth") || s.name.to_ascii_lowercase().contains("mount") || s.name.to_ascii_lowercase().contains("rider")) {
                        println!("  {} on {} loc {:?} rot {:?} scale {:?}", s.name, s.bone, s.location, s.rotation, s.scale);
                    }
                }
                Err(e) => println!("=== {path}: {e:#}"),
            }
        }
    }
    let abp = "/Game/RiggedObjects/Characters/Human/Clothing/ABP_Robe_ClothJoints_Base";
    let h = p.header_by_path(abp)?;
    for i in 0..h.exports.len() {
        if !h.exports[i].name.starts_with("Default__") {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        for pr in o.props.0.iter() {
            if pr.name.contains("LookAt") || pr.name.contains("Cloth") || pr.name.contains("Alpha") {
                println!("--- {}: {:#?}", pr.name, pr.value);
            }
        }
    }
    for bp in ["/Game/Pawn/Player/Broom/Blueprints/Brooms/BP_FlyingBroomCapsule", "/Game/Gameplay/Nurturing/Creatures/Blueprints/Mounts/BP_HippogriffMountHandler"] {
        let h = p.header_by_path(bp)?;
        println!("=== {bp}");
        for i in 0..h.exports.len() {
            let o = Object::load(p, h.clone(), i)?;
            let s = format!("{:?}", o.props);
            if s.contains("Transform") && (h.exports[i].name.contains("Transform") || s.contains("ClothMountTargets") || s.contains("Socket")) {
                let s: String = s.chars().take(2500).collect();
                println!("  #{i} {} ({}): {s}", h.exports[i].name, p.class_name(&h, i));
            }
        }
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    if std::env::args().nth(1).as_deref() == Some("targets") {
        return targets(&p);
    }
    if std::env::args().nth(1).as_deref() == Some("interactor") {
        // Who sets a rider robe's cloth interactor values while it targets a mount (the AnimBP's
        // `Set Cloth Interactor Values`): packages naming `*ClothInteractorValue*`, their properties.
        for (_, path, _) in p.packages() {
            let Ok(h) = p.header_by_path(path) else { continue };
            if !h.names.iter().any(|n| n.contains("ClothInteractorValue") || n.contains("ClothInteractorValues")) {
                continue;
            }
            println!("=== {path}");
            for i in 0..h.exports.len() {
                let Ok(o) = Object::load(&p, h.clone(), i) else { continue };
                for pr in o.props.0.iter() {
                    let s = format!("{:?}", pr.value);
                    if pr.name.contains("Interactor") || s.contains("Interactor") || pr.name.contains("Cloth") {
                        let s: String = s.chars().take(6000).collect();
                        println!("  #{i} {} . {}: {s}", h.exports[i].name, pr.name);
                    }
                }
            }
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("brooms") {
        // The brooms' cloth-target sockets (skeletons) and the target fallbacks of the broom / mount BPs.
        let all: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).collect();
        for path in all.iter().filter(|s| s.contains("/FlyingBroom/") && s.to_ascii_lowercase().ends_with("skeleton")) {
            if let Ok(s) = skeleton::decode(&p, path) {
                for k in s.sockets.iter().filter(|k| k.name.contains("Cloth")) {
                    println!("{path}: {} on {} loc {:?} rot {:?}", k.name, k.bone, k.location, k.rotation);
                }
            }
        }
        for bp in ["/Game/Pawn/Player/Broom/Blueprints/Brooms/BP_FlyingBroomCapsule", "/Game/Gameplay/Nurturing/Creatures/Blueprints/Mounts/BP_HippogriffMountHandler"] {
            let h = p.header_by_path(bp)?;
            for i in 0..h.exports.len() {
                if p.class_name(&h, i).contains("Transform") {
                    let o = Object::load(&p, h.clone(), i)?;
                    println!("{bp} #{i} {} ({}): {:?}", h.exports[i].name, p.class_name(&h, i), o.props);
                }
            }
        }
        return Ok(());
    }
    let all: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).collect();
    let riders: Vec<&String> = all.iter().filter(|s| s.to_ascii_lowercase().contains("rider_cloth_physics")).collect();
    for r in &riders {
        println!("=== {r}");
        match cloth::physics_colliders(&p, r) {
            Ok(cs) => {
                for c in cs {
                    println!("  {:<24} a {:>7.1?} b {:>7.1?} r {:.1}/{:.1}", c.bone, c.a, c.b, c.ra, c.rb);
                }
            }
            Err(e) => println!("  unreadable: {e:#}"),
        }
    }
    // Who imports them (mount glue, creature BPs, AnimBPs), and their cloth-ish properties.
    let ids: Vec<(u64, &String)> = riders.iter().filter_map(|r| p.header_by_path(r).ok().map(|h| (h.id, *r))).collect();
    let words = ["mount", "rider", "hippogriff", "thestral", "graphorn", "broom", "player", "biped", "robe", "cloth"];
    for path in all.iter().filter(|s| {
        let l = s.to_ascii_lowercase();
        words.iter().any(|w| l.contains(w))
    }) {
        let Ok(h) = p.header_by_path(path) else { continue };
        let hit: Vec<&&String> = ids.iter().filter(|(id, _)| h.imported_packages.contains(id)).map(|(_, r)| r).collect();
        let named = h.names.iter().any(|n| {
            let l = n.to_ascii_lowercase();
            l.contains("clothcollisionsource") || l.contains("clothblendweight") || l.contains("clothingsimulation") || l.contains("forceclothnextupdateteleport") || l.contains("clothteleport")
        });
        if hit.is_empty() && !named {
            continue;
        }
        println!("=== {path} imports {hit:?}");
        for n in h.names.iter().filter(|n| n.to_ascii_lowercase().contains("cloth")) {
            println!("  name: {n}");
        }
        for i in 0..h.exports.len() {
            let Ok(o) = Object::load(&p, h.clone(), i) else { continue };
            let s = format!("{:?}", o.props);
            if s.to_ascii_lowercase().contains("cloth") {
                let s: String = s.chars().take(1500).collect();
                println!("  #{i} {} ({}): {s}", h.exports[i].name, p.class_name(&h, i));
            }
        }
    }
    // Robe clothing configs.
    for mesh in all.iter().filter(|s| s.to_ascii_lowercase().contains("clothjoint") && s.to_ascii_lowercase().contains("robe")).take(6) {
        let Ok(assets) = cloth::for_mesh(&p, mesh) else { continue };
        println!("=== {mesh}");
        for a in assets {
            let md = a.lod0.max_distance.iter().cloned().fold(0.0f32, f32::max);
            println!("  {} {}p ref {} phys {:?} ({} colliders) max_dist {md:.0} cm\n    {:?}", a.name, a.lod0.positions.len(), a.reference_bone, a.physics_asset, a.colliders.len(), a.config);
        }
    }
    Ok(())
}
