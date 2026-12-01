//! `openhl-convo-test`: dev-only bench of a fully client-side NPC conversation turn
//! (docs/research/client-side-tts.md, "Prototype results" â†’ "Full offline pipeline").
//!
//! player speech (a WAV, never the mic) â†’ streaming Zipformer ASR (sherpa-onnx, paced at real
//! time) â†’ local LLM reply (Qwen2.5 Instruct GGUF via candle, streamed) â†’ the first complete
//! sentence goes straight to Pocket TTS (the NPC's zero-shot clone) while the LLM keeps going.
//! Everything is in-process and CPU-only.
//!
//! The LLM's thread count is candle's global rayon pool, sized from `RAYON_NUM_THREADS` /
//! `CANDLE_NUM_THREADS` at first use, so the bench script launches one process per thread count
//! with both set; this binary refuses to run if they disagree with `--threads`.
//!
//! ```text
//! openhl-convo-test --threads N --llm 0.5b|1.5b|3b [--write-wavs] [--seed N]
//! ```

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor};
use candle_transformers::generation::LogitsProcessor;
use ttslab::qwen2::ModelWeights;
use serde_json::json;
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig, OfflineTtsPocketModelConfig,
    OnlineModelConfig, OnlineRecognizer, OnlineRecognizerConfig, OnlineTransducerModelConfig,
};
use ttslab::procstat;
use ttslab::voice::{self, BundledWav, InstallClips, VoiceSource};

const POCKET: &str = "sherpa-onnx-pocket-tts-int8-2026-01-26";
const ZIPFORMER: &str = "sherpa-onnx-streaming-zipformer-en-20M-2023-02-17";
const ZIPFORMER_0626: &str = "sherpa-onnx-streaming-zipformer-en-2023-06-26";

struct Npc {
    id: &'static str,
    speaker: &'static str,
    name: &'static str,
    role: &'static str,
    location: &'static str,
    questions: [&'static str; 2],
}

const NPCS: &[Npc] = &[
    Npc {
        id: "fig",
        speaker: "eleazarfig",
        name: "Professor Eleazar Fig",
        role: "Magical Theory professor and the player's mentor",
        location: "his classroom in the castle",
        questions: [
            "Professor, what do you know about the old map in the library?",
            "Do you think I'm ready for the next trial?",
        ],
    },
    Npc {
        id: "student",
        speaker: "t3studentravenclawfemale1",
        name: "a fifth-year Ravenclaw student",
        role: "student, bookish and a little impatient",
        location: "the castle library",
        questions: [
            "Hey, have you seen my Herbology textbook anywhere?",
            "What's the best way to get into the kitchens?",
        ],
    },
    Npc {
        id: "villager",
        speaker: "t3townspersonmale1",
        name: "a Hogsmeade villager",
        role: "friendly local who runs a market stall",
        location: "the high street of Hogsmeade village",
        questions: [
            "Good afternoon! What's worth buying in the village today?",
            "Is the road out of the village safe this time of year?",
        ],
    },
];

fn system_prompt(n: &Npc) -> String {
    format!(
        "You are {}, {}, in {}, in a magical school setting in 1890s Scotland. \
         Stay in character and speak naturally to the student in front of you. \
         Reply in 1-2 short sentences, spoken aloud. No stage directions, no emoji, no lists.",
        n.name, n.role, n.location
    )
}

fn lad() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn mb(b: u64) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

fn file_mb(p: &Path) -> f64 {
    mb(std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
}

fn s(p: &Path) -> Option<String> {
    Some(p.to_string_lossy().into_owned())
}

fn vo_dirs(work: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(lad().join("OpenHL").join("cache")) {
        for e in rd.flatten() {
            if e.path().join("vo").join("vo_index.json").is_file() {
                v.push(e.path().join("vo"));
            }
        }
    }
    v.push(work.join("hlvo"));
    v
}

/// A cloned voice's 24 kHz reference clip.
fn reference(id: &str, speaker: &str, work: &Path) -> Result<(Vec<f32>, u32), String> {
    let src = InstallClips { id: id.into(), speaker: speaker.into(), vo_dirs: vo_dirs(work), target_secs: 9.0 };
    let r = src.reference()?;
    Ok(voice::decimate_to(&r.samples, r.sample_rate, 24000))
}

fn tts_cfg(reference: &(Vec<f32>, u32), seed: i64) -> GenerationConfig {
    let mut extra = HashMap::new();
    extra.insert("seed".to_string(), json!(seed));
    GenerationConfig {
        reference_audio: Some(reference.0.clone()),
        reference_sample_rate: reference.1 as i32,
        extra: Some(extra),
        ..Default::default()
    }
}

/// End of a sentence the TTS can start on: terminal punctuation (optionally closed by a quote),
/// and long enough not to be "Ah." on its own.
fn sentence_end(text: &str) -> bool {
    let t = text.trim_end().trim_end_matches(['"', '\'', '\u{201d}']);
    t.len() >= 12 && (t.ends_with('.') || t.ends_with('!') || t.ends_with('?')) && !t.ends_with("Mr.") && !t.ends_with("Mrs.")
}

struct Llm {
    model: ModelWeights,
    tok: tokenizers::Tokenizer,
    eos: Vec<u32>,
    dev: Device,
}

impl Llm {
    fn load(gguf: &Path, tokenizer: &Path) -> Result<Self, String> {
        let mut f = File::open(gguf).map_err(|e| format!("{}: {e}", gguf.display()))?;
        let ct = gguf_file::Content::read(&mut f).map_err(|e| e.to_string())?;
        let dev = Device::Cpu;
        let model = ModelWeights::from_gguf(ct, &mut f, &dev).map_err(|e| e.to_string())?;
        let tok = tokenizers::Tokenizer::from_file(tokenizer).map_err(|e| e.to_string())?;
        let eos = ["<|im_end|>", "<|endoftext|>"].iter().filter_map(|t| tok.token_to_id(t)).collect();
        Ok(Self { model, tok, eos, dev })
    }
}

struct TtsJob {
    text: String,
    t_queued: Instant,
}

struct TtsOut {
    samples: Vec<f32>,
    first_audio: Option<Instant>,
    t_queued: Instant,
    t_done: Instant,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("openhl-convo-test: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut threads = 2usize;
    let mut llm_size = "1.5b".to_string();
    let mut write_wavs = false;
    let mut asr_only = false;
    let mut asr_fp32 = false;
    let mut asr_beam = false;
    let mut asr_model = "0626".to_string();
    let mut seed = 42u64;
    let mut below = true;
    let mut repeat = 1usize;
    let mut it = std::env::args().skip(1);
    while let Some(f) = it.next() {
        let mut val = || it.next().ok_or(format!("{f} needs a value"));
        match f.as_str() {
            "--threads" => threads = val()?.parse().map_err(|e| format!("--threads: {e}"))?,
            "--llm" => llm_size = val()?,
            "--write-wavs" => write_wavs = true,
            "--asr-only" => asr_only = true,
            "--asr-fp32" => asr_fp32 = true,
            "--asr-beam" => asr_beam = true,
            "--asr-model" => asr_model = val()?,
            "--seed" => seed = val()?.parse().map_err(|e| format!("--seed: {e}"))?,
            "--priority" => below = val()? != "normal",
            "--repeat" => repeat = val()?.parse().map_err(|e| format!("--repeat: {e}"))?,
            other => return Err(format!("unknown flag {other}")),
        }
    }
    let candle_threads = candle_core::utils::get_num_threads();
    if candle_threads != threads || std::env::var("CANDLE_NUM_THREADS").ok() != Some(threads.to_string()) {
        return Err(format!(
            "set RAYON_NUM_THREADS={threads} and CANDLE_NUM_THREADS={threads} for this process (candle sees {candle_threads})"
        ));
    }
    procstat::set_priority(below);
    let prio = if below { "below_normal" } else { "normal" };
    let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let scratch = lad().join("OpenHL").join("scratch").join("tts");
    let work = scratch.join("_work");
    let models = work.join("models");
    let convo = scratch.join("convo");
    std::fs::create_dir_all(&convo).map_err(|e| e.to_string())?;
    eprintln!("threads={threads} llm=qwen2.5-{llm_size} {prio} logical_cpus={ncpu}");

    // ---- load ----
    let mem0 = procstat::mem();
    let t = Instant::now();
    let (zf, stem) = match asr_model.as_str() {
        "20m" => (models.join(ZIPFORMER), "epoch-99-avg-1"),
        "0626" => (models.join(ZIPFORMER_0626), "epoch-99-avg-1-chunk-16-left-128"),
        m => return Err(format!("--asr-model 20m|0626, got {m}")),
    };
    let asr_q = if asr_fp32 { "" } else { ".int8" };
    let enc = zf.join(format!("encoder-{stem}{asr_q}.onnx"));
    let dec = zf.join(format!("decoder-{stem}.onnx"));
    let joi = zf.join(format!("joiner-{stem}{asr_q}.onnx"));
    let asr = OnlineRecognizer::create(&OnlineRecognizerConfig {
        model_config: OnlineModelConfig {
            transducer: OnlineTransducerModelConfig { encoder: s(&enc), decoder: s(&dec), joiner: s(&joi) },
            tokens: s(&zf.join("tokens.txt")),
            num_threads: threads as i32,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        decoding_method: Some(if asr_beam { "modified_beam_search" } else { "greedy_search" }.into()),
        max_active_paths: 4,
        ..Default::default()
    })
    .ok_or("ASR failed to load")?;
    let asr_load = t.elapsed().as_secs_f64();
    let mem_asr = procstat::mem();
    let asr_mb = file_mb(&enc) + file_mb(&dec) + file_mb(&joi) + file_mb(&zf.join("tokens.txt"));

    let t = Instant::now();
    let gguf = models.join("llm").join(format!("qwen2.5-{llm_size}-instruct-q4_k_m.gguf"));
    let tok_path = models.join("llm").join("tokenizer.json");
    let mut llm = Llm::load(&gguf, &tok_path)?;
    let llm_load = t.elapsed().as_secs_f64();
    let mem_llm = procstat::mem();
    let llm_mb = file_mb(&gguf) + file_mb(&tok_path);

    let t = Instant::now();
    let pk = models.join(POCKET);
    let tts = Arc::new(
        OfflineTts::create(&OfflineTtsConfig {
            model: OfflineTtsModelConfig {
                pocket: OfflineTtsPocketModelConfig {
                    lm_flow: s(&pk.join("lm_flow.int8.onnx")),
                    lm_main: s(&pk.join("lm_main.int8.onnx")),
                    encoder: s(&pk.join("encoder.onnx")),
                    decoder: s(&pk.join("decoder.int8.onnx")),
                    text_conditioner: s(&pk.join("text_conditioner.onnx")),
                    vocab_json: s(&pk.join("vocab.json")),
                    token_scores_json: s(&pk.join("token_scores.json")),
                    voice_embedding_cache_capacity: 16,
                },
                num_threads: threads as i32,
                provider: Some("cpu".into()),
                ..Default::default()
            },
            max_num_sentences: 1,
            silence_scale: 0.2,
            ..Default::default()
        })
        .ok_or("TTS failed to load")?,
    );
    let tts_load = t.elapsed().as_secs_f64();
    let mem_tts = procstat::mem();
    let tts_mb = ["lm_flow.int8.onnx", "lm_main.int8.onnx", "encoder.onnx", "decoder.int8.onnx", "text_conditioner.onnx", "vocab.json", "token_scores.json"]
        .iter()
        .map(|f| file_mb(&pk.join(f)))
        .sum::<f64>();
    eprintln!(
        "loaded: ASR {asr_mb:.0} MB in {asr_load:.2} s, LLM {llm_mb:.0} MB in {llm_load:.2} s, TTS {tts_mb:.0} MB in {tts_load:.2} s; WS {:.0} MB",
        mb(mem_tts.working_set)
    );

    // ---- the player's questions: Pocket TTS with the player's own voice, generated once ----
    // The "player" is Pocket TTS's own sample voice (the BundledWav source: no HL audio).
    let bria = BundledWav { id: "player".into(), path: pk.join("test_wavs").join("bria.wav") }.reference()?;
    let player_ref = (bria.samples[..(bria.sample_rate as usize * 9).min(bria.samples.len())].to_vec(), bria.sample_rate);
    let mut q_audio: Vec<Vec<Vec<f32>>> = Vec::new();
    for n in NPCS {
        let mut v = Vec::new();
        for (k, q) in n.questions.iter().enumerate() {
            let p = convo.join(format!("{}_{}_question.wav", n.id, k + 1));
            if !p.is_file() {
                let a = tts.generate_with_config::<fn(&[f32], f32) -> bool>(q, &tts_cfg(&player_ref, seed as i64), None).ok_or("TTS failed")?;
                voice::write_wav(&p, a.samples(), 24000)?;
            }
            // The capture path delivers 16 kHz mono to the transcriber (M9 §10).
            let (a, r) = voice::read_wav_mono(&p)?;
            v.push(voice::resample(&a, r, 16000));
        }
        q_audio.push(v);
    }

    if asr_only {
        for f in ["0.wav", "1.wav"] {
            let (a, r) = voice::read_wav_mono(&zf.join("test_wavs").join(f))?;
            let st = asr.create_stream();
            st.accept_waveform(r as i32, &a);
            st.accept_waveform(r as i32, &vec![0.0; r as usize * 6 / 10]);
            st.input_finished();
            while asr.is_ready(&st) {
                asr.decode(&st);
            }
            eprintln!("[model test {f}] {:?}", asr.get_result(&st));
        }
        for (n, qa) in NPCS.iter().zip(&q_audio) {
            for (qi, a) in qa.iter().enumerate() {
                let st = asr.create_stream();
                st.accept_waveform(16000, &vec![0.0; 16000 * 3 / 10]);
                st.accept_waveform(16000, a);
                st.accept_waveform(16000, &vec![0.0; 16000 * 6 / 10]);
                st.input_finished();
                while asr.is_ready(&st) {
                    asr.decode(&st);
                }
                let r = asr.get_result(&st).map(|r| r.text).unwrap_or_default();
                eprintln!("[{}#{}] \"{}\" -> \"{}\"", n.id, qi + 1, n.questions[qi], r.trim());
            }
        }
        return Ok(());
    }

    // Warm every stage once (first-inference allocations), not timed.
    {
        let st = asr.create_stream();
        st.accept_waveform(16000, &q_audio[0][0]);
        st.input_finished();
        while asr.is_ready(&st) {
            asr.decode(&st);
        }
        let ids = llm.tok.encode("Hello", false).map_err(|e| e.to_string())?.get_ids().to_vec();
        let x = Tensor::new(ids.as_slice(), &llm.dev).and_then(|t| t.unsqueeze(0)).map_err(|e| e.to_string())?;
        llm.model.forward(&x, 0).map_err(|e| e.to_string())?;
        llm.model.clear_kv_cache();
    }

    // TTS worker: the NPC's sentences, in order, as the LLM finishes them.
    let (job_tx, job_rx) = mpsc::channel::<(TtsJob, GenerationConfig)>();
    let (out_tx, out_rx) = mpsc::channel::<TtsOut>();
    let tts_w = tts.clone();
    let worker = std::thread::spawn(move || {
        for (job, cfg) in job_rx {
            let first: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
            let f2 = first.clone();
            let a = tts_w.generate_with_config(
                &job.text,
                &cfg,
                Some(move |s: &[f32], _p: f32| {
                    let mut g = f2.lock().unwrap();
                    if g.is_none() && !s.is_empty() {
                        *g = Some(Instant::now());
                    }
                    true
                }),
            );
            let samples = a.map(|a| a.samples().to_vec()).unwrap_or_default();
            let first_audio = *first.lock().unwrap();
            let _ = out_tx.send(TtsOut { samples, first_audio, t_queued: job.t_queued, t_done: Instant::now() });
        }
    });

    let mut turns = Vec::new();
    let mut readme = String::new();
    let mut prefix_stats = Vec::new();
    // `--repeat N`: run the whole set N times (keeps the pipeline busy while the game is measured).
    for (ni, n) in NPCS.iter().enumerate().cycle().take(NPCS.len() * repeat) {
        let npc_ref = reference(n.id, n.speaker, &work)?;
        // Embedding precomputed when the NPC comes into range (cached by the engine afterwards).
        let _ = tts.generate_with_config::<fn(&[f32], f32) -> bool>("Hm.", &tts_cfg(&npc_ref, seed as i64), None);
        // Same idea for the LLM: prefill the NPC's system prompt once and keep its KV cache.
        let t_pf = Instant::now();
        let sys = format!("<|im_start|>system\n{}<|im_end|>\n", system_prompt(n));
        let sys_ids = llm.tok.encode(sys, false).map_err(|e| e.to_string())?.get_ids().to_vec();
        llm.model.clear_kv_cache();
        let x = Tensor::new(sys_ids.as_slice(), &llm.dev).and_then(|t| t.unsqueeze(0)).map_err(|e| e.to_string())?;
        llm.model.forward(&x, 0).map_err(|e| e.to_string())?;
        let prefix = llm.model.kv_snapshot();
        let prefix_len = sys_ids.len();
        let prefix_ms = t_pf.elapsed().as_secs_f64() * 1e3;
        eprintln!("[{}] system prompt prefill: {prefix_len} tokens in {prefix_ms:.0} ms ({:.1} tok/s, once per NPC)", n.id, prefix_len as f64 / (prefix_ms / 1e3));
        prefix_stats.push(json!({"npc": n.id, "tokens": prefix_len, "ms": prefix_ms}));
        for (qi, q) in n.questions.iter().enumerate() {
            let audio = &q_audio[ni][qi];
            let cpu0 = procstat::cpu_secs();
            let (idle0, tot0) = procstat::system_times();

            // ---- ASR, streamed at real time (100 ms chunks) ----
            let st = asr.create_stream();
            // VAD/PTT pre-roll: real capture always has a little audio before the first word,
            // and the streaming model drops the first word without it. Not timed (precedes speech).
            st.accept_waveform(16000, &vec![0.0; 16000 * 3 / 10]);
            let chunk = 1600;
            let t_start = Instant::now();
            let mut asr_busy = 0.0f64;
            for (c, piece) in audio.chunks(chunk).enumerate() {
                let due = t_start + Duration::from_secs_f64((c * chunk + piece.len()) as f64 / 16000.0);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
                let tb = Instant::now();
                st.accept_waveform(16000, piece);
                while asr.is_ready(&st) {
                    asr.decode(&st);
                }
                asr_busy += tb.elapsed().as_secs_f64();
            }
            // End of the player's speech (PTT release / VAD end): everything from here is latency.
            let t_eos = Instant::now();
            st.accept_waveform(16000, &vec![0.0; 16000 * 6 / 10]); // model right-context padding
            st.input_finished();
            while asr.is_ready(&st) {
                asr.decode(&st);
            }
            let heard = asr.get_result(&st).map(|r| r.text).unwrap_or_default();
            let heard = heard.trim().to_lowercase();
            let t_asr = Instant::now();

            // ---- LLM, streamed; sentences go to the TTS worker as soon as they close ----
            // Only the player's turn is prefilled here; the NPC's system prompt is already in
            // the KV cache (prefilled when the NPC came into range, see above).
            let turn = format!("<|im_start|>user\n{heard}<|im_end|>\n<|im_start|>assistant\n");
            let ids = llm.tok.encode(turn, false).map_err(|e| e.to_string())?.get_ids().to_vec();
            llm.model.kv_restore(&prefix);
            let mut lp = LogitsProcessor::new(seed + (ni * 10 + qi) as u64, Some(0.7), Some(0.9));
            let x = Tensor::new(ids.as_slice(), &llm.dev).and_then(|t| t.unsqueeze(0)).map_err(|e| e.to_string())?;
            let logits = llm.model.forward(&x, prefix_len).map_err(|e| e.to_string())?;
            let mut next = lp.sample(&logits.squeeze(0).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let t_prefill = Instant::now();
            let mut toks: Vec<u32> = Vec::new();
            let mut sent_upto = 0usize; // chars of `text` already sent to TTS
            let mut text = String::new();
            let mut sentences = Vec::new();
            let mut t_first_sentence: Option<Instant> = None;
            let max_new = 80;
            let cfg = tts_cfg(&npc_ref, seed as i64);
            loop {
                if llm.eos.contains(&next) || toks.len() >= max_new {
                    break;
                }
                toks.push(next);
                text = llm.tok.decode(&toks, true).map_err(|e| e.to_string())?;
                let pending = text.get(sent_upto..).unwrap_or("");
                if sentence_end(pending) {
                    let sentence = pending.trim().to_string();
                    t_first_sentence.get_or_insert_with(Instant::now);
                    job_tx.send((TtsJob { text: sentence.clone(), t_queued: Instant::now() }, cfg.clone())).map_err(|e| e.to_string())?;
                    sentences.push(sentence);
                    sent_upto = text.len();
                    // The prompt asks for 1-2 sentences; small models don't always listen.
                    if sentences.len() >= 2 {
                        break;
                    }
                }
                let x = Tensor::new(&[next], &llm.dev).and_then(|t| t.unsqueeze(0)).map_err(|e| e.to_string())?;
                let logits = llm.model.forward(&x, prefix_len + ids.len() + toks.len() - 1).map_err(|e| e.to_string())?;
                next = lp.sample(&logits.squeeze(0).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            }
            let t_llm_done = Instant::now();
            let rest = text.get(sent_upto..).unwrap_or("").trim().to_string();
            if !rest.is_empty() {
                t_first_sentence.get_or_insert_with(Instant::now);
                job_tx.send((TtsJob { text: rest.clone(), t_queued: Instant::now() }, cfg.clone())).map_err(|e| e.to_string())?;
                sentences.push(rest);
            }
            let mut reply_audio = Vec::new();
            let mut first_audio: Option<Instant> = None;
            let mut tts_done = t_llm_done;
            let mut tts_first_ms = Vec::new();
            for _ in 0..sentences.len() {
                let o = out_rx.recv().map_err(|e| e.to_string())?;
                if first_audio.is_none() {
                    first_audio = o.first_audio;
                    if let Some(fa) = o.first_audio {
                        tts_first_ms.push((fa - o.t_queued).as_secs_f64() * 1e3);
                    }
                }
                tts_done = o.t_done;
                reply_audio.extend_from_slice(&o.samples);
            }
            let cpu = procstat::cpu_secs() - cpu0;
            let (idle1, tot1) = procstat::system_times();
            let wall = (tts_done - t_start).as_secs_f64();
            let others = (((tot1 - tot0) - (idle1 - idle0)) - cpu).max(0.0) / wall.max(1e-6);
            let fa = first_audio.unwrap_or(tts_done);
            let ms = |a: Instant, b: Instant| (b.saturating_duration_since(a)).as_secs_f64() * 1e3;
            let decode_s = (t_llm_done - t_prefill).as_secs_f64();
            let tok_s = toks.len().saturating_sub(1) as f64 / decode_s.max(1e-6);
            let q_s = audio.len() as f64 / 16000.0;
            let r_s = reply_audio.len() as f64 / 24000.0;
            eprintln!(
                "[{}#{}] heard \"{heard}\" | E2E first audio {:.0} ms (ASR final {:.0}, prefill {} tok {:.0}, to 1st sentence {:.0}, TTS 1st audio {:.0}) | {} tok @ {tok_s:.1} tok/s | reply {r_s:.1} s audio, done {:.0} ms after EOS | CPU {:.0}% of one core, others {others:.1} CPUs\n    NPC: {}",
                n.id,
                qi + 1,
                ms(t_eos, fa),
                ms(t_eos, t_asr),
                ids.len(),
                ms(t_asr, t_prefill),
                ms(t_prefill, t_first_sentence.unwrap_or(t_llm_done)),
                tts_first_ms.first().copied().unwrap_or(0.0),
                toks.len(),
                ms(t_eos, tts_done),
                cpu / wall * 100.0,
                text.trim()
            );
            if write_wavs {
                voice::write_wav(&convo.join(format!("{}_{}_npc_reply_{llm_size}.wav", n.id, qi + 1)), &reply_audio, 24000)?;
                readme.push_str(&format!(
                    "{id}_{q}_question.wav  (player: Pocket TTS sample voice 'bria'): \"{qt}\"\n    ASR heard: \"{heard}\"\n{id}_{q}_npc_reply_{llm_size}.wav  ({name}, Qwen2.5-{llm_size} + Pocket TTS clone of '{spk}'): \"{reply}\"\n\n",
                    id = n.id,
                    q = qi + 1,
                    qt = q,
                    name = n.name,
                    spk = n.speaker,
                    reply = text.trim()
                ));
            }
            turns.push(json!({
                "npc": n.id, "q": qi + 1, "question": q, "question_s": q_s, "heard": heard,
                "asr_busy_s": asr_busy, "asr_final_ms": ms(t_eos, t_asr),
                "prompt_tokens": ids.len(), "prefill_ms": ms(t_asr, t_prefill),
                "first_sentence_ms": ms(t_prefill, t_first_sentence.unwrap_or(t_llm_done)),
                "tts_first_audio_ms": tts_first_ms.first().copied(),
                "e2e_first_audio_ms": ms(t_eos, fa),
                "reply_done_after_eos_ms": ms(t_eos, tts_done),
                "gen_tokens": toks.len(), "tok_s": tok_s, "reply": text.trim(), "sentences": sentences,
                "reply_audio_s": r_s, "cpu_s": cpu, "wall_s": wall, "cores_busy": cpu / wall.max(1e-6),
                "others_busy_cpus": others,
            }));
        }
    }
    drop(job_tx);
    let _ = worker.join();

    let mem_end = procstat::mem();
    let col = |k: &str| turns.iter().filter_map(|t| t[k].as_f64()).collect::<Vec<f64>>();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let maxf = |v: &[f64]| v.iter().cloned().fold(0.0, f64::max);
    let e2e = col("e2e_first_audio_ms");
    let summary = json!({
        "threads": threads, "priority": prio, "llm": format!("qwen2.5-{llm_size}-instruct-q4_k_m"), "logical_cpus": ncpu,
        "disk_mb": {"asr": asr_mb, "llm": llm_mb, "tts": tts_mb},
        "load_s": {"asr": asr_load, "llm": llm_load, "tts": tts_load},
        "ws_mb": {"start": mb(mem0.working_set), "after_asr": mb(mem_asr.working_set), "after_llm": mb(mem_llm.working_set), "after_tts": mb(mem_tts.working_set), "peak": mb(mem_end.peak_working_set)},
        "private_mb": {"after_llm": mb(mem_llm.private), "peak": mb(mem_end.peak_private)},
        "e2e_first_audio_ms_mean": mean(&e2e), "e2e_first_audio_ms_max": maxf(&e2e),
        "asr_final_ms_mean": mean(&col("asr_final_ms")),
        "asr_rtf": col("asr_busy_s").iter().sum::<f64>() / col("question_s").iter().sum::<f64>().max(1e-6),
        "prefill_ms_mean": mean(&col("prefill_ms")),
        "first_sentence_ms_mean": mean(&col("first_sentence_ms")),
        "tts_first_audio_ms_mean": mean(&col("tts_first_audio_ms")),
        "tok_s_mean": mean(&col("tok_s")),
        "reply_done_after_eos_ms_mean": mean(&col("reply_done_after_eos_ms")),
        "cores_busy_mean": mean(&col("cores_busy")),
        "others_busy_cpus_mean": mean(&col("others_busy_cpus")),
        "system_prefill": prefix_stats,
        "turns": turns,
    });
    eprintln!(
        "SUMMARY threads={threads} llm={llm_size}: E2E first audio mean {:.0} ms (max {:.0}) = ASR {:.0} + prefill {:.0} + 1st sentence {:.0} + TTS {:.0}; {:.1} tok/s; CPU {:.0}% of one core; peak WS {:.0} MB; disk ASR {asr_mb:.0} + LLM {llm_mb:.0} + TTS {tts_mb:.0} MB; others busy {:.1} CPUs",
        mean(&e2e),
        maxf(&e2e),
        summary["asr_final_ms_mean"].as_f64().unwrap_or(0.0),
        summary["prefill_ms_mean"].as_f64().unwrap_or(0.0),
        summary["first_sentence_ms_mean"].as_f64().unwrap_or(0.0),
        summary["tts_first_audio_ms_mean"].as_f64().unwrap_or(0.0),
        summary["tok_s_mean"].as_f64().unwrap_or(0.0),
        summary["cores_busy_mean"].as_f64().unwrap_or(0.0) * 100.0,
        mb(mem_end.peak_working_set),
        summary["others_busy_cpus_mean"].as_f64().unwrap_or(0.0),
    );
    let p = work.join(format!("convo_t{threads}_{llm_size}_{prio}.json"));
    std::fs::write(&p, serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    if write_wavs {
        std::fs::write(convo.join(format!("README_{llm_size}.txt")), readme).map_err(|e| e.to_string())?;
    }
    eprintln!("results: {}", p.display());
    Ok(())
}
