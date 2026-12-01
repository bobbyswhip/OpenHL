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
    OFFLINE.load(std::sync::atomic::Ordering::SeqCst) || capture_requested()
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
            if capture_requested() {
                start_capture_thread();
            }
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

// ---------------------------------------------------------------------------
// Dev-only game-audio capture for cine takes (trailer2): `OPENHL_AUDIO_CAPTURE=1`
// ---------------------------------------------------------------------------
//
// Every `OutBackend` manager then renders offline (nothing reaches the sound card, so a capture run never plays
// on the machine's speakers and never records the system mix or a microphone). One thread pulls the real mixer
// at real-time pace (48 kHz, ~5 ms steps) and, while a cine path is capturing (`set_cine_capture`), writes it to
// `<capture dir>/<path stem>/audio.wav` (16-bit stereo) plus `audio.txt` (`offset_s`: the first sample's time after
// the path's t=0). The offline managers skip `OPENHL_TEST_VOLUME` while capturing (kira treats its -60 dB as exact
// silence), so the capture is at full level. Off (and unchanged behaviour) unless the variable is set.

/// `OPENHL_AUDIO_CAPTURE=1`.
pub fn capture_requested() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_AUDIO_CAPTURE").is_ok_and(|v| v == "1"))
}

/// The cine capture the audio thread follows: (frame dir, the path's t=0).
static CINE_CAPTURE: Mutex<Option<(std::path::PathBuf, std::time::Instant)>> = Mutex::new(None);

/// cine.rs: a path started capturing into `dir` at `start` (`Some`), or stopped (`None`).
pub fn set_cine_capture(cap: Option<(std::path::PathBuf, std::time::Instant)>) {
    if let Ok(mut g) = CINE_CAPTURE.lock() {
        *g = cap;
    }
}

fn start_capture_thread() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The offline managers skip OPENHL_TEST_VOLUME under capture (`apply_test_volume`): full level, unity gain.
        let undo = 1.0f32;
        let spawned = std::thread::Builder::new().name("audio-capture".into()).spawn(move || capture_loop(undo));
        match spawned {
            Ok(_) => bevy::log::info!("audio capture: on (offline mixer, {OFFLINE_RATE} Hz, nothing reaches the sound card)"),
            Err(e) => bevy::log::error!("audio capture: no thread: {e}"),
        }
    });
}

struct WavOut {
    file: std::io::BufWriter<std::fs::File>,
    dir: std::path::PathBuf,
    frames: u64,
    offset_s: f64,
}

fn wav_header(frames: u64) -> Vec<u8> {
    let data = (frames * 4) as u32;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes()); // PCM
    h.extend_from_slice(&2u16.to_le_bytes()); // stereo
    h.extend_from_slice(&OFFLINE_RATE.to_le_bytes());
    h.extend_from_slice(&(OFFLINE_RATE * 4).to_le_bytes());
    h.extend_from_slice(&4u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data.to_le_bytes());
    h
}

fn close_wav(w: WavOut) {
    use std::io::{Seek, SeekFrom, Write};
    let WavOut { mut file, dir, frames, offset_s } = w;
    let _ = file.flush();
    if let Ok(mut f) = file.into_inner() {
        let _ = f.seek(SeekFrom::Start(0));
        let _ = f.write_all(&wav_header(frames));
    }
    let _ = std::fs::write(dir.join("audio.txt"), format!("offset_s {offset_s:.6}\nrate {OFFLINE_RATE}\nframes {frames}\n"));
    bevy::log::info!("audio capture: {} s written to {}", frames as f64 / OFFLINE_RATE as f64, dir.join("audio.wav").display());
}

fn capture_loop(undo: f32) {
    use std::io::Write;
    let t0 = std::time::Instant::now();
    let mut rendered: u64 = 0;
    let mut buf: Vec<f32> = Vec::new();
    let mut out: Option<WavOut> = None;
    loop {
        let want = (t0.elapsed().as_secs_f64() * OFFLINE_RATE as f64) as u64;
        while rendered < want {
            let n = (want - rendered).min(480) as usize;
            buf.clear();
            render(n, &mut buf);
            let at = t0 + std::time::Duration::from_secs_f64(rendered as f64 / OFFLINE_RATE as f64);
            rendered += n as u64;
            let cap = CINE_CAPTURE.lock().ok().and_then(|g| g.clone());
            let same = matches!((&cap, out.as_ref()), (Some((dir, _)), Some(w)) if &w.dir == dir);
            if !same {
                if let Some(w) = out.take() {
                    close_wav(w);
                }
                if let Some((dir, start)) = &cap {
                    let _ = std::fs::create_dir_all(dir);
                    match std::fs::File::create(dir.join("audio.wav")) {
                        Ok(f) => {
                            let mut file = std::io::BufWriter::with_capacity(1 << 20, f);
                            let _ = file.write_all(&wav_header(0));
                            let offset_s = if at >= *start { (at - *start).as_secs_f64() } else { -(*start - at).as_secs_f64() };
                            out = Some(WavOut { file, dir: dir.clone(), frames: 0, offset_s });
                        }
                        Err(e) => bevy::log::error!("audio capture: {}: {e}", dir.display()),
                    }
                }
            }
            if let Some(w) = out.as_mut() {
                let mut bytes = Vec::with_capacity(buf.len() * 2);
                for s in &buf {
                    bytes.extend_from_slice(&(((s * undo).clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
                }
                let _ = w.file.write_all(&bytes);
                w.frames += n as u64;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// trailer2 capture: the streaming WAV header (rewritten at close) describes 16-bit stereo at the offline rate.
    #[test]
    fn capture_wav_header() {
        let h = wav_header(100);
        assert_eq!(h.len(), 44);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), OFFLINE_RATE);
        assert_eq!(u16::from_le_bytes(h[22..24].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 400);
    }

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
