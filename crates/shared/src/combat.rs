//! M6 combat rules shared by server (authority) and client (prediction, HUD, VFX)
//! — docs/design/M6-spells-pvp.md. Renderer-free and network-free: the protocol
//! registration lives in [`crate::net`], the server decides every outcome.
//!
//! Time is counted in lightyear ticks (60 Hz, the same numbering on server and
//! client), so replicated deadlines ("stunned until tick N") mean the same thing
//! on both sides.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::movement::{CAPSULE_RADIUS, CHARACTER_HEIGHT, FLOAT_HEIGHT, TICK_HZ};

/// Seconds → ticks (rounded up, at least 1 for positive durations).
pub fn ticks(secs: f32) -> u32 {
    if secs <= 0.0 { 0 } else { ((secs * TICK_HZ as f32).ceil() as u32).max(1) }
}

// ---------------------------------------------------------------------------
// Spells
// ---------------------------------------------------------------------------

/// The M6 duel set (8) plus roadmap item 7's second wave (8 more, HL's next-most-common
/// spells) and one Ancient Magic finisher. The wire value is the discriminant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Reflect)]
#[repr(u8)]
pub enum Spell {
    BasicCast = 1,
    Stupefy = 2,
    Expelliarmus = 3,
    Levioso = 4,
    Accio = 5,
    Depulso = 6,
    Incendio = 7,
    Confringo = 8,
    /// HL `ArrestoMomentum`: a slowing hex (we don't model root-on-fall, just a movement
    /// slow — see [`Effect::Slow`]).
    ArrestoMomentum = 9,
    /// HL `Glacius`: an icy stun (mechanically [`Effect::Stun`], its own colour/VFX).
    Glacius = 10,
    /// HL `Descendo`: slams the target down (a downward [`Effect::Push`]).
    Descendo = 11,
    /// HL `Diffindo`: a fast cutting hit, no CC.
    Diffindo = 12,
    /// Approximates "Bombarda": HL has no spell of that name, so this uses `Expulso`'s
    /// stats (HL's closest large single-target blast) — see docs/design/gear-inventory.md.
    Bombarda = 13,
    /// HL `Flipendo`: a quick knockback.
    Flipendo = 14,
    /// HL `Petrificus` (Petrificus Totalus): a full-body bind, HL's stealth-tree CC.
    Petrificus = 15,
    /// HL `Disillusionment`: a self-cast stealth buff, not an attack — see
    /// [`Delivery::SelfBuff`] and [`Effect::Stealth`].
    Disillusionment = 16,
    /// Ours: the Ancient Magic finisher, gated on [`Vitals::ancient`] reaching
    /// [`ANCIENT_MAX`] instead of mana/cooldown (see `shared::net`'s cast validation note
    /// and `server::combat`). A big stun + damage burst, themed on HL's `FinisherPetrificusTotalus`.
    AncientFinisher = 17,
    /// Combat feel (docs/design/combat-feel.md): HL's Ancient Magic object throw, a heavy
    /// hurled object paid from the meter ([`ANCIENT_THROW_COST`]), unblockable by Protego.
    AncientThrow = 18,
    /// HL `TransformationOverland` (the combat Transformation, a Control/yellow spell): turns a
    /// target no bigger than HL's `SizeLimit` `M` into an object for its duration ([`Effect::Transform`]).
    Transformation = 19,
    /// HL `Crucio` (Unforgivable): the target writhes ([`CombatState::react_spell`]) and is cursed,
    /// taking damage over HL's 20 s `Duration` ([`Effect::Curse`]). Locked unless
    /// [`UNFORGIVABLES_UNLOCKED`].
    Crucio = 20,
    /// HL `Imperius` (Unforgivable): the target fights for the caster for its duration
    /// ([`Effect::Imperius`], [`CombatState::imperio_master`]). Locked unless [`UNFORGIVABLES_UNLOCKED`].
    Imperio = 21,
    /// HL `AvadaKedavra` (Unforgivable): `DamageCharacter` 10,000,000 and `PlayerShieldBreaker` (Protego
    /// can't stop it) — [`Effect::Kill`]. Locked unless [`UNFORGIVABLES_UNLOCKED`].
    AvadaKedavra = 22,
    /// Utility spells HL slots in the spell sets (cast through `shared::utility::UtilityCast`, not as
    /// combat bolts — see [`Spell::utility`]). HL `Lumos` (a toggle).
    Lumos = 23,
    /// HL `Reparo`.
    Reparo = 24,
    /// HL `Wingardium` (Wingardium Leviosa): pick a movable object up and carry it while held.
    WingardiumLeviosa = 25,
    /// HL `Vanishment` (Evanesco).
    Evanesco = 26,
    /// HL `Conjuration`.
    Conjuration = 27,
}

/// Number of spells (the fixed size of [`Cooldowns::spell_ready`]).
pub const SPELL_COUNT: usize = 27;

impl Spell {
    pub const ALL: [Spell; SPELL_COUNT] = [
        Spell::BasicCast,
        Spell::Stupefy,
        Spell::Expelliarmus,
        Spell::Levioso,
        Spell::Accio,
        Spell::Depulso,
        Spell::Incendio,
        Spell::Confringo,
        Spell::ArrestoMomentum,
        Spell::Glacius,
        Spell::Descendo,
        Spell::Diffindo,
        Spell::Bombarda,
        Spell::Flipendo,
        Spell::Petrificus,
        Spell::Disillusionment,
        Spell::AncientFinisher,
        Spell::AncientThrow,
        Spell::Transformation,
        Spell::Crucio,
        Spell::Imperio,
        Spell::AvadaKedavra,
        Spell::Lumos,
        Spell::Reparo,
        Spell::WingardiumLeviosa,
        Spell::Evanesco,
        Spell::Conjuration,
    ];
    /// The original M6 duel set plus the second wave, excluding [`Spell::BasicCast`] (its
    /// own input) and [`Spell::AncientFinisher`] (meter-gated, not a duel-bar pick) — what a
    /// bot picks at random and what the HUD's second row shows. (Transformation, the
    /// Unforgivables and the utility spells are not in it: bots and the duel row stay as before.)
    pub const DUEL_POOL: [Spell; 15] = [
        Spell::Stupefy,
        Spell::Expelliarmus,
        Spell::Levioso,
        Spell::Accio,
        Spell::Depulso,
        Spell::Incendio,
        Spell::Confringo,
        Spell::ArrestoMomentum,
        Spell::Glacius,
        Spell::Descendo,
        Spell::Diffindo,
        Spell::Bombarda,
        Spell::Flipendo,
        Spell::Petrificus,
        Spell::Disillusionment,
    ];

    /// Index into per-spell arrays (cooldowns).
    pub fn index(self) -> usize {
        self as usize - 1
    }

    pub fn from_u8(v: u8) -> Option<Spell> {
        Spell::ALL.into_iter().find(|s| *s as u8 == v)
    }

    pub fn name(self) -> &'static str {
        self.def().name
    }

    /// The spell's effective rules: its [`SPELLS`] row with the `combat.spell.*` properties.
    pub fn def(self) -> &'static SpellDef {
        &crate::spell_props::table()[self.index()]
    }

    /// A utility spell slotted in the spell sets (HL lets you slot Lumos, Reparo, Wingardium
    /// Leviosa, Evanesco and Conjuration): a slot press sends `shared::utility::UtilityCast`
    /// (the world-object authority is `server::utility` / `server::worldfx`), never a combat bolt.
    pub fn utility(self) -> Option<crate::utility::UtilitySpell> {
        use crate::utility::UtilitySpell as U;
        Some(match self {
            Spell::Lumos => U::Lumos,
            Spell::Reparo => U::Reparo,
            Spell::WingardiumLeviosa => U::Wingardium,
            Spell::Evanesco => U::Evanesco,
            Spell::Conjuration => U::Conjuration,
            _ => return None,
        })
    }

    /// One of HL's three Unforgivable Curses.
    pub fn unforgivable(self) -> bool {
        matches!(self, Spell::Crucio | Spell::Imperio | Spell::AvadaKedavra)
    }
}

/// How a spell reaches its target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Delivery {
    /// A replicated projectile: straight line at `speed` m/s, `radius` m fat.
    Projectile { speed: f32, radius: f32 },
    /// Instant cone in front of the caster (no projectile).
    Cone { half_angle_deg: f32 },
    /// Applies its [`Effect`] to the caster at once, no target (Disillusionment).
    SelfBuff,
}

/// Crowd control / physical effect applied on hit (durations in seconds,
/// velocities in m/s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    None,
    /// No movement, no casting.
    Stun { secs: f32 },
    /// No casting.
    Disarm { secs: f32 },
    /// Launched upward, stunned while airborne.
    Lift { up: f32, secs: f32 },
    /// Yanked toward the caster.
    Pull { speed: f32, up: f32, secs: f32 },
    /// Blasted away from the caster (`up` negative: HL `Descendo`'s slam-down).
    Push { speed: f32, up: f32, secs: f32 },
    /// Damage to everyone within `radius` of the impact (falloff to 50 % at the edge).
    Explode { radius: f32 },
    /// Movement speed cut to [`SLOW_FACTOR`] for `secs` (HL `ArrestoMomentum`).
    Slow { secs: f32 },
    /// [`Delivery::SelfBuff`] only: the caster is harder to target for `secs`
    /// (HL `Disillusionment` / the Invisibility potion — see `server::inventory`).
    Stealth { secs: f32 },
    /// HL `TransformationOverland`: turned into an object for `secs` (can't move, cast or strike).
    Transform { secs: f32 },
    /// HL `Crucio`: writhes (can't act) for `writhe` s, then stays cursed for `secs`, taking `dps`
    /// damage per second over the whole curse.
    Curse { dps: f32, secs: f32, writhe: f32 },
    /// HL `Imperius`: fights for the caster for `secs` (a player victim can't cast for that long).
    Imperius { secs: f32 },
    /// HL `AvadaKedavra`: every hit point (a named boss takes [`AVADA_BOSS_DAMAGE`] instead).
    Kill,
}

impl Effect {
    /// The effect's hold (crowd control) length, if it has one.
    pub fn secs(&self) -> Option<f32> {
        match *self {
            Effect::Stun { secs } | Effect::Disarm { secs } | Effect::Lift { secs, .. } | Effect::Pull { secs, .. } | Effect::Push { secs, .. } | Effect::Slow { secs } | Effect::Stealth { secs } | Effect::Transform { secs } | Effect::Imperius { secs } => Some(secs),
            Effect::Curse { secs, .. } => Some(secs),
            Effect::None | Effect::Explode { .. } | Effect::Kill => None,
        }
    }

    /// The same effect with its hold length replaced (per-victim HL durations, [`cc_secs`]).
    pub fn with_secs(self, s: f32) -> Effect {
        match self {
            Effect::Stun { .. } => Effect::Stun { secs: s },
            Effect::Disarm { .. } => Effect::Disarm { secs: s },
            Effect::Lift { up, .. } => Effect::Lift { up, secs: s },
            Effect::Pull { speed, up, .. } => Effect::Pull { speed, up, secs: s },
            Effect::Push { speed, up, .. } => Effect::Push { speed, up, secs: s },
            Effect::Slow { .. } => Effect::Slow { secs: s },
            Effect::Stealth { .. } => Effect::Stealth { secs: s },
            Effect::Transform { .. } => Effect::Transform { secs: s },
            Effect::Imperius { .. } => Effect::Imperius { secs: s },
            Effect::Curse { dps, writhe, .. } => Effect::Curse { dps, secs: s, writhe },
            e => e,
        }
    }
}

/// Who a hit lands on, for HL's per-victim durations (`SpellDefinition.DurationPlayer` /
/// `DurationCharacter` / `DurationCreature`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VictimClass {
    #[default]
    Player,
    /// Humanoid enemies: dark wizards, poachers, goblins, inferi.
    Character,
    /// Beasts, spiders, trolls, guardians.
    Creature,
}

/// HL `SpellDefinition` hold lengths (s) as (player, character, creature); `None` where HL's row
/// has none for that victim (0), in which case the table's own effect length stands (ours).
/// Read from `PhoenixGameData.sqlite` (see docs/design/spell-gameplay.md).
pub fn hl_durations(spell: Spell) -> (Option<f32>, Option<f32>, Option<f32>) {
    let n = |v: f32| (v > 0.0).then_some(v);
    let (p, c, k) = match spell {
        Spell::Levioso => (3.0, 8.0, 3.5),
        Spell::ArrestoMomentum => (3.0, 15.0, 5.0),
        Spell::Glacius => (3.0, 10.0, 5.0),
        Spell::Petrificus => (4.867, 30.0, 5.0),
        // `TransformationOverland`.
        Spell::Transformation => (3.0, 15.0, 20.0),
        Spell::Imperio => (3.0, 20.0, 10.0),
        Spell::Crucio => (20.0, 20.0, 20.0),
        // Accio's pull hold and Descendo's slam: characters / creatures only.
        Spell::Accio => (0.0, 0.5, 2.0),
        Spell::Descendo => (0.0, 2.0, 2.0),
        _ => (0.0, 0.0, 0.0),
    };
    (n(p), n(c), n(k))
}

/// The hold length of `spell` on a `class` victim: HL's `Duration*` when its row has one, else
/// the table's effect length. `combat.hl_victim_durations = false` uses the table (player)
/// length for everyone (the pre-2026-10-15 rule).
pub fn cc_secs(spell: Spell, class: VictimClass, table: f32) -> f32 {
    if !HL_VICTIM_DURATIONS.get() {
        return table;
    }
    let (p, c, k) = hl_durations(spell);
    match class {
        VictimClass::Player => p,
        VictimClass::Character => c,
        VictimClass::Creature => k,
    }
    .unwrap_or(table)
}

/// A creature art key's victim class (clients: HL's per-class hit effects; the server decides
/// gameplay from factions): humanoids (dark wizards, goblins, inferi) are `Character`, the rest
/// `Creature`.
pub fn victim_class_of_kind(kind: &str) -> VictimClass {
    let k = kind.to_ascii_lowercase();
    if k.starts_with("darkwizard") || k.starts_with("dw_") || k == "rookwood" || k.starts_with("goblin") || k.starts_with("inferi") || k.starts_with("poacher") || k.starts_with("ashwinder") {
        VictimClass::Character
    } else {
        VictimClass::Creature
    }
}

/// HL's object size classes (`SpellSizes`), for `SpellDefinition.SizeLimit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SizeClass {
    XXS,
    XS,
    S,
    M,
    L,
    XL,
    XXL,
}

/// A body's HL size class from the client art key (players and humanoids are `M`).
pub fn size_of_kind(kind: Option<&str>, large: bool) -> SizeClass {
    match kind {
        None => SizeClass::M,
        Some("troll" | "acromantula" | "tombprotector_boss") => SizeClass::XL,
        Some("dugbog" | "tombprotector_minion") => SizeClass::L,
        Some("spider") if large => SizeClass::L,
        Some(_) => SizeClass::M,
    }
}

/// HL `SpellDefinition.SizeLimit`: the largest body the spell affects (`XXL` = every body).
pub fn size_limit(spell: Spell) -> SizeClass {
    match spell {
        // `TransformationOverland` `SizeLimit` `M`.
        Spell::Transformation => SizeClass::M,
        _ => SizeClass::XXL,
    }
}

/// One spell's rules (server-authoritative; clients use them for prediction/HUD).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpellDef {
    pub spell: Spell,
    pub name: &'static str,
    pub delivery: Delivery,
    pub damage: f32,
    pub mana: f32,
    pub cooldown: f32,
    /// Metres.
    pub range: f32,
    pub effect: Effect,
    /// Protego stops it.
    pub blockable: bool,
    /// Breaks an active Protego instead of being stopped by it.
    pub breaks_protego: bool,
}

/// Combat feel (docs/design/combat-feel.md): cooldowns are HL's own
/// `SpellDefinition.CooldownTime` (Accio 8, Arresto 15, Confringo 10, Depulso 10, Descendo 10,
/// Diffindo 15, Expelliarmus 10, Expulso 15, Flipendo 5, Glacius 10, Incendio 8, Levioso 8,
/// Petrificus 10) and crowd-control lengths HL's `DurationPlayer` where it sets one (Glacius 3,
/// Levioso 3, Arresto 3, Petrificus 4.867 s). Basic Cast's 0.4 s is HL's light-combo cadence
/// (`FireWand` at 0.2-0.27 s + the 5-frame `noLightWandCastAllowed` clear). Ours: mana, the
/// damage scale, Stupefy's 6 s (HL's Stupefy is Protego's counter with no cooldown, see
/// [`CombatState::counter_until`]) and Disillusionment's 12 s (HL: a toggle).
///
/// The duel table (see the `SPELLS` notes in docs/design/M6-spells-pvp.md "As built" and
/// docs/design/gear-inventory.md for the second wave). Damage/mana/cooldown for the second
/// wave are read from HL's own `SpellDefinition` (range cm→m, `DamageCharacter` × the M4b
/// `HL_SCALE` 0.5), then hand-tuned the same way M6's eight were.
///
/// Spell feel G1 (owner 2026-10-18): bolt speeds are HL's `SpellDefinition.ProjectileSpeed`
/// (uu/s ÷ 100): Basic Cast (`StupefyLight`) and Stupefy 12000 → 120 m/s, the other duel spells
/// 8000 → 80 m/s, Diffindo 4000 → 40 m/s (`ProjectileGravity` 0 everywhere). They fly straight
/// along the cast direction (owner 2026-10-20: no homing for any caster in multiplayer; lock-on
/// still aims the cast at the target); `OPENHL_SPELL_HOMING=1` puts HL's homing back
/// ([`homing_accel`], [`BoltPath`]). `OPENHL_SPELL_SPEED_HL=0` puts back the pre-2026-10-18
/// ~0.5x speeds ([`legacy_speed`]). Mana (spell feel G2) is dormant: HL has none, see
/// [`MANA_COSTS`].
pub static SPELLS: [SpellDef; SPELL_COUNT] = [
    SpellDef {
        spell: Spell::BasicCast,
        name: "Basic Cast",
        delivery: Delivery::Projectile { speed: 120.0, radius: 0.15 },
        damage: 10.0,
        mana: 0.0,
        cooldown: 0.4,
        range: 40.0,
        effect: Effect::None,
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Stupefy,
        name: "Stupefy",
        delivery: Delivery::Projectile { speed: 120.0, radius: 0.2 },
        damage: 15.0,
        mana: 20.0,
        cooldown: 6.0,
        range: 35.0,
        effect: Effect::Stun { secs: 2.0 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Expelliarmus,
        name: "Expelliarmus",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.2 },
        damage: 10.0,
        mana: 15.0,
        cooldown: 10.0,
        range: 35.0,
        effect: Effect::Disarm { secs: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Levioso,
        name: "Levioso",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.25 },
        damage: 5.0,
        mana: 15.0,
        cooldown: 8.0,
        range: 30.0,
        effect: Effect::Lift { up: 6.0, secs: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Accio,
        name: "Accio",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.25 },
        damage: 5.0,
        mana: 15.0,
        cooldown: 8.0,
        range: 30.0,
        effect: Effect::Pull { speed: 9.0, up: 3.0, secs: 0.8 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Depulso,
        name: "Depulso",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.3 },
        damage: 10.0,
        mana: 15.0,
        cooldown: 10.0,
        range: 30.0,
        // HL `BP_DepulsoSpell`: 25000 + 700 x mass (50) uu impulse = 12 m/s at a 6 deg launch.
        effect: Effect::Push { speed: 12.0, up: 1.3, secs: 0.8 },
        blockable: true,
        breaks_protego: true,
    },
    SpellDef {
        spell: Spell::Incendio,
        name: "Incendio",
        delivery: Delivery::Cone { half_angle_deg: 35.0 },
        damage: 25.0,
        mana: 20.0,
        cooldown: 8.0,
        range: 7.0,
        effect: Effect::None,
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Confringo,
        name: "Confringo",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.25 },
        damage: 30.0,
        mana: 25.0,
        cooldown: 10.0,
        range: 40.0,
        effect: Effect::Explode { radius: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::ArrestoMomentum,
        name: "Arresto Momentum",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.2 },
        damage: 0.0,
        mana: 15.0,
        cooldown: 15.0,
        range: 30.0,
        effect: Effect::Slow { secs: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Glacius,
        name: "Glacius",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.2 },
        damage: 5.0,
        mana: 18.0,
        cooldown: 10.0,
        range: 30.0,
        effect: Effect::Stun { secs: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Descendo,
        name: "Descendo",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.25 },
        damage: 6.0,
        mana: 14.0,
        cooldown: 10.0,
        range: 30.0,
        effect: Effect::Push { speed: 2.0, up: -6.0, secs: 0.5 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Diffindo,
        name: "Diffindo",
        delivery: Delivery::Projectile { speed: 40.0, radius: 0.12 },
        damage: 22.0,
        mana: 16.0,
        cooldown: 15.0,
        range: 30.0,
        effect: Effect::None,
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Bombarda,
        name: "Bombarda",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.3 },
        damage: 17.0,
        mana: 20.0,
        cooldown: 15.0,
        range: 30.0,
        effect: Effect::Explode { radius: 2.5 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Flipendo,
        name: "Flipendo",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.2 },
        damage: 6.0,
        mana: 10.0,
        cooldown: 5.0,
        range: 30.0,
        effect: Effect::Push { speed: 8.0, up: 1.5, secs: 0.5 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Petrificus,
        name: "Petrificus Totalus",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.18 },
        damage: 0.0,
        mana: 22.0,
        cooldown: 10.0,
        range: 30.0,
        effect: Effect::Stun { secs: 4.867 },
        blockable: true,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::Disillusionment,
        name: "Disillusionment",
        delivery: Delivery::SelfBuff,
        damage: 0.0,
        mana: 25.0,
        cooldown: 12.0,
        range: 0.0,
        effect: Effect::Stealth { secs: 6.0 },
        blockable: false,
        breaks_protego: false,
    },
    SpellDef {
        spell: Spell::AncientFinisher,
        name: "Ancient Magic",
        delivery: Delivery::Cone { half_angle_deg: 50.0 },
        damage: 40.0,
        // Paid from the Ancient Magic meter (`Vitals::ancient`), not mana — see
        // `server::combat::receive_casts`.
        mana: 0.0,
        cooldown: 1.0,
        range: 9.0,
        effect: Effect::Stun { secs: 2.0 },
        blockable: false,
        breaks_protego: true,
    },
    SpellDef {
        spell: Spell::AncientThrow,
        name: "Ancient Magic Throw",
        delivery: Delivery::Projectile { speed: 28.0, radius: 0.5 },
        damage: 30.0,
        // Paid from the Ancient Magic meter (`ANCIENT_THROW_COST`), not mana.
        mana: 0.0,
        cooldown: 2.0,
        range: 30.0,
        effect: Effect::Push { speed: 9.0, up: 3.0, secs: 0.7 },
        blockable: false,
        breaks_protego: true,
    },
    // HL `TransformationOverland`: CooldownTime 20, ProjectileSpeed 8000 (the table's 45 m/s),
    // DurationPlayer 3 (characters 15, creatures 20: `hl_durations`), SizeLimit M. Mana ours.
    SpellDef {
        spell: Spell::Transformation,
        name: "Transformation",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.22 },
        damage: 0.0,
        mana: 20.0,
        cooldown: 20.0,
        range: 30.0,
        effect: Effect::Transform { secs: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    // HL `Crucio`: CooldownTime 20, DamageCharacter 4 (2 of ours, per second of the curse), Duration
    // 20 everywhere. The writhe (3 s) is ours: HL plays `Hu_Rct_Ragdoll_Writhe_Loop` until
    // `DW_Cmbt_Rct_Crucio_End`. Mana ours.
    SpellDef {
        spell: Spell::Crucio,
        name: "Crucio",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.22 },
        damage: 0.0,
        mana: 30.0,
        cooldown: 20.0,
        range: 30.0,
        effect: Effect::Curse { dps: 2.0, secs: 20.0, writhe: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    // HL `Imperius`: CooldownTime 30, Duration 20 / characters 20 / creatures 10 / player 3. Mana ours.
    SpellDef {
        spell: Spell::Imperio,
        name: "Imperio",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.22 },
        damage: 0.0,
        mana: 30.0,
        cooldown: 30.0,
        range: 30.0,
        effect: Effect::Imperius { secs: 3.0 },
        blockable: true,
        breaks_protego: false,
    },
    // HL `AvadaKedavra`: CooldownTime 90, DamageCharacter 10,000,000, PlayerShieldBreaker (no
    // Protego stops it). Mana ours.
    SpellDef {
        spell: Spell::AvadaKedavra,
        name: "Avada Kedavra",
        delivery: Delivery::Projectile { speed: 80.0, radius: 0.22 },
        damage: 0.0,
        mana: 40.0,
        cooldown: 90.0,
        range: 30.0,
        effect: Effect::Kill,
        blockable: false,
        breaks_protego: true,
    },
    // Utility spells (cast through `UtilityCast`; `Delivery::SelfBuff` keeps them out of every
    // projectile / cone path). HL `CooldownTime` (Evanesco / Conjuration have 0: our 0.5 s floor)
    // and `Range` (cm → m).
    SpellDef { spell: Spell::Lumos, name: "Lumos", delivery: Delivery::SelfBuff, damage: 0.0, mana: 0.0, cooldown: 0.5, range: 0.0, effect: Effect::None, blockable: false, breaks_protego: false },
    SpellDef { spell: Spell::Reparo, name: "Reparo", delivery: Delivery::SelfBuff, damage: 0.0, mana: 0.0, cooldown: 0.5, range: 30.0, effect: Effect::None, blockable: false, breaks_protego: false },
    SpellDef { spell: Spell::WingardiumLeviosa, name: "Wingardium Leviosa", delivery: Delivery::SelfBuff, damage: 0.0, mana: 0.0, cooldown: 0.5, range: 10.0, effect: Effect::None, blockable: false, breaks_protego: false },
    SpellDef { spell: Spell::Evanesco, name: "Evanesco", delivery: Delivery::SelfBuff, damage: 0.0, mana: 0.0, cooldown: 0.5, range: 50.0, effect: Effect::None, blockable: false, breaks_protego: false },
    SpellDef { spell: Spell::Conjuration, name: "Conjuration", delivery: Delivery::SelfBuff, damage: 0.0, mana: 0.0, cooldown: 0.5, range: 10.0, effect: Effect::None, blockable: false, breaks_protego: false },
];

// ---------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------

// ---- Combat tunables (`combat.*`; docs/properties/combat.md). Read with `.get()`. ----
/// The combat rules as registry properties (docs/design/plugins.md §12). Defaults are the shipped
/// values; `server.toml`, plugins or `/prop` override them. `predicted` ones are boot-locked.
pub mod tuning {
    #[allow(unused_imports)]
    use super::*;
    crate::tunables! {
        prefix = "combat";
        /// Mana per second.
        #[prop(unit = "mana/s", min = 0.0, max = 1000.0)]
        pub static MANA_REGEN: f32 = 8.0;
        /// Health per second, after [`HEALTH_REGEN_DELAY`] without damage.
        #[prop(unit = "hp/s", min = 0.0, max = 1000.0)]
        pub static HEALTH_REGEN: f32 = 3.0;
        /// Health regeneration starts this long after the last damage taken.
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static HEALTH_REGEN_DELAY: f32 = 6.0;
        /// Protego drains this much mana per second while held; a blocked spell costs its damage / 2.
        #[prop(unit = "mana/s", min = 0.0, max = 1000.0)]
        pub static PROTEGO_DRAIN: f32 = 6.0;
        /// Protego stops spells arriving within this angle of the facing direction.
        #[prop(unit = "deg", min = 0.0, max = 180.0)]
        pub static PROTEGO_HALF_ANGLE_DEG: f32 = 80.0;
        /// HL `ABL_DodgeRoll`: `BeginInvincible` at 0.0001 s, `EndInvincible` at 0.744 s.
        #[prop(unit = "s", min = 0.0, max = 5.0)]
        pub static DODGE_IFRAME_SECS: f32 = 0.744;
        /// HL `ABL_DodgeRoll`: `noDodging` clears 22 frames (30 fps) into the roll.
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static DODGE_COOLDOWN: f32 = 0.733;
        /// Ours (PvP): a dodge started within this long of the previous one gets half the i-frames,
        /// a third in a row none (HL's chainable roll would otherwise be permanent invulnerability).
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static DODGE_CHAIN_SECS: f32 = 1.6;
        /// HL `BP_ProtegoSpell.LevelDataArray[0].PerfectTime`: a hit landing within this long of the
        /// shield going up is a perfect Protego (no mana cost, the bolt bounces back at its caster,
        /// HL `PerfectBounceBackPercent` 100, and the Stupefy counter opens).
        #[prop(unit = "s", min = 0.0, max = 2.0)]
        pub static PROTEGO_PERFECT_SECS: f32 = 0.1;
        /// HL `BP_ProtegoSpell.DeflectedMaxCharacterDamage` (30 HL damage = 15 of ours at the M4b
        /// 0.5 scale): a reflected bolt's damage cap.
        #[prop(unit = "hp", min = 0.0, max = 10000.0)]
        pub static REFLECT_MAX_DAMAGE: f32 = 15.0;
        /// Ours: after any block the Stupefy counter (HL `ABL_WandCast_ProtegoRetaliation`) stays
        /// available this long, as well as while Protego is held.
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static COUNTER_WINDOW_SECS: f32 = 1.0;
        /// The Basic Cast finisher (4th in a chain) deals this many times the bolt's damage.
        #[prop(unit = "x", min = 0.0, max = 100.0, scope = Replicated)]
        pub static FINISHER_DAMAGE_MUL: f32 = 2.0;
        /// Ours (talent-free baseline, docs/design/combat-feel.md "Combos"): a Force or Damage spell on
        /// a target held by a Control spell deals this much more.
        #[prop(unit = "x", min = 0.0, max = 100.0)]
        pub static COMBO_DAMAGE_MUL: f32 = 1.5;
        /// Force spells deal little HL damage; landing one as a combo adds this flat damage.
        #[prop(unit = "hp", min = 0.0, max = 10000.0)]
        pub static COMBO_FORCE_FLAT: f32 = 8.0;
        /// HL `SpellDefinition` row `StealthTakedown`: range 550 cm, cooldown 1.25 s.
        #[prop(unit = "m", min = 0.0, max = 100.0)]
        pub static TAKEDOWN_RANGE: f32 = 5.5;
        /// Cooldown of a stealth takedown (HL `StealthTakedown`).
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static TAKEDOWN_COOLDOWN: f32 = 1.25;
        /// Global cooldown between any two casts.
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static GLOBAL_COOLDOWN: f32 = 0.3;
        /// Longest rewind for lag-compensated hits (a shooter's view delay beyond this is not honoured).
        #[prop(unit = "s", min = 0.0, max = 1.0)]
        pub static MAX_REWIND_SECS: f32 = 0.25;
        /// Casts are not accepted faster than this (anti-spam, per player, per second).
        #[prop(unit = "1/s", min = 1.0, max = 120.0)]
        pub static MAX_CASTS_PER_SEC: u32 = 6;
        /// [`CombatState::slow_until`]'s speed multiplier (HL `ArrestoMomentum`).
        #[prop(min = 0.0, max = 1.0, scope = Predicted, reload = Restart)]
        pub static SLOW_FACTOR: f32 = 0.35;
        /// A broken shield staggers its owner this long.
        #[prop(unit = "s", min = 0.0, max = 30.0)]
        pub static SHIELD_BREAK_STUN_SECS: f32 = 1.2;
        /// Levioso's hover (combat feel: a levitated body hangs in the air for the combo window
        /// instead of dropping straight back): the vertical speed it may fall at while lifted.
        #[prop(unit = "m/s", min = -100.0, max = 0.0, scope = Predicted, reload = Restart)]
        pub static LIFT_HOVER_FALL: f32 = -0.35;
        /// HL `ArrestoMomentum` (G03): the share of the target's velocity it keeps when the hex lands. A
        /// knocked-back or falling body stops where it is (then hangs, [`CombatState::arrested`]); a
        /// walking one is cut to [`SLOW_FACTOR`] by the input gate as before.
        #[prop(min = 0.0, max = 1.0)]
        pub static ARRESTO_KEEP: f32 = 0.1;
        /// A player's base health (Combat Level 1); `school::health_for` raises it with the level.
        #[prop(min = 1.0, max = 100000.0, scope = Replicated)]
        pub static MAX_HEALTH: f32 = 100.0;
        /// A player's mana pool.
        #[prop(min = 1.0, max = 100000.0, scope = Replicated)]
        pub static MAX_MANA: f32 = 100.0;
        /// Knocked-out time before the infirmary respawn.
        #[prop(unit = "s", min = 0.0, max = 600.0, scope = Replicated)]
        pub static KO_SECS: f32 = 5.0;
        /// Flat potion buff (Edurus-equivalent defence / Maxima-equivalent offence), percent, stacked
        /// with gear's `GearPower` the same way.
        #[prop(unit = "%", min = 0.0, max = 100.0)]
        pub static POTION_BUFF_PCT: f32 = 20.0;
        // ---- Spell gameplay (docs/design/spell-gameplay.md, 2026-10-15) ----
        /// The three Unforgivable Curses (Crucio, Imperio, Avada Kedavra) can be cast and slotted by
        /// players. Off (the default, and this project's own servers' policy): refused like a cut
        /// spell, never slotted, never taught. On: castable by every player without learning (HL never
        /// teaches them in class). Enemy AI casts are not affected.
        #[prop(scope = Replicated)]
        pub static UNFORGIVABLES_UNLOCKED: bool = false;
        /// Crowd-control lengths follow HL's per-victim `SpellDefinition` columns (`DurationPlayer` on
        /// players, `DurationCharacter` on humanoid enemies, `DurationCreature` on beasts). Off: every
        /// victim gets the player length (the pre-2026-10-15 rule).
        #[prop()]
        pub static HL_VICTIM_DURATIONS: bool = true;
        /// Avada Kedavra on a named boss (`EnemyShieldTypes` boss shields) deals this instead of every
        /// hit point (HL's bosses survive it). Ours.
        #[prop(unit = "hp", min = 0.0, max = 100000.0)]
        pub static AVADA_BOSS_DAMAGE: f32 = 125.0;
        /// Levioso floats its target (HL `Hu_Rct_Levitate_Start` → `_Loop`): the body rises to
        /// [`LEVIOSO_HEIGHT`] over [`LEVIOSO_RISE_SECS`] and hangs there, bobbing, for the hold. Off:
        /// the old launch (`Effect::Lift.up`) with the [`LIFT_HOVER_FALL`] cap.
        #[prop(scope = Predicted, reload = Restart)]
        pub static LEVIOSO_FLOAT: bool = true;
        /// How high a levitated body's capsule floats above where it was hit (m). Ours: HL's height
        /// is native code (`ABL_Levitated_Start` launch curve); `Hu_Rct_Levitate_Start`'s own root
        /// rises another 0.39 m on top, so the body shows ~1.4 m up.
        #[prop(unit = "m", min = 0.0, max = 10.0, scope = Predicted, reload = Restart)]
        pub static LEVIOSO_HEIGHT: f32 = 1.0;
        /// How long the rise to [`LEVIOSO_HEIGHT`] takes (s): HL `ABL_Levitated_Start`'s `Apex`
        /// notify at 0.83 s.
        #[prop(unit = "s", min = 0.05, max = 5.0, scope = Predicted, reload = Restart)]
        pub static LEVIOSO_RISE_SECS: f32 = 0.83;
        /// Juggling: a levitated body stays up for HL's whole Levioso hold (`DurationCharacter` 8 s
        /// on humanoids) while Basic Casts and Damage spells land on it; only a Force spell or
        /// Expelliarmus ends the float (HL `TerminatePreviousEffects`). This adds that many seconds
        /// per landed hit on top (s; 0 = HL, no extension).
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static JUGGLE_EXTEND_SECS: f32 = 0.0;
        /// A juggled body comes down at the latest this long after the Levioso hit (s).
        #[prop(unit = "s", min = 0.0, max = 60.0)]
        pub static JUGGLE_MAX_SECS: f32 = 10.0;
        /// Height a juggling hit adds (m), up to twice [`LEVIOSO_HEIGHT`] (0 = HL).
        #[prop(unit = "m", min = 0.0, max = 3.0)]
        pub static JUGGLE_BUMP_M: f32 = 0.0;
        /// Accio pulls its target all the way to this far in front of the caster (m; HL
        /// `BP_AccioSpell.EndThreshold` 200 cm) instead of a fixed hop (0 = the old fixed-speed hop).
        #[prop(unit = "m", min = 0.0, max = 20.0)]
        pub static ACCIO_STOP_M: f32 = 2.0;
        /// After an Accio pull a Basic Cast (HL's close-range follow-up) or an enemy's melee strike on
        /// the pulled body within this long is a combo (s; 0 = none).
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static ACCIO_FOLLOWUP_SECS: f32 = 1.5;
        /// Burning (HL Incendio / Confringo `DurationCharacter` / `DurationCreature` 5 s; players
        /// don't burn, `DurationPlayer` 0): damage per second (0 = no burning). Ours.
        #[prop(unit = "hp/s", min = 0.0, max = 1000.0)]
        pub static BURN_DPS: f32 = 3.0;
        /// While a body is levitated, pulled or knocked back its character controller's motor is off,
        /// so the spell's motion isn't braked by the walk / float spring. Off: the motor stays on
        /// (the pre-2026-10-15 rule).
        #[prop(scope = Predicted, reload = Restart)]
        pub static SPELL_MOTION_OWNS_BODY: bool = true;
        /// HL's spell-wheel colours for shields and combos: Expelliarmus is a Damage (red) spell and
        /// Transformation a Control (yellow) one. Off: Expelliarmus counts as Essential (before).
        #[prop()]
        pub static HL_CATEGORIES: bool = true;
        /// HL `BP_ArrestoMomentumSpell.CharacterTimeDilation` 0.02: an arrested body all but stops
        /// in time for the hold (can't act; ours: modelled as a stun on top of the slow). Off: only
        /// the [`SLOW_FACTOR`] movement slow (before).
        #[prop()]
        pub static ARRESTO_FREEZES: bool = true;
        /// A body flying from a Force spell may move this fast (HL `BP_AccioSpell.MaxVelocity`
        /// 2500 cm/s; Descendo's 3000 is above the fall cap) instead of the 12 m/s ground cap.
        #[prop(unit = "m/s", min = 1.0, max = 60.0, scope = Predicted, reload = Restart)]
        pub static KNOCK_MAX_SPEED: f32 = 25.0;
        /// HL `BP_DescendoSpell.UpwardVelocity` 1000 cm/s: a grounded target is first thrown up at
        /// this speed, then slammed down (Descendo's table `up`) after [`DESCENDO_POP_SECS`].
        #[prop(unit = "m/s", min = 0.0, max = 20.0, scope = Predicted, reload = Restart)]
        pub static DESCENDO_POP_SPEED: f32 = 10.0;
        /// How long Descendo's pop-up lasts before the slam (ours: HL's `ApplyForceDelay` 0.01 s is a
        /// ragdoll physics step; the visible pop is its body flying up). 0 = no pop: a grounded
        /// target is slammed where it stands (before 2026-10-15).
        #[prop(unit = "s", min = 0.0, max = 1.0, scope = Predicted, reload = Restart)]
        pub static DESCENDO_POP_SECS: f32 = 0.2;
        /// Friendly NPCs (the school population) stop spell bolts and flinch (HL
        /// `Hu_Rct_SpellFlinch_Stand_*`), taking no damage and no crowd control. Off: bolts pass
        /// through them (before).
        #[prop()]
        pub static NPC_SPELL_REACTIONS: bool = true;
        // ---- Spell feel (docs/design/combat-feel.md, 2026-10-18) ----
        /// Spells cost mana (and Protego drains it while held, a block costs half the blocked
        /// damage). Off (the default, HL: spells are gated by `CooldownTime` only, Protego is free):
        /// mana stays full and dormant. `OPENHL_SPELL_MANA=1` turns it back on at boot.
        #[prop(scope = Replicated)]
        pub static MANA_COSTS: bool = std::env::var("OPENHL_SPELL_MANA").is_ok_and(|v| v == "1");
        /// Bolts home on the caster's lock / auto-target (HL `SubsonicSpellMovementComponent`:
        /// `HomingAccelerationMagnitude` 40000 uu/s², Accio 100000), server-authoritative and
        /// predicted. Off (the default, owner 2026-10-20: homing is "too easy mode" for
        /// multiplayer, for players and enemies alike): every bolt flies straight along its cast
        /// direction, which lock-on / auto-target still aim at the target when the spell is cast.
        /// `OPENHL_SPELL_HOMING=1` turns HL's homing back on at boot (2026-10-18 to 10-20 default).
        #[prop(scope = Predicted, reload = Restart)]
        pub static BOLT_HOMING: bool = std::env::var("OPENHL_SPELL_HOMING").is_ok_and(|v| v.trim() == "1");
        /// A homing bolt steers only while its target is within this distance (m; HL max homing
        /// distance 4000 cm).
        #[prop(unit = "m", min = 0.0, max = 500.0, scope = Predicted, reload = Restart)]
        pub static HOMING_RANGE_M: f32 = 40.0;
        // ---- PvP / PvE gameplay (combat agent, 2026-10-30; docs/design/combat-feel.md §10) ----
        /// Opt-in consent mode for PvP (a server admin's choice; off by default: PvP is unrestricted, the
        /// owner's 2026-10-06 rule). On: a player's spells, blasts and cones hurt another player in the
        /// Overland world only when both have opened duelling ([`CombatState::duel`], the Duelling key); a
        /// closed player is no target at all (bolts pass through). Dungeons stay Contested either way. Off,
        /// the Duelling key and its notification do nothing. `OPENHL_PVP_CONSENT=1` turns it on at boot.
        #[prop(scope = Replicated)]
        pub static PVP_CONSENT: bool = std::env::var("OPENHL_PVP_CONSENT").is_ok_and(|v| v.trim() == "1");
        /// Closing duelling takes effect this long after the last PvP hit dealt or taken (s; opening is
        /// immediate), so the flag can't be dropped to escape a fight. Ours.
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static PVP_FLAG_OFF_SECS: f32 = 10.0;
        /// Enemy spells deal their own HL attack damage (`EnemyAttackData.DamageLevel` → `EnemyDamageLevels`
        /// × 0.5, with group scaling) instead of the player spell table's. Off: the player table (before
        /// 2026-10-30). `OPENHL_ENEMY_SPELL_DAMAGE=0` turns it off at boot.
        #[prop()]
        pub static ENEMY_SPELL_HL_DAMAGE: bool = !std::env::var("OPENHL_ENEMY_SPELL_DAMAGE").is_ok_and(|v| v.trim() == "0");
        /// Latency fairness for enemy melee: a strike on a player lands that player's view delay (how far
        /// behind the server it draws others, from its casts, ≤ [`MAX_REWIND_SECS`]) after its hit frame,
        /// so a dodge or Protego timed on the swing they see counts. Off: judged at the hit frame (before).
        /// `OPENHL_MELEE_FAIR=0` turns it off at boot.
        #[prop()]
        pub static MELEE_VIEW_DELAY: bool = !std::env::var("OPENHL_MELEE_FAIR").is_ok_and(|v| v.trim() == "0");
        /// A Protego that blocks an enemy's melee strike opens the Stupefy counter, and one raised within
        /// [`PROTEGO_PERFECT_SECS`] of the strike (HL's perfect Protego) staggers the attacker this long
        /// (s; 0 = no stagger). Ours (HL's retaliation is an ability, not data). `OPENHL_MELEE_PARRY=0`:
        /// a blocked strike does neither (before 2026-10-30).
        #[prop(unit = "s", min = 0.0, max = 10.0)]
        pub static MELEE_PARRY_STAGGER_SECS: f32 = if_env_off("OPENHL_MELEE_PARRY", 1.2);
    }
}
pub use tuning::{MANA_COSTS, BOLT_HOMING, HOMING_RANGE_M};
pub use tuning::{PVP_CONSENT, PVP_FLAG_OFF_SECS, ENEMY_SPELL_HL_DAMAGE, MELEE_VIEW_DELAY, MELEE_PARRY_STAGGER_SECS};

/// `default`, or 0 when the env escape `var` is `0` (for numeric switches whose 0 means off).
fn if_env_off(var: &str, default: f32) -> f32 {
    if std::env::var(var).is_ok_and(|v| v.trim() == "0") { 0.0 } else { default }
}

/// PvP consent ([`PVP_CONSENT`]): may a player in state `a` hurt a player in state `b`? `contested`:
/// the fight is in a dungeon (Contested: always). Creature hits never ask.
pub fn pvp_allowed(a: &CombatState, b: &CombatState, contested: bool) -> bool {
    contested || !PVP_CONSENT.get() || (a.duel && b.duel)
}

/// Client → server: open or close duelling (PvP consent, protocol 0032). Opening is immediate; closing
/// waits [`PVP_FLAG_OFF_SECS`] after the last PvP hit. The answer is the replicated [`CombatState::duel`].
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetDuelFlag {
    pub open: bool,
}
pub use tuning::{UNFORGIVABLES_UNLOCKED, HL_VICTIM_DURATIONS, AVADA_BOSS_DAMAGE, LEVIOSO_FLOAT, LEVIOSO_HEIGHT, LEVIOSO_RISE_SECS, JUGGLE_EXTEND_SECS, JUGGLE_MAX_SECS, JUGGLE_BUMP_M, ACCIO_STOP_M, ACCIO_FOLLOWUP_SECS, BURN_DPS, SPELL_MOTION_OWNS_BODY, HL_CATEGORIES, ARRESTO_FREEZES, KNOCK_MAX_SPEED, NPC_SPELL_REACTIONS, DESCENDO_POP_SPEED, DESCENDO_POP_SECS};
pub use tuning::{MANA_REGEN, HEALTH_REGEN, HEALTH_REGEN_DELAY, PROTEGO_DRAIN, PROTEGO_HALF_ANGLE_DEG, DODGE_IFRAME_SECS, DODGE_COOLDOWN, DODGE_CHAIN_SECS, PROTEGO_PERFECT_SECS, REFLECT_MAX_DAMAGE, COUNTER_WINDOW_SECS, FINISHER_DAMAGE_MUL, COMBO_DAMAGE_MUL, COMBO_FORCE_FLAT, TAKEDOWN_RANGE, TAKEDOWN_COOLDOWN, GLOBAL_COOLDOWN, MAX_REWIND_SECS, MAX_CASTS_PER_SEC, SLOW_FACTOR, SHIELD_BREAK_STUN_SECS, LIFT_HOVER_FALL, ARRESTO_KEEP, MAX_HEALTH, MAX_MANA, KO_SECS, POTION_BUFF_PCT};

/// The hospital wing's fast-travel point (HL `FT_HW_HospitalWing`, UE (357217, -449002, -77697) cm),
/// in our space: where knocked-out players wake up (the server's respawn point; the client
/// prefetches its surroundings while it is knocked out, docs/design/transitions.md §6f).
pub const INFIRMARY_FEET: Vec3 = Vec3::new(27.87, 53.03, -57.56);
/// Dodge roll ([`crate::movement::DODGE_DIST`] over `DODGE_SECS`): invulnerability window and cooldown.
pub use crate::movement::{DODGE_DIST, DODGE_SECS};
/// HL light combo (`ABL_WandCast_LightCombo1..3` then `LightFinisher`): `ResetAtFrame` 30 / 30 /
/// 36 frames after `FireWand`, i.e. how long the chain waits for the next Basic Cast per step.
pub const COMBO_RESET_SECS: [f32; 3] = [1.0, 1.0, 1.2];
/// The 4th Basic Cast in a chain is the finisher (HL `StupefyLightHeavy` 10 vs `StupefyLight`
/// 5 damage = x2) with a small knockdown.
pub const COMBO_FINISHER_STEP: u8 = 3;
pub const FINISHER_EFFECT: Effect = Effect::Push { speed: 5.0, up: 2.0, secs: 0.5 };
/// Wand tip relative to the body origin (right hand, raised), in the body's frame (-Z forward).
pub const WAND_OFFSET: Vec3 = Vec3::new(0.25, 0.45, -0.45);

// ---------------------------------------------------------------------------
// Replicated state
// ---------------------------------------------------------------------------

/// Health and mana (replicated to everyone: overhead bars).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Vitals {
    pub hp: f32,
    pub mana: f32,
    /// Ancient Magic meter, 0..=[`ANCIENT_MAX`]: gained from dealing and taking hits,
    /// spent in full by [`Spell::AncientFinisher`] (roadmap item 7). Creatures never gain
    /// it (they don't cast the finisher).
    pub ancient: f32,
}

impl Default for Vitals {
    fn default() -> Self {
        Self { hp: MAX_HEALTH.get(), mana: MAX_MANA.get(), ancient: 0.0 }
    }
}

/// The Ancient Magic meter's cap — full meter is what [`Spell::AncientFinisher`] requires.
pub const ANCIENT_MAX: f32 = 100.0;
/// Meter gained per hit dealt / taken (players only; see `server::combat`).
/// Combat feel: the meter is HL's five sections; a finisher spends one ([`ANCIENT_SECTION`],
/// HL: one charge per finisher), a throw half of one (ours). Gains are ours, sized so a section
/// takes ~6-8 exchanges.
pub const ANCIENT_GAIN_DEALT: f32 = 3.0;
pub const ANCIENT_GAIN_TAKEN: f32 = 3.5;
pub const ANCIENT_SECTION: f32 = ANCIENT_MAX / 5.0;
pub const ANCIENT_THROW_COST: f32 = ANCIENT_SECTION * 0.5;

/// Spell feel G2: the mana a cast of `spell` costs now (0 unless [`MANA_COSTS`] is on: HL has no
/// mana, only cooldowns). Every mana gate (server validation, client prediction, HUD) reads this.
pub fn mana_cost(spell: Spell) -> f32 {
    if MANA_COSTS.get() { spell.def().mana } else { 0.0 }
}

/// HL's Disillusionment is a toggle: casting it while it is on drops it (free, no cooldown), on the
/// server and in the caster's prediction. `OPENHL_DISILLUSION_TOGGLE=0`: a recast waits for the
/// cooldown and restarts the buff, as before 2026-10-28.
pub fn disillusion_toggle() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_DISILLUSION_TOGGLE").is_ok_and(|v| v.trim() == "0"))
}

/// Spell feel G1: bolt speeds are HL's `ProjectileSpeed` unless `OPENHL_SPELL_SPEED_HL=0` (read once).
pub fn hl_bolt_speeds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_SPELL_SPEED_HL").map_or(true, |v| v != "0"))
}

/// The pre-2026-10-18 bolt speeds (m/s; the M6 table's ~0.5x HL scale), for `OPENHL_SPELL_SPEED_HL=0`.
pub fn legacy_speed(spell: Spell) -> Option<f32> {
    use Spell::*;
    Some(match spell {
        BasicCast => 60.0,
        Stupefy | Accio | Depulso | ArrestoMomentum | Glacius | Descendo | Bombarda | Flipendo | Petrificus | Transformation | Crucio | Imperio | AvadaKedavra => 45.0,
        Expelliarmus => 50.0,
        Levioso => 40.0,
        Confringo => 35.0,
        Diffindo => 22.0,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Homing (spell feel G1 + G7)
// ---------------------------------------------------------------------------

/// HL `SubsonicSpellMovementComponent.HomingAccelerationMagnitude` for a bolt of `spell` (m/s²;
/// HL uu/s² ÷ 100): 40000 for the duel bolts, 100000 for Accio. `None`: it flies straight
/// ([`BOLT_HOMING`] off, a cone / self spell, or the Ancient Magic throw, which isn't a munition).
pub fn homing_accel(spell: Spell) -> Option<f32> {
    if !BOLT_HOMING.get() {
        return None;
    }
    hl_homing_accel(spell)
}

/// HL's homing acceleration for `spell` whatever [`BOLT_HOMING`] says (m/s²; `None`: not a homing
/// munition).
pub fn hl_homing_accel(spell: Spell) -> Option<f32> {
    if !matches!(spell.def().delivery, Delivery::Projectile { .. }) {
        return None;
    }
    match spell {
        Spell::AncientThrow => None,
        Spell::Accio => Some(1000.0),
        _ => Some(400.0),
    }
}

/// Where a bolt homes on a body standing at `body` (its origin): the chest, as the client's
/// crosshair and lock-on aim (`aim_height` of a creature's art key).
pub fn aim_point(body: Vec3, creature_kind: Option<&str>) -> Vec3 {
    body + Vec3::Y * creature_kind.map_or(0.35, crate::enemy::aim_height)
}

/// One tick of HL's homing (`UProjectileMovementComponent::ComputeHomingAcceleration`): the
/// velocity turns toward `to` (the target's offset from the bolt) by at most `accel` m/s² over
/// `dt`, and keeps the munition's `speed` (HL's `MaxSpeed` = `InitialSpeed`).
pub fn homing_velocity(vel: Vec3, to: Vec3, accel: f32, speed: f32, dt: f32) -> Vec3 {
    let v = vel + to.normalize_or_zero() * accel * dt;
    v.normalize_or(vel.normalize_or(Vec3::NEG_Z)) * speed
}

/// The flight of a homing bolt (not replicated: the server and every client integrate it from the
/// replicated [`Projectile`] and their own view of its [`Projectile::target`], one tick at a time).
/// `pts[k]` is where the bolt is at `spawn_tick + k`. A bolt with no target (or homing off) has no
/// path and flies [`Projectile::pos_at`]'s straight line. Speed is constant, so the distance
/// travelled (range, expiry) is still [`Projectile::dist_at`].
///
/// PvP: it steers only toward its own target, only while that target is within
/// [`HOMING_RANGE_M`], and it stops for good once it has passed the target or the target rolled
/// (dodge i-frames, HL's perfect dodge: the bolt flies on straight through it).
#[derive(Component, Clone, Debug, PartialEq)]
pub struct BoltPath {
    pts: Vec<Vec3>,
    vel: Vec3,
    homing: bool,
    /// Its homing acceleration (m/s², [`homing_accel`] when it was made).
    accel: f32,
    /// The tick (from spawn) and place the bolt passed its target (closest approach), if it has.
    passed: Option<(u32, Vec3)>,
}

impl BoltPath {
    /// A path for `p`, if it homes (it has a target and its spell homes).
    pub fn for_projectile(p: &Projectile) -> Option<BoltPath> {
        Self::with_accel(p, homing_accel(p.spell))
    }

    /// A path for `p` at HL's homing acceleration whatever [`BOLT_HOMING`] says (tests of the
    /// `OPENHL_SPELL_HOMING=1` behaviour).
    pub fn for_projectile_hl(p: &Projectile) -> Option<BoltPath> {
        Self::with_accel(p, hl_homing_accel(p.spell))
    }

    fn with_accel(p: &Projectile, accel: Option<f32>) -> Option<BoltPath> {
        let accel = accel.filter(|_| p.target != 0)?;
        Some(BoltPath { pts: vec![p.origin], vel: p.dir.normalize_or(Vec3::NEG_Z) * p.speed(), homing: true, accel, passed: None })
    }

    /// The last tick integrated.
    pub fn last_tick(&self, p: &Projectile) -> u32 {
        p.spawn_tick + self.pts.len() as u32 - 1
    }

    /// Still steering.
    pub fn homing(&self) -> bool {
        self.homing
    }

    /// The bolt's velocity at the last integrated tick (m/s).
    pub fn vel(&self) -> Vec3 {
        self.vel
    }

    /// Where (and at which tick) it passed its target, if it has.
    pub fn passed(&self, p: &Projectile) -> Option<(u32, Vec3)> {
        self.passed.map(|(k, at)| (p.spawn_tick + k, at))
    }

    /// One tick of flight. `target`: the target's aim point as this peer sees it at that tick
    /// (`None`: not here / not seen: flies straight this tick); `evading`: the target is inside its
    /// dodge i-frames (homing ends for good).
    pub fn step(&mut self, p: &Projectile, target: Option<Vec3>, evading: bool) {
        let dt = 1.0 / TICK_HZ as f32;
        let last = *self.pts.last().unwrap_or(&p.origin);
        let k = self.pts.len() as u32 - 1;
        if self.homing {
            if evading {
                self.homing = false;
            } else if let Some(t) = target {
                let accel = self.accel;
                let to = t - last;
                if to.dot(self.vel) <= 0.0 {
                    // Gone past it (or a near miss): HL's munition doesn't turn back.
                    self.homing = false;
                    self.passed = Some((k, last));
                } else if to.length() <= HOMING_RANGE_M.get() {
                    self.vel = homing_velocity(self.vel, to, accel, p.speed(), dt);
                }
            }
        }
        let range = p.spell.def().range;
        let done = p.dist_at(p.spawn_tick as f32 + k as f32);
        let step = (p.speed() * dt).min((range - done).max(0.0));
        self.pts.push(last + self.vel.normalize_or_zero() * step);
    }

    /// Integrates up to `tick` (each new tick asks `target_at` where the target is then and
    /// whether it is evading).
    pub fn advance_to(&mut self, p: &Projectile, tick: u32, mut target_at: impl FnMut(u32) -> (Option<Vec3>, bool)) {
        // A path never runs more than its range ahead (a stale bolt can't spin forever).
        let max_len = (p.spell.def().range / p.speed().max(1.0) * TICK_HZ as f32).ceil() as u32 + 2;
        while self.last_tick(p) < tick && (self.pts.len() as u32) < max_len {
            let (t, evading) = target_at(self.last_tick(p) + 1);
            self.step(p, t, evading);
        }
    }

    /// The bolt's position at (possibly fractional) tick `t`: on the integrated path, then straight
    /// on along its last velocity (to the end of its range).
    pub fn pos_at(&self, p: &Projectile, t: f32) -> Vec3 {
        let k = (t - p.spawn_tick as f32).max(0.0);
        let n = self.pts.len();
        let i = k.floor() as usize;
        if i + 1 < n {
            return self.pts[i].lerp(self.pts[i + 1], k - i as f32);
        }
        let last = self.pts[n - 1];
        let extra = (p.dist_at(t) - p.dist_at(p.spawn_tick as f32 + (n - 1) as f32)).max(0.0);
        last + self.vel.normalize_or_zero() * extra
    }

    /// The bolt's flight direction at tick `t` (for hit reactions and impact effects).
    pub fn dir_at(&self, p: &Projectile, t: f32) -> Vec3 {
        (self.pos_at(p, t) - self.pos_at(p, t - 1.0)).normalize_or(self.vel.normalize_or(p.dir))
    }
}

/// Where a bolt is at tick `t`: on its homing path if it has one, else [`Projectile::pos_at`].
pub fn bolt_pos(p: &Projectile, path: Option<&BoltPath>, t: f32) -> Vec3 {
    path.map_or_else(|| p.pos_at(t), |b| b.pos_at(p, t))
}

/// Meter a spell costs (0 for every non-Ancient spell).
pub fn ancient_cost(spell: Spell) -> f32 {
    match spell {
        Spell::AncientFinisher => ANCIENT_SECTION,
        Spell::AncientThrow => ANCIENT_THROW_COST,
        _ => 0.0,
    }
}

/// Combat status: deadlines are lightyear ticks (0 = not active).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct CombatState {
    /// Knocked out: no input until the respawn tick.
    pub ko_until: u32,
    pub stun_until: u32,
    pub disarm_until: u32,
    /// Knockback in flight: the speed caps don't apply until then.
    pub knock_until: u32,
    /// Protego is up (held and paid for).
    pub protego: bool,
    /// Dodge invulnerability.
    pub iframes_until: u32,
    /// Tick of the last damage taken (health regen delay).
    pub last_hit: u32,
    /// HL `ArrestoMomentum`: movement speed cut to [`SLOW_FACTOR`] until this tick.
    pub slow_until: u32,
    /// HL `Disillusionment` / the Invisibility potion: harder to target until this tick
    /// (roadmap item 7 — `server::inventory`, the crosshair soft-aim).
    pub stealth_until: u32,
    /// Edurus-equivalent potion: incoming damage cut by [`POTION_BUFF_PCT`] % until this tick.
    pub buff_defence_until: u32,
    /// Maxima-equivalent potion: outgoing damage up by [`POTION_BUFF_PCT`] % until this tick.
    pub buff_offence_until: u32,
    /// Combat feel: the Stupefy counter is open until this tick (after a block).
    pub counter_until: u32,
    /// Basic Cast chain: the next Basic Cast is step `combo_step` (0..=3, 3 = finisher) if it
    /// comes before `combo_until`, else the chain restarts at 0.
    pub combo_step: u8,
    pub combo_until: u32,
    /// A Control spell (`control_spell`, a [`Spell`] wire value) holds this body until the tick
    /// (category combos; Levioso's hover).
    pub control_until: u32,
    pub control_spell: u8,
    /// Enemy coloured shield ([`shield_breaker`]; 0 = an ordinary Protego): while `protego` is
    /// up, only a spell of the matching category breaks it, anything else bounces off.
    pub shield: u8,
    // ---- Spell gameplay (protocol 0023) ----
    /// The body reaction a spell started (a [`Spell`] wire value, 0 = none) and its span: what the
    /// target's animation shows (Accio pull, Descendo slam, Depulso send, Petrificus bind,
    /// Crucio writhe, Expelliarmus disarm...). Clients pick HL's reaction clips from it.
    pub react_spell: u8,
    pub react_since: u32,
    pub react_until: u32,
    /// When the current Control hold started (Levioso's rise, juggling's cap).
    pub control_since: u32,
    /// Levioso: the body-origin height the float is measured from.
    pub lift_y: f32,
    /// Transformation: an object until this tick.
    pub transformed_until: u32,
    /// Crucio: cursed (damage over time) until this tick.
    pub curse_until: u32,
    /// Imperius: fights for `imperio_master` (a `PlayerId`) until this tick.
    pub imperio_until: u32,
    pub imperio_master: u64,
    /// Incendio / Confringo: burning until this tick.
    pub burn_until: u32,
    // ---- Spell stage parity (protocol 0031) ----
    /// The server tick `protego` last changed (raised or lowered; 0 = never). Clients draw a remote
    /// body's shield on their render timeline from it ([`CombatState::protego_at`]): the raise
    /// replicates ~one interpolation delay before that body is drawn raising its wand, and the
    /// shield used to come up (and go down) that much early on every observer's screen.
    pub protego_tick: u32,
    // ---- PvP consent (protocol 0032) ----
    /// Open to duels: with [`PVP_CONSENT`] on, a player's spells hurt another player in the Overland
    /// world only when both are open ([`pvp_allowed`]); dungeons stay Contested whatever the flags.
    /// Set by the server from `SetDuelFlag` (closing waits [`PVP_FLAG_OFF_SECS`] after the last PvP
    /// hit). Always `false` on creatures.
    pub duel: bool,
}

/// What a spell (or the world) is doing to a body right now: the status API every system reads
/// (enemy AI, client animation and VFX, HUD), derived from [`CombatState`] at a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Status {
    KnockedOut = 0,
    /// Can't move or cast (any stun, including the ones below).
    Stunned = 1,
    /// Levioso: floating.
    Levitated = 2,
    /// Arresto Momentum: momentum arrested, then slowed.
    Arrested = 3,
    /// Glacius: frozen in ice.
    Frozen = 4,
    /// Petrificus Totalus: bound rigid.
    Petrified = 5,
    /// Accio: being pulled to the caster.
    Pulled = 6,
    /// Depulso / Flipendo / Stupefy / a finisher: flying back.
    KnockedBack = 7,
    /// Descendo: slammed into the ground.
    Slammed = 8,
    /// Expelliarmus: can't cast.
    Disarmed = 9,
    Slowed = 10,
    Transformed = 11,
    /// Crucio: writhing in pain (can't act).
    Tortured = 12,
    /// Crucio: cursed (damage over time).
    Cursed = 13,
    Imperiused = 14,
    Burning = 15,
    Stealthed = 16,
}

impl Status {
    pub const ALL: [Status; 17] = [
        Status::KnockedOut,
        Status::Stunned,
        Status::Levitated,
        Status::Arrested,
        Status::Frozen,
        Status::Petrified,
        Status::Pulled,
        Status::KnockedBack,
        Status::Slammed,
        Status::Disarmed,
        Status::Slowed,
        Status::Transformed,
        Status::Tortured,
        Status::Cursed,
        Status::Imperiused,
        Status::Burning,
        Status::Stealthed,
    ];
}

/// A set of [`Status`]es (bit `s as u8`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StatusSet(pub u32);

impl StatusSet {
    pub fn contains(self, s: Status) -> bool {
        self.0 & (1 << s as u8) != 0
    }
    pub fn insert(&mut self, s: Status) {
        self.0 |= 1 << s as u8;
    }
    pub fn iter(self) -> impl Iterator<Item = Status> {
        Status::ALL.into_iter().filter(move |s| self.contains(*s))
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl CombatState {
    pub fn knocked_out(&self, tick: u32) -> bool {
        self.ko_until > tick
    }
    pub fn stunned(&self, tick: u32) -> bool {
        self.stun_until > tick || self.knocked_out(tick)
    }
    pub fn can_cast(&self, tick: u32) -> bool {
        !self.stunned(tick) && self.disarm_until <= tick
    }
    pub fn knocked_back(&self, tick: u32) -> bool {
        self.knock_until > tick
    }
    pub fn invulnerable(&self, tick: u32) -> bool {
        self.iframes_until > tick || self.knocked_out(tick)
    }
    pub fn slowed(&self, tick: u32) -> bool {
        self.slow_until > tick
    }
    pub fn stealthed(&self, tick: u32) -> bool {
        self.stealth_until > tick
    }
    /// The Control spell holding this body now, if any.
    pub fn controlled_by(&self, tick: u32) -> Option<Spell> {
        (self.control_until > tick).then(|| Spell::from_u8(self.control_spell)).flatten()
    }
    /// Levioso hover.
    pub fn lifted(&self, tick: u32) -> bool {
        self.controlled_by(tick) == Some(Spell::Levioso)
    }
    /// HL `ArrestoMomentum` hold (G03): the body's momentum was arrested and it hangs where it
    /// was hit (an airborne body stays up, falling no faster than [`LIFT_HOVER_FALL`]).
    pub fn arrested(&self, tick: u32) -> bool {
        self.controlled_by(tick) == Some(Spell::ArrestoMomentum)
    }
    /// Whether the shield was up at `tick` (protocol 0031): `protego` from [`CombatState::protego_tick`]
    /// on, its opposite before (one change back is all a client needs: the replicated state is at
    /// most an interpolation delay ahead of the tick it draws).
    pub fn protego_at(&self, tick: u32) -> bool {
        if self.protego_tick == 0 || tick >= self.protego_tick { self.protego } else { !self.protego }
    }
    /// A Basic Cast press would be the Protego counter (Stupefy) now.
    pub fn counter_open(&self, tick: u32) -> bool {
        self.protego || self.counter_until > tick
    }
    /// The step the next Basic Cast would be (0 when the chain has lapsed).
    pub fn next_combo_step(&self, tick: u32) -> u8 {
        if self.combo_until > tick { self.combo_step.min(COMBO_FINISHER_STEP) } else { 0 }
    }

    /// The spell whose body reaction is playing now.
    pub fn reacting_to(&self, tick: u32) -> Option<Spell> {
        (self.react_until > tick).then(|| Spell::from_u8(self.react_spell)).flatten()
    }

    /// Accio's follow-up window: pulled now, or landed less than [`ACCIO_FOLLOWUP_SECS`] ago.
    pub fn accio_follow_up(&self, tick: u32) -> bool {
        self.react_spell == Spell::Accio as u8 && self.react_until != 0 && tick < self.react_until + ticks(ACCIO_FOLLOWUP_SECS.get())
    }

    pub fn transformed(&self, tick: u32) -> bool {
        self.transformed_until > tick
    }

    /// Imperius: whose side this body fights on now (`None` = its own).
    pub fn imperio_master(&self, tick: u32) -> Option<u64> {
        (self.imperio_until > tick && self.imperio_master != 0).then_some(self.imperio_master)
    }

    /// Is `s` on this body at `tick`?
    pub fn has(&self, s: Status, tick: u32) -> bool {
        let react = self.reacting_to(tick);
        match s {
            Status::KnockedOut => self.knocked_out(tick),
            Status::Stunned => self.stunned(tick),
            Status::Levitated => self.lifted(tick),
            Status::Arrested => self.arrested(tick),
            Status::Frozen => self.controlled_by(tick) == Some(Spell::Glacius),
            Status::Petrified => react == Some(Spell::Petrificus) && self.stun_until > tick,
            Status::Pulled => react == Some(Spell::Accio) && self.knocked_back(tick),
            Status::Slammed => react == Some(Spell::Descendo),
            Status::KnockedBack => self.knocked_back(tick) && !matches!(react, Some(Spell::Accio | Spell::Descendo)) && !self.lifted(tick),
            Status::Disarmed => self.disarm_until > tick,
            Status::Slowed => self.slowed(tick),
            Status::Transformed => self.transformed(tick),
            Status::Tortured => react == Some(Spell::Crucio) && self.stun_until > tick,
            Status::Cursed => self.curse_until > tick,
            Status::Imperiused => self.imperio_master(tick).is_some(),
            Status::Burning => self.burn_until > tick,
            Status::Stealthed => self.stealthed(tick),
        }
    }

    /// Every [`Status`] on this body at `tick`.
    pub fn statuses(&self, tick: u32) -> StatusSet {
        let mut out = StatusSet::default();
        for s in Status::ALL {
            if self.has(s, tick) {
                out.insert(s);
            }
        }
        out
    }

    /// The body can't act at all (enemy AI: no moving, turning, casting, striking or shielding):
    /// knocked out, stunned (frozen, petrified, writhing, slammed, flying back...), levitated or
    /// transformed.
    pub fn incapacitated(&self, tick: u32) -> bool {
        self.stunned(tick) || self.lifted(tick) || self.transformed(tick) || self.knocked_back(tick)
    }
}

/// HL `Levioso` float: the height above [`CombatState::lift_y`] a levitated body is held at,
/// `t` seconds into the hold (an eased rise over [`LEVIOSO_RISE_SECS`] to [`LEVIOSO_HEIGHT`] plus
/// any juggling bump, then a slow bob).
pub fn levitate_offset(t: f32, extra: f32) -> f32 {
    let rise = LEVIOSO_RISE_SECS.get().max(0.05);
    let s = (t / rise).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - s) * (1.0 - s);
    let bob = if t > rise { 0.08 * ((t - rise) * 2.2).sin() } else { 0.0 };
    (LEVIOSO_HEIGHT.get() + extra) * eased + bob
}

/// The vertical speed that keeps a levitated body on its float (a stiff P-controller, clamped so
/// a body hit high up comes down gently and one hit on the ground rises at HL's pace).
pub fn levitate_vy(y: f32, target: f32) -> f32 {
    ((target - y) * 8.0).clamp(-3.0, 6.0)
}

/// HL's `FireWand` notify (seconds into the cast animation the spell leaves the wand), read
/// from each spell tool's cast ability (`combat_probe fire`): the light combo steps
/// `ABL_WandCast_LightCombo1/2/3/4` 0.267 / 0.200 / 0.200 / 0.254, the generic `ABL_WandCast`
/// 0.333 (also used for the `ABL_WandFlourish_*` tools, which have no `FireWand` of their own),
/// `ABL_WandCast_Diffindo` 0.403, `ABL_WandCast_Disillusionment` 0.361 and
/// `ABL_Finisher_AMBossKiller` 0.467. The server fires (spawns the bolt / resolves the cone) this
/// long after accepting the cast; the caster's client starts its animation at once and its
/// predicted bolt at the same delay.
pub fn fire_delay(spell: Spell, combo_step: u8) -> f32 {
    match spell {
        Spell::BasicCast => [0.267, 0.2, 0.2, 0.254][combo_step.min(COMBO_FINISHER_STEP) as usize],
        Spell::Diffindo => 0.403,
        Spell::Disillusionment => 0.361,
        Spell::AncientFinisher => 0.467,
        // Ours: the throw reuses the finisher's wind-up timing minus the slam.
        Spell::AncientThrow => 0.333,
        _ => 0.333,
    }
}

/// [`fire_delay`] in ticks (rounded to the nearest; the 60 Hz tick is finer than HL's 30 fps).
pub fn fire_ticks(spell: Spell, combo_step: u8) -> u32 {
    (fire_delay(spell, combo_step) * TICK_HZ as f32).round() as u32
}

/// Where a bolt fired `delay` seconds after the press leaves from: the wand tip of a body that
/// kept moving at its horizontal velocity (server and predicting client agree up to the
/// velocity each one sees).
pub fn fire_origin(pos: Vec3, vel: Vec3, dir: Vec3, delay: f32) -> Vec3 {
    cast_origin(pos + vel.with_y(0.0) * delay, dir)
}

/// Advances a Basic Cast chain for a cast at `tick`: returns (this cast's step, the step and
/// deadline to store). Shared so the predicting client picks the same animation.
pub fn advance_combo(step_now: u8, until: u32, tick: u32) -> (u8, u8, u32) {
    let step = if until > tick { step_now.min(COMBO_FINISHER_STEP) } else { 0 };
    if step >= COMBO_FINISHER_STEP { (step, 0, 0) } else { (step, step + 1, tick + ticks(COMBO_RESET_SECS[step as usize])) }
}


/// Per-spell ready ticks (+ the global cooldown and dodge), replicated so the HUD
/// can draw cooldowns.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Cooldowns {
    pub spell_ready: [u32; SPELL_COUNT],
    pub global_ready: u32,
    pub dodge_ready: u32,
}

impl Default for Cooldowns {
    fn default() -> Self {
        Self { spell_ready: [0; SPELL_COUNT], global_ready: 0, dodge_ready: 0 }
    }
}

impl Cooldowns {
    pub fn ready(&self, spell: Spell, tick: u32) -> bool {
        self.spell_ready[spell.index()] <= tick && self.global_ready <= tick
    }
}

/// A player's stable network id (the netcode peer id), replicated once. Spell
/// events and projectiles name players by it (no entity mapping needed, and it
/// survives interest-management despawns).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlayerId(pub u64);

/// A spell in flight. Replicated once: every peer computes its position from
/// the spawn tick, so it costs nothing per tick on the wire.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Projectile {
    pub spell: Spell,
    /// [`PlayerId`] of the caster.
    pub caster: u64,
    /// Caster's own cast counter (the caster's client matches its prediction on it).
    pub cast_id: u32,
    pub origin: Vec3,
    pub dir: Vec3,
    pub spawn_tick: u32,
    /// Server only: ticks to rewind targets by (the caster's view delay).
    pub rewind: u32,
    /// Combat feel: [`Projectile::FINISHER`] | [`Projectile::REFLECTED`] | [`Projectile::COUNTER`].
    pub flags: u8,
    /// Spell feel G1/G7 (protocol 002a): the [`PlayerId`] it homes on (the caster's lock /
    /// auto-target; a reflected bolt's original caster), 0 = none: it flies straight. See [`BoltPath`].
    pub target: u64,
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// Client → server: cast a spell. `aim_dir` is from the caster's wand tip toward
/// what the crosshair was on; `view_tick` is the server tick the client was
/// drawing other players at (lag compensation rewinds targets to it, bounded).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct CastSpell {
    pub spell: Spell,
    pub cast_id: u32,
    pub aim_dir: Vec3,
    pub view_tick: u32,
    /// Spell feel G7 (protocol 002a): the [`PlayerId`] of the caster's lock / soft lock /
    /// auto-target (0 = none). The server homes the bolt on it ([`BoltPath`]) if it is a body in
    /// reach; it never changes who the bolt can hit.
    pub target: u64,
}

/// Server → caster: the cast was accepted or refused (then the client drops its
/// predicted projectile / VFX).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CastResult {
    pub cast_id: u32,
    pub ok: bool,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FxKind {
    /// A spell left a wand (cone spells have no projectile: this is their only trace).
    Cast,
    /// Struck a player.
    Hit,
    /// Stopped by Protego.
    Blocked,
    /// Struck the world (or exploded).
    Impact,
    /// Reached its range.
    Fizzle,
    KnockedOut,
    Respawned,
    /// M4b: a creature's melee attack landed on `target` (`amount` = damage; `spell`
    /// is meaningless). Blocked melee is a plain `Blocked`.
    Melee,
    /// M4b: a creature was defeated at `pos` (`caster` = its id).
    Defeated,
    /// A Protego-breaking spell (`breaks_protego`) shattered `target`'s shield at `pos`
    /// (HL's Protego `FailedFX2`); sent alongside that spell's `Hit`.
    ShieldBroken,
    /// Combat feel: `target`'s Protego was perfectly timed (sent instead of `Blocked`; the bolt
    /// comes back as a new projectile cast by `target`).
    PerfectBlock,
    /// A category combo landed on `target` (sent alongside the `Hit`; `amount` = bonus damage).
    Combo,
    /// `target` dodged through `spell` inside its i-frames (HL's perfect dodge).
    PerfectDodge,
    /// A stealth takedown (Petrificus from Disillusionment) by `caster` on `target`.
    Takedown,
}

/// Server → clients: something visible happened at `tick` (clients play it when
/// their render timeline reaches it).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct SpellFx {
    pub kind: FxKind,
    pub spell: Spell,
    pub caster: u64,
    pub cast_id: u32,
    pub target: Option<u64>,
    pub pos: Vec3,
    pub dir: Vec3,
    pub tick: u32,
    /// Damage dealt (Hit), for floating numbers / logs; on a `Cast`, the `FireWand` delay (s).
    pub amount: f32,
    /// Protocol 002c (spell fidelity stream C): the struck surface's normal at `pos` (HL's impact
    /// systems are spawned `MakeRotFromX(Hit.Normal)`), quantised to `i8` per axis (3 bytes on the
    /// wire). `[0, 0, 0]` ([`SpellFx::NO_NORMAL`]): none (casts, fizzles, events with no surface).
    /// Read it with [`SpellFx::normal`], write it with [`SpellFx::with_normal`].
    pub normal: [i8; 3],
}

impl SpellFx {
    /// No surface normal (the client faces the impact back along the bolt).
    pub const NO_NORMAL: [i8; 3] = [0, 0, 0];

    /// Quantises a unit normal to `i8` per axis (`None` / non-finite / near-zero: [`Self::NO_NORMAL`]).
    pub fn pack_normal(n: Option<Vec3>) -> [i8; 3] {
        let Some(n) = n.filter(|n| n.is_finite() && n.length_squared() > 1e-6).map(|n| n.normalize()) else {
            return Self::NO_NORMAL;
        };
        let q = |v: f32| (v * 127.0).round().clamp(-127.0, 127.0) as i8;
        let p = [q(n.x), q(n.y), q(n.z)];
        // A unit vector never rounds to all-zero (one axis is >= 1/sqrt(3)), but keep the guard.
        if p == Self::NO_NORMAL { Self::NO_NORMAL } else { p }
    }

    /// The surface normal this event carries (unit), if any.
    pub fn normal(&self) -> Option<Vec3> {
        if self.normal == Self::NO_NORMAL {
            return None;
        }
        let v = Vec3::new(self.normal[0] as f32, self.normal[1] as f32, self.normal[2] as f32);
        Some(v.normalize_or(Vec3::Y))
    }

    /// This event with the surface normal `n` (`None` clears it).
    pub fn with_normal(self, n: Option<Vec3>) -> Self {
        SpellFx { normal: Self::pack_normal(n), ..self }
    }
}

/// Protocol 002c: does the server put the struck surface's normal on impact events?
/// `OPENHL_SPELL_IMPACT_NORMALS=0` (server): no (every event carries [`SpellFx::NO_NORMAL`], so
/// clients face impacts back along the bolt, as before).
pub fn impact_normals_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELL_IMPACT_NORMALS").is_ok_and(|v| v.trim() == "0"))
}

/// The outward normal of a body's hit capsule (see [`sweep_hits_body`]) where a bolt flying along
/// `dir` entered it on its way to `at`. The sweep reports its closest approach to the capsule's axis
/// (on the axis itself for a dead-centre hit), so the entry is found by backing out along `-dir`
/// until the capsule's surface (bisection on the distance to the axis segment); the normal is from
/// the axis there (a top / bottom cap tilts it up / down). `None` if it can't be resolved.
pub fn body_hit_normal(at: Vec3, dir: Vec3, body: Vec3, radius: f32, height: f32) -> Option<Vec3> {
    let feet = body - Vec3::Y * FLOAT_HEIGHT;
    let rad = radius.min(height * 0.5);
    let (q0, q1) = (feet + Vec3::Y * rad, feet + Vec3::Y * (height - rad).max(rad));
    let seg = q1 - q0;
    let closest = |p: Vec3| {
        let t = if seg.length_squared() > 1e-8 { ((p - q0).dot(seg) / seg.length_squared()).clamp(0.0, 1.0) } else { 0.0 };
        q0 + seg * t
    };
    let back = -dir.normalize_or_zero();
    let mut p = at;
    if back != Vec3::ZERO && p.distance(closest(p)) < rad {
        // Outside by 2 x the body's size along -dir, then bisect onto the surface.
        let (mut lo, mut hi) = (0.0f32, 2.0 * (height + rad));
        if (at + back * hi).distance(closest(at + back * hi)) >= rad {
            for _ in 0..24 {
                let mid = 0.5 * (lo + hi);
                let m = at + back * mid;
                if m.distance(closest(m)) < rad { lo = mid } else { hi = mid }
            }
            p = at + back * hi;
        }
    }
    let n = p - closest(p);
    (n.length_squared() > 1e-8).then(|| n.normalize())
}

/// [`body_hit_normal`] for a character-sized capsule ([`sweep_hits_character`]).
pub fn character_hit_normal(at: Vec3, dir: Vec3, body: Vec3) -> Option<Vec3> {
    body_hit_normal(at, dir, body, CAPSULE_RADIUS + 0.1, CHARACTER_HEIGHT)
}

impl Projectile {
    /// The 4th Basic Cast of a chain (x[`FINISHER_DAMAGE_MUL`], knockdown).
    pub const FINISHER: u8 = 1;
    /// Bounced back by a perfect Protego (damage capped at [`REFLECT_MAX_DAMAGE`]).
    pub const REFLECTED: u8 = 2;
    /// A Protego counter Stupefy (free of mana and of Stupefy's cooldown).
    pub const COUNTER: u8 = 4;
    /// An enemy's red attack (HL `EnemyAttackData.UnblockableByPlayer`): Protego doesn't stop it
    /// (the enemy AI asks for it through `server::combat::ServerCastFlags`).
    pub const UNBLOCKABLE: u8 = 8;
    pub fn speed(&self) -> f32 {
        match self.spell.def().delivery {
            Delivery::Projectile { speed, .. } => speed,
            Delivery::Cone { .. } | Delivery::SelfBuff => 0.0,
        }
    }
    /// Distance travelled at (possibly fractional) tick `t`.
    pub fn dist_at(&self, t: f32) -> f32 {
        ((t - self.spawn_tick as f32).max(0.0) / TICK_HZ as f32 * self.speed()).min(self.spell.def().range)
    }
    pub fn pos_at(&self, t: f32) -> Vec3 {
        self.origin + self.dir * self.dist_at(t)
    }
    pub fn expired(&self, tick: u32) -> bool {
        self.dist_at(tick as f32) >= self.spell.def().range
    }
}

/// Friendly NPCs (the school population) in spell events (spell gameplay 2026-10-15): a
/// [`SpellFx::target`] with this tag in its top byte names an NPC by its character id
/// ([`npc_fx_id`]); HL plays a spell flinch on them (`Hu_Rct_SpellFlinch_Stand_*`), no damage.
pub const NPC_FX_TAG: u64 = 0xE5 << 56;

/// The [`SpellFx::target`] id of the NPC with HL character id `character` (FNV-1a, tagged).
pub fn npc_fx_id(character: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in character.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    (h & 0x00FF_FFFF_FFFF_FFFF) | NPC_FX_TAG
}

pub fn is_npc_fx_id(id: u64) -> bool {
    id >> 56 == NPC_FX_TAG >> 56
}

/// Where a character's wand tip is for a body at `pos` facing `rot`.
pub fn wand_tip(pos: Vec3, rot: Quat) -> Vec3 {
    pos + rot * WAND_OFFSET
}

/// Where a cast along dir leaves from: the wand tip of a body turned to face
/// dir (casting turns the caster; server and predicting client both use this).
pub fn cast_origin(pos: Vec3, dir: Vec3) -> Vec3 {
    let d = if dir.is_finite() && dir.length_squared() > 1e-8 { dir } else { Vec3::NEG_Z };
    wand_tip(pos, Quat::from_rotation_y(f32::atan2(-d.x, -d.z)))
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// Closest points between segments p0→p1 and q0→q1: returns (s, t) in 0..1.
fn closest_params(p0: Vec3, p1: Vec3, q0: Vec3, q1: Vec3) -> (f32, f32) {
    let (d1, d2, r) = (p1 - p0, q1 - q0, p0 - q0);
    let (a, e, f) = (d1.length_squared(), d2.length_squared(), d2.dot(r));
    if a <= 1e-9 && e <= 1e-9 {
        return (0.0, 0.0);
    }
    if a <= 1e-9 {
        return (0.0, (f / e).clamp(0.0, 1.0));
    }
    let c = d1.dot(r);
    if e <= 1e-9 {
        return ((-c / a).clamp(0.0, 1.0), 0.0);
    }
    let b = d1.dot(d2);
    let denom = a * e - b * b;
    let mut s = if denom > 1e-9 { ((b * f - c * e) / denom).clamp(0.0, 1.0) } else { 0.0 };
    let mut t = (b * s + f) / e;
    if t < 0.0 {
        t = 0.0;
        s = (-c / a).clamp(0.0, 1.0);
    } else if t > 1.0 {
        t = 1.0;
        s = ((b - c) / a).clamp(0.0, 1.0);
    }
    (s, t)
}

/// Does a sphere of radius `r` swept from `a` to `b` touch a character standing
/// with its body origin at `body`? Returns the sweep fraction of first contact
/// (approximate: the closest approach along the sweep).
pub fn sweep_hits_character(a: Vec3, b: Vec3, r: f32, body: Vec3) -> Option<f32> {
    // The character's hit capsule: feet .. head, a little fatter than the physics one.
    sweep_hits_body(a, b, r, body, CAPSULE_RADIUS + 0.1, CHARACTER_HEIGHT)
}

/// [`sweep_hits_character`] for a body of another size (M4b creatures: a troll's
/// capsule is ~1 m wide and 4 m tall, a wolf's low and short): a capsule of `radius`
/// standing `height` tall on the feet under `body`.
pub fn sweep_hits_body(a: Vec3, b: Vec3, r: f32, body: Vec3, radius: f32, height: f32) -> Option<f32> {
    let feet = body - Vec3::Y * FLOAT_HEIGHT;
    let rad = radius.min(height * 0.5);
    let (q0, q1) = (feet + Vec3::Y * rad, feet + Vec3::Y * (height - rad).max(rad));
    let (s, t) = closest_params(a, b, q0, q1);
    let d = (a + (b - a) * s).distance(q0 + (q1 - q0) * t);
    (d <= r + rad).then_some(s)
}

/// Is `target` inside a cone from `apex` along `dir` (unit) of `range` and half angle?
pub fn in_cone(apex: Vec3, dir: Vec3, range: f32, half_angle_deg: f32, target: Vec3) -> bool {
    let d = target - apex;
    let dist = d.length();
    dist <= range && (dist < 0.5 || d.dot(dir) / dist >= half_angle_deg.to_radians().cos())
}

// ---------------------------------------------------------------------------
// Lag compensation
// ---------------------------------------------------------------------------

/// Server: recent body positions of a character, one per tick (for rewinding).
#[derive(Component, Default, Debug)]
pub struct PosHistory {
    buf: std::collections::VecDeque<(u32, Vec3)>,
}

impl PosHistory {
    /// Enough for [`MAX_REWIND_SECS`] plus slack.
    const LEN: usize = 40;

    pub fn push(&mut self, tick: u32, pos: Vec3) {
        if self.buf.back().is_some_and(|b| b.0 >= tick) {
            self.buf.pop_back();
        }
        self.buf.push_back((tick, pos));
        while self.buf.len() > Self::LEN {
            self.buf.pop_front();
        }
    }

    /// Position at `tick` (the oldest/newest one outside the stored range).
    pub fn at(&self, tick: u32) -> Option<Vec3> {
        let i = self.buf.iter().rposition(|(t, _)| *t <= tick);
        match i {
            Some(i) => Some(self.buf[i].1),
            None => self.buf.front().map(|f| f.1),
        }
    }
}

// ---------------------------------------------------------------------------
// Combat feel (docs/design/combat-feel.md): categories, combos, loadouts
// ---------------------------------------------------------------------------

/// HL's spell colours (the spell-wheel categories): yellow Control, purple Force, red
/// Damage; the uncoloured rest is Essential (Basic Cast, Stupefy, Expelliarmus, Petrificus,
/// Disillusionment, Protego), plus Ancient Magic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpellCategory {
    Essential,
    Control,
    Force,
    Damage,
    Ancient,
    /// HL `DarkArts` (green): the Unforgivable Curses. They break any coloured shield.
    Unforgivable,
    /// HL `Tool` / `Sanctuary`: utility spells (no combat role).
    Utility,
}

/// HL's `SpellKnowledge` categories: `CC` = Control (yellow), `Forceful` = Force (purple),
/// `Heavy` = Damage (red, Expelliarmus included), `DarkArts` = Unforgivable, `Tool` /
/// `Sanctuary` = Utility. (`combat.hl_categories = false`: Expelliarmus counts as Essential.)
pub fn category(s: Spell) -> SpellCategory {
    use Spell::*;
    match s {
        Levioso | ArrestoMomentum | Glacius | Transformation => SpellCategory::Control,
        Accio | Depulso | Descendo | Flipendo => SpellCategory::Force,
        Incendio | Confringo | Diffindo | Bombarda => SpellCategory::Damage,
        Expelliarmus if HL_CATEGORIES.get() => SpellCategory::Damage,
        AncientFinisher | AncientThrow => SpellCategory::Ancient,
        Crucio | Imperio | AvadaKedavra => SpellCategory::Unforgivable,
        Lumos | Reparo | WingardiumLeviosa | Evanesco | Conjuration => SpellCategory::Utility,
        BasicCast | Stupefy | Expelliarmus | Petrificus | Disillusionment => SpellCategory::Essential,
    }
}

/// HL `TerminatePreviousEffects`: a hit by this spell ends a Levioso float (Depulso, Descendo,
/// Flipendo and Expelliarmus list `LeviosoComponent`; Accio yanks the body out of it too).
pub fn ends_levitation(s: Spell) -> bool {
    matches!(s, Spell::Depulso | Spell::Descendo | Spell::Flipendo | Spell::Expelliarmus | Spell::Accio | Spell::Glacius | Spell::Transformation | Spell::AvadaKedavra)
}

/// HL's enemy shield types (`EnemyDefenseParams.DefenseLevel`, `EnemyShieldTypes`) as
/// [`CombatState::shield`] values: A yellow/orange, B purple, C and D red, the named-boss types
/// (Oppugno / Harlow / Solomon / duel) white.
pub const SHIELD_A: u8 = 1;
pub const SHIELD_B: u8 = 2;
pub const SHIELD_C: u8 = 3;
pub const SHIELD_D: u8 = 4;
pub const SHIELD_BOSS: u8 = 5;

/// Which spell category breaks a coloured shield (HL's spell-wheel colours: the shield colour
/// is the colour of the spells that break it): A yellow -> Control, B purple -> Force, C / D
/// red -> Damage, a boss shield -> Damage too. Ancient Magic breaks any of them.
pub fn shield_breaker(shield: u8) -> Option<SpellCategory> {
    match shield {
        SHIELD_A => Some(SpellCategory::Control),
        SHIELD_B => Some(SpellCategory::Force),
        SHIELD_C | SHIELD_D | SHIELD_BOSS => Some(SpellCategory::Damage),
        _ => None,
    }
}

/// Whether `spell` breaks a shield of this type (otherwise the hit bounces).
pub fn shield_breaks(shield: u8, spell: Spell) -> bool {
    matches!(category(spell), SpellCategory::Ancient | SpellCategory::Unforgivable) || shield_breaker(shield) == Some(category(spell))
}

/// HL `EnemyDefenseParams.DefenseLevel` text -> [`CombatState::shield`].
pub fn shield_from_hl(level: &str) -> u8 {
    match level {
        "TypeA" => SHIELD_A,
        "TypeB" => SHIELD_B,
        "TypeC" => SHIELD_C,
        "TypeD" => SHIELD_D,
        "TypeOppugno" | "TypeHarlow" | "TypeSolomon" | "TypeDuel" | "TypeAncientMagic" => SHIELD_BOSS,
        _ => 0,
    }
}

/// What a category combo adds to one hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComboHit {
    pub damage_mul: f32,
    pub flat: f32,
    /// Replaces the spell's own effect (Levioso → Depulso flings further, ...).
    pub effect: Option<Effect>,
    pub name: &'static str,
}

/// The combo `spell` makes on a body held by the Control spell `held_by` (talent-free
/// baseline). HL's own pairings: a levitated target can be yanked (Accio), flung (Depulso,
/// Flipendo) or slammed (Descendo); a frozen one shatters under a Damage spell. The numbers are
/// ours (HL's are talent-driven).
pub fn combo(spell: Spell, held_by: Option<Spell>) -> Option<ComboHit> {
    let held = held_by?;
    let cat = category(spell);
    if !matches!(cat, SpellCategory::Force | SpellCategory::Damage) {
        return None;
    }
    let base = ComboHit { damage_mul: COMBO_DAMAGE_MUL.get(), flat: if cat == SpellCategory::Force { COMBO_FORCE_FLAT.get() } else { 0.0 }, effect: None, name: "combo" };
    Some(match (held, spell) {
        (Spell::Levioso, Spell::Accio) => ComboHit { effect: Some(Effect::Pull { speed: 13.0, up: 4.0, secs: 0.9 }), name: "Levioso → Accio", ..base },
        // HL `BP_DepulsoSpell.LeviosoImpulseScale` 1.5 on a levitated body.
        (Spell::Levioso, Spell::Depulso) => ComboHit { effect: Some(Effect::Push { speed: 18.0, up: 2.0, secs: 0.9 }), name: "Levioso → Depulso", ..base },
        (Spell::Levioso, Spell::Flipendo) => ComboHit { effect: Some(Effect::Push { speed: 10.0, up: 6.0, secs: 0.8 }), name: "Levioso → Flipendo", ..base },
        (Spell::Levioso, Spell::Descendo) => ComboHit { damage_mul: 2.0, effect: Some(Effect::Push { speed: 1.0, up: -14.0, secs: 0.6 }), name: "Levioso → Descendo slam", ..base },
        (Spell::Glacius, _) if cat == SpellCategory::Damage => ComboHit { damage_mul: 2.0, name: "Glacius shatter", ..base },
        _ => base,
    })
}

/// HL's close-range follow-up on a body Accio has just pulled in ([`CombatState::accio_follow_up`]):
/// a Basic Cast there (HL's close-quarters wand strike) or an enemy's melee strike lands as a
/// combo with a knockdown. Ours: the numbers (HL's are talent-driven).
pub fn accio_follow_up_combo() -> ComboHit {
    ComboHit { damage_mul: COMBO_DAMAGE_MUL.get(), flat: COMBO_FORCE_FLAT.get(), effect: Some(FINISHER_EFFECT), name: "Accio → close-range follow-up" }
}

/// HL's spell loadouts: four sets of four slots (`RPG_GEN_SpellLoadouts` grants the extra sets
/// as a talent in HL; here all four are baseline).
pub const LOADOUT_SETS: usize = 4;
pub const LOADOUT_SLOTS: usize = 4;
/// Slots as [`Spell`] wire values, 0 = empty.
pub type LoadoutSets = [[u8; LOADOUT_SLOTS]; LOADOUT_SETS];

/// Client → server: my loadout (all four sets) and the active set.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct SetLoadout {
    pub sets: LoadoutSets,
    pub active: u8,
}

/// Server → owner: the loadout as accepted (on join, after a `SetLoadout`, and when a newly
/// learned spell is auto-slotted). `note` explains anything dropped.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct LoadoutSync {
    pub sets: LoadoutSets,
    pub active: u8,
    pub note: String,
}

/// Spells that live in a slot (Basic Cast and Ancient Magic have their own buttons).
pub fn slottable(s: Spell) -> bool {
    !matches!(s, Spell::BasicCast | Spell::AncientFinisher | Spell::AncientThrow)
}

/// Release cut (owner, 2026-10-06): Ancient Magic (finisher and throw) is not available to
/// players, like the Unforgivables. The server refuses a player's cast; creatures/bosses keep
/// their own AI casts.
///
/// The Unforgivable Curses are castable only while [`UNFORGIVABLES_UNLOCKED`] is on (off by
/// default; this project's servers never turn it on).
pub fn player_castable(s: Spell) -> bool {
    !matches!(s, Spell::AncientFinisher | Spell::AncientThrow) && (!s.unforgivable() || UNFORGIVABLES_UNLOCKED.get())
}

/// Whether a player may slot `s`: castable by players ([`player_castable`]: no Ancient Magic, no
/// locked Unforgivable) and learned (`learned`, the school's gate); an unlocked Unforgivable needs
/// no learning (HL never teaches them).
pub fn may_slot(s: Spell, learned: impl Fn(Spell) -> bool) -> bool {
    player_castable(s) && (s.unforgivable() || learned(s))
}

/// HL-ish fill order for an automatic loadout: HL's default first set (Levioso, Accio,
/// Depulso, Incendio) then roughly the curriculum.
pub const DEFAULT_ORDER: [Spell; 21] = [
    Spell::Levioso,
    Spell::Accio,
    Spell::Depulso,
    Spell::Incendio,
    Spell::Stupefy,
    Spell::Expelliarmus,
    Spell::Flipendo,
    Spell::Glacius,
    Spell::Confringo,
    Spell::Diffindo,
    Spell::Descendo,
    Spell::Bombarda,
    Spell::ArrestoMomentum,
    Spell::Petrificus,
    Spell::Disillusionment,
    // 2026-10-15: HL's Transformation and the utility spells HL slots in its sets.
    Spell::Transformation,
    Spell::Lumos,
    Spell::Reparo,
    Spell::WingardiumLeviosa,
    Spell::Evanesco,
    Spell::Conjuration,
];

/// Drops unknown, unslottable, not-`allowed` and duplicate (within a set) spells.
pub fn sanitize_loadout(sets: &LoadoutSets, allowed: impl Fn(Spell) -> bool) -> (LoadoutSets, u32) {
    let mut out = [[0u8; LOADOUT_SLOTS]; LOADOUT_SETS];
    let mut dropped = 0;
    for (si, set) in sets.iter().enumerate() {
        for (k, &v) in set.iter().enumerate() {
            if v == 0 {
                continue;
            }
            match Spell::from_u8(v) {
                Some(s) if slottable(s) && allowed(s) && !out[si][..k].contains(&v) => out[si][k] = v,
                _ => dropped += 1,
            }
        }
    }
    (out, dropped)
}

pub fn in_loadout(sets: &LoadoutSets, s: Spell) -> bool {
    sets.iter().any(|set| set.contains(&(s as u8)))
}

/// Puts every `allowed` spell that isn't slotted anywhere into the first empty slot (in
/// [`DEFAULT_ORDER`]). Returns how many were added.
pub fn fill_loadout(sets: &mut LoadoutSets, allowed: impl Fn(Spell) -> bool) -> u32 {
    let mut added = 0;
    for s in DEFAULT_ORDER {
        if !allowed(s) || in_loadout(sets, s) {
            continue;
        }
        if let Some(slot) = sets.iter_mut().flat_map(|set| set.iter_mut()).find(|v| **v == 0) {
            *slot = s as u8;
            added += 1;
        }
    }
    added
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_chain_and_finisher() {
        let mut st = CombatState::default();
        let mut t = 100;
        let mut steps = vec![];
        for _ in 0..5 {
            let (step, ns, until) = advance_combo(st.combo_step, st.combo_until, t);
            steps.push(step);
            st.combo_step = ns;
            st.combo_until = until;
            t += 20;
        }
        assert_eq!(steps, vec![0, 1, 2, 3, 0]);
        // A lapsed chain restarts.
        let (_, ns, until) = advance_combo(0, 0, 10);
        assert_eq!(advance_combo(ns, until, 10 + ticks(1.5)).0, 0);
    }

    #[test]
    fn category_combos() {
        assert!(combo(Spell::Accio, None).is_none());
        assert!(combo(Spell::Levioso, Some(Spell::Glacius)).is_none(), "control on control is no combo");
        let c = combo(Spell::Depulso, Some(Spell::Levioso)).unwrap();
        assert!(matches!(c.effect, Some(Effect::Push { speed, .. }) if speed > 11.0));
        assert_eq!(combo(Spell::Confringo, Some(Spell::Glacius)).unwrap().damage_mul, 2.0);
        assert_eq!(combo(Spell::Diffindo, Some(Spell::ArrestoMomentum)).unwrap().damage_mul, COMBO_DAMAGE_MUL.get());
        for s in Spell::ALL {
            let _ = category(s);
        }
    }

    #[test]
    fn loadout_rules() {
        let mut sets: LoadoutSets = [[0; 4]; 4];
        sets[0] = [Spell::Levioso as u8, Spell::Levioso as u8, Spell::BasicCast as u8, 99];
        sets[1] = [Spell::Confringo as u8, 0, 0, 0];
        let (clean, dropped) = sanitize_loadout(&sets, |s| s != Spell::Confringo);
        assert_eq!(dropped, 4);
        assert_eq!(clean[0], [Spell::Levioso as u8, 0, 0, 0]);
        assert_eq!(clean[1], [0; 4]);
        let mut fill = clean;
        let n = fill_loadout(&mut fill, |s| matches!(s, Spell::Levioso | Spell::Accio | Spell::Stupefy));
        assert_eq!(n, 2);
        assert!(in_loadout(&fill, Spell::Accio) && in_loadout(&fill, Spell::Stupefy));
        assert!(!in_loadout(&fill, Spell::Depulso));
    }

    #[test]
    fn hl_timings() {
        // HL ABL_DodgeRoll / BP_ProtegoSpell numbers at our 60 Hz tick.
        assert_eq!(ticks(DODGE_IFRAME_SECS.get()), 45);
        assert_eq!(ticks(DODGE_COOLDOWN.get()), 44);
        assert_eq!(ticks(PROTEGO_PERFECT_SECS.get()), 6);
        assert_eq!(ancient_cost(Spell::AncientFinisher), ANCIENT_SECTION);
        assert_eq!(ancient_cost(Spell::Stupefy), 0.0);
        assert_eq!(fire_ticks(Spell::BasicCast, 0), 16);
        assert_eq!(fire_ticks(Spell::BasicCast, 1), 12);
        assert_eq!(fire_ticks(Spell::Levioso, 0), 20);
        assert_eq!(fire_ticks(Spell::AncientFinisher, 0), 28);
    }

    #[test]
    fn table_is_indexed_by_discriminant() {
        for s in Spell::ALL {
            assert_eq!(s.def().spell, s);
            assert_eq!(Spell::from_u8(s as u8), Some(s));
        }
    }

    #[test]
    fn sweep_hits_capsule() {
        let body = Vec3::new(0.0, FLOAT_HEIGHT, 0.0);
        // Straight through the chest.
        assert!(sweep_hits_character(Vec3::new(-5.0, 1.3, 0.0), Vec3::new(5.0, 1.3, 0.0), 0.15, body).is_some());
        // Passing 1 m to the side.
        assert!(sweep_hits_character(Vec3::new(-5.0, 1.3, 1.0), Vec3::new(5.0, 1.3, 1.0), 0.15, body).is_none());
        // Over the head.
        assert!(sweep_hits_character(Vec3::new(-5.0, 2.5, 0.0), Vec3::new(5.0, 2.5, 0.0), 0.15, body).is_none());
        // Stops short.
        assert!(sweep_hits_character(Vec3::new(-5.0, 1.3, 0.0), Vec3::new(-2.0, 1.3, 0.0), 0.15, body).is_none());
    }

    #[test]
    fn sweep_hits_big_body() {
        // M4b: a bolt at 3 m height passes over a human but hits a 4.2 m troll.
        let body = Vec3::new(0.0, FLOAT_HEIGHT, 0.0);
        let (a, b) = (Vec3::new(-5.0, 3.0, 0.0), Vec3::new(5.0, 3.0, 0.0));
        assert!(sweep_hits_character(a, b, 0.15, body).is_none());
        assert!(sweep_hits_body(a, b, 0.15, body, 0.9, 4.2).is_some());
        // A wolf (1.2 m) is missed at chest height of a human standing behind it.
        assert!(sweep_hits_body(Vec3::new(-5.0, 1.6, 0.0), Vec3::new(5.0, 1.6, 0.0), 0.15, body, 0.55, 1.2).is_none());
    }

    #[test]
    fn cone() {
        assert!(in_cone(Vec3::ZERO, Vec3::NEG_Z, 7.0, 35.0, Vec3::new(1.0, 0.0, -4.0)));
        assert!(!in_cone(Vec3::ZERO, Vec3::NEG_Z, 7.0, 35.0, Vec3::new(4.0, 0.0, -1.0)));
        assert!(!in_cone(Vec3::ZERO, Vec3::NEG_Z, 7.0, 35.0, Vec3::new(0.0, 0.0, -9.0)));
    }

    #[test]
    fn history_rewind() {
        let mut h = PosHistory::default();
        for t in 10..60 {
            h.push(t, Vec3::X * t as f32);
        }
        assert_eq!(h.at(55), Some(Vec3::X * 55.0));
        assert_eq!(h.at(100), Some(Vec3::X * 59.0));
        assert_eq!(h.at(0), Some(Vec3::X * 20.0)); // oldest kept
    }

    #[test]
    fn coloured_shields_break_only_by_matching_category() {
        assert!(shield_breaks(SHIELD_A, Spell::Levioso));
        assert!(!shield_breaks(SHIELD_A, Spell::Confringo));
        assert!(shield_breaks(SHIELD_B, Spell::Depulso));
        assert!(!shield_breaks(SHIELD_B, Spell::Stupefy));
        assert!(shield_breaks(SHIELD_C, Spell::Incendio));
        assert!(!shield_breaks(SHIELD_D, Spell::BasicCast));
        assert!(shield_breaks(SHIELD_BOSS, Spell::AncientFinisher));
        assert_eq!(shield_from_hl("TypeB"), SHIELD_B);
        assert_eq!(shield_from_hl("None"), 0);
    }

    /// 2026-10-15 spell gameplay: HL's per-victim durations, categories, size limits and the
    /// status API the enemy AI and the client read.
    #[test]
    fn hl_victim_durations() {
        assert_eq!(cc_secs(Spell::Levioso, VictimClass::Player, 3.0), 3.0);
        assert_eq!(cc_secs(Spell::Levioso, VictimClass::Character, 3.0), 8.0);
        assert_eq!(cc_secs(Spell::Levioso, VictimClass::Creature, 3.0), 3.5);
        assert_eq!(cc_secs(Spell::Glacius, VictimClass::Character, 3.0), 10.0);
        assert_eq!(cc_secs(Spell::Petrificus, VictimClass::Character, 4.867), 30.0);
        // No HL player column (0): the table's own length stands.
        assert_eq!(cc_secs(Spell::Accio, VictimClass::Player, 0.8), 0.8);
        assert_eq!(cc_secs(Spell::Descendo, VictimClass::Creature, 0.5), 2.0);
        assert_eq!(cc_secs(Spell::Stupefy, VictimClass::Character, 2.0), 2.0);
        assert_eq!(Effect::Lift { up: 6.0, secs: 3.0 }.with_secs(8.0), Effect::Lift { up: 6.0, secs: 8.0 });
        assert_eq!(Effect::Kill.with_secs(3.0), Effect::Kill);
        assert_eq!(Effect::Curse { dps: 2.0, secs: 20.0, writhe: 3.0 }.secs(), Some(20.0));
    }

    #[test]
    fn hl_categories_and_shields() {
        assert_eq!(category(Spell::Expelliarmus), SpellCategory::Damage, "HL `Heavy`");
        assert_eq!(category(Spell::Transformation), SpellCategory::Control, "HL `CC`");
        assert_eq!(category(Spell::Crucio), SpellCategory::Unforgivable);
        assert_eq!(category(Spell::Lumos), SpellCategory::Utility);
        assert!(shield_breaks(SHIELD_C, Spell::Expelliarmus), "red shields break to Heavy spells");
        assert!(shield_breaks(SHIELD_A, Spell::Transformation));
        for s in [Spell::Crucio, Spell::Imperio, Spell::AvadaKedavra] {
            for sh in [SHIELD_A, SHIELD_B, SHIELD_C, SHIELD_D] {
                assert!(shield_breaks(sh, s), "{s:?} breaks shield {sh}");
            }
        }
        assert!(!Spell::AvadaKedavra.def().blockable && Spell::AvadaKedavra.def().breaks_protego, "PlayerShieldBreaker");
        assert!(ends_levitation(Spell::Depulso) && ends_levitation(Spell::Descendo) && !ends_levitation(Spell::BasicCast) && !ends_levitation(Spell::Incendio));
        assert_eq!(size_limit(Spell::Transformation), SizeClass::M);
        assert!(size_of_kind(Some("troll"), false) > size_limit(Spell::Transformation));
        assert!(size_of_kind(None, false) <= size_limit(Spell::Transformation));
    }

    #[test]
    fn unforgivables_locked_by_default_and_utility_routed() {
        for s in [Spell::Crucio, Spell::Imperio, Spell::AvadaKedavra] {
            assert!(s.unforgivable());
            assert!(!player_castable(s), "{s:?} is locked by default");
            assert!(!DEFAULT_ORDER.contains(&s), "never auto-slotted");
        }
        assert!(player_castable(Spell::Transformation) && player_castable(Spell::Levioso));
        assert_eq!(Spell::Lumos.utility(), Some(crate::utility::UtilitySpell::Lumos));
        assert_eq!(Spell::Evanesco.utility(), Some(crate::utility::UtilitySpell::Evanesco));
        assert_eq!(Spell::Levioso.utility(), None);
        for s in Spell::ALL {
            if s.utility().is_some() {
                assert!(slottable(s) && s.def().delivery == Delivery::SelfBuff && s.def().damage == 0.0, "{s:?}");
            }
        }
        assert_eq!(Spell::ALL.len(), SPELL_COUNT);
    }

    #[test]
    fn status_api() {
        let t = 1000;
        let mut st = CombatState { control_until: t + 60, control_since: t - 1, control_spell: Spell::Levioso as u8, stun_until: t + 60, ..default() };
        assert!(st.has(Status::Levitated, t) && st.incapacitated(t) && !st.has(Status::Frozen, t));
        st.control_spell = Spell::Glacius as u8;
        assert!(st.has(Status::Frozen, t) && !st.has(Status::Levitated, t));
        let pulled = CombatState { react_spell: Spell::Accio as u8, react_since: t - 2, react_until: t + 30, knock_until: t + 30, ..default() };
        assert!(pulled.has(Status::Pulled, t) && !pulled.has(Status::KnockedBack, t));
        assert!(pulled.accio_follow_up(t + 31), "landed: the follow-up window is still open");
        assert!(!pulled.accio_follow_up(t + 30 + ticks(ACCIO_FOLLOWUP_SECS.get()) + 1));
        let imp = CombatState { imperio_until: t + 10, imperio_master: 42, ..default() };
        assert_eq!(imp.imperio_master(t), Some(42));
        assert_eq!(imp.imperio_master(t + 10), None);
        assert!(imp.statuses(t).contains(Status::Imperiused) && !imp.incapacitated(t));
        let cursed = CombatState { react_spell: Spell::Crucio as u8, react_until: t + 180, stun_until: t + 180, curse_until: t + 1200, ..default() };
        let set = cursed.statuses(t);
        assert!(set.contains(Status::Tortured) && set.contains(Status::Cursed) && set.contains(Status::Stunned));
        assert!(cursed.statuses(t + 200).contains(Status::Cursed) && !cursed.statuses(t + 200).contains(Status::Tortured));
        assert!(CombatState::default().statuses(t).is_empty());
    }

    #[test]
    fn levitation_rises_then_holds() {
        assert_eq!(levitate_offset(0.0, 0.0), 0.0);
        let top = levitate_offset(LEVIOSO_RISE_SECS.get(), 0.0);
        assert!((top - LEVIOSO_HEIGHT.get()).abs() < 1e-4);
        for k in 0..100 {
            let h = levitate_offset(LEVIOSO_RISE_SECS.get() + k as f32 * 0.1, 0.0);
            assert!((h - LEVIOSO_HEIGHT.get()).abs() <= 0.081, "holds with a small bob: {h}");
        }
        assert!(levitate_vy(0.0, 1.0) > 0.0 && levitate_vy(2.0, 1.0) < 0.0 && levitate_vy(-50.0, 0.0) <= 6.0);
    }

    fn bolt(spell: Spell, target: u64) -> Projectile {
        Projectile { spell, caster: 1, cast_id: 1, origin: Vec3::ZERO, dir: Vec3::NEG_Z, spawn_tick: 100, rewind: 0, flags: 0, target }
    }

    /// Spell feel G1: HL's `ProjectileSpeed` (uu/s ÷ 100).
    #[test]
    fn bolt_speeds_are_hl() {
        if !hl_bolt_speeds() {
            return;
        }
        assert_eq!(bolt(Spell::BasicCast, 0).speed(), 120.0);
        assert_eq!(bolt(Spell::Stupefy, 0).speed(), 120.0);
        assert_eq!(bolt(Spell::Diffindo, 0).speed(), 40.0);
        for s in [Spell::Expelliarmus, Spell::Levioso, Spell::Accio, Spell::Depulso, Spell::Confringo, Spell::ArrestoMomentum, Spell::Glacius, Spell::Descendo, Spell::Bombarda, Spell::Flipendo, Spell::Petrificus, Spell::Transformation] {
            assert_eq!(bolt(s, 0).speed(), 80.0, "{s:?}");
        }
        assert!(legacy_speed(Spell::BasicCast) == Some(60.0) && legacy_speed(Spell::Incendio).is_none());
    }

    /// Spell feel G1/G7: a homing bolt curves onto a target off its line, at no more than HL's
    /// acceleration, at constant speed, and reaches it; a straight bolt would miss.
    #[test]
    fn homing_curves_onto_a_target_within_the_accel_cap() {
        let p = bolt(Spell::Levioso, 7);
        assert!(BoltPath::for_projectile_hl(&bolt(Spell::Levioso, 0)).is_none(), "no target: straight");
        assert!(BoltPath::for_projectile_hl(&bolt(Spell::AncientThrow, 7)).is_none(), "the throw isn't a munition");
        let mut path = BoltPath::for_projectile_hl(&p).expect("homes");
        // 20 m out, 1.2 m to the side (a straight bolt passes wide: no hit). HL's 400 m/s² pulls
        // the bolt in by ~1 m over that flight (UE homing: the acceleration points at the target,
        // so it turns a nearly-on-line bolt gently; it is a magnet, not a guided missile).
        let target = Vec3::new(1.2, 0.0, -20.0);
        assert!(sweep_hits_character(p.pos_at(100.0), p.pos_at(130.0), 0.25, target).is_none());
        let accel = hl_homing_accel(Spell::Levioso).unwrap();
        let dt = 1.0 / TICK_HZ as f32;
        let mut prev_v = path.vel();
        let mut hit = false;
        for t in 101..=130 {
            path.advance_to(&p, t, |_| (Some(target), false));
            let v = path.vel();
            assert!((v.length() - p.speed()).abs() < 1e-3, "constant speed");
            // The velocity change per tick is at most accel·dt (plus the renormalisation).
            assert!((v - prev_v).length() <= accel * dt * 1.01 + 1e-3, "tick {t}: |dv| {} > {}", (v - prev_v).length(), accel * dt);
            prev_v = v;
            // The server's per-tick capsule sweep along the path (the aim point is the chest).
            hit |= sweep_hits_character(path.pos_at(&p, t as f32 - 1.0), path.pos_at(&p, t as f32), 0.25, target - Vec3::Y * 0.35).is_some();
        }
        assert!(hit, "the homing bolt reaches the target");
        assert!(path.pos_at(&p, 103.0).x > 0.0 && path.pos_at(&p, 103.0).x < 0.5, "curves gradually");
        assert!(!path.homing() && path.passed(&p).is_some(), "past the target it stops homing");
        // Beyond the integrated ticks it flies straight on, and range still bounds it.
        let far = path.pos_at(&p, 100.0 + 10_000.0);
        assert!(far.length() <= p.spell.def().range + 1e-2);
    }

    /// Spell feel G1: at HL's 120 m/s a bolt moves 2 m a tick, more than a body is wide; the
    /// per-tick capsule sweep still catches a body that sits between two tick positions.
    #[test]
    fn fast_bolts_do_not_tunnel() {
        let p = bolt(Spell::BasicCast, 0);
        let step = p.speed() / TICK_HZ as f32;
        assert!(step > 2.0 * (CAPSULE_RADIUS + 0.1), "a tick is wider than a body ({step} m)");
        for k in 0..20 {
            // A body centred anywhere between tick positions 10 and 11.
            let z = -(10.0 * step + step * k as f32 / 20.0);
            let body = Vec3::new(0.0, FLOAT_HEIGHT, z) - Vec3::Y * 0.35 + Vec3::Y * 0.35;
            let hits = (101..=130).filter(|t| sweep_hits_character(p.pos_at(*t as f32 - 1.0) + Vec3::Y * 1.2, p.pos_at(*t as f32) + Vec3::Y * 1.2, 0.15, body).is_some()).count();
            assert!(hits >= 1, "body at z {z} was tunnelled through");
        }
    }

    /// Owner 2026-10-20: by default no bolt homes, for any caster: a bolt with a target (a lock /
    /// auto-target) gets no path and flies straight down its cast line past a strafing target.
    #[test]
    fn bolts_fly_straight_by_default() {
        if std::env::var("OPENHL_SPELL_HOMING").is_ok_and(|v| v.trim() == "1") {
            return;
        }
        assert!(!BOLT_HOMING.get());
        for s in [Spell::BasicCast, Spell::Stupefy, Spell::Levioso, Spell::Accio, Spell::Confringo] {
            assert!(homing_accel(s).is_none(), "{s:?}");
            let p = bolt(s, 7);
            assert!(BoltPath::for_projectile(&p).is_none(), "{s:?} has no homing path");
            // A target strafing across the line: the bolt's position is the straight line.
            assert_eq!(bolt_pos(&p, None, 110.0), p.pos_at(110.0));
        }
        // HL's speeds are kept (Basic Cast / Stupefy 120 m/s).
        assert_eq!(bolt(Spell::BasicCast, 7).speed(), 120.0);
    }

    /// PvP: a roll (dodge i-frames) ends the homing for good; out of range it doesn't steer.
    #[test]
    fn homing_is_evadable_and_bounded() {
        let p = bolt(Spell::BasicCast, 7);
        let target = Vec3::new(4.0, 0.0, -25.0);
        let mut path = BoltPath::for_projectile_hl(&p).unwrap();
        path.advance_to(&p, 103, |_| (Some(target), false));
        let v = path.vel();
        path.advance_to(&p, 104, |_| (Some(target), true));
        assert!(!path.homing());
        path.advance_to(&p, 120, |_| (Some(target), false));
        assert_eq!(path.vel(), v, "no steering after the roll");
        // A target beyond HL's homing distance is not steered at.
        let mut far = BoltPath::for_projectile_hl(&p).unwrap();
        far.advance_to(&p, 110, |_| (Some(Vec3::new(30.0, 0.0, -200.0)), false));
        assert_eq!(far.vel(), Vec3::NEG_Z * p.speed());
        // The same inputs give the same path on every peer.
        let mut a = BoltPath::for_projectile_hl(&p).unwrap();
        let mut b = BoltPath::for_projectile_hl(&p).unwrap();
        a.advance_to(&p, 115, |t| (Some(target + Vec3::X * t as f32 * 0.05), false));
        for t in 101..=115 {
            b.advance_to(&p, t, |t| (Some(target + Vec3::X * t as f32 * 0.05), false));
        }
        assert_eq!(a, b, "tick-by-tick and batched integration agree");
    }

    /// Protocol 002a: the cast's target and the bolt's survive postcard (lightyear's wire format).
    #[test]
    fn cast_and_bolt_targets_round_trip() {
        let c = CastSpell { spell: Spell::Glacius, cast_id: 9, aim_dir: Vec3::NEG_Z, view_tick: 1234, target: 0xE5_0000_0000_0042 };
        assert_eq!(postcard::from_bytes::<CastSpell>(&postcard::to_allocvec(&c).unwrap()).unwrap(), c);
        let p = Projectile { flags: Projectile::REFLECTED, ..bolt(Spell::Stupefy, 77) };
        assert_eq!(postcard::from_bytes::<Projectile>(&postcard::to_allocvec(&p).unwrap()).unwrap(), p);
    }

    /// Protocol 002c: the impact normal survives postcard, and packs to within one quantum.
    #[test]
    fn spell_fx_normal_round_trips() {
        let n = Vec3::new(0.3, 0.8, -0.52).normalize();
        let fx = SpellFx { kind: FxKind::Impact, spell: Spell::Stupefy, caster: 3, cast_id: 4, target: None, pos: Vec3::new(1.0, 2.0, 3.0), dir: Vec3::NEG_Z, tick: 77, amount: 0.0, normal: SpellFx::NO_NORMAL }
            .with_normal(Some(n));
        let back = postcard::from_bytes::<SpellFx>(&postcard::to_allocvec(&fx).unwrap()).unwrap();
        assert_eq!(back, fx);
        let got = back.normal().expect("a normal");
        assert!(got.dot(n) > 0.9995, "{got} vs {n}");
        assert!((got.length() - 1.0).abs() < 1e-5);
        // Axis normals are exact; none stays none; junk packs to none.
        assert_eq!(fx.with_normal(Some(Vec3::Y)).normal(), Some(Vec3::Y));
        assert_eq!(fx.with_normal(Some(Vec3::NEG_X)).normal(), Some(Vec3::NEG_X));
        assert_eq!(fx.with_normal(None).normal(), None);
        assert_eq!(SpellFx::pack_normal(Some(Vec3::ZERO)), SpellFx::NO_NORMAL);
        assert_eq!(SpellFx::pack_normal(Some(Vec3::NAN)), SpellFx::NO_NORMAL);
        // Unnormalised input is normalised before quantising.
        assert_eq!(SpellFx::pack_normal(Some(Vec3::X * 40.0)), [127, 0, 0]);
        // Three bytes on the wire, with or without a normal.
        assert_eq!(postcard::to_allocvec(&fx.normal).unwrap().len(), 3);
        assert_eq!(postcard::to_allocvec(&fx).unwrap().len(), postcard::to_allocvec(&fx.with_normal(None)).unwrap().len());
    }

    /// Protocol 002c: the body normal is the capsule's outward side at the struck point.
    #[test]
    fn body_hit_normal_faces_out_of_the_capsule() {
        let body = Vec3::new(5.0, FLOAT_HEIGHT, 0.0);
        // Struck on its +X side at chest height: the normal points +X, level.
        let at = body + Vec3::new(CAPSULE_RADIUS + 0.1, 0.1, 0.0);
        let n = character_hit_normal(at, Vec3::NEG_X, body).unwrap();
        assert!(n.distance(Vec3::X) < 1e-4, "{n}");
        // Over the head: up.
        let top = body - Vec3::Y * FLOAT_HEIGHT + Vec3::Y * (CHARACTER_HEIGHT + 0.2);
        assert!(character_hit_normal(top, Vec3::NEG_Y, body).unwrap().y > 0.99);
        // On the axis with no direction: no normal.
        let feet = body - Vec3::Y * FLOAT_HEIGHT;
        assert_eq!(body_hit_normal(feet + Vec3::Y * 1.0, Vec3::ZERO, body, 0.4, 1.8), None);
        // A bolt from -Z hitting a body: the normal faces back at the shooter.
        let (a, b) = (Vec3::new(5.0, 1.2, -10.0), Vec3::new(5.0, 1.2, 10.0));
        let s = sweep_hits_character(a, b, 0.1, body).unwrap();
        let n = character_hit_normal(a + (b - a) * s, Vec3::Z, body).unwrap();
        assert!(n.z < -0.99, "{n}");
        // Off centre (0.3 m to the right): the entry normal leans that way, still facing the shooter.
        let (a2, b2) = (Vec3::new(5.3, 1.2, -10.0), Vec3::new(5.3, 1.2, 10.0));
        let s2 = sweep_hits_character(a2, b2, 0.1, body).unwrap();
        let n2 = character_hit_normal(a2 + (b2 - a2) * s2, Vec3::Z, body).unwrap();
        assert!(n2.z < -0.3 && n2.x > 0.3, "{n2}");
    }

    /// Spell feel G2: no mana by default (HL); the costs are dormant data.
    #[test]
    fn no_mana_by_default() {
        if std::env::var("OPENHL_SPELL_MANA").is_ok_and(|v| v == "1") {
            return;
        }
        for s in Spell::ALL {
            assert_eq!(mana_cost(s), 0.0, "{s:?}");
        }
        assert!(Spell::Confringo.def().mana > 0.0, "the table's costs are kept (dormant)");
        // HL `CooldownTime`s.
        for (s, cd) in [(Spell::Levioso, 8.0), (Spell::Accio, 8.0), (Spell::Depulso, 10.0), (Spell::Flipendo, 5.0), (Spell::Glacius, 10.0), (Spell::ArrestoMomentum, 15.0), (Spell::Diffindo, 15.0), (Spell::Confringo, 10.0), (Spell::Incendio, 8.0), (Spell::Expelliarmus, 10.0), (Spell::Descendo, 10.0), (Spell::Petrificus, 10.0), (Spell::Bombarda, 15.0)] {
            assert_eq!(s.def().cooldown, cd, "{s:?}");
        }
    }

    #[test]
    fn npc_fx_ids_are_tagged_and_stable() {
        let a = npc_fx_id("Student_Gryffindor_04");
        assert!(is_npc_fx_id(a) && !is_npc_fx_id(1234) && !crate::enemy::is_creature_id(a));
        assert_eq!(a, npc_fx_id("Student_Gryffindor_04"));
        assert_ne!(a, npc_fx_id("Student_Gryffindor_05"));
    }
}
