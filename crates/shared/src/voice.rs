//! M9 voice chat wire types and the server's pure relay rules (docs/design/M9-voice-chat.md).
//!
//! Opus frames (48 kHz mono, 20 ms) go client → server as [`VoiceUp`] and server → clients as
//! [`VoiceDown`] on [`VoiceChannel`] (unordered, unreliable: the receiver's jitter buffer reorders
//! and conceals). The server never decodes; it decides who hears whom ([`audible`]) and polices
//! each speaker's rate ([`RateLimiter`]). Per-player mutes ([`VoiceMute`]) ride the reliable
//! channel and are enforced by the server, so muted audio never reaches the muting client.

use bevy::prelude::*;
use lightyear::prelude::*;
use serde::{Deserialize, Serialize};

/// Sample rate of every voice frame on the wire.
pub const SAMPLE_RATE: u32 = 48_000;
/// One Opus frame: 20 ms.
pub const FRAME_MS: u32 = 20;
/// Samples per frame at [`SAMPLE_RATE`] (mono).
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE * FRAME_MS / 1000) as usize;
/// Beyond this a speaker is neither relayed nor heard (kira's falloff reaches silence here too).
pub const VOICE_RANGE_M: f32 = 40.0;
/// Largest Opus frame the server relays (≈ 28 kbps VBR frames are ~70–90 bytes).
pub const MAX_FRAME_BYTES: usize = 400;
/// Sustained frames per second a speaker may send (50 is real time) and the burst allowance.
pub const RATE_PER_S: f32 = 55.0;
pub const RATE_BURST: f32 = 15.0;

/// Smallest frame our encoder sends: the TOC byte and at least one byte of audio (DTX is off, so a
/// TOC-only frame, which the decoder would conceal, never comes from an honest client).
pub const MIN_FRAME_BYTES: usize = 2;

/// Opus TOC configurations our encoder (client `voicechat::codec`: 48 kHz mono, 20 ms, VOIP,
/// voice signal, ~28 kbps VBR) produces: SILK narrow/medium/wide band and hybrid super-wide/full
/// band, each at 20 ms (RFC 6716 §3.1). CELT-only needs ~64 kbps for voice and is never chosen.
pub const OPUS_CONFIGS: [u8; 5] = [1, 5, 9, 13, 15];

/// Docs/design/security.md "Voice frames": `opus` is exactly what our encoder sends: 2..=400
/// bytes, a TOC byte with one of [`OPUS_CONFIGS`], mono, one frame (code 0), so it decodes to
/// exactly [`FRAME_SAMPLES`] samples. The server checks it before relaying and every client
/// before decoding; anything else is dropped unread.
pub fn valid_frame(opus: &[u8]) -> bool {
    let Some(&toc) = opus.first() else { return false };
    (MIN_FRAME_BYTES..=MAX_FRAME_BYTES).contains(&opus.len()) && OPUS_CONFIGS.contains(&(toc >> 3)) && toc & 0b100 == 0 && toc & 0b11 == 0
}

/// Unordered unreliable channel for voice frames (stale audio is worthless).
pub struct VoiceChannel;

/// Client → server: one encoded frame of the local microphone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VoiceUp {
    /// Per-speaker frame counter (wraps).
    pub seq: u16,
    /// Last frame of a talkspurt (PTT released / VAD closed).
    pub end: bool,
    pub opus: Vec<u8>,
}

/// Server → client: a frame from `speaker` (the server-assigned `PlayerId`, never client-claimed).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VoiceDown {
    pub speaker: u64,
    pub seq: u16,
    pub end: bool,
    pub opus: Vec<u8>,
}

/// Client → server (reliable): stop/resume relaying `target`'s voice to me.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceMute {
    pub target: u64,
    pub muted: bool,
}

/// Registers the voice channel and messages (called by `net::ProtocolPlugin` on both sides).
pub fn register(app: &mut App) {
    app.add_channel::<VoiceChannel>(ChannelSettings { mode: ChannelMode::UnorderedUnreliable, priority: 3.0, ..default() })
        .add_direction(NetworkDirection::Bidirectional);
    app.register_message::<VoiceUp>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<VoiceDown>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<VoiceMute>().add_direction(NetworkDirection::ClientToServer);
}

/// Where a voice participant is, as far as the relay cares.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Earshot<'a> {
    pub id: u64,
    pub pos: Vec3,
    /// Which world the player is simulated in (Overland / a dungeon instance key).
    pub world: &'a str,
    pub placed: bool,
}

/// Why a frame was not relayed to one listener (for the server's stats).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Silenced {
    SelfListener,
    NotPlaced,
    OtherWorld,
    OutOfRange,
    Muted,
}

/// Does `listener` hear `speaker`? `muted_by_listener` = the listener muted this speaker.
pub fn audible(speaker: &Earshot, listener: &Earshot, muted_by_listener: bool) -> Result<(), Silenced> {
    if speaker.id == listener.id {
        return Err(Silenced::SelfListener);
    }
    if !speaker.placed || !listener.placed {
        return Err(Silenced::NotPlaced);
    }
    if speaker.world != listener.world {
        return Err(Silenced::OtherWorld);
    }
    if speaker.pos.distance_squared(listener.pos) > VOICE_RANGE_M * VOICE_RANGE_M {
        return Err(Silenced::OutOfRange);
    }
    if muted_by_listener {
        return Err(Silenced::Muted);
    }
    Ok(())
}

/// Token bucket: `RATE_PER_S` frames/s sustained, `RATE_BURST` at once.
#[derive(Clone, Copy, Debug)]
pub struct RateLimiter {
    tokens: f32,
    last: f32,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self { tokens: RATE_BURST, last: f32::NAN }
    }
}

impl RateLimiter {
    /// One frame at time `now` (seconds): `true` = allowed.
    pub fn allow(&mut self, now: f32) -> bool {
        if self.last.is_finite() {
            self.tokens = (self.tokens + (now - self.last).max(0.0) * RATE_PER_S).min(RATE_BURST);
        }
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Wrap-aware "a is newer than b" for u16 sequence numbers.
pub fn seq_newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_frames_are_validated() {
        let frame = |toc: u8, len: usize| {
            let mut v = vec![toc];
            v.resize(len, 0x55);
            v
        };
        for c in OPUS_CONFIGS {
            assert!(valid_frame(&frame(c << 3, 80)), "config {c}");
        }
        assert!(!valid_frame(&[]), "empty");
        assert!(!valid_frame(&frame(13 << 3, 1)), "TOC only (would be concealed)");
        assert!(!valid_frame(&frame(13 << 3, MAX_FRAME_BYTES + 1)), "oversized");
        assert!(valid_frame(&frame(13 << 3, MAX_FRAME_BYTES)));
        assert!(!valid_frame(&frame((13 << 3) | 0b100, 80)), "stereo");
        for code in 1..=3u8 {
            assert!(!valid_frame(&frame((13 << 3) | code, 80)), "frame count code {code}");
        }
        for c in [0u8, 2, 3, 12, 14, 16, 19, 31] {
            assert!(!valid_frame(&frame(c << 3, 80)), "config {c}: not a 20 ms SILK/hybrid frame");
        }
    }

    fn at(id: u64, x: f32, world: &str) -> Earshot<'_> {
        Earshot { id, pos: Vec3::new(x, 0.0, 0.0), world, placed: true }
    }

    #[test]
    fn proximity_world_mute_and_self() {
        let s = at(1, 0.0, "overland");
        assert_eq!(audible(&s, &at(2, 10.0, "overland"), false), Ok(()));
        assert_eq!(audible(&s, &at(2, VOICE_RANGE_M - 0.1, "overland"), false), Ok(()));
        assert_eq!(audible(&s, &at(2, VOICE_RANGE_M + 0.1, "overland"), false), Err(Silenced::OutOfRange));
        assert_eq!(audible(&s, &at(2, 1.0, "dungeon:Cav_01"), false), Err(Silenced::OtherWorld));
        assert_eq!(audible(&s, &at(2, 1.0, "overland"), true), Err(Silenced::Muted));
        assert_eq!(audible(&s, &at(1, 0.0, "overland"), false), Err(Silenced::SelfListener));
        let unplaced = Earshot { placed: false, ..at(2, 1.0, "overland") };
        assert_eq!(audible(&s, &unplaced, false), Err(Silenced::NotPlaced));
    }

    #[test]
    fn rate_limiter_allows_real_time_and_cuts_floods() {
        let mut r = RateLimiter::default();
        // Real time (50 fps) for 10 s: never limited.
        let mut t = 0.0;
        for _ in 0..500 {
            assert!(r.allow(t));
            t += 0.02;
        }
        // A flood of 1000 frames in 1 s: only ~burst + rate pass.
        let mut r = RateLimiter::default();
        let passed = (0..1000).filter(|i| r.allow(*i as f32 * 0.001)).count();
        assert!(passed <= (RATE_BURST + RATE_PER_S) as usize + 1, "{passed}");
        assert!(passed >= RATE_PER_S as usize, "{passed}");
    }

    #[test]
    fn seq_wraps() {
        assert!(seq_newer(1, 0));
        assert!(seq_newer(0, 65535));
        assert!(!seq_newer(65535, 0));
        assert!(!seq_newer(5, 5));
    }
}
