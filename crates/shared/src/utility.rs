//! Utility spells (docs/design/spell-world-interactions.md, "Lumos", "Revelio", "Reparo"):
//! HL's non-combat spells, cast with their own input (not the combat bar). HL's numbers come from
//! `SpellDefinition` and the spells' Blueprints (`BP_LumosSpell`, `BP_RevelioSpell`).
//!
//! - **Lumos** is a toggle: the server keeps [`LumosLit`] on the caster (replicated, so everyone
//!   sees the wand light, late joiners too) and moves the creatures that follow a lit wand —
//!   moths to their picture frames, Merlin glowbugs to their crystals ([`Follower`]).
//! - **Revelio** is a pulse ([`UtilityFx`] to everyone near): everyone sees HL's ground bloom;
//!   the caster's client highlights the interactables in range for [`REVELIO_SECS`].
//! - **Reparo** targets a broken object (the server mends it: `WorldReact` back to whole).

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum UtilitySpell {
    Lumos = 1,
    Revelio = 2,
    Reparo = 3,
    /// HL `Wingardium` (protocol 0023): pick up the movable object under the crosshair and carry
    /// it in front of the wand (`on` = grab / keep holding, `on: false` = let go, where it falls).
    Wingardium = 4,
    /// HL `Vanishment` (Evanesco): the object under the crosshair vanishes (it comes back like a
    /// broken one, `worldfx` respawn rules).
    Evanesco = 5,
    /// HL `Conjuration`: conjures at the aim point (HL allows it only in the Room of Requirement
    /// and the Vivarium; the server answers with the cast effect only, see the design doc).
    Conjuration = 6,
}

impl UtilitySpell {
    /// HL `SpellDefinition.CooldownTime` (s).
    pub fn cooldown(self) -> f32 {
        match self {
            UtilitySpell::Lumos => 0.5,
            UtilitySpell::Revelio => 1.0,
            UtilitySpell::Reparo => 0.5,
            UtilitySpell::Wingardium => 0.5,
            // HL 0 (our 0.5 s floor against spam).
            UtilitySpell::Evanesco | UtilitySpell::Conjuration => 0.5,
        }
    }
    /// The school curriculum's key (`shared::school::CURRICULUM`) the spell is learned under.
    pub fn key(self) -> &'static str {
        match self {
            UtilitySpell::Lumos => "Lumos",
            UtilitySpell::Revelio => "Revelio",
            UtilitySpell::Reparo => "Reparo",
            UtilitySpell::Wingardium => "WingardiumLeviosa",
            UtilitySpell::Evanesco => "Vanishment",
            UtilitySpell::Conjuration => "Conjuration",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            UtilitySpell::Lumos => "Lumos",
            UtilitySpell::Revelio => "Revelio",
            UtilitySpell::Reparo => "Reparo",
            UtilitySpell::Wingardium => "Wingardium Leviosa",
            UtilitySpell::Evanesco => "Evanesco",
            UtilitySpell::Conjuration => "Conjuration",
        }
    }
}

/// HL `BP_LumosSpell.LevelDataArray[0]`: the wand light's radius (m) and intensity (UE units).
pub const LUMOS_RADIUS_M: f32 = 20.0;
pub const LUMOS_INTENSITY_UE: f32 = 20000.0;
/// HL `SpellDefinition.Duration` for Revelio (s).
pub const REVELIO_SECS: f32 = 10.0;
/// HL `BP_RevelioSpell` reach: `HogwartsRange` 4000 cm, `OverlandRange` 8192 cm (m).
pub const REVELIO_RANGE_HOGWARTS_M: f32 = 40.0;
pub const REVELIO_RANGE_OVERLAND_M: f32 = 81.92;
/// HL `BP_RevelioSpell.HiddenObjectRange` (m): hidden things within it are revealed.
pub const REVELIO_HIDDEN_M: f32 = 5.0;
/// HL `SpellDefinition.Range` for Reparo (m).
pub const REPARO_RANGE_M: f32 = 30.0;
/// HL `SpellDefinition.Range` for Wingardium (m) and `BP_WingardiumSpell`'s carry distance range
/// (175-700 cm) and `MaxHeight` (600 cm) above the caster.
pub const WINGARDIUM_RANGE_M: f32 = 10.0;
pub const WINGARDIUM_MIN_M: f32 = 1.75;
pub const WINGARDIUM_MAX_M: f32 = 7.0;
pub const WINGARDIUM_MAX_HEIGHT_M: f32 = 6.0;
/// HL `SpellDefinition.Range` for Vanishment (Evanesco) and Conjuration (m).
pub const EVANESCO_RANGE_M: f32 = 50.0;
pub const CONJURATION_RANGE_M: f32 = 10.0;

/// Where a Wingardium-held object rides: `dist` m along the caster's aim from its wand, clamped to
/// HL's carry distance and to `WINGARDIUM_MAX_HEIGHT_M` above the caster's feet.
pub fn wingardium_hold_point(wand: Vec3, aim: Vec3, dist: f32, feet_y: f32) -> Vec3 {
    let d = aim.normalize_or(Vec3::NEG_Z);
    let p = wand + d * dist.clamp(WINGARDIUM_MIN_M, WINGARDIUM_MAX_M);
    p.with_y(p.y.min(feet_y + WINGARDIUM_MAX_HEIGHT_M))
}

/// Client -> server: cast a utility spell. `on` is Lumos' new state (ignored by the others);
/// `aim` is where the crosshair points (Reparo's target).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UtilityCast {
    pub spell: UtilitySpell,
    pub on: bool,
    pub aim: Vec3,
}

/// Server -> clients: a utility spell went off at `pos` (the caster's) at server `tick`.
/// Revelio: the pulse (everyone draws the bloom; the caster's client highlights). Lumos: the
/// light turned on / off (its sound). Reparo: `target` was mended where it stands, `at`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UtilityFx {
    pub spell: UtilitySpell,
    pub caster: u64,
    pub pos: Vec3,
    pub dir: Vec3,
    pub on: bool,
    pub target: Option<String>,
    pub at: Vec3,
    pub tick: u32,
}

/// On a player entity: their wand is lit (Lumos).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct LumosLit(pub bool);

/// What follows a lit wand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum FollowerKind {
    /// HL `BP_Moth`: delivered to its `BP_MothPictureFrame`, which dissolves.
    Moth = 1,
    /// HL `BP_Sphinx_Puzzle_A_GlowBugs`: led into a `BP_Sphinx_Puzzle_A_Crystal`, which lights.
    GlowBugs = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum FollowMode {
    /// At its home spot.
    #[default]
    Home = 0,
    /// Following `leader`'s lit wand.
    Following = 1,
    /// Lost the light: heading home.
    Returning = 2,
    /// Delivered (moth on its frame, glowbugs in their crystal): stays until the puzzle resets.
    Placed = 3,
}

/// On a server follower entity (with `WorldObjectId`): where it is now. The server moves it at
/// 20 Hz; clients ease toward `pos`.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Follower {
    pub kind: FollowerKind,
    pub mode: FollowMode,
    pub pos: Vec3,
    /// `PlayerId` of the leader while `Following` (0 = none).
    pub leader: u64,
}

/// Where a follower hovers relative to its leader: above and a little in front of the wand hand.
pub fn follow_offset(kind: FollowerKind) -> Vec3 {
    match kind {
        FollowerKind::Moth => Vec3::new(0.0, 1.1, 0.0),
        FollowerKind::GlowBugs => Vec3::new(0.0, 0.8, 0.0),
    }
}

/// How close (m) a follower stays to the wand (it doesn't sit on it).
pub const FOLLOW_GAP_M: f32 = 1.2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hl_numbers() {
        assert_eq!(UtilitySpell::Revelio.cooldown(), 1.0);
        assert!(REVELIO_RANGE_OVERLAND_M > REVELIO_RANGE_HOGWARTS_M);
        assert!(follow_offset(FollowerKind::Moth).y > 0.0);
    }

    #[test]
    fn wingardium_hold_point_is_clamped() {
        let p = wingardium_hold_point(Vec3::new(0.0, 1.5, 0.0), Vec3::NEG_Z, 20.0, 0.0);
        assert!((p.z + WINGARDIUM_MAX_M).abs() < 1e-4);
        let up = wingardium_hold_point(Vec3::new(0.0, 1.5, 0.0), Vec3::Y, 7.0, 0.0);
        assert!((up.y - WINGARDIUM_MAX_HEIGHT_M).abs() < 1e-4);
        let near = wingardium_hold_point(Vec3::ZERO, Vec3::X, 0.1, 0.0);
        assert!((near.x - WINGARDIUM_MIN_M).abs() < 1e-4);
    }
}
