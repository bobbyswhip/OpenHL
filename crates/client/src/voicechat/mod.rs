//! M9 voice chat (docs/design/M9-voice-chat.md): microphone → Opus → server relay (proximity,
//! mutes, rate limits) → per-speaker jitter buffer → 3D kira playback on the speaker's character,
//! muffled by walls, with a speaking indicator, a mouth hook and a transcription tap.
//!
//! rc109: between rooms a voice is heard the way HL's Wwise rooms and portals carry sound
//! (`crate::sfx::acoustics`): through the open doorway (from its direction, round the corner,
//! diffracted) or through the wall (HL's castle walls let nothing through), with the listener
//! room's reverb. In the speaker's own room the wall-count muffling below still applies to what
//! stands in the way. `OPENHL_ACOUSTICS=0` = the wall count only (rc108).
//!
//! Threads: [`capture`] (mic/virtual mic → encoded frames), [`playout`] (jitter buffers +
//! decoders → per-speaker rings), optionally [`transcribe`]. Bevy only moves frames between them
//! and lightyear, positions the tracks, and draws the UI ([`ui`]).
//!
//! Flags (`openhl play`): `--mic <default|device:<name>|wav:<file>|tone:<hz>[:on:off]>` (env
//! `OPENHL_MIC`), `--voice-mode <ptt|vad|open|off>`, `--voice-stats <s>`, `--voice-mute
//! <name>[@<secs>]`, `--no-voicechat`. Settings: `<OpenHL home>/voice.ron` (`shared::paths`)
//! (`OPENHL_VOICE_SETTINGS` overrides; headless bots never read or write it).
//!
//! rc110 (test tooling): `OPENHL_VOICE_TAP=<file.wav>` on a headless bot mixes the voices it hears
//! through the same kira voice mixer as a windowed client (3D position, path gain, low-pass,
//! room reverb) into that WAV instead of a sound card, paced at real time. No speakers.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod capture;
pub mod codec;
pub mod dsp;
pub mod jitter;
pub mod mouth;
pub mod playout;
pub mod transcribe;
pub mod ui;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
    },
    time::Duration,
};

use anyhow::Context;
use avian3d::prelude::*;
use bevy::prelude::*;
use kira::{
    AudioManager, AudioManagerSettings, Decibels, Easing, Tween,
    effect::filter::{FilterBuilder, FilterHandle},
    listener::{ListenerHandle, ListenerId},
    track::{SpatialTrackBuilder, SpatialTrackHandle},
};
use lightyear::prelude::*;
use serde::{Deserialize, Serialize};
use shared::{
    combat::PlayerId,
    net::{PlayerName, ReliableChannel},
    voice::{VOICE_RANGE_M, VoiceChannel, VoiceDown, VoiceMute, VoiceUp},
};

use capture::{CaptureShared, EncodedFrame, MicSource, TxMode};
use playout::{LOOPBACK_ID, PlayoutCmd, PlayoutShared, Sink};
use transcribe::TranscriptEvent;

use crate::{
    camera::LocalPlayer,
    net::{NetClient, NetStatus, RemoteView},
    sfx::acoustics::{self, Heard, Route},
};

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// The player's voice settings (the F1 screen), persisted as RON.
#[derive(Resource, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoicePrefs {
    /// Input device name (`None` = system default).
    pub device: Option<String>,
    pub mode: TxMode,
    /// Push-to-talk key (a `KeyCode` name, e.g. `KeyV`).
    pub ptt_key: String,
    /// Voice activation threshold (dBFS of the processed mic).
    pub vad_threshold_db: f32,
    /// Mic gain before AGC (linear).
    pub mic_gain: f32,
    /// Everyone's voice volume (dB).
    pub volume_db: f32,
    pub noise_suppression: bool,
    /// Muted players by name.
    pub muted: Vec<String>,
    /// The first-run hint was shown.
    pub seen_intro: bool,
}

impl Default for VoicePrefs {
    fn default() -> Self {
        Self {
            device: None,
            mode: TxMode::PushToTalk,
            ptt_key: "KeyV".into(),
            vad_threshold_db: -42.0,
            mic_gain: 1.0,
            volume_db: 0.0,
            noise_suppression: true,
            muted: vec![],
            seen_intro: false,
        }
    }
}

fn prefs_path() -> PathBuf {
    if let Some(p) = std::env::var_os("OPENHL_VOICE_SETTINGS") {
        return PathBuf::from(p);
    }
    shared::paths::openhl_path("voice.ron").unwrap_or_else(|| std::env::temp_dir().join("OpenHL").join("voice.ron"))
}

impl VoicePrefs {
    /// `(prefs, existed)`.
    fn load() -> (Self, bool) {
        match std::fs::read_to_string(prefs_path()) {
            Ok(t) => (ron::from_str(&t).unwrap_or_default(), true),
            Err(_) => (Self::default(), false),
        }
    }

    pub fn save(&self) {
        let p = prefs_path();
        let r = (|| -> anyhow::Result<()> {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&p, ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())?)?;
            Ok(())
        })();
        if let Err(e) = r {
            warn!("voice: cannot save settings to {}: {e:#}", p.display());
        }
    }

    pub fn ptt(&self) -> KeyCode {
        key_from_name(&self.ptt_key).unwrap_or(KeyCode::KeyV)
    }

    pub fn is_muted(&self, name: &str) -> bool {
        self.muted.iter().any(|m| m.eq_ignore_ascii_case(name))
    }
}

/// Keys allowed for push-to-talk (name ↔ code).
pub const PTT_KEYS: &[(&str, KeyCode)] = &[
    ("KeyV", KeyCode::KeyV),
    ("KeyT", KeyCode::KeyT),
    ("KeyB", KeyCode::KeyB),
    ("KeyX", KeyCode::KeyX),
    ("KeyZ", KeyCode::KeyZ),
    ("KeyH", KeyCode::KeyH),
    ("KeyK", KeyCode::KeyK),
    ("KeyO", KeyCode::KeyO),
    ("KeyU", KeyCode::KeyU),
    ("KeyJ", KeyCode::KeyJ),
    ("CapsLock", KeyCode::CapsLock),
    ("Tab", KeyCode::Tab),
    ("Backquote", KeyCode::Backquote),
    ("AltLeft", KeyCode::AltLeft),
    ("AltRight", KeyCode::AltRight),
    ("ControlRight", KeyCode::ControlRight),
    ("ShiftRight", KeyCode::ShiftRight),
    ("Backslash", KeyCode::Backslash),
    ("Quote", KeyCode::Quote),
    ("Comma", KeyCode::Comma),
    ("Period", KeyCode::Period),
    ("Slash", KeyCode::Slash),
    ("Numpad0", KeyCode::Numpad0),
    ("NumpadEnter", KeyCode::NumpadEnter),
];

pub fn key_from_name(n: &str) -> Option<KeyCode> {
    PTT_KEYS.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, c)| *c)
}

pub fn key_name(k: KeyCode) -> Option<&'static str> {
    PTT_KEYS.iter().find(|(_, c)| *c == k).map(|(n, _)| *n)
}

/// Short label for a key name (`KeyV` -> `V`).
pub fn key_label(n: &str) -> String {
    n.strip_prefix("Key").unwrap_or(n).to_owned()
}

// ---------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------

/// Voice flags of `openhl play` (and the bots).
#[derive(Clone, Debug, Default)]
pub struct VoiceArgs {
    pub disabled: bool,
    pub mic: Option<MicSource>,
    pub mode: Option<TxMode>,
    pub stats_secs: Option<f32>,
    /// `--voice-mute <name>[@<secs>]` (tests): mute `name`, after `secs` since joining.
    pub mute: Vec<(String, f32)>,
}

pub const USAGE: &str = "  --mic <spec>              voice input: default | device:<name> | wav:<file.wav> (looped) | tone:<hz>[:<on_ms>:<off_ms>]
                            (env OPENHL_MIC; wav/tone are virtual mics for tests)
  --voice-mode <m>          ptt | vad | open | off (default: settings, ptt; virtual mics default to open)
  --voice-stats <secs>      log voice frames sent/received/FEC/PLC/levels every <secs>
  --voice-mute <name>[@s]   mute that player (after s seconds) — tests the server-side mute
  --no-voicechat            no microphone, no voice playback";

impl VoiceArgs {
    pub fn parse_flag(&mut self, flag: &str, mut value: impl FnMut() -> anyhow::Result<String>) -> anyhow::Result<bool> {
        match flag {
            "--no-voicechat" => self.disabled = true,
            "--mic" => self.mic = Some(MicSource::parse(&value()?)?),
            "--voice-mode" => {
                let v = value()?;
                self.mode = Some(TxMode::parse(&v).with_context(|| format!("--voice-mode {v}: ptt | vad | open | off"))?);
            }
            "--voice-stats" => self.stats_secs = Some(value()?.parse().context("--voice-stats")?),
            "--voice-mute" => {
                let v = value()?;
                let (name, at) = match v.split_once('@') {
                    Some((n, s)) => (n.to_owned(), s.parse().context("--voice-mute <name>@<secs>")?),
                    None => (v, 0.0),
                };
                self.mute.push((name, at));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Fills `mic` from env `OPENHL_MIC` when no flag gave one. Capture (agent test) runs, i.e.
    /// `OPENHL_CAPTURE_DIR` set, never open the real microphone: without an explicit `--mic` /
    /// `OPENHL_MIC` (virtual wav/tone mics) voice chat is disabled.
    pub fn finish(mut self) -> anyhow::Result<Self> {
        if self.mic.is_none()
            && let Ok(v) = std::env::var("OPENHL_MIC")
        {
            self.mic = Some(MicSource::parse(&v)?);
        }
        if self.mic.is_none() && std::env::var_os("OPENHL_CAPTURE_DIR").is_some() {
            self.disabled = true;
        }
        Ok(self)
    }
}

// ---------------------------------------------------------------------------
// Plugin + runtime state
// ---------------------------------------------------------------------------

pub struct VoiceChatPlugin {
    pub args: VoiceArgs,
    pub headless: bool,
}

/// The settings screen is open (shared with `ui`).
#[derive(Resource, Default)]
pub struct VoiceUiState {
    pub open: bool,
    /// Waiting for a key press to become the PTT key.
    pub capturing_key: bool,
    pub devices: Vec<String>,
    pub intro_until: Option<f32>,
}

/// Everything running.
#[derive(Resource)]
pub struct VoiceChat {
    pub capture: Arc<CaptureShared>,
    capture_started: bool,
    frames_tx: Sender<EncodedFrame>,
    frames_rx: Mutex<Receiver<EncodedFrame>>,
    pub playout: Arc<PlayoutShared>,
    cmd: Mutex<Sender<PlayoutCmd>>,
    transcripts_tx: Sender<TranscriptEvent>,
    transcripts_rx: Mutex<Receiver<TranscriptEvent>>,
    audio: Option<Mutex<VoiceAudio>>,
    headless: bool,
    /// Speakers fed to the playout thread.
    known: HashSet<u64>,
    /// Server-side mutes we asked for (PlayerIds).
    muted_ids: HashSet<u64>,
    joined_at: Option<f32>,
    pending_mutes: Vec<(String, f32)>,
    stats: VoiceStats,
    stats_secs: f32,
    /// Speaker id → its replicated entity, rebuilt every frame.
    pub speakers: HashMap<u64, Entity>,
}

#[derive(Default)]
struct VoiceStats {
    window_start: f32,
    sent: u32,
    stale_dropped: u32,
    /// Frames from the server that our encoder could not have made (dropped before decoding).
    invalid: u32,
    received: HashMap<u64, u32>,
    last_jitter: HashMap<u64, jitter::JitterStats>,
}

struct SpeakerTrack {
    track: SpatialTrackHandle,
    filter: FilterHandle,
    _sound: playout::VoiceSoundHandle,
    /// rc111: shared with the playout sink and the kira sound; set while the track is paused.
    discard: Arc<AtomicBool>,
    gate: Gate,
    /// 0 clear, 1 one wall, 2 deeper.
    occlusion: u8,
    next_ray: f32,
    /// rc109: how this voice reaches us between rooms (`None`: off / rooms not loaded).
    heard: Option<Heard>,
}

struct VoiceAudio {
    /// The sound card, or the offline tap (`OPENHL_VOICE_TAP`, [`crate::audio::out`]).
    manager: AudioManager<crate::audio::out::OutBackend>,
    listener: ListenerHandle,
    listener_id: ListenerId,
    tracks: HashMap<u64, SpeakerTrack>,
    /// rc109: the listener room's reverb for voices (HL's aux bus of the room, as the SFX mix).
    reverb: Option<crate::sfx::reverb::ReverbSend>,
    reverb_bus: Option<String>,
    /// rc111: denormal guards on the reverb and every voice's filter (off only in the cost test).
    guard: bool,
}

/// rc111: a voice whose path is silent (another room behind a shut door, muted volume) costs
/// nothing: once its target level has been silent for [`Gate::HOLD_S`] (the 300 ms level fade is
/// over by then) its kira track is paused (no decode into the ring, no filter, no reverb send),
/// and it resumes the moment the level is audible again, fading in from silence. While paused the
/// playout thread keeps decoding and discarding at real time (levels, mouths and latency carry on).
#[derive(Default, Debug)]
struct Gate {
    silent_since: Option<f32>,
    paused: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum GateStep {
    Stay,
    Pause,
    Resume,
}

impl Gate {
    const HOLD_S: f32 = 0.5;

    fn step(&mut self, silent: bool, now: f32) -> GateStep {
        if !silent {
            self.silent_since = None;
            if self.paused {
                self.paused = false;
                return GateStep::Resume;
            }
            return GateStep::Stay;
        }
        let since = *self.silent_since.get_or_insert(now);
        if !self.paused && now - since >= Self::HOLD_S {
            self.paused = true;
            return GateStep::Pause;
        }
        GateStep::Stay
    }
}

/// The pause/resume fade on top of the level's own 300 ms fade (a paused track is silent already).
const GATE_FADE: Tween = Tween { start_time: kira::StartTime::Immediate, duration: Duration::from_millis(100), easing: Easing::Linear };

impl SpeakerTrack {
    /// Sets the voice's level (dB, 300 ms fade) and pauses or resumes the track behind it.
    fn set_level(&mut self, db: f32, now: f32) {
        self.track.set_volume(Decibels(db), Tween { duration: Duration::from_millis(300), ..default() });
        match self.gate.step(Decibels(db) <= Decibels::SILENCE, now) {
            GateStep::Pause => {
                self.track.pause(GATE_FADE);
                self.discard.store(true, Ordering::Relaxed);
            }
            GateStep::Resume => {
                self.discard.store(false, Ordering::Relaxed);
                self.track.resume(GATE_FADE);
            }
            GateStep::Stay => {}
        }
    }
}

/// rc109: a voice in another room is heard through HL's rooms and portals; in the same room (or
/// with the model off) the wall count applies.
fn between_rooms(h: Option<&Heard>) -> Option<&Heard> {
    h.filter(|h| h.route != Route::Direct)
}

impl VoiceChat {
    fn playout(&self, c: PlayoutCmd) {
        let _ = self.cmd.lock().unwrap().send(c);
    }
}

impl Plugin for VoiceChatPlugin {
    fn build(&self, app: &mut App) {
        if self.args.disabled {
            info!("voice: off (--no-voicechat)");
            return;
        }
        // Headless bots never read or write the player's settings file.
        let (mut prefs, existed) = if self.headless { (VoicePrefs::default(), true) } else { VoicePrefs::load() };
        let source = self.args.mic.clone().unwrap_or_else(|| MicSource::Device(prefs.device.clone()));
        let virt = source.is_virtual();
        // Headless bots never open a real microphone: without `--mic wav:/tone:` they only listen.
        let listen_only = self.headless && !virt;
        // Virtual mics transmit continuously unless told otherwise; a tone isn't speech to RNNoise.
        let mode = if listen_only { TxMode::Off } else { self.args.mode.unwrap_or(if virt { TxMode::Open } else { prefs.mode }) };
        if self.args.mode.is_some() || virt {
            prefs.mode = mode; // in-memory only: flags never overwrite saved settings (save() is user-driven)
        }
        let denoise = prefs.noise_suppression && !matches!(source, MicSource::Tone { .. });
        let capture = CaptureShared::new(source, mode, prefs.vad_threshold_db, prefs.mic_gain, denoise);
        let playout = Arc::new(PlayoutShared::default());
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        playout::spawn(playout.clone(), cmd_rx);
        let (frames_tx, frames_rx) = std::sync::mpsc::channel();
        let (transcripts_tx, transcripts_rx) = std::sync::mpsc::channel();
        let tap = if self.headless { std::env::var_os("OPENHL_VOICE_TAP").map(PathBuf::from) } else { None };
        if tap.is_some() {
            // A headless bot has no other kira manager: everything it would play goes to the tap.
            crate::audio::out::go_offline();
        }
        let audio = if self.headless && tap.is_none() { None } else { open_audio() };
        if let (Some(path), true) = (tap, audio.is_some()) {
            spawn_tap(path, playout.clone());
        }
        info!(
            "voice: on ({} mode, {}, playback {})",
            mode.label(),
            if listen_only {
                "listen only (headless bots never open a real microphone)"
            } else if virt {
                "virtual mic"
            } else {
                "microphone opens on join"
            },
            if audio.is_some() { "kira 3D" } else { "null sink (no audio device)" }
        );
        app.insert_resource(prefs)
            .insert_resource(VoiceChat {
                capture,
                capture_started: false,
                frames_tx,
                frames_rx: Mutex::new(frames_rx),
                playout,
                cmd: Mutex::new(cmd_tx),
                transcripts_tx,
                transcripts_rx: Mutex::new(transcripts_rx),
                audio: audio.map(Mutex::new),
                headless: self.headless,
                known: HashSet::new(),
                muted_ids: HashSet::new(),
                joined_at: None,
                pending_mutes: self.args.mute.clone(),
                stats: VoiceStats::default(),
                stats_secs: self.args.stats_secs.unwrap_or(if self.headless { 5.0 } else { 0.0 }),
                speakers: HashMap::new(),
            })
            .init_resource::<VoiceUiState>()
            .add_message::<TranscriptEvent>()
            .add_systems(
                Update,
                (start_capture, map_speakers, send_frames, receive_frames, apply_mutes, update_tracks, occlusion, transcripts, log_stats).chain(),
            )
            .add_systems(Last, shutdown_on_exit);
        if !self.headless {
            app.init_resource::<crate::camera::InputBlocked>().add_plugins(ui::VoiceUiPlugin { first_run: !existed });
            app.add_systems(PostUpdate, mouth::drive_mouths.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate).before(crate::face::FaceSet::Compose));
        }
    }
}

/// rc110: pulls the offline voice mix at real time into a 32-bit float stereo WAV at `path` (float:
/// `OPENHL_TEST_VOLUME`'s -60 dB would sink a voice below 16-bit resolution; the header claims the
/// longest size, so the file reads while it grows and after the bot is stopped).
fn spawn_tap(path: PathBuf, shared: Arc<PlayoutShared>) {
    std::thread::spawn(move || {
        use std::io::Write;
        let rate = crate::audio::out::OFFLINE_RATE;
        let Ok(mut f) = std::fs::File::create(&path).map(std::io::BufWriter::new) else {
            warn!("voice tap: cannot write {}", path.display());
            return;
        };
        let mut h = Vec::with_capacity(44);
        h.extend_from_slice(b"RIFF");
        h.extend_from_slice(&u32::MAX.to_le_bytes());
        h.extend_from_slice(b"WAVEfmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        h.extend_from_slice(&3u16.to_le_bytes());
        h.extend_from_slice(&2u16.to_le_bytes());
        h.extend_from_slice(&rate.to_le_bytes());
        h.extend_from_slice(&(rate * 8).to_le_bytes());
        h.extend_from_slice(&8u16.to_le_bytes());
        h.extend_from_slice(&32u16.to_le_bytes());
        h.extend_from_slice(b"data");
        h.extend_from_slice(&(u32::MAX - 36).to_le_bytes());
        let _ = f.write_all(&h);
        let t0 = std::time::Instant::now();
        info!("voice tap: mixing into {} from now ({rate} Hz stereo, 32-bit float)", path.display());
        let (mut done, mut buf, mut since_flush) = (0u64, Vec::new(), 0u64);
        // The mixer's cost: render time per second of audio, logged every 10 s of audio.
        let (mut cost, mut cost_frames, mut peak, mut mixers) = (Duration::ZERO, 0u64, 0f32, 0usize);
        while !shared.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            let due = (t0.elapsed().as_secs_f64() * rate as f64) as u64;
            if due <= done {
                continue;
            }
            let n = (due - done) as usize;
            buf.clear();
            let c0 = std::time::Instant::now();
            mixers = crate::audio::out::render(n, &mut buf);
            cost += c0.elapsed();
            cost_frames += n as u64;
            peak = buf.iter().fold(peak, |m, x| m.max(x.abs()));
            if cost_frames >= rate as u64 * 10 {
                info!("voice tap: mixer cost {:.2} ms per second of audio ({mixers} mixer(s), peak {:.1} dBFS)", cost.as_secs_f64() * 1000.0 * rate as f64 / cost_frames as f64, 20.0 * peak.max(1e-9).log10());
                (cost, cost_frames, peak) = (Duration::ZERO, 0, 0.0);
            }
            let bytes: Vec<u8> = buf.iter().flat_map(|x| x.to_le_bytes()).collect();
            let _ = f.write_all(&bytes);
            done = due;
            since_flush += n as u64;
            if since_flush >= rate as u64 / 4 {
                let _ = f.flush();
                since_flush = 0;
            }
        }
        let _ = f.flush();
    });
}

fn open_audio() -> Option<VoiceAudio> {
    open_audio_with(true)
}

/// [`open_audio`]; `guard: false` (no denormal guards) only for the cost test.
fn open_audio_with(guard: bool) -> Option<VoiceAudio> {
    let mut manager = match AudioManager::<crate::audio::out::OutBackend>::new(AudioManagerSettings::default()) {
        Ok(m) => m,
        Err(e) => {
            warn!("voice: no audio output ({e}); voice chat will be silent");
            return None;
        }
    };
    // rc110: the voice tap writes a file and never reaches a device: no test volume there (kira's
    // -60 dB is `Decibels::SILENCE`, so `OPENHL_TEST_VOLUME=0.001` would mute the tap entirely).
    if !crate::audio::out::offline() {
        crate::audio::apply_test_volume(&mut manager);
    }
    let reverb = if acoustics::enabled() { crate::sfx::reverb::build_send_with(&mut manager, guard) } else { None };
    let rot = mint::Quaternion { v: mint::Vector3 { x: 0.0, y: 0.0, z: 0.0 }, s: 1.0 };
    match manager.add_listener(mint::Vector3 { x: 0.0, y: 0.0, z: 0.0 }, rot) {
        Ok(listener) => {
            let listener_id = listener.id();
            Some(VoiceAudio { manager, listener, listener_id, tracks: HashMap::new(), reverb, reverb_bus: None, guard })
        }
        Err(e) => {
            warn!("voice: no spatial listener ({e}); voice chat will be silent");
            None
        }
    }
}

fn to_mint(v: Vec3) -> mint::Vector3<f32> {
    mint::Vector3 { x: v.x, y: v.y, z: v.z }
}

/// Opens the microphone once we're in the game (online) — or when the settings screen is used —
/// and the mode isn't Off. Also starts the transcription tap.
fn start_capture(mut vc: ResMut<VoiceChat>, status: Option<Res<NetStatus>>, ui: Res<VoiceUiState>, time: Res<Time<Real>>) {
    let joined = status.as_ref().is_some_and(|s| s.joined_as.is_some());
    if joined && vc.joined_at.is_none() {
        vc.joined_at = Some(time.elapsed_secs());
    }
    if vc.capture_started {
        return;
    }
    let wanted = (joined && vc.capture.mode() != TxMode::Off) || ui.open;
    if !wanted {
        return;
    }
    vc.capture_started = true;
    let engine = transcribe::from_env();
    let tap = if engine.name() == "off" { None } else { transcribe::spawn(engine, vc.transcripts_tx.clone()) };
    capture::spawn(vc.capture.clone(), vc.frames_tx.clone(), tap);
}

/// PlayerId → replicated entity, for every remote character.
fn map_speakers(mut vc: ResMut<VoiceChat>, remotes: Query<(Entity, &PlayerId), (With<RemoteView>, Without<LocalPlayer>)>) {
    vc.speakers.clear();
    for (e, id) in &remotes {
        vc.speakers.insert(id.0, e);
    }
}

/// Encoded mic frames → the server (or the local playout while "Test mic" is on).
fn send_frames(
    mut vc: ResMut<VoiceChat>,
    status: Option<Res<NetStatus>>,
    mut client: Query<&mut MessageSender<VoiceUp>, (With<NetClient>, With<Connected>)>,
    listener: Query<&GlobalTransform, With<Camera3d>>,
) {
    let frames: Vec<EncodedFrame> = vc.frames_rx.lock().unwrap().try_iter().collect();
    if frames.is_empty() {
        return;
    }
    let joined = status.as_ref().is_some_and(|s| s.joined_as.is_some());
    let mut tx = client.single_mut().ok();
    for f in frames {
        if f.at.elapsed() > Duration::from_millis(300) {
            vc.stats.stale_dropped += 1; // the game stalled: late voice is worse than none
            continue;
        }
        if f.loopback {
            if !vc.known.contains(&LOOPBACK_ID) {
                let pos = listener.iter().next().map(GlobalTransform::translation).unwrap_or_default();
                add_speaker(&mut vc, LOOPBACK_ID, pos);
            }
            vc.playout(PlayoutCmd::Packet { id: LOOPBACK_ID, seq: f.seq, end: f.end, opus: f.opus });
            continue;
        }
        if let (true, Some(tx)) = (joined, tx.as_mut()) {
            tx.send::<VoiceChannel>(VoiceUp { seq: f.seq, end: f.end, opus: f.opus });
            vc.stats.sent += 1;
        }
    }
}

/// A kira spatial track for speaker `id` at `pos`, playing from the sink returned with it.
fn new_track(a: &mut VoiceAudio, id: u64, pos: Vec3) -> Option<(SpeakerTrack, Sink)> {
    let (prod, cons) = playout::ring();
    let discard = Arc::new(AtomicBool::new(false));
    let mut builder = SpatialTrackBuilder::new()
        .distances((1.5, VOICE_RANGE_M))
        .attenuation_function(Easing::OutPowi(2))
        .spatialization_strength(if id == LOOPBACK_ID { 0.0 } else { 0.85 });
    if a.guard {
        // Speech gaps feed the filter exact zeros; its state would decay into subnormal floats.
        builder.add_effect(crate::sfx::reverb::DENORMAL_GUARD);
    }
    let filter = builder.add_effect(FilterBuilder::new().cutoff(20_000.0));
    if id != LOOPBACK_ID
        && let Some(rv) = &a.reverb
    {
        builder = builder.with_send(&rv.send, Decibels(0.0));
    }
    let listener_id = a.listener_id;
    let mut track = a
        .manager
        .add_spatial_sub_track(listener_id, to_mint(pos), builder)
        .map_err(|e| warn!("voice: no spatial track slot for {id:#x} ({e}); this speaker is silent"))
        .ok()?;
    let sound = track.play(playout::VoiceSoundData { rx: cons, discard: discard.clone() }).ok()?;
    let t = SpeakerTrack { track, filter, _sound: sound, discard: discard.clone(), gate: Gate::default(), occlusion: 0, next_ray: 0.0, heard: None };
    Some((t, Sink::ring(prod, discard)))
}

/// Registers a speaker with the playout thread (and, windowed, a kira spatial track).
fn add_speaker(vc: &mut VoiceChat, id: u64, pos: Vec3) {
    vc.known.insert(id);
    let sink = match &vc.audio {
        Some(audio) => {
            let mut a = audio.lock().unwrap();
            match new_track(&mut a, id, pos) {
                Some((t, sink)) => {
                    a.tracks.insert(id, t);
                    sink
                }
                None => Sink::null(),
            }
        }
        None => Sink::null(),
    };
    vc.playout(PlayoutCmd::AddSpeaker { id, sink });
}

fn remove_speaker(vc: &mut VoiceChat, id: u64) {
    vc.known.remove(&id);
    if let Some(audio) = &vc.audio {
        audio.lock().unwrap().tracks.remove(&id);
    }
    vc.playout(PlayoutCmd::Remove { id });
}

/// Most remote speakers with a decoder at once (a hostile server can't make the client allocate
/// a decoder and track per made-up speaker id; voice reaches 40 m, so real crowds stay far below).
const MAX_SPEAKERS: usize = 32;

/// Server frames → the playout thread.
fn receive_frames(
    mut vc: ResMut<VoiceChat>,
    prefs: Res<VoicePrefs>,
    mut client: Query<&mut MessageReceiver<VoiceDown>, With<NetClient>>,
    views: Query<(&RemoteView, Option<&PlayerName>)>,
) {
    let Ok(mut rx) = client.single_mut() else { return };
    let frames: Vec<VoiceDown> = rx.receive().collect();
    for f in frames {
        // docs/design/security.md "Voice frames": only frames our encoder makes reach the
        // (memory-unsafe) decoder, only from a player the server replicated, and at most
        // MAX_SPEAKERS decoders at once.
        if !shared::voice::valid_frame(&f.opus) {
            vc.stats.invalid += 1;
            continue;
        }
        let ent = vc.speakers.get(&f.speaker).copied();
        if ent.is_none() || (!vc.known.contains(&f.speaker) && vc.known.len() >= MAX_SPEAKERS) {
            continue;
        }
        let view = ent.and_then(|e| views.get(e).ok());
        // Locally muted (a mute the server hasn't applied yet): drop.
        if view.and_then(|(_, n)| n).is_some_and(|n| prefs.is_muted(&n.0)) {
            continue;
        }
        if !vc.known.contains(&f.speaker) {
            let pos = view.map_or(Vec3::ZERO, |(v, _)| v.pos + Vec3::Y * 0.6);
            let name = view.and_then(|(_, n)| n).map_or_else(|| format!("{:#x}", f.speaker), |n| n.0.clone());
            info!("voice: hearing \"{name}\" for the first time");
            add_speaker(&mut vc, f.speaker, pos);
        }
        *vc.stats.received.entry(f.speaker).or_default() += 1;
        vc.playout(PlayoutCmd::Packet { id: f.speaker, seq: f.seq, end: f.end, opus: f.opus });
    }
}

/// Keeps the server's mute list in step with the settings (by name → PlayerId) and runs the
/// `--voice-mute` test schedule.
fn apply_mutes(
    mut vc: ResMut<VoiceChat>,
    mut prefs: ResMut<VoicePrefs>,
    time: Res<Time<Real>>,
    names: Query<(&PlayerId, &PlayerName), With<RemoteView>>,
    mut client: Query<&mut MessageSender<VoiceMute>, (With<NetClient>, With<Connected>)>,
) {
    if let Some(t0) = vc.joined_at {
        let now = time.elapsed_secs() - t0;
        let due: Vec<String> = vc.pending_mutes.iter().filter(|(_, at)| now >= *at).map(|(n, _)| n.clone()).collect();
        if !due.is_empty() {
            vc.pending_mutes.retain(|(_, at)| now < *at);
            for n in due {
                info!("voice: muting \"{n}\" (--voice-mute)");
                if !prefs.is_muted(&n) {
                    prefs.muted.push(n); // in memory; --voice-mute never saves
                }
            }
        }
    }
    let Ok(mut tx) = client.single_mut() else { return };
    let mut want: HashSet<u64> = HashSet::new();
    for (id, name) in &names {
        if prefs.is_muted(&name.0) {
            want.insert(id.0);
        }
    }
    let add: Vec<u64> = want.difference(&vc.muted_ids).copied().collect();
    // Unmute only players still around (a muted player who left stays muted by name).
    let present: HashSet<u64> = names.iter().map(|(id, _)| id.0).collect();
    let remove: Vec<u64> = vc.muted_ids.difference(&want).filter(|id| present.contains(id)).copied().collect();
    for id in add {
        tx.send::<ReliableChannel>(VoiceMute { target: id, muted: true });
        vc.muted_ids.insert(id);
        if vc.known.contains(&id) {
            remove_speaker(&mut vc, id);
        }
    }
    for id in remove {
        tx.send::<ReliableChannel>(VoiceMute { target: id, muted: false });
        vc.muted_ids.remove(&id);
    }
}

/// Listener on the camera, each speaker's track on their head; drops speakers who left or went
/// quiet for a long time.
fn update_tracks(
    mut vc: ResMut<VoiceChat>,
    prefs: Res<VoicePrefs>,
    time: Res<Time<Real>>,
    views: Query<&RemoteView>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    me: Query<&Transform, With<LocalPlayer>>,
) {
    // Windowed: the camera hears; a headless bot with a voice tap: its head (as `occlusion`).
    let listener = cams.iter().next().map(|t| (t.translation(), t.rotation())).or_else(|| me.single().ok().map(|t| (t.translation + Vec3::Y * 0.6, t.rotation)));
    let stale: Vec<u64> = {
        let infos = vc.playout.speakers.lock().unwrap();
        vc.known
            .iter()
            .copied()
            .filter(|id| {
                let quiet = infos.get(id).is_some_and(|i| !i.talking && i.last_packet.elapsed() > Duration::from_secs(30));
                let gone = *id != LOOPBACK_ID && !vc.speakers.contains_key(id) && infos.get(id).is_none_or(|i| i.last_packet.elapsed() > Duration::from_secs(5));
                quiet || gone
            })
            .collect()
    };
    for id in stale {
        remove_speaker(&mut vc, id);
    }
    let Some(audio) = &vc.audio else { return };
    let mut a = audio.lock().unwrap();
    if let Some((pos, rot)) = listener {
        a.listener.set_position(to_mint(pos), Tween::default());
        a.listener.set_orientation(mint::Quaternion { v: mint::Vector3 { x: rot.x, y: rot.y, z: rot.z }, s: rot.w }, Tween::default());
    }
    let vol = Decibels(prefs.volume_db);
    let now = time.elapsed_secs();
    if acoustics::log_enabled() && vc.headless && (time.elapsed_secs() % 10.0) < time.delta_secs() {
        let first = a.tracks.keys().next().and_then(|id| vc.speakers.get(id)).and_then(|e| views.get(*e).ok()).map(|v| v.pos);
        info!("voice tap: listener {:?}, {} track(s), first speaker at {first:?}", listener.map(|l| l.0), a.tracks.len());
    }
    for (id, t) in a.tracks.iter_mut() {
        let head = if *id == LOOPBACK_ID { listener.map(|l| l.0) } else { vc.speakers.get(id).and_then(|e| views.get(*e).ok()).map(|v| v.pos + Vec3::Y * 0.6) };
        // rc109: from another room the voice comes from the doorway it reaches us through, at
        // the path's length (kira's distance falloff then follows the path).
        let between = between_rooms(t.heard.as_ref()).filter(|_| *id != LOOPBACK_ID).copied();
        if let Some(p) = between.map(|h| h.apparent).or(head) {
            t.track.set_position(to_mint(p), Tween { duration: Duration::from_millis(30), ..default() });
        }
        let path_db = between.map_or([0.0, -4.0, -9.0][t.occlusion as usize], |h| h.gain_db);
        t.set_level(vol.0 + path_db, now);
    }
}

/// Wall muffling (docs/design/M9-voice-chat.md §7): 5×/s per audible speaker, count static
/// colliders between the listener and the speaker's head.
fn occlusion(
    vc: Res<VoiceChat>,
    time: Res<Time<Real>>,
    spatial: SpatialQuery,
    views: Query<&RemoteView>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    me: Query<(Entity, &Transform), With<LocalPlayer>>,
    mut headless_levels: Local<HashMap<u64, u8>>,
    mut next_headless: Local<f32>,
    mut cost: Local<(Duration, u32, f32)>,
) {
    let now = time.elapsed_secs();
    let me_e = me.single().ok().map(|(e, _)| e);
    // Windowed: the camera hears; headless bots: the body's head.
    let ear = cams.iter().next().map(GlobalTransform::translation).or_else(|| me.single().ok().map(|(_, t)| t.translation + Vec3::Y * 0.6));
    let Some(ear) = ear else { return };
    let filter = SpatialQueryFilter::from_excluded_entities(me_e).with_mask(crate::world::colliders::WITHOUT_BLOCKERS);
    let speakers: Vec<(u64, Vec3)> = vc.speakers.iter().filter_map(|(id, e)| views.get(*e).ok().map(|v| (*id, v.pos + Vec3::Y * 0.6))).filter(|(id, _)| vc.known.contains(id)).collect();
    let count = |head: Vec3| -> u8 {
        let d = head - ear;
        let len = d.length();
        let Ok(dir) = Dir3::new(d) else { return 0 };
        if len < 0.5 {
            return 0;
        }
        spatial.ray_hits(ear, dir, (len - 0.3).max(0.0), 4, true, &filter).len().min(2) as u8
    };
    if let Some(audio) = &vc.audio {
        let mut guard = audio.lock().unwrap();
        let a = &mut *guard;
        // rc109: the listener room's reverb (HL's bus), at the same 5 Hz.
        if let Some(rv) = a.reverb.as_mut() {
            rv.follow(ear, &mut a.reverb_bus);
        }
        // rc110: the rooms' cost on this thread (OPENHL_SFX_LOG), every 10 s.
        if acoustics::log_enabled() && now - cost.2 >= 10.0 {
            if cost.1 > 0 {
                info!("voice: acoustics cost {} calls in {:.0} s, {:.1} us each, {} tracks", cost.1, now - cost.2, cost.0.as_secs_f64() * 1e6 / cost.1 as f64, a.tracks.len());
            }
            *cost = (Duration::ZERO, 0, now);
        }
        let send = a.reverb.as_ref().map(|r| r.send.id());
        let fade = Tween { duration: Duration::from_millis(300), ..default() };
        for (id, head) in speakers {
            let Some(t) = a.tracks.get_mut(&id) else { continue };
            if now < t.next_ray {
                continue;
            }
            t.next_ray = now + 0.2;
            let c0 = std::time::Instant::now();
            let mut heard = acoustics::hear(ear, head);
            cost.0 += c0.elapsed();
            cost.1 += 1;
            // rc110: behind a wall to the rooms but in plain view: heard directly.
            if heard.is_some_and(|h| acoustics::in_plain_view(&h, ear, head, || count(head) == 0)) {
                heard = heard.map(|h| h.seen(head, ear.distance(head)));
            }
            let was_between = between_rooms(t.heard.as_ref()).copied();
            if let Some(h) = between_rooms(heard.as_ref()) {
                // Another room: HL's rooms and portals decide level, low-pass and direction.
                if acoustics::log_enabled() && was_between.is_none_or(|o| o.route != h.route || (o.gain_db - h.gain_db).abs() > 1.0) {
                    info!("voice: speaker {id:#x} acoustics: {}", acoustics::describe(h));
                }
                t.occlusion = 0;
                t.filter.set_cutoff(if h.lpf > 0.0 { h.cutoff_hz() } else { 20_000.0 }, fade);
                if let Some(s) = send {
                    let _ = t.track.set_send(s, Decibels(h.gain_db.max(-60.0)), fade);
                }
                t.heard = heard;
                continue;
            }
            t.heard = heard;
            if was_between.is_some()
                && let Some(s) = send
            {
                let _ = t.track.set_send(s, Decibels(0.0), fade);
            }
            let level = count(head);
            if level != t.occlusion || was_between.is_some() {
                t.occlusion = level;
                let cutoff = [20_000.0, 2_500.0, 900.0][level as usize];
                t.filter.set_cutoff(cutoff, fade);
                debug!("voice: speaker {id:#x} occlusion {level} (low-pass {cutoff} Hz)");
            }
        }
    } else if vc.headless && now >= *next_headless {
        // Headless: no audio to filter; compute once a second and log changes.
        *next_headless = now + 1.0;
        for (id, head) in speakers {
            let mut heard = acoustics::hear(ear, head);
            if heard.is_some_and(|h| acoustics::in_plain_view(&h, ear, head, || count(head) == 0)) {
                heard = heard.map(|h| h.seen(head, ear.distance(head)));
            }
            if let Some(h) = between_rooms(heard.as_ref()) {
                // 10 + the route (never a wall count), so each change logs once.
                let code = 10 + matches!(h.route, Route::Wall) as u8 + 2 * matches!(h.route, Route::Silent) as u8;
                if headless_levels.insert(id, code) != Some(code) {
                    info!("voice: speaker {id:#x} acoustics: {}", acoustics::describe(h));
                }
                continue;
            }
            let level = count(head);
            if headless_levels.insert(id, level) != Some(level) {
                info!("voice: speaker {id:#x} occlusion -> {level} wall(s) between us");
            }
        }
    }
}

/// Transcriber output → Bevy messages (+ log).
fn transcripts(vc: Res<VoiceChat>, mut out: MessageWriter<TranscriptEvent>) {
    let evs: Vec<TranscriptEvent> = vc.transcripts_rx.lock().unwrap().try_iter().collect();
    for e in evs {
        match &e {
            TranscriptEvent::Partial { id, text } => debug!("transcript #{id} (partial): {text}"),
            TranscriptEvent::Final { id, text, start_s, end_s } => info!("transcript #{id} [{start_s:.2}-{end_s:.2} s]: {text}"),
        }
        out.write(e);
    }
}

fn log_stats(mut vc: ResMut<VoiceChat>, time: Res<Time<Real>>, names: Query<&PlayerName>) {
    if vc.stats_secs <= 0.0 {
        return;
    }
    let now = time.elapsed_secs();
    if now - vc.stats.window_start < vc.stats_secs {
        return;
    }
    let dt = now - vc.stats.window_start;
    let cap = &vc.capture;
    let status = cap.status.lock().unwrap().clone();
    info!(
        "voice stats: mic {} | {} xruns | mode {} | level {:.1} dBFS | transmitting {} | sent {} frames ({:.1}/s), {} stale dropped, {} invalid received",
        status.error.as_deref().map_or_else(|| status.device.clone().unwrap_or_else(|| "not open".into()), |e| format!("ERROR {e}")),
        status.xruns,
        cap.mode().label(),
        cap.level_db(),
        cap.transmitting.load(Ordering::Relaxed),
        vc.stats.sent,
        vc.stats.sent as f32 / dt,
        vc.stats.stale_dropped,
        vc.stats.invalid,
    );
    let infos: Vec<(u64, playout::SpeakerInfo)> = {
        let mut g = vc.playout.speakers.lock().unwrap();
        let out = g.iter().map(|(k, v)| (*k, *v)).collect();
        for v in g.values_mut() {
            v.decoded = 0;
            v.level_sum = 0.0;
        }
        out
    };
    for (id, i) in infos {
        let name = vc.speakers.get(&id).and_then(|e| names.get(*e).ok()).map_or_else(|| if id == LOOPBACK_ID { "self (test mic)".into() } else { format!("{id:#x}") }, |n| n.0.clone());
        let prev = vc.stats.last_jitter.insert(id, i.jitter).unwrap_or_default();
        let j = i.jitter;
        let recv = vc.stats.received.remove(&id).unwrap_or(0);
        info!(
            "voice from \"{name}\": received {recv} | played {} fec {} plc {} late {} dup {} skipped {} talkspurts {} | decoded {} frames, mean level {:.1} dBFS | talking {}",
            j.played - prev.played,
            j.fec - prev.fec,
            j.concealed - prev.concealed,
            j.late - prev.late,
            j.duplicate - prev.duplicate,
            j.skipped - prev.skipped,
            j.talkspurts - prev.talkspurts,
            i.decoded,
            if i.decoded > 0 { i.level_sum / i.decoded as f32 } else { -120.0 },
            i.talking
        );
    }
    vc.stats.sent = 0;
    vc.stats.stale_dropped = 0;
    vc.stats.invalid = 0;
    vc.stats.window_start = now;
}

/// Stops the worker threads (they'd die with the process anyway; this releases the mic first).
fn shutdown_on_exit(mut exit: MessageReader<AppExit>, vc: Res<VoiceChat>) {
    if exit.read().next().is_some() {
        vc.capture.stop.store(true, Ordering::Relaxed);
        vc.playout.stop.store(true, Ordering::Relaxed);
    }
}

/// Level (dBFS) → 0..1 "how open" for meters, indicators and the mouth.
pub fn openness(db: f32) -> f32 {
    ((db + 50.0) / 32.0).clamp(0.0, 1.0)
}

/// For `ui`: the speaker is talking now, and how loud.
pub fn talking_level(vc: &VoiceChat, id: u64) -> Option<f32> {
    let g = vc.playout.speakers.lock().unwrap();
    g.get(&id).filter(|i| i.talking).map(|i| openness(i.level_db))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offline renderer mixes every offline manager of the process: one mixer test at a time.
    static OFFLINE: Mutex<()> = Mutex::new(());

    /// rc110: the voice mixer, offline (as `OPENHL_VOICE_TAP`), plays a speaker 6 m away: a spatial
    /// sub-track fed from the playout ring reaches the output.
    #[test]
    fn the_offline_voice_mixer_plays_a_speaker() {
        let _one = OFFLINE.lock().unwrap_or_else(|e| e.into_inner());
        crate::audio::out::go_offline();
        let mut a = open_audio().expect("offline voice mixer");
        a.listener.set_position(to_mint(Vec3::ZERO), Tween::default());
        let (mut prod, cons) = playout::ring();
        let builder = SpatialTrackBuilder::new().distances((1.5, VOICE_RANGE_M)).attenuation_function(Easing::OutPowi(2)).spatialization_strength(0.85);
        let mut track = a.manager.add_spatial_sub_track(a.listener_id, to_mint(Vec3::new(0.0, 0.0, -6.0)), builder).unwrap();
        let _sound = track.play(playout::VoiceSoundData { rx: cons, discard: Arc::new(AtomicBool::new(false)) }).unwrap();
        let tone: Vec<f32> = (0..48_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let _ = prod.push_partial_slice(&tone);
        let mut out = vec![];
        for _ in 0..50 {
            crate::audio::out::render(960, &mut out);
        }
        let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak > 1e-4, "peak {peak}");
    }

    /// rc111: a silent level pauses only after the hold (the level fade is over), an audible one
    /// resumes at once, and a brief dip never pauses.
    #[test]
    fn the_gate_pauses_after_the_hold_and_resumes_at_once() {
        let mut g = Gate::default();
        assert_eq!(g.step(false, 0.0), GateStep::Stay);
        assert_eq!(g.step(true, 1.0), GateStep::Stay);
        assert_eq!(g.step(true, 1.3), GateStep::Stay);
        assert_eq!(g.step(false, 1.4), GateStep::Stay, "a dip shorter than the hold never pauses");
        assert_eq!(g.step(true, 2.0), GateStep::Stay);
        assert_eq!(g.step(true, 2.0 + Gate::HOLD_S), GateStep::Pause);
        assert_eq!(g.step(true, 9.0), GateStep::Stay, "pauses once");
        assert_eq!(g.step(false, 9.1), GateStep::Resume);
        assert_eq!(g.step(false, 9.2), GateStep::Stay);
        assert_eq!(g.step(true, 9.3), GateStep::Stay, "the hold starts again");
    }

    /// rc111: while paused the sink takes frames without touching the ring and drains them at real
    /// time (the playout thread keeps decoding at the normal rate, latency does not build).
    #[test]
    fn a_paused_sink_discards_at_real_time() {
        let (prod, mut cons) = playout::ring();
        let discard = Arc::new(AtomicBool::new(false));
        let mut sink = Sink::ring(prod, discard.clone());
        sink.push(&[0.25; 960]);
        assert_eq!(sink.fill(), 960);
        discard.store(true, Ordering::Relaxed);
        sink.push(&[0.5; 960]);
        let f = sink.fill();
        assert!(f <= 1920 && f > 0, "counted, not queued: {f}");
        assert_eq!(cons.slots(), 960, "the ring got nothing new");
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(sink.fill(), 0, "drained in real time");
        let _ = cons.read_chunk(960).map(|c| c.commit_all());
        discard.store(false, Ordering::Relaxed);
        sink.push(&[0.75; 480]);
        assert_eq!(sink.fill(), 480);
        assert_eq!(cons.pop(), Ok(0.75), "fresh audio after the resume");
    }

    /// rc111: resuming keeps the playout's timing: what the paused sink still counted as queued
    /// comes back as silence in the ring, so the playout does not run 40 ms ahead of the network
    /// and conceal frames (run f1: 24 concealed frames and a sub-bass burst on a resume).
    #[test]
    fn a_resumed_sink_keeps_its_fill() {
        let (prod, mut cons) = playout::ring();
        let discard = Arc::new(AtomicBool::new(false));
        let mut sink = Sink::ring(prod, discard.clone());
        sink.push(&[0.5; 1920]);
        assert_eq!(sink.fill(), 1920); // the playout reads the fill after every push
        discard.store(true, Ordering::Relaxed);
        assert!(sink.fill() > 1800);
        let _ = cons.read_chunk(1920).map(|c| c.commit_all()); // the kira side drops the queue
        discard.store(false, Ordering::Relaxed);
        let f = sink.fill();
        assert!(f > 1500 && f <= 1920, "fill carries over the resume: {f}");
        assert_eq!(cons.slots(), f, "as silence in the ring");
        assert_eq!(cons.pop(), Ok(0.0));
        assert_eq!(sink.fill(), f - 1, "then the ring is the truth again");
    }

    /// rc111: a voice whose level goes silent is paused, its queued audio is thrown away (no burst
    /// of stale audio when it comes back), and it resumes with the fresh audio, fading in.
    #[test]
    fn a_silent_voice_pauses_and_resumes_with_fresh_audio() {
        let _one = OFFLINE.lock().unwrap_or_else(|e| e.into_inner());
        crate::audio::out::go_offline();
        let mut a = open_audio().expect("offline voice mixer");
        a.listener.set_position(to_mint(Vec3::ZERO), Tween::default());
        let (mut t, mut sink) = new_track(&mut a, 7, Vec3::new(0.0, 0.0, -1.0)).unwrap();
        let mut out = vec![];
        let render = |secs: f32, out: &mut Vec<f32>| {
            out.clear();
            for _ in 0..(secs * 100.0) as usize {
                crate::audio::out::render(480, out);
            }
            out.iter().fold(0f32, |m, x| m.max(x.abs()))
        };
        let loud: Vec<f32> = (0..48_000 * 2 / 5).map(|i| (i as f32 * 0.06).sin() * 0.9).collect();
        sink.push(&loud);
        t.set_level(0.0, 0.0);
        assert!(render(0.1, &mut out) > 0.3, "plays");
        // Silent: the level fades, then the gate pauses the track and drops the queue.
        t.set_level(-120.0, 0.1);
        render(0.2, &mut out);
        t.set_level(-120.0, 0.1 + Gate::HOLD_S);
        assert!(t.discard.load(Ordering::Relaxed), "paused");
        assert_eq!(render(0.3, &mut out), 0.0, "a paused voice is silent");
        sink.push(&loud[..4_800]); // arrives while paused: counted, never queued
        // Audible again: only the fresh, quiet audio plays (the 0.9 tone left queued is gone).
        t.set_level(0.0, 2.0);
        assert!(!t.discard.load(Ordering::Relaxed));
        let quiet: Vec<f32> = (0..48_000 / 2).map(|i| (i as f32 * 0.06).sin() * 0.1).collect();
        sink.push(&quiet);
        let peak = render(0.4, &mut out);
        assert!(peak > 0.02 && peak < 0.2, "fresh audio only, peak {peak}");
        // Fades in: the first 10 ms is far below the settled level.
        let first = out[..960].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(first < peak * 0.5, "fade in: first {first}, settled {peak}");
    }

    /// rc111 cost measurement (`--ignored --nocapture`, run alone): 12 voices through the real voice
    /// mixer offline, all audible / all silent / half and half / toggling every second, before (no
    /// pause, no denormal guard), before with flush-to-zero on the mixing thread, and after.
    #[test]
    #[ignore]
    fn voice_mixer_cost_12_voices() {
        crate::audio::out::go_offline();
        let scenarios: [(&str, fn(usize, f32) -> bool); 4] = [
            ("all audible", |_, _| true),
            ("all silent", |_, _| false),
            ("half and half", |i, _| i < 6),
            ("toggling 1 s", |i, s| ((s + i as f32 * 0.083) as u32).is_multiple_of(2)),
        ];
        // Warm up (the first seconds of a run measure cheaper: clocks not yet settled).
        std::thread::spawn(|| cost_run(false, false, false, |_, _| true)).join().unwrap();
        let variants = [("after", true, true, false), ("before", false, false, false), ("before + FTZ/DAZ", false, false, true)];
        for (variant, gate, guard, ftz) in variants {
            for (name, audible) in scenarios {
                let ms = std::thread::spawn(move || cost_run(gate, guard, ftz, audible)).join().unwrap();
                println!("COST {variant:<18} {name:<14} {ms:7.1} ms per s of audio");
            }
        }
    }

    /// Mixer cost (ms per second of audio) over seconds 20-40 of 40 s, 12 voices.
    fn cost_run(gate: bool, guard: bool, ftz: bool, audible: fn(usize, f32) -> bool) -> f64 {
        #[cfg(target_arch = "x86_64")]
        if ftz {
            // Test only: flush-to-zero + denormals-are-zero on this (the mixing) thread.
            #[allow(deprecated)]
            unsafe {
                use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
                _mm_setcsr(_mm_getcsr() | 0x8040);
            }
        }
        crate::audio::out::forget_offline();
        let mut a = open_audio_with(guard).expect("offline voice mixer");
        a.listener.set_position(to_mint(Vec3::ZERO), Tween::default());
        if let Some(rv) = a.reverb.as_mut() {
            rv.send.set_volume(Decibels(3.0), Tween::default()); // a room's wet level
        }
        let mut voices: Vec<(SpeakerTrack, Sink, u64, Option<bool>)> = (0..12)
            .map(|i| {
                let ang = i as f32 * 0.52;
                let (t, s) = new_track(&mut a, i, Vec3::new(ang.cos(), 0.0, ang.sin()) * (2.0 + i as f32 * 0.4)).unwrap();
                (t, s, 0, None)
            })
            .collect();
        let fade = Tween { duration: Duration::from_millis(300), ..default() };
        let send = a.reverb.as_ref().map(|r| r.send.id());
        let (block, total_s, from_s) = (480usize, 40.0f32, 20.0f32);
        let (mut cost, mut frame) = (Duration::ZERO, vec![0f32; 960]);
        let mut out = vec![];
        let mut next_frame = 0.0f32;
        for b in 0..(total_s * 100.0) as usize {
            let now = b as f32 * 0.01;
            if now >= next_frame {
                next_frame += 1.0 / 60.0;
                for (i, (t, _, _, last)) in voices.iter_mut().enumerate() {
                    let on = audible(i, now);
                    if *last != Some(on) {
                        *last = Some(on);
                        t.filter.set_cutoff(if on { 20_000.0 } else { 20.0 }, fade);
                        if let Some(s) = send {
                            let _ = t.track.set_send(s, if on { Decibels(0.0) } else { Decibels(-60.0) }, fade);
                        }
                    }
                    let db = if on { 0.0 } else { acoustics::SILENT_DB };
                    if gate {
                        t.set_level(db, now);
                    } else {
                        t.track.set_volume(Decibels(db), fade);
                    }
                }
            }
            // The playout thread: speech-like bursts (300 ms on, 200 ms of exact silence).
            for (i, (_, sink, n, _)) in voices.iter_mut().enumerate() {
                while sink.fill() < playout::TARGET_FILL {
                    for x in frame.iter_mut() {
                        let s = *n as f32 / 48_000.0;
                        let f = 140.0 + 15.0 * i as f32;
                        let on = (s % 0.5) < 0.3;
                        *x = if on { 0.25 * ((s * f * 6.283).sin() + 0.5 * (s * f * 12.566).sin() + 0.3 * (s * f * 18.85).sin()) } else { 0.0 };
                        *n += 1;
                    }
                    sink.push(&frame);
                }
            }
            out.clear();
            let c0 = std::time::Instant::now();
            crate::audio::out::render(block, &mut out);
            if now >= from_s {
                cost += c0.elapsed();
            }
        }
        cost.as_secs_f64() * 1000.0 / (total_s - from_s) as f64
    }

    /// rc111 diagnostic (`--ignored --nocapture`): one steady tone voice 17 m away in a reverberant room,
    /// audible 6 s, silent 6 s (door shut: cutoff 20 Hz, send -60, level -120), audible again, as
    /// `occlusion` / `update_tracks` drive it; prints the 10 ms envelope around the resume.
    #[test]
    #[ignore]
    fn resume_envelope() {
        let _one = OFFLINE.lock().unwrap_or_else(|e| e.into_inner());
        crate::audio::out::go_offline();
        for gate in [false, true] {
            crate::audio::out::forget_offline();
            let mut a = open_audio().unwrap();
            a.listener.set_position(to_mint(Vec3::ZERO), Tween::default());
            if let Some(rv) = a.reverb.as_mut() {
                rv.send.set_volume(Decibels(3.0), Tween::default());
            }
            let (mut t, mut sink) = new_track(&mut a, 1, Vec3::new(0.0, 0.0, -17.0)).unwrap();
            let send = a.reverb.as_ref().map(|r| r.send.id()).unwrap();
            let fade = Tween { duration: Duration::from_millis(300), ..default() };
            let (mut n, mut frame, mut out) = (0u64, vec![0f32; 960], vec![]);
            let mut last = None;
            let mut env = vec![];
            for b in 0..1800usize {
                let now = b as f32 * 0.01;
                let on = !(6.0..12.0).contains(&now);
                if last != Some(on) {
                    last = Some(on);
                    t.filter.set_cutoff(if on { 20_000.0 } else { 20.0 }, fade);
                    let _ = t.track.set_send(send, Decibels(if on { 0.0 } else { -60.0 }), fade);
                }
                let db = if on { 0.0 } else { -120.0 };
                if gate { t.set_level(db, now) } else { t.track.set_volume(Decibels(db), fade) }
                while sink.fill() < playout::TARGET_FILL {
                    for x in frame.iter_mut() {
                        *x = 0.3 * (n as f32 * 220.0 * 6.283 / 48_000.0).sin();
                        n += 1;
                    }
                    sink.push(&frame);
                }
                out.clear();
                crate::audio::out::render(480, &mut out);
                env.push(20.0 * (out.iter().map(|x| x * x).sum::<f32>() / out.len() as f32 + 1e-30).sqrt().log10());
            }
            let settled = env[1700];
            let max_after = env[1200..1700].iter().cloned().fold(-300f32, f32::max);
            println!("RESUME gate {gate}: before {:.1} dB, settled {settled:.1}, max after resume {max_after:.1}", env[500]);
            println!("RESUME gate {gate} env 11.9-13.5 s: {:?}", env[1190..1350].iter().step_by(5).map(|d| d.round() as i32).collect::<Vec<_>>());
        }
    }
}
