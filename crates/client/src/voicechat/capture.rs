//! Microphone capture → 48 kHz mono → noise suppression → AGC → VAD / push-to-talk gate → Opus
//! (docs/design/M9-voice-chat.md §1–2), on one worker thread. The source is the real microphone
//! (cpal: WASAPI / CoreAudio / ALSA-Pulse) or a virtual mic for tests (`--mic wav:<file>` /
//! `--mic tone:<hz>[:<on_ms>:<off_ms>]`). Failures (no device, permission denied, unplugged)
//! never panic: they land in [`CaptureShared::status`] for the UI and the worker retries.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use bevy::log::{debug, info, warn};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use shared::voice::{FRAME_SAMPLES, SAMPLE_RATE};

use super::{
    codec::OpusEncoder,
    dsp::{Agc, DcBlock, Decimate3, Resampler, Tone, Vad, level_db, read_wav},
    transcribe::Tap,
};

/// Processing block: 10 ms at 48 kHz (RNNoise's frame size).
const BLOCK: usize = 480;

/// Where the "microphone" signal comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum MicSource {
    /// A real input device: `None` = the system default, else a device name.
    Device(Option<String>),
    /// A WAV file, looped (virtual mic for headless tests).
    Wav(PathBuf),
    /// A (pulsed) tone (virtual mic for headless tests).
    Tone { hz: f32, on_ms: u32, off_ms: u32 },
}

impl MicSource {
    /// `default` | `device:<name>` | `wav:<file>` | `tone:<hz>[:<on_ms>:<off_ms>]`.
    pub fn parse(s: &str) -> Result<Self> {
        let (kind, rest) = s.split_once(':').unwrap_or((s, ""));
        Ok(match kind {
            "default" | "" => MicSource::Device(None),
            "device" => MicSource::Device(Some(rest.to_owned()).filter(|r| !r.is_empty())),
            "wav" => MicSource::Wav(PathBuf::from(rest)),
            "tone" => {
                let v: Vec<&str> = rest.split(':').collect();
                let hz = v.first().filter(|s| !s.is_empty()).map_or(Ok(440.0), |s| s.parse()).context("tone hz")?;
                let on_ms = v.get(1).map_or(Ok(0), |s| s.parse()).context("tone on_ms")?;
                let off_ms = v.get(2).map_or(Ok(0), |s| s.parse()).context("tone off_ms")?;
                MicSource::Tone { hz, on_ms, off_ms }
            }
            _ => bail!("--mic {s}: default | device:<name> | wav:<file.wav> | tone:<hz>[:<on_ms>:<off_ms>]"),
        })
    }

    pub fn is_virtual(&self) -> bool {
        !matches!(self, MicSource::Device(_))
    }
}

/// How the local mic decides to transmit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TxMode {
    Off = 0,
    PushToTalk = 1,
    VoiceActivation = 2,
    /// Always on (bots / debugging).
    Open = 3,
}

impl TxMode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => TxMode::Off,
            "ptt" => TxMode::PushToTalk,
            "vad" => TxMode::VoiceActivation,
            "open" => TxMode::Open,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            TxMode::Off => "Off",
            TxMode::PushToTalk => "Push-to-talk",
            TxMode::VoiceActivation => "Voice activation",
            TxMode::Open => "Open mic",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => TxMode::PushToTalk,
            2 => TxMode::VoiceActivation,
            3 => TxMode::Open,
            _ => TxMode::Off,
        }
    }
}

/// What the UI shows about the capture.
#[derive(Clone, Debug, Default)]
pub struct CaptureStatus {
    /// Device (or virtual source) in use and its native format.
    pub device: Option<String>,
    /// Last error (no device, permission denied, disconnected); cleared when capture runs.
    pub error: Option<String>,
    /// Buffer under/overruns the device reported on this stream (a dropped packet each; the
    /// stream carries on, so not an error).
    pub xruns: u64,
}

/// Shared between the capture worker and Bevy (atomics: the UI polls them every frame).
pub struct CaptureShared {
    level_db: AtomicU32,
    vad_threshold_db: AtomicU32,
    gain: AtomicU32,
    mode: AtomicU8,
    pub ptt: AtomicBool,
    pub transmitting: AtomicBool,
    pub denoise: AtomicBool,
    pub agc: AtomicBool,
    /// "Test mic": frames go to the local playout instead of the server.
    pub loopback: AtomicBool,
    pub frames_sent: AtomicU64,
    pub stop: AtomicBool,
    /// Bumped to make the worker reopen its source (device changed in settings).
    pub restart: AtomicU64,
    pub source: Mutex<MicSource>,
    pub status: Mutex<CaptureStatus>,
}

fn f32_load(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn f32_store(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

impl CaptureShared {
    pub fn new(source: MicSource, mode: TxMode, vad_threshold_db: f32, gain: f32, denoise: bool) -> Arc<Self> {
        Arc::new(Self {
            level_db: AtomicU32::new((-120f32).to_bits()),
            vad_threshold_db: AtomicU32::new(vad_threshold_db.to_bits()),
            gain: AtomicU32::new(gain.to_bits()),
            mode: AtomicU8::new(mode as u8),
            ptt: AtomicBool::new(false),
            transmitting: AtomicBool::new(false),
            denoise: AtomicBool::new(denoise),
            agc: AtomicBool::new(true),
            loopback: AtomicBool::new(false),
            frames_sent: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            restart: AtomicU64::new(0),
            source: Mutex::new(source),
            status: Mutex::new(CaptureStatus::default()),
        })
    }

    /// Post-processing mic level (dBFS), for the meter.
    pub fn level_db(&self) -> f32 {
        f32_load(&self.level_db)
    }
    pub fn mode(&self) -> TxMode {
        TxMode::from_u8(self.mode.load(Ordering::Relaxed))
    }
    pub fn set_mode(&self, m: TxMode) {
        self.mode.store(m as u8, Ordering::Relaxed);
    }
    pub fn vad_threshold_db(&self) -> f32 {
        f32_load(&self.vad_threshold_db)
    }
    pub fn set_vad_threshold_db(&self, v: f32) {
        f32_store(&self.vad_threshold_db, v);
    }
    pub fn set_gain(&self, v: f32) {
        f32_store(&self.gain, v);
    }
    pub fn set_source(&self, s: MicSource) {
        *self.source.lock().unwrap() = s;
        self.restart.fetch_add(1, Ordering::Relaxed);
    }
}

/// One encoded 20 ms frame of the local mic.
pub struct EncodedFrame {
    pub seq: u16,
    pub end: bool,
    pub opus: Vec<u8>,
    pub at: Instant,
    /// Produced while "Test mic" was on (route to the local playout, not the server).
    pub loopback: bool,
}

/// Names of the input devices cpal can see (empty on error / none).
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.input_devices() {
        Ok(devs) => devs.map(|d| d.to_string()).collect(),
        Err(e) => {
            warn!("voice: cannot list input devices: {e}");
            vec![]
        }
    }
}

/// A source that ran at least this long before failing is a fresh failure: the reopen backoff
/// starts over at [`BACKOFF_FIRST`].
const STABLE_RUN: Duration = Duration::from_secs(10);
/// Reopen delay after a device error: doubles per consecutive failure up to [`BACKOFF_MAX`].
const BACKOFF_FIRST: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(8);

/// The reopen delay after `fails` consecutive failures (1, 2, 4, 8, 8, ... s).
fn backoff_after(fails: u32) -> Duration {
    (BACKOFF_FIRST * 2u32.pow(fails.saturating_sub(1).min(8))).min(BACKOFF_MAX)
}

/// Starts the capture worker (it runs until `shared.stop`).
pub fn spawn(shared: Arc<CaptureShared>, frames: Sender<EncodedFrame>, tap: Option<Sender<Tap>>) {
    let r = std::thread::Builder::new().name("voice-capture".into()).spawn(move || {
        let mut backoff = Duration::from_millis(0);
        let mut seq: u16 = 0;
        let mut last_err: Option<String> = None;
        let mut fails = 0u32;
        while !shared.stop.load(Ordering::Relaxed) {
            std::thread::sleep(backoff);
            let source = shared.source.lock().unwrap().clone();
            let started = Instant::now();
            match run_source(&shared, &source, &frames, tap.as_ref(), &mut seq) {
                Ok(()) => {
                    backoff = Duration::from_millis(0);
                    fails = 0;
                }
                Err(e) => {
                    if started.elapsed() >= STABLE_RUN {
                        fails = 0;
                    }
                    fails += 1;
                    backoff = backoff_after(fails);
                    let msg = friendly_error(&e);
                    if last_err.as_deref() != Some(msg.as_str()) {
                        warn!("voice: microphone unavailable: {msg} (reopening in {} s, then up to every {} s; voice chat still plays others)", backoff.as_secs(), BACKOFF_MAX.as_secs());
                    }
                    shared.status.lock().unwrap().error = Some(msg.clone());
                    shared.transmitting.store(false, Ordering::Relaxed);
                    f32_store(&shared.level_db, -120.0);
                    last_err = Some(msg);
                }
            }
        }
    });
    if let Err(e) = r {
        warn!("voice: cannot start the capture thread: {e}");
    }
}

/// Human wording for the UI (permission denied gets the OS hint).
fn friendly_error(e: &anyhow::Error) -> String {
    let s = format!("{e:#}");
    let low = s.to_ascii_lowercase();
    if low.contains("permission") || low.contains("access is denied") || low.contains("denied") {
        if cfg!(windows) {
            "microphone access is blocked — Windows Settings > Privacy & security > Microphone > allow desktop apps".into()
        } else if cfg!(target_os = "macos") {
            "microphone access is blocked — System Settings > Privacy & Security > Microphone".into()
        } else {
            format!("microphone access denied ({s})")
        }
    } else if low.contains("no input device") || low.contains("not available") || low.contains("not found") {
        format!("no microphone found ({s})")
    } else {
        s
    }
}

/// What the device's own callback reported. cpal's WASAPI input raises `ErrorKind::Xrun` for a
/// buffer flagged `DATA_DISCONTINUITY` (the device dropped a packet: a glitch, and the stream
/// carries on), so an xrun is counted and the gap is dropped; every other kind (device gone,
/// stream invalidated) ends the stream, and the worker reopens it with a backoff. Before
/// 2026-10-30 every report ended the stream: one glitch tore the microphone down, the reopen
/// glitched again (the owner's Razer Kiyo X did, every 3 s for a whole session) and the HUD showed
/// "microphone stream error: A buffer underrun or overrun occurred." in red the whole time.
#[derive(Default)]
struct StreamFaults {
    xruns: AtomicU64,
    fatal: Mutex<Option<String>>,
}

impl StreamFaults {
    fn report(&self, e: &cpal::Error) {
        if matches!(e.kind(), cpal::ErrorKind::Xrun) && !xrun_fatal() {
            self.xruns.fetch_add(1, Ordering::Relaxed);
        } else {
            *self.fatal.lock().unwrap() = Some(e.to_string());
        }
    }
}

/// `OPENHL_VOICE_XRUN_FATAL=1`: as before 2026-10-30, a buffer under/overrun ends the stream (it
/// is reopened after the backoff and the HUD shows the xrun as an error meanwhile).
fn xrun_fatal() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VOICE_XRUN_FATAL").is_ok_and(|v| v.trim() == "1"))
}

/// Raw-sample producer for one source: pushes mono samples at `rate` into the worker.
enum Feed {
    /// A cpal input stream (`None` in tests: a fake callback feeds `rx` and reports `faults`).
    Device { _stream: Option<cpal::Stream>, rx: rtrb::Consumer<f32>, rate: u32, faults: Arc<StreamFaults> },
    Wav { pcm: Vec<f32>, rate: u32, pos: usize, next: Instant },
    Tone { tone: Tone, next: Instant },
}

impl Feed {
    fn open(source: &MicSource) -> Result<(Feed, String)> {
        match source {
            MicSource::Device(name) => open_device(name.as_deref()),
            MicSource::Wav(p) => {
                let (pcm, rate) = read_wav(p)?;
                if pcm.is_empty() {
                    bail!("{} has no samples", p.display());
                }
                let desc = format!("virtual mic: {} ({} Hz, {:.1} s, looped)", p.display(), rate, pcm.len() as f32 / rate as f32);
                Ok((Feed::Wav { pcm, rate, pos: 0, next: Instant::now() }, desc))
            }
            MicSource::Tone { hz, on_ms, off_ms } => {
                let desc = if *on_ms > 0 { format!("virtual mic: {hz} Hz tone, {on_ms} ms on / {off_ms} ms off") } else { format!("virtual mic: {hz} Hz tone") };
                Ok((Feed::Tone { tone: Tone::new(*hz, *on_ms, (*off_ms).max(if *on_ms > 0 { 1 } else { 0 })), next: Instant::now() }, desc))
            }
        }
    }

    fn rate(&self) -> u32 {
        match self {
            Feed::Device { rate, .. } | Feed::Wav { rate, .. } => *rate,
            Feed::Tone { .. } => SAMPLE_RATE,
        }
    }

    /// Under/overruns the device reported so far on this stream.
    fn xruns(&self) -> u64 {
        match self {
            Feed::Device { faults, .. } => faults.xruns.load(Ordering::Relaxed),
            _ => 0,
        }
    }

    /// Blocks up to ~10 ms; appends what arrived to `out`.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<()> {
        match self {
            Feed::Device { rx, faults, .. } => {
                if let Some(e) = faults.fatal.lock().unwrap().take() {
                    bail!("microphone stream error: {e}");
                }
                if rx.slots() == 0 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                while let Ok(v) = rx.pop() {
                    out.push(v);
                }
            }
            // Virtual sources are paced by the wall clock, 10 ms at a time.
            Feed::Wav { pcm, rate, pos, next } => {
                pace(next);
                let n = (*rate / 100) as usize;
                for _ in 0..n {
                    out.push(pcm[*pos]);
                    *pos = (*pos + 1) % pcm.len();
                }
            }
            Feed::Tone { tone, next } => {
                pace(next);
                let start = out.len();
                out.resize(start + BLOCK, 0.0);
                tone.fill(&mut out[start..]);
            }
        }
        Ok(())
    }
}

fn pace(next: &mut Instant) {
    let now = Instant::now();
    if *next > now {
        std::thread::sleep(*next - now);
    } else if now - *next > Duration::from_millis(200) {
        *next = now; // fell far behind (a stall): don't burst to catch up
    }
    *next += Duration::from_millis(10);
}

fn open_device(name: Option<&str>) -> Result<(Feed, String)> {
    let host = cpal::default_host();
    let device = match name {
        Some(n) => host
            .input_devices()
            .context("listing input devices")?
            .find(|d| d.to_string() == n)
            .with_context(|| format!("input device \"{n}\" not found"))?,
        None => host.default_input_device().context("no input device (no microphone connected?)")?,
    };
    let cfg = device.default_input_config().context("reading the microphone's format")?;
    let (rate, channels, format) = (cfg.sample_rate(), cfg.channels() as usize, cfg.sample_format());
    let config = cpal::StreamConfig { channels: cfg.channels(), sample_rate: rate, buffer_size: cpal::BufferSize::Default };
    let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(rate as usize); // 1 s
    let faults = Arc::new(StreamFaults::default());
    let f2 = faults.clone();
    let err_fn = move |e: cpal::Error| f2.report(&e);
    // Downmix in the callback: no allocation, drops samples if the worker stalls > 1 s.
    macro_rules! build {
        ($t:ty, $conv:expr) => {
            device.build_input_stream::<$t, _, _>(
                config,
                move |data: &[$t], _| {
                    for f in data.chunks(channels.max(1)) {
                        let s: f32 = f.iter().map(|v| $conv(*v)).sum::<f32>() / f.len() as f32;
                        let _ = tx.push(s);
                    }
                },
                err_fn,
                None,
            )
        };
    }
    let stream = match format {
        cpal::SampleFormat::F32 => build!(f32, |v: f32| v),
        cpal::SampleFormat::I16 => build!(i16, |v: i16| v as f32 / 32768.0),
        cpal::SampleFormat::U16 => build!(u16, |v: u16| (v as f32 - 32768.0) / 32768.0),
        cpal::SampleFormat::I32 => build!(i32, |v: i32| v as f32 / 2_147_483_648.0),
        other => bail!("unsupported microphone sample format {other:?}"),
    }
    .context("opening the microphone")?;
    stream.play().context("starting the microphone")?;
    let desc = format!("{device} ({rate} Hz, {channels} ch, {format:?})");
    Ok((Feed::Device { _stream: Some(stream), rx, rate, faults }, desc))
}

/// Runs one source until it fails, the source is changed, or `stop`.
fn run_source(shared: &CaptureShared, source: &MicSource, frames: &Sender<EncodedFrame>, tap: Option<&Sender<Tap>>, seq: &mut u16) -> Result<()> {
    let (feed, desc) = Feed::open(source)?;
    run_feed(shared, feed, desc, frames, tap, seq)
}

/// Runs an open feed until it fails, the source is changed, or `stop`.
fn run_feed(shared: &CaptureShared, mut feed: Feed, desc: String, frames: &Sender<EncodedFrame>, tap: Option<&Sender<Tap>>, seq: &mut u16) -> Result<()> {
    info!("voice: microphone {desc}");
    {
        let mut st = shared.status.lock().unwrap();
        st.device = Some(desc);
        st.error = None;
    }
    let restart_at = shared.restart.load(Ordering::Relaxed);
    let mut enc = OpusEncoder::new()?;
    let mut resampler = Resampler::new(feed.rate(), SAMPLE_RATE);
    let (mut dc, mut agc, mut vad) = (DcBlock::default(), Agc::default(), Vad::new(shared.vad_threshold_db()));
    let mut denoise = nnnoiseless::DenoiseState::new();
    let mut dec3 = Decimate3::default();
    let (mut raw, mut at48, mut frame) = (Vec::with_capacity(4096), Vec::with_capacity(4096), Vec::with_capacity(FRAME_SAMPLES));
    let mut block = [0f32; BLOCK];
    let mut den = [0f32; BLOCK];
    let mut was_tx = false;
    let t0 = Instant::now();
    let mut segment: Option<u64> = None;
    let mut next_segment = 1u64;
    let mut pcm16 = Vec::with_capacity(BLOCK / 3);
    let mut xruns_seen = 0u64;
    while !shared.stop.load(Ordering::Relaxed) {
        if shared.restart.load(Ordering::Relaxed) != restart_at {
            info!("voice: microphone source changed; reopening");
            return Ok(());
        }
        raw.clear();
        feed.read(&mut raw)?;
        let xruns = feed.xruns();
        if xruns != xruns_seen {
            // The device dropped a packet: the gap is dropped with it, the stream carries on.
            xruns_seen = xruns;
            shared.status.lock().unwrap().xruns = xruns;
            if xruns == 1 {
                info!("voice: microphone reported a buffer under/overrun; the stream carries on (further ones at debug)");
            } else {
                debug!("voice: microphone buffer under/overrun ({xruns} on this stream)");
            }
        }
        resampler.process(&raw, &mut at48);
        let mut used = 0;
        while at48.len() - used >= BLOCK {
            block.copy_from_slice(&at48[used..used + BLOCK]);
            used += BLOCK;
            dc.process(&mut block);
            if shared.denoise.load(Ordering::Relaxed) {
                // RNNoise works on 16-bit-scaled samples.
                block.iter_mut().for_each(|v| *v *= 32768.0);
                denoise.process_frame(&mut den, &block);
                for (b, d) in block.iter_mut().zip(den.iter()) {
                    *b = d / 32768.0;
                }
            }
            agc.enabled = shared.agc.load(Ordering::Relaxed);
            agc.process(&mut block, f32_load(&shared.gain));
            let db = level_db(&block);
            f32_store(&shared.level_db, db);
            vad.threshold_db = shared.vad_threshold_db();
            let speech = vad.update(db);

            // Transcription tap: VAD segments of the local mic at 16 kHz, whatever the tx mode.
            if let Some(tap) = tap {
                let t = t0.elapsed().as_secs_f32();
                match (speech, segment) {
                    (true, None) => {
                        segment = Some(next_segment);
                        let _ = tap.send(Tap::Begin(next_segment, t));
                        next_segment += 1;
                    }
                    (false, Some(id)) => {
                        let _ = tap.send(Tap::End(id, t));
                        segment = None;
                    }
                    _ => {}
                }
                if let Some(id) = segment {
                    pcm16.clear();
                    dec3.process(&block, &mut pcm16);
                    let _ = tap.send(Tap::Audio(id, pcm16.clone()));
                }
            }

            frame.extend_from_slice(&block);
            if frame.len() < FRAME_SAMPLES {
                continue;
            }
            let loopback = shared.loopback.load(Ordering::Relaxed);
            let want = match (loopback, shared.mode()) {
                // "Test mic" follows voice activation so you hear what others would.
                (true, TxMode::PushToTalk) => shared.ptt.load(Ordering::Relaxed) || speech,
                (_, TxMode::Off) => loopback && speech,
                (_, TxMode::PushToTalk) => shared.ptt.load(Ordering::Relaxed),
                (_, TxMode::VoiceActivation) => speech,
                (_, TxMode::Open) => true,
            };
            if want || was_tx {
                let opus = enc.encode(&frame)?;
                let end = !want;
                if frames.send(EncodedFrame { seq: *seq, end, opus, at: Instant::now(), loopback }).is_err() {
                    return Ok(()); // the game is shutting down
                }
                *seq = seq.wrapping_add(1);
                shared.frames_sent.fetch_add(1, Ordering::Relaxed);
            }
            was_tx = want;
            shared.transmitting.store(want, Ordering::Relaxed);
            frame.clear();
        }
        at48.drain(..used);
    }
    Ok(())
}

/// Drops the calling thread to below-normal priority (transcriber, playout's non-audio work).
pub fn lower_thread_priority() {
    #[cfg(windows)]
    // SAFETY: plain Win32 call on the current thread's pseudo-handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: on Linux, PRIO_PROCESS with who = 0 sets the calling thread's nice value.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 5);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_specs() {
        assert_eq!(MicSource::parse("default").unwrap(), MicSource::Device(None));
        assert_eq!(MicSource::parse("device:Headset (USB)").unwrap(), MicSource::Device(Some("Headset (USB)".into())));
        assert_eq!(MicSource::parse("wav:C:\\x\\a.wav").unwrap(), MicSource::Wav(PathBuf::from("C:\\x\\a.wav")));
        assert_eq!(MicSource::parse("tone:300").unwrap(), MicSource::Tone { hz: 300.0, on_ms: 0, off_ms: 0 });
        assert_eq!(MicSource::parse("tone:300:1500:700").unwrap(), MicSource::Tone { hz: 300.0, on_ms: 1500, off_ms: 700 });
        assert!(MicSource::parse("speaker:x").is_err());
    }

    /// The whole worker path on a virtual tone: frames come out encoded, in sequence.
    #[test]
    fn tone_source_produces_frames() {
        // Noise suppression off: RNNoise rightly treats a steady tone as noise.
        let shared = CaptureShared::new(MicSource::Tone { hz: 440.0, on_ms: 0, off_ms: 0 }, TxMode::Open, -45.0, 1.0, false);
        let (tx, rx) = std::sync::mpsc::channel();
        spawn(shared.clone(), tx, None);
        let mut got = vec![];
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.len() < 10 && Instant::now() < deadline {
            if let Ok(f) = rx.recv_timeout(Duration::from_millis(200)) {
                got.push(f);
            }
        }
        shared.stop.store(true, Ordering::Relaxed);
        assert!(got.len() >= 10, "only {} frames", got.len());
        assert!(got.windows(2).all(|w| w[1].seq == w[0].seq.wrapping_add(1)));
        assert!(got.iter().all(|f| !f.opus.is_empty() && !f.end));
        assert!(shared.level_db() > -40.0, "{}", shared.level_db());
    }

    /// Owner's HUD 2026-10-29: "Voice: microphone stream error: A buffer underrun or overrun
    /// occurred." A fake device stream (no microphone is opened) reports an xrun mid-run: frames
    /// keep coming in sequence, the status shows no error and counts the xrun. A real device
    /// error then ends the feed (the worker reopens it).
    #[test]
    fn device_xrun_keeps_the_stream_and_a_device_error_ends_it() {
        let shared = CaptureShared::new(MicSource::Device(None), TxMode::Open, -45.0, 1.0, false);
        let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(SAMPLE_RATE as usize);
        let faults = Arc::new(StreamFaults::default());
        let feed = Feed::Device { _stream: None, rx, rate: SAMPLE_RATE, faults: faults.clone() };
        // The fake callback: 10 ms of tone every 10 ms.
        let stop = Arc::new(AtomicBool::new(false));
        let producer = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut tone = Tone::new(440.0, 0, 0);
                let mut buf = [0f32; BLOCK];
                let mut next = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    pace(&mut next);
                    tone.fill(&mut buf);
                    for v in buf {
                        let _ = tx.push(v);
                    }
                }
            })
        };
        let (ftx, frx) = std::sync::mpsc::channel();
        let worker = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let mut seq = 0;
                run_feed(&shared, feed, "fake mic".into(), &ftx, None, &mut seq)
            })
        };
        let take = |n: usize| {
            let mut got = vec![];
            let deadline = Instant::now() + Duration::from_secs(5);
            while got.len() < n && Instant::now() < deadline {
                if let Ok(f) = frx.recv_timeout(Duration::from_millis(200)) {
                    got.push(f);
                }
            }
            got
        };
        let before = take(5);
        assert_eq!(before.len(), 5);
        faults.report(&cpal::Error::from(cpal::ErrorKind::Xrun));
        let after = take(10);
        assert_eq!(after.len(), 10, "the stream must carry on after an xrun");
        let all: Vec<&EncodedFrame> = before.iter().chain(after.iter()).collect();
        assert!(all.windows(2).all(|w| w[1].seq == w[0].seq.wrapping_add(1)), "frames stay in sequence across the xrun");
        {
            let st = shared.status.lock().unwrap();
            assert_eq!(st.error, None, "an xrun is not an error state");
            assert_eq!(st.xruns, 1);
            assert_eq!(st.device.as_deref(), Some("fake mic"));
        }
        faults.report(&cpal::Error::from(cpal::ErrorKind::DeviceNotAvailable));
        let r = worker.join().unwrap();
        let msg = format!("{:#}", r.expect_err("a device error ends the feed"));
        assert!(msg.starts_with("microphone stream error: "), "{msg}");
        stop.store(true, Ordering::Relaxed);
        producer.join().unwrap();
    }

    /// Reopen delays after a device error: 1, 2, 4, 8 s, then held at 8 s.
    #[test]
    fn reopen_backoff_doubles_to_a_cap() {
        let s: Vec<u64> = (1..=6).map(|n| backoff_after(n).as_secs()).collect();
        assert_eq!(s, [1, 2, 4, 8, 8, 8]);
    }
}
