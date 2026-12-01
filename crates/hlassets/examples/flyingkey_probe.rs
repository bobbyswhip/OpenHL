//! Dev-only (Flying Keys, COM_19): `flyingkey_probe [package substring]` dumps, for every castle `SUB_*_TECH` map
//! holding a `BP_FlyingKeySplineFollower`, the key/cabinet/spline/named-point actors: root transforms (UE cm),
//! the slave spline's points and length, and every follower's / cabinet's own properties.
use std::sync::Arc;

use hlassets::{
    locate,
    provider::Provider,
    zen::{ObjRef, Object, PackageHeader},
};

fn root_xf(p: &Provider, h: &Arc<PackageHeader>, i: usize) -> Option<([f32; 3], [f32; 3])> {
    let o = Object::load(p, h.clone(), i).ok()?;
    let rc = o.props.object("RootComponent")?;
    let ObjRef::Export { index, .. } = p.resolve_package_index(h, rc) else { return None };
    let c = Object::load(p, h.clone(), index as usize).ok()?;
    Some((c.props.vector("RelativeLocation").unwrap_or([0.0; 3]), c.props.rotator("RelativeRotation").unwrap_or([0.0; 3])))
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let filt = std::env::args().nth(1).map(|s| s.to_ascii_lowercase());
    if filt.as_deref() == Some("--anims") {
        // Which rig each COM_19 clip binds to, its length, and whether it decodes natively.
        let dir = "/Game/Animation/Environment/Hogwarts/FlyingKeyCabinet/";
        let mut list: Vec<String> = ["Cabinet_Closed", "Cabinet_Open_Loot", "Cabinet_Open_XP", "Key_Flutter_Loop", "Key_Splat_Left_A", "Key_Splat_Left_B", "Key_Splat_Right_A", "Key_Splat_Right_B"]
            .iter()
            .map(|n| format!("{dir}FlyingKey_{n}_anm"))
            .collect();
        list.push("/Game/RiggedObjects/Environments/Hogwarts/FlyingKeyCabinet/SK_HW_FlyingKey_Cabinet_Master".into());
        list.push("/Game/RiggedObjects/Environments/Hogwarts/TreasureCabinet_Wall/SK_HW_TreasureCabinet_Wall_Key".into());
        for a in &list {
            let sk = hlassets::export::skelcache::skeleton_of(&p, a);
            let dec = hlassets::export::skelcache::decode_file(&p, a, None).map(|d| (d.class, d.glb.len()));
            println!("{a}\n   skeleton={sk:?}\n   decode={:?}", dec.map_err(|e| format!("{e:#}")));
        }
        return Ok(());
    }
    let mut pkgs: Vec<String> = p
        .packages()
        .map(|(_, path, _)| path.to_owned())
        .filter(|path| {
            let l = path.to_ascii_lowercase();
            l.starts_with("/game/environment/hogwarts/") && l.ends_with("_tech") && filt.as_ref().is_none_or(|f| l.contains(f.as_str()))
        })
        .collect();
    pkgs.sort();
    for path in pkgs {
        let Ok(h) = p.header_by_path(&path) else { continue };
        let names: Vec<&str> = h.exports.iter().map(|e| e.name.as_str()).collect();
        if !names.iter().any(|n| n.starts_with("BP_FlyingKeySplineFollower") || n.starts_with("FlyingKeySlaveSplineActor")) {
            continue;
        }
        println!("=== {path}");
        for i in 0..h.exports.len() {
            let n = &h.exports[i].name;
            if h.exports[i].is_template() {
                continue;
            }
            let cls = p.class_name(&h, i);
            let interesting = n.starts_with("BP_FlyingKeySplineFollower") || n.starts_with("BP_HW_FlyingKey_Cabinet") || n.starts_with("FlyingKeySlaveSplineActor") || n.starts_with("NP_FlyingKey");
            if !interesting {
                continue;
            }
            // Only actors (outer = the level), not components.
            let outer = p.resolve(&h, h.exports[i].outer);
            let outer_is_level = matches!(outer, ObjRef::Export { index, .. } if p.class_name(&h, index as usize) == "Level");
            if !outer_is_level {
                continue;
            }
            let xf = root_xf(&p, &h, i);
            println!("-- #{i} {n} ({cls}) root={xf:?}");
            if n.starts_with("BP_") {
                if let Ok(o) = Object::load(&p, h.clone(), i) {
                    for pr in &o.props.0 {
                        let s = format!("{:?}", pr.value);
                        println!("   {} = {}", pr.name, if s.len() > 200 { &s[..200] } else { &s });
                    }
                }
            }
            if n.starts_with("FlyingKeySlaveSplineActor") {
                // Its spline components: exports whose outer is this actor.
                for j in 0..h.exports.len() {
                    if p.class_name(&h, j) != "SplineComponent" {
                        continue;
                    }
                    if !matches!(p.resolve(&h, h.exports[j].outer), ObjRef::Export { index, .. } if index as usize == i) {
                        continue;
                    }
                    let Ok(o) = Object::load(&p, h.clone(), j) else { continue };
                    println!("   spline {} rel={:?} rot={:?} scale={:?}", h.exports[j].name, o.props.vector("RelativeLocation"), o.props.rotator("RelativeRotation"), o.props.vector("RelativeScale3D"));
                    if let Some(c) = o.props.strukt("SplineCurves")
                        && let Some(pos) = c.strukt("Position")
                    {
                        println!("   looped={:?}", pos.bool("bIsLooped"));
                        for (k, pt) in pos.array("Points").unwrap_or(&[]).iter().enumerate() {
                            let Some(s) = pt.as_struct() else { continue };
                            println!("   pt{k} in={:?} out={:?} arr={:?} lea={:?} mode={:?}", s.f32("InVal"), s.vector("OutVal"), s.vector("ArriveTangent"), s.vector("LeaveTangent"), s.name("InterpMode"));
                        }
                        let rp = c.strukt("ReparamTable").and_then(|r| r.array("Points")).map(|a| a.len());
                        let last = c.strukt("ReparamTable").and_then(|r| r.array("Points")).and_then(|a| a.last()).and_then(|v| v.as_struct()).and_then(|s| s.f32("InVal"));
                        println!("   reparam pts={rp:?} length_cm={last:?}");
                    }
                }
            }
        }
    }
    Ok(())
}
