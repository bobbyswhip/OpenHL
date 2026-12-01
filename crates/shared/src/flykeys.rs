//! Flying Keys (HL quest `COM_19` "The Daedalian Keys"): the wire types, HL's numbers and the pure
//! rules shared by the server (authority, `server::flykeys`) and the client (presentation and the
//! slap input, `client::flykeys`).
//!
//! HL puts one `BP_HW_FlyingKey_Cabinet` and one `BP_FlyingKeySplineFollower` (the key) in each of
//! 16 castle `SUB_*_TECH` levels, with a `FlyingKeySlaveSplineActor_<A..P>` spline running from the
//! key's six start points (`NP_FlyingKey_Position_<L>1..6`) to the cabinet. Ours is one shared key
//! per cabinet, owned by the server:
//!
//! `Idle` (hovering at a start point) → the first player inside HL's overlap cylinder claims it →
//! `Fleeing` (it flies the spline to its cabinet, waiting for its claimer) → `Slap` (it flutters
//! across the keyhole; the claimer slaps it in when it lines up) → `Open` (the cabinet stands open
//! for everyone) → `Cooling` (no key) → back to `Idle` at another start point.
//!
//! All numbers below are the 16 placed instances' own properties (identical in every level,
//! read with `hlassets/examples/flyingkey_probe.rs` and the exported `objects.json`). The slap
//! window is our reading of the cabinet's Story/Easy/Medium/Hard `Radius`/`Speed` pairs (the
//! Blueprint graph itself is not decoded): the key sweeps ±`StoryRadius` across the keyhole at the
//! difficulty's `Speed` (rad/s), and a slap lands while it is within that difficulty's `Radius`.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// HL's Wwise bank for the key and the cabinet (`Puzzles_BP_HW_FlyingKey_Cabinet_AKB`).
pub const BANK: &str = "puzzles_bp_hw_flyingkey_cabinet_akb";
/// HL's events in [`BANK`] (`/Game/WWise/Events/Puzzles/BP_HW_FlyingKey_Cabinet/*`).
pub const SFX_FLY_BURST: &str = "puzzle_key_fly_burst_Play";
pub const SFX_FLUTTER: &str = "puzzle_key_flutter_Play";
pub const SFX_ENTER: &str = "puzzle_key_enter_Play";
pub const SFX_SLAP: &str = "puzzle_key_slap_Play";
pub const SFX_SMASH: [&str; 4] = ["puzzle_key_smash_Play", "puzzle_key_smash_2_Play", "puzzle_key_smash_3_Play", "puzzle_key_smash_4_Play"];
pub const SFX_SOLVE: &str = "puzzle_key_solve_Play";

/// `BP_FlyingKeySplineFollower.Cylinder` (an engine 1 m cylinder at scale 5 × 4 × 5, overlap only
/// the player): a player this close (horizontally) to an idle key claims it.
pub const CLAIM_RADIUS_M: f32 = 2.5;
/// ... and within this vertically.
pub const CLAIM_HALF_HEIGHT_M: f32 = 2.0;
/// `ActivationDistance` 1000 cm: the fleeing key only flies on while its claimer is this close
/// (or ahead of it, nearer the cabinet); otherwise it hovers and waits.
pub const ACTIVATION_M: f32 = 10.0;
/// `SpeedAlongSpline` / `StartingSpeedOnSpline`: share of the spline flown per second (full / at the start).
pub const SPEED_ALONG: f32 = 0.09;
pub const START_SPEED_ALONG: f32 = 0.02;
/// The ramp from the starting to the full speed (s): ours, HL interpolates with `InterpToReachSpeed` 1.
pub const SPEED_RAMP_S: f32 = 1.5;
/// `TimeToGetBackToSpline`: from its start point onto the spline (s).
pub const BACK_TO_SPLINE_S: f32 = 1.0;
/// `JitterAmount` (cm) / `JitterSpeed` (Hz): the idle hover's wobble.
pub const JITTER_M: f32 = 0.20;
pub const JITTER_HZ: f32 = 2.0;
/// `MinTimeBetweenSplats` (s).
pub const MIN_SPLAT_GAP_S: f32 = 0.2;
/// `StoryRadius` (cm): the sweep half-width across the keyhole.
pub const SWEEP_CM: f32 = 48.0;
/// `NumTokensToAward`.
pub const TOKENS_TO_AWARD: u32 = 1;
/// HL's token: `ItemDefinition` `HouseToken` (`StorageLocation=MissionItems`), the
/// `HOGW_HouseChest` loot category's `ITEM_HouseToken` container.
pub const TOKEN_ITEM: &str = "HouseToken";
pub const TOKEN_LOOT_CATEGORY: &str = "HOGW_HouseChest";
/// The per-player claim key prefix (`Collected` / the store's chest claims): `flying_key:<cabinet id>`.
pub const CLAIM_PREFIX: &str = "flying_key:";

/// HL's cabinet difficulty settings (`DifficultySettings` picks one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum Difficulty {
    Story = 0,
    Easy = 1,
    #[default]
    Medium = 2,
    Hard = 3,
}

impl Difficulty {
    pub fn from_u8(v: u8) -> Difficulty {
        match v {
            0 => Difficulty::Story,
            1 => Difficulty::Easy,
            3 => Difficulty::Hard,
            _ => Difficulty::Medium,
        }
    }
    /// `<Difficulty>Radius` (cm): the window around the keyhole a slap lands in.
    pub fn radius_cm(self) -> f32 {
        match self {
            Difficulty::Story => 48.0,
            Difficulty::Easy => 35.0,
            Difficulty::Medium => 22.0,
            Difficulty::Hard => 13.0,
        }
    }
    /// `<Difficulty>Speed`: the sweep's angular speed (rad/s).
    pub fn speed(self) -> f32 {
        match self {
            Difficulty::Story => 1.0,
            Difficulty::Easy => 2.0,
            Difficulty::Medium => 3.0,
            Difficulty::Hard => 4.0,
        }
    }
}

/// The key's sideways offset from the keyhole (m, along [`FlyingKey::axis`]) `t` s into the slap.
pub fn slap_offset_m(t: f32, d: Difficulty) -> f32 {
    SWEEP_CM * 0.01 * (d.speed() * t).sin()
}

/// Does a slap `t` s into the minigame land?
pub fn slap_hits(t: f32, d: Difficulty) -> bool {
    slap_offset_m(t, d).abs() <= d.radius_cm() * 0.01 + 1e-4
}

/// Where the key flutters `t` s into the slap.
pub fn slap_pos(anchor: Vec3, axis: Vec3, t: f32, d: Difficulty) -> Vec3 {
    anchor + axis * slap_offset_m(t, d)
}

/// The key's state (one per cabinet).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum KeyPhase {
    /// Hovering at one of its six start points.
    #[default]
    Idle = 0,
    /// Claimed: flying its spline to the cabinet.
    Fleeing = 1,
    /// At the cabinet: the slap minigame.
    Slap = 2,
    /// Caught: the cabinet stands open (for everyone), no key.
    Open = 3,
    /// Cabinet closed again, no key until it respawns.
    Cooling = 4,
}

impl KeyPhase {
    /// The key is drawn.
    pub fn key_visible(self) -> bool {
        matches!(self, KeyPhase::Idle | KeyPhase::Fleeing | KeyPhase::Slap)
    }
}

/// How the cabinet opened (which of HL's open clips plays).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum Opened {
    #[default]
    No = 0,
    /// `FlyingKey_Cabinet_Open_Loot_anm`: the catcher's first catch here (a House Token).
    Loot = 1,
    /// `FlyingKey_Cabinet_Open_XP_anm`: a repeat catch (nothing to give).
    Xp = 2,
}

/// Replicated on the server's one entity per cabinet (with `net::WorldObjectId(cabinet)`), to
/// everyone in the cabinet's region.
#[derive(Component, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlyingKey {
    /// The cabinet's object id (`SUB_Library_TECH:BP_HW_FlyingKey_Cabinet13_2`).
    pub cabinet: String,
    /// The key's object id (the `BP_FlyingKeySplineFollower` the objects layer draws).
    pub key: String,
    pub phase: KeyPhase,
    /// The key's position (world m) as of this update.
    pub pos: Vec3,
    /// `PlayerId` of the claimer (0 = none).
    pub claimer: u64,
    /// Seconds into the current phase (the slap's sweep clock in `Slap`).
    pub t: f32,
    /// Missed slaps this round (each one plays a splat).
    pub splats: u8,
    pub opened: Opened,
    pub difficulty: Difficulty,
    /// The slap's centre (in front of the keyhole) and sweep axis (unit, horizontal).
    pub anchor: Vec3,
    pub axis: Vec3,
}

impl FlyingKey {
    /// Where the key is `t` s into the slap (clients draw the claimer's own sweep from their clock).
    pub fn slap_at(&self, t: f32) -> Vec3 {
        slap_pos(self.anchor, self.axis, t, self.difficulty)
    }
}

/// Client → server: the claimer slapped the key at `t` s into the slap (its own clock).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FlyingKeySlap {
    pub cabinet: String,
    pub t: f32,
}

/// A polyline route (world m) with distance lookup: the key's spline, sampled.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route {
    pub pts: Vec<Vec3>,
    cum: Vec<f32>,
}

impl Route {
    pub fn new(pts: Vec<Vec3>) -> Route {
        let mut cum = Vec::with_capacity(pts.len());
        let mut d = 0.0;
        for (i, p) in pts.iter().enumerate() {
            if i > 0 {
                d += p.distance(pts[i - 1]);
            }
            cum.push(d);
        }
        Route { pts, cum }
    }
    pub fn length(&self) -> f32 {
        self.cum.last().copied().unwrap_or(0.0)
    }
    pub fn start(&self) -> Vec3 {
        self.pts.first().copied().unwrap_or_default()
    }
    pub fn end(&self) -> Vec3 {
        self.pts.last().copied().unwrap_or_default()
    }
    /// Position `d` m along (clamped).
    pub fn at(&self, d: f32) -> Vec3 {
        let n = self.pts.len();
        if n == 0 {
            return Vec3::ZERO;
        }
        if n == 1 || d <= 0.0 {
            return self.pts[0];
        }
        if d >= self.length() {
            return self.pts[n - 1];
        }
        let i = self.cum.partition_point(|&c| c <= d).clamp(1, n - 1);
        let (a, b) = (self.cum[i - 1], self.cum[i]);
        let f = if b > a { (d - a) / (b - a) } else { 0.0 };
        self.pts[i - 1].lerp(self.pts[i], f)
    }
    /// The unit direction of travel near the end (for the slap's axis).
    pub fn end_dir(&self) -> Vec3 {
        let l = self.length();
        (self.end() - self.at((l - 1.0).max(0.0))).normalize_or(Vec3::X)
    }
}

/// The slap's sweep axis at a cabinet the key reaches heading `approach`: horizontal, across it.
pub fn sweep_axis(approach: Vec3) -> Vec3 {
    let flat = approach.with_y(0.0).normalize_or(Vec3::Z);
    Vec3::new(-flat.z, 0.0, flat.x)
}

/// The idle hover: start point + HL's small jitter (a deterministic wobble from the phase clock).
pub fn idle_pos(home: Vec3, t: f32) -> Vec3 {
    let w = std::f32::consts::TAU * JITTER_HZ * 0.25;
    home + Vec3::new((t * w).sin(), (t * w * 1.3).sin() * 0.5, (t * w * 0.7).cos()) * JITTER_M
}

// ---------------------------------------------------------------------------
// The House Token deposit: HL's `BP_HouseChest` (COM_19 steps 22-70)
// ---------------------------------------------------------------------------
//
// Every caught key pays a `HouseToken`; the player carries it to their own house's chest
// (`BP_HouseChest` in each common room; COM_19 checks `EvalHouseStatus` "Belongs To") and deposits
// every token they hold there. The chest's AnimBP (`ABP_House_Chests_Collectibles`) shows the count
// (`HouseChest_Token_01..16_anm`); at 16 (`M_COM_19_ChestTokensCollected` >= 16) it opens
// (`HouseChest_Open_anm`) and pays `REW_HouseChest_<house>` (a legendary house cape,
// `ITEM_Back_099..102_Legendary`). Progress is per player (HL keeps it in the save:
// `DbWriteMiscSaveDataItem("HouseChest")`); the chest prop is shared, so each client poses it from
// its own count and hears everyone's deposits.

/// HL's Wwise bank for the chest and its two events (`/Game/WWise/Events/InteractiveObjects/BP_HouseChest/`).
pub const CHEST_BANK: &str = "interactiveobjects_bp_housechest_akb";
pub const SFX_TOKEN_DROP: &str = "house_chest_token_drop_Play";
pub const SFX_CHEST_OPEN: &str = "house_chest_open_Play";
/// The chest's class in the objects layer.
pub const CHEST_CLASS: &str = "BP_HouseChest_C";
/// COM_19 step 39.1: `M_COM_19_ChestTokensCollected` is at least 16.
pub const TOKENS_FOR_CHEST: u8 = 16;
/// The depositor stands at most this far from the chest (m; HL's interact callout range, ours).
pub const CHEST_REACH_M: f32 = 3.0;
/// Per-player claim ids (the chest-claim store): one per deposited token, and the reward.
pub const DEPOSIT_PREFIX: &str = "house_token:";
pub const CHEST_REWARD_CLAIM: &str = "house_chest:reward";

/// The claim id of the `n`th deposited token (1-based).
pub fn deposit_claim(n: u8) -> String {
    format!("{DEPOSIT_PREFIX}{n:02}")
}

/// A chest's house from its placed `House` property (`HOUSE_HUFFLEPUFF`); the Blueprint's default
/// (no override, the Gryffindor chest) is Gryffindor.
pub fn chest_house(prop: Option<&str>) -> crate::appearance::House {
    use crate::appearance::House;
    match prop.map(str::to_ascii_uppercase).as_deref() {
        Some("HOUSE_HUFFLEPUFF") => House::Hufflepuff,
        Some("HOUSE_RAVENCLAW") => House::Ravenclaw,
        Some("HOUSE_SLYTHERIN") => House::Slytherin,
        _ => House::Gryffindor,
    }
}

/// COM_19's award container for a house's chest (steps 48.1 / 52.1 / 56.1 / 60.1).
pub fn reward_category(h: crate::appearance::House) -> &'static str {
    use crate::appearance::House;
    match h {
        House::Gryffindor => "REW_HouseChest_Gryff",
        House::Hufflepuff => "REW_HouseChest_Huff",
        House::Ravenclaw => "REW_HouseChest_Raven",
        House::Slytherin => "REW_HouseChest_Slyth",
    }
}

/// A deposit of `held` tokens into a chest holding `deposited`: (tokens taken, new count, opens now).
pub fn deposit(held: u32, deposited: u8) -> (u8, u8, bool) {
    let room = TOKENS_FOR_CHEST.saturating_sub(deposited) as u32;
    let take = held.min(room) as u8;
    let total = deposited + take;
    (take, total, take > 0 && total >= TOKENS_FOR_CHEST)
}

/// The chest clip a count shows (`ABP_House_Chests_Collectibles`' states): 0 `HouseChest_Empty_anm`,
/// 1-16 `HouseChest_Token_<n>_anm`, 17 `HouseChest_Open_anm`.
pub fn chest_clip(deposited: u8, opened: bool) -> usize {
    if opened { TOKENS_FOR_CHEST as usize + 1 } else { deposited.min(TOKENS_FOR_CHEST) as usize }
}

/// Client → server: deposit every House Token held into `chest` (its object id).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TokenDeposit {
    pub chest: String,
}

/// Server → client: `player`'s chest progress. Sent to the depositor and everyone near the chest on
/// a deposit (`added` > 0), and to each player at login (`chest` empty, `added` 0).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HouseChestSync {
    pub chest: String,
    pub player: u64,
    pub deposited: u8,
    pub added: u8,
    pub opened: bool,
    /// The reward items (`"<id> x<n>"`) when this deposit opened the chest.
    pub reward: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_lookup() {
        let r = Route::new(vec![Vec3::ZERO, Vec3::X * 2.0, Vec3::new(2.0, 0.0, 2.0)]);
        assert!((r.length() - 4.0).abs() < 1e-5);
        assert!(r.at(1.0).distance(Vec3::X) < 1e-5);
        assert!(r.at(3.0).distance(Vec3::new(2.0, 0.0, 1.0)) < 1e-5);
        assert_eq!(r.at(-1.0), Vec3::ZERO);
        assert_eq!(r.at(99.0), r.end());
        assert!(r.end_dir().distance(Vec3::Z) < 1e-4);
    }

    /// The sweep passes the keyhole: a slap at t = 0 (centre) lands; at the sweep's edge it doesn't
    /// (except on Story, whose window is the whole sweep).
    #[test]
    fn slap_window() {
        let edge = |d: Difficulty| std::f32::consts::FRAC_PI_2 / d.speed();
        for d in [Difficulty::Easy, Difficulty::Medium, Difficulty::Hard] {
            assert!(slap_hits(0.0, d), "{d:?} centre");
            assert!(!slap_hits(edge(d), d), "{d:?} edge");
        }
        assert!(slap_hits(edge(Difficulty::Story), Difficulty::Story));
        // Harder = narrower share of the sweep.
        let duty = |d: Difficulty| (0..1000).filter(|i| slap_hits(*i as f32 * 0.01, d)).count();
        assert!(duty(Difficulty::Easy) > duty(Difficulty::Medium) && duty(Difficulty::Medium) > duty(Difficulty::Hard));
    }

    #[test]
    fn sweep_axis_is_across() {
        let a = sweep_axis(Vec3::new(1.0, -0.3, 0.0));
        assert!(a.dot(Vec3::X).abs() < 1e-5 && (a.length() - 1.0).abs() < 1e-5 && a.y == 0.0);
    }

    #[test]
    fn house_token_deposits() {
        use crate::appearance::House;
        assert_eq!(deposit(1, 0), (1, 1, false));
        assert_eq!(deposit(5, 13), (3, 16, true), "only what fits; the 16th opens it");
        assert_eq!(deposit(0, 4), (0, 4, false));
        assert_eq!(deposit(2, 16), (0, 16, false), "a full chest takes nothing and does not reopen");
        assert_eq!(chest_clip(0, false), 0);
        assert_eq!(chest_clip(7, false), 7);
        assert_eq!(chest_clip(16, true), 17);
        assert_eq!(chest_house(Some("HOUSE_RAVENCLAW")), House::Ravenclaw);
        assert_eq!(chest_house(None), House::Gryffindor, "the Blueprint default");
        assert_eq!(reward_category(House::Slytherin), "REW_HouseChest_Slyth");
        assert_eq!(deposit_claim(3), "house_token:03");
    }
}
