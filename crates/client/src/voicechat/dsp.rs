//! Small, allocation-free signal processing for the voice path (docs/design/M9-voice-chat.md §1):
//! a streaming resampler to 48 kHz, DC blocker, AGC, energy VAD, 48→16 kHz decimator (the
//! transcription tap), plus the virtual-mic sources (WAV file, tone) used by headless tests.

use std::path::Path;

use anyhow::{Context, Result, bail};

/// Root-mean-square level of `x` in dBFS (−120 for silence).
pub fn level_db(x: &[f32]) -> f32 {
    if x.is_empty() {
        return -120.0;
    }
    let ms = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
    if ms <= 1e-12 { -120.0 } else { 10.0 * ms.log10() }
}

/// Streaming linear-interpolation resampler `from` Hz → `to` Hz (mono). Downsampling first
/// averages over the ratio (a cheap anti-alias for e.g. 96 kHz mics).
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
    /// Box filter length for downsampling (1 = none).
    avg: usize,
    hist: Vec<f32>,
    hist_i: usize,
    hist_sum: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let step = from as f64 / to as f64;
        let avg = (step.floor() as usize).max(1);
        Self { step, pos: 0.0, prev: 0.0, avg, hist: vec![0.0; avg], hist_i: 0, hist_sum: 0.0 }
    }

    pub fn passthrough(&self) -> bool {
        (self.step - 1.0).abs() < 1e-9
    }

    /// Feeds `input`, appends the resampled output to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough() {
            out.extend_from_slice(input);
            return;
        }
        for &raw in input {
            // Box-filter the input when downsampling.
            let x = if self.avg > 1 {
                self.hist_sum += raw - self.hist[self.hist_i];
                self.hist[self.hist_i] = raw;
                self.hist_i = (self.hist_i + 1) % self.avg;
                self.hist_sum / self.avg as f32
            } else {
                raw
            };
            // Output samples falling between `prev` (t=0) and `x` (t=1).
            while self.pos < 1.0 {
                let t = self.pos as f32;
                out.push(self.prev + (x - self.prev) * t);
                self.pos += self.step;
            }
            self.pos -= 1.0;
            self.prev = x;
        }
    }
}

/// One-pole DC blocker (removes mic offset / rumble below ~20 Hz).
#[derive(Default)]
pub struct DcBlock {
    x1: f32,
    y1: f32,
}

impl DcBlock {
    pub fn process(&mut self, buf: &mut [f32]) {
        for v in buf {
            let y = *v - self.x1 + 0.9974 * self.y1;
            self.x1 = *v;
            self.y1 = y;
            *v = y;
        }
    }
}

/// Slow automatic gain control towards ~−20 dBFS speech, never boosting near-silence; then a
/// soft limiter. `manual_gain` (settings' mic gain) is applied first.
pub struct Agc {
    gain: f32,
    pub enabled: bool,
}

impl Default for Agc {
    fn default() -> Self {
        Self { gain: 1.0, enabled: true }
    }
}

impl Agc {
    const TARGET_DB: f32 = -20.0;
    const MIN_GAIN: f32 = 0.5;
    const MAX_GAIN: f32 = 8.0;

    pub fn process(&mut self, buf: &mut [f32], manual_gain: f32) {
        for v in buf.iter_mut() {
            *v *= manual_gain;
        }
        if self.enabled {
            let db = level_db(buf);
            // Only adapt on speech-level input; silence keeps the current gain.
            if db > -50.0 {
                let want = 10f32.powf((Self::TARGET_DB - db) / 20.0).clamp(Self::MIN_GAIN, Self::MAX_GAIN);
                // Fast attack (gain down), slow release (gain up).
                let k = if want < self.gain { 0.3 } else { 0.02 };
                self.gain += (want - self.gain) * k;
            }
            for v in buf.iter_mut() {
                *v *= self.gain;
            }
        }
        for v in buf.iter_mut() {
            // Soft clip above ~-1 dBFS.
            *v = v.clamp(-1.5, 1.5);
            *v = *v - (*v * *v * *v) / 6.75;
        }
    }
}

/// Energy voice-activity detector on 10 ms blocks: opens after `ATTACK` loud blocks, stays open
/// `HANGOVER` blocks after the last one.
pub struct Vad {
    pub threshold_db: f32,
    loud_run: u32,
    hang: u32,
    pub open: bool,
}

impl Vad {
    const ATTACK: u32 = 2;
    const HANGOVER: u32 = 40;

    pub fn new(threshold_db: f32) -> Self {
        Self { threshold_db, loud_run: 0, hang: 0, open: false }
    }

    /// Feeds one block's level; returns whether speech is active.
    pub fn update(&mut self, db: f32) -> bool {
        if db >= self.threshold_db {
            self.loud_run += 1;
            if self.loud_run >= Self::ATTACK {
                self.open = true;
                self.hang = Self::HANGOVER;
            }
        } else {
            self.loud_run = 0;
            if self.hang > 0 {
                self.hang -= 1;
            } else {
                self.open = false;
            }
        }
        self.open
    }
}

/// 48 kHz → 16 kHz for the transcription tap: a 15-tap windowed-sinc low-pass at ~7 kHz, every
/// third sample.
pub struct Decimate3 {
    taps: [f32; 15],
    hist: [f32; 15],
    i: usize,
    phase: usize,
}

impl Default for Decimate3 {
    fn default() -> Self {
        // sinc(2 fc n) * Hann, fc = 7 kHz / 48 kHz, normalised to unit DC gain.
        let fc = 7_000.0 / 48_000.0;
        let mut taps = [0f32; 15];
        for (k, t) in taps.iter_mut().enumerate() {
            let n = k as f32 - 7.0;
            let sinc = if n == 0.0 { 2.0 * fc } else { (std::f32::consts::TAU * fc * n).sin() / (std::f32::consts::PI * n) };
            let hann = 0.5 - 0.5 * (std::f32::consts::TAU * (k as f32 + 1.0) / 16.0).cos();
            *t = sinc * hann;
        }
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Self { taps, hist: [0.0; 15], i: 0, phase: 0 }
    }
}

impl Decimate3 {
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        for &x in input {
            self.hist[self.i] = x;
            self.i = (self.i + 1) % self.hist.len();
            self.phase += 1;
            if self.phase == 3 {
                self.phase = 0;
                let n = self.hist.len();
                let y: f32 = (0..n).map(|k| self.taps[k] * self.hist[(self.i + k) % n]).sum();
                out.push(y);
            }
        }
    }
}

/// A WAV file decoded to mono f32 at its own rate (PCM 8/16/24/32-bit or IEEE float 32).
pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    parse_wav(&b).with_context(|| format!("{}", path.display()))
}

pub fn parse_wav(b: &[u8]) -> Result<(Vec<f32>, u32)> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        bail!("not a RIFF/WAVE file");
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (mut fmt, mut data) = (None, None);
    let mut i = 12;
    while i + 8 <= b.len() {
        let (id, len) = (&b[i..i + 4], u32_at(i + 4) as usize);
        let body = i + 8;
        let end = (body + len).min(b.len());
        match id {
            b"fmt " if len >= 16 => fmt = Some((u16_at(body), u16_at(body + 2), u32_at(body + 4), u16_at(body + 14))),
            b"data" => data = Some(&b[body..end]),
            _ => {}
        }
        i = body + len + (len & 1);
    }
    let (format, channels, rate, bits) = fmt.context("no fmt chunk")?;
    let data = data.context("no data chunk")?;
    let ch = channels.max(1) as usize;
    // 0xFFFE = WAVE_FORMAT_EXTENSIBLE: treat by bit depth (float when 32-bit & format says so).
    let float = format == 3;
    let bytes = (bits as usize).div_ceil(8);
    if bytes == 0 || !matches!(format, 1 | 3 | 0xFFFE) {
        bail!("unsupported WAV format {format} ({bits}-bit)");
    }
    let frame = bytes * ch;
    let mut out = Vec::with_capacity(data.len() / frame.max(1));
    for f in data.chunks_exact(frame) {
        let mut acc = 0.0;
        for c in 0..ch {
            let s = &f[c * bytes..(c + 1) * bytes];
            acc += match (bytes, float) {
                (1, _) => (s[0] as f32 - 128.0) / 128.0,
                (2, _) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                (3, _) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_608.0,
                (4, true) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                (4, false) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0,
                _ => bail!("unsupported WAV sample size {bits}"),
            };
        }
        out.push(acc / ch as f32);
    }
    Ok((out, rate))
}

/// A tone, optionally pulsed into talkspurts (`on_ms` on, `off_ms` silent), at 48 kHz.
pub struct Tone {
    hz: f32,
    on: u64,
    period: u64,
    n: u64,
}

impl Tone {
    pub fn new(hz: f32, on_ms: u32, off_ms: u32) -> Self {
        let on = on_ms as u64 * 48;
        Self { hz, on, period: on + off_ms as u64 * 48, n: 0 }
    }

    pub fn fill(&mut self, out: &mut [f32]) {
        for v in out {
            let t = self.n % self.period.max(1);
            let amp = if self.period == self.on || t < self.on { 0.25 } else { 0.0 };
            // A little vibrato and a second partial so it isn't a pure sine (closer to a voice for VAD/Opus).
            let ph = std::f32::consts::TAU * self.hz * self.n as f32 / 48_000.0;
            *v = amp * (ph.sin() + 0.3 * (2.0 * ph).sin());
            self.n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_rates() {
        for (from, to) in [(44_100, 48_000), (48_000, 48_000), (96_000, 48_000), (16_000, 48_000)] {
            let mut r = Resampler::new(from, to);
            let mut out = vec![];
            // One second in 10 ms blocks.
            let input: Vec<f32> = (0..from).map(|i| (i as f32 * 0.01).sin()).collect();
            for c in input.chunks((from / 100) as usize) {
                r.process(c, &mut out);
            }
            let n = out.len() as i64;
            assert!((n - to as i64).abs() <= 2, "{from}->{to}: {n}");
        }
    }

    #[test]
    fn resampled_tone_keeps_level() {
        let mut r = Resampler::new(44_100, 48_000);
        let input: Vec<f32> = (0..44_100).map(|i| 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 44_100.0).sin()).collect();
        let mut out = vec![];
        r.process(&input, &mut out);
        let db = level_db(&out[4800..]);
        assert!((db - level_db(&input)).abs() < 0.5, "{db}");
    }

    #[test]
    fn vad_attack_and_hangover() {
        let mut v = Vad::new(-40.0);
        assert!(!v.update(-30.0)); // one loud block is not enough
        assert!(v.update(-30.0));
        for _ in 0..40 {
            assert!(v.update(-70.0)); // hangover
        }
        assert!(!v.update(-70.0));
        assert!(!v.update(-35.0));
    }

    #[test]
    fn decimator_halves_nothing_but_rate() {
        let mut d = Decimate3::default();
        let input: Vec<f32> = (0..48_000).map(|i| 0.5 * (std::f32::consts::TAU * 300.0 * i as f32 / 48_000.0).sin()).collect();
        let mut out = vec![];
        d.process(&input, &mut out);
        assert_eq!(out.len(), 16_000);
        assert!((level_db(&out[100..]) - level_db(&input)).abs() < 1.0);
    }

    #[test]
    fn wav_pcm16_stereo() {
        let mut b = Vec::new();
        let samples: [i16; 4] = [16384, 16384, -16384, 0];
        let data_len = (samples.len() * 2) as u32;
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&2u16.to_le_bytes()); // stereo
        b.extend_from_slice(&22_050u32.to_le_bytes());
        b.extend_from_slice(&(22_050u32 * 4).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            b.extend_from_slice(&s.to_le_bytes());
        }
        let (pcm, rate) = parse_wav(&b).unwrap();
        assert_eq!(rate, 22_050);
        assert_eq!(pcm, vec![0.5, -0.25]);
        assert!(parse_wav(b"nope").is_err());
    }

    #[test]
    fn tone_pulses() {
        let mut t = Tone::new(440.0, 100, 100);
        let mut buf = vec![0.0; 9600];
        t.fill(&mut buf);
        assert!(level_db(&buf[..4800]) > -20.0);
        assert!(level_db(&buf[4800..]) < -100.0);
    }
}
