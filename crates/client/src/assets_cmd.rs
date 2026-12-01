//! `openhl assets ...`: the runtime asset core (docs/design/runtime-assets.md)
//! from the command line, no window:
//!
//! - `assets probe <package> [--props]`: package header, exports and classes (and
//!   the main export's tagged properties with `--props`).
//! - `assets verify <filter|region...> [--world <dir>] [--level <dir>] [--limit N]`:
//!   decodes straight from the game files and compares against hlconv's output on
//!   disk (hlassets::verify).
//! - `assets index [--force]`: builds (or shows) the world index from HL's
//!   streaming sets (hlassets::worldindex).
//! - `assets ui list|dump|census|loc`: HL's UMG widget blueprints and localized strings
//!   (crate::hlui::cmd, docs/design/hl-ui.md).

use std::time::Instant;

use anyhow::{Context, Result, bail};
use hlassets::{locate, provider::Provider, zen::Object};

/// `assets oodle`: decodes a sample of the install's Oodle blocks with the built-in pure-Rust
/// decoder and with an Oodle DLL, byte for byte. Defaults: every 50th block, at most 200k.
fn oodle_cmd(rest: &[String]) -> Result<()> {
    let flag = |f: &str| rest.iter().position(|a| a == f).and_then(|i| rest.get(i + 1));
    let every: usize = flag("--every").map(|v| v.parse()).transpose()?.unwrap_or(50);
    let limit: usize = flag("--limit").map(|v| v.parse()).transpose()?.unwrap_or(200_000);
    let dll_path = match flag("--dll") {
        Some(p) => std::path::PathBuf::from(p),
        None => hlassets::oodle::crosscheck_dll().context("no Oodle DLL to compare with: pass --dll <oo2core_9_win64.dll> or set OPENHL_OODLE")?,
    };
    println!("decoder      : {} (backend {:?})", hlassets::oodle::locate()?, hlassets::oodle::backend());
    println!("reference    : {} (sha256 pinned: {})", dll_path.display(), hlassets::oodle::dll_verified(&dll_path)?);
    let dll = hlassets::oodle::open_dll(&dll_path)?;
    let (_, p) = open()?;
    let t = Instant::now();
    let r = p.oodle_crosscheck(&dll, every, limit)?;
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    println!(
        "compared     : {} Oodle blocks over {} containers (every {every}th), {:.1} MB in -> {:.1} MB out, {:.1}s wall",
        r.blocks, r.containers, mb(r.bytes_in), mb(r.bytes_out), t.elapsed().as_secs_f32()
    );
    println!(
        "speed (cpu)  : pure-Rust {:.0} MB/s, DLL {:.0} MB/s (decoded bytes per summed decode second)",
        mb(r.bytes_out) / r.pure_secs.max(1e-9),
        mb(r.bytes_out) / r.dll_secs.max(1e-9)
    );
    println!("digest       : {}", r.digest);
    for m in &r.first_mismatches {
        println!("  MISMATCH {m}");
    }
    if r.mismatches > 0 {
        bail!("{} of {} blocks differ", r.mismatches, r.blocks);
    }
    println!("result       : byte-identical ({} blocks)", r.blocks);

    // Legacy pak path (repak → patched oodle_loader): re-extract the game DB with the built-in
    // decoder and compare it with the copy in the cache (extracted earlier, by the DLL on older
    // builds). Written to scratch, never over the cache.
    let install = locate::find_install()?;
    let cached = locate::cache_dir(&install.build_id)?.join(hlassets::gamedb::ENTRY_SUFFIX);
    if cached.is_file() && rest.iter().all(|a| a != "--no-pak") {
        let (pak, entry) = hlassets::pak::find_entry(&install, hlassets::gamedb::ENTRY_SUFFIX)?.context("game DB entry")?;
        let out = shared::paths::openhl_path("scratch").context("no OpenHL data folder")?.join("oodle-check").join(hlassets::gamedb::ENTRY_SUFFIX);
        let t = Instant::now();
        hlassets::pak::extract(&install, &pak, &entry, &out)?;
        let (a, b) = (std::fs::read(&out)?, std::fs::read(&cached)?);
        println!("legacy pak   : {} ({:.1} MB) re-extracted in {:.2}s: {}", entry, mb(a.len() as u64), t.elapsed().as_secs_f32(), if a == b { "identical to the cached copy" } else { "DIFFERS from the cached copy" });
        if a != b {
            bail!("legacy pak extraction differs from {}", cached.display());
        }
    }
    Ok(())
}

/// `assets avatar [--out <dir>] [--compare <hlconv catalog.json>]`: builds the M4 character
/// catalog from the install (`hlassets::export::avatar`, what the client builds on first launch)
/// into `--out` (default `<OpenHL>\scratch\avatar_native`), and compares it with an
/// `hlconv avatar` export: same preset / gear ids and order, pieces, params, dyes. `exported`
/// flags are not compared (natively every gear appearance is available; hlconv exports a subset).
fn avatar_cmd(rest: &[String]) -> Result<()> {
    let flag = |f: &str| rest.iter().position(|a| a == f).and_then(|i| rest.get(i + 1));
    let out = match flag("--out") {
        Some(d) => std::path::PathBuf::from(d),
        None => shared::paths::openhl_path("scratch").context("no OpenHL data folder")?.join("avatar_native"),
    };
    let (_, p) = open()?;
    let t = Instant::now();
    let b = hlassets::export::avatar::build(&p)?;
    println!(
        "built in {:.1} s: {} meshes, {} textures, {} head meshes, {} unreadable",
        t.elapsed().as_secs_f32(),
        b.index.meshes.len(),
        b.index.textures.len(),
        b.index.morph_meshes.len(),
        b.failed.len()
    );
    for f in b.failed.iter().take(20) {
        println!("  unreadable: {f}");
    }
    std::fs::create_dir_all(&out)?;
    std::fs::write(out.join("catalog.json"), serde_json::to_vec(&b.catalog)?)?;
    std::fs::write(out.join("index.json"), serde_json::to_vec_pretty(&b.index)?)?;
    println!("wrote {}", out.display());
    if let Some(reference) = flag("--compare") {
        let r: serde_json::Value = serde_json::from_slice(&std::fs::read(reference).with_context(|| reference.clone())?)?;
        let (mut diffs, mut n) = (vec![], 0usize);
        for key in ["presets", "fullbody", "arms", "pieces", "gear", "dyes", "glasses", "complexion", "skeleton"] {
            avatar_diff(key, &b.catalog[key], &r[key], &mut diffs, &mut n);
        }
        for d in diffs.iter().take(60) {
            println!("  DIFF {d}");
        }
        let count = |v: &serde_json::Value| v.as_object().map_or(0, |o| o.values().map(|g| g["male"].as_array().map_or(0, Vec::len) + g["female"].as_array().map_or(0, Vec::len)).sum::<usize>());
        println!(
            "compare with {reference}: {n} differences (presets {} vs {}, pieces {} vs {}, gear {} vs {}, dyes {} vs {})",
            count(&b.catalog["presets"]),
            count(&r["presets"]),
            b.catalog["pieces"].as_object().map_or(0, |o| o.len()),
            r["pieces"].as_object().map_or(0, |o| o.len()),
            b.catalog["gear"].as_object().map_or(0, |o| o.len()),
            r["gear"].as_object().map_or(0, |o| o.len()),
            b.catalog["dyes"].as_array().map_or(0, Vec::len),
            r["dyes"].as_array().map_or(0, Vec::len),
        );
        if n > 0 {
            bail!("{n} differences from {reference}");
        }
    }
    Ok(())
}

/// Structural JSON comparison (numbers within 1e-4; `exported` / `sort` / `display` ignored).
fn avatar_diff(path: &str, a: &serde_json::Value, b: &serde_json::Value, out: &mut Vec<String>, n: &mut usize) {
    use serde_json::Value as J;
    match (a, b) {
        (J::Object(x), J::Object(y)) => {
            for (k, va) in x {
                if matches!(k.as_str(), "exported" | "sort" | "display") {
                    continue;
                }
                match y.get(k) {
                    Some(vb) => avatar_diff(&format!("{path}.{k}"), va, vb, out, n),
                    None if va.is_null() => {}
                    None => note(out, n, format!("{path}.{k}: only native ({})", avatar_short(va))),
                }
            }
            for (k, vb) in y {
                if !x.contains_key(k) && !vb.is_null() && !matches!(k.as_str(), "exported" | "sort" | "display") {
                    note(out, n, format!("{path}.{k}: only hlconv ({})", avatar_short(vb)));
                }
            }
        }
        (J::Array(x), J::Array(y)) => {
            if x.len() != y.len() {
                note(out, n, format!("{path}: {} vs {} entries", x.len(), y.len()));
            }
            for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                avatar_diff(&format!("{path}[{i}]"), va, vb, out, n);
            }
        }
        (J::Number(x), J::Number(y)) => {
            if (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs() > 1e-4 {
                note(out, n, format!("{path}: {x} vs {y}"));
            }
        }
        _ if a != b => note(out, n, format!("{path}: {} vs {}", avatar_short(a), avatar_short(b))),
        _ => {}
    }
}

fn note(out: &mut Vec<String>, n: &mut usize, s: String) {
    *n += 1;
    if out.len() < 200 {
        out.push(s);
    }
}

fn avatar_short(v: &serde_json::Value) -> String {
    let s = v.to_string();
    if s.len() > 120 { format!("{}...", &s[..s.char_indices().nth(117).map_or(s.len(), |(i, _)| i)]) } else { s }
}

pub fn main(mut args: impl Iterator<Item = String>) -> Result<()> {
    let sub = args.next().unwrap_or_default();
    let rest: Vec<String> = args.collect();
    match sub.as_str() {
        "avatar" => avatar_cmd(&rest),
        "probe" => probe(&rest),
        // `ui list|dump|census|loc ...`: HL's UMG widget blueprints (docs/design/hl-ui.md).
        "ui" => crate::hlui::cmd::main(&rest),
        "mesh" => mesh(&rest),
        "tex" => tex(&rest),
        // `sfx list <text>` / `sfx dump <bank> <out dir> [name keyword]`: HL's SFX banks as Ogg files.
        "sfx" => sfx_cmd(&rest),
        // `soundscape [--night] <region key>...`: what the ambience, music and emitters play there (rc84 audio).
        "soundscape" => crate::sfx::probe::main(&rest),
        // `soundscape-render <place> [--night] [--secs N] [--out f.wav] [--only bed|emitters|music]`:
        // the client's soundscape mixed offline into a WAV (rc86 audio; no window, no speakers).
        "soundscape-render" => crate::sfx::render::main(&rest),
        // Cache v14 bench: locate textures, then read each mip straight from the install.
        "texstream" => texstream_bench(&rest),
        "texppm" => texppm(&rest),
        "texpng" => texpng(&rest),
        "mat" => mat(&rest),
        "propmat" => propmat(&rest),
        "level" => level(&rest),
        "renderinv" => renderinv(&rest),
        "verify" => verify(&rest),
        "ism" => ism(&rest),
        "bakediff" => bakediff(&rest),
        "index" => index(&rest),
        "dungeons" => dungeons(&rest),
        "materialize" => materialize(&rest),
        // `oodle [--every N] [--limit N] [--dll <path>]`: the built-in Oodle decoder vs the DLL on
        // real blocks (docs/design/portability.md).
        "oodle" => oodle_cmd(&rest),
        // `skyart`: HL's horizon-to-zenith sky texture (BC6H, pure-Rust decode), its curves and the
        // cirrus mask into `<cache>/look/skyart.bin` (render::skyart), plus a table of the texture.
        "skyart" => {
            let (f, d) = crate::render::skyart::extract::run()?;
            println!("{} -> {}", d.describe(), f.display());
            println!("rows: v 0 = horizon .. v 1 = zenith (raw texels)");
            for &u in &[0.0f32, 0.25, 0.5, 0.75, 1.0] {
                let row: Vec<String> = [0.0f32, 0.25, 0.5, 0.75, 1.0].iter().map(|&v| { let c = d.h2z_at(u, v); format!("({:.4},{:.4},{:.4})", c[0], c[1], c[2]) }).collect();
                println!("U {u:.2}: v0..1 {}", row.join(" "));
            }
            for &alt in &[-30.0f32, -12.0, -6.0, 0.0, 10.0, 45.0] {
                let z = crate::render::skyart::tint_of(&d, alt, 90.0);
                let h = crate::render::skyart::tint_of(&d, alt, 0.0);
                println!("sun {alt:>5.1}: U {:.3} I {:.1} tint zenith ({:.3},{:.3},{:.3}) horizon ({:.3},{:.3},{:.3})", d.u_curve.eval(alt), d.i_curve.eval(alt), z[0], z[1], z[2], h[0], h[1], h[2]);
            }
            Ok(())
        }
        // `find <substring>`: package paths containing the substring (case-insensitive).
        "find" => {
            let (_, p) = open()?;
            let needle = rest.first().context("find <substring>")?.to_ascii_lowercase();
            let mut hits: Vec<&str> = p.packages().map(|(_, path, _)| path).filter(|path| path.to_ascii_lowercase().contains(&needle)).collect();
            hits.sort_unstable();
            for h in &hits {
                println!("{h}");
            }
            let mut loose: Vec<&str> = p.legacy_files()?.filter(|f| f.to_ascii_lowercase().contains(&needle)).collect();
            loose.sort_unstable();
            for f in &loose {
                println!("pak: {f}");
            }
            println!("{} packages, {} legacy pak files", hits.len(), loose.len());
            Ok(())
        }
        // `terrain <tile...> [--textures]`: our terrain layer vs hlconv's world cache, per tile.
        "terrain" => terrain_cmd(&rest),
        // `volumes-at x,y,z`: the streaming volumes (unpadded) containing a Bevy-space point.
        "volumes-at" => {
            let (install, p) = open()?;
            let v: Vec<f64> = rest.first().context("volumes-at x,y,z")?.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>()?;
            let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("index.json");
            let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, &path, false)?;
            let o = ix.origin_ue_cm;
            let ue = [v[0] * 100.0 + o[0], v[2] * 100.0 + o[1], v[1] * 100.0 + o[2]];
            for r in &ix.regions {
                for s in &r.streaming {
                    for vol in &s.volumes {
                        if vol.contains(ue, 0.0) {
                            let c = [(vol.center[0] - o[0]) / 100.0, (vol.center[2] - o[2]) / 100.0, (vol.center[1] - o[1]) / 100.0];
                            println!("{} {} {} {} center ({:.1},{:.1},{:.1}) size {:?} rot {:?} flags {:?}", r.key, s.name, vol.name, vol.shape, c[0], c[1], c[2], vol.size, vol.rotation, vol.flags.keys().collect::<Vec<_>>());
                        }
                    }
                }
            }
            Ok(())
        }
        // `tchain <package> <export>`: an export's template (archetype) chain and property names.
        "tchain" => {
            let (_, p) = open()?;
            let (pkg, name) = (rest.first().context("tchain <package> <export>")?, rest.get(1).context("tchain <package> <export>")?);
            let h = p.header_by_path(pkg)?;
            let i = (0..h.exports.len()).find(|&i| h.exports[i].name == *name).context("no such export")?;
            let mut cur = hlassets::zen::ObjRef::Export { pkg: h.id, index: i as u32 };
            for _ in 0..8 {
                let Ok(o) = Object::load_ref(&p, cur) else {
                    println!("  {cur:?}: not loadable");
                    break;
                };
                let names: Vec<&str> = o.props.0.iter().map(|x| x.name.as_str()).collect();
                println!("{} ({}) template raw {:?}: {names:?}", o.name(), o.header.path, o.header.exports[o.index].template);
                let t = o.template(&p);
                if t == hlassets::zen::ObjRef::Null {
                    println!("  template resolves to {:?}", p.resolve(&o.header, o.header.exports[o.index].template));
                    break;
                }
                cur = t;
            }
            Ok(())
        }
        // `census <out.tsv> [map-path-filter]`: every placed export's class across every map
        // (count, map count, sample maps) — the spell/world-interaction inventory
        // (docs/design/spell-world-interactions.md). Headers only, read uncached.
        "census" => {
            let (_, p) = open()?;
            let out = rest.first().context("census <out.tsv> [map filter] [owners:<ComponentClass>]")?;
            // `owners:<ComponentClass>` counts the classes of the actors owning that component instead.
            let owners_of = rest.iter().find_map(|s| s.strip_prefix("owners:")).map(str::to_owned);
            let filter = rest.get(1).filter(|s| !s.starts_with("owners:")).map(|s| s.to_ascii_lowercase());
            let maps: Vec<(u64, String)> = p.packages().filter(|(_, path, m)| *m && filter.as_ref().is_none_or(|f| path.to_ascii_lowercase().contains(f))).map(|(id, path, _)| (id, path.to_owned())).collect();
            let t = Instant::now();
            let census_one = |(id, path): &(u64, String)| -> Option<(String, std::collections::HashMap<String, u32>)> {
                let h = p.header_uncached(*id).ok()?;
                let mut m = std::collections::HashMap::<String, u32>::new();
                for i in 0..h.exports.len() {
                    let e = &h.exports[i];
                    if e.is_template() || e.data_offset == u64::MAX {
                        continue;
                    }
                    let cls = p.class_name(&h, i);
                    match &owners_of {
                        None => *m.entry(cls).or_default() += 1,
                        Some(c) if *c == cls => {
                            let owner = match p.resolve(&h, e.outer) {
                                hlassets::zen::ObjRef::Export { index, .. } if (index as usize) < h.exports.len() => p.class_name(&h, index as usize),
                                _ => "?".into(),
                            };
                            *m.entry(owner).or_default() += 1;
                        }
                        Some(_) => {}
                    }
                }
                Some((path.clone(), m))
            };
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
            let chunk = maps.len().div_ceil(threads).max(1);
            let per_map: Vec<(String, std::collections::HashMap<String, u32>)> = std::thread::scope(|s| {
                let hs: Vec<_> = maps.chunks(chunk).map(|c| s.spawn(|| c.iter().filter_map(census_one).collect::<Vec<_>>())).collect();
                hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });
            let mut agg: std::collections::BTreeMap<String, (u64, Vec<(String, u32)>)> = Default::default();
            for (map, m) in per_map {
                for (c, n) in m {
                    let e = agg.entry(c).or_default();
                    e.0 += n as u64;
                    e.1.push((map.clone(), n));
                }
            }
            let mut s = String::from("class\tcount\tmaps\tsample_maps\tall_maps\n");
            for (c, (n, mut ms)) in agg {
                ms.sort_by_key(|x| std::cmp::Reverse(x.1));
                let short = |(m, k): &(String, u32)| format!("{}:{k}", m.rsplit('/').next().unwrap_or(m));
                let sample: Vec<String> = ms.iter().take(6).map(short).collect();
                let all: Vec<String> = ms.iter().map(short).collect();
                s.push_str(&format!("{c}\t{n}\t{}\t{}\t{}\n", ms.len(), sample.join(" "), all.join(" ")));
            }
            std::fs::write(out, s)?;
            println!("{} maps censused in {:.1} s -> {out}", maps.len(), t.elapsed().as_secs_f32());
            Ok(())
        }
        // `objects [regions...]`: direct objects.json vs hlconv's exported tiers.
        "objects" => objects_cmd(&rest),
        // `audit [filters...] [--top N] [--decode] [--no-coverage] [--out <dir>]`: what HL places vs
        // what the runtime world exports and draws, per area (docs/design/asset-gaps.md).
        "audit" => audit_cmd(&rest),
        // `water`: our global water layer vs hlconv's (`regions/global_water/detail`).
        "water" => water_cmd(),
        // `waterproxy [world dir]`: which far water planes the tier loader hides under water bodies.
        "waterproxy" => {
            let dir = match rest.first() {
                Some(d) => std::path::PathBuf::from(d),
                None => locate::cache_dir(&locate::find_install()?.build_id)?.join("world"),
            };
            let (t, n) = crate::world::water_proxy::check_world(&dir)?;
            println!("{n} water-proxy transforms hidden in {t} tiers of {}", dir.display());
            Ok(())
        }
        // `pakcat <file> [out]`: a legacy pak file's bytes (size + head, or written to `out`).
        "pakcat" => {
            let (_, p) = open()?;
            let f = rest.first().context("pakcat <pak file path> [out]")?;
            let b = p.read_pak_file(f)?;
            match rest.get(1) {
                Some(out) => std::fs::write(out, &b)?,
                None => println!("{} bytes; head: {}", b.len(), String::from_utf8_lossy(&b[..b.len().min(600)])),
            }
            Ok(())
        }
        // `dump <package> <dir>`: every export's raw bytes + a meta.json (names, imports, native
        // offsets, classes) for offline format work.
        "dump" => {
            let (_, p) = open()?;
            let (pkg, dir) = (rest.first().context("dump <package> <dir>")?, std::path::PathBuf::from(rest.get(1).context("dump <package> <dir>")?));
            let h = p.header_by_path(pkg)?;
            std::fs::create_dir_all(&dir)?;
            let imports: Vec<String> = (0..h.imports.len()).map(|i| p.obj_name(p.resolve_package_index(&h, -(i as i32) - 1)).unwrap_or_default()).collect();
            let mut exports = vec![];
            for i in 0..h.exports.len() {
                let (native, class) = match Object::load(&p, h.clone(), i) {
                    Ok(o) => {
                        std::fs::write(dir.join(format!("{i}.bin")), &*o.bytes)?;
                        (o.native_pos as i64, p.class_name(&h, i))
                    }
                    Err(_) => (-1, p.class_name(&h, i)),
                };
                exports.push(serde_json::json!({"index": i, "name": h.exports[i].name, "class": class, "native_pos": native, "outer": h.exports[i].outer}));
            }
            let meta = serde_json::json!({"path": h.path, "names": h.names, "imports": imports, "exports": exports, "bulk_data_start": h.bulk_data_start, "chunk_len": h.chunk_len});
            std::fs::write(dir.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
            if h.chunk_len > h.bulk_data_start {
                std::fs::write(dir.join("bulk.bin"), p.package_range(&h, h.bulk_data_start, h.chunk_len - h.bulk_data_start)?)?;
            }
            for (ty, file) in [(3u8, "chunk_bulk.bin"), (4, "chunk_optional.bin"), (5, "chunk_mmap.bin")] {
                let key = hlassets::provider::chunk_key(h.id, 0, ty);
                if p.has_chunk(&key) {
                    std::fs::write(dir.join(file), p.read_chunk(&key)?)?;
                }
            }
            println!("{} exports -> {}", h.exports.len(), dir.display());
            Ok(())
        }
        // `encounters [--force] [filter]`: M4b's sweep of HL's placed spawn volumes
        // (`DynamicObjectVolume`), cached next to the runtime world (the server reads it).
        "encounters" => {
            let (install, p) = open()?;
            let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("encounters.json");
            if rest.iter().any(|a| a == "--force") {
                let _ = std::fs::remove_file(&path);
            }
            let t = Instant::now();
            let (dovs, cached) = hlassets::export::encounters::load_or_scan(&p, &path)?;
            let filter = rest.iter().find(|a| !a.starts_with("--")).map(|s| s.to_ascii_lowercase());
            for d in dovs.iter().filter(|d| filter.as_ref().is_none_or(|f| d.level.to_ascii_lowercase().contains(f) || d.guid.to_ascii_lowercase().contains(f) || d.items.iter().any(|i| i.name.to_ascii_lowercase().contains(f)))) {
                println!(
                    "{} {} {} [{}] ue ({:.0}, {:.0}, {:.0}) ext ({:.0}, {:.0}, {:.0}) trigger {:.0} items {}",
                    d.guid,
                    d.level,
                    d.name,
                    d.class,
                    d.center_ue[0],
                    d.center_ue[1],
                    d.center_ue[2],
                    d.extent_ue[0],
                    d.extent_ue[1],
                    d.extent_ue[2],
                    d.trigger_cm,
                    d.items.iter().map(|i| format!("{}:{} x{}-{}", i.ty, i.name, i.min, i.max)).collect::<Vec<_>>().join(", ")
                );
            }
            println!("{} spawn volumes ({}, {:.1} s) -> {}", dovs.len(), if cached { "cached" } else { "swept" }, t.elapsed().as_secs_f32(), path.display());
            Ok(())
        }
        // `gathering [--force] [filter]`: HL's harvest points, brewing stations, potting tables and
        // beast dens swept from the levels (docs/design/potions-gathering.md), cached next to the
        // runtime world (the server reads it).
        // `video [atlas...] [--force] [--helper <exe>]`: HL's moving-portrait Bink atlases
        // (`Movies/Atlas/*.bk2`) -> flipbooks in `<cache>/movies/Atlas/<name>/` via the external
        // binkhelper (docs/design/objects-format.md "Moving portraits"). Default: every atlas
        // the painting objects use. The `_LQ` variants are skipped.
        "video" => {
            let (install, _) = open()?;
            let cache = locate::cache_dir(&install.build_id)?;
            let force = rest.iter().any(|a| a == "--force");
            let helper = rest.iter().position(|a| a == "--helper").and_then(|i| rest.get(i + 1)).map(std::path::PathBuf::from).or_else(|| std::env::var_os("OPENHL_BINKHELPER").map(std::path::PathBuf::from)).or_else(|| shared::paths::openhl_path("tools").map(|t| t.join("binkhelper").join("binkhelper.exe"))).context("no binkhelper path")?;
            anyhow::ensure!(helper.is_file(), "binkhelper not found at {} (tools/binkhelper/README.md)", helper.display());
            let dir = install.root.join("Phoenix").join("Content").join("Movies").join("Atlas");
            let mut names: Vec<String> = rest.iter().enumerate().filter(|(i, a)| !a.starts_with("--") && (*i == 0 || rest[*i - 1] != "--helper")).map(|(_, a)| a.clone()).collect();
            if names.is_empty() {
                names = std::fs::read_dir(&dir)?.filter_map(|e| e.ok()).filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned())).filter(|n| n.starts_with("ATL_Portrait") && !n.ends_with("_LQ")).collect();
                names.sort();
            }
            for n in names {
                let t = Instant::now();
                let out = cache.join("movies").join("Atlas").join(&n);
                std::fs::create_dir_all(&out)?;
                let kept = hlassets::export::video::convert(&helper, &dir.join(format!("{n}.bk2")), &out, 512, 2, force)?;
                println!("{n}: {} ({:.0} s) -> {}", if kept == 0 { "already converted".to_owned() } else { format!("{kept} frames") }, t.elapsed().as_secs_f32(), out.display());
            }
            Ok(())
        }
        // `ambientaudio [--force]`: HL's placed ambience emitters (`AkComponent` + `AkAudioEvent`),
        // cached next to the runtime world (`<rt>/ambient_audio.json`); prints a per-event histogram.
        "ambientaudio" => {
            let (install, p) = open()?;
            let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("ambient_audio.json");
            if rest.iter().any(|a| a == "--force") {
                let _ = std::fs::remove_file(&path);
            }
            let t = Instant::now();
            let (e, cached) = hlassets::export::ambient_audio::load_or_scan(&p, &path)?;
            for (n, c) in hlassets::export::ambient_audio::histogram(&e).iter().take(40) {
                println!("{c:>6}  {n}");
            }
            println!("{} ambience emitters ({}, {:.1} s) -> {}", e.len(), if cached { "cached" } else { "swept" }, t.elapsed().as_secs_f32(), path.display());
            Ok(())
        }
        "gathering" => {
            let (install, p) = open()?;
            let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("gathering.json");
            if rest.iter().any(|a| a == "--force") {
                let _ = std::fs::remove_file(&path);
            }
            let t = Instant::now();
            let (points, cached) = hlassets::export::gathering::load_or_scan(&p, &path)?;
            let filter = rest.iter().find(|a| !a.starts_with("--")).map(|s| s.to_ascii_lowercase());
            let mut by: std::collections::BTreeMap<(String, String), (usize, std::collections::BTreeSet<String>)> = Default::default();
            for pt in &points {
                let e = by.entry((format!("{:?}", pt.category), pt.class.clone())).or_default();
                e.0 += 1;
                e.1.insert(pt.level.rsplit('/').next().unwrap_or(&pt.level).to_owned());
            }
            for ((cat, class), (n, levels)) in &by {
                println!("{cat:<13} {class:<44} {n:>6} in {:>4} map(s)", levels.len());
            }
            for pt in points.iter().filter(|pt| filter.as_ref().is_some_and(|f| pt.class.to_ascii_lowercase().contains(f) || pt.key.to_ascii_lowercase().contains(f))) {
                println!("  {} ue ({:.0}, {:.0}, {:.0}) yaw {:.0} parts {}", pt.key, pt.ue[0], pt.ue[1], pt.ue[2], pt.yaw_deg, pt.parts.len());
            }
            println!("{} gathering points ({}, {:.1} s) -> {}", points.len(), if cached { "cached" } else { "swept" }, t.elapsed().as_secs_f32(), path.display());
            Ok(())
        }
        // `skel <package...>`: native skeletal mesh / skeleton / animation decode summary.
        "skel" => skel_cmd(&rest),
        // `skelverify [set...] [--limit N]`: native skeletal decoding vs hlconv's glbs + sidecars.
        "skelverify" => skelverify_cmd(&rest),
        // `props <package> [export-name-substring]`: every export's tagged properties, compact,
        // object references resolved to `<package>.<object>` (UI widget/material research).
        "props" => {
            let (_, p) = open()?;
            let pkg = rest.first().context("props <package> [export filter]")?;
            let filter = rest.get(1).map(|s| s.to_ascii_lowercase());
            let h = p.header_by_path(pkg)?;
            for i in 0..h.exports.len() {
                let name = &h.exports[i].name;
                if filter.as_ref().is_some_and(|f| !name.to_ascii_lowercase().contains(f)) {
                    continue;
                }
                let class = p.class_name(&h, i);
                match Object::load(&p, h.clone(), i) {
                    Ok(o) => {
                        let mut s = String::new();
                        fmt_props(&p, &h, &o.props, &mut s);
                        println!("#{i} {name} ({class}): {s}");
                    }
                    Err(e) => println!("#{i} {name} ({class}): <{e:#}>"),
                }
            }
            Ok(())
        }
        // `font <UFont> [out dir]`: a composite font's faces (and their TTF/OTF files, to a scratch dir).
        "font" => {
            let (_, p) = open()?;
            let font = rest.first().context("font <UFont package> [out dir]")?;
            for (name, face) in hlassets::decode::font::typefaces(&p, font)? {
                match hlassets::decode::font::face_bytes(&p, &face) {
                    Ok(b) => {
                        println!("{name}: {face} ({} bytes)", b.len());
                        if let Some(dir) = rest.get(1) {
                            std::fs::create_dir_all(dir)?;
                            std::fs::write(std::path::Path::new(dir).join(format!("{}.ttf", face.rsplit('/').next().unwrap_or("face"))), &b)?;
                        }
                    }
                    Err(e) => println!("{name}: {face} ERROR {e:#}"),
                }
            }
            Ok(())
        }
        // `weapons`: the enemy weapon plan (assets/creature_weapons.ron) checked against the install,
        // headless: every weapon mesh decodes, every creature kind's rig has the bone each weapon
        // mounts on, and each (kind, variant) prints what it carries and where
        // (docs/design/enemies.md §13). Exits non-zero on a problem.
        "weapons" => {
            let weapons = crate::net::creature_weapons::load_table();
            let art = crate::net::creatures::load_table();
            let bones_of = |glb: &std::path::Path| -> Result<Vec<String>> {
                let b = std::fs::read(glb)?;
                let len = u32::from_le_bytes(b[12..16].try_into()?) as usize;
                let j: serde_json::Value = serde_json::from_slice(&b[20..20 + len])?;
                Ok(j["nodes"].as_array().map(|n| n.iter().filter_map(|x| x["name"].as_str().map(str::to_owned)).collect()).unwrap_or_default())
            };
            let mut bad = 0;
            for k in &weapons.0 {
                let Some(a) = art.get(&k.kind) else {
                    println!("{}: NOT in creatures.ron", k.kind);
                    bad += 1;
                    continue;
                };
                let body = a.meshes.first().context("kind without meshes")?;
                let bones = match crate::skel_native::ensure_prop_named(body).and_then(|p| bones_of(&p)) {
                    Ok(b) => b,
                    Err(e) => {
                        println!("{}: body mesh {body}: ERROR {e:#}", k.kind);
                        bad += 1;
                        continue;
                    }
                };
                for (i, set) in k.loadout.iter().enumerate() {
                    for w in set {
                        let m = match w.stow.as_ref() {
                            Some(s) => vec![crate::net::creature_weapons::hand_mount(w.hand), s.clone()],
                            None => vec![crate::net::creature_weapons::hand_mount(w.hand)],
                        };
                        let mesh = crate::skel_native::ensure_prop_named(&w.mesh);
                        let mut line = format!("{} [{}{}] {} {:?}:", k.kind, i, k.def.as_ref().map_or(String::new(), |d| format!(" def~{d}")), w.mesh, w.hand);
                        match &mesh {
                            Ok(p) => line += &format!(" mesh ok ({} KB)", std::fs::metadata(p).map_or(0, |m| m.len() / 1024)),
                            Err(e) => {
                                line += &format!(" MESH ERROR {e:#}");
                                bad += 1;
                            }
                        }
                        for mount in &m {
                            let ok = bones.iter().any(|b| b == &mount.bone);
                            let t = crate::net::creature_weapons::mount_transform(mount);
                            line += &format!(" | {} {} at ({:.3}, {:.3}, {:.3}) m", mount.bone, if ok { "found" } else { "MISSING" }, t.translation.x, t.translation.y, t.translation.z);
                            if !ok {
                                bad += 1;
                            }
                        }
                        println!("{line}");
                    }
                }
            }
            if bad > 0 {
                bail!("{bad} problem(s)");
            }
            println!("all weapon meshes decode and every mount bone exists");
            Ok(())
        }
        // `dtable <DataTable>`: rows, compact.
        "dtable" => {
            let (_, p) = open()?;
            let path = rest.first().context("dtable <DataTable package>")?;
            let h = p.header_by_path(path)?;
            for (name, props) in hlassets::decode::datatable::rows(&p, path)? {
                let mut s = String::new();
                fmt_props(&p, &h, &props, &mut s);
                println!("{name}: {s}");
            }
            Ok(())
        }
        // `daynight`: HL's day/night curves, rig parameters, star catalog and moon / Milky Way
        // textures → `<cache>\<build>\daynight\` (the client reads them from there).
        "daynight" => {
            let t = Instant::now();
            let dir = crate::daynight::extract::run()?;
            let data: crate::daynight::curves::DayNightData = serde_json::from_slice(&std::fs::read(dir.join(crate::daynight::extract::DATA_FILE))?)?;
            println!(
                "{} curves, {} slots, lat {} az offset {}, sun {} lux, moon {} lux -> {} ({:.1} s)",
                data.curves.len(),
                data.slots.len(),
                data.latitude_deg,
                data.azimuth_offset_deg,
                data.sun_lux,
                data.moon_lux,
                dir.display(),
                t.elapsed().as_secs_f32()
            );
            Ok(())
        }
        // `ppvolumes [--print <filter>]`: HL's post-process / render-settings volumes of the world's
        // levels, presets flattened → `<cache>\<build>\look\ppvolumes.json` (docs/design/visuals.md).
        "ppvolumes" => {
            let t = Instant::now();
            let f = crate::render::ppv::run()?;
            let d = crate::render::ppv::read_file(&f)?;
            let filter = rest.iter().position(|a| a == "--print").and_then(|i| rest.get(i + 1)).map(|s| s.to_ascii_lowercase());
            for v in d.volumes.iter().filter(|v| filter.as_ref().is_some_and(|f| v.name.to_ascii_lowercase().contains(f) || v.level.to_ascii_lowercase().contains(f))) {
                println!("{}", serde_json::to_string(v)?);
            }
            for n in &d.notes {
                println!("note: {n}");
            }
            println!("{} -> {} ({:.1} s)", crate::render::ppv::describe(&d), f.display(), t.elapsed().as_secs_f32());
            Ok(())
        }
        // `ppvolumes-world <key>`: one separate world's own (in-level) volumes, as the client
        // extracts them on entering it (RC40 render-152 dungeon look); printed, not cached.
        "ppvolumes-world" => {
            let t = Instant::now();
            let key = rest.first().context("usage: ppvolumes-world <world key>")?;
            let install = hlassets::locate::find_install()?;
            let p = hlassets::provider::Provider::for_install(&install)?;
            let d = crate::render::ppv::extract_world(&p, &install.build_id, key)?;
            for v in &d.volumes {
                println!("{}", serde_json::to_string(v)?);
            }
            for n in &d.notes {
                println!("note: {n}");
            }
            println!("{key}: {} ({:.1} s)", crate::render::ppv::describe(&d), t.elapsed().as_secs_f32());
            Ok(())
        }
        // `reflections [--print <filter>]`: HL's baked reflection captures of the world's levels →
        // `<cache>\<build>\look\reflections.json` + `.bin` (docs/design/render-fidelity-plan.md §2.1).
        "reflections" => {
            let t = Instant::now();
            let f = crate::render::reflections::run()?;
            let d = crate::render::reflections::read_file(&f)?;
            let filter = rest.iter().position(|a| a == "--print").and_then(|i| rest.get(i + 1)).map(|s| s.to_ascii_lowercase());
            for c in d.captures.iter().filter(|c| filter.as_ref().is_some_and(|f| c.name.to_ascii_lowercase().contains(f) || c.level.to_ascii_lowercase().contains(f))) {
                println!("{}", serde_json::to_string(c)?);
            }
            for n in d.notes.iter().rev().take(20) {
                println!("note: {n}");
            }
            // `--dump <filter> <dir>`: UE's mip 0 faces (linear ×255, clamped) and the re-oriented
            // Bevy cube (Reinhard), side by side per face, for the first 4 matching captures.
            if let Some(i) = rest.iter().position(|a| a == "--dump") {
                let (filt, dir) = (rest.get(i + 1).context("--dump <filter> <dir>")?.to_ascii_lowercase(), std::path::PathBuf::from(rest.get(i + 2).context("--dump <filter> <dir>")?));
                std::fs::create_dir_all(&dir)?;
                let bin = std::fs::read(f.with_file_name("reflections.bin"))?;
                for c in d.captures.iter().filter(|c| c.name.to_ascii_lowercase().contains(&filt) || c.level.to_ascii_lowercase().contains(&filt)).take(4) {
                    let mut at = c.offset as usize;
                    let mips: Vec<Vec<u8>> = c.mips.iter().map(|m| { let v = bin[at..at + *m as usize].to_vec(); at += *m as usize; v }).collect();
                    let n = c.size as usize;
                    let fb = mips[0].len() / 6;
                    let mut raw = vec![0u8; 6 * n * n * 4];
                    for face in 0..6 {
                        let px = hlassets::decode::bc6h::decode_image(&mips[0][face * fb..(face + 1) * fb], n, n);
                        for (k, v) in px.iter().enumerate() {
                            let (x, y) = (k % n, k / n);
                            let o = (y * 6 * n + face * n + x) * 4;
                            raw[o..o + 4].copy_from_slice(&[(v[0] * 255.0).clamp(0.0, 255.0) as u8, (v[1] * 255.0).clamp(0.0, 255.0) as u8, (v[2] * 255.0).clamp(0.0, 255.0) as u8, 255]);
                        }
                    }
                    let save = |rgba: Vec<u8>, w: usize, h: usize, out: std::path::PathBuf| -> Result<()> {
                        let img = bevy::image::Image::new(
                            bevy::render::render_resource::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
                            bevy::render::render_resource::TextureDimension::D2,
                            rgba,
                            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
                            bevy::asset::RenderAssetUsages::MAIN_WORLD,
                        );
                        img.try_into_dynamic().map_err(|e| anyhow::anyhow!("{e:?}"))?.save(&out)?;
                        Ok(())
                    };
                    let stem = c.name.replace(['/', '\\'], "_");
                    save(raw, 6 * n, n, dir.join(format!("{stem}_{}_ue.png", c.offset)))?;
                    let (spec, _) = crate::render::reflections::build_cubes(&mips, c.size, bevy::math::Quat::IDENTITY, bevy::math::Vec3::ONE, 1.0 / c.average_brightness.max(1e-4));
                    let data = spec.data.unwrap_or_default();
                    let mut bev = vec![0u8; 6 * n * n * 4];
                    // Layer-major: face f's mip 0 starts after the previous faces' whole chains.
                    let chain: usize = (0..c.mips.len()).map(|l| (n >> l).max(1).pow(2) * 8).sum();
                    for face in 0..6 {
                        for k in 0..n * n {
                            let o = face * chain + k * 8;
                            let ch = |j: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([data[o + j * 2], data[o + j * 2 + 1]]));
                            let tm = |v: f32| ((v / (1.0 + v)).powf(1.0 / 2.2) * 255.0) as u8;
                            let (x, y) = (k % n, k / n);
                            let q = (y * 6 * n + face * n + x) * 4;
                            bev[q..q + 4].copy_from_slice(&[tm(ch(0)), tm(ch(1)), tm(ch(2)), 255]);
                        }
                    }
                    save(bev, 6 * n, n, dir.join(format!("{stem}_{}_bevy.png", c.offset)))?;
                    println!("dumped {} ({}, avg {}) -> {}", c.name, c.level, c.average_brightness, dir.display());
                }
            }
            println!("{} captures -> {} ({:.1} s)", d.captures.len(), f.display(), t.elapsed().as_secs_f32());
            Ok(())
        }
        // `probes`: HL's baked WLightProbes volumes of the world's levels → `<cache>\<build>\look\probes.json`
        // + `.bin` (render/probes.rs, docs/design/render-fidelity-plan.md item 10).
        "probes" => {
            let t = Instant::now();
            let f = crate::render::probes::run()?;
            let d = crate::render::probes::read_file(&f)?;
            for n in d.notes.iter().rev().take(15) {
                println!("note: {n}");
            }
            println!("time keys: {:?}", d.time_keys.iter().map(|k| k.start).collect::<Vec<_>>());
            println!("{} probe volumes -> {} ({:.1} s)", d.volumes.len(), f.display(), t.elapsed().as_secs_f32());
            Ok(())
        }
        // `probes-meta <probes.json>`: adds the level properties and inside masks to a probes.json
        // in place (render/probes.rs `upgrade_meta`; writes probes_inside.bin next to it). Point it
        // at a copy to inspect the masks without touching the live cache.
        "probes-meta" => {
            let f = std::path::PathBuf::from(rest.first().context("probes-meta <probes.json>")?);
            let t = Instant::now();
            crate::render::probes::upgrade_meta(&f)?;
            let d = crate::render::probes::read_file(&f)?;
            for n in d.notes.iter().rev().take(3) {
                println!("note: {n}");
            }
            println!("{} probe volumes, meta {} ({:.1} s)", d.volumes.len(), d.meta, t.elapsed().as_secs_f32());
            Ok(())
        }
        "selftest" => {
            let bad = hlassets::decode::bc7::self_check();
            println!("bc7 tables: {}", if bad.is_empty() { "ok".to_owned() } else { format!("BAD {bad:?}") });
            Ok(())
        }
        _ => bail!("usage: openhl assets probe <package> [--props] | mesh <path> | tex <path> | mat <path> | level <umap>..."),
    }
}

/// Compact one-line rendering of tagged properties (`assets props`), object refs resolved.
fn fmt_props(p: &Provider, h: &hlassets::zen::PackageHeader, props: &hlassets::props::Properties, out: &mut String) {
    use std::fmt::Write;
    out.push('{');
    for (n, prop) in props.0.iter().enumerate() {
        if n > 0 {
            out.push_str(", ");
        }
        out.push_str(&prop.name);
        if prop.array_index != 0 {
            let _ = write!(out, "[{}]", prop.array_index);
        }
        out.push('=');
        fmt_value(p, h, &prop.value, out);
    }
    out.push('}');
}

fn fmt_value(p: &Provider, h: &hlassets::zen::PackageHeader, v: &hlassets::props::Value, out: &mut String) {
    use hlassets::props::Value as V;
    use std::fmt::Write;
    match v {
        V::Object(i) => {
            let r = p.resolve_package_index(h, *i);
            let _ = write!(out, "{}.{}", p.obj_package_path(r).unwrap_or_default(), p.obj_name(r).unwrap_or_else(|| format!("{r:?}")));
        }
        V::Struct { props, .. } => fmt_props(p, h, props, out),
        V::Array(a) => {
            out.push('[');
            for (n, x) in a.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                fmt_value(p, h, x, out);
            }
            out.push(']');
        }
        V::Map(m) => {
            out.push('[');
            for (n, (k, x)) in m.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                fmt_value(p, h, k, out);
                out.push_str(": ");
                fmt_value(p, h, x, out);
            }
            out.push(']');
        }
        V::SoftObject { path, sub } => {
            let _ = write!(out, "soft:{path}{}", if sub.is_empty() { String::new() } else { format!(":{sub}") });
        }
        V::Text(s) | V::Str(s) => {
            let _ = write!(out, "{s:?}");
        }
        V::Raw { ty, bytes, .. } => {
            let _ = write!(out, "<raw {ty} {bytes}B>");
        }
        other => {
            let _ = write!(out, "{other:?}");
        }
    }
}

/// `terrain <tile...> [--textures]`: exports each tile's terrain in memory and compares it with
/// hlconv's `regions/ol_<tile>/detail` (bins byte for byte, terrain.json field by field, and
/// with `--textures` the layer KTX2s in `materials/terrain_layers`).
fn terrain_cmd(args: &[String]) -> Result<()> {
    use serde_json::Value as J;
    let (install, p) = open()?;
    let world = locate::cache_dir(&install.build_id)?.join("world");
    let textures = args.iter().any(|a| a == "--textures");
    let origin = hlassets::decode::math::D3::new(354430.0, -443246.0, -83000.0);
    let (mut ok, mut bad) = (0usize, 0usize);
    let mut check = |c: bool, what: String| {
        if c {
            ok += 1;
        } else {
            bad += 1;
            println!("  MISMATCH {what}");
        }
    };
    for tile in args.iter().filter(|a| !a.starts_with("--")) {
        let t0 = Instant::now();
        let umap = format!("/Game/Levels/Overland/HOG/{}", tile.to_uppercase());
        let Some(t) = hlassets::export::terrain::export(&p, &umap, origin)? else {
            println!("{tile}: no landscape");
            continue;
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let dir = world.join("regions").join(format!("ol_{}", tile.to_lowercase())).join("detail");
        // Numbers compared as f64 (hlconv writes 1, we write 1.0).
        fn norm(v: J) -> J {
            match v {
                J::Number(n) => serde_json::json!(n.as_f64()),
                J::Array(a) => J::Array(a.into_iter().map(norm).collect()),
                J::Object(o) => J::Object(o.into_iter().map(|(k, v)| (k, norm(v))).collect()),
                x => x,
            }
        }
        let theirs: J = norm(serde_json::from_str(&std::fs::read_to_string(dir.join("terrain.json"))?)?);
        let ours = norm(t.json(theirs["layers_dir"].as_str().unwrap_or(""), |j| j.name.clone()));
        println!("{tile}: {} components, {} layer textures, exported in {ms:.0} ms", t.components, t.jobs.len());
        check(std::fs::read(dir.join("terrain_heights.bin"))? == t.heights, format!("{tile} heights.bin ({} bytes)", t.heights.len()));
        check(std::fs::read(dir.join("terrain_weights.bin"))? == t.weights, format!("{tile} weights.bin ({} bytes)", t.weights.len()));
        for key in ["source", "origin_ue_cm", "grid", "proxies", "materials", "bounds", "layers_dir", "layer_texture_size"] {
            check(ours[key] == theirs[key], format!("{tile} {key}: ours {} theirs {}", ours[key], theirs[key]));
        }
        let (oc, tc) = (ours["components"].as_array().cloned().unwrap_or_default(), theirs["components"].as_array().cloned().unwrap_or_default());
        check(oc.len() == tc.len(), format!("{tile} component count {} vs {}", oc.len(), tc.len()));
        for (a, b) in oc.iter().zip(&tc) {
            for key in ["name", "proxy", "section_base", "origin_m", "step_x_m", "step_y_m", "up_m", "bounds", "heights", "normals", "weights", "holes", "collision"] {
                check(a[key] == b[key], format!("{tile} {} {key}: ours {} theirs {}", a["name"], a[key], b[key]));
            }
        }
        let (ol, tl) = (ours["layers"].as_array().cloned().unwrap_or_default(), theirs["layers"].as_array().cloned().unwrap_or_default());
        check(ol.len() == tl.len(), format!("{tile} layer count {} vs {}", ol.len(), tl.len()));
        for (a, b) in ol.iter().zip(&tl) {
            for key in ["name", "key", "path", "kind", "diffuse", "normal", "tile_per_m", "normal_intensity", "tint", "match"] {
                check(a[key] == b[key], format!("{tile} layer {} {key}: ours {} theirs {}", a["name"], a[key], b[key]));
            }
        }
        if textures {
            let ldir = dir.join(theirs["layers_dir"].as_str().unwrap_or("terrain_layers"));
            for j in &t.jobs {
                let file = hlassets::export::terrain::layer_tex_file(&j.name, j.kind);
                let mine = hlassets::export::terrain::layer_texture(&p, j)?;
                check(std::fs::read(ldir.join(&file)).is_ok_and(|b| b == mine), format!("{tile} layer texture {file}"));
            }
        }
    }
    println!("terrain: {ok} checks passed, {bad} mismatched");
    Ok(())
}

/// Recursive JSON diff with numbers compared as f64; `skip` keys are ignored.
fn json_diff(path: &str, a: &serde_json::Value, b: &serde_json::Value, skip: &[&str], out: &mut Vec<String>) {
    use serde_json::Value as J;
    match (a, b) {
        (J::Object(x), J::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                if skip.contains(&k.as_str()) {
                    continue;
                }
                json_diff(&format!("{path}.{k}"), x.get(k).unwrap_or(&J::Null), y.get(k).unwrap_or(&J::Null), skip, out);
            }
        }
        (J::Array(x), J::Array(y)) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                json_diff(&format!("{path}[{i}]"), p, q, skip, out);
            }
        }
        (J::Number(x), J::Number(y)) if x.as_f64() == y.as_f64() => {}
        _ if a == b => {}
        _ => out.push(format!("{path}: ours {a} theirs {b}")),
    }
}

/// `objects [regions...]`: materialises the direct detail tiers of the given regions (default:
/// the castle wings hlconv exported objects for, plus every interior) and compares their
/// objects.json with hlconv's by object id: class, family, root and part transforms (≤ 1 mm,
/// ≤ 0.01°), part set / types / meshes / flags, and every family's params.
fn objects_cmd(args: &[String]) -> Result<()> {
    use serde_json::Value as J;
    let (install, p) = open()?;
    let cache = locate::cache_dir(&install.build_id)?;
    let hl_world = cache.join("world");
    let w = hlassets::export::world::RtWorld::open(std::sync::Arc::new(p), &install.build_id, &cache)?;
    let theirs_tiers = ["hw_clocktower", "hw_clocktowercourtyard", "hw_grandstaircase_master", "hw_grandstaircasetower"];
    let mut regions: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).cloned().collect();
    if regions.is_empty() {
        regions = theirs_tiers.iter().map(|s| s.to_string()).collect();
        regions.extend(w.index.regions.iter().filter(|r| r.kind == "interior").map(|r| r.key.clone()));
    }
    let t0 = Instant::now();
    let mut ours: std::collections::HashMap<String, (J, String, J)> = Default::default();
    for r in &regions {
        let rep = w.ensure_tier(r, "detail")?;
        let f = w.tier_dir(r, "detail").join("objects.json");
        let Ok(b) = std::fs::read(&f) else { continue };
        let j: J = serde_json::from_slice(&b)?;
        let meshes = j["meshes"].clone();
        for o in j["objects"].as_array().into_iter().flatten() {
            ours.insert(o["id"].as_str().unwrap_or("").to_owned(), (o.clone(), r.clone(), meshes.clone()));
        }
        if !rep.cached && rep.objects > 0 {
            println!("{r}: {} objects in {:.0} ms", rep.objects, rep.ms_objects);
        }
    }
    println!("ours: {} objects from {} regions in {:.1} s", ours.len(), regions.len(), t0.elapsed().as_secs_f64());
    let (mut ok, mut bad, mut missing) = (0usize, 0usize, 0usize);
    let mut by_family: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    let mut shown = 0;
    let mut check = |c: bool, what: String, fam: &str| {
        let e = by_family.entry(fam.to_owned()).or_default();
        if c {
            ok += 1;
            e.0 += 1;
        } else {
            bad += 1;
            e.1 += 1;
            if shown < 4000 {
                println!("  MISMATCH {what}");
                shown += 1;
            }
        }
    };
    let tf_close = |a: &J, b: &J| -> bool {
        let f = |v: &J, i: usize| v[i].as_f64().unwrap_or(f64::NAN);
        let dt = (0..3).map(|i| (f(a, i) - f(b, i)).abs()).fold(0.0, f64::max);
        let n = |v: &J| (3..7).map(|i| f(v, i) * f(v, i)).sum::<f64>().sqrt();
        let dot = ((3..7).map(|i| f(a, i) * f(b, i)).sum::<f64>() / (n(a) * n(b))).abs().min(1.0);
        let ds = (7..10).map(|i| (f(a, i) - f(b, i)).abs()).fold(0.0, f64::max);
        dt <= 0.001 && 2.0 * dot.acos().to_degrees() <= 0.01 && ds <= 1e-4
    };
    for t in theirs_tiers {
        let f = hl_world.join("regions").join(t).join("detail").join("objects.json");
        let Ok(b) = std::fs::read(&f) else { continue };
        let j: J = serde_json::from_slice(&b)?;
        let their_meshes = &j["meshes"];
        for o in j["objects"].as_array().into_iter().flatten() {
            let id = o["id"].as_str().unwrap_or("");
            let fam = o["family"].as_str().unwrap_or("?");
            let Some((m, region, our_meshes)) = ours.get(id) else {
                missing += 1;
                check(false, format!("MISSING {id} ({fam})"), fam);
                continue;
            };
            check(m["class"] == o["class"] && m["family"] == o["family"], format!("{id} class/family {} {} vs {} {}", m["class"], m["family"], o["class"], o["family"]), fam);
            check(tf_close(&m["t"], &o["t"]), format!("{id} root t ours {} theirs {} ({region})", m["t"], o["t"]), fam);
            let parts_of = |x: &J| -> std::collections::BTreeMap<String, J> { x["parts"].as_array().into_iter().flatten().map(|p| (p["name"].as_str().unwrap_or("").to_owned(), p.clone())).collect() };
            let (mp, op) = (parts_of(m), parts_of(o));
            check(mp.keys().eq(op.keys()), format!("{id} parts ours {:?} theirs {:?}", mp.keys().collect::<Vec<_>>(), op.keys().collect::<Vec<_>>()), fam);
            for (n, a) in &op {
                let Some(b) = mp.get(n) else { continue };
                check(tf_close(&a["t"], &b["t"]), format!("{id}.{n} t ours {} theirs {}", b["t"], a["t"]), fam);
                let path_of = |part: &J, meshes: &J| part["mesh"].as_str().map(|k| meshes[k]["path"].as_str().unwrap_or("?").to_lowercase());
                check(path_of(a, their_meshes) == path_of(b, our_meshes), format!("{id}.{n} mesh ours {:?} theirs {:?}", path_of(b, our_meshes), path_of(a, their_meshes)), fam);
                for k in ["type", "parent", "socket", "visible", "materials", "collision", "in_level", "skeletal", "anim", "moves"] {
                    check(a[k] == b[k], format!("{id}.{n} {k} ours {} theirs {}", b[k], a[k]), fam);
                }
                if a["level_t"].is_array() || b["level_t"].is_array() {
                    check(tf_close(&a["level_t"], &b["level_t"]), format!("{id}.{n} level_t"), fam);
                }
                let mut d = vec![];
                json_diff(&format!("{id}.{n}.mids"), &b["mids"], &a["mids"], &[], &mut d);
                check(d.is_empty(), d.join("; "), fam);
            }
            let mut d = vec![];
            json_diff(&format!("{id}.params"), &m["params"], &o["params"], &["hl"], &mut d);
            check(d.is_empty(), d.join("; "), fam);
            // The hl dump: same keys.
            let keys = |x: &J| -> std::collections::BTreeSet<String> { x["params"]["hl"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default() };
            let (km, ko) = (keys(m), keys(o));
            check(km == ko, format!("{id} hl keys: only ours {:?}, only theirs {:?}", km.difference(&ko).collect::<Vec<_>>(), ko.difference(&km).collect::<Vec<_>>()), fam);
        }
    }
    for (f, (g, b)) in &by_family {
        println!("  {f:<10} {g:>6} ok {b:>5} bad");
    }
    println!("objects: {ok} checks passed, {bad} mismatched, {missing} objects missing");
    Ok(())
}

fn water_cmd() -> Result<()> {
    let (install, p) = open()?;
    let world = locate::cache_dir(&install.build_id)?.join("world");
    let dir = world.join("regions").join("global_water").join("detail");
    let theirs: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("water.json"))?)?;
    let sources: Vec<String> = theirs["sources"].as_array().context("sources")?.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect();
    let t0 = Instant::now();
    let w = hlassets::export::water::export(&p, &sources, hlassets::decode::math::D3::new(354430.0, -443246.0, -83000.0))?;
    println!("water: {} bodies, {} swim volumes, {} files in {:.0} ms", w.bodies, w.swim_volumes, w.files.len(), t0.elapsed().as_secs_f64() * 1000.0);
    let mut diffs = vec![];
    json_diff("water", &w.json, &theirs, &["export_seconds", "direct", "notes"], &mut diffs);
    for d in &diffs {
        println!("  MISMATCH {d}");
    }
    let tex = dir.join(theirs["textures_dir"].as_str().unwrap_or("."));
    let mut same = 0;
    for f in &w.files {
        let ok = std::fs::read(tex.join(&f.name)).is_ok_and(|b| b == f.bytes);
        if ok {
            same += 1;
        } else if f.name.ends_with(".json") {
            let a: serde_json::Value = serde_json::from_slice(&f.bytes)?;
            let b: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(tex.join(&f.name)).unwrap_or_default()).unwrap_or_default();
            let mut d = vec![];
            json_diff(&f.name, &a, &b, &[], &mut d);
            if d.is_empty() {
                same += 1;
            } else {
                println!("  MISMATCH {}", d.join("; "));
            }
        } else {
            println!("  MISMATCH file {}", f.name);
        }
    }
    println!("water: json {} differences; files {same}/{} identical", diffs.len(), w.files.len());
    Ok(())
}

/// `materialize <region>[/<tier>]...`: the direct runtime path headless — produces tiers
/// from the game files into the runtime cache (as `--direct` does on demand), with timings.
fn materialize(args: &[String]) -> Result<()> {
    let t0 = Instant::now();
    let (install, p) = open()?;
    let cache = locate::cache_dir(&install.build_id)?;
    let w = hlassets::export::world::RtWorld::open(std::sync::Arc::new(p), &install.build_id, &cache)?;
    println!("runtime world {} ({} regions) open in {:.0} ms", w.root.display(), w.index.regions.len(), t0.elapsed().as_secs_f64() * 1000.0);
    for a in args {
        let (region, tiers): (&str, Vec<&str>) = match a.split_once('/') {
            Some((r, t)) => (r, vec![t]),
            None => (a.as_str(), vec!["detail", "proxy"]),
        };
        for tier in tiers {
            if w.index.region(region).is_some_and(|r| if tier == "detail" { r.detail.is_empty() } else { r.proxy.is_empty() }) {
                continue;
            }
            // One bad entry (an unknown region / tier) doesn't stop a warm-up batch.
            match w.ensure_tier(region, tier) {
                Ok(rep) => println!("{}", serde_json::to_string(&rep)?),
                Err(e) => println!("skip {region}/{tier}: {e:#}"),
            }
        }
    }
    println!("total {:.1} s", t0.elapsed().as_secs_f64());
    Ok(())
}

/// `dungeons [--force]`: lists every separate world (backlog item 4, docs/design/dungeons.md)
/// and its `DungeonEntrances` rows.
/// `dungeons <world key> [--force] [--materialize]`: builds (or loads) that one world's index,
/// and with `--materialize` also converts its `detail` tier (meshes/materials/textures), the
/// same on-demand path a player's first visit takes.
fn dungeons(args: &[String]) -> Result<()> {
    let (install, p) = open()?;
    let db = hlassets::gamedb::GameDb::open(&install)?;
    let rows = db.dungeon_entrance_rows()?;
    let entrances = hlassets::worldindex::dungeon_entrances_typed(rows);
    // `--inventory <out.tsv>`: every dungeon's puzzles / chests / enemies / bosses
    // (docs/design/dungeons-open-world.md §1).
    if let Some(out) = args.iter().position(|a| a == "--inventory").and_then(|i| args.get(i + 1)) {
        let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("encounters.json");
        let (vols, _) = hlassets::export::encounters::load_or_scan(&p, &path)?;
        return crate::dungeons::inventory::run(&p, &db, &vols, out);
    }
    let key = args.iter().find(|a| !a.starts_with("--")).cloned();
    let Some(key) = key else {
        let keys = db.dungeon_world_keys()?;
        // The Overland's own origin, so the first entrance of each world can be printed in this
        // engine's Bevy space — the same frame `goto`/`--at` take, and (`player_start` is always
        // `[0,0,0]`) exactly the offset a bot script's `goto x z` needs to walk to it.
        let origin = (|| -> Result<[f64; 3]> {
            let cache = locate::cache_dir(&install.build_id)?;
            let path = hlassets::export::world::rt_dir(&cache)?.join("world").join("index.json");
            let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, &path, false)?;
            Ok(ix.origin_ue_cm.map(f64::from))
        })()
        .unwrap_or([354430.0, -443246.0, -83000.0]);
        let to_bevy = |p: [f64; 3]| [(p[0] - origin[0]) * 0.01, (p[2] - origin[2]) * 0.01, (p[1] - origin[1]) * 0.01];
        println!("{} separate worlds ({} DungeonEntrances rows):", keys.len(), entrances.len());
        for k in &keys {
            let at: Vec<&hlassets::worldindex::DungeonEntrance> = entrances.iter().filter(|e| &e.world_key == k && !e.is_exit).collect();
            let exits = entrances.iter().filter(|e| &e.world_key == k && e.is_exit).count();
            let spot = at.first().map(|e| to_bevy(e.pos)).map(|b| format!(" first at bevy ({:.1}, {:.1}, {:.1})", b[0], b[1], b[2])).unwrap_or_default();
            println!("  {k:<32} {} entrance(s), {exits} exit(s){spot}", at.len());
        }
        return Ok(());
    };
    let force = args.iter().any(|a| a == "--force");
    let cache = locate::cache_dir(&install.build_id)?;
    let t = Instant::now();
    let path = hlassets::export::world::rt_dir(&cache)?.join("worlds").join(hlassets::export::sanitize(&key)).join("index.json");
    let (ix, cached) = hlassets::worldindex::load_or_build_separate_world(&p, &install.build_id, &key, &path, force)?;
    let r = &ix.regions[0];
    println!(
        "{key}: {} ({:.0} ms) -> {} ({} sublevel(s), root {})",
        if cached { "cached" } else { "built" },
        t.elapsed().as_secs_f64() * 1000.0,
        path.display(),
        r.detail.len() - 1,
        r.hl.get("root").and_then(|v| v.as_str()).unwrap_or("?")
    );
    for d in &r.detail {
        println!("  {d}");
    }
    for e in entrances.iter().filter(|e| e.world_key == key) {
        println!("  entrance {} #{} ue ({:.0}, {:.0}, {:.0}) yaw {:.0}{}", e.dungeon_name, e.entrance_index, e.pos[0], e.pos[1], e.pos[2], e.z_rot, if e.is_exit { " (exit)" } else { "" });
    }
    if args.iter().any(|a| a == "--materialize") {
        let rt = hlassets::export::world::RtWorld::open_separate_world(std::sync::Arc::new(p), &install.build_id, &cache, &key)?;
        let rep = rt.ensure_tier("dungeon", "detail")?;
        println!("materialized: {}", serde_json::to_string(&rep)?);
    }
    Ok(())
}

/// `index [--force] [--region <key>]`: builds (or loads) the world index and summarises it.
fn index(args: &[String]) -> Result<()> {
    let (install, p) = open()?;
    let force = args.iter().any(|a| a == "--force");
    let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("index.json");
    let t = Instant::now();
    let (ix, cached) = hlassets::worldindex::load_or_build(&p, &install.build_id, &path, force)?;
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    println!(
        "world index: {} regions ({}), {:.1} ms total, build {:.0} ms, {} KB at {}",
        ix.regions.len(),
        if cached { "cached" } else { "built" },
        t.elapsed().as_secs_f64() * 1000.0,
        ix.build_ms,
        bytes / 1024,
        path.display()
    );
    let mut kinds: std::collections::BTreeMap<&str, (usize, usize, usize)> = Default::default();
    for r in &ix.regions {
        let k = kinds.entry(r.kind.as_str()).or_default();
        k.0 += 1;
        k.1 += r.streaming.len();
        k.2 += r.streaming.iter().map(|s| s.volumes.len()).sum::<usize>();
    }
    for (k, (n, sets, vols)) in kinds {
        println!("  {k:<14} {n:>4} regions, {sets:>4} streaming sets, {vols:>5} volumes");
    }
    let pk = |k: &str| ix.portals.iter().filter(|p| p.kind == k).count();
    let linked = ix.portals.iter().filter(|p| p.kind == "ak_portal" && p.front != p.back).count();
    println!(
        "  portal graph: {} acoustic portals ({linked} join different areas), {} rooms, {} doors; {} dungeon entrances; far foliage: {}",
        pk("ak_portal"),
        pk("ak_room"),
        pk("door"),
        ix.dungeon_entrances.len(),
        ix.far_foliage.as_ref().map_or("none".to_owned(), |f| format!("{} tiles, {} instances, {} types", f.tiles.len(), f.total_instances, f.types.len()))
    );
    if let Some(key) = args.iter().position(|a| a == "--region").and_then(|i| args.get(i + 1)) {
        let r = ix.region(key).context("no such region")?;
        println!("{}", serde_json::to_string_pretty(r)?);
    }
    for n in ix.notes.iter().filter(|n| !n.contains("no exterior content")).take(30) {
        println!("  note: {n}");
    }
    Ok(())
}

/// `bakediff <material path>`: our imposter bake vs hlconv's, level 0 decoded, per channel.
fn bakediff(args: &[String]) -> Result<()> {
    use hlassets::decode::{bcn, material, texture};
    use hlassets::export::{bake, ktx2};
    let (install, p) = open()?;
    let m = material::decode_path(&p, &args[0])?;
    let names: Vec<(String, hlassets::zen::ObjRef)> = m.texture_refs.iter().filter_map(|r| Some((p.obj_name(*r)?, *r))).collect();
    let load = |n: &str| -> Option<texture::Texture> {
        let (_, r) = names.iter().find(|(k, _)| k.eq_ignore_ascii_case(n))?;
        let t = texture::decode_object(&p, &Object::load_ref(&p, *r).ok()?).ok()?;
        println!("  source {n}: {} {}x{} srgb {}", t.pixel_format, t.width, t.height, t.srgb);
        Some(t)
    };
    let dir = locate::cache_dir(&install.build_id)?.join("world").join("materials");
    let files = bake::run(&m, &load)?;
    for (f, ours) in files.iter().filter(|(f, _)| f.ends_with(".ktx2")) {
        let theirs = std::fs::read(dir.join(f))?;
        println!("{f} identical = {}", &theirs == ours);
    }
    // Which mask blocks / indices do the differing texels come from?
    if let Some(mask) = load(&format!("{}_A", m.name.replace("MI_", "T_").trim_end_matches("_IMP"))).or_else(|| {
        m.textures.iter().find(|t| t.0 == "Opacity").and_then(|t| t.1.as_ref()).and_then(|p| load(p.rsplit('/').next().unwrap()))
    }) {
        let top = &mask.mips[0];
        let (f, ours) = files.iter().find(|(f, _)| f.ends_with(".ktx2")).unwrap();
        let theirs = std::fs::read(dir.join(f))?;
        let (a, b) = (ktx2::read_info(&theirs)?, ktx2::read_info(ours)?);
        let w = a.width;
        let da = bcn::decode_level("PF_DXT5", w, a.height, &theirs[a.levels[0].0..a.levels[0].0 + a.levels[0].1]).unwrap();
        let db = bcn::decode_level("PF_DXT5", w, a.height, &ours[b.levels[0].0..b.levels[0].0 + b.levels[0].1]).unwrap();
        let mut hist: std::collections::BTreeMap<String, usize> = Default::default();
        let mut shown = 0;
        for i in 0..(w * a.height) as usize {
            if da.d[i * 4 + 3] == db.d[i * 4 + 3] {
                continue;
            }
            let (x, y) = (i as u32 % w, i as u32 / w);
            let (bx, by) = (x / 4, y / 4);
            let bi = (by * (top.width / 4) + bx) as usize * 8;
            let blk = &top.data[bi..bi + 8];
            let mut bits = 0u64;
            for k in 0..6 {
                bits |= (blk[2 + k] as u64) << (8 * k);
            }
            let t = ((y % 4) * 4 + x % 4) as u64;
            let code = (bits >> (3 * t)) & 7;
            let key = format!("{} code {code}", if blk[0] > blk[1] { "8-mode" } else { "6-mode" });
            *hist.entry(key).or_default() += 1;
            if shown < 6 {
                shown += 1;
                println!("  texel ({x},{y}): theirs a {} ours a {}, block a0 {} a1 {} code {code}", da.d[i * 4 + 3], db.d[i * 4 + 3], blk[0], blk[1]);
            }
        }
        println!("  differing texels by mask block mode/code: {hist:?}");
    }
    for (f, ours) in files.iter().filter(|(f, _)| f.ends_with(".ktx2")) {
        let theirs = std::fs::read(dir.join(f))?;
        let (a, b) = (ktx2::read_info(&theirs)?, ktx2::read_info(ours)?);
        for lv in 0..a.levels.len().min(3) {
            let (w, h) = ((a.width >> lv).max(1), (a.height >> lv).max(1));
            let da = bcn::decode_level("PF_DXT5", w, h, &theirs[a.levels[lv].0..a.levels[lv].0 + a.levels[lv].1]).context("decode")?;
            let db = bcn::decode_level("PF_DXT5", w, h, &ours[b.levels[lv].0..b.levels[lv].0 + b.levels[lv].1]).context("decode")?;
            let mut max = [0i32; 4];
            let mut n = [0usize; 4];
            for (x, y) in da.d.chunks(4).zip(db.d.chunks(4)) {
                for c in 0..4 {
                    let d = (x[c] as i32 - y[c] as i32).abs();
                    max[c] = max[c].max(d);
                    n[c] += (d > 0) as usize;
                }
            }
            let blocks_diff = theirs[a.levels[lv].0..a.levels[lv].0 + a.levels[lv].1].chunks(16).zip(ours[b.levels[lv].0..b.levels[lv].0 + b.levels[lv].1].chunks(16)).filter(|(x, y)| x != y).count();
            println!("{f} level {lv} {w}x{h}: blocks differing {blocks_diff}; texels differing r/g/b/a {n:?}, max diff {max:?}");
        }
    }
    Ok(())
}

/// `ism <umap> <export name>`: raw per-instance layout of an ISM component (debugging).
fn ism(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    let h = p.header_by_path(&args[0])?;
    let i = h.exports.iter().position(|e| e.name == args[1]).context("no such export")?;
    let o = Object::load(&p, h.clone(), i)?;
    println!("{} bytes, native at {}", o.bytes.len(), o.native_pos);
    let b = &o.bytes[o.native_pos..];
    println!("first native bytes: {:02x?}", &b[..b.len().min(96)]);
    // Bulk header at +4 (after LODData count 0 + bCooked): element size, count, then two elements as u32/f32.
    if b.len() >= 16 + 320 {
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        println!("elem size {} count {}", u(8), u(12));
        for e in 0..2 {
            let base = 16 + e * u(8) as usize;
            let words: Vec<String> = (0..u(8) as usize / 4).map(|k| {
                let v = u(base + k * 4);
                let f = f32::from_bits(v);
                if f.is_finite() && f.abs() > 1e-6 && f.abs() < 1e7 { format!("{f}") } else { format!("#{v}") }
            }).collect();
            println!("  elem {e}: {}", words.join(" "));
        }
    }
    match hlassets::decode::level::per_instance_data(&o) {
        Ok(v) => {
            println!("{} instances", v.len());
            for m in v.iter().take(4) {
                println!("  {m:?}");
            }
        }
        Err(e) => println!("error {e:#}"),
    }
    Ok(())
}

/// `verify <filter|region...> [--world <dir>] [--level <dir>] [--no-textures]`
fn verify(args: &[String]) -> Result<()> {
    let (install, p) = open()?;
    let mut filters = vec![];
    let mut world = None;
    let mut levels = vec![];
    let mut textures = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--world" => world = it.next().map(std::path::PathBuf::from),
            "--level" => levels.extend(it.next().map(std::path::PathBuf::from)),
            "--no-textures" => textures = false,
            f => filters.push(f.to_owned()),
        }
    }
    let cache = locate::cache_dir(&install.build_id)?;
    let world = world.unwrap_or_else(|| cache.join("world"));
    let t = Instant::now();
    let mut total = hlassets::verify::Report { label: "TOTAL".into(), ..Default::default() };
    for l in &levels {
        let r = hlassets::verify::verify_level(&p, l, textures)?;
        println!("{r}");
        total.merge(r);
    }
    if !filters.is_empty() {
        for r in hlassets::verify::verify_world(&p, &world, &filters, textures, &Default::default())? {
            println!("{r}");
            total.merge(r);
        }
    }
    println!("{total}");
    println!("verify took {:.1} s", t.elapsed().as_secs_f32());
    Ok(())
}

fn mesh(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    for path in args {
        let t = Instant::now();
        let m = hlassets::decode::staticmesh::decode(&p, path)?;
        println!(
            "{} ({:.1} ms): {} LODs (+{} skipped {:?}), bounds o={:?} e={:?} r={}, screen {:?}",
            m.path,
            t.elapsed().as_secs_f32() * 1000.0,
            m.lods.len(),
            m.skipped_lods.len(),
            m.skipped_lods,
            m.origin,
            m.extent,
            m.radius,
            m.screen_sizes
        );
        for s in &m.materials {
            println!("  slot {:<32} {:<48} {:?}", s.slot_name, s.material_name, s.material_path);
        }
        for l in &m.lods {
            println!(
                "  LOD{} [{}]: {} verts, {} tris, {} uv sets, colors {}, hp tangents {}, sections {:?}",
                l.index,
                l.source,
                l.positions.len(),
                l.triangles(),
                l.uvs.len(),
                l.colors.is_some(),
                l.high_precision_tangents,
                l.sections.iter().map(|s| (s.material_index, s.num_triangles)).collect::<Vec<_>>()
            );
        }
    }
    Ok(())
}

/// `sfx list <text>`: SFX bank paths containing the text. `sfx dump <bank> <out dir> [keyword]`:
/// every event of the bank, each of its random variants converted to Ogg (the runtime SFX cache
/// path, `hlassets::sfx`) and copied out as `<bank>__<event name or id>__<media>.ogg`. Event names
/// come from the install's `/Game/WWise/Events` paths containing the keyword (default: the bank).
fn sfx_cmd(args: &[String]) -> Result<()> {
    let install = locate::find_install()?;
    let cache = hlassets::sfx::SfxCache::open(&install)?;
    match args.first().map(String::as_str) {
        Some("list") => {
            let needle = args.get(1).map_or(String::new(), |s| s.to_ascii_lowercase());
            for b in cache.all_banks().into_iter().filter(|b| b.contains(&needle)) {
                println!("{b}");
            }
            Ok(())
        }
        Some("dump") => {
            let bank = args.get(1).context("sfx dump <bank> <out dir> [keyword]")?;
            let out = std::path::PathBuf::from(args.get(2).context("sfx dump <bank> <out dir> [keyword]")?);
            std::fs::create_dir_all(&out)?;
            let loaded = cache.bank(bank)?;
            let stem = loaded.path.rsplit('/').next().unwrap_or(bank).trim_end_matches(".bnk").trim_end_matches("_akb").to_owned();
            let keyword = args.get(3).cloned().unwrap_or_else(|| stem.clone());
            let (_, p) = open()?;
            let names = hlassets::wwise::names::scan(p.packages(), &keyword);
            let mut events: Vec<u32> = loaded.bank.objects.iter().filter(|(_, o)| matches!(o, hlassets::wwise::Obj::Event(_))).map(|(id, _)| *id).collect();
            events.sort();
            let mut n = 0;
            for id in events {
                let name = names.get(&id).cloned().unwrap_or_else(|| format!("ev{id}"));
                let mut media = std::collections::BTreeSet::new();
                for k in 0..12usize {
                    media.extend(loaded.event_media(id, &std::collections::HashMap::new(), &mut |len| k % len.max(1)));
                }
                for m in media {
                    match cache.ogg_path(&loaded, m) {
                        Ok(src) => {
                            let dst = out.join(format!("{stem}__{name}__{m}.ogg"));
                            std::fs::copy(&src, &dst)?;
                            println!("{}", dst.display());
                            n += 1;
                        }
                        Err(e) => println!("{name} media {m}: ERROR {e:#}"),
                    }
                }
            }
            println!("{n} file(s) from {}", loaded.path);
            Ok(())
        }
        _ => bail!("usage: openhl assets sfx list <text> | dump <bank> <out dir> [keyword]"),
    }
}

fn tex(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    for path in args {
        let t = Instant::now();
        let x = hlassets::decode::texture::decode(&p, path)?;
        println!(
            "{} [{}] {} {}x{} srgb={} {} {} virtual={} ({:.1} ms)",
            x.path,
            x.class,
            x.pixel_format,
            x.width,
            x.height,
            x.srgb,
            x.compression_settings,
            x.lod_group,
            x.is_virtual,
            t.elapsed().as_secs_f32() * 1000.0
        );
        for m in &x.mips {
            println!("  {}x{}x{} {} bytes [{}]", m.width, m.height, m.depth, m.data.len(), m.source);
        }
    }
    Ok(())
}

/// `texstream <package>...`: cache v14's install streaming, timed. Per texture: locate (package
/// header + export, no payload), then each mip read on its own (`decode::texture::read_mip`), checked
/// against a full decode. Prints per-texture lines and a summary (locate / top mip / mips 1.. / tail).
fn texstream_bench(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    let (mut loc_ms, mut top_ms, mut rest_ms, mut tail_ms, mut top_mb) = (vec![], vec![], vec![], vec![], 0.0f64);
    let (mut inline, mut mips_total) = (0usize, 0usize);
    for path in args {
        let t = Instant::now();
        let l = match hlassets::decode::texture::locate(&p, path) {
            Ok(l) => l,
            Err(e) => {
                println!("{path}: locate failed: {e:#}");
                continue;
            }
        };
        let lm = t.elapsed().as_secs_f64() * 1000.0;
        loc_ms.push(lm);
        let mut per = vec![];
        let mut bytes = vec![];
        for m in &l.mips {
            let t = Instant::now();
            let b = hlassets::decode::texture::read_mip(&p, &l.package, m)?;
            per.push(t.elapsed().as_secs_f64() * 1000.0);
            bytes.push(b);
            mips_total += 1;
            if matches!(m.src, hlassets::decode::texture::MipSrc::Inline { .. }) {
                inline += 1;
            }
        }
        // Same bytes as a full decode.
        let full = hlassets::decode::texture::decode(&p, path)?;
        anyhow::ensure!(full.mips.len() == bytes.len() && full.mips.iter().zip(&bytes).all(|(a, b)| a.data == *b), "{path}: streamed mips differ from a full decode");
        if let Some(t0) = per.first() {
            top_ms.push(*t0);
            top_mb += bytes[0].len() as f64 / 1048576.0;
        }
        rest_ms.push(per.iter().skip(1).sum::<f64>());
        tail_ms.push(l.mips.iter().zip(&per).filter(|(m, _)| m.w.max(m.h) <= 64).map(|(_, t)| *t).sum::<f64>());
        println!(
            "{} {} {}x{}: locate {lm:.1} ms, mips {}",
            l.package,
            l.pixel_format,
            l.mips.first().map_or(0, |m| m.w),
            l.mips.first().map_or(0, |m| m.h),
            per.iter().zip(&l.mips).map(|(t, m)| format!("{}:{t:.2}", m.w)).collect::<Vec<_>>().join(" ")
        );
    }
    let stat = |v: &mut Vec<f64>| -> String {
        if v.is_empty() {
            return "-".into();
        }
        v.sort_by(f64::total_cmp);
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        format!("mean {mean:.2} p50 {:.2} p90 {:.2} max {:.2} ms", v[v.len() / 2], v[v.len() * 9 / 10], v[v.len() - 1])
    };
    println!("--- {} textures, {mips_total} mips ({inline} inline); all streamed mips identical to a full decode", loc_ms.len());
    println!("locate        : {}", stat(&mut loc_ms));
    println!("top mip       : {} ({:.1} MiB total)", stat(&mut top_ms), top_mb);
    println!("mips 1..      : {}", stat(&mut rest_ms));
    println!("tail (<=64 px): {}", stat(&mut tail_ms));
    Ok(())
}

/// `texppm <package> <out.ppm> [--mip N]`: decodes one mip (default 0, the largest) to a binary PPM
/// (P6) for visual inspection without a GPU — `hlassets::decode::bcn::decode_level` only understands
/// BC1/BC3/BC4/BC5 and raw 8-bit formats; anything else is reported and skipped.
fn texppm(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    let path = args.first().context("texppm <package> <out.ppm> [--mip N]")?;
    let out = args.get(1).context("texppm <package> <out.ppm> [--mip N]")?;
    let mip = args.iter().position(|a| a == "--mip").and_then(|i| args.get(i + 1)).map(|s| s.parse::<usize>()).transpose()?.unwrap_or(0);
    let x = hlassets::decode::texture::decode(&p, path)?;
    let m = x.mips.get(mip).with_context(|| format!("{path}: no mip {mip} ({} mips)", x.mips.len()))?;
    let img = hlassets::decode::bcn::decode_level(&x.pixel_format, m.width, m.height, &m.data)
        .with_context(|| format!("{path}: decode_level doesn't understand {} (mip {}x{}, {} bytes [{}])", x.pixel_format, m.width, m.height, m.data.len(), m.source))?;
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    use std::io::Write;
    write!(f, "P6\n{} {}\n255\n", img.w, img.h)?;
    let mut rgb = Vec::with_capacity((img.w * img.h * 3) as usize);
    for px in img.d.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    f.write_all(&rgb)?;
    println!("{path}: mip {mip} {}x{} ({}, srgb={}) -> {out}", img.w, img.h, x.pixel_format, x.srgb);
    Ok(())
}

/// `texpng <outdir> <package>...`: each texture's top decodable mip as an RGBA PNG (research;
/// write only under a scratch dir — game art never goes into the repo).
fn texpng(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    let dir = std::path::PathBuf::from(args.first().context("texpng <outdir> <package>...")?);
    std::fs::create_dir_all(&dir)?;
    for path in &args[1..] {
        let res = (|| -> Result<String> {
            let x = hlassets::decode::texture::decode(&p, path)?;
            let img = hlassets::export::texture::decode_rgba(&x)?;
            let name = path.rsplit('/').next().unwrap_or(path);
            let out = dir.join(format!("{name}.png"));
            let rgba = bevy::image::Image::new(
                bevy::render::render_resource::Extent3d { width: img.w, height: img.h, depth_or_array_layers: 1 },
                bevy::render::render_resource::TextureDimension::D2,
                img.d.clone(),
                bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
                bevy::asset::RenderAssetUsages::MAIN_WORLD,
            );
            rgba.try_into_dynamic().map_err(|e| anyhow::anyhow!("{e:?}"))?.save(&out)?;
            Ok(format!("{}x{} {} srgb={} -> {}", img.w, img.h, x.pixel_format, x.srgb, out.display()))
        })();
        match res {
            Ok(s) => println!("{path}: {s}"),
            Err(e) => println!("{path}: ERROR {e:#}"),
        }
    }
    Ok(())
}

fn mat(args: &[String]) -> Result<()> {
    let (_, p) = open()?;
    for path in args {
        let m = hlassets::decode::material::decode_path(&p, path)?;
        println!("{} [{}]", m.path, m.class);
        for c in &m.chain {
            println!("  chain {} [{}] parent {:?} render {:?} refs {}", c.name, c.class, c.parent, c.render, c.referenced_textures.len());
        }
        for t in &m.textures {
            println!("  tex {} = {:?} ({})", t.0, t.1, t.2);
        }
        for s in &m.scalars {
            println!("  scalar {} = {} ({})", s.0, s.1, s.2);
        }
        for v in &m.vectors {
            println!("  vector {} = {:?} ({})", v.0, v.1, v.2);
        }
        for s in &m.switches {
            println!("  switch {} = {} ({})", s.0, s.1, s.2);
        }
    }
    Ok(())
}

/// `propmat <skeletal mesh package> [outdir]`: decodes one skeletal mesh's LOD0 and its
/// material JSONs/textures into `outdir` (default a scratch dir) exactly as `skel_native`
/// does for `props://`, printing what was written/failed — a headless repro for "a prop's
/// material comes in white" without opening a window (docs/design/portability.md "wand white").
fn propmat(args: &[String]) -> Result<()> {
    use hlassets::export::skelcache;
    let (_, p) = open()?;
    let package = args.first().context("propmat <package> [outdir]")?;
    let outdir = args.get(1).map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("openhl_propmat"));
    std::fs::create_dir_all(&outdir)?;
    let d = skelcache::decode_file(&p, package, None)?;
    println!("decoded {package}: class {}, skeleton {:?}, {} glb bytes", d.class, d.skeleton, d.glb.len());
    let h = p.header_by_path(package)?;
    let name = h.main_export().map(|i| h.exports[i].name.clone()).unwrap_or_default();
    let glb = outdir.join(format!("{name}.glb"));
    let bytes = skelcache::write_decoded(&glb, &d)?;
    println!("wrote {} + sidecar ({bytes} bytes) to {}", glb.display(), outdir.display());
    let (written, failed) = skelcache::write_materials(&p, &glb, &outdir)?;
    println!("materials written ({}): {:?}", written.len(), written);
    println!("materials failed ({}): {:?}", failed.len(), failed);
    Ok(())
}

/// `renderinv <umap...>`: how HL's own data asks the renderer to treat the given levels'
/// mesh components (docs/design/render-performance.md): component kinds and instance
/// counts, LOD chains + screen sizes, per-component cull distances, shadow flags,
/// occluder/min-LOD flags, and the culling/visibility actors present.
fn renderinv(args: &[String]) -> Result<()> {
    use hlassets::decode::{level, math::D3};
    use std::collections::BTreeMap;
    let (_, p) = open()?;
    let opts = level::Options { world_mode: true, radius_cm: None, origin: D3::new(354430.0, -443246.0, -83000.0), no_placement: false };
    let mut g = level::Gatherer::new(&p, opts);
    for u in args {
        g.gather(u);
    }
    g.finish();
    let insts: Vec<level::Instance> = g.out.instances.iter().filter(|i| !i.world.is_empty()).cloned().collect();
    let mut kinds: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut flags: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut add = |k: String, n: usize| {
        let e = flags.entry(k).or_default();
        e.0 += 1;
        e.1 += n;
    };
    let mut lod_hist: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    let mut screen: BTreeMap<String, usize> = BTreeMap::new();
    let mut small_shadow = (0usize, 0usize);
    for i in &insts {
        let n = i.world.len();
        let k = kinds.entry(i.kind).or_default();
        k.0 += 1;
        k.1 += n;
        let r = i.comp;
        let cast = g.prop_bool(r, "CastShadow").unwrap_or(true);
        let dyn_ = g.prop_bool(r, "bCastDynamicShadow").unwrap_or(true);
        add(format!("CastShadow={cast} bCastDynamicShadow={dyn_}"), n);
        if g.prop_bool(r, "bCastFarShadow").unwrap_or(false) {
            add("bCastFarShadow".into(), n);
        }
        if g.prop_bool(r, "bCastInsetShadow").unwrap_or(false) {
            add("bCastInsetShadow".into(), n);
        }
        if g.prop_bool(r, "bCastContactShadow").is_some_and(|b| !b) {
            add("bCastContactShadow=false".into(), n);
        }
        if g.prop_bool(r, "bUseAsOccluder").is_some_and(|b| !b) {
            add("bUseAsOccluder=false".into(), n);
        }
        if g.prop_bool(r, "bOverrideMinLOD").unwrap_or(false) {
            add(format!("MinLOD={}", g.prop_i32(r, "MinLOD").unwrap_or(0)), n);
        }
        if let Some(f) = g.prop_i32(r, "ForcedLodModel").filter(|f| *f > 0) {
            add(format!("ForcedLodModel={f}"), n);
        }
        if let Some(m) = g.prop(r, "Mobility", |_, v| v.as_name().map(str::to_owned)) {
            add(format!("Mobility={}", m.rsplit("::").next().unwrap_or(&m)), n);
        }
        if g.prop_bool(r, "bVisibleInRayTracing").is_some_and(|b| !b) {
            add("bVisibleInRayTracing=false".into(), n);
        }
        let ld = g.prop_f32(r, "LDMaxDrawDistance").unwrap_or(0.0);
        let md = g.prop_f32(r, "CachedMaxDrawDistance").unwrap_or(0.0);
        let ice = g.prop_i32(r, "InstanceEndCullDistance").unwrap_or(0);
        let cull = if ice > 0 {
            format!("cull: ISM InstanceEndCullDistance {}", bucket_m(ice as f32 / 100.0))
        } else if md > 0.0 || ld > 0.0 {
            format!("cull: Cached/LDMaxDrawDistance {}", bucket_m(md.max(ld) / 100.0))
        } else {
            "cull: none".into()
        };
        add(cull, n);
        if let Some(sm) = g.out.meshes.get(&i.mesh).and_then(|m| m.summary.clone()) {
            let l = lod_hist.entry(sm.lods.len()).or_default();
            l.0 += 1;
            l.1 += n;
            for (li, s) in sm.screen_sizes.iter().enumerate().skip(1).take(sm.lods.len().saturating_sub(1)) {
                *screen.entry(format!("LOD{li} @ screen {}", (s * 100.0).round() / 100.0)).or_default() += n;
            }
            // Small props (bounding radius < 1 m) that HL lets cast dynamic shadows.
            if sm.radius < 100.0 {
                small_shadow.0 += n;
                if cast && dyn_ {
                    small_shadow.1 += n;
                }
            }
        }
    }
    // Culling / visibility actors and world settings in the levels.
    let mut actors: BTreeMap<String, usize> = BTreeMap::new();
    for u in args {
        let Ok(h) = p.header_by_path(u) else { continue };
        for i in 0..h.exports.len() {
            let c = p.class_name(&h, i);
            if c.contains("Cull") || c.contains("Visibility") || c.contains("LODActor") || c.contains("Occlu") || c.contains("WorldSettings") || c.contains("Portal") {
                *actors.entry(c).or_default() += 1;
            }
        }
    }
    println!("{} levels, {} instance records, {} transforms", args.len(), insts.len(), insts.iter().map(|i| i.world.len()).sum::<usize>());
    for (k, (r, n)) in &kinds {
        println!("  kind {k:8}: {r:6} components, {n:7} instances");
    }
    for (k, (r, n)) in &flags {
        println!("  {k:50} {r:6} components, {n:7} instances");
    }
    for (k, (m, n)) in &lod_hist {
        println!("  {k} LODs: {m:6} components, {n:7} instances");
    }
    let mut sc: Vec<_> = screen.into_iter().collect();
    sc.sort_by_key(|x| std::cmp::Reverse(x.1));
    for (k, n) in sc.iter().take(15) {
        println!("  {k:30} {n:7} instances");
    }
    println!("  small (<1 m radius) instances: {}, of which cast dynamic shadows: {}", small_shadow.0, small_shadow.1);
    for (k, n) in &actors {
        println!("  actor/class {k}: {n}");
    }
    Ok(())
}

fn bucket_m(m: f32) -> String {
    let b = [10.0, 20.0, 30.0, 50.0, 100.0, 200.0, 400.0, 1000.0].iter().find(|b| m <= **b).copied();
    match b {
        Some(b) => format!("<= {b} m"),
        None => "> 1000 m".into(),
    }
}

fn level(args: &[String]) -> Result<()> {
    use hlassets::decode::{level, math::D3};
    let (_, p) = open()?;
    let t = Instant::now();
    let opts = level::Options { world_mode: true, radius_cm: None, origin: D3::new(354430.0, -443246.0, -83000.0), no_placement: false };
    let g = level::gather_tier(&p, args, opts, Default::default())?;
    let kept: Vec<_> = g.instances.iter().filter(|i| !i.world.is_empty()).collect();
    println!(
        "{} sources, {} instance records ({} transforms), {} meshes used, {} lights, {:.0} ms",
        g.sources.len(),
        kept.len(),
        kept.iter().map(|i| i.world.len()).sum::<usize>(),
        g.meshes.values().filter(|m| m.used).count(),
        g.lights.len(),
        t.elapsed().as_secs_f32() * 1000.0
    );
    for (k, v) in &g.placement {
        println!("  placement {k}: {v:?}");
    }
    println!("  skipped {:?}", g.skipped);
    println!("  missing {:?}", g.missing);
    for m in g.meshes.values().filter(|m| m.error.is_some()).take(10) {
        println!("  mesh error {}: {:?}", m.path, m.error);
    }
    Ok(())
}

/// `audit [filters...] [--top N] [--decode] [--no-coverage] [--out <dir>]` (docs/design/asset-gaps.md).
/// Filters match region keys, kinds or areas (`castle_exterior`, `castle_interiors`, `hogsmeade`,
/// `overland_tiles`, `overland_features`). Writes `audit.json` + `audit.txt` to `--out`.
fn audit_cmd(args: &[String]) -> Result<()> {
    let (install, p) = open()?;
    let mut opts = hlassets::audit::Options { top: 12, ..Default::default() };
    let mut out: Option<std::path::PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--top" => opts.top = it.next().context("--top N")?.parse()?,
            "--decode" => opts.decode = true,
            "--no-coverage" => opts.no_coverage = true,
            "--out" => out = Some(it.next().context("--out <dir>")?.into()),
            f => opts.filters.push(f.to_owned()),
        }
    }
    let path = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?.join("index.json");
    let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, &path, false)?;
    let r = hlassets::audit::run(&p, &ix, &install.build_id, &opts)?;
    let text = hlassets::audit::summary(&r, opts.top);
    println!("{text}");
    if let Some(dir) = out {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("audit.json"), serde_json::to_vec_pretty(&r)?)?;
        std::fs::write(dir.join("audit.txt"), &text)?;
        println!("wrote {}", dir.display());
    }
    Ok(())
}

fn open() -> Result<(locate::Install, Provider)> {
    let install = locate::find_install()?;
    let t = Instant::now();
    let p = Provider::for_install(&install)?;
    eprintln!(
        "provider: {} containers, {} chunks, {} packages, global names {}, script objects {} ({:.0} ms)",
        p.stats.containers,
        p.stats.chunks,
        p.stats.packages,
        p.global.names.len(),
        p.global.script_objects.len(),
        t.elapsed().as_secs_f32() * 1000.0
    );
    Ok((install, p))
}

fn probe(args: &[String]) -> Result<()> {
    let path = args.first().context("probe needs a package path")?;
    let props = args.iter().any(|a| a == "--props");
    let (_, p) = open()?;
    let t = Instant::now();
    let h = p.header_by_path(path)?;
    println!(
        "{} (id {:016x}) flags {:#x} names {} imports {} exports {} imported packages {} chunk {} B, bulk at {} ({:.1} ms)",
        h.path,
        h.id,
        h.package_flags,
        h.names.len(),
        h.imports.len(),
        h.exports.len(),
        h.imported_packages.len(),
        h.chunk_len,
        h.bulk_data_start,
        t.elapsed().as_secs_f32() * 1000.0
    );
    for (i, e) in h.exports.iter().enumerate().take(200) {
        let chain = p.class_chain(&h, i).join(" < ");
        println!("  #{i:<4} {:<48} {:<60} size {:>8} flags {:#x}", e.name, chain, e.serial_size, e.flags);
    }
    if props && let Some(m) = h.main_export() {
        let o = Object::load(&p, h.clone(), m)?;
        println!("main export #{m} {}: {} bytes, native data at {}", o.name(), o.bytes.len(), o.native_pos);
        println!("{:#?}", o.props);
    }
    Ok(())
}

/// `skel <package...> [--out <dir>]`: decodes skeletal meshes, skeletons and animations
/// natively and prints a summary (and writes the glb + sidecar forms with `--out`).
fn skel_cmd(args: &[String]) -> Result<()> {
    use hlassets::decode::{anim, skeletalmesh, skeleton};
    use hlassets::export::skeletal as sk;
    let (_, p) = open()?;
    let out = args.iter().position(|a| a == "--out").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from);
    let mut skip = false;
    for path in args {
        if std::mem::take(&mut skip) || path == "--out" {
            skip = path == "--out";
            continue;
        }
        let t = Instant::now();
        let h = p.header_by_path(path)?;
        let class = h.main_export().map(|i| p.class_name(&h, i)).unwrap_or_default();
        let files = match class.as_str() {
            "SkeletalMesh" => {
                let m = skeletalmesh::decode(&p, path, skeletalmesh::Options { lod0_only: false, morphs: true })?;
                println!(
                    "{} ({:.1} ms): {} bones, skeleton {:?}, {} materials, {} LODs (+{} skipped {:?}), {} sockets, {} morphs, colours {}",
                    m.path,
                    t.elapsed().as_secs_f32() * 1000.0,
                    m.refs.len(),
                    m.skeleton_path,
                    m.materials.len(),
                    m.lods.len(),
                    m.skipped_lods.len(),
                    m.skipped_lods,
                    m.sockets.len(),
                    m.morphs.len(),
                    m.has_vertex_colors
                );
                for l in &m.lods {
                    println!(
                        "  LOD{} [{}]: {} verts, {} tris, {} uv sets, {} influences, {} sections {:?}",
                        l.index,
                        l.mesh.source,
                        l.mesh.positions.len(),
                        l.mesh.indices.len() / 3,
                        l.mesh.uvs.len(),
                        l.influences,
                        l.sections.len(),
                        l.sections.iter().map(|s| (s.material_index, s.num_triangles, s.num_vertices, s.bone_map.len())).collect::<Vec<_>>()
                    );
                }
                sk::export_mesh(&m, true)?
            }
            "Skeleton" => {
                let s = skeleton::decode(&p, path)?;
                println!("{} ({:.1} ms): {} bones, {} sockets", s.path, t.elapsed().as_secs_f32() * 1000.0, s.refs.len(), s.sockets.len());
                sk::export_skeleton(&s)?
            }
            "AnimSequence" => {
                let (seq, skel, clip) = anim::decode_with_skeleton(&p, path, None)?;
                println!(
                    "{} ({:.1} ms): {} frames / {:.3} s, {} ({}), additive {} {}, root motion {}, {} tracks → {} animated of {} bones, {} curves",
                    seq.path,
                    t.elapsed().as_secs_f32() * 1000.0,
                    clip.frames,
                    seq.sequence_length,
                    seq.compression,
                    seq.bone_codec,
                    seq.additive_type,
                    seq.ref_pose_type,
                    seq.root_motion,
                    seq.track_to_bone.len(),
                    clip.animated_bones(),
                    skel.refs.len(),
                    seq.curves.len()
                );
                if let anim::BoneData::Acl(b) = &seq.bone_data
                    && let Ok(t) = hlassets::decode::acl::Tracks::new(b)
                {
                    println!("  ACL {:?}", t.info);
                }
                sk::export_anim(&seq, &skel, &clip)?
            }
            other => bail!("{path}: {other} is not a skeletal mesh, skeleton or animation"),
        };
        if let Some(dir) = &out {
            std::fs::create_dir_all(dir)?;
            for (name, bytes) in &files {
                std::fs::write(dir.join(name), bytes)?;
            }
            println!("  wrote {} files to {}", files.len(), dir.display());
        }
    }
    Ok(())
}

/// `skelverify [set...] [--limit N]`: compares native skeletal decoding with hlconv's exports.
/// Sets: `m1` (scratch/m1), `m3b` (scratch/m3b), `objects` (world/objects), `avatar`
/// (avatar/assets), `vo` (vo/lipsync), or any directory. Default: all of them.
fn skelverify_cmd(args: &[String]) -> Result<()> {
    let (install, p) = open()?;
    let cache = locate::cache_dir(&install.build_id)?;
    let scratch = shared::paths::openhl_path("scratch").context("no OpenHL data folder (set OPENHL_HOME)")?;
    let limit = args.iter().position(|a| a == "--limit").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
    let mut sets: Vec<String> = args.iter().enumerate().filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--limit")).map(|(_, a)| a.clone()).collect();
    if sets.is_empty() {
        sets = ["m1", "m3b", "objects", "avatar", "vo"].iter().map(|s| s.to_string()).collect();
    }
    let mut total = hlassets::verify::Report { label: "skeletal total".into(), ..Default::default() };
    for s in &sets {
        let dir = match s.as_str() {
            "m1" => scratch.join("m1"),
            "m3b" => scratch.join("m3b"),
            "objects" => cache.join("world").join("objects"),
            "avatar" => cache.join("avatar").join("assets"),
            "vo" => cache.join("vo").join("lipsync"),
            other => std::path::PathBuf::from(other),
        };
        if !dir.is_dir() {
            println!("{s}: {} not found, skipped", dir.display());
            continue;
        }
        let rep = hlassets::verify_skel::verify_dir(&p, &dir, limit);
        print!("{rep}");
        total.merge(rep);
    }
    let (ok, bad) = total.overall();
    println!("skelverify: {ok} checks passed, {bad} failed");
    Ok(())
}
