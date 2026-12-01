//! Opus 48 kHz mono, 20 ms frames (docs/design/M9-voice-chat.md §2), over `unsafe-libopus`
//! (libopus 1.3.1 translated to Rust: no C toolchain on any platform). This file is the only
//! place that touches its raw API.

use anyhow::{Result, bail};
use shared::voice::{FRAME_SAMPLES, SAMPLE_RATE};
use unsafe_libopus as unsafe_opus;

/// Target bitrate (VBR), bits/s.
pub const BITRATE: i32 = 28_000;
/// Encoder complexity 0..10.
const COMPLEXITY: i32 = 5;
/// Expected loss the encoder protects against with in-band FEC (%).
const EXPECTED_LOSS_PCT: i32 = 10;
/// Output buffer for one encoded frame.
const MAX_PACKET: usize = 1275;

pub struct OpusEncoder {
    st: *mut unsafe_opus::OpusEncoder,
}

// The encoder state is plain heap memory owned by this struct, used from one thread at a time.
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    pub fn new() -> Result<Self> {
        let mut err = 0;
        // SAFETY: valid arguments; the result is checked for null below.
        let st = unsafe { unsafe_opus::opus_encoder_create(SAMPLE_RATE as i32, 1, unsafe_opus::OPUS_APPLICATION_VOIP, &mut err) };
        if st.is_null() || err != unsafe_opus::OPUS_OK {
            bail!("opus encoder: error {err}");
        }
        let enc = Self { st };
        // SAFETY: `st` is a live encoder; every request takes one i32.
        unsafe {
            for (req, val) in [
                (unsafe_opus::OPUS_SET_BITRATE_REQUEST, BITRATE),
                (unsafe_opus::OPUS_SET_VBR_REQUEST, 1),
                (unsafe_opus::OPUS_SET_COMPLEXITY_REQUEST, COMPLEXITY),
                (unsafe_opus::OPUS_SET_INBAND_FEC_REQUEST, 1),
                (unsafe_opus::OPUS_SET_PACKET_LOSS_PERC_REQUEST, EXPECTED_LOSS_PCT),
                (unsafe_opus::OPUS_SET_SIGNAL_REQUEST, unsafe_opus::OPUS_SIGNAL_VOICE),
                (unsafe_opus::OPUS_SET_DTX_REQUEST, 0),
            ] {
                let r = unsafe_opus::opus_encoder_ctl!(enc.st, req, val);
                if r != unsafe_opus::OPUS_OK {
                    bail!("opus encoder ctl {req}={val}: error {r}");
                }
            }
        }
        Ok(enc)
    }

    /// Encodes exactly one 20 ms frame (`FRAME_SAMPLES` samples, -1..1).
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        if pcm.len() != FRAME_SAMPLES {
            bail!("opus encode: {} samples, need {FRAME_SAMPLES}", pcm.len());
        }
        let mut out = vec![0u8; MAX_PACKET];
        // SAFETY: `pcm` holds one frame, `out` is MAX_PACKET bytes.
        let n = unsafe { unsafe_opus::opus_encode_float(self.st, pcm.as_ptr(), FRAME_SAMPLES as i32, out.as_mut_ptr(), MAX_PACKET as i32) };
        if n < 0 {
            bail!("opus encode: error {n}");
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { unsafe_opus::opus_encoder_destroy(self.st) }
    }
}

pub struct OpusDecoder {
    st: *mut unsafe_opus::OpusDecoder,
    /// rc112: the last sample handed out (our concealment fades from it to silence).
    last: f32,
    /// rc112: the last frame was concealed (the next decoded frame fades in).
    concealed: bool,
}

/// rc112: our concealment's fade out, and the fade in of the first frame after it (5 ms).
const CONCEAL_FADE: usize = SAMPLE_RATE as usize / 200;

unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    pub fn new() -> Result<Self> {
        let mut err = 0;
        // SAFETY: valid arguments; checked below.
        let st = unsafe { unsafe_opus::opus_decoder_create(SAMPLE_RATE as i32, 1, &mut err) };
        if st.is_null() || err != unsafe_opus::OPUS_OK {
            bail!("opus decoder: error {err}");
        }
        Ok(Self { st, last: 0.0, concealed: false })
    }

    /// Decodes one packet into `out` (`FRAME_SAMPLES` long). The first frame after a concealed
    /// one fades in.
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize> {
        if out.len() < FRAME_SAMPLES {
            bail!("opus decode: output buffer too small");
        }
        // SAFETY: `packet` is a valid slice; `out` holds a whole frame.
        let n = unsafe { unsafe_opus::opus_decode_float(self.st, packet.as_ptr(), packet.len() as i32, out.as_mut_ptr(), FRAME_SAMPLES as i32, 0) };
        if n < 0 {
            bail!("opus decode: error {n}");
        }
        let n = n as usize;
        if std::mem::take(&mut self.concealed) {
            for (i, x) in out[..n.min(CONCEAL_FADE)].iter_mut().enumerate() {
                *x *= (i + 1) as f32 / CONCEAL_FADE as f32;
            }
        }
        self.last = out[..n].last().copied().unwrap_or(0.0);
        Ok(n)
    }

    /// A lost frame (rc112): fades from the last sample to silence over 5 ms. The decoder is not
    /// told, so the next packet decodes as if it followed on (it does so cleanly).
    ///
    /// Not the library's own concealment: in `unsafe-libopus` 0.2.0, PLC (and in-band FEC, which
    /// falls back to it) on our hybrid-mode packets returns a frame that ramps to +1.0 and stays
    /// clipped there, and leaves a decaying DC offset in the frames after it. Each lost frame was
    /// a 20 ms full-scale DC block: a sub-bass thump that a voice's low-pass (the next-door leak
    /// at ~320 Hz) lets through untouched, louder than the voice itself.
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<usize> {
        if out.len() < FRAME_SAMPLES {
            bail!("opus conceal: output buffer too small");
        }
        for (i, x) in out[..FRAME_SAMPLES].iter_mut().enumerate() {
            *x = self.last * (1.0 - (i + 1) as f32 / CONCEAL_FADE as f32).max(0.0);
        }
        (self.last, self.concealed) = (0.0, true);
        Ok(FRAME_SAMPLES)
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { unsafe_opus::opus_decoder_destroy(self.st) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, frame: usize) -> Vec<f32> {
        (0..FRAME_SAMPLES).map(|i| 0.3 * (std::f32::consts::TAU * hz * (frame * FRAME_SAMPLES + i) as f32 / SAMPLE_RATE as f32).sin()).collect()
    }

    /// F6: every frame our encoder makes passes `shared::voice::valid_frame` (silence, speech-like
    /// tones, loud noise, clipping), and malformed ones are what the validator refuses.
    #[test]
    fn encoder_output_passes_the_frame_validator() {
        let mut enc = OpusEncoder::new().unwrap();
        let mut seed = 0x1234_5678u32;
        let mut noise = |amp: f32| -> Vec<f32> {
            (0..FRAME_SAMPLES)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    amp * (seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
                })
                .collect()
        };
        let mut frames = vec![];
        for i in 0..50 {
            frames.push(vec![0.0; FRAME_SAMPLES]);
            frames.push(sine(220.0 + i as f32 * 40.0, i));
            frames.push(noise(0.05));
            frames.push(noise(1.0));
            frames.push(vec![if i % 2 == 0 { 1.0 } else { -1.0 }; FRAME_SAMPLES]);
        }
        for (i, f) in frames.iter().enumerate() {
            let p = enc.encode(f).unwrap();
            assert!(shared::voice::valid_frame(&p), "frame {i}: {} bytes, TOC {:#010b}", p.len(), p[0]);
        }
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn round_trip_keeps_a_tone() {
        let (mut enc, mut dec) = (OpusEncoder::new().unwrap(), OpusDecoder::new().unwrap());
        let mut out = vec![0.0; FRAME_SAMPLES];
        let mut bytes = 0;
        for f in 0..50 {
            let pkt = enc.encode(&sine(440.0, f)).unwrap();
            assert!(!pkt.is_empty() && pkt.len() < 400, "{}", pkt.len());
            bytes += pkt.len();
            assert_eq!(dec.decode(&pkt, &mut out).unwrap(), FRAME_SAMPLES);
        }
        // Last frame: the tone survives (input RMS 0.212).
        let r = rms(&out);
        assert!((0.12..0.32).contains(&r), "rms {r}");
        // ~28 kbps => ~70 bytes/frame; allow VBR spread.
        let per = bytes / 50;
        assert!((20..160).contains(&per), "{per} bytes/frame");
    }

    /// rc112: a lost frame never turns into a DC block (the library's PLC / FEC clipped at +1.0):
    /// the concealed frame fades from the last sample to silence, the next one fades in, and no
    /// frame around the losses has a DC offset or a sample past the tone's own peak.
    #[test]
    fn a_lost_frame_fades_out_and_never_clips() {
        let (mut enc, mut dec) = (OpusEncoder::new().unwrap(), OpusDecoder::new().unwrap());
        let pkts: Vec<Vec<u8>> = (0..60).map(|f| enc.encode(&sine(220.0, f)).unwrap()).collect();
        let mut out = vec![0.0; FRAME_SAMPLES];
        let mut frames: Vec<Vec<f32>> = vec![];
        for (f, p) in pkts.iter().enumerate() {
            if (20..23).contains(&f) || f == 40 {
                let last = frames.last().map_or(0.0, |x| x[FRAME_SAMPLES - 1]);
                assert_eq!(dec.conceal(&mut out).unwrap(), FRAME_SAMPLES);
                assert!((out[0] - last).abs() <= last.abs() / CONCEAL_FADE as f32 + 1e-6, "starts from the last sample");
                assert!(out[CONCEAL_FADE..].iter().all(|x| *x == 0.0), "then silence");
            } else {
                dec.decode(p, &mut out).unwrap();
            }
            frames.push(out.clone());
        }
        for (f, x) in frames.iter().enumerate().skip(5) {
            let mean = x.iter().sum::<f32>() / x.len() as f32;
            let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(mean.abs() < 0.05 && peak < 0.45, "frame {f}: mean {mean}, peak {peak}");
        }
        assert!(frames[23][0].abs() < 0.01, "the first frame after the loss fades in: {}", frames[23][0]);
        assert!(rms(&frames[30]) > 0.12, "the tone is back: {}", rms(&frames[30]));
        assert!(enc.encode(&[0.0; 10]).is_err());
    }
}
