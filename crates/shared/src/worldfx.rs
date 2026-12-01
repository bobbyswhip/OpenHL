//! Spell ↔ world interactions (docs/design/spell-world-interactions.md): the rules and the
//! replicated state shared by the server (authority) and the client (presentation only).
//!
//! HL drives every spell-reactive object through one component, `ObjectStateComponent`, and the
//! `MaterialPropertyData` asset it points at (`DA_*_MPD`): health, persistence, fire (burn front
//! speed/width, char %, destroy-when-charred delay, fire damage) and ice (freezable, damage
//! multipliers). The exporter copies those numbers into `objects.json` (`params.react`); this
//! module turns a spell hit plus those numbers into a state with **server-tick timestamps**, so a
//! client that joins late (or streams the object in later) draws exactly the same moment of the
//! same burn / thaw / shatter as everyone else.
//!
//! Timing sources (all HL's): Glacius object freeze `SpellDefinition.Duration` 60 s, at most
//! `LimitedCountObject` 3 frozen objects per caster; the frost overlay is `BP_SkinFX_DeepFreeze`
//! (attack 0.12 s, sustain held, release 1 s ease-in-out); the ground frost decal is
//! `VFX_BP_Decal3D_DeepFreeze_Ice` (fade in 2 s, fade out 3 s after a 5 s hold); the scorch decal
//! is `VFX_BP_Decal3D_Scorch_Incendio` (ember glow out by 2.5 s, decal out from 7 s to 11 s);
//! object damage is `SpellDefinition.DamageObject`.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::combat::{Spell, ticks};
use crate::movement::TICK_HZ;

/// `objects.json` families this system owns (exporter: `hlassets::export::objects::react_family`).
pub const FAMILIES: [&str; 6] = ["burnable", "breakable", "explosive", "spellcube", "puddle", "throwable"];

pub fn is_react_family(f: &str) -> bool {
    FAMILIES.contains(&f)
}

/// HL `SpellDefinition.Duration` for Glacius on an object (s).
pub const FREEZE_SECS: f32 = 60.0;
/// HL `SpellDefinition.LimitedCountObject` for Glacius: frozen objects per caster.
pub const FREEZE_LIMIT: usize = 3;
/// `BP_SkinFX_DeepFreeze` envelope.
pub const FROST_ATTACK_SECS: f32 = 0.12;
pub const FROST_RELEASE_SECS: f32 = 1.0;
/// Non-persistent broken/burnt objects come back after this (ours: HL restores them when the
/// area streams back in; an MMO world never unloads, so the server restores them on a timer, and
/// only while no player stands within [`RESPAWN_CLEAR_M`]).
pub const RESPAWN_SECS: f32 = 300.0;
pub const RESPAWN_CLEAR_M: f32 = 12.0;
/// How long a shattered / burnt-away / exploded object takes to disappear on screen.
pub const GONE_FADE_SECS: f32 = 0.6;
/// Diameter used to time a burn front when the mesh bounds are unknown (cm).
pub const DEFAULT_BURN_SPAN_CM: f32 = 300.0;

/// What a spell does to the world (HL `SpellDefinition.ImpactType` + `DamageObject`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Element {
    pub fire: bool,
    pub ice: bool,
    /// HL `DamageObject` (object hit points).
    pub damage: f32,
    /// Area radius (m) for blasts (Confringo/Bombarda/finisher): every object in it is hit.
    pub radius: f32,
}

/// HL's numbers per spell (`SpellDefinition`, base upgrade): Basic Cast is HL's Stupefy tool
/// (DamageObject 50), Stupefy the heavy cast (65), Confringo 150 + fire, Diffindo 55, "Bombarda"
/// is Expulso (150, blast), Incendio fire (0 damage), Glacius ice; the finisher uses
/// `FinisherAMBossKiller`'s blast with a large object damage so it breaks anything breakable.
pub fn element(spell: Spell) -> Element {
    let e = |fire: bool, ice: bool, damage: f32, radius: f32| Element { fire, ice, damage, radius };
    match spell {
        Spell::BasicCast => e(false, false, 50.0, 0.0),
        Spell::Stupefy => e(false, false, 65.0, 0.0),
        Spell::Incendio => e(true, false, 0.0, 0.0),
        Spell::Confringo => e(true, false, 150.0, 3.0),
        Spell::Glacius => e(false, true, 0.0, 0.0),
        Spell::Diffindo => e(false, false, 55.0, 0.0),
        Spell::Bombarda => e(false, false, 150.0, 3.0),
        Spell::AncientFinisher => e(false, false, 500.0, 5.0),
        _ => e(false, false, 0.0, 0.0),
    }
}

/// `params.react` from `objects.json`, with HL's C++ defaults where the data leaves a field out
/// (documented in docs/design/spell-world-interactions.md "Defaults").
#[derive(Clone, Debug, PartialEq)]
pub struct ReactDef {
    pub health: f32,
    pub persistent: bool,
    pub damagable: bool,
    pub explode_on_fire: bool,
    pub min_damage: f32,
    pub freezable: bool,
    pub immune_to_fire: bool,
    pub damagable_when_frozen: bool,
    pub damagable_when_charred: bool,
    /// HL `bCanBecomeMovable`: Levioso / Accio / Depulso / Descendo / Flipendo move it.
    pub movable: bool,
    pub destroy_when_charred: bool,
    pub destroy_delay_s: f32,
    pub burn_rate_cm_s: f32,
    pub burn_ring_cm: f32,
    pub charred_pct: f32,
    pub frozen_damage_mul: f32,
    pub charred_damage_mul: f32,
    pub death_fx: Vec<String>,
    pub death_sfx: Vec<String>,
    pub fire_fx: Vec<String>,
    pub fire_sfx: Vec<String>,
    pub hit_sfx: Option<String>,
    pub burn_material: Option<String>,
    pub charred_material: Option<String>,
}

impl ReactDef {
    pub fn from_json(family: &str, v: Option<&Value>) -> ReactDef {
        let g = |k: &str| v.and_then(|v| v.get(k));
        let f = |k: &str, d: f32| g(k).and_then(Value::as_f64).map_or(d, |x| x as f32);
        let b = |k: &str, d: bool| g(k).and_then(Value::as_bool).unwrap_or(d);
        let list = |k: &str| g(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        let s = |k: &str| g(k).and_then(Value::as_str).map(str::to_owned);
        // Families HL authors as fire-only (webs, vines, briars, egg sacs) leave `bDamagable`
        // explicitly false; the rest take the C++ default (damagable).
        let burnable = family == "burnable";
        ReactDef {
            health: f("health", 50.0),
            persistent: b("persistent", false),
            damagable: b("damagable", true) && family != "puddle" && family != "spellcube",
            explode_on_fire: b("explode_on_fire", false) || family == "explosive",
            min_damage: f("min_damage", 0.0),
            freezable: b("freezable", true),
            immune_to_fire: b("immune_to_fire", false) || family == "puddle" || family == "spellcube",
            damagable_when_frozen: b("damagable_when_frozen", burnable),
            damagable_when_charred: b("damagable_when_charred", true),
            movable: b("movable", matches!(family, "breakable" | "explosive" | "spellcube" | "throwable")) && !matches!(family, "puddle" | "burnable"),
            destroy_when_charred: b("destroy_when_charred", burnable),
            destroy_delay_s: f("destroy_delay_s", 3.0),
            burn_rate_cm_s: f("burn_rate_cm_s", 100.0),
            burn_ring_cm: f("burn_ring_cm", 20.0),
            charred_pct: f("charred_pct", 1.0),
            frozen_damage_mul: f("frozen_damage_mul", 1.5),
            charred_damage_mul: f("charred_damage_mul", 10.0),
            death_fx: list("death_fx"),
            death_sfx: list("death_sfx"),
            fire_fx: list("fire_fx"),
            fire_sfx: list("fire_sfx"),
            hit_sfx: s("hit_sfx"),
            burn_material: s("burn_material"),
            charred_material: s("charred_material"),
        }
    }

    /// Fire takes hold (HL: a burn rate above the 1e-5 "never" marker, not immune, not water).
    pub fn burns(&self) -> bool {
        !self.immune_to_fire && self.burn_rate_cm_s > 0.001
    }

    /// Seconds for the burn front to cross `span_cm` and reach `charred_pct` of it.
    pub fn burn_secs(&self, span_cm: f32) -> f32 {
        (span_cm * self.charred_pct.clamp(0.05, 1.0) / self.burn_rate_cm_s.max(1.0)).clamp(0.5, 30.0)
    }
}

/// How an object went away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum GoneCause {
    #[default]
    None = 0,
    /// Burnt away (`bDestroyWhenCharred`).
    Burnt = 1,
    /// Broken by damage (`DeathFX2`).
    Broken = 2,
    /// Shattered while frozen (`bDamagableWhenFrozen`).
    Shattered = 3,
    /// Exploded (explosive barrel).
    Exploded = 4,
    /// Vanished with Evanesco (HL `Vanishment`; protocol 0023): no break / burn-away effects.
    Vanished = 5,
}

/// The replicated state of one spell-reactive world object (on the server's `WorldObjectId`
/// entity). Every field is a server tick (0 = never), so the visuals at any moment follow from
/// the state alone — late joiners and re-streamed objects see the same thing as everyone else.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct WorldReact {
    /// Glacius: frozen from / until (thaws then; fire thaws it early by moving `frozen_until`).
    pub frozen_since: u32,
    pub frozen_until: u32,
    /// Fire: when it caught and where (the burn front grows from here).
    pub burn_since: u32,
    pub burn_from: Vec3,
    /// When the fire stopped spreading (charred) — 0 while burning or never burnt.
    pub charred_at: u32,
    /// Explosive: the lit fuse runs out (it explodes) at this tick.
    pub fuse_until: u32,
    /// Gone (burnt away / broken / shattered / exploded) since; 0 = standing.
    pub gone_since: u32,
    pub cause: GoneCause,
    /// A gone object comes back at this tick (0 = stays gone: HL `bIsPersistent`).
    pub respawn_at: u32,
    /// Moved by a spell (Accio / Depulso / Descendo / Flipendo): displacement from the placed
    /// position at `move_since` and at `move_until` (a throw: lerp + `move_arc` m of arc and
    /// `move_spin` turns of tumble); it rests at `move_to` afterwards.
    pub move_from: Vec3,
    pub move_to: Vec3,
    pub move_since: u32,
    pub move_until: u32,
    pub move_arc: f32,
    pub move_spin: f32,
    /// Levioso: held [`LIFT_M`] above its rest point between these ticks, bobbing.
    pub lift_since: u32,
    pub lift_until: u32,
    /// Bumped on every server change (a respawn reuses the same entity).
    pub revision: u32,
}

impl WorldReact {
    pub fn frozen(&self, tick: u32) -> bool {
        self.frozen_since != 0 && tick >= self.frozen_since && tick < self.frozen_until
    }
    pub fn gone(&self, tick: u32) -> bool {
        self.gone_since != 0 && tick >= self.gone_since && (self.respawn_at == 0 || tick < self.respawn_at)
    }
    pub fn lifted(&self, tick: u32) -> bool {
        self.lift_since != 0 && tick >= self.lift_since && tick < self.lift_until
    }
    pub fn moving(&self, tick: u32) -> bool {
        self.move_since != 0 && tick >= self.move_since && tick < self.move_until
    }
    /// Away from its placed spot (its level collider no longer fits it).
    pub fn displaced(&self, tick: u32) -> bool {
        self.lifted(tick) || (self.move_since != 0 && (self.move_to != Vec3::ZERO || self.moving(tick)))
    }
    pub fn burning(&self, tick: u32) -> bool {
        self.burn_since != 0 && tick >= self.burn_since && !self.gone(tick) && (self.charred_at == 0 || tick < self.charred_at)
    }
}

/// Levioso: how high a lifted object floats (m) and how long it takes to rise / settle (s).
pub const LIFT_M: f32 = 1.4;
pub const LIFT_EASE_SECS: f32 = 0.5;
/// HL `SpellDefinition.Duration` for Levioso on an object (s) and its object limit per caster.
pub const LIFT_SECS: f32 = 60.0;
pub const LIFT_LIMIT: usize = 3;

/// Where a spell-moved object is (offset from its placed position) and how it is turned at
/// (fractional) tick `t`: the throw path, then the Levioso float with a gentle bob.
pub fn displacement(r: &WorldReact, t: f32) -> (Vec3, Quat) {
    let hz = TICK_HZ as f32;
    let mut off = Vec3::ZERO;
    let mut rot = Quat::IDENTITY;
    if r.move_since != 0 && t >= r.move_since as f32 {
        let span = (r.move_until as f32 - r.move_since as f32).max(1.0);
        let s = ((t - r.move_since as f32) / span).clamp(0.0, 1.0);
        let flat = r.move_from.lerp(r.move_to, s);
        off = flat + Vec3::Y * (r.move_arc * 4.0 * s * (1.0 - s));
        let dir = (r.move_to - r.move_from).with_y(0.0);
        if r.move_spin != 0.0 && dir.length_squared() > 1e-4 {
            let axis = Vec3::Y.cross(dir.normalize());
            rot = Quat::from_axis_angle(axis, r.move_spin * std::f32::consts::TAU * s);
        }
    }
    if r.lift_since != 0 && t >= r.lift_since as f32 {
        let up = ((t - r.lift_since as f32) / (LIFT_EASE_SECS * hz)).clamp(0.0, 1.0);
        let down = if t >= r.lift_until as f32 { 1.0 - ((t - r.lift_until as f32) / (LIFT_EASE_SECS * hz)).clamp(0.0, 1.0) } else { 1.0 };
        let h = ease_in_out(up) * ease_in_out(down);
        let secs = (t - r.lift_since as f32) / hz;
        let (bob, turn) = levioso_bob(secs);
        off += Vec3::Y * (LIFT_M * h + bob * h);
        rot *= Quat::from_rotation_y(turn * h);
    }
    (off, rot)
}

/// Bob height above the float (m) of the gentle up-down and its turn (rad).
pub const LEVIOSO_BOB_M: f32 = 0.06;
/// HL `LeviosoTargetOffsetCurve`: keys (0, 0) (0.6, 2) (1.2, 0), one bob every 1.2 s;
/// `LeviosoTargetRotationCurve`: a +-0.02 wobble over 6 s (`BP_LeviosoSpell`). The curve's
/// height units are not resolved (HL drives a physics hover toward it), so the bob keeps our
/// [`LEVIOSO_BOB_M`] on HL's period and shape.
pub const LEVIOSO_BOB_PERIOD_S: f32 = 1.2;
pub const LEVIOSO_WOBBLE_RAD: f32 = 0.02;
pub const LEVIOSO_WOBBLE_PERIOD_S: f32 = 6.0;

/// A lifted object's bob (m above the float) and turn (rad) `secs` into the lift.
/// `OPENHL_WORLDFX_HL_BOB=0`: the old 3.7 s sine bob and 0.15 rad sway.
pub fn levioso_bob(secs: f32) -> (f32, f32) {
    static HL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*HL.get_or_init(|| !std::env::var("OPENHL_WORLDFX_HL_BOB").is_ok_and(|v| v.trim() == "0")) {
        return (LEVIOSO_BOB_M * (secs * 1.7).sin(), 0.15 * (secs * 0.6).sin());
    }
    let tau = std::f32::consts::TAU;
    (LEVIOSO_BOB_M * 0.5 * (1.0 - (secs * tau / LEVIOSO_BOB_PERIOD_S).cos()), LEVIOSO_WOBBLE_RAD * (secs * tau / LEVIOSO_WOBBLE_PERIOD_S).sin())
}

/// Frost overlay strength 0..1 at render tick `t` (HL `BP_SkinFX_DeepFreeze`: a 0.12 s attack,
/// held, then a 1 s ease-in-out release when it thaws).
pub fn frost_alpha(r: &WorldReact, t: f32) -> f32 {
    if r.frozen_since == 0 {
        return 0.0;
    }
    let (a, b) = (r.frozen_since as f32, r.frozen_until as f32);
    let hz = TICK_HZ as f32;
    if t < a {
        return 0.0;
    }
    let attack = ((t - a) / (FROST_ATTACK_SECS * hz)).clamp(0.0, 1.0);
    let release = if t <= b { 1.0 } else { 1.0 - ease_in_out(((t - b) / (FROST_RELEASE_SECS * hz)).clamp(0.0, 1.0)) };
    attack * release
}

/// UE `EEasingFunc::EaseInOut` (exponent 2).
pub fn ease_in_out(x: f32) -> f32 {
    if x < 0.5 { 2.0 * x * x } else { 1.0 - 2.0 * (1.0 - x) * (1.0 - x) }
}

/// A transient world mark (ground frost, scorch) the server places where a spell hit the world;
/// replicated to everyone nearby and despawned by the server when it has faded.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WorldPatch {
    pub kind: PatchKind,
    pub pos: Vec3,
    pub normal: Vec3,
    /// Radius (m).
    pub radius: f32,
    pub since: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum PatchKind {
    /// Glacius (`VFX_BP_Decal3D_DeepFreeze_Ice`).
    Frost = 1,
    /// Incendio / Confringo (`VFX_BP_Decal3D_Scorch_Incendio`).
    Scorch = 2,
}

impl PatchKind {
    /// (fade-in s, hold-until s, gone-by s) — HL's decal timelines.
    pub fn timing(self) -> (f32, f32, f32) {
        match self {
            PatchKind::Frost => (2.0, 7.0, 10.0),
            PatchKind::Scorch => (0.3, 7.0, 11.0),
        }
    }
    pub fn lifetime_ticks(self) -> u32 {
        ticks(self.timing().2)
    }
}

/// (opacity, ember glow) of a patch `secs` after it appeared.
pub fn patch_alpha(kind: PatchKind, secs: f32) -> (f32, f32) {
    let (fade_in, hold, gone) = kind.timing();
    if secs < 0.0 || secs >= gone {
        return (0.0, 0.0);
    }
    let a = match kind {
        // HL fade-in curve starts at 0.5 and eases to 1 over 2 s.
        PatchKind::Frost if secs < fade_in => 0.5 + 0.5 * ease_in_out(secs / fade_in),
        _ if secs < fade_in => secs / fade_in,
        _ if secs < hold => 1.0,
        _ => 1.0 - (secs - hold) / (gone - hold),
    };
    let glow = if kind == PatchKind::Scorch { (1.0 - secs / 2.5).max(0.0) } else { 0.0 };
    (a.clamp(0.0, 1.0), glow)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HL's Levioso bob: one cycle per 1.2 s from the float height up and back, a 0.02 rad wobble.
    #[test]
    fn levioso_bob_follows_hl_curves() {
        if std::env::var("OPENHL_WORLDFX_HL_BOB").is_ok_and(|v| v.trim() == "0") {
            return;
        }
        assert!(levioso_bob(0.0).0.abs() < 1e-6);
        assert!((levioso_bob(0.6).0 - LEVIOSO_BOB_M).abs() < 1e-5, "peak at HL's 0.6 s key");
        assert!(levioso_bob(1.2).0.abs() < 1e-5, "back down at 1.2 s");
        assert!((0..100).map(|i| levioso_bob(i as f32 * 0.1).1.abs()).all(|r| r <= LEVIOSO_WOBBLE_RAD + 1e-6));
    }

    #[test]
    fn frost_envelope() {
        let r = WorldReact { frozen_since: 100, frozen_until: 100 + 60 * 60, ..default() };
        assert_eq!(frost_alpha(&r, 99.0), 0.0);
        assert!(frost_alpha(&r, 101.0) > 0.0 && frost_alpha(&r, 101.0) < 1.0);
        assert_eq!(frost_alpha(&r, 2000.0), 1.0);
        assert!(frost_alpha(&r, 3700.0 + 30.0) < 1.0);
        assert_eq!(frost_alpha(&r, 3700.0 + 61.0), 0.0);
        assert!(r.frozen(150) && !r.frozen(3700));
    }

    #[test]
    fn react_defaults_and_burn_time() {
        let v: Value = serde_json::json!({"burn_rate_cm_s": 155.0, "charred_pct": 0.5, "destroy_when_charred": true, "persistent": true});
        let d = ReactDef::from_json("burnable", Some(&v));
        assert!(d.burns() && d.persistent && d.destroy_when_charred && d.damagable_when_frozen);
        assert!((d.burn_secs(300.0) - 300.0 * 0.5 / 155.0).abs() < 1e-3);
        let cube = ReactDef::from_json("spellcube", Some(&serde_json::json!({"burn_rate_cm_s": 1e-5})));
        assert!(!cube.burns() && !cube.damagable);
    }

    #[test]
    fn patches_fade() {
        assert_eq!(patch_alpha(PatchKind::Frost, 0.0).0, 0.5);
        assert_eq!(patch_alpha(PatchKind::Frost, 5.0).0, 1.0);
        assert!(patch_alpha(PatchKind::Frost, 9.0).0 < 0.5);
        assert_eq!(patch_alpha(PatchKind::Frost, 10.0).0, 0.0);
        assert!(patch_alpha(PatchKind::Scorch, 0.5).1 > 0.0);
    }

    #[test]
    fn throw_and_lift() {
        let r = WorldReact { move_from: Vec3::ZERO, move_to: Vec3::new(6.0, 0.0, 0.0), move_since: 100, move_until: 160, move_arc: 1.0, ..default() };
        assert_eq!(displacement(&r, 50.0).0, Vec3::ZERO);
        let mid = displacement(&r, 130.0).0;
        assert!((mid.x - 3.0).abs() < 1e-4 && (mid.y - 1.0).abs() < 1e-4);
        assert_eq!(displacement(&r, 500.0).0, Vec3::new(6.0, 0.0, 0.0));
        assert!(r.displaced(500));
        let l = WorldReact { lift_since: 100, lift_until: 100 + 600, ..default() };
        assert!(displacement(&l, 400.0).0.y > 1.2);
        assert!(displacement(&l, 800.0).0.y.abs() < 1e-4);
        assert!(l.lifted(200) && !l.lifted(700) && !l.displaced(700));
    }

    #[test]
    fn gone_and_respawn() {
        let r = WorldReact { gone_since: 10, respawn_at: 100, ..default() };
        assert!(!r.gone(5) && r.gone(10) && r.gone(99) && !r.gone(100));
        let p = WorldReact { gone_since: 10, ..default() };
        assert!(p.gone(1_000_000));
    }
}
