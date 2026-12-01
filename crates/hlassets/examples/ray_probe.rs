//! Dev probe (dungeon arrival view, 2026-10-15): from a camera point in a separate world, the
//! nearest instance bounding box along horizontal rays every 15 degrees (Bevy frame: x, y up, z;
//! yaw 0 = -Z, positive turns left towards -X). Tells "open space" from "fog in front of rock".
//! Not wired into any build.
//!
//! `cargo run -p hlassets --example ray_probe -- <world key> <x> <y> <z>`
use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::{D3, world_aabb};
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let f = |i: usize| a[i].parse::<f64>().unwrap_or(0.0);
    let (bx, by, bz) = (f(1), f(2), f(3));
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let ix = hlassets::worldindex::build_separate_world(&p, &install.build_id, &a[0])?;
    let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    for r in &ix.regions {
        for l in &r.detail {
            g.gather(l);
        }
    }
    g.finish();
    // Bevy (x, y, z) -> UE (x, z, y) cm.
    let o = D3::new(bx * 100.0, bz * 100.0, by * 100.0);
    let boxes: Vec<(D3, D3, String)> = g
        .out
        .instances
        .iter()
        .flat_map(|i| {
            let m = g.out.meshes.get(&i.mesh);
            i.world.iter().filter_map(move |w| m.map(|m| {
                let (lo, hi) = world_aabb(m.origin, m.extent, w);
                (lo, hi, i.mesh.rsplit('/').next().unwrap_or("").to_owned())
            })).collect::<Vec<_>>()
        })
        .collect();
    println!("{} boxes, {} terrain-free levels", boxes.len(), ix.regions.iter().map(|r| r.detail.len()).sum::<usize>());
    for k in 0..24 {
        let yaw = (k as f64 * 15.0).to_radians();
        // Bevy dir (-sin yaw, 0, -cos yaw) -> UE (x, z=bevy z, y up).
        let d = D3::new(-yaw.sin(), -yaw.cos(), 0.0);
        let mut best: Option<(f64, &str)> = None;
        for (lo, hi, name) in &boxes {
            let (mut t0, mut t1) = (0.0f64, 1e9f64);
            let mut ok = true;
            for (oc, dc, l, h) in [(o.x, d.x, lo.x, hi.x), (o.y, d.y, lo.y, hi.y), (o.z, d.z, lo.z, hi.z)] {
                if dc.abs() < 1e-9 {
                    if oc < l || oc > h {
                        ok = false;
                        break;
                    }
                } else {
                    let (a1, a2) = ((l - oc) / dc, (h - oc) / dc);
                    t0 = t0.max(a1.min(a2));
                    t1 = t1.min(a1.max(a2));
                }
            }
            if ok && t0 <= t1 && t0 > 0.05 && best.is_none_or(|b| t0 < b.0) {
                best = Some((t0, name));
            }
        }
        println!("yaw {:4}: {}", k * 15, best.map_or("nothing".to_owned(), |(t, n)| format!("{:.1} m  {n}", t / 100.0)));
    }
    Ok(())
}
