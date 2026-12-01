//! Content packs on the wire (docs/design/content-packs.md §3.4, §5.4).
//!
//! Assets are named by **pack index** (`u16`: the entry's position in the sorted manifest); no
//! asset name or path ever crosses the netcode. Every message is checked on arrival
//! ([`PackAudio::cleaned`], [`PackProp::cleaned`]): a client never trusts a server's numbers.
//!
//! - [`PackSync`]: once at join, the SHA-256 of the manifest the server serves. The client uses
//!   pack content only while it matches the manifest it downloaded; a second, different one ends
//!   pack use for the session (fallbacks only).
//! - [`PackAudio`]: start / stop a pack sound, or replace HL's music with a pack track.
//! - [`PackProp`]: a replicated static prop. Its bounds and collision travel with it, so a client
//!   without the pack still sees (a grey box) and collides with the same shape.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::untrusted::{MAX_COORD, all_finite, clamp_finite, fix_quat};

/// Props per server (server-side cap, §5.7).
pub const MAX_PROPS: usize = 4096;
/// Live pack voices on a client (§5.7); the oldest-farthest stops first.
pub const MAX_VOICES: usize = 16;
/// Sound starts per player per second the server allows (§5.7).
pub const SOUND_STARTS_PER_S: u32 = 20;
/// Model-space extent of a prop's bounds (the validator's `model_extent_m`).
pub const MODEL_EXTENT_M: f32 = 128.0;
/// Prop scale range.
pub const SCALE_MIN: f32 = 0.01;
pub const SCALE_MAX: f32 = 100.0;
/// Sound parameters (clamped on both sides).
pub const VOLUME_DB_MIN: f32 = -60.0;
pub const VOLUME_DB_MAX: f32 = 6.0;
pub const PITCH_MIN: f32 = 0.25;
pub const PITCH_MAX: f32 = 4.0;
pub const DISTANCE_MAX: f32 = 500.0;
pub const FADE_MS_MAX: u32 = 30_000;

/// Server → client, once at join, before any pack reference: the manifest's SHA-256.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackSync {
    pub sha256: [u8; 32],
}

/// Server → client: pack audio.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum PackAudio {
    /// Positional when `at` or `follow` (a player id) is set, else 2D.
    Play { handle: u32, sound: u16, at: Option<Vec3>, follow: Option<u64>, volume_db: f32, pitch: f32, max_distance: f32, looped: bool },
    Stop { handle: u32, fade_ms: u32 },
    /// `Some(track)`: replace HL's music with it; `None`: give the music back to HL.
    Music { track: Option<u16>, fade_ms: u32, looped: bool },
}

impl PackAudio {
    /// The message with every number in range, or `None` when it can't be played safely (a
    /// position that isn't finite or is outside the world).
    pub fn cleaned(self) -> Option<PackAudio> {
        Some(match self {
            PackAudio::Play { handle, sound, at, follow, volume_db, pitch, max_distance, looped } => {
                if let Some(p) = at
                    && !all_finite(&p.to_array(), MAX_COORD)
                {
                    return None;
                }
                PackAudio::Play {
                    handle,
                    sound,
                    at,
                    follow,
                    volume_db: clamp_finite(volume_db, VOLUME_DB_MIN, VOLUME_DB_MAX, 0.0),
                    pitch: clamp_finite(pitch, PITCH_MIN, PITCH_MAX, 1.0),
                    max_distance: clamp_finite(max_distance, 1.0, DISTANCE_MAX, 50.0),
                    looped,
                }
            }
            PackAudio::Stop { handle, fade_ms } => PackAudio::Stop { handle, fade_ms: fade_ms.min(FADE_MS_MAX) },
            PackAudio::Music { track, fade_ms, looped } => PackAudio::Music { track, fade_ms: fade_ms.min(FADE_MS_MAX), looped },
        })
    }
}

/// A static pack prop (replicated component on a server entity of its own).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PackProp {
    /// Pack index of the model.
    pub model: u16,
    /// Pack index of an image that replaces every material's base colour texture.
    pub texture: Option<u16>,
    pub pos: Vec3,
    pub rot: Quat,
    pub scale: f32,
    /// The model's validated model-space bounds (from the manifest), unscaled.
    pub bounds: (Vec3, Vec3),
    pub collide: bool,
}

impl PackProp {
    /// The prop with a unit rotation, or `None` when any number is out of range (it is then not
    /// shown and has no collision on this client; the server's collision is its own).
    pub fn cleaned(&self) -> Option<PackProp> {
        let mut p = self.clone();
        if !all_finite(&p.pos.to_array(), MAX_COORD) {
            return None;
        }
        if !(p.scale.is_finite() && (SCALE_MIN..=SCALE_MAX).contains(&p.scale)) {
            return None;
        }
        let (lo, hi) = p.bounds;
        if !all_finite(&lo.to_array(), MODEL_EXTENT_M) || !all_finite(&hi.to_array(), MODEL_EXTENT_M) || lo.cmpgt(hi).any() {
            return None;
        }
        fix_quat(&mut p.rot);
        Some(p)
    }

    /// The world-space collision box: centre, half extents (scaled), rotation.
    pub fn world_box(&self) -> (Vec3, Vec3, Quat) {
        let (lo, hi) = self.bounds;
        let centre = (lo + hi) * 0.5 * self.scale;
        let half = ((hi - lo) * 0.5 * self.scale).max(Vec3::splat(0.005));
        (self.pos + self.rot * centre, half, self.rot)
    }

    /// The prop's transform (model space → world).
    pub fn transform(&self) -> Transform {
        Transform { translation: self.pos, rotation: self.rot, scale: Vec3::splat(self.scale) }
    }
}

/// Lowercase hex of a hash (as the HTTPS API spells it).
pub fn hex(h: &[u8; 32]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop() -> PackProp {
        PackProp { model: 0, texture: None, pos: Vec3::new(1.0, 2.0, 3.0), rot: Quat::IDENTITY, scale: 1.0, bounds: (Vec3::splat(-1.0), Vec3::splat(1.0)), collide: true }
    }

    #[test]
    fn hostile_props_are_refused() {
        assert!(prop().cleaned().is_some());
        for bad in [
            PackProp { pos: Vec3::new(f32::NAN, 0.0, 0.0), ..prop() },
            PackProp { pos: Vec3::splat(1e9), ..prop() },
            PackProp { scale: 0.0, ..prop() },
            PackProp { scale: f32::INFINITY, ..prop() },
            PackProp { scale: 1000.0, ..prop() },
            PackProp { bounds: (Vec3::splat(1.0), Vec3::splat(-1.0)), ..prop() },
            PackProp { bounds: (Vec3::splat(-1000.0), Vec3::splat(1.0)), ..prop() },
            PackProp { bounds: (Vec3::splat(f32::NAN), Vec3::splat(1.0)), ..prop() },
        ] {
            assert!(bad.cleaned().is_none(), "{bad:?}");
        }
        let skew = PackProp { rot: Quat::from_xyzw(0.0, 0.0, 0.0, 1.2), ..prop() }.cleaned().unwrap();
        assert!((skew.rot.length() - 1.0).abs() < 1e-4);
        let nan_rot = PackProp { rot: Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0), ..prop() }.cleaned().unwrap();
        assert_eq!(nan_rot.rot, Quat::IDENTITY);
    }

    #[test]
    fn world_box_follows_scale_and_rotation() {
        let p = PackProp { bounds: (Vec3::new(0.0, 0.0, 0.0), Vec3::new(2.0, 4.0, 2.0)), scale: 2.0, rot: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2), ..prop() };
        let (c, h, _) = p.world_box();
        assert!((h - Vec3::new(2.0, 4.0, 2.0)).length() < 1e-5);
        assert!((c - (p.pos + p.rot * Vec3::new(2.0, 4.0, 2.0))).length() < 1e-4);
    }

    #[test]
    fn audio_numbers_are_clamped_and_bad_positions_dropped() {
        let play = PackAudio::Play { handle: 1, sound: 0, at: None, follow: None, volume_db: 99.0, pitch: f32::NAN, max_distance: 1e9, looped: false };
        let PackAudio::Play { volume_db, pitch, max_distance, .. } = play.cleaned().unwrap() else { panic!() };
        assert_eq!((volume_db, pitch, max_distance), (VOLUME_DB_MAX, 1.0, DISTANCE_MAX));
        let bad = PackAudio::Play { handle: 1, sound: 0, at: Some(Vec3::new(f32::INFINITY, 0.0, 0.0)), follow: None, volume_db: 0.0, pitch: 1.0, max_distance: 10.0, looped: false };
        assert!(bad.cleaned().is_none());
        let PackAudio::Music { fade_ms, .. } = (PackAudio::Music { track: Some(1), fade_ms: u32::MAX, looped: true }).cleaned().unwrap() else { panic!() };
        assert_eq!(fade_ms, FADE_MS_MAX);
    }
}
