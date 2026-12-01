//! Spell VFX runtime coverage (dev-only, needs the player's own retail paks):
//! `cargo run --release -p hlassets --example spellvfx_coverage -- <outdir> [secs] [quality]`
//!
//! For every Niagara system our spell chains play (`niagara::spells::TOOLS`), per emitter:
//! whether it simulates (on / off / degraded, and why), its particle count over time, and the
//! ranges of the attributes that decide its look (Position relative to the owner, speed,
//! size, colour, lifetime). Also scans every compiled script for engine-constant reads the
//! runtime leaves unfilled and VM ops it doesn't implement. Writes `emitters.tsv`,
//! `systems.tsv`, `summary.txt` and `layout.txt` to `<outdir>`.
//!
//! Scenario per system, like the game plays it: `Projectile` stages fly along +X at
//! `PROBE_SPEED` cm/s (default 6000, our bolt), everything else stands still (impacts on a
//! floor at z 0, wand / muzzle systems 150 cm above it). Looping systems are deactivated at
//! 2/3 of the run so their tails are measured too. Quality = UE effects level 0..3 (default 3,
//! Epic: what our High / Ultra run).
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{Context, Result};
use hlassets::niagara::{asset, gpu, scalability, sim, spells, vm};
use hlassets::{locate, provider::Provider};

#[derive(Default, Clone, Copy)]
struct Range {
    lo: f32,
    hi: f32,
    n: usize,
    nan: usize,
}

impl Range {
    fn add(&mut self, x: f32) {
        if !x.is_finite() {
            self.nan += 1;
            return;
        }
        if self.n == 0 {
            self.lo = x;
            self.hi = x;
        } else {
            self.lo = self.lo.min(x);
            self.hi = self.hi.max(x);
        }
        self.n += 1;
    }
    fn show(&self) -> String {
        if self.n == 0 { "-".into() } else { format!("{:.3}..{:.3}", self.lo, self.hi) }
    }
}

#[derive(Default)]
struct EmStats {
    peak: usize,
    samples: Vec<usize>,
    pos: [Range; 3],
    speed: Range,
    size: [Range; 2],
    scale: [Range; 3],
    ribbon_w: Range,
    color: [Range; 4],
    life: Range,
    nan: usize,
    first_particle: Option<f32>,
    last_particle: Option<f32>,
    /// Distinct 10 cm cells along the flight axis the particles occupy at 1 s (moving owners):
    /// a trail spread along the path fills many; per-tick clumps fill one per tick.
    xbins: usize,
}

const SAMPLE_AT: [f32; 9] = [0.05, 0.1, 0.25, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = std::path::PathBuf::from(args.first().context("usage: spellvfx_coverage <outdir> [secs] [quality]")?);
    let secs: f32 = args.get(1).map(|s| s.parse()).transpose()?.unwrap_or(3.0);
    let quality: u32 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(scalability::EPIC);
    let speed: f32 = std::env::var("PROBE_SPEED").ok().and_then(|v| v.parse().ok()).unwrap_or(6000.0);
    std::fs::create_dir_all(&out)?;
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;

    // Systems → (spell, stage, attached) uses.
    let mut uses: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut moving: BTreeSet<String> = BTreeSet::new();
    let mut impact: BTreeSet<String> = BTreeSet::new();
    for (ours, tool) in spells::TOOLS {
        let chain = match spells::read_spell(&p, tool) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{ours}: {e:#}");
                continue;
            }
        };
        for s in &chain.stages {
            for x in &s.systems {
                if x.cascade {
                    continue;
                }
                uses.entry(x.system.clone()).or_default().insert(format!("{ours}.{}{}", s.name, if x.attached { "@" } else { "" }));
                if s.name == "Projectile" {
                    moving.insert(x.system.clone());
                }
                if s.name.starts_with("Hit") || s.name.contains("Impact") || s.name.contains("Explosion") || s.name.contains("AOE") || s.name.contains("Fizzle") {
                    impact.insert(x.system.clone());
                }
            }
        }
    }
    println!("{} systems", uses.len());

    // Compile everything; GPU programs in one batch.
    let mut systems: BTreeMap<String, sim::CompiledSystem> = BTreeMap::new();
    let mut load_err: BTreeMap<String, String> = BTreeMap::new();
    let mut jobs = vec![];
    for path in uses.keys() {
        match asset::load_system(&p, path).and_then(sim::CompiledSystem::new) {
            Ok(cs) => {
                for (i, s) in cs.gpu_scripts() {
                    jobs.push((path.clone(), i, s));
                }
                systems.insert(path.clone(), cs);
            }
            Err(e) => {
                load_err.insert(path.clone(), format!("{e:#}"));
            }
        }
    }
    let cache = std::env::temp_dir().join("openhl_spellvfx_probe_shaders");
    let built = gpu::build_programs(&p, &jobs.iter().map(|j| j.2.clone()).collect::<Vec<_>>(), Some(&cache));
    let mut gpu_build_err: BTreeMap<(String, usize), String> = BTreeMap::new();
    for ((path, i, _), b) in jobs.iter().zip(built) {
        match b {
            Ok(prog) => {
                if let Some(cs) = systems.get_mut(path) {
                    cs.attach_gpu([(*i, prog)]);
                }
            }
            Err(e) => {
                gpu_build_err.insert((path.clone(), *i), format!("{e:#}"));
            }
        }
    }

    // PROBE_DUMP=<system substr>:<emitter substr>: disassemble matching GPU emitters' shaders
    // with their bindings and data-interface parameter structs (raw u16s).
    if let Ok(spec) = std::env::var("PROBE_DUMP") {
        let (sf, ef) = spec.split_once(':').unwrap_or((spec.as_str(), ""));
        for (path, cs) in &systems {
            if !path.contains(sf) {
                continue;
            }
            for e in cs.emitters.iter().filter(|e| e.emitter.name.contains(ef)) {
                let Some(g) = &e.gpu else { continue };
                let mut d = format!("{path} / {}\n{:#?}\n", e.emitter.name, g.bindings);
                for (k, di) in g.script.params.data_interfaces.iter().enumerate() {
                    let _ = writeln!(d, "DI[{k}] {} {:?}", di.kind(), g.script.di_names.get(k));
                }
                if let Ok(structs) = gpu::di_structs(&g.script.native, g.program.shader.instrs.len() as u32, g.script.params.data_interfaces.len()) {
                    for (k, st) in structs.iter().enumerate() {
                        if let Some((at, bytes)) = st {
                            let _ = writeln!(d, "DI[{k}] struct @{at}: {:?}", bytes.chunks(2).take(64).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)]) as i32).collect::<Vec<_>>());
                        }
                    }
                }
                let _ = writeln!(d, "external {:?}\nexternal_prev {:?}", g.external, g.external_prev);
                for (o, t) in &g.program.shader.decls {
                    let _ = writeln!(d, "decl op{o} {t:x?}");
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
                    s += &format!(".{}", (0..4).filter(|k| o.mask & (1 << k) != 0).map(|k| c[o.swizzle[k] as usize & 3]).collect::<String>());
                    if o.abs { format!("|{s}|") } else { s }
                };
                for (k, i) in g.program.shader.instrs.iter().enumerate() {
                    let _ = writeln!(d, "{k:4} op{:3}{}{} {}", i.op, if i.saturate { "_sat" } else { "" }, if i.nz { "_nz" } else { "" }, i.ops.iter().map(opn).collect::<Vec<_>>().join(", "));
                }
                std::fs::write(out.join(format!("native_{}.bin", e.emitter.name)), &g.script.native)?;
                if let Ok(h) = p.header_by_path(path) {
                    std::fs::write(out.join(format!("names_{}.txt", path.rsplit('/').next().unwrap_or(""))), h.names.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("
"))?;
                }
                let file = out.join(format!("dump_{}_{}.txt", path.rsplit('/').next().unwrap_or(""), e.emitter.name));
                std::fs::write(&file, d)?;
                println!("dumped {}", file.display());
            }
        }
        return Ok(());
    }

    // Static scans: engine-constant reads, VM ops, GPU cbuffer reads.
    let mut layout = String::new();
    scan_layouts(&systems, &mut layout);
    std::fs::write(out.join("layout.txt"), &layout)?;

    let mut effect_types: BTreeMap<String, Option<hlassets::props::Properties>> = BTreeMap::new();
    let mut em_tsv = String::from(
        "system\temitter\tidx\tsim\tstatus\treasons\tspawn_scale\tinterp\tlocal\trenderers\tpeak\txbins@1s\tcounts@0.05,0.1,0.25,0.5,1,1.5,2,2.5,3\tfirst_t\tlast_t\tpos_x\tpos_y\tpos_z\tspeed\tsize_x\tsize_y\tscale\tribbon_w\tcolor_r\tcolor_g\tcolor_b\tcolor_a\tlifetime\tnan\tuses\n",
    );
    let mut sys_tsv = String::from("system\temitters\ton\toff\tdegraded\tpeak\tcomplete_at\tms_per_tick\tsys_props\tuses\n");
    let mut reasons: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
    let (mut n_em, mut n_on, mut n_off, mut n_deg) = (0, 0, 0, 0);
    let mut sys_prop_names: BTreeMap<String, usize> = BTreeMap::new();
    let mut em_prop_names: BTreeMap<String, usize> = BTreeMap::new();
    for (path, err) in &load_err {
        writeln!(sys_tsv, "{path}\t?\t0\t?\t0\t0\t-\t-\tLOAD ERROR {err}\t{:?}", uses.get(path))?;
    }
    for (path, cs) in systems {
        let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
        let use_s = uses.get(&path).map(|u| u.iter().cloned().collect::<Vec<_>>().join(",")).unwrap_or_default();
        for prop in &cs.system.props.0 {
            *sys_prop_names.entry(prop.name.clone()).or_default() += 1;
        }
        let interesting_sys: Vec<String> = cs
            .system
            .props
            .0
            .iter()
            .filter(|p| ["bFixedTickDelta", "FixedTickDeltaTime", "MaxDeltaTime", "bDeterminism", "RandomSeed", "WarmupTime", "WarmupTickCount", "WarmupTickDelta", "bRequireCurrentFrameData"].contains(&p.name.as_str()))
            .map(|p| format!("{}={:?}", p.name, p.value))
            .collect();
        let et = cs.system.effect_type.as_ref().and_then(|t| effect_types.entry(t.clone()).or_insert_with(|| scalability::load_effect_type(&p, t)).clone());
        let (_sys_sc, em_sc) = scalability::resolve(&cs.system, et.as_ref(), quality);
        let cs = Arc::new(cs);
        let mut inst = sim::Instance::new(cs.clone(), 0x5eed_1234);
        inst.set_scalability(&em_sc);
        let is_moving = moving.contains(&path);
        let is_impact = impact.contains(&path) && !is_moving;
        let z = if is_impact { 0.0 } else { 150.0 };
        inst.owner.position = [0.0, 0.0, z];
        inst.ground = Some(sim::Ground { point: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0] });
        // PROBE_WORLD=1: a wall 2 m in front (+X, 20 cm thick, 4 m tall) and a body-sized sphere
        // 1 m behind the impact: collisions should keep particles out of both (pos_x <= ~200).
        if std::env::var_os("PROBE_WORLD").is_some() {
            let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
            inst.world = Some(Arc::new(sim::SceneShapes { planes: vec![], spheres: vec![([-100.0, 0.0, 90.0], 40.0)], boxes: vec![sim::SceneBox { center: [210.0, 0.0, 200.0], axes, half: [10.0, 400.0, 200.0] }] }));
        }
        inst.camera = sim::Camera { position: [-600.0, -150.0, 170.0], forward: [1.0, 0.0, 0.0], up: [0.0, 0.0, 1.0], right: [0.0, 1.0, 0.0], fov_y: 1.2, aspect: 1.77, size: [1920.0, 1080.0] };
        let bytes = |v: &[f32]| v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
        for n in ["User.TargetLOC", "User.TargetLoc", "User.HitLOC"] {
            if cs.system.user.offset(n).is_some() {
                inst.set_user(n, &bytes(&[600.0, 0.0, z]));
            }
        }
        if cs.system.user.offset("User.TargetSizeWS").is_some() {
            inst.set_user("User.TargetSizeWS", &bytes(&[60.0, 60.0, 180.0]));
        }
        let _ = sim::take_unhandled();
        let dt = 1.0 / 60.0;
        let deact = secs * 2.0 / 3.0;
        let mut st: Vec<EmStats> = cs.emitters.iter().map(|_| EmStats::default()).collect();
        let (mut t, mut k, mut next_sample) = (0.0f32, 0usize, 0usize);
        let mut complete_at = None;
        let t0 = std::time::Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            while t < secs {
                if t >= deact {
                    inst.owner.exec_state = sim::exec_state::INACTIVE;
                }
                if is_moving {
                    inst.owner.position = [t * speed, 0.0, z];
                    inst.owner.velocity = [speed, 0.0, 0.0];
                } else if !is_impact {
                    // A wand tip during the cast: a 30 cm circle once a second.
                    let a = t * std::f32::consts::TAU;
                    inst.owner.position = [0.0, 30.0 * a.cos(), z + 30.0 * a.sin()];
                    inst.owner.velocity = [0.0, -30.0 * std::f32::consts::TAU * a.sin(), 30.0 * std::f32::consts::TAU * a.cos()];
                }
                inst.tick(dt);
                t += dt;
                k += 1;
                if inst.complete && complete_at.is_none() {
                    complete_at = Some(t);
                }
                let take_sample = next_sample < SAMPLE_AT.len() && t + 1e-4 >= SAMPLE_AT[next_sample];
                for (i, s) in st.iter_mut().enumerate() {
                    let n = inst.emitters[i].particles.count;
                    s.peak = s.peak.max(n);
                    if n > 0 {
                        s.first_particle.get_or_insert(t);
                        s.last_particle = Some(t);
                    }
                    if take_sample {
                        s.samples.push(n);
                        if (SAMPLE_AT[next_sample] - 1.0).abs() < 1e-3
                            && !cs.emitters[i].emitter.local_space
                            && let Some(pv) = inst.float(i, "Position")
                        {
                            let bins: BTreeSet<i64> = (0..n).map(|j| (pv[0][j] / 10.0).floor() as i64).collect();
                            s.xbins = bins.len();
                        }
                    }
                    if n == 0 || k % 3 != 0 {
                        continue;
                    }
                    let local = cs.emitters[i].emitter.local_space;
                    let o = inst.owner.position;
                    // The attribute the renderers draw at (ribbon beams bind `LagPosition`).
                    let pos_attr = cs.emitters[i].emitter.renderers.iter().find_map(|r| r.bindings.get("Position")).map(|v| v.trim_start_matches("Particles.").to_owned()).unwrap_or_else(|| "Position".into());
                    if let Some(pv) = inst.float(i, &pos_attr).or_else(|| inst.float(i, "Position")) {
                        for j in 0..n {
                            for a in 0..3.min(pv.len()) {
                                let v = pv[a][j];
                                if !v.is_finite() {
                                    s.nan += 1;
                                }
                                s.pos[a].add(if local { v } else { v - o[a] });
                            }
                        }
                    }
                    if let Some(v) = inst.float(i, "Velocity").filter(|v| v.len() == 3) {
                        for j in 0..n {
                            s.speed.add((v[0][j] * v[0][j] + v[1][j] * v[1][j] + v[2][j] * v[2][j]).sqrt());
                        }
                    }
                    if let Some(v) = inst.float(i, "SpriteSize") {
                        for j in 0..n {
                            for a in 0..2.min(v.len()) {
                                s.size[a].add(v[a][j]);
                            }
                        }
                    }
                    if let Some(v) = inst.float(i, "Scale") {
                        for j in 0..n {
                            for a in 0..3.min(v.len()) {
                                s.scale[a].add(v[a][j]);
                            }
                        }
                    }
                    if let Some(v) = inst.float(i, "RibbonWidth") {
                        for j in 0..n {
                            s.ribbon_w.add(v[0][j]);
                        }
                    }
                    if let Some(v) = inst.float(i, "Color") {
                        for j in 0..n {
                            for a in 0..4.min(v.len()) {
                                s.color[a].add(v[a][j]);
                            }
                        }
                    }
                    if let Some(v) = inst.float(i, "Lifetime") {
                        for j in 0..n {
                            s.life.add(v[0][j]);
                        }
                    }
                }
                // PROBE_SYSVARS=<system substr>: that system's data set at each sample time (spawn
                // infos, execution states, loop ages: why an emitter spawns nothing).
                if take_sample && std::env::var("PROBE_SYSVARS").is_ok_and(|f| path.contains(&f)) {
                    println!("  sysvars {name} t={t:.2}");
                    for v in &cs.system.layout.vars {
                        println!("    {} = {:?} {:?}", v.var.name, inst.system_value(&v.var.name), inst.system_ints(&v.var.name));
                    }
                }
                if take_sample {
                    next_sample += 1;
                }
            }
        }));
        let ms = t0.elapsed().as_secs_f32() * 1000.0 / k.max(1) as f32;
        let panicked = r.is_err();
        // Unhandled DI calls by emitter (script names start with the emitter's unique name).
        let unhandled = sim::take_unhandled();
        for ((script, func, di), calls) in &unhandled {
            println!("  unhandled DI call {func} on {di} in {script}: {calls}");
        }
        let (mut on, mut off, mut deg, mut peak) = (0, 0, 0, 0);
        for (i, ce) in cs.emitters.iter().enumerate() {
            let e = &ce.emitter;
            for prop in &e.props.0 {
                *em_prop_names.entry(prop.name.clone()).or_default() += 1;
            }
            n_em += 1;
            let es = &inst.emitters[i];
            let s = &st[i];
            if e.props.bool("bDeterminism").unwrap_or(false) {
                println!("  deterministic emitter {name}/{} RandomSeed={:?} uses={use_s}", e.name, e.props.i32("RandomSeed"));
            }
            let kind = if ce.cascade { "cascade" } else if e.gpu { "gpu" } else { "cpu" };
            let mut off_r: Vec<String> = vec![];
            let mut deg_r: Vec<String> = vec![];
            if !e.enabled {
                off_r.push("asset-disabled".into());
            }
            if panicked {
                off_r.push("PANIC".into());
            }
            if e.gpu && ce.gpu.is_none() {
                off_r.push(format!("gpu-build: {}", gpu_build_err.get(&(path.clone(), i)).map_or("no script", String::as_str)));
            }
            if !e.gpu && !ce.cascade && (ce.spawn.is_none() || ce.update.is_none()) {
                off_r.push("cpu-no-bytecode".into());
            }
            if es.disabled {
                off_r.push(format!("scalability-q{quality}"));
            }
            if es.gpu_failed {
                off_r.push(format!("gpu-runtime: {}", es.gpu_error.as_deref().unwrap_or("?")));
            }
            if ce.runnable() && !es.disabled && !es.gpu_failed && s.peak == 0 {
                deg_r.push("no-particles".into());
            }
            if ce.needs_skeletal_mesh() {
                deg_r.push("skelmesh-synthetic".into());
            }
            if ce.uses_collision() {
                deg_r.push("collision-plane".into());
            }
            // Simulation stages beyond the default one (GPU): only stage 0 runs.
            if e.props.bool("bSimulationStagesEnabled").unwrap_or(false) || e.props.array("SimulationStages").is_some_and(|a| !a.is_empty()) {
                deg_r.push(format!("sim-stages:{}", e.props.array("SimulationStages").map_or(0, |a| a.len())));
            }
            // Data interfaces: CPU calls answered with zeros; GPU DIs with no binding model.
            let prefix = format!("{}/{}:", cs.system.name, e.name);
            let mut seen = BTreeSet::new();
            for ((script, func, di), _) in &unhandled {
                if script.starts_with(&prefix) {
                    seen.insert(format!("cpu-di:{func}@{}", di.rsplit('.').next().unwrap_or(di)));
                }
            }
            if let Some(prog) = &ce.gpu {
                for (j, di) in prog.script.params.data_interfaces.iter().enumerate() {
                    if let Some(Some(gpu::DiParams::ParticleRead(rp))) = prog.bindings.dis.get(j)
                        && rp.attrs.is_empty()
                    {
                        seen.insert("gpu-particle-read-unresolved".into());
                    }
                    if prog.bindings.dis.get(j).is_none_or(|d| d.is_none()) {
                        seen.insert(format!("gpu-di-unbound:{}", di.kind().rsplit('.').next().unwrap_or("?")));
                    }
                }
                if prog.reads_scene {
                    seen.insert("gpu-scene-textures".into());
                }
            }
            deg_r.extend(seen);
            // VM noise ops answer 0.
            for sc in [&ce.spawn, &ce.update].into_iter().flatten() {
                if sc.program.instrs.iter().any(|ins| matches!(ins, vm::Instr::Kernel { op: vm::Op::noise | vm::Op::noise2D | vm::Op::noise3D, .. })) {
                    deg_r.push("vm-noise-op".into());
                }
            }
            let status = if !off_r.is_empty() {
                off += 1;
                n_off += 1;
                "OFF"
            } else if deg_r.iter().any(|r| r != "gpu-scene-textures") {
                deg += 1;
                n_deg += 1;
                on += 1;
                n_on += 1;
                "DEGRADED"
            } else {
                on += 1;
                n_on += 1;
                "on"
            };
            for r in off_r.iter().chain(&deg_r) {
                let key = r.split(':').next().unwrap_or(r).to_owned();
                let key = if key == "cpu-di" || key == "gpu-di-unbound" || key == "gpu-build" || key == "gpu-runtime" { r.split(" (").next().unwrap_or(r).chars().take(90).collect() } else { key };
                let ent = reasons.entry(key).or_default();
                ent.0 += 1;
                ent.1.insert(format!("{name}/{}", e.name));
            }
            peak += s.peak;
            let renderers: Vec<String> = e.renderers.iter().map(|r| r.kind.clone()).collect();
            writeln!(
                em_tsv,
                "{name}\t{}\t{i}\t{kind}\t{status}\t{}\t{:.3}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{use_s}",
                e.name,
                off_r.iter().chain(&deg_r).cloned().collect::<Vec<_>>().join("; "),
                es.spawn_count_scale,
                e.interpolated_spawn,
                e.local_space,
                renderers.join(","),
                s.peak,
                s.xbins,
                s.samples.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","),
                s.first_particle.map_or("-".into(), |x| format!("{x:.2}")),
                s.last_particle.map_or("-".into(), |x| format!("{x:.2}")),
                s.pos[0].show(),
                s.pos[1].show(),
                s.pos[2].show(),
                s.speed.show(),
                s.size[0].show(),
                s.size[1].show(),
                s.scale[0].show(),
                s.ribbon_w.show(),
                s.color[0].show(),
                s.color[1].show(),
                s.color[2].show(),
                s.color[3].show(),
                s.life.show(),
                s.nan,
            )?;
        }
        writeln!(sys_tsv, "{name}\t{}\t{on}\t{off}\t{deg}\t{peak}\t{}\t{ms:.2}\t{}\t{use_s}", cs.emitters.len(), complete_at.map_or("-".into(), |c| format!("{c:.2}")), interesting_sys.join(" "))?;
        println!("{name}: {on} on ({deg} degraded), {off} off, peak {peak}, {ms:.2} ms/tick");
        if std::env::var("PROBE_SYSVARS").is_ok_and(|f| path.contains(&f)) {
            println!("  warmup {} s / {} ticks x {}; user {:?}", cs.system.warmup_time, cs.system.warmup_ticks, cs.system.warmup_delta, cs.system.user.params.iter().map(|(n, ..)| n.clone()).collect::<Vec<_>>());
            for e in &cs.emitters {
                let ev: Vec<String> = e.emitter.event_handlers.iter().map(|h| format!("{} x{}", h.mode, h.spawn_number)).collect();
                println!("  emitter {} gpu={} spawn_attrs={:?} events={ev:?} renderers={:?}", e.emitter.name, e.emitter.gpu, e.emitter.spawn_attributes, e.emitter.renderers.iter().map(|r| r.kind.clone()).collect::<Vec<_>>());
            }
        }
    }
    std::fs::write(out.join("emitters.tsv"), &em_tsv)?;
    std::fs::write(out.join("systems.tsv"), &sys_tsv)?;
    let mut sum = format!("quality {quality}, {secs} s, projectile speed {speed} cm/s\nsystems {} (load errors {})\nemitters {n_em}: on {n_on} (of which degraded {n_deg}), off {n_off}\n\nreasons (emitters):\n", uses.len(), load_err.len());
    let mut rs: Vec<_> = reasons.into_iter().collect();
    rs.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    for (r, (n, who)) in rs {
        writeln!(sum, "  {n:>4}  {r}\n        e.g. {}", who.iter().take(6).cloned().collect::<Vec<_>>().join(", "))?;
    }
    writeln!(sum, "\nsystem property names (count):")?;
    for (k, v) in &sys_prop_names {
        writeln!(sum, "  {v:>4} {k}")?;
    }
    writeln!(sum, "\nemitter property names (count):")?;
    for (k, v) in &em_prop_names {
        writeln!(sum, "  {v:>4} {k}")?;
    }
    std::fs::write(out.join("summary.txt"), &sum)?;
    println!("{sum}");
    Ok(())
}

/// Engine-constant reads per byte offset over every compiled CPU script (particle scripts:
/// `[Global 32][System 48][Owner 496][Emitter 32]`, interpolated spawn twice; system scripts:
/// `[Global 32]`), and GPU cbuffer rows read from the Global / System / Emitter buffers.
fn scan_layouts(systems: &BTreeMap<String, sim::CompiledSystem>, out: &mut String) {
    let mut cpu: BTreeMap<(bool, usize), usize> = BTreeMap::new();
    let mut gpu_rows: BTreeMap<(&'static str, usize, u8), usize> = BTreeMap::new();
    let mut gpu_rel: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ops: BTreeMap<String, usize> = BTreeMap::new();
    let engine = sim::ENGINE_BLOCKS;
    for cs in systems.values() {
        let mut scripts: Vec<&sim::CompiledScript> = vec![];
        scripts.extend(cs.spawn.iter());
        scripts.extend(cs.update.iter());
        for e in &cs.emitters {
            scripts.extend(e.spawn.iter());
            scripts.extend(e.update.iter());
            scripts.extend(e.events.iter().map(|ev| &ev.script));
            if let Some(g) = &e.gpu {
                let b = &g.bindings;
                let names: [(&'static str, Option<u32>); 8] = [("global", b.ub_global[0]), ("global_prev", b.ub_global[1]), ("system", b.ub_system[0]), ("system_prev", b.ub_system[1]), ("emitter", b.ub_emitter[0]), ("emitter_prev", b.ub_emitter[1]), ("owner_prev", b.ub_owner[1]), ("external_prev", b.ub_external[1])];
                for ins in &g.program.shader.instrs {
                    for o in &ins.ops {
                        if o.ty != hlassets::dxbc::operand::CBUFFER {
                            continue;
                        }
                        let idx: Vec<Option<u32>> = o.index.iter().map(|i| if let hlassets::dxbc::Index::Imm(v) = i { Some(*v) } else { None }).collect();
                        // SM 5.1: [range id, bind slot, row]; SM 5.0: [slot, row].
                        let (slot, row) = match idx.len() {
                            3 => (idx[1], idx[2]),
                            2 => (idx[0], idx[1]),
                            _ => (None, None),
                        };
                        let Some(slot) = slot else { continue };
                        for (nm, s) in names {
                            if s == Some(slot) {
                                match row {
                                    Some(r) => {
                                        for c in o.swizzle.iter().take(if o.comps == 4 { 4 } else { 1 }) {
                                            *gpu_rows.entry((nm, r as usize, *c)).or_default() += 1;
                                        }
                                    }
                                    None => *gpu_rel.entry(nm).or_default() += 1,
                                }
                            }
                        }
                    }
                }
            }
        }
        for sc in scripts {
            let ext = sc.ext_cur;
            for ins in &sc.program.instrs {
                let srcs: Vec<vm::Src> = match ins {
                    vm::Instr::Kernel { op, srcs, .. } => {
                        if matches!(op, vm::Op::noise | vm::Op::noise2D | vm::Op::noise3D) {
                            *ops.entry(format!("{op:?}")).or_default() += 1;
                        }
                        srcs.clone()
                    }
                    vm::Instr::Output { src, .. } => vec![*src],
                    vm::Instr::AcquireIndex { valid, .. } => vec![*valid],
                    vm::Instr::ExtCall { inputs, .. } => inputs.clone(),
                    _ => vec![],
                };
                for s in srcs {
                    let vm::Src::Const(c) = s else { continue };
                    let c = c as usize;
                    if sc.particle {
                        if c < engine {
                            *cpu.entry((true, c)).or_default() += 1;
                        } else if sc.interpolated && c >= engine + ext && c < 2 * engine + ext {
                            // The previous frame's engine blocks.
                            *cpu.entry((true, 100_000 + c - engine - ext)).or_default() += 1;
                        }
                    } else if c < sim::GLOBAL_BLOCK {
                        *cpu.entry((false, c)).or_default() += 1;
                    }
                }
            }
        }
    }
    let name = |c: usize| -> String {
        let (prev, c) = if c >= 100_000 { ("PREV ", c - 100_000) } else { ("", c) };
        let g = sim::GLOBAL_BLOCK;
        let s = g + sim::SYSTEM_BLOCK;
        let o = s + sim::OWNER_BLOCK;
        let (blk, off) = if c < g { ("Global", c) } else if c < s { ("System", c - g) } else if c < o { ("Owner", c - s) } else { ("Emitter", c - o) };
        format!("{prev}{blk}+{off}")
    };
    let _ = writeln!(out, "CPU engine-constant reads (particle scripts):");
    for ((part, c), n) in &cpu {
        if *part {
            let _ = writeln!(out, "  {:<20} x{n}", name(*c));
        }
    }
    let _ = writeln!(out, "CPU engine-constant reads (system scripts):");
    for ((part, c), n) in &cpu {
        if !*part {
            let _ = writeln!(out, "  Global+{c:<13} x{n}");
        }
    }
    let _ = writeln!(out, "GPU cbuffer reads (buffer, row, component):");
    for ((b, r, c), n) in &gpu_rows {
        let _ = writeln!(out, "  {b:<14} row {r:>3} .{} (byte {:>4}) x{n}", ["x", "y", "z", "w"][*c as usize & 3], r * 16 + *c as usize * 4);
    }
    for (b, n) in &gpu_rel {
        let _ = writeln!(out, "  {b:<14} dynamic row x{n}");
    }
    let _ = writeln!(out, "VM noise ops: {ops:?}");
}
