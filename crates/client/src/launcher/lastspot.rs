//! rc183-load: the world streams behind the launcher's menus around where the selected character
//! last stood, not around the world's start. Online, the server places a returning character where
//! it logged out; with the menus' preload around the start, every tier there (the room, its
//! neighbours, their colliders) loaded only after PLAY, behind the loading screen: 10-25 s of the
//! owner's "near tiers" / "grounded" wait in five of six sessions (rc183-load protocol).
//!
//! In game (online, in the Overland) the local player's feet are written to `<home>\last_spot.ron`
//! every [`SAVE_EVERY_S`] when they moved, and when the app exits. At the next launch, when PLAY will
//! use the same character, the menus' initial set and the parked menu body go there. A wrong guess
//! (another server, the server moved the character) costs what the world's start costs: the near
//! tiers load after placement, as before. `OPENHL_LAST_SPOT=0`: always the world's start.

use std::path::PathBuf;
use std::time::Instant;

use bevy::prelude::*;
use serde::{Deserialize, Serialize};
use shared::movement::FLOAT_HEIGHT;

use super::GameState;
use crate::camera::LocalPlayer;

/// Seconds between saves while the player moves.
pub const SAVE_EVERY_S: f32 = 10.0;
/// A save only when the feet moved this far (m) since the last one.
const MOVED_M: f32 = 2.0;

/// The last Overland spot of a character on a server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Spot {
    pub server: String,
    pub character: String,
    pub feet: [f32; 3],
    pub yaw: f32,
}

impl Spot {
    pub fn feet(&self) -> Vec3 {
        Vec3::from_array(self.feet)
    }
}

/// `OPENHL_LAST_SPOT=0`: the menus stream around the world's start (rc182 and before).
pub fn enabled() -> bool {
    !std::env::var("OPENHL_LAST_SPOT").is_ok_and(|v| v.trim() == "0")
}

pub(crate) fn path() -> Option<PathBuf> {
    shared::paths::openhl_path("last_spot.ron")
}

/// The saved spot (none, unreadable or another format: none).
pub fn load() -> Option<Spot> {
    std::fs::read_to_string(path()?).ok().and_then(|t| ron::from_str(&t).ok())
}

fn save(s: &Spot) {
    let Some(p) = path() else { return };
    let Ok(text) = ron::to_string(s) else { return };
    // Temp file + rename: a crash mid-write leaves the old spot, never a torn one.
    let tmp = p.with_extension(format!("ron.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &p).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The spot the menus stream around: the saved one when PLAY goes online with the same character.
pub fn guess(saved: Option<Spot>, online: bool, character: Option<&str>) -> Option<Spot> {
    saved.filter(|s| online && character == Some(s.character.as_str()) && s.feet.iter().chain([&s.yaw]).all(|v| v.is_finite()))
}

/// Where the menus' world and parked body go (`None`: the world's start).
#[derive(Resource, Default, Debug, Clone)]
pub struct MenuSpot(pub Option<Spot>);

/// The writer's state: the last spot written.
#[derive(Default)]
pub(super) struct Written {
    at: Option<Instant>,
    feet: Option<Vec3>,
}

/// The spot to write now, if any: in game, online, in the Overland; due and moved (or forced at exit).
fn due(written: &Written, feet: Vec3, now: Instant, force: bool) -> bool {
    let moved = written.feet.is_none_or(|f| f.distance(feet) >= MOVED_M);
    let time = written.at.is_none_or(|t| now.duration_since(t).as_secs_f32() >= SAVE_EVERY_S);
    moved && (time || force)
}

/// Writes the local player's Overland spot (see the module docs).
pub(super) fn track(
    state: Res<State<GameState>>,
    net: Option<Res<crate::net::NetSettings>>,
    player: Query<&GlobalTransform, With<LocalPlayer>>,
    mut exits: MessageReader<AppExit>,
    mut menu: Option<ResMut<MenuSpot>>,
    mut written: Local<Written>,
) {
    let exiting = exits.read().next().is_some();
    if !enabled() || *state.get() != GameState::InGame || crate::world::direct::in_separate_world() {
        return;
    }
    let (Some(net), Some(tf)) = (net, player.iter().next()) else { return };
    let tf = tf.compute_transform();
    let feet = tf.translation - Vec3::Y * (FLOAT_HEIGHT + 0.05);
    let now = Instant::now();
    if !feet.is_finite() || !due(&written, feet, now, exiting) {
        return;
    }
    let character = net.args.account.as_ref().map_or_else(|| net.args.name.clone(), |a| a.character.clone());
    let (yaw, _, _) = tf.rotation.to_euler(EulerRot::YXZ);
    let s = Spot { server: net.args.server.to_string(), character, feet: feet.to_array(), yaw };
    save(&s);
    // "Exit to Main Menu" parks the menu body here (the next PLAY places the character here).
    if let Some(m) = menu.as_mut() {
        m.0 = Some(s);
    }
    written.at = Some(now);
    written.feet = Some(feet);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(character: &str) -> Spot {
        Spot { server: "127.0.0.1:5000".into(), character: character.into(), feet: [-134.4, 17.0, -213.5], yaw: 1.0 }
    }

    #[test]
    fn guess_needs_online_and_the_same_character() {
        assert_eq!(guess(Some(spot("player")), true, Some("player")), Some(spot("player")));
        assert_eq!(guess(Some(spot("player")), false, Some("player")), None);
        assert_eq!(guess(Some(spot("player")), true, Some("other")), None);
        assert_eq!(guess(Some(spot("player")), true, None), None);
        assert_eq!(guess(None, true, Some("player")), None);
        let mut bad = spot("player");
        bad.feet[1] = f32::NAN;
        assert_eq!(guess(Some(bad), true, Some("player")), None);
    }

    #[test]
    fn saves_when_moved_and_due_or_exiting() {
        let t0 = Instant::now();
        let fresh = Written::default();
        assert!(due(&fresh, Vec3::ZERO, t0, false));
        let w = Written { at: Some(t0), feet: Some(Vec3::ZERO) };
        // Moved, not due yet: only an exit writes.
        assert!(!due(&w, Vec3::X * 5.0, t0, false));
        assert!(due(&w, Vec3::X * 5.0, t0, true));
        // Due but standing still: nothing to write.
        let later = t0 + std::time::Duration::from_secs_f32(SAVE_EVERY_S + 1.0);
        assert!(!due(&w, Vec3::X * 0.5, later, false));
        assert!(due(&w, Vec3::X * 5.0, later, false));
    }

    #[test]
    fn spot_round_trips_through_ron() {
        let s = spot("player");
        let back: Spot = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
