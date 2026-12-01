//! Swappable voice sources (docs/research/client-side-tts.md §9.1).
//!
//! A [`VoiceSource`] yields one mono reference clip per NPC voice. Today's backend,
//! [`InstallClips`], builds it from the NPC's own dialogue lines in the player's HL install
//! (already converted to Ogg by `hlconv vo`); [`BundledWav`] is the shape of the later,
//! publishable backend (an original voice sample shipped with the client). Everything
//! downstream (reference cache key, embedding, synthesis) is identical for both.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

/// A mono reference clip.
pub struct RefClip {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    /// Human-readable provenance (which lines were used).
    pub parts: Vec<String>,
}

pub trait VoiceSource {
    /// Stable id of the voice (used for cache file names).
    fn id(&self) -> &str;
    fn reference(&self) -> Result<RefClip, String>;
}

/// An original voice sample shipped with the client (16-bit PCM WAV). Not used by the
/// default run (`--bundled <npc>=<wav>` selects it); the swap is a constructor change, not a
/// pipeline change.
pub struct BundledWav {
    pub id: String,
    pub path: PathBuf,
}

impl VoiceSource for BundledWav {
    fn id(&self) -> &str {
        &self.id
    }
    fn reference(&self) -> Result<RefClip, String> {
        let (samples, sample_rate) = read_wav_mono(&self.path)?;
        Ok(RefClip { samples, sample_rate, parts: vec![self.path.display().to_string()] })
    }
}

/// Clips of one HL speaker, picked from `hlconv vo` output dirs (`vo_index.json` + `vo/*.ogg`).
pub struct InstallClips {
    pub id: String,
    pub speaker: String,
    pub vo_dirs: Vec<PathBuf>,
    /// Target total reference length (Pocket TTS uses at most 10 s).
    pub target_secs: f32,
}

struct Candidate {
    line: String,
    samples: Vec<f32>,
    rate: u32,
    snr_db: f32,
}

impl VoiceSource for InstallClips {
    fn id(&self) -> &str {
        &self.id
    }

    fn reference(&self) -> Result<RefClip, String> {
        let lines = speaker_lines(&self.speaker, &self.vo_dirs)?;
        let mut cands = Vec::new();
        for (line, path) in lines {
            let (samples, rate) = read_ogg_mono(&path)?;
            let trimmed = trim_silence(&samples, rate);
            if trimmed.len() < rate as usize {
                continue;
            }
            let snr_db = snr_db(trimmed, rate);
            cands.push(Candidate { line, samples: trimmed.to_vec(), rate, snr_db });
        }
        // Cleanest first: high speech-to-floor ratio means little music/room/noise under it.
        cands.sort_by(|a, b| b.snr_db.total_cmp(&a.snr_db));

        let rate = cands.first().ok_or("no decodable lines")?.rate;
        let gap = vec![0.0f32; rate as usize / 4];
        let mut out = Vec::new();
        let mut parts = Vec::new();
        for c in cands.iter().filter(|c| c.rate == rate) {
            let total = out.len() as f32 / rate as f32;
            if total >= self.target_secs {
                break;
            }
            // Don't overshoot the 10 s the model reads by more than a little.
            if total > 0.0 && total + c.samples.len() as f32 / rate as f32 > self.target_secs + 1.5 {
                continue;
            }
            if !out.is_empty() {
                out.extend_from_slice(&gap);
            }
            out.extend_from_slice(&c.samples);
            parts.push(format!("{} (SNR {:.0} dB, {:.1} s)", c.line, c.snr_db, c.samples.len() as f32 / rate as f32));
        }
        normalize_rms(&mut out, -20.0);
        Ok(RefClip { samples: out, sample_rate: rate, parts })
    }
}

/// A speaker's 2–8 s lines (confident duration matches only) across `hlconv vo` output dirs:
/// line id → ogg path.
pub fn speaker_lines(speaker: &str, vo_dirs: &[PathBuf]) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut lines: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in vo_dirs {
        let Ok(text) = std::fs::read_to_string(dir.join("vo_index.json")) else { continue };
        let idx: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let Some(map) = idx["lines"].as_object() else { continue };
        for (id, l) in map {
            if l["speaker"].as_str() != Some(speaker) {
                continue;
            }
            // Same-speaker bank either way, but skip shaky duration matches.
            if l["audio_match_low_confidence"].as_bool() == Some(true) {
                continue;
            }
            let dur = l["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0;
            if !(2.0..=8.0).contains(&dur) {
                continue;
            }
            if let Some(ogg) = l["ogg"].as_str() {
                lines.entry(id.clone()).or_insert_with(|| dir.join(ogg));
            }
        }
    }
    if lines.is_empty() {
        return Err(format!("no usable lines for speaker {speaker}"));
    }
    Ok(lines)
}

/// Decode an Ogg Vorbis file to mono f32.
pub fn read_ogg_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut r = lewton::inside_ogg::OggStreamReader::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let ch = r.ident_hdr.audio_channels as usize;
    let rate = r.ident_hdr.audio_sample_rate;
    let mut out = Vec::new();
    while let Some(pkt) = r.read_dec_packet_itl().map_err(|e| format!("{}: {e}", path.display()))? {
        for frame in pkt.chunks(ch) {
            out.push(frame.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / ch as f32);
        }
    }
    Ok((out, rate))
}

fn frame_rms(s: &[f32], rate: u32) -> Vec<f32> {
    let n = (rate as usize / 50).max(1); // 20 ms
    s.chunks(n).map(|c| (c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32).sqrt()).collect()
}

/// Drop leading/trailing silence (frames 45 dB under the loudest), keeping 60 ms of context.
pub fn trim_silence(s: &[f32], rate: u32) -> &[f32] {
    let n = (rate as usize / 50).max(1);
    let rms = frame_rms(s, rate);
    let peak = rms.iter().cloned().fold(0.0f32, f32::max);
    let thr = peak * 0.0056; // -45 dB below the loudest frame
    let first = rms.iter().position(|&r| r > thr).unwrap_or(0);
    let last = rms.iter().rposition(|&r| r > thr).unwrap_or(rms.len().saturating_sub(1));
    // Keep 60 ms of context either side.
    let a = first.saturating_sub(3) * n;
    let b = ((last + 4) * n).min(s.len());
    &s[a..b]
}

/// Mean level of speech frames over the 10th-percentile frame level (the floor between words).
fn snr_db(s: &[f32], rate: u32) -> f32 {
    let mut rms = frame_rms(s, rate);
    rms.sort_by(f32::total_cmp);
    let floor = rms[rms.len() / 10].max(1e-6);
    let peak = *rms.last().unwrap_or(&0.0);
    let speech: Vec<f32> = rms.iter().cloned().filter(|&r| r > peak * 0.1).collect();
    let mean = speech.iter().sum::<f32>() / speech.len().max(1) as f32;
    20.0 * (mean / floor).log10()
}

fn normalize_rms(s: &mut [f32], target_db: f32) {
    let rms = (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt();
    if rms <= 0.0 {
        return;
    }
    let mut g = 10f32.powf(target_db / 20.0) / rms;
    let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    if peak * g > 0.95 {
        g = 0.95 / peak;
    }
    s.iter_mut().for_each(|x| *x *= g);
}

pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<(), String> {
    let mut b = Vec::with_capacity(44 + samples.len() * 2);
    let data_len = (samples.len() * 2) as u32;
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, b).map_err(|e| format!("{}: {e}", path.display()))
}

/// Minimal 16-bit PCM WAV reader (the format [`write_wav`] writes).
pub fn read_wav_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(format!("{}: not a WAV", path.display()));
    }
    let (mut rate, mut ch, mut bits, mut pos) = (0u32, 1usize, 16u16, 12usize);
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = &b[pos + 8..(pos + 8 + len).min(b.len())];
        if id == b"fmt " && body.len() >= 16 {
            ch = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            if bits != 16 {
                return Err(format!("{}: only 16-bit PCM supported", path.display()));
            }
            let s: Vec<f32> = body
                .chunks_exact(2 * ch)
                .map(|f| f.as_chunks::<2>().0.iter().map(|x| i16::from_le_bytes(*x) as f32 / 32768.0).sum::<f32>() / ch as f32)
                .collect();
            return Ok((s, rate));
        }
        pos += 8 + len + (len & 1);
    }
    Err(format!("{}: no data chunk", path.display()))
}

/// Integer-factor decimation to `out_rate` (e.g. HL's 48 kHz VO → the model's 24 kHz) with a
/// Blackman-windowed sinc low-pass at 0.45 × `out_rate`. Other ratios are returned unchanged
/// (the model then resamples internally).
pub fn decimate_to(samples: &[f32], rate: u32, out_rate: u32) -> (Vec<f32>, u32) {
    if rate == out_rate || out_rate == 0 || !rate.is_multiple_of(out_rate) {
        return (samples.to_vec(), rate);
    }
    let m = (rate / out_rate) as usize;
    let taps = 32 * m + 1;
    let fc = 0.45 / m as f64; // cycles per input sample
    let mid = (taps / 2) as f64;
    let mut h: Vec<f64> = (0..taps)
        .map(|i| {
            let x = i as f64 - mid;
            let sinc = if x == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x) };
            let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos()
                + 0.08 * (4.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos();
            sinc * w
        })
        .collect();
    let norm: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= norm);
    let half = taps / 2;
    let out = (0..samples.len() / m)
        .map(|o| {
            let c = o * m;
            let mut acc = 0.0f64;
            for (k, hk) in h.iter().enumerate() {
                let idx = c as isize + k as isize - half as isize;
                if idx >= 0 && (idx as usize) < samples.len() {
                    acc += hk * samples[idx as usize] as f64;
                }
            }
            acc as f32
        })
        .collect();
    (out, out_rate)
}

/// Arbitrary-ratio windowed-sinc resampler (Blackman, 16 zero crossings, cutoff 0.45 × the
/// lower rate). Slow but exact enough for offline prep.
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return samples.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let fc = 0.45 * ratio.min(1.0); // cycles per input sample
    let half = (16.0 / fc.min(0.5) / 2.0).ceil() as isize;
    let n_out = (samples.len() as f64 * ratio) as usize;
    (0..n_out)
        .map(|o| {
            let t = o as f64 / ratio;
            let c = t.floor() as isize;
            let mut acc = 0.0;
            let mut wsum = 0.0;
            for k in (c - half + 1)..=(c + half) {
                if k < 0 || k as usize >= samples.len() {
                    continue;
                }
                let x = k as f64 - t;
                let sinc = if x.abs() < 1e-9 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x) };
                let u = (x / half as f64 + 1.0) / 2.0; // 0..1 across the window
                let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * u).cos() + 0.08 * (4.0 * std::f64::consts::PI * u).cos();
                acc += sinc * w * samples[k as usize] as f64;
                wsum += sinc * w;
            }
            (acc / if wsum.abs() > 1e-9 { wsum } else { 1.0 }) as f32
        })
        .collect()
}

/// FNV-1a over the sample bits: the reference-cache key (plus model id, see main).
pub fn hash_samples(s: &[f32], rate: u32) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in rate.to_le_bytes().into_iter().chain(s.iter().flat_map(|x| x.to_bits().to_le_bytes())) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
