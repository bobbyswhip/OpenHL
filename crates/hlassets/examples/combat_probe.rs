//! Dev-only (docs/design/combat-feel.md): HL's combat timings straight from the install.
//! - `fire`: each spell tool's cast ability (`castanim::tool_ability`, else HL's generic wand
//!   casts) and its `FireWand` notify offset (s into the ability's animation task).
//! - `roll <anim package>...`: a root-motion clip's root travel (bone 0, UE cm) per frame and
//!   when it settles: distance, duration and the speed profile.
use std::sync::Arc;

use hlassets::{
    decode::anim,
    locate,
    niagara::{castanim, spells},
    props::Value,
    provider::Provider,
    zen::Object,
};

fn fire_offset(p: &Provider, ability: &str) -> anyhow::Result<Option<f32>> {
    let h = p.header_by_path(ability)?;
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "AblAnimNotifyEvent" {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        if o.props.name("m_EventName") == Some("FireWand") {
            let off = o.props.strukt("m_StartTime").and_then(|s| s.f32("Offset")).unwrap_or(0.0);
            return Ok(Some(off));
        }
    }
    Ok(None)
}

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Arc::new(Provider::for_install(&install)?);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("fire") => {
            for (ours, tool) in spells::TOOLS {
                let ability = match castanim::tool_ability(&p, tool) {
                    Ok(Some(a)) => a,
                    Ok(None) if ours == "BasicCast" => castanim::GENERIC_BASIC.to_owned(),
                    Ok(None) => castanim::GENERIC_CAST.to_owned(),
                    Err(e) => {
                        println!("{ours:16} ERR {e:#}");
                        continue;
                    }
                };
                let off = fire_offset(&p, &ability).ok().flatten();
                println!("{ours:16} {:>8} {}", off.map_or("-".into(), |o| format!("{o:.3}")), ability.rsplit('/').next().unwrap_or(""));
            }
            for extra in args.iter().skip(1) {
                println!("{extra}: {:?}", fire_offset(&p, extra).ok().flatten());
            }
        }
        Some("roll") => {
            for path in args.iter().skip(1) {
                let (seq, _skel, clip) = anim::decode_with_skeleton(&p, path, None)?;
                let Some(Some(root)) = clip.tracks.first() else {
                    println!("{path}: no root track");
                    continue;
                };
                let dt = seq.sequence_length / (clip.frames.max(2) - 1) as f32;
                let start = root[0].trans;
                let horiz = |t: [f32; 3]| ((t[0] - start[0]).powi(2) + (t[1] - start[1]).powi(2)).sqrt();
                let total = horiz(root[root.len() - 1].trans);
                // Settled: the first frame at 98 % of the final travel.
                let settle = root.iter().position(|x| horiz(x.trans) >= total * 0.98).unwrap_or(root.len() - 1);
                println!("{path}: {} frames, {:.3} s, root travel {:.1} cm, 98 % reached at frame {settle} ({:.3} s)", clip.frames, seq.sequence_length, total, settle as f32 * dt);
                for (f, x) in root.iter().enumerate().step_by(2).take(40) {
                    println!("  f{f:3} t {:.3}  d {:7.1} cm  z {:6.1}", f as f32 * dt, horiz(x.trans), x.trans[2] - start[2]);
                }
            }
        }
        _ => println!("usage: combat_probe fire [ability...] | roll <anim package>..."),
    }
    let _ = Value::Bool(true);
    Ok(())
}
