//! Headless dungeon-gate check (2026-10-15, owner: "walked to a dungeon's travelling gate, the area
//! rendered invisible"). For every Overland vault (world index v20, `hl.vault`) and every separate
//! dungeon world (`DungeonEntrances`), checks that the destination is real before anyone can reach it:
//!
//! - **vaults**: the room's levels gathered at this instance's placement put a floor under the
//!   vault actor (the hallway's far end, where the player crosses into the room) — the hallway
//!   level alone has none there (the void the owner fell through); and the room is wanted in
//!   detail (its region radius) from every corner of HL's trigger volume
//!   bounds, i.e. it is streamed before the player can be inside the hallway at all.
//! - **dungeon worlds**: each entrance's world key resolves to a buildable separate world (the
//!   transit curtain then holds until its near set, ground and collision are in).
//!
//! Writes nothing but its own index cache (`--index <path>`, under a scratch dir) and the report.
//! `cargo run -p hlassets --example vault_check -- <report.json> --index <scratch>/index.json`
use std::collections::BTreeSet;

use hlassets::decode::level::{Gatherer, Options};
use hlassets::decode::math::D3;
use hlassets::worldindex;
use hlassets::{gamedb::GameDb, locate, provider::Provider};
use serde_json::json;

fn aabb_dist(p: D3, lo: [f64; 3], hi: [f64; 3]) -> f64 {
    let d = |v: f64, a: f64, b: f64| (a - v).max(v - b).max(0.0);
    (d(p.x, lo[0], hi[0]).powi(2) + d(p.y, lo[1], hi[1]).powi(2) + d(p.z, lo[2], hi[2]).powi(2)).sqrt()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = args.first().cloned().unwrap_or_else(|| "vault_check.json".into());
    let index_path = args.iter().position(|a| a == "--index").and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "vault_index.json".into());
    let only: Option<String> = args.iter().position(|a| a == "--only").and_then(|i| args.get(i + 1)).cloned();
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let t0 = std::time::Instant::now();
    let (ix, cached) = worldindex::load_or_build(&p, &install.build_id, std::path::Path::new(&index_path), false)?;
    eprintln!("index v{} ({} regions, cached {cached}) in {:.1} s", ix.format, ix.regions.len(), t0.elapsed().as_secs_f32());
    let o = ix.origin_ue_cm;
    let bevy = |v: D3| [((v.x - o[0]) / 100.0 * 10.0).round() / 10.0, ((v.z - o[2]) / 100.0 * 10.0).round() / 10.0, ((v.y - o[1]) / 100.0 * 10.0).round() / 10.0];
    let mut vaults = vec![];
    let (mut ok, mut bad) = (0, 0);
    for r in ix.regions.iter().filter(|r| r.is_vault()) {
        if only.as_deref().is_some_and(|k| !r.key.contains(k)) {
            continue;
        }
        let Some(x) = r.instance_placement() else { continue };
        // The vault actor sits at the hallway's far end, on the hallway floor's level.
        let at = x.t;
        let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
        g.streamer_hints = ix.hints();
        for l in &r.detail {
            g.set_placement(l, x);
        }
        for l in &r.detail {
            g.gather(l);
        }
        g.finish();
        let instances: usize = g.out.instances.iter().map(|i| i.world.len()).sum();
        let floor = g.ground_below(at.add(D3::new(0.0, 0.0, 150.0)), 150.0, 600.0);
        // Into the room: points from the vault actor towards the room's bounds centre (every 2 m, up
        // to 12 m), each probed with the room + hallway and with the hallway alone.
        let (blo, bhi) = r.bounds_ue.unwrap_or(([at.x; 3], [at.x; 3]));
        let centre = D3::new((blo[0] + bhi[0]) / 2.0, (blo[1] + bhi[1]) / 2.0, at.z);
        let dir = { let d = centre.sub(at); let l = (d.x * d.x + d.y * d.y).sqrt().max(1.0); D3::new(d.x / l, d.y / l, 0.0) };
        let samples: Vec<D3> = (1..=6).map(|k| at.add(dir.scale(200.0 * k as f64))).collect();
        // Before: the hallway level alone.
        let host = r.hl.get("hallway").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        let mut gh = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
        gh.gather(&host);
        gh.finish();
        let host_floor = gh.ground_below(at.add(D3::new(0.0, 0.0, 150.0)), 150.0, 600.0);
        let probe = |g: &Gatherer, q: D3| g.ground_below(q.add(D3::new(0.0, 0.0, 200.0)), 200.0, 1200.0).is_some();
        let hits: Vec<bool> = samples.iter().map(|q| probe(&g, *q) || probe(&gh, *q)).collect();
        let room_hits = hits.iter().filter(|h| **h).count();
        let pattern: String = hits.iter().map(|h| if *h { '1' } else { '0' }).collect();
        let hall_hits = samples.iter().filter(|q| probe(&gh, **q)).count();
        // Preload margin: the farthest hallway-bounds corner's distance to the room's bounds.
        let host_key = r.hl.get("host").and_then(|v| v.as_str()).unwrap_or_default();
        let (vlo, vhi) = r.bounds_ue.unwrap_or(([0.0; 3], [0.0; 3]));
        let _ = host_key;
        // HL's own trigger for this instance (the hallway's AvaStreamingVolume box): the room must be
        // wanted from anywhere in it.
        let trig = r.streaming.first().and_then(|s| s.volumes.first()).map(|v| {
            let (c, e) = (v.center, v.size);
            ([c[0] - e[0], c[1] - e[1], c[2] - e[2]], [c[0] + e[0], c[1] + e[1], c[2] + e[2]])
        });
        let reach_m = trig.map(|(lo, hi)| {
            let mut m: f64 = 0.0;
            for i in 0..8 {
                let c = D3::new(if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] });
                m = m.max(aabb_dist(c, vlo, vhi) / 100.0);
            }
            m
        });
        // The first 6 m into the room must be floored (later samples can leave an irregular room).
        let floor_ok = hits.iter().take(3).all(|h| *h) && (floor.is_some_and(|z| (z - at.z).abs() < 400.0) || hits[0]);
        let preload_ok = reach_m.is_none_or(|m| m <= r.stream_radius_m - 30.0 + 1e-6);
        // Underwater vaults (and other dive-entered rooms): HL enters them through a whirlpool
        // (`swim_teleports`); judge the arrival there instead: a floor under the dive's destination.
        let dive = ix.swim_teleports.iter().find(|t| {
            let d = D3::new(t.dest[0], t.dest[1], t.dest[2]);
            aabb_dist(d, vlo, vhi) <= 500.0
        });
        let dive_floor = dive.and_then(|t| g.ground_below(D3::new(t.dest[0], t.dest[1], t.dest[2] + 150.0), 150.0, 6000.0).map(|z| (t.dest[2] - z) / 100.0));
        // ...or a pool: the arrival inside one of this vault's placed swim volumes (HL surfaces you in
        // its `BP_Dungeon_WaterVolume`; the tier writes them as water.json swim volumes).
        let in_pool = dive.is_some_and(|t| {
            let Ok(w) = hlassets::export::water::export_placed(&p, &r.detail, D3::new(o[0], o[1], o[2]), Some(x)) else { return false };
            let dp = hlassets::decode::math::gl::pos(D3::new(t.dest[0] - o[0], t.dest[1] - o[1], t.dest[2] - o[2]));
            w.json["swim_volumes"].as_array().into_iter().flatten().any(|v| {
                let c = |k: &str, i: usize| v[k][i].as_f64().unwrap_or(0.0);
                let r = (c("half_extents", 0).powi(2) + c("half_extents", 2).powi(2)).sqrt();
                (dp.x - c("center", 0)).abs() <= r && (dp.z - c("center", 2)).abs() <= r && (dp.y - c("center", 1)).abs() <= c("half_extents", 1) + 1.0
            })
        });
        let dive_ok = dive.is_some() && (dive_floor.is_some() || in_pool) && hall_hits == 0 && host_floor.is_none();
        // Index v22 (dive-entered vaults stream only within `VAULT_DIVE_RADIUS_M`, i.e. once the dive
        // lands the player inside): no hallway preload is expected for them, only a good dive arrival.
        let dive_late = dive.is_some() && (dive_floor.is_some() || in_pool) && r.hl.get("dive").and_then(|v| v.as_bool()) == Some(true) && r.stream_radius_m <= hlassets::worldindex::VAULT_DIVE_RADIUS_M + 1e-6;
        let pass = (floor_ok || dive_ok) && (preload_ok || dive_late) && instances > 0;
        if pass { ok += 1 } else { bad += 1 }
        eprintln!(
            "{} {:<48} at {:?} inst {:5} floor {:>7} (hallway alone {:>7}) into room {} {}/{} (hallway alone {}/{}) farthest trigger corner {:>6} m{}",
            if pass { "PASS" } else { "FAIL" },
            r.key,
            bevy(at),
            instances,
            floor.map_or("none".into(), |z| format!("{:+.1}m", (z - at.z) / 100.0)),
            host_floor.map_or("none".into(), |z| format!("{:+.1}m", (z - at.z) / 100.0)),
            pattern,
            room_hits,
            samples.len(),
            hall_hits,
            samples.len(),
            reach_m.map_or("?".into(), |m| format!("{m:.0}")),
            if g.out.missing.is_empty() { String::new() } else { format!(" missing {:?}", g.out.missing) },
        );
        if let Some(t) = dive {
            eprintln!("      dive-entered via {} ({}): floor {:?} m below its arrival, arrival in a pool {in_pool}", t.name, t.location_id, dive_floor);
        }
        vaults.push(json!({
            "key": r.key, "pass": pass, "template": r.hl.get("stream_umap"), "hallway": host,
            "vault_point_bevy": bevy(at), "instances": instances, "lights": g.out.lights.len(),
            "floor_dz_m": floor.map(|z| (z - at.z) / 100.0), "hallway_alone_floor_dz_m": host_floor.map(|z| (z - at.z) / 100.0),
            "farthest_hallway_corner_m": reach_m, "dive": dive.map(|t| t.name.clone()), "dive_dest_floor_below_m": dive_floor, "dive_arrival_in_pool": in_pool, "into_room_floor": room_hits, "into_room_pattern": pattern, "into_room_floor_hallway_alone": hall_hits, "samples": samples.len(), "stream_radius_m": r.stream_radius_m, "missing": g.out.missing,
        }));
    }
    // Separate dungeon worlds behind DungeonEntrances.
    let db = GameDb::open(&install)?;
    let keys: BTreeSet<String> = worldindex::dungeon_entrances_typed(db.dungeon_entrance_rows()?).into_iter().map(|e| e.world_key).collect();
    let mut worlds = vec![];
    if only.is_none() {
        for k in &keys {
            let res = worldindex::build_separate_world(&p, &install.build_id, k);
            let (pass, detail, err) = match &res {
                Ok(w) => {
                    let n: usize = w.regions.iter().map(|r| r.detail.len()).sum();
                    (n > 0, n, None)
                }
                Err(e) => (false, 0, Some(format!("{e:#}"))),
            };
            eprintln!("{} world {k:<36} {detail} detail level(s){}", if pass { "PASS" } else { "FAIL" }, err.as_deref().map(|e| format!(" ({e})")).unwrap_or_default());
            worlds.push(json!({"world_key": k, "pass": pass, "detail_levels": detail, "error": err}));
        }
    }
    let wok = worlds.iter().filter(|w| w["pass"] == true).count();
    eprintln!("vaults: {ok} pass, {bad} fail; dungeon worlds: {wok}/{} buildable", worlds.len());
    std::fs::write(&out, serde_json::to_vec_pretty(&json!({"vaults": vaults, "worlds": worlds, "vault_pass": ok, "vault_fail": bad}))?)?;
    Ok(())
}
