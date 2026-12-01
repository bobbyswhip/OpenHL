//! The playout thread (docs/design/M9-voice-chat.md §5): owns every remote speaker's jitter
//! buffer and Opus decoder and keeps each speaker's output ring ~40 ms ahead of the audio
//! device. Pull-driven by the ring's fill level, so it follows the *device* clock (no drift) and
//! never Bevy's frame rate. A kira [`VoiceSoundData`] reads the ring on the audio thread; headless
//! clients use a null sink drained in real time, so the same path runs (and logs) without audio.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};

use bevy::log::warn;
use kira::{
    Frame,
    info::Info,
    sound::{Sound, SoundData},
};
use shared::voice::{FRAME_SAMPLES, SAMPLE_RATE};

use super::{
    codec::OpusDecoder,
    dsp::level_db,
    jitter::{JitterBuffer, JitterStats, Pop},
};

/// Keep this much decoded audio queued for the device (40 ms).
pub(crate) const TARGET_FILL: usize = (SAMPLE_RATE as usize / 1000) * 40;
/// Below this (10 ms) a missing frame is concealed instead of waited for.
const URGENT_FILL: usize = (SAMPLE_RATE as usize / 1000) * 10;
/// Ring capacity (0.5 s).
const RING: usize = SAMPLE_RATE as usize / 2;
/// Speaker id of the local "Test mic" loopback.
pub const LOOPBACK_ID: u64 = u64::MAX;

pub enum Sink {
    /// Feeds a kira [`VoiceSoundData`] (windowed client). While `discard` is set (rc111: the
    /// speaker's track is paused because its path is silent) nothing is pushed and the ring is
    /// drained as if played in real time, so decoding, levels and latency carry on unchanged.
    /// On resume the ring gets silence for what is still counted as queued, so the playout keeps
    /// its timing: an empty ring would make it run ahead of the network and conceal (rc111 run f1:
    /// 24 concealed frames and a sub-bass burst after a resume).
    Ring { prod: rtrb::Producer<f32>, discard: Arc<AtomicBool>, queued: f64, last: Instant, paused: bool },
    /// Headless: counts samples as if a device drained them in real time.
    Null { queued: f64, last: Instant },
}

/// `queued` samples drained at the device rate since `last`.
fn drain_real_time(queued: &mut f64, last: &mut Instant) -> usize {
    let now = Instant::now();
    *queued = (*queued - (now - *last).as_secs_f64() * SAMPLE_RATE as f64).max(0.0);
    *last = now;
    *queued as usize
}

impl Sink {
    pub fn null() -> Self {
        Sink::Null { queued: 0.0, last: Instant::now() }
    }

    pub fn ring(prod: rtrb::Producer<f32>, discard: Arc<AtomicBool>) -> Self {
        Sink::Ring { prod, discard, queued: 0.0, last: Instant::now(), paused: false }
    }

    /// Samples queued for the device now.
    pub(crate) fn fill(&mut self) -> usize {
        match self {
            Sink::Ring { prod, discard, queued, last, paused } => {
                if discard.load(Ordering::Relaxed) {
                    *paused = true;
                    return drain_real_time(queued, last);
                }
                if std::mem::take(paused) {
                    let n = drain_real_time(queued, last).min(prod.slots());
                    if let Ok(c) = prod.write_chunk_uninit(n) {
                        c.fill_from_iter(std::iter::repeat(0.0));
                    }
                }
                // Playing: the ring is the truth; remembered so a pause starts from it.
                let fill = RING - prod.slots();
                (*queued, *last) = (fill as f64, Instant::now());
                fill
            }
            Sink::Null { queued, last } => drain_real_time(queued, last),
        }
    }

    pub(crate) fn push(&mut self, pcm: &[f32]) {
        match self {
            Sink::Ring { discard, queued, .. } if discard.load(Ordering::Relaxed) => *queued += pcm.len() as f64,
            Sink::Ring { prod, .. } => {
                // A full ring (device stalled) drops the excess.
                let _ = prod.push_partial_slice(pcm);
            }
            Sink::Null { queued, .. } => *queued += pcm.len() as f64,
        }
    }
}

pub enum PlayoutCmd {
    AddSpeaker { id: u64, sink: Sink },
    Packet { id: u64, seq: u16, end: bool, opus: Vec<u8> },
    Remove { id: u64 },
}

/// What Bevy reads back per speaker (indicator, lip-sync, stats).
#[derive(Clone, Copy, Debug)]
pub struct SpeakerInfo {
    /// Level of the latest decoded 20 ms (dBFS); −120 when idle.
    pub level_db: f32,
    /// Audio is playing (or about to) for this speaker.
    pub talking: bool,
    pub jitter: JitterStats,
    pub decode_errors: u32,
    /// Frames decoded since the last stats window (played + FEC + PLC).
    pub decoded: u32,
    /// Sum of decoded levels (for the window's mean).
    pub level_sum: f32,
    pub last_packet: Instant,
}

#[derive(Default)]
pub struct PlayoutShared {
    pub speakers: Mutex<HashMap<u64, SpeakerInfo>>,
    pub stop: AtomicBool,
}

struct Speaker {
    jb: JitterBuffer,
    dec: OpusDecoder,
    sink: Sink,
    /// A decode error silences the speaker until then (a fresh decoder after it): a bad stream is
    /// not fed to the decoder frame after frame.
    silenced_until: Option<Instant>,
}

/// How long a speaker whose frame failed to decode stays silent.
pub const DECODE_ERROR_HOLD: Duration = Duration::from_secs(10);

pub fn spawn(shared: Arc<PlayoutShared>, rx: Receiver<PlayoutCmd>) {
    let r = std::thread::Builder::new().name("voice-playout".into()).spawn(move || {
        let mut speakers: HashMap<u64, Speaker> = HashMap::new();
        let mut pcm = vec![0f32; FRAME_SAMPLES];
        while !shared.stop.load(Ordering::Relaxed) {
            let mut new_packets: Vec<u64> = vec![];
            loop {
                match rx.try_recv() {
                    Ok(PlayoutCmd::AddSpeaker { id, sink }) => match OpusDecoder::new() {
                        Ok(dec) => {
                            speakers.insert(id, Speaker { jb: JitterBuffer::default(), dec, sink, silenced_until: None });
                        }
                        Err(e) => warn!("voice: decoder for {id:#x}: {e:#}"),
                    },
                    Ok(PlayoutCmd::Packet { id, seq, end, opus }) => {
                        if let Some(s) = speakers.get_mut(&id) {
                            if s.silenced_until.is_some_and(|t| Instant::now() < t) {
                                continue;
                            }
                            s.jb.push(seq, end, opus);
                            new_packets.push(id);
                        }
                    }
                    Ok(PlayoutCmd::Remove { id }) => {
                        speakers.remove(&id);
                        shared.speakers.lock().unwrap().remove(&id);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            }
            let mut infos = shared.speakers.lock().unwrap();
            for (&id, s) in speakers.iter_mut() {
                let info = infos.entry(id).or_insert(SpeakerInfo {
                    level_db: -120.0,
                    talking: false,
                    jitter: JitterStats::default(),
                    decode_errors: 0,
                    decoded: 0,
                    level_sum: 0.0,
                    last_packet: Instant::now(),
                });
                if new_packets.contains(&id) {
                    info.last_packet = Instant::now();
                }
                let mut produced = false;
                loop {
                    let fill = s.sink.fill();
                    if fill >= TARGET_FILL {
                        break;
                    }
                    // The next frame isn't here yet: wait for it while the device has audio left.
                    if s.jb.playing() && !next_ready(&s.jb) && fill > URGENT_FILL {
                        break;
                    }
                    let r = match s.jb.pop() {
                        Pop::Frame(p) => s.dec.decode(&p, &mut pcm),
                        // rc112: never the library's FEC / PLC (see `OpusDecoder::conceal`).
                        Pop::Fec(_) | Pop::Conceal => s.dec.conceal(&mut pcm),
                        Pop::Idle => break,
                    };
                    match r {
                        Ok(n) => {
                            s.sink.push(&pcm[..n]);
                            let db = level_db(&pcm[..n]);
                            info.level_db = db;
                            info.level_sum += db;
                            info.decoded += 1;
                            produced = true;
                        }
                        Err(e) => {
                            info.decode_errors += 1;
                            warn!("voice: speaker {id:#x}'s stream failed to decode ({e:#}); silent for {} s", DECODE_ERROR_HOLD.as_secs());
                            s.silenced_until = Some(Instant::now() + DECODE_ERROR_HOLD);
                            s.jb = JitterBuffer::default();
                            if let Ok(d) = OpusDecoder::new() {
                                s.dec = d;
                            }
                            break;
                        }
                    }
                }
                let queued = s.sink.fill();
                info.talking = s.jb.playing() || queued > 0;
                if !produced && queued == 0 {
                    info.level_db = -120.0;
                }
                info.jitter = s.jb.stats;
            }
            drop(infos);
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    if let Err(e) = r {
        warn!("voice: cannot start the playout thread: {e}");
    }
}

/// The jitter buffer has the frame it will play next.
fn next_ready(jb: &JitterBuffer) -> bool {
    jb.next_ready()
}

// ---------------------------------------------------------------------------
// kira side
// ---------------------------------------------------------------------------

/// A live voice stream for kira: 48 kHz mono samples from the playout ring, linearly resampled
/// to the device rate. Stops when its [`VoiceSoundHandle`] is dropped.
pub struct VoiceSoundData {
    pub rx: rtrb::Consumer<f32>,
    /// rc111: set while the track is paused; the ring's leftovers are thrown away, so a resumed
    /// voice starts with fresh audio.
    pub discard: Arc<AtomicBool>,
}

pub struct VoiceSoundHandle {
    alive: Arc<AtomicBool>,
}

impl Drop for VoiceSoundHandle {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

struct VoiceSound {
    rx: rtrb::Consumer<f32>,
    pos: f64,
    a: f32,
    b: f32,
    alive: Arc<AtomicBool>,
    discard: Arc<AtomicBool>,
}

impl SoundData for VoiceSoundData {
    type Error = ();
    type Handle = VoiceSoundHandle;

    fn into_sound(self) -> Result<(Box<dyn Sound>, Self::Handle), Self::Error> {
        let alive = Arc::new(AtomicBool::new(true));
        Ok((Box::new(VoiceSound { rx: self.rx, pos: 0.0, a: 0.0, b: 0.0, alive: alive.clone(), discard: self.discard }), VoiceSoundHandle { alive }))
    }
}

impl Sound for VoiceSound {
    /// Called by kira even while the track is paused: drop what a paused voice left queued.
    fn on_start_processing(&mut self) {
        if self.discard.load(Ordering::Relaxed) {
            let n = self.rx.slots();
            if let Ok(c) = self.rx.read_chunk(n) {
                c.commit_all();
            }
            (self.a, self.b) = (0.0, 0.0);
        }
    }

    fn process(&mut self, out: &mut [Frame], dt: f64, _info: &Info) {
        let step = dt * SAMPLE_RATE as f64;
        for f in out {
            while self.pos >= 1.0 {
                self.a = self.b;
                // Underrun = silence.
                self.b = self.rx.pop().unwrap_or(0.0);
                self.pos -= 1.0;
            }
            let s = self.a + (self.b - self.a) * self.pos as f32;
            *f = Frame::from_mono(s);
            self.pos += step;
        }
    }

    fn finished(&self) -> bool {
        !self.alive.load(Ordering::Relaxed)
    }
}

/// A ring for a new kira-played speaker.
pub fn ring() -> (rtrb::Producer<f32>, rtrb::Consumer<f32>) {
    rtrb::RingBuffer::new(RING)
}
