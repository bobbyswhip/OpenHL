//! The audio output every kira manager of the client plays through (rc86 audio): the sound card,
//! or, for `openhl assets soundscape-render`, nothing at all. In offline mode each new manager's
//! renderer is handed to [`render`] instead of a device, so the real mixer (beds, emitters, music
//! clock, tweens, streaming decoders) can be pulled sample by sample into a WAV. No window, no
//! speakers.

use std::sync::{Arc, Mutex};

use kira::backend::{
    Backend, Renderer,
    cpal::{CpalBackend, CpalBackendSettings, Error},
};

/// The offline render's sample rate (a common device rate).
pub const OFFLINE_RATE: u32 = 48_000;

static OFFLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RENDERERS: Mutex<Vec<Arc<Mutex<Renderer>>>> = Mutex::new(Vec::new());

/// Every manager created after this renders offline (call before any audio starts).
pub fn go_offline() {
    OFFLINE.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn offline() -> bool {
    OFFLINE.load(std::sync::atomic::Ordering::SeqCst)
}

/// [`CpalBackend`], or an offline renderer slot.
pub enum OutBackend {
    Device(CpalBackend),
    Offline,
}

impl Backend for OutBackend {
    type Settings = CpalBackendSettings;
    type Error = Error;

    fn setup(settings: Self::Settings, internal_buffer_size: usize) -> Result<(Self, u32), Self::Error> {
        if offline() {
            return Ok((OutBackend::Offline, OFFLINE_RATE));
        }
        CpalBackend::setup(settings, internal_buffer_size).map(|(b, rate)| (OutBackend::Device(b), rate))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), Self::Error> {
        match self {
            OutBackend::Device(b) => b.start(renderer),
            OutBackend::Offline => {
                RENDERERS.lock().unwrap().push(Arc::new(Mutex::new(renderer)));
                Ok(())
            }
        }
    }
}

/// Mixes the next `frames` stereo frames of every offline manager (summed, like the OS mixer
/// does for several streams) into `out` (interleaved L R). Returns how many managers played.
pub fn render(frames: usize, out: &mut Vec<f32>) -> usize {
    let rs: Vec<Arc<Mutex<Renderer>>> = RENDERERS.lock().unwrap().clone();
    let mut buf = vec![0.0f32; frames * 2];
    let start = out.len();
    out.resize(start + frames * 2, 0.0);
    for r in &rs {
        let mut r = r.lock().unwrap();
        r.on_start_processing();
        buf.fill(0.0);
        r.process(&mut buf, 2);
        for (o, s) in out[start..].iter_mut().zip(&buf) {
            *o += *s;
        }
    }
    rs.len()
}

/// Tests (rc111 cost measurement): drop every offline renderer so the next manager renders alone.
#[cfg(test)]
pub fn forget_offline() {
    RENDERERS.lock().unwrap().clear();
}

/// 16-bit PCM stereo WAV of interleaved `samples` (clipped to +-1).
pub fn write_wav(path: &std::path::Path, rate: u32, samples: &[f32]) -> std::io::Result<()> {
    let mut b = Vec::with_capacity(44 + samples.len() * 2);
    let data = (samples.len() * 2) as u32;
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
    }
    std::fs::write(path, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The WAV header describes the data that follows (44-byte canonical header, 16-bit stereo).
    #[test]
    fn wav_header_matches_data() {
        let p = std::env::temp_dir().join(format!("openhl_out_test_{}.wav", std::process::id()));
        write_wav(&p, 48_000, &[0.0, 0.5, -0.5, 2.0]).unwrap();
        let b = std::fs::read(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(b.len(), 44 + 8);
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 8);
        assert_eq!(i16::from_le_bytes(b[50..52].try_into().unwrap()), 32767, "clipped to full scale");
    }
}
