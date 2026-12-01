//! `openhl-tts-test`: dev-only prototype of client-side NPC voice cloning.
//!
//! Clones 3 HL NPCs zero-shot from their own lines in the player's install (Kyutai Pocket TTS,
//! int8, via sherpa-onnx's statically linked Rust bindings), synthesises new lines, and
//! measures time-to-first-audio, real-time factor, CPU, RAM and embedding time on the CPU at
//! below-normal priority with a capped thread count. Results: docs/research/client-side-tts.md
//! "Prototype results". Not wired into gameplay.
//!
//! ```text
//! openhl-tts-test [--threads N] [--model-dir DIR] [--vo-dir DIR]... [--out DIR]
//!                 [--write-wavs] [--results FILE] [--seed N] [--debug]
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sherpa_onnx::{GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig, OfflineTtsPocketModelConfig};
use serde_json::json;
use ttslab::procstat;
use ttslab::voice::{self, BundledWav, InstallClips, VoiceSource};

const MODEL_ID: &str = "sherpa-onnx-pocket-tts-int8-2026-01-26";

/// (file id, HL speaker, role, new in-character lines that are not lines from the game)
const NPCS: &[(&str, &str, &str, &[&str])] = &[
    (
        "fig",
        "eleazarfig",
        "professor (Eleazar Fig)",
        &[
            "Ah, there you are. I was beginning to think the stairs had swallowed you whole.",
            "Ancient magic leaves traces, if one knows where to look. Keep your eyes open.",
            "Mind the third step on the way down. It has a rather wicked sense of humour.",
            "We shall speak more after supper. For now, get some rest.",
            "Curious. The runes on this door are older than the castle itself.",
        ],
    ),
    (
        "student",
        "t3studentravenclawfemale1",
        "student (Ravenclaw, female)",
        &[
            "Have you finished the Charms essay yet? I'm completely stuck on the second question.",
            "If we hurry, we can still catch the end of Quidditch practice.",
            "The library closes at nine, so don't you dare make me late again.",
            "Honestly, I think the moving staircases do it on purpose.",
            "Did you hear? Someone let a Niffler loose in the Great Hall!",
        ],
    ),
    (
        "villager",
        "t3townspersonmale1",
        "Hogsmeade villager (townsperson, male)",
        &[
            "Fresh from the oven this morning. Best treacle tart in Hogsmeade, I promise you.",
            "Mind yourself on the north road. Strange folk about after dark.",
            "Another cold one today. The wind off the lake goes right through you.",
            "You students, always in a hurry. Slow down and enjoy the village for once!",
            "If you're after quills, try the little shop past the post office.",
        ],
    ),
];

struct Args {
    threads: i32,
    model_dir: PathBuf,
    vo_dirs: Vec<PathBuf>,
    out: PathBuf,
    write_wavs: bool,
    results: Option<PathBuf>,
    seed: i64,
    debug: bool,
    /// `--bundled <npc>=<wav>`: use the BundledWav source for that NPC instead of install clips.
    bundled: HashMap<String, PathBuf>,
    /// `--priority below|normal` (default below).
    below_normal: bool,
    /// `--embed-bench`: measure the reference-embedding cost directly, then skip synthesis.
    embed_bench: bool,
}

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn parse_args() -> Result<Args, String> {
    let scratch = local_app_data().join("OpenHL").join("scratch").join("tts");
    let mut a = Args {
        threads: 2,
        model_dir: scratch.join("_work").join("models").join(MODEL_ID),
        vo_dirs: Vec::new(),
        out: scratch.clone(),
        write_wavs: false,
        results: None,
        seed: 42,
        debug: false,
        bundled: HashMap::new(),
        below_normal: true,
        embed_bench: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(f) = it.next() {
        let mut val = || it.next().ok_or(format!("{f} needs a value"));
        match f.as_str() {
            "--threads" => a.threads = val()?.parse().map_err(|e| format!("--threads: {e}"))?,
            "--model-dir" => a.model_dir = val()?.into(),
            "--vo-dir" => a.vo_dirs.push(val()?.into()),
            "--out" => a.out = val()?.into(),
            "--write-wavs" => a.write_wavs = true,
            "--results" => a.results = Some(val()?.into()),
            "--seed" => a.seed = val()?.parse().map_err(|e| format!("--seed: {e}"))?,
            "--debug" => a.debug = true,
            "--embed-bench" => a.embed_bench = true,
            "--priority" => {
                a.below_normal = match val()?.as_str() {
                    "below" => true,
                    "normal" => false,
                    v => return Err(format!("--priority below|normal, got {v}")),
                }
            }
            "--bundled" => {
                let v = val()?;
                let (id, wav) = v.split_once('=').ok_or("--bundled wants <npc>=<file.wav>")?;
                a.bundled.insert(id.to_string(), wav.into());
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if a.vo_dirs.is_empty() {
        // The M4c sample (professors, students) + this prototype's townsperson export.
        let cache = local_app_data().join("OpenHL").join("cache");
        if let Ok(rd) = std::fs::read_dir(&cache) {
            for e in rd.flatten() {
                let vo = e.path().join("vo");
                if vo.join("vo_index.json").is_file() {
                    a.vo_dirs.push(vo);
                }
            }
        }
        a.vo_dirs.push(scratch.join("_work").join("hlvo"));
    }
    Ok(a)
}

fn mb(b: u64) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

fn dir_size(p: &Path, exts: &[&str]) -> u64 {
    std::fs::read_dir(p)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.path().extension().and_then(|x| x.to_str()).is_some_and(|x| exts.contains(&x))
                })
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

struct Gen {
    samples: Vec<f32>,
    ttfa: f64,
    wall: f64,
    /// Our process's CPU seconds.
    cpu: f64,
    /// Other processes' load during the call, in logical CPUs busy.
    others_busy: f64,
}

/// One timed generation.
fn timed_generate(tts: &OfflineTts, text: &str, cfg: &GenerationConfig) -> Result<Gen, String> {
    let first: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let f2 = first.clone();
    let (idle0, tot0) = procstat::system_times();
    let cpu0 = procstat::cpu_secs();
    let t0 = Instant::now();
    let audio = tts
        .generate_with_config(
            text,
            cfg,
            Some(move |s: &[f32], _p: f32| {
                if !s.is_empty() {
                    let mut g = f2.lock().unwrap();
                    if g.is_none() {
                        *g = Some(Instant::now());
                    }
                }
                true
            }),
        )
        .ok_or("generation failed")?;
    let wall = t0.elapsed().as_secs_f64();
    let cpu = procstat::cpu_secs() - cpu0;
    let (idle1, tot1) = procstat::system_times();
    let others_busy = (((tot1 - tot0) - (idle1 - idle0)) - cpu).max(0.0) / wall.max(1e-6);
    let ttfa = first.lock().unwrap().map(|t| (t - t0).as_secs_f64()).unwrap_or(wall);
    Ok(Gen { samples: audio.samples().to_vec(), ttfa, wall, cpu, others_busy })
}

fn main() {
    if let Err(e) = run() {
        eprintln!("openhl-tts-test: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let a = parse_args()?;
    let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let prio_set = procstat::set_priority(a.below_normal);
    let prio = if a.below_normal { "below_normal" } else { "normal" };
    eprintln!("threads={} priority={prio} (set: {prio_set}) logical_cpus={ncpu}", a.threads);

    let work = a.out.join("_work");
    let cache_dir = work.join("cache");
    std::fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

    let md = &a.model_dir;
    let p = |f: &str| Some(md.join(f).to_string_lossy().into_owned());
    let model_bytes = dir_size(md, &["onnx", "json"]);
    let encoder_bytes = std::fs::metadata(md.join("encoder.onnx")).map(|m| m.len()).unwrap_or(0);

    let config = OfflineTtsConfig {
        model: OfflineTtsModelConfig {
            pocket: OfflineTtsPocketModelConfig {
                lm_flow: p("lm_flow.int8.onnx"),
                lm_main: p("lm_main.int8.onnx"),
                encoder: p("encoder.onnx"),
                decoder: p("decoder.int8.onnx"),
                text_conditioner: p("text_conditioner.onnx"),
                vocab_json: p("vocab.json"),
                token_scores_json: p("token_scores.json"),
                voice_embedding_cache_capacity: 16,
            },
            num_threads: a.threads,
            debug: a.debug,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        max_num_sentences: 1,
        silence_scale: 0.2,
        ..Default::default()
    };
    let mem0 = procstat::mem();
    let t_load = Instant::now();
    let tts = OfflineTts::create(&config).ok_or("failed to load Pocket TTS")?;
    let load_s = t_load.elapsed().as_secs_f64();
    let mem_loaded = procstat::mem();
    let embed_bench = if a.embed_bench {
        let mut c = config.clone();
        c.model.pocket.voice_embedding_cache_capacity = 0;
        Some(OfflineTts::create(&c).ok_or("failed to load the no-cache engine")?)
    } else {
        None
    };
    let out_rate = tts.sample_rate() as f64;
    eprintln!(
        "model {MODEL_ID}: {:.1} MB on disk, loaded in {load_s:.2} s, working set {:.0} MB",
        mb(model_bytes),
        mb(mem_loaded.working_set)
    );

    let gen_cfg = |samples: &[f32], rate: u32, seed: i64| {
        let mut extra = HashMap::new();
        extra.insert("seed".to_string(), json!(seed));
        GenerationConfig {
            reference_audio: Some(samples.to_vec()),
            reference_sample_rate: rate as i32,
            extra: Some(extra),
            ..Default::default()
        }
    };

    let mut npc_results = Vec::new();
    let mut readme = String::new();
    let mut warmed = false;
    for &(id, speaker, role, lines) in NPCS {
        let src: Box<dyn VoiceSource> = match a.bundled.get(id) {
            Some(wav) => Box::new(BundledWav { id: id.to_string(), path: wav.clone() }),
            None => Box::new(InstallClips {
                id: id.to_string(),
                speaker: speaker.to_string(),
                vo_dirs: a.vo_dirs.clone(),
                target_secs: 9.0,
            }),
        };
        // Reference cache: key = hash(prepared reference) + model id. The prepared clip is what
        // the model hashes for its own in-memory embedding cache (see "Prototype results").
        let t_ref = Instant::now();
        let mut r = src.reference()?;
        (r.samples, r.sample_rate) = voice::decimate_to(&r.samples, r.sample_rate, out_rate as u32);
        let ref_prep_s = t_ref.elapsed().as_secs_f64();
        let key = voice::hash_samples(&r.samples, r.sample_rate);
        let cache_wav = cache_dir.join(format!("{}-{MODEL_ID}-{key:016x}.wav", src.id()));
        let cached = cache_wav.is_file();
        if !cached {
            voice::write_wav(&cache_wav, &r.samples, r.sample_rate)?;
        }
        let ref_secs = r.samples.len() as f64 / r.sample_rate as f64;
        eprintln!("[{id}] reference {ref_secs:.1} s from {} lines (prep {ref_prep_s:.2} s, cache {})", r.parts.len(), if cached { "hit" } else { "new" });
        for part in &r.parts {
            eprintln!("    {part}");
        }
        if a.write_wavs {
            voice::write_wav(&a.out.join(format!("{id}_ref.wav")), &r.samples, r.sample_rate)?;
        }

        if !warmed {
            // First-inference allocations, on a different (truncated) reference so the
            // per-NPC embedding measurement below still starts cold.
            let n = (r.sample_rate as usize * 2).min(r.samples.len());
            let _ = timed_generate(&tts, "Warming up.", &gen_cfg(&r.samples[..n], r.sample_rate, a.seed))?;
            warmed = true;
        }

        if let Some(nocache) = &embed_bench {
            // Direct embedding cost: the same probe on an engine with the embedding cache off
            // (recomputes every call) vs. this one (cached), alternating, 6 pairs.
            let probe = "Good morning.";
            let cfg = gen_cfg(&r.samples, r.sample_rate, a.seed);
            let _ = timed_generate(&tts, probe, &cfg)?;
            let (mut on, mut off) = (Vec::new(), Vec::new());
            for _ in 0..6 {
                off.push(timed_generate(nocache, probe, &cfg)?);
                on.push(timed_generate(&tts, probe, &cfg)?);
            }
            let med = |v: &mut Vec<f64>| {
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            };
            let d_wall = med(&mut off.iter().map(|g| g.wall).collect()) - med(&mut on.iter().map(|g| g.wall).collect());
            let d_cpu = med(&mut off.iter().map(|g| g.cpu).collect()) - med(&mut on.iter().map(|g| g.cpu).collect());
            eprintln!("[{id}] EMBED reference {ref_secs:.1} s: {:.0} ms wall, {:.0} ms CPU (median of 6 uncached - cached)", d_wall * 1e3, d_cpu * 1e3);
            continue;
        }

        // Embedding time = (generation with an uncached reference) - (identical, cached).
        let probe = "Good morning.";
        let cfg = gen_cfg(&r.samples, r.sample_rate, a.seed);
        // Also in CPU seconds, which other processes' load can't inflate.
        let cold = timed_generate(&tts, probe, &cfg)?;
        let warm = timed_generate(&tts, probe, &cfg)?;
        let warm2 = timed_generate(&tts, probe, &cfg)?;
        let embed_s = (cold.wall - warm.wall.min(warm2.wall)).max(0.0);
        let embed_cpu_s = (cold.cpu - warm.cpu.min(warm2.cpu)).max(0.0);
        eprintln!(
            "[{id}] embedding ~{:.0} ms wall / {:.0} ms CPU (cold probe {:.0} ms, cached {:.0}/{:.0} ms)",
            embed_s * 1e3,
            embed_cpu_s * 1e3,
            cold.wall * 1e3,
            warm.wall * 1e3,
            warm2.wall * 1e3
        );

        readme.push_str(&format!("\n{id}_ref.wav  [{role}; HL speaker '{speaker}'] reference clip ({ref_secs:.1} s), HL lines:\n"));
        for part in &r.parts {
            readme.push_str(&format!("    {part}\n"));
        }

        let mut line_results = Vec::new();
        for (i, text) in lines.iter().enumerate() {
            let Gen { samples, ttfa, wall, cpu, others_busy } = timed_generate(&tts, text, &cfg)?;
            let audio_s = samples.len() as f64 / out_rate;
            let rtf = wall / audio_s.max(1e-6);
            let cores = cpu / wall.max(1e-6);
            eprintln!(
                "[{id}] #{n}: audio {audio_s:.2} s, TTFA {:.0} ms, wall {:.2} s, RTF {rtf:.2}, CPU {:.0}% of one core, {:.2} CPU-s per audio-s, others busy {others_busy:.1} CPUs",
                ttfa * 1e3,
                wall,
                cores * 100.0,
                cpu / audio_s.max(1e-6),
                n = i + 1
            );
            if a.write_wavs {
                voice::write_wav(&a.out.join(format!("{id}_{}.wav", i + 1)), &samples, out_rate as u32)?;
                readme.push_str(&format!("{id}_{}.wav  generated: \"{text}\"\n", i + 1));
            }
            line_results.push(json!({
                "text": text, "audio_s": audio_s, "ttfa_s": ttfa, "wall_s": wall,
                "rtf": rtf, "cpu_s": cpu, "cores_busy": cores, "others_busy_cpus": others_busy,
            }));
        }
        npc_results.push(json!({
            "id": id, "speaker": speaker, "role": role,
            "reference_s": ref_secs, "reference_lines": r.parts, "reference_prep_s": ref_prep_s,
            "embedding_s": embed_s, "embedding_cpu_s": embed_cpu_s,
            "probe_cold_s": cold.wall, "probe_cached_s": [warm.wall, warm2.wall],
            "lines": line_results,
        }));
    }

    let mem_end = procstat::mem();
    let all: Vec<&serde_json::Value> =
        npc_results.iter().flat_map(|n| n["lines"].as_array().into_iter().flatten()).collect();
    let sum = |k: &str| all.iter().map(|l| l[k].as_f64().unwrap_or(0.0)).sum::<f64>();
    let ttfas: Vec<f64> = all.iter().map(|l| l["ttfa_s"].as_f64().unwrap_or(0.0)).collect();
    let summary = json!({
        "model": MODEL_ID,
        "threads": a.threads,
        "priority": prio,
        "cpu_s_per_audio_s": sum("cpu_s") / sum("audio_s").max(1e-6),
        "others_busy_cpus_mean": sum("others_busy_cpus") / all.len().max(1) as f64,
        "logical_cpus": ncpu,
        "model_mb_on_disk": mb(model_bytes),
        "encoder_mb": mb(encoder_bytes),
        "load_s": load_s,
        "ws_before_load_mb": mb(mem0.working_set),
        "ws_after_load_mb": mb(mem_loaded.working_set),
        "private_after_load_mb": mb(mem_loaded.private),
        "ws_end_mb": mb(mem_end.working_set),
        "peak_ws_mb": mb(mem_end.peak_working_set),
        "peak_private_mb": mb(mem_end.peak_private),
        "lines": all.len(),
        "audio_s_total": sum("audio_s"),
        "wall_s_total": sum("wall_s"),
        "rtf_overall": sum("wall_s") / sum("audio_s").max(1e-6),
        "cores_busy_overall": sum("cpu_s") / sum("wall_s").max(1e-6),
        "ttfa_min_s": ttfas.iter().cloned().fold(f64::INFINITY, f64::min),
        "ttfa_mean_s": ttfas.iter().sum::<f64>() / ttfas.len().max(1) as f64,
        "ttfa_max_s": ttfas.iter().cloned().fold(0.0, f64::max),
        "npcs": npc_results,
    });
    eprintln!(
        "SUMMARY threads={} {prio}: RTF {:.2}, {:.2} CPU-s/audio-s, others busy {:.1} CPUs, TTFA mean {:.0} ms (min {:.0}, max {:.0}), CPU {:.0}% of one core ({:.1}% of {ncpu} logical), peak WS {:.0} MB, peak private {:.0} MB",
        a.threads,
        summary["rtf_overall"].as_f64().unwrap_or(0.0),
        summary["cpu_s_per_audio_s"].as_f64().unwrap_or(0.0),
        summary["others_busy_cpus_mean"].as_f64().unwrap_or(0.0),
        summary["ttfa_mean_s"].as_f64().unwrap_or(0.0) * 1e3,
        summary["ttfa_min_s"].as_f64().unwrap_or(0.0) * 1e3,
        summary["ttfa_max_s"].as_f64().unwrap_or(0.0) * 1e3,
        summary["cores_busy_overall"].as_f64().unwrap_or(0.0) * 100.0,
        summary["cores_busy_overall"].as_f64().unwrap_or(0.0) * 100.0 / ncpu as f64,
        mb(mem_end.peak_working_set),
        mb(mem_end.peak_private),
    );

    let results = a.results.clone().unwrap_or_else(|| work.join(format!("results_t{}_{prio}.json", a.threads)));
    std::fs::write(&results, serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if a.write_wavs {
        let head = format!(
            "OpenHL client-side NPC voice cloning prototype (dev test, not for distribution).\n\
             Model: Kyutai Pocket TTS ({MODEL_ID}) via sherpa-onnx 1.13.8, CPU only, {} thread(s), below-normal priority, seed {}.\n\
             Each NPC is cloned zero-shot from the <npc>_ref.wav clip, which is built from that NPC's own\n\
             dialogue lines in the local Hogwarts Legacy install. The generated lines are new text, not game lines.\n\
             Output: 24 kHz mono 16-bit. Reference: the source clips' own rate.\n",
            a.threads, a.seed
        );
        std::fs::write(a.out.join("README.txt"), head + &readme).map_err(|e| e.to_string())?;
    }
    eprintln!("results: {}", results.display());
    Ok(())
}
