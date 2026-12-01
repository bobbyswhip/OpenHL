//! `openhl-tts-eval`: objective check of `openhl-tts-test --write-wavs` output (dev only).
//!
//! - Speaker similarity: cosine between WeSpeaker ResNet34 (VoxCeleb) embeddings of each
//!   generated line and each NPC's reference clip, next to the same score for held-out *real*
//!   lines of that NPC (the ceiling) — "does the clone sound like this NPC and not the others?"
//! - Intelligibility: NVIDIA Parakeet-TDT 0.6B v2 (int8) transcribes each generated line;
//!   word error rate against the text we asked for.
//! - Word timings: the same recogniser's token timestamps, merged into words, and its CPU cost
//!   per audio second (the "align after synthesis" lip-sync option).
//!
//! ```text
//! openhl-tts-eval [--out DIR] [--results FILE] [--threads N]
//! ```

use std::path::PathBuf;
use std::time::Instant;

use serde_json::{Value, json};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig, OnlineModelConfig, OnlineRecognizer,
    OnlineRecognizerConfig, OnlineTransducerModelConfig, SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig,
};
use ttslab::{procstat, voice};

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    d / (na * nb).max(1e-9)
}

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .replace(['-', '—'], " ")
        .split_whitespace()
        .map(|w| w.chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect::<String>())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Word-level Levenshtein distance / reference length.
fn wer(reference: &str, hyp: &str) -> (f64, usize, usize) {
    let r = words(reference);
    let h = words(hyp);
    let mut prev: Vec<usize> = (0..=h.len()).collect();
    for (i, rw) in r.iter().enumerate() {
        let mut cur = vec![i + 1; h.len() + 1];
        for (j, hw) in h.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(rw != hw)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    let e = prev[h.len()];
    (e as f64 / r.len().max(1) as f64, e, r.len())
}

/// Tokens → (word, start s): a token starting with a space (SentencePiece '▁') opens a word.
fn to_words(tokens: &[String], ts: &[f32]) -> Vec<(String, f32)> {
    let mut wt: Vec<(String, f32)> = Vec::new();
    for (tok, t) in tokens.iter().zip(ts) {
        if tok.trim().is_empty() {
            continue;
        }
        if tok.starts_with(' ') || tok.starts_with('\u{2581}') || wt.is_empty() {
            wt.push((tok.trim_start_matches([' ', '\u{2581}']).to_string(), *t));
        } else if let Some(last) = wt.last_mut() {
            last.0.push_str(tok);
        }
    }
    wt
}

fn norm(w: &str) -> String {
    w.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn main() {
    if let Err(e) = run() {
        eprintln!("openhl-tts-eval: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let lad = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let mut out = lad.join("OpenHL").join("scratch").join("tts");
    let mut results: Option<PathBuf> = None;
    let mut threads = 2;
    let mut transcribe: Vec<PathBuf> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(f) = it.next() {
        let mut val = || it.next().ok_or(format!("{f} needs a value"));
        match f.as_str() {
            "--out" => out = val()?.into(),
            "--results" => results = Some(val()?.into()),
            "--threads" => threads = val()?.parse().map_err(|e| format!("--threads: {e}"))?,
            "--transcribe" => transcribe.push(val()?.into()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    procstat::set_priority(true);
    let work = out.join("_work");
    let models = work.join("models");
    let results = results.unwrap_or_else(|| work.join("results_t1_below_normal.json"));
    let res: Value = serde_json::from_str(&std::fs::read_to_string(&results).map_err(|e| format!("{}: {e}", results.display()))?)
        .map_err(|e| e.to_string())?;
    let npcs = res["npcs"].as_array().ok_or("results: no npcs")?;

    let spk = SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
        model: Some(models.join("wespeaker_en_voxceleb_resnet34_LM.onnx").to_string_lossy().into_owned()),
        num_threads: threads,
        debug: false,
        provider: Some("cpu".into()),
    })
    .ok_or("speaker model failed to load")?;
    let embed = |s: &[f32], rate: u32| -> Result<Vec<f32>, String> {
        let st = spk.create_stream().ok_or("stream")?;
        st.accept_waveform(rate as i32, s);
        st.input_finished();
        if !spk.is_ready(&st) {
            return Err("clip too short for a speaker embedding".into());
        }
        spk.compute(&st).ok_or_else(|| "embedding failed".to_string())
    };

    let pk = models.join("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8");
    let mut cfg = OfflineRecognizerConfig::default();
    cfg.model_config.transducer = OfflineTransducerModelConfig {
        encoder: Some(pk.join("encoder.int8.onnx").to_string_lossy().into_owned()),
        decoder: Some(pk.join("decoder.int8.onnx").to_string_lossy().into_owned()),
        joiner: Some(pk.join("joiner.int8.onnx").to_string_lossy().into_owned()),
    };
    cfg.model_config.tokens = Some(pk.join("tokens.txt").to_string_lossy().into_owned());
    cfg.model_config.model_type = Some("nemo_transducer".into());
    cfg.model_config.num_threads = threads;
    cfg.model_config.provider = Some("cpu".into());
    cfg.decoding_method = Some("greedy_search".into());
    let asr = OfflineRecognizer::create(&cfg).ok_or("ASR model failed to load")?;
    if !transcribe.is_empty() {
        for p in &transcribe {
            let (s, r) = voice::read_wav_mono(p)?;
            let st = asr.create_stream();
            st.accept_waveform(r as i32, &s);
            asr.decode(&st);
            let rr = st.get_result().ok_or("no ASR result")?;
            eprintln!("{} -> \"{}\"", p.display(), rr.text.trim());
        }
        return Ok(());
    }

    // Reference embeddings, and held-out real lines (not in the reference) per NPC.
    let vo_dirs: Vec<PathBuf> = {
        let mut v = Vec::new();
        if let Ok(rd) = std::fs::read_dir(lad.join("OpenHL").join("cache")) {
            for e in rd.flatten() {
                if e.path().join("vo").join("vo_index.json").is_file() {
                    v.push(e.path().join("vo"));
                }
            }
        }
        v.push(work.join("hlvo"));
        v
    };
    let mut refs = Vec::new();
    let mut heldout = Vec::new();
    for n in npcs {
        let id = n["id"].as_str().unwrap_or_default();
        let (s, r) = voice::read_wav_mono(&out.join(format!("{id}_ref.wav")))?;
        refs.push(embed(&s, r)?);
        let used: Vec<&str> = n["reference_lines"]
            .as_array()
            .map(|a| a.iter().filter_map(|p| p.as_str()?.split(' ').next()).collect())
            .unwrap_or_default();
        let lines = voice::speaker_lines(n["speaker"].as_str().unwrap_or_default(), &vo_dirs)?;
        let mut h = Vec::new();
        for (line, path) in lines.iter().filter(|(l, _)| !used.contains(&l.as_str())).take(4) {
            let (s, r) = voice::read_ogg_mono(path)?;
            let t = voice::trim_silence(&s, r);
            if let Ok(e) = embed(t, r) {
                h.push((line.clone(), e));
            }
        }
        heldout.push(h);
    }

    let mut rows = Vec::new();
    let (mut asr_cpu, mut asr_audio, mut errs, mut nwords) = (0.0f64, 0.0f64, 0usize, 0usize);
    let mut timing_example = Value::Null;
    let zfd = models.join("sherpa-onnx-streaming-zipformer-en-2023-06-26");
    let stem = "epoch-99-avg-1-chunk-16-left-128";
    let zf = OnlineRecognizer::create(&OnlineRecognizerConfig {
        model_config: OnlineModelConfig {
            transducer: OnlineTransducerModelConfig {
                encoder: Some(zfd.join(format!("encoder-{stem}.int8.onnx")).to_string_lossy().into_owned()),
                decoder: Some(zfd.join(format!("decoder-{stem}.onnx")).to_string_lossy().into_owned()),
                joiner: Some(zfd.join(format!("joiner-{stem}.int8.onnx")).to_string_lossy().into_owned()),
            },
            tokens: Some(zfd.join("tokens.txt").to_string_lossy().into_owned()),
            num_threads: 1,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        decoding_method: Some("greedy_search".into()),
        ..Default::default()
    })
    .ok_or("zipformer failed to load")?;
    let (mut zf_cpu, mut zf_diffs, mut zf_words) = (0.0f64, Vec::<f64>::new(), 0usize);
    for (i, n) in npcs.iter().enumerate() {
        let id = n["id"].as_str().unwrap_or_default();
        let mut own = Vec::new();
        let mut other = Vec::new();
        let mut lines_out = Vec::new();
        for (k, l) in n["lines"].as_array().into_iter().flatten().enumerate() {
            let text = l["text"].as_str().unwrap_or_default();
            let (s, r) = voice::read_wav_mono(&out.join(format!("{id}_{}.wav", k + 1)))?;
            let e = embed(&s, r)?;
            let sims: Vec<f32> = refs.iter().map(|rf| cos(&e, rf)).collect();
            own.push(sims[i]);
            other.extend(sims.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, v)| *v));

            let st = asr.create_stream();
            st.accept_waveform(r as i32, &s);
            let c0 = procstat::cpu_secs();
            let t0 = Instant::now();
            asr.decode(&st);
            let wall = t0.elapsed().as_secs_f64();
            asr_cpu += procstat::cpu_secs() - c0;
            asr_audio += s.len() as f64 / r as f64;
            let rr = st.get_result().ok_or("no ASR result")?;
            let (w, e_, nw) = wer(text, &rr.text);
            errs += e_;
            nwords += nw;
            let wt = to_words(&rr.tokens, rr.timestamps.as_deref().unwrap_or(&[]));
            // Lip-sync timing from the streaming STT model the client would already ship.
            let zst = zf.create_stream();
            let s16 = voice::resample(&s, r, 16000);
            let c0 = procstat::cpu_secs();
            zst.accept_waveform(16000, &s16);
            zst.accept_waveform(16000, &[0.0; 9600]);
            zst.input_finished();
            while zf.is_ready(&zst) {
                zf.decode(&zst);
            }
            zf_cpu += procstat::cpu_secs() - c0;
            let zr = zf.get_result(&zst).ok_or("no zipformer result")?;
            let zw = to_words(&zr.tokens, zr.timestamps.as_deref().unwrap_or(&[]));
            // Mean |start difference| over words both recognisers agree on, in order.
            let mut j0 = 0;
            for (w_, t_) in &zw {
                if let Some(off) = wt[j0..].iter().take(3).position(|(pw, _)| norm(pw) == norm(w_)) {
                    let (_, pt) = &wt[j0 + off];
                    zf_diffs.push((t_ - pt) as f64);
                    j0 += off + 1;
                }
            }
            zf_words += wt.len();
            if timing_example.is_null() {
                timing_example = json!({"file": format!("{id}_{}.wav", k + 1), "parakeet_words": wt, "zipformer_words": zw});
            }
            eprintln!("[{id}_{}] sim own {:.2} | WER {:.0}% | heard: {}", k + 1, sims[i], w * 100.0, rr.text.trim());
            lines_out.push(json!({"text": text, "heard": rr.text.trim(), "wer": w, "sim_own": sims[i], "sims": sims, "asr_wall_s": wall, "zipformer_heard": zr.text}));
        }
        let hsims: Vec<f32> = heldout[i].iter().map(|(_, e)| cos(e, &refs[i])).collect();
        let hother: Vec<f32> = heldout[i]
            .iter()
            .flat_map(|(_, e)| refs.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, rf)| cos(e, rf)).collect::<Vec<_>>())
            .collect();
        let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
        eprintln!(
            "[{id}] generated→own ref {:.2}, generated→other refs {:.2} | real held-out→own ref {:.2}, →other refs {:.2}",
            mean(&own),
            mean(&other),
            mean(&hsims),
            mean(&hother)
        );
        rows.push(json!({
            "id": id, "gen_sim_own": mean(&own), "gen_sim_other": mean(&other),
            "real_sim_own": mean(&hsims), "real_sim_other": mean(&hother),
            "heldout_lines": heldout[i].iter().map(|(l, _)| l.clone()).collect::<Vec<_>>(),
            "lines": lines_out,
        }));
    }
    let med_lag = {
        let mut d = zf_diffs.clone();
        d.sort_by(f64::total_cmp);
        d.get(d.len() / 2).copied().unwrap_or(0.0)
    };
    let p90r = {
        let mut d: Vec<f64> = zf_diffs.iter().map(|x| (x - med_lag).abs()).collect();
        d.sort_by(f64::total_cmp);
        d.get(d.len() * 9 / 10).copied().unwrap_or(0.0)
    };
    let p90 = {
        let mut d: Vec<f64> = zf_diffs.iter().map(|x| x.abs()).collect();
        d.sort_by(f64::total_cmp);
        d.get(d.len() * 9 / 10).copied().unwrap_or(0.0)
    };
    let summary = json!({
        "speaker_model": "wespeaker_en_voxceleb_resnet34_LM",
        "asr_model": "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8",
        "threads": threads,
        "wer_overall": errs as f64 / nwords.max(1) as f64,
        "asr_cpu_s_per_audio_s": asr_cpu / asr_audio.max(1e-6),
        "timing_example": timing_example,
        "zipformer_timing": {
            "cpu_s_per_audio_s_1thread": zf_cpu / asr_audio.max(1e-6),
            "matched_words": zf_diffs.len(), "reference_words": zf_words,
            "mean_abs_start_diff_ms": zf_diffs.iter().map(|d| d.abs()).sum::<f64>() / zf_diffs.len().max(1) as f64 * 1e3,
            "median_lag_ms": med_lag * 1e3,
            "mean_abs_residual_after_lag_ms": zf_diffs.iter().map(|d| (d - med_lag).abs()).sum::<f64>() / zf_diffs.len().max(1) as f64 * 1e3,
            "p90_abs_residual_after_lag_ms": p90r * 1e3,
            "p90_abs_start_diff_ms": p90 * 1e3,
        },
        "npcs": rows,
    });
    eprintln!(
        "SUMMARY: WER {:.1}% ({errs}/{nwords} words), ASR {:.3} CPU-s per audio-s",
        summary["wer_overall"].as_f64().unwrap_or(0.0) * 100.0,
        summary["asr_cpu_s_per_audio_s"].as_f64().unwrap_or(0.0)
    );
    eprintln!("zipformer word timing vs parakeet: {}", summary["zipformer_timing"]);
    eprintln!("word timings ({}): {}", summary["timing_example"]["file"], summary["timing_example"]);
    let p = work.join("eval.json");
    std::fs::write(&p, serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    eprintln!("eval: {}", p.display());
    Ok(())
}
