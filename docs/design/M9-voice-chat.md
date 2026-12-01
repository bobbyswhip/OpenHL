# M9 — Voice chat (design note)

Owner direction (2026-10-01): voice chat "will be a big part of this game". Players set up a
microphone and talk in game; halls should eventually muffle and shape voices; every client runs a
speech-to-text model on its own CPU so that, later, players can talk to NPCs and get a streamed,
AI-voiced reply. **This pass: get mics working and wire voice chat into the game.** Transcription
gets a clean tap and a stub; the NPC pipeline is designed here so nothing needs rework.

**Done when:** two players standing near each other hear each other through their microphones,
positioned on the speaker's character, quieter with distance, muffled behind walls, cut off out of
range; push-to-talk or voice activation; a settings screen with a working mic meter; a speaking
indicator over heads; and a headless bot can transmit a WAV/tone through the real server so the
whole path is testable without a human.

## 1. Capture (client)

- **cpal 0.18** (the version kira already links; WASAPI on Windows, CoreAudio/ALSA/Pulse
  elsewhere). Default input device unless the player picked one by name in settings.
- Whatever the device gives (any rate, any channel count, f32/i16/u16) is downmixed to mono and
  **resampled to 48 kHz** with a small linear/averaging resampler (voice-band content, upsampling
  44.1→48 k is the common case; a polyphase resampler such as `rubato` is a later quality bump).
- **Processing chain, per 10 ms:** DC-blocking high-pass → **RNNoise noise suppression**
  (`nnnoiseless`, pure-Rust port of Xiph's RNNoise, BSD-3, 480-sample frames at 48 kHz — cheap,
  ~1–2 % of a core) → slow **AGC** (target −20 dBFS speech RMS, gain clamped 0.5…8×, attack fast,
  release slow, never boosting silence) → hard limiter.
- **Transmit modes:** *push-to-talk* (default, **V**), *voice activation* (energy VAD with a
  threshold slider, 2-frame attack, 400 ms hangover), *open mic* (debug / bots).
- **No mic / permission denied:** capture failing never blocks the game. The error is kept and
  shown in the settings screen and on the HUD mic indicator ("no microphone found", "Windows
  blocked microphone access — Settings > Privacy & security > Microphone > let desktop apps use
  it"). Listening keeps working without a mic.
- **First run:** the first time an online session starts with voice settings never saved, a small
  HL-themed prompt says "Voice chat: press V to talk. F1 = voice settings" and stays until
  dismissed or F1 is opened.

## 2. Codec — Opus 48 kHz, 20 ms frames

- Mono, 48 kHz, 960-sample frames, `OPUS_APPLICATION_VOIP`, VBR ~28 kbps, complexity 5,
  **in-band FEC on** with 10 % expected loss (a lost frame is rebuilt from the next packet's
  low-bitrate copy), DTX off (our own VAD/PTT already stops sending in silence).
- **Crate: `unsafe-libopus` 0.2** — libopus 1.3.1 machine-translated to Rust (c2rust), BSD-3.
  Pure Rust: no C toolchain, no CMake, no DLL, identical behaviour on Windows/Linux/macOS (and
  wasm, if a web client ever wants it). Checked against the alternatives: `opus`/`audiopus_sys`/
  `opusic-sys`/`opus-head-sys` all build libopus with CMake (not installed here, and an extra
  native-toolchain requirement on every platform); the hand-written pure-Rust ports (`opus-rs`,
  `opus-pure`, …) are young and not bit-exact with the reference. The translation is ~20 % slower
  than SIMD C libopus, which is irrelevant at one 20 ms mono frame per speaker (well under 1 % of
  a core). It is wrapped in a small safe `codec.rs` (`OpusEncoder`/`OpusDecoder`, PLC, FEC).

## 3. Transport — through the server, over lightyear

- One more lightyear channel, **`VoiceChannel` = `UnorderedUnreliable`** (stale voice is
  worthless; the jitter buffer reorders). No sibling UDP socket: lightyear already gives us
  netcode.io encryption, the connection identity and the link conditioner for tests.
- `VoiceUp { seq: u16, end: bool, opus: Vec<u8> }` client→server; the server never decodes.
- `VoiceDown { speaker: u64, seq, end, opus }` server→client; `speaker` is the server-assigned
  `PlayerId` (the one combat already replicates), never anything the client claims.
- `VoiceMute { target: u64, muted: bool }` client→server on the reliable channel (per-player
  mute/block, enforced by the server so muted audio never even reaches you).
- Cost: ~28 kbps + headers ≈ 4–5 KB/s per *talking* speaker you can hear; nothing when silent.
- **Protocol id bumped to `…000f`.**

## 4. Server-authoritative relay (`server/src/voice.rs`)

For each `VoiceUp` from a link: the speaker must be a **placed player bound to that link**
(M8 accounts: the link's account/character; dev mode: the dev name) → **rate limit** (token bucket:
55 frames/s sustained, burst 15; over-limit frames are dropped and counted) → **size cap** (≤ 400
bytes per frame) → **server mute** (`/vmute <name>` console moderation) → relayed to every other
placed player that is **in the same world** (Overland / the same dungeon instance), **within
`VOICE_RANGE_M` = 40 m** of the speaker, and has **not muted** the speaker. The pure decision
(`shared::voice::audible`) and the rate limiter are unit-tested. The server logs per speaker every
`--stats` s: frames in / relayed copies / dropped (rate, size, mute, no listener).

## 5. Jitter buffer, loss concealment, playout (client)

- Per remote speaker, a **jitter buffer** keyed by sequence (u16 wrap-aware): a talkspurt starts
  playing after **60 ms** is buffered (or immediately if its `end` frame arrived), plays one frame
  per 20 ms, and on a gap uses **Opus FEC** from the next packet if it is already here, else
  **Opus PLC**; after 5 consecutive missing frames it goes idle and re-buffers. Late frames are
  dropped; more than 200 ms queued skips ahead (latency bound). Unit-tested.
- A dedicated **playout thread** owns the decoders and jitter buffers and fills one lock-free ring
  (`rtrb`) per speaker up to a ~60 ms target, so it follows the *audio device's* clock (no drift)
  and never runs on Bevy's frame rate (world-loading hitches don't glitch voices). A custom kira
  `Sound` reads the ring (resampling 48 kHz → device rate); an underrun is silence. Headless bots
  use a null sink drained in real time, so the whole path runs and logs without an audio device.
- Total mouth-to-ear ≈ 20 ms frame + ~10 ms processing + network + 60 ms jitter + ~20 ms device.

## 6. 3D playback (kira)

One `SpatialTrack` per audible speaker (its own `AudioManager`, like `sfx`/`voice`), positioned
every frame at the speaker character's head (the interpolated `RemoteView` + 1.6 m), listener on
the camera; distances 1.5 m (full volume) → 40 m (silent, = relay range), `OutPowi(2)` falloff so
nearby speech stays clear; voice volume and per-player volume in settings.

## 7. Occlusion (first cut)

Matching how world audio is heard today (nothing occludes yet), the first cut is **avian
raycasts**: 5×/s per audible speaker, a ray from the listener to the speaker's head against the
world's static colliders (the same ones the server and bots stream). 0 hits = clear; 1 = one wall
or door (low-pass 2.5 kHz, −4 dB); ≥ 2 = deeper (900 Hz, −9 dB). Applied with 150 ms tweens on a
kira `FilterBuilder` low-pass in each speaker's track, so a speaker walking round a corner is
smoothed, not stepped. **Later:** use the AkRoom/AkPortal graph `worldindex` already exports
(portal-path diffraction: hear a voice *through the doorway*, with per-room reverb sends), and
then real ray-traced propagation.

## 8. Lip-sync hook

Cheap now, compatible with M4c later: the playout thread publishes each speaker's per-frame voice
level; the client maps it (attack 30 ms / release 120 ms) to an **open-mouth amount** and drives
the head's `jaw_drop_mid` morph target (the same FACS curve names M4c's `drive_morphs` applies by
name) plus a small additive rotation on the `jaw` bone when the head has no morphs. M4c's
"audio-driven viseme estimator" (spectral features → ~15 visemes → HL facial controls) replaces
the level→jaw map later without changing the hook.

## 9. Settings & UI (HL-themed, `ui_theme`)

**F1** opens *Voice* (HL panel/buttons/fonts): input device (cycle through the devices cpal
lists, or "System default"), live **mic meter** with the VAD threshold marked, *Test mic* (hear
yourself through the voice pipeline, codec included), mode (Push-to-talk / Voice activation /
Off), PTT key (rebind: "press a key"), mic gain, voice volume, noise suppression on/off, and the
**nearby players** list with a per-player mute toggle. Saved to `%LOCALAPPDATA%\OpenHL\voice.ron`
(`OPENHL_VOICE_SETTINGS` overrides the path for tests). HUD: a small mic indicator (muted / PTT
idle / transmitting with level / error). Over heads: three small gold level bars next to the
name tag while that player is talking.

## 10. Transcription tap (this pass: trait + stub)

The capture worker feeds a `Transcriber` with **the local mic only, 16 kHz mono PCM**, cut into
**VAD segments** (independent of PTT, so speech is segmented the same way whatever the mode):

```rust
pub trait Transcriber: Send {
    fn begin_segment(&mut self, id: u64);
    fn accept(&mut self, id: u64, pcm16k: &[f32]);   // streaming, 10–20 ms chunks
    fn end_segment(&mut self, id: u64);
    fn poll(&mut self) -> Vec<TranscriptEvent>;      // Partial{id,text} | Final{id,text,start,end}
}
```

It runs on its own thread at below-normal priority so it can never stall capture. Events arrive in
Bevy as `TranscriptEvent` messages. Shipped this pass: `NullTranscriber` (default) and
`SegmentLogTranscriber` (`OPENHL_TRANSCRIBE=log`: emits `Final{text: "<speech 1.24 s>"}` per VAD
segment, which proves the plumbing end to end). **Audio never leaves the machine for
transcription**; only text would.

### Recommended recogniser (next step) — CPU-only, in-process, cross-platform

Owner constraints (2026-10-01): never the GPU; no OS speech service (the game ships on several
operating systems); runs inside our client process, 1 thread at below-normal priority; small int8
English model; **we host no downloads, so the model ships inside the client package** — its
licence must allow redistribution, and its size counts against the package (HL's install has no
speech model to borrow). Pure Rust preferred, else a native library that builds on Windows, Linux
and macOS from source with the standard toolchains.

| Option | Model shipped in the package (int8) | Accuracy (published, LibriSpeech test-clean WER) | Streaming latency | CPU (1 thread) | Code | Licence (code / model) |
|---|---|---|---|---|---|---|
| **A. Streaming Zipformer-transducer (k2 / sherpa-onnx English models) run by `tract-onnx`**, our own ~300-line fbank + greedy transducer search | `sherpa-onnx-streaming-zipformer-en-20M-2023-02-17` int8: encoder + decoder + joiner + tokens ≈ **45 MB** (verify exact bytes in the spike) | ≈ 6–8 % (verify on our clips) | 160–320 ms chunks, a partial per chunk | RTF ≈ 0.1–0.2 (verify): a few % of one core | **pure Rust** (tract) | Apache/MIT / **Apache-2.0** (redistributable) |
| B. Same models via `sherpa-onnx` + onnxruntime | same ≈ 45 MB, plus onnxruntime ≈ 10–20 MB of native libraries per OS | same | same | a little lower than A | C++ (CMake on all three OSes) | Apache-2.0 + MIT / Apache-2.0 |
| C. Vosk (Kaldi) via the `vosk` crate | `vosk-model-small-en-us-0.15` ≈ **40 MB** (unzipped ≈ 68 MB), plus libvosk ≈ 20–30 MB per OS | ≈ 9.9 % | partials every ~100–200 ms | very light (real time on a Raspberry Pi) | C++ (Kaldi; no turnkey source build on Windows — prebuilt libs only) | Apache-2.0 / Apache-2.0 |

**Recommendation:** spike **A** first (about a day: load the 20M zipformer's three ONNX graphs in
tract, compute 80-bin fbank at 16 kHz, run the streaming encoder with its cache tensors, check
tract covers its int8 `DynamicQuantizeLinear`/`MatMulInteger` ops, measure package bytes, RTF and
WER on a few clips). It is the only option with no native code and the smallest package cost
(~45 MB of model, no runtime library). If tract can't run the int8 graphs, try the fp32 graphs
(≈ 4× larger, ~180 MB — probably too big to ship) before falling back to **B** (builds from
source everywhere, but adds onnxruntime). C is the last resort: Kaldi has no supported source
build on Windows, so it would mean shipping prebuilt binaries per OS. Whichever wins sits behind
the `Transcriber` trait above, pinned to one thread at below-normal priority, the model packaged
next to the exe (`<install>/asr/…`, read-only), off by default until the owner turns it on.
No Whisper (GPU-hungry, not streaming), no Windows/SAPI or other OS speech services, no
first-run download.

## 11. Future NPC conversation pipeline (designed now, built later)

```
player mic → [client] VAD segment → Transcriber (CPU, local) → Final text
  → VoiceIntent{npc, text} (reliable, client→server; text only, never audio)
  → [server] picks the NPC in range, rate-limits, builds persona + context
  → vast.ai GPU worker: LLM (streaming tokens) → streaming TTS returning audio chunks
     WITH phoneme/char timestamps
  → [server] NpcSpeech{npc, seq, opus, visemes[]} on the same VoiceChannel shape as VoiceDown
     (speaker = the NPC's PlayerId), to every client in range — everyone hears the same line
  → [client] the same jitter buffer + playout thread + spatial track + occlusion as a player's
     voice; visemes drive the M4c viseme→HL-facial-control table on the NPC's head, falling back
     to §8's level→jaw hook when a chunk has no timings.
```

Nothing here changes for that: the server already relays per-speaker Opus by `PlayerId`, NPCs
already have `PlayerId`s (M4b creatures do), the playout path is speaker-agnostic, the
transcriber already emits partials (start the LLM on a confident partial to save ~300 ms), and the
lip-sync hook is already per-speaker. Target ≈ 1 s from the player finishing to the NPC starting
(M4c "Direction"); a "thinking" pose covers the LLM's first-token latency.

## 12. Testing without a human (`--mic`)

- **Virtual mic:** `openhl play ... --mic wav:<file.wav>` (loops the file) or
  `--mic tone:<hz>[:<on_ms>:<off_ms>]` (a tone, optionally pulsed into talkspurts); env
  `OPENHL_MIC` does the same. `--voice-mode ptt|vad|open` (bots default to `open`), `--voice-stats
  <s>` logs frames sent / received / FEC / PLC / late / level per speaker.
- **E2E with a scratch server** (`--port 5600 --no-db`, nothing touches the real DB or settings):
  talker bot (`--mic tone:440`), listener bot; check the listener's logs for frames received and
  decoded level; `/tp` the talker 60 m away → frames stop (server: "no listener"); back → resume;
  listener mutes the talker (bot script line `mute <name>`) → server drops; `--lag 0,0,10` on the
  listener → FEC/PLC counters rise, playout continues.
- **Unit tests:** codec round-trip (sine in → sine out, PLC/FEC), jitter buffer (reorder, loss,
  wrap, overflow, talkspurt end), relay filter + rate limiter, DSP (resampler, VAD), WAV reader.

## 13. What it needs on each OS (owner rule: self-contained, cross-platform)

Nothing voice-related is installed by the user or loaded from the system except the OS's own
audio API. Every crate below is pure Rust or compiled into the exe.

| Piece | Crate (licence) | Build needs | Runtime needs — Windows | Linux | macOS |
|---|---|---|---|---|---|
| Mic capture | `cpal` 0.18 (Apache-2.0) — already linked by kira | Rust only on Windows/macOS; Linux: ALSA headers (`libasound2-dev`) at build time, as kira's playback already requires | WASAPI (part of Windows) | `libasound.so.2` (ALSA, present on every desktop distro; PipeWire/Pulse via its ALSA plugin) — same as kira today | CoreAudio (part of macOS); mic permission prompt needs `NSMicrophoneUsageDescription` in the app bundle's Info.plist |
| Opus codec | `unsafe-libopus` 0.2 (BSD-3) | Rust only (no C, no CMake) | none | none | none |
| Noise suppression | `nnnoiseless` 0.5 (BSD-3), default features off | Rust only | none | none | none |
| Lock-free rings | `rtrb` 0.3 (MIT/Apache-2.0) | Rust only | none | none | none |
| Playback / 3D / low-pass | `kira` 0.12 (existing) | — | WASAPI | ALSA (existing) | CoreAudio |
| Thread priority | `windows-sys` (Windows) / `libc` (Linux) | Rust only (bindings) | `kernel32` (always present) | libc (always present) | no-op (macOS has no per-thread nice; QoS later) |
| Transcriber (next) | spike: `tract-onnx` (Apache/MIT, pure Rust) | Rust only | none; model files shipped in the package | same | same |

No system libopus, no onnxruntime/Vosk/Kaldi shared libraries, no GPU, no OS speech service.

## Risks

- `unsafe-libopus` is a machine translation (fuzzed against libopus upstream, but `unsafe`
  throughout). Contained behind `codec.rs`; swapping to C libopus later is a one-file change.
- RNNoise can smear very quiet speech; it's a setting.
- Raycast occlusion counts colliders, not materials (a wooden door = a stone wall); the portal
  graph fixes the "voice through an open doorway" case later.
- cpal device-change handling is "restart capture on error" (a headset unplugged mid-session
  falls back to the default device on the next restart).

---

## As built (2026-10-01)

### Where the code is
| File | What |
|---|---|
| `crates/shared/src/voice.rs` | `VoiceChannel`, `VoiceUp`/`VoiceDown`/`VoiceMute`, `audible()` relay rule, `RateLimiter`, constants; unit tests. Registered from `net::ProtocolPlugin`. **Protocol id → `0x4f48_4c5f_4d33_000f`.** |
| `crates/server/src/voice.rs` | Relay: link-bound speaker id (`PlayerId` = netcode peer bits), size cap, token bucket, `/vmute`, per-listener mutes, same-world + 40 m filter; per-speaker stats every `--stats` s; `/voice` forces a stats line. |
| `crates/client/src/voicechat/capture.rs` | cpal mic or virtual mic (`wav:`/`tone:`) → resample 48 k → DC block → RNNoise → AGC → VAD/PTT gate → Opus, own thread; retries every 3 s with a friendly error (no device / permission denied, with the OS's settings path). |
| `…/codec.rs` | Safe wrapper over `unsafe-libopus` (encode, decode, FEC, PLC). |
| `…/dsp.rs` | Resampler, DC blocker, AGC, VAD, 48→16 kHz decimator, WAV reader, tone source. |
| `…/jitter.rs` | Jitter buffer (prefetch 60 ms, FEC/PLC decisions, wrap, overflow skip). |
| `…/playout.rs` | Playout thread (decoders + jitter buffers → per-speaker `rtrb` rings, 40 ms target fill), kira `VoiceSoundData`, headless null sink. |
| `…/mod.rs` | Plugin: flags, `VoicePrefs` (`<OpenHL home>/voice.ron`, `OPENHL_VOICE_SETTINGS` overrides), lightyear send/receive, kira spatial tracks (1.5→40 m, `OutPowi(2)`), raycast occlusion (low-pass 20 k / 2.5 k / 900 Hz, 0 / −4 / −9 dB), mutes, stats. |
| `…/ui.rs` | F1 screen, HUD mic line, first-run hint, speaking bars over heads (HL theme). |
| `…/mouth.rs` | Voice level → `jaw_drop_mid`/`o_wide` morph weights on the speaker's head. |
| `…/transcribe.rs` | `Transcriber` trait, `TranscriptEvent` message, `NullTranscriber`, `SegmentLogTranscriber` (`OPENHL_TRANSCRIBE=log`), below-normal-priority thread. |

Rules enforced in code: headless bots **never open a real microphone** (without `--mic wav:/tone:` they are listen-only); the mic opens only once an online session has joined with a mode other than Off, or when F1 is used; flags (`--voice-mode`, `--voice-mute`) never write the settings file; audio goes only client ↔ our server.

### Verified (2026-10-01, scratch server `--port 5600 --flat --no-db`, three headless bots)
Talker `--mic tone:440:1500:700` (open mic), Listener `--voice-mute Talker@50`, Lossy `--lag 0,0,10`
(10 % receive loss); console script `/tp Talker 70 0 0` at 28 s, `/tp Talker Listener` at 45 s. All
processes exited 0. Per 5 s window:

| Phase | Server (Talker) | Listener | Lossy (10 % loss) |
|---|---|---|---|
| together | 250 in, 500 relayed copies | received 250, played 250, FEC 0, PLC 0 | received ~226, played ~226, FEC 19–24, PLC 0–2 |
| Talker 70 m away | 250 in, **0 relayed**, 500 out-of-range | received 0 | received 0 |
| back | 250 in, 500 relayed | received 238–250, new talkspurt | received 213–226, FEC ~20 |
| Listener muted Talker | 250 in, 250 relayed, **250 muted** | received 0 (speaker dropped) | still hearing: FEC 17–31, PLC 4–10 |

Decoded level at the listeners −38…−52 dBFS mean per window (the tone is −20 dBFS while on; the
window mean includes the off phases). Rate limiter and size cap never triggered on real-time
traffic. Unit tests: 3 in `shared::voice`, 17 in `client::voicechat` (codec round trip + FEC/PLC,
jitter buffer ×6, DSP ×6, WAV, mic specs, a full capture-worker run on the tone source,
transcriber stub).

Found on the way: lightyear inserts a link's `MessageReceiver<M>` only when the first `M`
arrives, so the server's relay query must take the receivers as `Option` (it first required both
`VoiceUp` and `VoiceMute` receivers and matched no link until someone muted).

### Not verified here (needs the owner)
- **A real microphone** and what it sounds like (RNNoise/AGC tuning, PTT feel). Bots can't.
- **Windowed client UI** (F1 screen, HUD line, head bars, mouth): compiled and wired, not
  screenshotted — another agent's window held the single-window GPU lock during this pass.
- **Occlusion** on real walls: the raycast path runs (headless logs "0 wall(s) between us" on the
  flat test world); a courtyard run with a wall between two bots is the next check.

### How the owner tests the mic
1. `openhl-server --port 5600 --no-db` (or your normal server).
2. `openhl play --world --connect 127.0.0.1:5600 --name Player` (or the launcher → Online).
3. In game: **F1** → check *Microphone:* shows your device (or the error), talk and watch the meter;
   *Test mic (hear yourself)* plays you back through the full codec path. Pick Push-to-talk (hold
   **V**) or Voice activation (set the threshold so the red mark sits above your room noise).
4. Second voice without a second person: in another terminal
   `openhl play --connect 127.0.0.1:5600 --name Bot --bot <file with "idle 600"> --headless --mic wav:<some speech.wav>`
   then walk up to "Bot": you hear the WAV from its position, muffled behind walls, with bars over
   its head and its mouth moving; walk 40 m away and it stops.

### Later
Transcriber spike (§10), portal-graph occlusion and room reverb, an audio-driven viseme estimator,
per-player volume, a polyphase resampler, device hot-plug follow (cpal `DeviceChanged`), macOS
`NSMicrophoneUsageDescription` in the app bundle when we package for macOS.
