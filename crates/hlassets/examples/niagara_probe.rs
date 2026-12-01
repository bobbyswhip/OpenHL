//! Dev-only research against the real install (docs/design/spell-vfx.md):
//! `cargo run -p hlassets --example niagara_probe -- find <substr>...`
//! `cargo run -p hlassets --example niagara_probe -- props <package> [export filter]`
//! Not part of the test suite (needs the player's own retail paks).
use anyhow::{Context, Result};
use hlassets::{
    locate,
    props::{Properties, Value},
    provider::Provider,
    zen::Object,
};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    match args.first().map(String::as_str) {
        Some("find") => {
            let needles: Vec<String> = args[1..].iter().map(|s| s.to_ascii_lowercase()).collect();
            let mut hits: Vec<&str> = p.packages().map(|(_, path, _)| path).filter(|path| needles.iter().all(|n| path.to_ascii_lowercase().contains(n))).collect();
            hits.sort_unstable();
            for h in &hits {
                println!("{h}");
            }
            println!("{} packages", hits.len());
            for f in p.legacy_files()?.filter(|f| needles.iter().all(|n| f.to_ascii_lowercase().contains(n))) {
                println!("pak: {f}");
            }
        }
        Some("props") => {
            let pkg = args.get(1).context("props <pkg>")?;
            let filter = args.get(2).map(|s| s.to_ascii_lowercase());
            let h = p.header_by_path(pkg)?;
            println!("{} exports={} imports={}", h.path, h.exports.len(), h.imports.len());
            for i in 0..h.exports.len() {
                let name = &h.exports[i].name;
                let class = p.class_name(&h, i);
                if filter.as_ref().is_some_and(|f| !name.to_ascii_lowercase().contains(f) && !class.to_ascii_lowercase().contains(f)) {
                    continue;
                }
                match Object::load(&p, h.clone(), i) {
                    Ok(o) => {
                        println!("#{i} {name} ({class}) outer={:?} native_pos={} len={}", p.obj_name(p.resolve(&h, h.exports[i].outer)), o.native_pos, o.bytes.len());
                        dump(&p, &h, &o.props, 1);
                        if class == "NiagaraSystem" {
                            let mut r = hlassets::reader::Reader::at(&o.bytes, o.native_pos);
                            let n = r.i32()?;
                            println!("  native EmitterCompiledData x{n}");
                            for k in 0..n {
                                let props = hlassets::props::read_tagged(&mut r, &h.names)?;
                                println!("  [{k}]");
                                dump(&p, &h, &props, 2);
                            }
                            println!("  native end {} of {}", r.pos, o.bytes.len());
                        }
                    }
                    Err(e) => println!("#{i} {name} ({class}): <{e:#}>"),
                }
            }
        }
        Some("classes") => {
            // classes <substr>: histogram of export classes over matching packages.
            let needle = args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let mut hist = std::collections::BTreeMap::<String, usize>::new();
            for (id, path, _) in p.packages() {
                if !path.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                let Ok(h) = p.header(id) else { continue };
                if let Some(m) = h.main_export() {
                    *hist.entry(p.class_name(&h, m)).or_default() += 1;
                }
            }
            for (k, v) in hist {
                println!("{v:6} {k}");
            }
        }
        Some("sys") => {
            // sys <system pkg> [-d]: decoded summary (+ disassembly with -d).
            let s = hlassets::niagara::asset::load_system(&p, args.get(1).context("pkg")?)?;
            let dis = args.iter().any(|a| a == "-d");
            println!("{} emitters={} sysvars={} user={:?}", s.path, s.emitters.len(), s.layout.vars.len(), s.user.params.iter().map(|x| &x.0).collect::<Vec<_>>());
            for (n, t, o) in &s.user.params {
                let k = t.byte_size() / 4;
                let vals: Vec<f32> = (0..k).filter_map(|i| s.user.data.get(o + i * 4..o + i * 4 + 4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))).collect();
                println!("  user {n} {t:?} = {vals:?}");
            }
            let show = |sc: &hlassets::niagara::asset::Script| {
                let sig = |i: u8| sc.functions.get(i as usize).map(|f| (f.inputs, f.outputs));
                let r = hlassets::niagara::vm::decode(&sc.bytecode, &sig);
                println!(
                    "    script {} [{}] bc={} regs={} lits={} params={}B/{} dis={} fns={:?}",
                    sc.name,
                    sc.usage,
                    sc.bytecode.len(),
                    sc.num_temp_registers,
                    sc.literals.len(),
                    sc.params.data.len(),
                    sc.params.params.len(),
                    match &r { Ok(v) => format!("ok {} instrs", v.len()), Err(e) => format!("ERR {e:#}") },
                    sc.functions.iter().map(|f| format!("{}:{}({}->{})", f.owner, f.name, f.inputs, f.outputs)).collect::<Vec<_>>()
                );
                if dis && let Ok(v) = r {
                    for (k, i) in v.iter().enumerate() {
                        println!("      {k:4} {i:?}");
                    }
                    for (n, t, o) in &sc.params.params {
                        // rc93: the value too (as f32 and i32), when it is plain data.
                        let v = sc.params.data.get(*o..*o + 4).map(|b| [b[0], b[1], b[2], b[3]]);
                        let shown = v.map_or(String::new(), |b| format!(" = {} / {}", f32::from_le_bytes(b), i32::from_le_bytes(b)));
                        println!("      param @{o} {n} {t:?}{shown}");
                    }
                }
            };
            for (k, l) in [("spawn-inst", &s.spawn_instance_params), ("update-inst", &s.update_instance_params), ("system", &s.layout)] {
                if dis || k != "system" {
                    println!("  {k}: {:?}", l.vars.iter().map(|v| format!("{}:{:?}f{:?}i{:?}", v.var.name, v.var.ty, v.floats, v.ints)).collect::<Vec<_>>());
                }
            }
            if let Some(sc) = &s.spawn { show(sc); }
            if let Some(sc) = &s.update { show(sc); }
            for e in &s.emitters {
                println!("  emitter {} gpu={} local={} interp={} vars={} spawnattrs={:?}", e.name, e.gpu, e.local_space, e.interpolated_spawn, e.layout.vars.len(), e.spawn_attributes);
                for r in &e.renderers {
                    println!("    renderer {} mat={:?} meshes={:?} bindings={:?}", r.kind, r.material, r.meshes, r.bindings);
                }
                for sc in [&e.spawn, &e.update].into_iter().flatten() { show(sc); }
                if let Some(g) = &e.gpu_script {
                    println!("    gpu script {}: dis={:?}", g.name, g.params.data_interfaces.iter().map(|d| d.kind()).collect::<Vec<_>>());
                    for prev in [false, true] {
                        let (ext, size) = hlassets::niagara::gpu::pad_external(g, prev);
                        println!("    gpu external{} ({size} B): {:?}", if prev { " PREV" } else { "" }, ext.iter().map(|(n, _, o)| format!("{n}@{o}")).collect::<Vec<_>>());
                    }
                }
            }
        }
        Some("chain") => {
            // chain [spell name]: the per-stage systems/events of our spells' HL tools.
            let filter = args.get(1).map(|s| s.to_ascii_lowercase());
            for (ours, tool) in hlassets::niagara::spells::TOOLS {
                if filter.as_ref().is_some_and(|f| !ours.to_ascii_lowercase().contains(f)) {
                    continue;
                }
                match hlassets::niagara::spells::read_spell(&p, tool) {
                    Ok(c) => {
                        println!("{ours}: {tool}");
                        for s in &c.stages {
                            println!(
                                "  {:<22} systems={:?}",
                                s.name,
                                s.systems
                                    .iter()
                                    .map(|x| (x.system.rsplit('/').next().unwrap_or(""), x.user_overrides.len(), x.socket.clone(), format!("{}{}{}{}{}{}", if x.attached { "attached" } else { "world" }, if x.ignore_deactivate { " ignoreDeact" } else { "" }, x.fade_out.map_or(String::new(), |f| format!(" fade{f}")), x.end_system.as_deref().map_or(String::new(), |e| format!(" end:{}", e.rsplit('/').next().unwrap_or(""))), x.location.as_deref().map_or(String::new(), |l| format!(" at:{l}")), if x.cascade { " CASCADE" } else { "" }), x.filters.iter().map(|f| format!("{}{}{}", if f.not { "!" } else { "" }, f.class.trim_start_matches("FXFilter_"), f.props.0.iter().filter(|p| p.name != "bIsNot").map(|p| format!(" {}={:?}", p.name, p.value)).collect::<String>())).collect::<Vec<_>>()))
                                    .collect::<Vec<_>>()
                            );
                            if !s.events.is_empty() {
                                println!("  {:<22} events={:?}", "", s.events.iter().map(|x| format!("{}:{}:{}{}{}", x.path.rsplit('/').next().unwrap_or(""), x.bank, x.id, if x.ignore_deactivate { " ignoreDeact" } else { "" }, if x.at_location { " atLoc" } else { "" })).collect::<Vec<_>>());
                            }
                            if !s.cascade.is_empty() {
                                println!("  {:<22} cascade={:?}", "", s.cascade.iter().map(|x| x.rsplit('/').next().unwrap_or("")).collect::<Vec<_>>());
                            }
                            for f in &s.skin_fx {
                                println!("  {:<22} skinfx={}{} subtype={} env=({}, {}, {}, hold {}) end={} colors={:?} scalars={:?} curves={:?}", "", f.class, if f.upgrade_only { " [talent/AM only]" } else { "" }, f.subtype, f.attack, f.sustain, f.release, f.sustain_hold, f.end_style, f.colors, f.scalars, f.curves.iter().map(|c| (&c.name, c.channels.iter().map(Vec::len).collect::<Vec<_>>())).collect::<Vec<_>>());
                            }
                        }
                    }
                    Err(e) => println!("{ours}: {tool}: ERROR {e:#}"),
                }
            }
        }
        Some("inventory") => inventory(&p)?,
        Some("renderprops") => {
            // renderprops: renderer property census over every spell stage system (spellpass
            // renderer protocol): per renderer kind, each tagged property / binding and its
            // values with counts, so render.rs coverage can be checked against what HL sets.
            // PROBE_SYS=<substr>: also print every matching renderer's props in full.
            use hlassets::niagara::{asset, spells};
            use std::collections::{BTreeMap, BTreeSet};
            let mut systems: BTreeSet<String> = BTreeSet::new();
            for (_, tool) in spells::TOOLS {
                let Ok(c) = spells::read_spell(&p, tool) else { continue };
                for s in c.stages {
                    for x in s.systems {
                        systems.insert(x.system);
                    }
                }
            }
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            let mut t: BTreeMap<(String, String), BTreeMap<String, usize>> = BTreeMap::new();
            for path in &systems {
                let Ok(sys) = asset::load_system(&p, path) else { continue };
                for e in sys.emitters.iter().filter(|e| e.enabled) {
                    for r in &e.renderers {
                        *kinds.entry(format!("{}{}", r.kind, if e.gpu { "/gpu" } else { "" })).or_default() += 1;
                        let Some(h) = r.header.as_ref() else { continue };
                        if std::env::var("PROBE_SYS").is_ok_and(|f| path.contains(&f)) {
                            println!("SYS {} {} {}", path.rsplit('/').next().unwrap_or(""), e.name, r.kind);
                            dump(&p, h, &r.props, 1);
                        }
                        for x in &r.props.0 {
                            let v = val(&p, h, &x.value, 0);
                            let v = if v.len() > 160 { format!("{}...", &v[..v.char_indices().nth(160).map_or(v.len(), |c| c.0)]) } else { v };
                            *t.entry((r.kind.clone(), x.name.clone())).or_default().entry(v).or_default() += 1;
                        }
                        for (slot, var) in &r.bindings {
                            *t.entry((r.kind.clone(), format!("@{slot}"))).or_default().entry(var.clone()).or_default() += 1;
                        }
                    }
                }
            }
            println!("{} systems; renderers {kinds:?}", systems.len());
            for ((k, name), vals) in &t {
                let total: usize = vals.values().sum();
                let mut vs: Vec<_> = vals.iter().collect();
                vs.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
                println!("{k:7} {name:40} {total:4} | {}", vs.iter().take(8).map(|(v, n)| format!("{v} x{n}")).collect::<Vec<_>>().join(" ; "));
            }
        }
        Some("gpuall") => gpu_all(&p, std::path::Path::new(args.get(1).context("outdir")?))?,
        Some("dxbc") => {
            // dxbc <file.dxbc>: reflection + disassembly.
            let b = std::fs::read(args.get(1).context("file")?)?;
            let s = hlassets::dxbc::parse(&b)?;
            println!("program type {} v{:?} temps {} indexable {:?} group {:?} icb {} instrs {}", s.program_type, s.version, s.temps, s.indexable, s.thread_group, s.icb.len(), s.instrs.len());
            for (o, t) in &s.decls {
                println!("decl op{o} {:x?}", t);
            }
            for b in &s.rdef.bindings {
                println!("bind {:?} kind {} dim {} slot {} x{}", b.name, b.kind, b.dimension, b.bind_point, b.bind_count);
            }
            for c in &s.rdef.cbuffers {
                println!("cbuffer {} size {}", c.name, c.size);
                for v in &c.vars {
                    println!("   +{:5} {:4}B x{} {}", v.offset, v.size, v.elements, v.name);
                }
            }
            let opn = |o: &hlassets::dxbc::Operand| -> String {
                let ty = match o.ty { 0 => "r", 1 => "v", 2 => "o", 3 => "x", 4 => "l", 6 => "s", 7 => "t", 8 => "cb", 9 => "icb", 30 => "u", 31 => "g", 32 => "vThreadID", 33 => "vThreadGroupID", 34 => "vThreadIDInGroup", 36 => "vThreadIDInGroupFlattened", 13 => "null", _ => "?" };
                let mut s = format!("{}{ty}", if o.neg { "-" } else { "" });
                if o.ty == 4 {
                    s += &format!("({})", o.imm.iter().take(o.comps.max(1) as usize).map(|x| format!("{:#x}/{}", x, f32::from_bits(*x))).collect::<Vec<_>>().join(","));
                }
                for ix in &o.index {
                    s += &match ix {
                        hlassets::dxbc::Index::Imm(i) => format!("[{i}]"),
                        hlassets::dxbc::Index::Rel(r, b) => format!("[r{:?}.{} + {b}]", r.index.first(), r.swizzle[0]),
                    };
                }
                let c = ['x', 'y', 'z', 'w'];
                s += &format!(".{}", (0..4).filter(|k| o.mask & (1 << k) != 0).map(|k| c[o.swizzle[k] as usize]).collect::<String>());
                if o.abs { format!("|{s}|") } else { s }
            };
            for (k, i) in s.instrs.iter().enumerate() {
                println!("{k:4} op{:3}{}{} {}", i.op, if i.saturate { "_sat" } else { "" }, if i.nz { "_nz" } else { "" }, i.ops.iter().map(opn).collect::<Vec<_>>().join(", "));
            }
        }
        Some("skelfns") => {
            // skelfns: the skeletal-mesh DI functions each skipped spell emitter calls.
            use hlassets::niagara::{asset, sim, spells};
            let mut paths = std::collections::BTreeSet::new();
            for (_, tool) in spells::TOOLS {
                for s in spells::read_spell(&p, tool)?.stages {
                    for x in s.systems {
                        paths.insert(x.system);
                    }
                }
            }
            paths.insert("/Game/VFX/Particles/Magic/Incendio/Target_Attached/VFX_NS_Incendio_TargetAttached".to_owned());
            let mut hist: std::collections::BTreeMap<String, usize> = Default::default();
            for path in &paths {
                let Ok(cs) = asset::load_system(&p, path).and_then(sim::CompiledSystem::new) else { continue };
                for e in &cs.emitters {
                    if !e.needs_skeletal_mesh() {
                        continue;
                    }
                    let mut f: Vec<String> = [&e.emitter.spawn, &e.emitter.update].into_iter().flatten().flat_map(|s| s.functions.iter().filter(|f| f.owner.contains("Skel") || f.owner.contains("Mesh")).map(|f| format!("{}({}->{})", f.name, f.inputs, f.outputs))).collect();
                    if let Some(g) = &e.emitter.gpu_script {
                        f.push(format!("GPU dis {:?}", g.params.data_interfaces.iter().map(|d| d.kind()).collect::<Vec<_>>()));
                        f.extend(g.functions.iter().filter(|f| f.owner.contains("Skel") || f.owner.contains("Mesh") || f.owner.contains("SK")).map(|f| format!("gpu {}:{}({}->{})", f.owner, f.name, f.inputs, f.outputs)));
                    }
                    f.sort();
                    f.dedup();
                    for x in &f {
                        *hist.entry(x.clone()).or_default() += 1;
                    }
                    println!("{} / {} gpu={}: {:?}", path, e.emitter.name, e.emitter.gpu, f);
                }
            }
            println!("{hist:#?}");
        }
        Some("gpuuse") => {
            // gpuuse <system>: per GPU emitter, the resources / cbuffer rows its shader reads.
            use hlassets::niagara::{asset, gpu, sim};
            use std::collections::BTreeMap;
            let cs = sim::CompiledSystem::new(asset::load_system(&p, args.get(1).context("pkg")?)?)?;
            let gs = cs.gpu_scripts();
            let cache = std::env::temp_dir().join("openhl_spellvfx_probe_shaders");
            let built = gpu::build_programs(&p, &gs.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(), Some(&cache));
            for ((i, _), b) in gs.iter().zip(built) {
                let Ok(prog) = b else { continue };
                let mut used: BTreeMap<(u32, u32), std::collections::BTreeSet<i64>> = BTreeMap::new();
                for ins in &prog.program.shader.instrs {
                    for o in &ins.ops {
                        if matches!(o.ty, 6 | 7 | 8 | 30) {
                            let slot = match o.index.first() { Some(hlassets::dxbc::Index::Imm(v)) => *v, _ => 9999 };
                            let el = match o.index.get(if o.ty == 8 { 2 } else { 1 }) { Some(hlassets::dxbc::Index::Imm(v)) => *v as i64, Some(_) => -1, None => -2 };
                            used.entry((o.ty, slot)).or_default().insert(el);
                        }
                    }
                }
                println!("emitter {}: {:?}", cs.emitters[*i].emitter.name, prog.bindings);
                let mut ch: Vec<_> = prog.tex_channels.iter().collect();
                ch.sort();
                let bound = gpu::bound_slots(&prog.bindings);
                println!("  reads_scene {} textures {:?} channels {:?} unbound {:?}", prog.reads_scene, prog.read_textures, ch, prog.read_textures.iter().filter(|t| !bound.contains(&t.0)).collect::<Vec<_>>());
                for ((ty, slot), els) in used {
                    let kind = match ty { 6 => "s", 7 => "t", 8 => "cb", _ => "u" };
                    println!("  {kind}{slot}: {:?}", els.iter().take(80).collect::<Vec<_>>());
                }
            }
        }
        Some("gpudi") => {
            // gpudi <system>: each GPU emitter's data-interface parameter structs (raw u16s).
            use hlassets::niagara::{asset, gpu, sim};
            let cs = sim::CompiledSystem::new(asset::load_system(&p, args.get(1).context("pkg")?)?)?;
            let gs = cs.gpu_scripts();
            let cache = std::env::temp_dir().join("openhl_spellvfx_probe_shaders");
            let built = gpu::build_programs(&p, &gs.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(), Some(&cache));
            for ((i, s), b) in gs.iter().zip(built) {
                let Ok(prog) = b else { continue };
                println!("emitter {} ({}): cbuf slots global {:?} owner {:?} emitter {:?} external {:?} view {:?}", cs.emitters[*i].emitter.name, s.name, prog.bindings.ub_global, prog.bindings.ub_owner, prog.bindings.ub_emitter, prog.bindings.ub_external, prog.bindings.ub_view);
                let structs = gpu::di_structs(&s.native, prog.program.shader.instrs.len() as u32, s.params.data_interfaces.len())?;
                for (k, (di, st)) in s.params.data_interfaces.iter().zip(structs).enumerate() {
                    let class = di.kind();
                    let name = s.di_names.get(k).map(|x| x.0.clone()).unwrap_or_default();
                    match st {
                        Some((at, bytes)) => println!("  [{k}] {class} {name} @{at}: {:?}", bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)]) as i32).map(|v| if v == 65535 { -1 } else { v }).collect::<Vec<_>>()),
                        None => println!("  [{k}] {class} {name}: no params"),
                    }
                }
            }
        }
        Some("gpunative") => {
            // gpunative <system> <outfile>: the first GPU emitter's script native bytes.
            let s = hlassets::niagara::asset::load_system(&p, args.get(1).context("pkg")?)?;
            let e = s.emitters.iter().find(|e| e.gpu).context("no gpu emitter")?;
            let gs = e.gpu_script.as_ref().context("no gpu script")?;
            std::fs::write(args.get(2).context("out")?, &gs.native)?;
            println!("{}: {} native bytes", e.name, gs.native.len());
        }
        Some("gpushader") => {
            // gpushader <system> [outdir]: each GPU emitter's shader map → compute shaders (DXBC).
            use hlassets::{niagara::asset, shaderlib};
            let s = asset::load_system(&p, args.get(1).context("pkg")?)?;
            let out = args.get(2).map(std::path::PathBuf::from);
            let t0 = std::time::Instant::now();
            let archives: Vec<shaderlib::Archive> = shaderlib::archive_files(&p)?.iter().filter_map(|f| shaderlib::open_archive(&p, f).map_err(|e| println!("{f}: {e:#}")).ok()).collect();
            for a in &archives {
                println!("archive {} maps={} shaders={} code@{}", a.file, a.maps.len(), a.shaders.len(), a.code_start);
            }
            println!("headers in {:.1}s", t0.elapsed().as_secs_f32());
            for e in s.emitters.iter().filter(|e| e.gpu) {
                let Some(gs) = &e.gpu_script else { println!("{}: no GPU script", e.name); continue };
                let hit = archives.iter().find_map(|a| shaderlib::find_map(a, &gs.native).map(|m| (a, m)));
                let Some((a, m)) = hit else { println!("{}: shader map not found ({} native bytes)", e.name, gs.native.len()); continue };
                let shaders = a.map_shaders(m);
                println!("{}: map {m} in {} with {} shaders: {:?}", e.name, a.file.rsplit('/').next().unwrap_or(""), shaders.len(), shaders.iter().map(|(i, s)| (*i, s.frequency, s.size, s.uncompressed)).collect::<Vec<_>>());
                let want: Vec<usize> = shaders.iter().filter(|(_, s)| s.frequency == shaderlib::SF_COMPUTE).map(|(i, _)| *i).collect();
                let t1 = std::time::Instant::now();
                let code = shaderlib::read_shaders(&p, a, &want)?;
                println!("  extracted {} in {:.1}s", code.len(), t1.elapsed().as_secs_f32());
                for (i, c) in &code {
                    let d = shaderlib::dxbc(c);
                    println!("  shader {i}: {} bytes, DXBC {:?}", c.len(), d.map(|d| d.len()));
                    if let (Some(d), Some(dir)) = (d, &out) {
                        std::fs::create_dir_all(dir)?;
                        std::fs::write(dir.join(format!("{}_{i}.dxbc", e.name)), d)?;
                    }
                }
                break;
            }
        }
        Some("simall") => {
            // simall [secs]: every spell system for `secs` on the CPU VM — panics, particle
            // counts, NaNs and timing.
            use hlassets::niagara::{asset, sim, spells};
            let secs: f32 = args.get(1).map(|s| s.parse()).transpose()?.unwrap_or(2.0);
            let mut paths = std::collections::BTreeSet::new();
            for (_, tool) in spells::TOOLS {
                for s in spells::read_spell(&p, tool)?.stages {
                    for x in s.systems {
                        paths.insert(x.system);
                    }
                }
            }
            let (mut ok, mut bad) = (0, 0);
            // All GPU programs in one batch (one streaming pass per archive).
            let mut systems = std::collections::BTreeMap::new();
            let mut jobs = vec![];
            for path in &paths {
                if let Ok(cs) = asset::load_system(&p, path).and_then(sim::CompiledSystem::new) {
                    for (i, s) in cs.gpu_scripts() {
                        jobs.push((path.clone(), i, s));
                    }
                    systems.insert(path.clone(), cs);
                }
            }
            let cache = std::env::temp_dir().join("openhl_spellvfx_probe_shaders");
            let built = hlassets::niagara::gpu::build_programs(&p, &jobs.iter().map(|j| j.2.clone()).collect::<Vec<_>>(), Some(&cache));
            let (mut gok, mut gerr) = (0, 0);
            for ((path, i, _), b) in jobs.iter().zip(built) {
                match b {
                    Ok(prog) => {
                        gok += 1;
                        if let Some(cs) = systems.get_mut(path) {
                            cs.attach_gpu([(*i, prog)]);
                        }
                    }
                    Err(e) => {
                        gerr += 1;
                        println!("GPU BUILD FAIL {path}#{i}: {e:#}");
                    }
                }
            }
            println!("GPU programs: {gok} ok, {gerr} failed");
            let mut systems: std::collections::BTreeMap<String, std::sync::Arc<sim::CompiledSystem>> = systems.into_iter().map(|(k, v)| (k, std::sync::Arc::new(v))).collect();
            for path in paths {
                let Some(cs) = systems.remove(&path) else { println!("ERR  {path}: load"); bad += 1; continue };
                let r = std::panic::catch_unwind(|| -> Result<String> {
                    let cs = cs.clone();
                    let mut inst = sim::Instance::new(cs.clone(), 7);
                    let t0 = std::time::Instant::now();
                    let (mut t, mut peak, mut nan) = (0.0f32, 0usize, 0usize);
                    while t < secs && !inst.complete {
                        inst.owner.position = [t * 1000.0, 0.0, 100.0];
                        inst.tick(1.0 / 60.0);
                        t += 1.0 / 60.0;
                        let n: usize = inst.emitters.iter().map(|e| e.particles.count).sum();
                        peak = peak.max(n);
                        for (i, e) in cs.emitters.iter().enumerate() {
                            if let Some(pos) = inst.float(i, "Position") {
                                nan += pos.iter().flat_map(|c| c.iter()).filter(|x| !x.is_finite()).count();
                            }
                            let _ = e;
                        }
                    }
                    let cpu = cs.emitters.iter().filter(|e| e.runnable() && !e.emitter.gpu).count();
                    let gpu = cs.emitters.iter().filter(|e| e.runnable() && e.emitter.gpu).count();
                    let gfail = inst.emitters.iter().filter(|e| e.gpu_failed).count();
                    Ok(format!("cpu={cpu} gpu={gpu} gpu_failed={gfail} of {} peak={peak} nan={nan} complete={} at {t:.2}s, {:.2} ms/tick", cs.emitters.len(), inst.complete, t0.elapsed().as_secs_f32() * 1000.0 / (t * 60.0).max(1.0)))
                });
                match r {
                    Ok(Ok(s)) => {
                        ok += 1;
                        println!("ok   {} {s}", path.rsplit('/').next().unwrap_or(""));
                    }
                    Ok(Err(e)) => {
                        bad += 1;
                        println!("ERR  {path}: {e:#}");
                    }
                    Err(_) => {
                        bad += 1;
                        println!("PANIC {path}");
                    }
                }
            }
            println!("{ok} ok, {bad} failed");
        }
        Some("cols") => {
            // cols <system pkg> [secs]: sim one system (GPU programs attached) and print the first two
            // particles' values of every attribute of every emitter, to see what a renderer binding reads.
            use hlassets::niagara::{asset, sim};
            let path = args.get(1).context("pkg")?;
            let secs: f32 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(3.0);
            let mut cs = sim::CompiledSystem::new(asset::load_system(&p, path)?)?;
            let jobs = cs.gpu_scripts();
            let built = hlassets::niagara::gpu::build_programs(&p, &jobs.iter().map(|j| j.1.clone()).collect::<Vec<_>>(), None);
            for ((i, _), b) in jobs.iter().zip(built) {
                match b {
                    Ok(prog) => cs.attach_gpu([(*i, prog)]),
                    Err(e) => println!("GPU BUILD FAIL #{i}: {e:#}"),
                }
            }
            let cs = std::sync::Arc::new(cs);
            let mut inst = sim::Instance::new(cs.clone(), 7);
            inst.owner.position = [0.0, 0.0, 100.0];
            // USER_F=User.EstimatedTime=0.8,User.PerfectTiming=0.1: float user parameters.
            if let Ok(u) = std::env::var("USER_F") {
                for kv in u.split(',') {
                    if let Some((k, v)) = kv.split_once('=') {
                        inst.set_user(k, &v.parse::<f32>()?.to_le_bytes());
                    }
                }
            }
            let mut t = 0.0f32;
            while t < secs && !inst.complete {
                inst.tick(1.0 / 60.0);
                t += 1.0 / 60.0;
            }
            println!("complete={} t={t:.2}", inst.complete);
            for (ei, e) in cs.emitters.iter().enumerate() {
                let n = inst.emitters[ei].particles.count;
                println!("emitter {} particles={n} gpu_failed={}", e.emitter.name, inst.emitters[ei].gpu_failed);
                for r in &e.emitter.renderers {
                    println!("  renderer {} bindings={:?} enabled={:?}", r.kind, r.bindings, r.props.bool("bIsEnabled"));
                }
                for v in &e.layout.vars {
                    let name = &v.var.name;
                    if let Some(cols) = inst.float(ei, name) {
                        let vals: Vec<Vec<f32>> = cols.iter().map(|c| c.iter().take(2).copied().collect()).collect();
                        println!("    {name} = {vals:?}");
                    }
                }
            }
        }
        Some("extract") => {
            // extract <entry suffix> <dest>: one legacy-pak file (e.g. phoenixshipdata.sqlite).
            let suffix = args.get(1).context("entry suffix")?;
            let dest = std::path::PathBuf::from(args.get(2).context("dest")?);
            let (pak, entry) = hlassets::pak::find_entry(&install, suffix)?.context("no such entry")?;
            hlassets::pak::extract(&install, &pak, &entry, &dest)?;
            println!("{entry} -> {}", dest.display());
        }
        Some("meshbounds") => {
            // meshbounds <static mesh pkg>: LOD 0 bounds (UE cm).
            let m = hlassets::decode::staticmesh::decode(&p, args.get(1).context("mesh")?)?;
            let lod = m.lods.first().context("no lod")?;
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for q in &lod.positions {
                for k in 0..3 {
                    lo[k] = lo[k].min(q[k]);
                    hi[k] = hi[k].max(q[k]);
                }
            }
            println!("{} verts, min {lo:?} max {hi:?}", lod.positions.len());
        }
        Some("castanims") => {
            // castanims: each spell tool's cast ability → AnimationArchitect tags → animation,
            // and each spell's reaction animation (docs/design/spell-vfx.md).
            use hlassets::niagara::{castanim, spells};
            let tables = castanim::avatar_tables(&p);
            println!("{} AnimationArchitect tables, {} connections", tables.len(), tables.iter().map(|t| t.0.len()).sum::<usize>());
            for (ours, tool) in spells::TOOLS {
                match castanim::cast_animation(&p, &tables, tool, ours == "BasicCast") {
                    Ok(c) => println!("{ours:16} cast {:?} via {} {:?}", c.anim, c.ability.rsplit('/').next().unwrap_or(""), c.tags),
                    Err(e) => println!("{ours:16} cast ERR {e:#}"),
                }
                let rt = castanim::reaction_tag(ours);
                println!("{:16} react {:?} ({rt})", "", castanim::resolve_tag(&tables, rt));
            }
        }
        Some("spellmasters") => {
            // spellmasters: per master material (exact package path), how many spell stage systems,
            // emitter renderers and material instances use it, over every spell tool and over the
            // duel spells only (spellvfx stream A port ranking, client/src/spellvfx/masters.rs).
            use hlassets::niagara::{asset, spells};
            use std::collections::{BTreeMap, BTreeSet};
            const DUEL: &[&str] = &["BasicCast", "Stupefy", "Confringo", "Incendio", "Bombarda", "Expelliarmus", "Glacius", "Levioso", "Accio", "Depulso", "Descendo", "Flipendo", "ArrestoMomentum", "Diffindo", "Protego"];
            #[derive(Default)]
            struct Tally {
                systems: BTreeSet<String>,
                duel_systems: BTreeSet<String>,
                emitters: usize,
                duel_emitters: usize,
                mis: BTreeSet<String>,
                spells: BTreeSet<String>,
            }
            let mut sys_tools: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (ours, tool) in spells::TOOLS {
                let Ok(chain) = spells::read_spell(&p, tool) else { continue };
                for s in chain.stages {
                    for x in s.systems {
                        sys_tools.entry(x.system).or_default().insert((*ours).to_owned());
                    }
                }
            }
            let mut t: BTreeMap<String, Tally> = BTreeMap::new();
            let mut mi_master: BTreeMap<String, Option<String>> = BTreeMap::new();
            for (path, tools) in &sys_tools {
                let Ok(sys) = asset::load_system(&p, path) else { continue };
                let duel = tools.iter().any(|t| DUEL.contains(&t.as_str()));
                for e in sys.emitters.iter().filter(|e| e.enabled) {
                    for r in &e.renderers {
                        let mut ms: Vec<String> = r.material.iter().cloned().chain(r.override_materials.iter().flatten().cloned()).collect();
                        for m in &r.meshes {
                            if r.material.is_none() && r.override_materials.is_empty() && let Ok(sm) = hlassets::decode::staticmesh::decode(&p, m) {
                                ms.extend(sm.materials.iter().filter_map(|x| x.material_path.clone()));
                            }
                        }
                        ms.sort();
                        ms.dedup();
                        for m in ms {
                            let master = mi_master.entry(m.clone()).or_insert_with(|| hlassets::decode::material::decode_path(&p, &m).ok().and_then(|d| d.chain.last().map(|c| c.path.clone()))).clone();
                            let k = master.unwrap_or_else(|| format!("?{m}"));
                            // PROBE_SYS=<substring>: list the matching systems' renderer materials too.
                            if std::env::var("PROBE_SYS").is_ok_and(|f| path.contains(&f)) {
                                println!("SYS {} {} {} {m} -> {}", path.rsplit('/').next().unwrap_or(""), e.name, r.kind, k.rsplit('/').next().unwrap_or(""));
                            }
                            let x = t.entry(k).or_default();
                            x.systems.insert(path.clone());
                            x.emitters += 1;
                            x.mis.insert(m.clone());
                            x.spells.extend(tools.iter().cloned());
                            if duel {
                                x.duel_systems.insert(path.clone());
                                x.duel_emitters += 1;
                            }
                        }
                    }
                }
            }
            let mut rows: Vec<_> = t.into_iter().collect();
            rows.sort_by_key(|(_, x)| std::cmp::Reverse((x.duel_emitters, x.duel_systems.len(), x.emitters)));
            println!("duel_sys duel_emit all_sys all_emit mis master | spells");
            for (k, x) in rows {
                println!("{:4} {:4} {:4} {:4} {:3} {k} | {}", x.duel_systems.len(), x.duel_emitters, x.systems.len(), x.emitters, x.mis.len(), x.spells.iter().cloned().collect::<Vec<_>>().join(","));
            }
        }
        Some("spelldyn") => {
            // spelldyn: per spell emitter renderer, its master and whether the emitter's data set
            // carries the attributes the renderer binds for the material's per-particle inputs
            // (DynamicMaterial0..3, MaterialRandom, NormalizedAge, SubImageIndex). An unbound
            // DynamicParameter reads the expression's DefaultValue in UE, not 1 (spellpass
            // materials protocol). No simulation: the compiled layout only.
            use hlassets::niagara::{asset, sim, spells};
            let mut sys_tools: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> = Default::default();
            for (ours, tool) in spells::TOOLS {
                let Ok(chain) = spells::read_spell(&p, tool) else { continue };
                for s in chain.stages {
                    for x in s.systems {
                        sys_tools.entry(x.system).or_default().insert((*ours).to_owned());
                    }
                }
            }
            let mut mi_master: std::collections::BTreeMap<String, String> = Default::default();
            const SLOTS: [&str; 8] = ["DynamicMaterial", "DynamicMaterial1", "DynamicMaterial2", "DynamicMaterial3", "MaterialRandom", "NormalizedAge", "SubImageIndex", "Color"];
            println!("system emitter kind master | {}", SLOTS.join(" "));
            for (path, tools) in &sys_tools {
                let Ok(sys) = asset::load_system(&p, path) else { println!("ERR load {path}"); continue };
                let Ok(cs) = sim::CompiledSystem::new(sys) else { println!("ERR compile {path}"); continue };
                for e in &cs.emitters {
                    let names: std::collections::BTreeSet<&str> = e.layout.vars.iter().map(|v| v.var.name.as_str()).collect();
                    let has = |a: &str| names.contains(a) || names.contains(format!("Particles.{a}").as_str());
                    for r in &e.emitter.renderers {
                        if r.kind == "light" {
                            continue;
                        }
                        let mut ms: Vec<String> = r.material.iter().cloned().chain(r.override_materials.iter().flatten().cloned()).collect();
                        for m in &r.meshes {
                            if r.material.is_none() && r.override_materials.is_empty() && let Ok(sm) = hlassets::decode::staticmesh::decode(&p, m) {
                                ms.extend(sm.materials.iter().filter_map(|x| x.material_path.clone()));
                            }
                        }
                        ms.sort();
                        ms.dedup();
                        let flags: Vec<String> = SLOTS.iter().map(|s| { let b = r.binding(s); if b.is_empty() { "-".into() } else if has(b) { "Y".into() } else { format!("n:{b}") } }).collect();
                        for m in ms {
                            let master = mi_master.entry(m.clone()).or_insert_with(|| hlassets::decode::material::decode_path(&p, &m).ok().and_then(|d| d.chain.last().map(|c| c.name.clone())).unwrap_or_else(|| "?".into())).clone();
                            println!("{} {} {} {} {} | {} | {}", path.rsplit('/').next().unwrap_or(""), e.emitter.name, r.kind, master, m.rsplit('/').next().unwrap_or(""), flags.join(" "), tools.iter().cloned().collect::<Vec<_>>().join(","));
                        }
                    }
                }
            }
        }
        Some("spellmats") => {
            // spellmats: every renderer material of every spell system: master chain, blend,
            // switches, scalars, vectors, textures (docs/design/spell-vfx.md, material mapping).
            use hlassets::niagara::{asset, spells};
            let mut paths = std::collections::BTreeSet::new();
            for (_, tool) in spells::TOOLS {
                for s in spells::read_spell(&p, tool)?.stages {
                    for x in s.systems {
                        paths.insert(x.system);
                    }
                }
            }
            // PROBE_EXTRA_SYSTEMS="/Game/...;/Game/...": world systems too (fires, ambient).
            for x in std::env::var("PROBE_EXTRA_SYSTEMS").unwrap_or_default().split(';').filter(|x| !x.is_empty()) {
                paths.insert(x.to_owned());
            }
            let mut mats: std::collections::BTreeMap<String, Vec<String>> = Default::default();
            for path in &paths {
                let Ok(sys) = asset::load_system(&p, path) else { continue };
                for e in sys.emitters.iter().filter(|e| e.enabled) {
                    for r in &e.renderers {
                        let mut ms: Vec<String> = r.material.iter().cloned().chain(r.override_materials.iter().flatten().cloned()).collect();
                        for m in &r.meshes {
                            if r.material.is_none() && r.override_materials.is_empty() && let Ok(sm) = hlassets::decode::staticmesh::decode(&p, m) {
                                ms.extend(sm.materials.iter().filter_map(|x| x.material_path.clone()));
                            }
                        }
                        for m in ms {
                            mats.entry(m).or_default().push(format!("{}:{}:{}", sys.name, e.name, r.kind));
                        }
                    }
                }
            }
            let mut masters: std::collections::BTreeMap<String, usize> = Default::default();
            for (m, users) in &mats {
                match hlassets::decode::material::decode_path(&p, m) {
                    Ok(d) => {
                        let master = d.chain.last().map(|c| c.name.clone()).unwrap_or_default();
                        *masters.entry(master.clone()).or_default() += 1;
                        let blend = d.chain.iter().find_map(|c| c.overrides.iter().find(|o| o.0 == "BlendMode").map(|o| o.1.clone())).or_else(|| d.chain.last().and_then(|c| c.render.iter().find(|r| r.0 == "BlendMode").map(|r| r.1.clone()))).unwrap_or_default();
                        println!("MAT {m}
  master={master} blend={blend} users={}", users.len());
                        println!("  chain={:?}", d.chain.iter().map(|c| c.name.as_str()).collect::<Vec<_>>());
                        println!("  switches={:?}", d.switches.iter().map(|s| format!("{}={}", s.0, s.1)).collect::<Vec<_>>());
                        println!("  scalars={:?}", d.scalars.iter().map(|s| format!("{}={}", s.0, s.1)).collect::<Vec<_>>());
                        println!("  vectors={:?}", d.vectors.iter().map(|s| format!("{}={:?}", s.0, s.1)).collect::<Vec<_>>());
                        println!("  textures={:?}", d.textures.iter().map(|s| format!("{}={}", s.0, s.1.as_deref().unwrap_or("-").rsplit('/').next().unwrap_or(""))).collect::<Vec<_>>());
                        println!("  referenced={:?}", d.chain.iter().flat_map(|c| c.referenced_textures.iter().map(|t| t.rsplit('/').next().unwrap_or("").to_owned())).collect::<Vec<_>>());
                        println!("  used by {:?}", &users[..users.len().min(4)]);
                    }
                    Err(e) => println!("MAT {m}: ERR {e:#}"),
                }
            }
            println!("
MASTERS:");
            for (k, v) in masters {
                println!("{v:4} {k}");
            }
        }
        Some("spelltex") => {
            // spelltex: every texture any spell material (renderer material or mesh-slot material)
            // references, with its cooked pixel format, sRGB flag and size (docs/design/spell-vfx-audit.md:
            // which textures the client's BCn pass-through keeps linear and which it would decode to RGBA).
            use hlassets::niagara::{asset, spells};
            let mut paths = std::collections::BTreeSet::new();
            for (_, tool) in spells::TOOLS {
                for s in spells::read_spell(&p, tool)?.stages {
                    for x in s.systems {
                        paths.insert(x.system);
                    }
                }
            }
            let mut mats = std::collections::BTreeSet::new();
            for path in &paths {
                let Ok(sys) = asset::load_system(&p, path) else { continue };
                for e in sys.emitters.iter().filter(|e| e.enabled) {
                    for r in &e.renderers {
                        mats.extend(r.material.iter().cloned().chain(r.override_materials.iter().flatten().cloned()));
                        for m in &r.meshes {
                            if r.material.is_none() && r.override_materials.is_empty() && let Ok(sm) = hlassets::decode::staticmesh::decode(&p, m) {
                                mats.extend(sm.materials.iter().filter_map(|x| x.material_path.clone()));
                            }
                        }
                    }
                }
            }
            let mut tex: std::collections::BTreeMap<String, Vec<(String, String)>> = Default::default();
            for m in &mats {
                let Ok(d) = hlassets::decode::material::decode_path(&p, m) else { continue };
                for (param, path, _) in &d.textures {
                    if let Some(path) = path {
                        tex.entry(path.clone()).or_default().push((param.clone(), m.rsplit('/').next().unwrap_or("").to_owned()));
                    }
                }
            }
            for (path, users) in &tex {
                match hlassets::decode::texture::decode(&p, path) {
                    Ok(t) => println!("TEX {path} {} {}x{} srgb={} {} vt={} users={:?}", t.pixel_format, t.width, t.height, t.srgb, t.compression_settings, t.is_virtual, &users[..users.len().min(3)]),
                    Err(e) => println!("TEX {path}: ERR {e:#} users={:?}", &users[..users.len().min(3)]),
                }
            }
            println!("{} textures over {} materials", tex.len(), mats.len());
        }
        Some("kitmat") => kit_material(args.get(1).context("uasset")?)?,
        Some("ripdiff") => {
            // rc93 gate: every spell-chain system + HL's react / extra systems (paths file arg 1, one per
            // line), loaded with OPENHL_NIAGARA_RIP_FILL off and on; for any system with filled constants,
            // the constants and a 2 s still-owner sim per emitter (live count, mean lifetime, sprite size /
            // scale, colour, speed) off vs on.
            use hlassets::niagara::{asset, sim, spells};
            use std::sync::atomic::Ordering;
            let mut paths: Vec<String> = vec![];
            for (_, tool) in spells::TOOLS {
                if let Ok(c) = spells::read_spell(&p, tool) {
                    for st in &c.stages {
                        paths.extend(st.systems.iter().map(|x| x.system.clone()));
                    }
                }
            }
            paths.extend(hlassets::export::objects::react_fx_systems(&p));
            if let Some(f) = args.get(1) {
                paths.extend(std::fs::read_to_string(f)?.lines().map(str::trim).filter(|l| l.starts_with("/Game/")).map(str::to_owned));
            }
            paths.iter_mut().for_each(|x| *x = x.split('.').next().unwrap_or(x).to_owned());
            paths.sort();
            paths.dedup();
            let stats = |s: asset::System| -> Vec<(String, usize, [f32; 6])> {
                let Ok(cs) = sim::CompiledSystem::new(s) else { return vec![] };
                let mut cs = cs;
                let gs = cs.gpu_scripts();
                let cache = std::env::temp_dir().join("openhl_spellvfx_probe_shaders");
                let built = hlassets::niagara::gpu::build_programs(&p, &gs.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(), Some(&cache));
                let ok: Vec<_> = gs.iter().zip(built).filter_map(|((i, _), b)| b.ok().map(|g| (*i, g))).collect();
                cs.attach_gpu(ok);
                let cs = std::sync::Arc::new(cs);
                let mut inst = sim::Instance::new(cs.clone(), 12345);
                let mut t = 0.0;
                while t < 2.0 && !inst.complete {
                    inst.tick(1.0 / 60.0);
                    t += 1.0 / 60.0;
                }
                let mean = |v: Option<Vec<&[f32]>>, k: usize| -> f32 { v.and_then(|c| c.get(k).map(|c| if c.is_empty() { 0.0 } else { c.iter().sum::<f32>() / c.len() as f32 })).unwrap_or(f32::NAN) };
                cs.emitters.iter().enumerate().map(|(i, e)| {
                    let n = inst.emitters[i].particles.count;
                    let size = inst.float(i, "SpriteSize").or_else(|| inst.float(i, "Scale"));
                    let vel = inst.float(i, "Velocity").map(|c| { let n = c.first().map_or(0, |x| x.len()); (0..n).map(|j| (c[0][j].powi(2) + c[1][j].powi(2) + c[2][j].powi(2)).sqrt()).sum::<f32>() / n.max(1) as f32 });
                    (e.emitter.name.clone(), n, [mean(inst.float(i, "Lifetime"), 0), mean(size.clone(), 0), mean(size, 1), mean(inst.float(i, "Color"), 0), mean(inst.float(i, "Color"), 3), vel.unwrap_or(f32::NAN)])
                }).collect()
            };
            let (mut changed, mut total) = (0, 0);
            for path in &paths {
                asset::RIP_FILL_OVERRIDE.store(2, Ordering::Relaxed);
                let Ok(off) = asset::load_system(&p, path) else { continue };
                *asset::RIP_FILL_LOG.lock().unwrap() = Some(vec![]);
                asset::RIP_FILL_OVERRIDE.store(1, Ordering::Relaxed);
                let on = asset::load_system(&p, path);
                let filled = asset::RIP_FILL_LOG.lock().unwrap().take().unwrap_or_default();
                total += 1;
                let Ok(on) = on else { continue };
                if filled.is_empty() {
                    continue;
                }
                changed += 1;
                println!("== {path}: {} constants filled", filled.len());
                for f in &filled {
                    println!("   {f}");
                }
                let (a, b) = (stats(off), stats(on));
                for ((name, n0, s0), (_, n1, s1)) in a.iter().zip(b.iter()) {
                    let same = n0 == n1 && s0.iter().zip(s1).all(|(x, y)| (x.is_nan() && y.is_nan()) || (x - y).abs() <= 1e-3 * x.abs().max(1.0));
                    println!("   {} {name}: count {n0} -> {n1}; lifetime {:.2} -> {:.2}; size {:.1}x{:.1} -> {:.1}x{:.1}; colour r {:.2} a {:.2} -> {:.2} {:.2}; speed {:.0} -> {:.0}", if same { "same" } else { "DIFF" }, s0[0], s1[0], s0[1], s0[2], s1[1], s1[2], s0[3], s0[4], s1[3], s1[4], s0[5], s1[5]);
                }
            }
            println!("{changed} of {total} systems have constants the fill changes");
            // Gradient remap census: renderer materials whose chain sets `Use Gradient Remapping` on
            // (only VFX_MM_lit-family masters read it in our ports).
            let mut seen = std::collections::BTreeSet::new();
            for path in &paths {
                let Ok(sys) = asset::load_system(&p, path) else { continue };
                for e in &sys.emitters {
                    for r in &e.renderers {
                        let Some(m) = r.material.as_deref() else { continue };
                        if !seen.insert(m.to_owned()) {
                            continue;
                        }
                        let Ok(mat) = hlassets::decode::material::decode_path(&p, m) else { continue };
                        if mat.switches.iter().any(|(n, v, _)| n == "Use Gradient Remapping" && *v) {
                            let master = mat.chain.last().map(|c| c.name.clone()).unwrap_or_default();
                            println!("gradient remap ON: {m} (master {master}) in {path} / {}", e.name);
                        }
                    }
                }
            }
            println!("{} distinct renderer materials checked for gradient remap", seen.len());
        }
        Some("sim") => {
            // sim <system> [seconds] [deactivate-at]: CPU simulation trace.
            use hlassets::niagara::{asset, sim};
            let s = asset::load_system(&p, args.get(1).context("pkg")?)?;
            let secs: f32 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(1.0);
            let deact: f32 = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(f32::MAX);
            let mut cs = sim::CompiledSystem::new(s)?;
            let gs = cs.gpu_scripts();
            let cache = std::env::temp_dir().join("openhl_spellvfx_probe_shaders");
            let built = hlassets::niagara::gpu::build_programs(&p, &gs.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(), Some(&cache));
            let mut ok = vec![];
            for ((i, _), b) in gs.iter().zip(built) {
                match b {
                    Ok(prog) => ok.push((*i, prog)),
                    Err(e) => println!("gpu emitter {i}: {e:#}"),
                }
            }
            println!("{} GPU emitters attached", ok.len());
            cs.attach_gpu(ok);
            let cs = std::sync::Arc::new(cs);
            let mut inst = sim::Instance::new(cs.clone(), 12345);
            inst.surface_at_owner = std::env::var_os("PROBE_STILL").is_some();
            // PROBE_OWNER="x,y,z" (cm): a still owner away from the world origin (first-tick placement checks).
            if let Ok(v) = std::env::var("PROBE_OWNER") {
                let f: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if f.len() == 3 {
                    inst.owner.position = [f[0], f[1], f[2]];
                }
            }
            // PROBE_USER="User.X=1,2,3;User.Y=4": user parameter overrides (floats).
            for kv in std::env::var("PROBE_USER").unwrap_or_default().split(';').filter(|x| !x.is_empty()) {
                if let Some((k, v)) = kv.split_once('=') {
                    let bytes: Vec<u8> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).flat_map(|f| f.to_le_bytes()).collect();
                    inst.set_user(k, &bytes);
                }
            }
            // PROBE_USER_BITS="User.X=4294967295": integer / bool user parameters as their bits.
            for kv in std::env::var("PROBE_USER_BITS").unwrap_or_default().split(';').filter(|x| !x.is_empty()) {
                if let Some((k, v)) = kv.split_once('=') {
                    let bytes: Vec<u8> = v.split(',').filter_map(|x| x.trim().parse::<u32>().ok()).flat_map(|f| f.to_le_bytes()).collect();
                    inst.set_user(k, &bytes);
                }
            }
            // PROBE_NPC="NPC.NPC_EnvironmentalGlobals.Day=1;NPC.NP_Weather_Surface.StormIntensity=0": collection values.
            for kv in std::env::var("PROBE_NPC").unwrap_or_default().split(';').filter(|x| !x.is_empty()) {
                if let Some((k, v)) = kv.split_once('=') {
                    let f: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).collect();
                    sim::set_npc(k, &f);
                }
            }
            inst.camera = sim::Camera { position: [-500.0, 0.0, 150.0], forward: [1.0, 0.0, 0.0], up: [0.0, 0.0, 1.0], right: [0.0, 1.0, 0.0], fov_y: 1.2, aspect: 1.77, size: [1920.0, 1080.0] };
            // PROBE_GROUND=z: a level floor at height z (cm) under a still impact (depth-buffer
            // and CPU-trace collisions); prints each emitter's particle heights over it.
            // PROBE_GROUND_OFF=1: the same still impact and statistics with no floor (baseline).
            let ground: Option<f32> = std::env::var("PROBE_GROUND").ok().and_then(|v| v.trim().parse().ok());
            if let Some(z) = ground.filter(|_| std::env::var_os("PROBE_GROUND_OFF").is_none()) {
                inst.ground = Some(sim::Ground { point: [0.0, 0.0, z], normal: [0.0, 0.0, 1.0] });
            }
            let dt = 1.0 / 60.0;
            let mut t = 0.0;
            let mut k = 0;
            let t0 = std::time::Instant::now();
            while t < secs && !inst.complete {
                if t >= deact {
                    inst.owner.exec_state = sim::exec_state::INACTIVE;
                }
                // Fly along +X at 30 m/s like a bolt.
                // PROBE_STILL=1: a stationary owner (world fires) instead of a flying bolt.
                if std::env::var_os("PROBE_STILL").is_none() && ground.is_none() {
                    inst.owner.position = [t * 3000.0, 0.0, 0.0];
                    inst.owner.velocity = [3000.0, 0.0, 0.0];
                }
                inst.tick(dt);
                t += dt;
                k += 1;
                if let Some(gz) = ground
                    && k % 6 == 1
                {
                    // Per emitter: particles, lowest / highest height above the floor (cm), how
                    // many are within 2 cm of it and how many are below it.
                    let mut line = format!("  z t={t:.3}");
                    for (i, e) in cs.emitters.iter().enumerate() {
                        let n = inst.emitters[i].particles.count;
                        let Some(pos) = inst.float(i, "Position").filter(|_| e.runnable() && n > 0) else { continue };
                        let h: Vec<f32> = (0..n).map(|j| pos[2][j] - gz).collect();
                        let (lo, hi) = h.iter().fold((f32::MAX, f32::MIN), |a, x| (a.0.min(*x), a.1.max(*x)));
                        let on = h.iter().filter(|x| x.abs() <= 2.0).count();
                        let below = h.iter().filter(|x| **x < -2.0).count();
                        line += &format!(" | {}:{n} h[{lo:.0},{hi:.0}] on{on} below{below}", e.emitter.name.trim_start_matches("VFX_NE_"));
                    }
                    println!("{line}");
                }
                if k % 6 == 1 || std::env::var_os("PROBE_EVERY").is_some() {
                    let mut line = format!("t={t:.3}");
                    for (i, e) in cs.emitters.iter().enumerate() {
                        if !e.runnable() {
                            continue;
                        }
                        let n = inst.emitters[i].particles.count;
                        // PROBE_ATTR=<name>: read that attribute as the position (e.g. a ribbon bound to `LagPosition`).
                        let pos = inst.float(i, &std::env::var("PROBE_ATTR").unwrap_or_else(|_| "Position".into()));
                        let p0 = pos.as_ref().and_then(|p| if n > 0 { Some([0, 1, 2, 3].map(|k| p.get(k).and_then(|c| c.first()).copied().unwrap_or(0.0))) } else { None });
                        line += &format!(" | {}:{} st{} p0={:?}", e.emitter.name.trim_start_matches("VFX_NE_"), n, inst.emitters[i].state, p0.map(|p| p.map(|x| x.round())));
                        // PROBE_BOUNDS=1: the live particles' position bounds (beam-end checks).
                        if std::env::var_os("PROBE_BOUNDS").is_some()
                            && let Some(p) = pos.as_ref().filter(|_| n > 0)
                        {
                            let b: Vec<String> = (0..3).map(|k| format!("{:.0}..{:.0}", p[k].iter().take(n).fold(f32::MAX, |a, x| a.min(*x)), p[k].iter().take(n).fold(f32::MIN, |a, x| a.max(*x)))).collect();
                            line += &format!(" box[{}]", b.join(","));
                        }
                    }
                    println!("{line}");
                }
            }
            println!("done after {t:.2}s complete={} wall {:.1} ms", inst.complete, t0.elapsed().as_secs_f32() * 1000.0);
            for v in &cs.system.layout.vars {
                println!("  sys {} = {:?} {:?}", v.var.name, inst.system_value(&v.var.name), inst.system_ints(&v.var.name));
            }
            for (i, e) in cs.emitters.iter().enumerate() {
                if !e.runnable() {
                    continue;
                }
                let n = inst.emitters[i].particles.count;
                for v in &e.layout.vars {
                    let vals: Vec<String> = v.floats.iter().map(|c| format!("{:.2}", inst.emitters[i].particles.floats[*c as usize].first().copied().unwrap_or(f32::NAN))).chain(v.ints.iter().map(|c| format!("{}", inst.emitters[i].particles.ints[*c as usize].first().copied().unwrap_or(-999)))).collect();
                    println!("  {} [{n}] {} = {}", e.emitter.name, v.var.name, vals.join(","));
                }
            }
        }
        Some("pakhead") => {
            // pakhead <file> [n]: size + first n bytes hex.
            let f = args.get(1).context("file")?;
            let b = p.read_pak_file(f)?;
            let n: usize = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(256);
            println!("{} bytes", b.len());
            for (k, c) in b[..n.min(b.len())].chunks(16).enumerate() {
                println!("  +{:6} {}", k * 16, c.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "));
            }
            if let Some(out) = args.get(3) {
                std::fs::write(out, &b)?;
            }
        }
        Some("names") => {
            let h = p.header_by_path(args.get(1).context("pkg")?)?;
            for a in &args[2..] {
                let i = usize::from_str_radix(a.trim_start_matches("0x"), 16)?;
                println!("{a} = {:?}", h.names.get(i));
            }
        }
        Some("raw") => {
            // raw <pkg> <export idx> <offset> <len>: hex bytes.
            let h = p.header_by_path(args.get(1).context("pkg")?)?;
            let i: usize = args.get(2).context("idx")?.parse()?;
            let off: usize = args.get(3).context("off")?.parse()?;
            let len: usize = args.get(4).context("len")?.parse()?;
            let b = p.export_bytes(&h, i)?;
            for (k, c) in b[off..(off + len).min(b.len())].chunks(16).enumerate() {
                println!("  +{:5} {}", off + k * 16, c.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "));
            }
        }
        Some("hex") => {
            // hex <pkg> <export idx> <needle-name>: hexdump around each occurrence of a name's index in the export bytes.
            let h = p.header_by_path(args.get(1).context("pkg")?)?;
            let i: usize = args.get(2).context("idx")?.parse()?;
            let needle = args.get(3).context("name")?;
            let ni = h.names.iter().position(|n| n == needle).context("name not in map")? as u32;
            let b = p.export_bytes(&h, i)?;
            let mut shown = 0;
            for off in 0..b.len().saturating_sub(4) {
                if u32::from_le_bytes(b[off..off + 4].try_into().unwrap()) == ni && shown < 3 {
                    shown += 1;
                    println!("@{off}");
                    for (k, c) in b[off.saturating_sub(48)..(off + 160).min(b.len())].chunks(16).enumerate() {
                        let words: Vec<String> = c.chunks(4).map(|w| {
                            let v = u32::from_le_bytes(w.try_into().unwrap_or([0; 4]));
                            match h.names.get(v as usize) { Some(n) if w.len() == 4 => format!("{v:08x}({n})"), _ => format!("{v:08x}") }
                        }).collect();
                        println!("  +{:4} {}", off.saturating_sub(48) + k * 16, words.join(" "));
                    }
                }
            }
        }
        _ => println!("usage: find <substr>... | props <pkg> [filter] | classes <substr>"),
    }
    Ok(())
}

fn obj(p: &Provider, h: &hlassets::zen::PackageHeader, i: i32) -> String {
    let r = p.resolve_package_index(h, i);
    match (p.obj_package_path(r), p.obj_name(r)) {
        (Some(pk), Some(n)) => format!("{pk}.{n}"),
        (_, Some(n)) => n,
        _ => format!("{r:?}"),
    }
}

fn val(p: &Provider, h: &hlassets::zen::PackageHeader, v: &Value, depth: usize) -> String {
    match v {
        Value::Object(i) => obj(p, h, *i),
        Value::Struct { ty, props } => {
            if props.0.len() <= 3 && props.0.iter().all(|x| !matches!(x.value, Value::Struct { .. } | Value::Array(_))) {
                format!("{ty}{{{}}}", props.0.iter().map(|x| format!("{}={}", x.name, val(p, h, &x.value, depth + 1))).collect::<Vec<_>>().join(", "))
            } else {
                let mut s = format!("{ty}{{\n");
                for x in &props.0 {
                    s += &format!("{}{}[{}] = {}\n", "  ".repeat(depth + 1), x.name, x.array_index, val(p, h, &x.value, depth + 1));
                }
                s += &format!("{}}}", "  ".repeat(depth));
                s
            }
        }
        Value::Array(a) => {
            if a.is_empty() {
                return "[]".into();
            }
            if a.iter().all(|x| matches!(x, Value::Byte(_))) {
                // rc93 (PROBE_BYTES=1): the bytes as f32 words.
                if std::env::var_os("PROBE_BYTES").is_some() && a.len() <= 4096 {
                    let b: Vec<u8> = a.iter().map(|x| if let Value::Byte(v) = x { *v } else { 0 }).collect();
                    let w: Vec<String> = b.chunks_exact(4).map(|c| format!("{}", f32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect();
                    return format!("bytes[{}] f32 {:?}", a.len(), w);
                }
                return format!("bytes[{}]", a.len());
            }
            if a.len() > 64 && a.iter().all(|x| !matches!(x, Value::Struct { .. })) {
                return format!("[{} items: {} ...]", a.len(), a.iter().take(16).map(|x| val(p, h, x, depth + 1)).collect::<Vec<_>>().join(", "));
            }
            let mut s = format!("[{}\n", a.len());
            for (k, x) in a.iter().enumerate().take(400) {
                s += &format!("{}{k}: {}\n", "  ".repeat(depth + 1), val(p, h, x, depth + 1));
            }
            s += &format!("{}]", "  ".repeat(depth));
            s
        }
        Value::Map(m) => {
            let mut s = format!("map[{}\n", m.len());
            for (k, x) in m.iter().take(200) {
                s += &format!("{}{} => {}\n", "  ".repeat(depth + 1), val(p, h, k, depth + 1), val(p, h, x, depth + 1));
            }
            s += &format!("{}]", "  ".repeat(depth));
            s
        }
        other => format!("{other:?}"),
    }
}

fn dump(p: &Provider, h: &hlassets::zen::PackageHeader, props: &Properties, depth: usize) {
    for x in &props.0 {
        println!("{}{}[{}] = {}", "  ".repeat(depth), x.name, x.array_index, val(p, h, &x.value, depth));
    }
}

/// Coverage inventory over every Niagara system our spells' HL tools use.
fn inventory(p: &Provider) -> Result<()> {
    use hlassets::niagara::{asset, spells, vm};
    use std::collections::{BTreeMap, BTreeSet};
    let mut systems: BTreeMap<String, BTreeSet<String>> = BTreeMap::new(); // system -> "spell:stage"
    let mut events = 0usize;
    let mut cascade = BTreeSet::new();
    for (ours, tool) in spells::TOOLS {
        let c = spells::read_spell(p, tool)?;
        for s in &c.stages {
            events += s.events.len();
            for x in &s.systems {
                systems.entry(x.system.clone()).or_default().insert(format!("{ours}:{}", s.name));
            }
            for x in &s.cascade {
                cascade.insert(x.clone());
            }
        }
    }
    let (mut n_sys, mut n_cpu, mut n_gpu, mut n_dis_ok, mut n_dis_err) = (0, 0, 0, 0, 0);
    let mut sys_all_cpu = 0;
    let mut renderers: BTreeMap<String, (usize, usize)> = BTreeMap::new(); // kind -> (cpu, gpu)
    let mut fns: BTreeMap<String, usize> = BTreeMap::new();
    let mut ops: BTreeMap<String, usize> = BTreeMap::new();
    let mut mats: BTreeMap<String, usize> = BTreeMap::new();
    let mut di_classes: BTreeMap<String, usize> = BTreeMap::new();
    let mut gpu_emitters = vec![];
    let mut engine_offs: BTreeMap<String, usize> = BTreeMap::new();
    for (path, users) in &systems {
        let s = match asset::load_system(p, path) {
            Ok(s) => s,
            Err(e) => {
                println!("LOAD FAIL {path}: {e:#}");
                continue;
            }
        };
        n_sys += 1;
        let mut all_cpu = true;
        for e in s.emitters.iter().filter(|e| e.enabled) {
            if e.gpu {
                n_gpu += 1;
                all_cpu = false;
                gpu_emitters.push(format!("{} :: {} renderers={:?}", path.rsplit('/').next().unwrap_or(""), e.name, e.renderers.iter().map(|r| r.kind.clone()).collect::<Vec<_>>()));
            } else {
                n_cpu += 1;
            }
            for r in &e.renderers {
                let ent = renderers.entry(r.kind.clone()).or_default();
                if e.gpu { ent.1 += 1 } else { ent.0 += 1 }
                if let Some(m) = &r.material {
                    let base = hlassets::decode::material::decode_path(p, m).ok().and_then(|m| m.chain.last().map(|c| c.name.clone())).unwrap_or_else(|| "?".into());
                    *mats.entry(base).or_default() += 1;
                }
            }
            for sc in [&e.spawn, &e.update].into_iter().flatten().chain(s.spawn.iter()).chain(s.update.iter()) {
                if !sc.has_vm() {
                    continue;
                }
                for f in &sc.functions {
                    *fns.entry(f.name.to_string()).or_default() += 1;
                }
                for d in &sc.params.data_interfaces {
                    let k = d.kind();
                    *di_classes.entry(k).or_default() += 1;
                }
                let sig = |i: u8| sc.functions.get(i as usize).map(|f| (f.inputs, f.outputs));
                match vm::decode(&sc.bytecode, &sig) {
                    Ok(v) => {
                        n_dis_ok += 1;
                        let sys_script = sc.usage.starts_with("System");
                        let lim = if sys_script { 32 } else { 608 };
                        for i in &v {
                            let srcs: Vec<vm::Src> = match i {
                                vm::Instr::Kernel { srcs, .. } => srcs.clone(),
                                vm::Instr::Output { src, .. } => vec![*src],
                                vm::Instr::ExtCall { inputs, .. } => inputs.clone(),
                                _ => vec![],
                            };
                            for s in srcs {
                                if let vm::Src::Const(c) = s && (c as usize) < lim {
                                    *engine_offs.entry(format!("{}{:03}", if sys_script { "S" } else { "P" }, c)).or_default() += 1;
                                }
                            }
                        }
                        for i in v {
                            let k = match i { vm::Instr::Kernel { op, .. } | vm::Instr::Input { op, .. } | vm::Instr::Output { op, .. } => format!("{op:?}"), other => format!("{:?}", std::mem::discriminant(&other)) };
                            *ops.entry(k).or_default() += 1;
                        }
                    }
                    Err(e) => {
                        n_dis_err += 1;
                        println!("DISASM FAIL {path} {}: {e:#}", sc.name);
                    }
                }
            }
        }
        if all_cpu {
            sys_all_cpu += 1;
        }
        let _ = users;
    }
    println!("systems {n_sys} (all-CPU {sys_all_cpu}), emitters CPU {n_cpu} / GPU {n_gpu}, scripts disassembled ok {n_dis_ok} / failed {n_dis_err}");
    println!("wwise events {events}, cascade systems {}", cascade.len());
    println!("renderers (cpu, gpu): {renderers:?}");
    println!("external fns: {fns:?}");
    println!("data interfaces: {di_classes:?}");
    println!("ops: {ops:?}");
    println!("engine const offsets: {engine_offs:?}");
    println!("base materials:");
    for (m, n) in &mats {
        println!("  {n:4} {m}");
    }
    println!("gpu emitters:");
    for g in &gpu_emitters {
        println!("  {g}");
    }
    Ok(())
}

/// Dev-only: a legacy (uncooked, editor) UE4.27 package (the Creator Kit's `.uasset`s), read
/// to *understand* material graphs (never used at runtime). Summary -> names -> imports -> exports,
/// then each export's tagged properties with the shared reader.
struct Legacy {
    names: Vec<String>,
    imports: Vec<(String, String, i32)>, // class, object, outer
    exports: Vec<(i32, i32, String, i64, i64)>, // class, outer, name, size, offset
    bytes: Vec<u8>,
    ue4: i32,
}

fn legacy_open(path: &str) -> Result<Legacy> {
    use hlassets::reader::Reader;
    let bytes = std::fs::read(path)?;
    let mut r = Reader::new(&bytes);
    anyhow::ensure!(r.u32()? == 0x9E2A83C1, "not a uasset");
    let legacy = r.i32()?;
    if legacy != -4 {
        r.i32()?; // UE3 version
    }
    let ue4 = r.i32()?;
    let _lic = r.i32()?;
    let n = r.i32()?;
    r.skip(n as usize * 20)?; // custom versions
    let _total_header = r.i32()?;
    let _folder = r.fstring()?;
    let flags = r.u32()?;
    let name_count = r.i32()? as usize;
    let name_offset = r.i32()? as usize;
    // VER_UE4_ADDED_PACKAGE_SUMMARY_LOCALIZATION_ID (516), editor-only data present.
    if ue4 >= 516 && flags & 0x8000_0000 == 0 {
        let _localization_id = r.fstring()?;
    }
    // Gatherable text data (editor packages): count + offset.
    r.skip(8)?;
    let export_count = r.i32()? as usize;
    let export_offset = r.i32()? as usize;
    let import_count = r.i32()? as usize;
    let import_offset = r.i32()? as usize;
    let depends_offset = r.i32()? as usize;
    // Export entry size varies by version (72 bytes at ue4 504, 104 at 516+); the export map runs
    // straight into the depends map, so derive the stride instead of hard-coding a layout.
    let export_stride = if export_count > 0 { depends_offset.saturating_sub(export_offset) / export_count } else { 0 };
    let mut nr = Reader::at(&bytes, name_offset);
    let mut names = vec![];
    for _ in 0..name_count {
        names.push(nr.fstring()?);
        nr.skip(4)?;
    }
    let fname = |r: &mut Reader| -> Result<String> {
        let i = r.i32()? as usize;
        let num = r.i32()?;
        let b = names.get(i).cloned().unwrap_or_else(|| format!("<{i}>"));
        Ok(if num == 0 { b } else { format!("{b}_{}", num - 1) })
    };
    let mut ir = Reader::at(&bytes, import_offset);
    let mut imports = vec![];
    for _ in 0..import_count {
        let _cp = fname(&mut ir)?;
        let cn = fname(&mut ir)?;
        let outer = ir.i32()?;
        let on = fname(&mut ir)?;
        // VER_UE4_NON_OUTER_PACKAGE_IMPORT (520): PackageName only from 520 (518 files = 28-byte stride).
        if ue4 >= 520 {
            let _package_name = fname(&mut ir)?;
        }
        imports.push((cn, on, outer));
    }
    let mut exports = vec![];
    for k in 0..export_count {
        let mut er = Reader::at(&bytes, export_offset + k * export_stride);
        let class = er.i32()?;
        let _super = er.i32()?;
        if ue4 >= 508 {
            let _template = er.i32()?; // VER_UE4_TemplateIndex_IN_COOKED_EXPORTS
        }
        let outer = er.i32()?;
        let name = fname(&mut er)?;
        let _flags = er.u32()?;
        // VER_UE4_64BIT_EXPORTMAP_SERIALSIZES (511): i32 size/offset before.
        let (size, off) = if ue4 >= 511 { (er.i64()?, er.i64()?) } else { (er.i32()? as i64, er.i32()? as i64) };
        exports.push((class, outer, name, size, off));
    }
    Ok(Legacy { names, imports, exports, bytes, ue4 })
}

impl Legacy {
    /// Short object name (export or import), used for classes and in-package expression links.
    fn short(&self, i: i32) -> String {
        if i > 0 {
            self.exports.get(i as usize - 1).map(|e| e.2.clone()).unwrap_or_default()
        } else if i < 0 {
            self.imports.get((-i - 1) as usize).map(|e| e.1.clone()).unwrap_or_default()
        } else {
            "null".into()
        }
    }
    /// Exports by short name; imports by full path (outer chain up to the owning package), so a
    /// texture prints as `/Game/VFX/Textures/Trails/VFX_T_LightningTrail_02_E` and same-named
    /// assets in different packages stay distinguishable.
    fn obj(&self, i: i32) -> String {
        if i >= 0 {
            return self.short(i);
        }
        let mut chain = vec![];
        let mut cur = i;
        while cur < 0 && chain.len() < 16 {
            let Some((_, name, outer)) = self.imports.get((-cur - 1) as usize) else { break };
            chain.push(name.clone());
            cur = *outer;
        }
        chain.reverse();
        // `/Game/Pkg/Asset` + `Asset` -> just the package path.
        if chain.len() == 2 && chain[0].rsplit('/').next() == Some(chain[1].as_str()) {
            return chain[0].clone();
        }
        chain.join(".")
    }
    fn class(&self, i: usize) -> String {
        self.short(self.exports[i].0)
    }
}

/// `kitmat <uasset>`: every material expression with its properties (inputs resolved).
fn kit_material(path: &str) -> Result<()> {
    let l = legacy_open(path)?;
    println!("{} ue4={} names={} imports={} exports={}", path, l.ue4, l.names.len(), l.imports.len(), l.exports.len());
    for i in 0..l.exports.len() {
        let class = l.class(i);
        let (_, _, name, size, off) = &l.exports[i];
        let data = &l.bytes[*off as usize..(*off + *size) as usize];
        let mut r = hlassets::reader::Reader::new(data);
        let props = hlassets::props::read_tagged(&mut r, &l.names);
        let mut s = String::new();
        if let Ok(p) = &props {
            for x in &p.0 {
                if matches!(x.name.as_str(), "MaterialExpressionEditorX" | "MaterialExpressionEditorY" | "MaterialExpressionGuid" | "Material" | "bCollapsed" | "Desc" | "SortPriority" | "ExpressionGUID" | "Outputs" | "bShowOutputNameOnPin" | "bHidePreviewWindow" | "ParameterLocks") {
                    continue;
                }
                let v = kit_val(&l, &x.value);
                s += &format!(" {}={}", x.name, v);
            }
        }
        if class.starts_with("MaterialExpression") || class == "Material" || class.contains("MaterialFunction") || std::env::var_os("KITMAT_ALL").is_some() {
            println!("#{} {} [{}]{}", i + 1, name, class, s);
        }
    }
    Ok(())
}

fn kit_val(l: &Legacy, v: &hlassets::props::Value) -> String {
    use hlassets::props::Value;
    match v {
        Value::Object(o) => l.obj(*o),
        Value::Struct { ty, props } if ty.contains("Input") && props.get("Expression").is_some() => {
            let e = props.object("Expression").unwrap_or(0);
            if e == 0 {
                match props.get("Constant") {
                    Some(c) => format!("const{c:?}"),
                    None => "-".into(),
                }
            } else {
                let mask = props.array("Mask").map(|m| m.iter().map(|x| if let Value::Int(i) = x { *i } else { 0 }).collect::<Vec<_>>()).unwrap_or_default();
                let mstr = if mask.first() == Some(&1) { format!(".{}{}{}{}", if mask[1] != 0 { "r" } else { "" }, if mask[2] != 0 { "g" } else { "" }, if mask[3] != 0 { "b" } else { "" }, if mask[4] != 0 { "a" } else { "" }) } else { String::new() };
                format!("<{}:{}{}>", l.obj(e), props.i32("OutputIndex").unwrap_or(0), mstr)
            }
        }
        Value::Struct { ty, props } => format!("{ty}{{{}}}", props.0.iter().map(|p| format!("{}={}", p.name, kit_val(l, &p.value))).collect::<Vec<_>>().join(",")),
        Value::Array(a) => format!("[{}]", a.iter().map(|x| kit_val(l, x)).collect::<Vec<_>>().join(",")),
        // Strings (e.g. `MaterialExpressionCustom` HLSL) in full; everything else capped.
        Value::Str(st) => format!("Str({st:?})"),
        other => format!("{other:?}").chars().take(100).collect(),
    }
}
/// `gpuall <outdir>`: every spell GPU emitter → its compute shader(s) + frozen native bytes.
fn gpu_all(p: &Provider, out: &std::path::Path) -> Result<()> {
    use hlassets::{dxbc, niagara::{asset, spells}, shaderlib};
    use std::collections::{BTreeMap, BTreeSet};
    std::fs::create_dir_all(out)?;
    let mut paths = BTreeSet::new();
    for (_, tool) in spells::TOOLS {
        for s in spells::read_spell(p, tool)?.stages {
            for x in s.systems {
                paths.insert(x.system);
            }
        }
    }
    let archives: Vec<shaderlib::Archive> = shaderlib::archive_files(p)?.iter().filter_map(|f| shaderlib::open_archive(p, f).ok()).collect();
    // (archive idx) -> wanted shader idx, and (emitter key) -> (archive, shader idxs)
    let mut wanted: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    let mut emitters: Vec<(String, usize, Vec<usize>, Vec<u8>)> = vec![];
    let mut missing = 0;
    for path in &paths {
        let s = asset::load_system(p, path)?;
        for e in s.emitters.iter().filter(|e| e.gpu && e.enabled) {
            let Some(gs) = &e.gpu_script else { missing += 1; continue };
            let hit = archives.iter().enumerate().find_map(|(ai, a)| shaderlib::find_map(a, &gs.native).map(|m| (ai, m)));
            let Some((ai, m)) = hit else { missing += 1; continue };
            let sh: Vec<usize> = archives[ai].map_shaders(m).iter().filter(|(_, s)| s.frequency == shaderlib::SF_COMPUTE).map(|(i, _)| *i).collect();
            wanted.entry(ai).or_default().extend(sh.iter().copied());
            emitters.push((format!("{}__{}", path.rsplit('/').next().unwrap_or(""), e.name), ai, sh, gs.native.clone()));
        }
    }
    println!("{} GPU emitters, {missing} without a shader map; shaders wanted per archive: {:?}", emitters.len(), wanted.iter().map(|(a, s)| (*a, s.len())).collect::<Vec<_>>());
    let mut code: BTreeMap<(usize, usize), Vec<u8>> = BTreeMap::new();
    for (ai, set) in &wanted {
        let t = std::time::Instant::now();
        let v: Vec<usize> = set.iter().copied().collect();
        for (i, c) in shaderlib::read_shaders(p, &archives[*ai], &v)? {
            code.insert((*ai, i), c);
        }
        println!("archive {ai}: {} shaders in {:.1}s", set.len(), t.elapsed().as_secs_f32());
    }
    let mut ops: BTreeMap<u32, usize> = BTreeMap::new();
    let mut view: BTreeMap<u32, usize> = BTreeMap::new();
    let (mut ok, mut bad, mut perms) = (0, 0, 0);
    for (name, ai, sh, native) in &emitters {
        std::fs::write(out.join(format!("{name}.native")), native)?;
        perms += sh.len();
        for i in sh {
            let Some(c) = code.get(&(*ai, *i)) else { continue };
            let Some(d) = shaderlib::dxbc(c) else { bad += 1; continue };
            std::fs::write(out.join(format!("{name}_{i}.dxbc")), d)?;
            match dxbc::parse(d) {
                Ok(s) => {
                    ok += 1;
                    for ins in &s.instrs {
                        *ops.entry(ins.op).or_default() += 1;
                        for o in &ins.ops {
                            if o.ty == dxbc::operand::CBUFFER && o.index.first() == Some(&dxbc::Index::Imm(1))
                                && let Some(dxbc::Index::Imm(el)) = o.index.last()
                            {
                                *view.entry(*el).or_default() += 1;
                            }
                        }
                    }
                    if let Err(e) = hlassets::dxvm::Program::new(s) {
                        println!("  {name}: structure: {e:#}");
                    }
                }
                Err(e) => {
                    bad += 1;
                    println!("  {name}_{i}: {e:#}");
                }
            }
        }
    }
    println!("decoded {ok}, failed {bad}, shaders per emitter total {perms}");
    println!("opcodes: {ops:?}");
    println!("cb1 (View?) elements used: {view:?}");
    Ok(())
}
