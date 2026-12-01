//! Dev probe (vault doorway, 2026-10-15): the highest colliding floor every 0.25 m along a line
//! (Bevy x from `x0` to `x1` at height `y`, depth `z`), with a vault region's levels placed at its
//! instance (and any extra levels as they are), plus every colliding instance whose bounds cover
//! each sample. Shows lips / steps at a hallway seam. Not wired into any build.
//!
//! `cargo run -p hlassets --example floor_line -- <index.json> <vault key> <x0> <x1> <y> <z> [<umap>...]`
use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::{D3, world_aabb};
use hlassets::{locate, provider::Provider, worldindex::DEFAULT_ORIGIN};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let f = |i: usize| a[i].parse::<f64>().unwrap_or(0.0);
    let (x0, x1, y, z) = (f(2), f(3), f(4), f(5));
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, std::path::Path::new(&a[0]), false)?;
    let r = ix.region(&a[1]).expect("region").clone();
    let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    if let Some(x) = r.instance_placement() {
        for l in &r.detail {
            g.set_placement(l, x);
        }
    }
    for l in r.detail.iter().chain(&a[6..]) {
        g.gather(l);
    }
    g.finish();
    let o = DEFAULT_ORIGIN;
    let ue = |bx: f64, by: f64, bz: f64| D3::new(bx * 100.0 + o[0], bz * 100.0 + o[1], by * 100.0 + o[2]);
    let mut x = x0;
    while x <= x1 + 1e-6 {
        let at = ue(x, y, z);
        let fl = g.ground_below(at, 300.0, 800.0).map(|h| (h - o[2]) / 100.0);
        let covers: Vec<String> = g
            .out
            .instances
            .iter()
            .filter(|i| i.collision)
            .filter_map(|i| {
                let m = g.out.meshes.get(&i.mesh)?;
                i.world.iter().any(|w| {
                    let (lo, hi) = world_aabb(m.origin, m.extent, w);
                    at.x >= lo.x && at.x <= hi.x && at.y >= lo.y && at.y <= hi.y && hi.z > at.z - 300.0 && lo.z < at.z + 300.0
                }).then(|| i.source.rsplit(':').next().unwrap_or("").chars().take(48).collect())
            })
            .collect();
        println!("x {x:6.2}: floor {fl:?}  [{}]", covers.join(", "));
        x += 0.25;
    }
    Ok(())
}
