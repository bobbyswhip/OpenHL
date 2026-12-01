//! M4b enemies & wildlife (docs/design/M4b-enemies.md): the replicated description of a
//! server-spawned creature, shared by the server (AI, authority) and the client (mesh,
//! animation set, enemy health bar). Renderer-free and network-free (registration is in
//! [`crate::net`]).
//!
//! - **Enemies** (`hostile`) are ordinary `Character` bodies the server drives through
//!   `PlayerInput`, with the M6 combat components (`PlayerId`, `Vitals`, `CombatState`,
//!   `Cooldowns`) so the same projectiles, lag-compensated hits, crowd control and Protego
//!   apply to them as to players.
//! - **Wildlife** is a cheap kinematic agent (no physics body): replicated position +
//!   [`Creature`] + [`CreatureState`] only.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::movement::{CAPSULE_RADIUS, CHARACTER_HEIGHT};

/// What a server-spawned creature is. Replicated once.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Creature {
    /// Art key: the client's creature table entry (mesh + anim set), e.g. `troll`.
    pub kind: String,
    /// HL row id (`EnemyDefinition.EnemyID` / `CreatureDefinition`), e.g. `DW_Poacher_Grunt`.
    pub def: String,
    /// Mesh variant within the kind (clamped by the client).
    pub variant: u8,
    /// Enemy (fights players) or wildlife (never does).
    pub hostile: bool,
    /// HL `EnemyDefinition.Level` (the enemy UI's level badge).
    pub level: u8,
    /// Full health (`Vitals::hp` counts down from this).
    pub max_hp: f32,
}

/// What the AI is doing (enemy UI + animation). Replicated on change.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Patrol,
    /// Noticed someone: turning / roaring before engaging.
    Alert,
    Engage,
    /// Breaking off (low health) to regroup, or wildlife running away.
    Flee,
    /// Walking back to its spawn (lost the target / leashed).
    Return,
    Defeated,
}

#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct CreatureState {
    pub phase: Phase,
    /// The current melee / special attack (index into the kind's attack list on the
    /// client's creature table), started when `action_seq` changed.
    pub action: u8,
    pub action_seq: u8,
    /// Wildlife in the air (owls).
    pub flying: bool,
    /// HL's attack telegraph ("spidey sense", `VFX_NS_AttackInd_Enemy` `User.EstimatedTime`): time
    /// from the start of the current action (`action_seq`) to its hit or the spell's arrival, in
    /// centiseconds; 0 = no telegraph (a taunt, a reaction). Protocol 0024.
    pub windup_cs: u8,
    /// `CS_*` bits describing the current action. Protocol 0024.
    pub flags: u8,
}

/// [`CreatureState::flags`]: HL's red attack (`EnemyAttackData.UnblockableByPlayer`): dodge, don't block.
pub const CS_UNBLOCKABLE: u8 = 1;
/// [`CreatureState::flags`]: the action is a spell wind-up (the wand cast itself plays from the
/// server's `SpellFx` when it leaves the wand, so a wand-carrying kind shows no extra overlay).
pub const CS_CAST: u8 = 2;
/// [`CreatureState::flags`]: getting up / recovering after crowd control (HL `GetUpTimeSinceLastAttack`).
pub const CS_RECOVER: u8 = 4;
/// [`CreatureState::flags`]: apparating (HL `ABL_DW_ApparateOut` → `ApparateIn`): the body is gone
/// (not drawn, not hittable) until the bit clears at its new spot. The client plays HL's
/// disapparate effect on the rising edge and the apparate effect on the falling one. No wire
/// change (a new bit in an existing byte; 2026-10-15 enemy AI).
pub const CS_HIDDEN: u8 = 8;
/// [`CreatureState::flags`]: under a goblin mage's damage buff (HL `NpcDamageBuff`,
/// `VFX_NS_Goblin_Corrupted_Buff_Target` on the head). Persistent: it survives the per-action resets.
pub const CS_BUFFED: u8 = 16;
/// [`CreatureState::flags`]: lying in wait (2026-10-15 creature gap pass): a buried inferius (not
/// drawn until it rises with HL's `Inf_BM_Spawn_Ground_Stand_01`) or a dugbog hidden in its
/// camouflage pose (HL `Dgbg_Cmbt_Hide`, the client's held `hide` overlay). Cleared when it emerges /
/// ambushes. No wire change (a new bit in an existing byte). `OPENHL_INFERI_EMERGE=0` /
/// `OPENHL_DUGBOG_HIDE=0` on the server: never set.
pub const CS_LURK: u8 = 32;
/// A creature lying in wait (`CS_LURK`): not a target for lock-on, the crosshair's soft aim or
/// creature collision proxies until it is revealed (`OPENHL_LURK_TARGETS=1` on a client: targetable
/// as before).
pub fn lurking(cs: Option<&CreatureState>) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cs.is_some_and(|s| s.flags & CS_LURK != 0) && !*ON.get_or_init(|| std::env::var("OPENHL_LURK_TARGETS").is_ok_and(|v| v == "1"))
}
/// The [`CreatureState::flags`] bits that describe a state rather than the current action.
pub const CS_PERSIST: u8 = CS_BUFFED;

/// `CreatureState::action` for HL's apparate-out (`Hu_Travel_Apparate_Out`); the client's overlay
/// `apparate_out`.
pub const ACTION_APPARATE_OUT: u8 = 10;
/// ... and apparate-in (`DW_Cmbt_Spawn_Apparate_In`), overlay `apparate_in`.
pub const ACTION_APPARATE_IN: u8 = 11;
/// A counter-attack dodge-roll to the left / right (HL `ABL_*_Counter_RollAttack_Left/Right`),
/// overlays `counter_l` / `counter_r`.
pub const ACTION_COUNTER_L: u8 = 12;
pub const ACTION_COUNTER_R: u8 = 13;
/// A forward counter / retaliation cast (HL `ABL_DarkWizard_Counter_Attack_Fwd/_Retaliate`), overlay
/// `counter_fwd`.
pub const ACTION_COUNTER_FWD: u8 = 14;
/// A goblin mage's ally buff (HL `ABL_Goblin_Attack_Buff`, `Gob_Wrlk_Cmbt_BuffOthers`), overlay `buff`.
pub const ACTION_BUFF: u8 = 15;
/// An acromantula's summon call (HL `ABL_Spider_Attack_Summon`, `SPD_Cmbt_Atk_Spawn`), overlay `summon`.
pub const ACTION_SUMMON: u8 = 16;
/// A spiderling hatching (HL `ABL_Spider_Spawn_Baby` `BirthSpawn`, `SPD_Cmbt_Atk_Egg_Spawn_A`),
/// overlay `spawn`; the client also bursts HL's egg sac there.
pub const ACTION_SPAWN: u8 = 17;
/// A spider digs in (HL `ABL_Spider_Attack_BurrowStrike`, `SPD_Cmbt_Atk_Burrow_Start`), overlay
/// `burrow`; it travels hidden (`CS_HIDDEN`) and bursts out under its target.
pub const ACTION_BURROW: u8 = 18;
/// ... and bursts out (`SPD_Cmbt_Atk_Burrow_Strike`), overlay `burrow_strike`.
pub const ACTION_BURROW_STRIKE: u8 = 19;
/// A buried inferius rises out of the ground (HL `Inf_BM_Spawn_Ground_Stand_01`), overlay `emerge`.
pub const ACTION_EMERGE: u8 = 20;

/// The client overlay for a special (non-attack) action, if `action` is one.
pub fn special_overlay(action: u8) -> Option<&'static str> {
    Some(match action {
        ACTION_APPARATE_OUT => "apparate_out",
        ACTION_APPARATE_IN => "apparate_in",
        ACTION_COUNTER_L => "counter_l",
        ACTION_COUNTER_R => "counter_r",
        ACTION_COUNTER_FWD => "counter_fwd",
        ACTION_BUFF => "buff",
        ACTION_SUMMON => "summon",
        ACTION_SPAWN => "spawn",
        ACTION_BURROW => "burrow",
        ACTION_BURROW_STRIKE => "burrow_strike",
        ACTION_EMERGE => "emerge",
        _ => return None,
    })
}

impl CreatureState {
    /// Whether the enemy UI shows: HL draws an enemy's bar once it is in a fight.
    pub fn in_combat(&self) -> bool {
        matches!(self.phase, Phase::Alert | Phase::Engage | Phase::Flee)
    }
    /// The current action's telegraph lead (s), if it has one.
    pub fn windup_secs(&self) -> Option<f32> {
        (self.windup_cs > 0).then(|| self.windup_cs as f32 / 100.0)
    }
}

/// Enemy combat barks (HL's `VO_Enemy_*` dialogue events: spotting, taunts, an ally down, ...;
/// docs/design/enemies.md "Combat voice"). Separate from the parked ambient NPC chatter
/// (`ambient::npc_chatter_enabled`): on unless `OPENHL_COMBAT_BARKS=0`, on the server (nobody gets a
/// bark) and on a client (none is played) alike.
pub fn combat_barks_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_COMBAT_BARKS").map_or(true, |v| v != "0"))
}

/// Hit volume of a body that isn't human-sized (a troll): projectiles and cones test
/// this capsule instead of the standard character one. Server only.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct HitBody {
    pub radius: f32,
    pub height: f32,
}

impl Default for HitBody {
    fn default() -> Self {
        Self { radius: CAPSULE_RADIUS + 0.1, height: CHARACTER_HEIGHT }
    }
}

/// Client-facing creature tunables (synced to clients: `scope = Predicted`).
pub mod tuning {
    crate::tunables! {
        prefix = "enemy";
        /// Clients give every hostile creature in view a kinematic collision proxy (its server
        /// capsule at its latest replicated position), so walking into an enemy is predicted as
        /// blocked instead of passing through and being corrected by a rollback
        /// (`client::net::creature_proxy`). Off: no creature collision on clients. Off by default
        /// (experimental in 0.1.0: not yet A/B tested in a windowed run).
        #[prop(scope = Predicted)]
        pub static CLIENT_PROXIES: bool = false;
    }
}

/// The body (movement capsule and hit volume) of a creature of `kind`; `large` is HL's `Large`
/// size class (`EnemyDefinition` size column), which only spiders use (the venomous tanks).
/// The server's spawn table and the client's creature collision proxies
/// (`client::net::creature_proxy`) both read this, so the client predicts against the same capsule
/// the server simulates.
pub fn hit_body_for(kind: &str, large: bool) -> HitBody {
    match kind {
        "troll" => HitBody { radius: 0.9, height: 4.2 },
        "wolf" => HitBody { radius: 0.55, height: 1.2 },
        "spider" if large => HitBody { radius: 1.0, height: 1.4 },
        "spider" => HitBody { radius: 0.7, height: 1.0 },
        // SpiderAccromantula is HL's `XLarge` spider: a bigger hit volume than any `spider` kind.
        "acromantula" => HitBody { radius: 1.3, height: 1.8 },
        // HL `Small` (`SpiderVenomousBaby` / `SpiderWoodlouseBaby`, 2 hp): the acromantula's and
        // the egg sacs' hatchlings.
        "spiderling" => HitBody { radius: 0.35, height: 0.6 },
        // HL `Large`, squat amphibian.
        "dugbog" => HitBody { radius: 0.9, height: 1.1 },
        // A lumbering stone golem (HL `XLarge`): bigger than a troll's hitbox.
        "tombprotector_boss" => HitBody { radius: 1.0, height: 3.8 },
        // HL `Large` (220 hp, double the grunt's).
        "tombprotector_minion" => HitBody { radius: 0.7, height: 2.2 },
        "goblin_ranrok" => HitBody { radius: 0.55, ..HitBody::default() },
        // A wild adult Graphorn (2026-10-15 hostile beasts): HL `SK_Graphorn`, a bull-sized quadruped.
        "graphorn" => HitBody { radius: 1.0, height: 2.4 },
        _ if kind.starts_with("goblin") => HitBody { radius: 0.4, ..HitBody::default() },
        _ => HitBody::default(),
    }
}

/// The client's guess at [`hit_body_for`]'s `large` from the replicated [`Creature::def`]: the
/// size column isn't on the wire, and HL's only `Large` spiders are the `*Tank` rows.
pub fn large_from_def(def: &str) -> bool {
    def.to_ascii_lowercase().contains("tank")
}

/// Combat faction (server only): same-faction creatures never hurt each other, and
/// players are hostile to every enemy faction.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Faction {
    DarkWizards,
    Beasts,
    Spiders,
    Trolls,
    Goblins,
    Undead,
    /// Tomb/Pensieve Protectors (docs/design/enemies.md §7): animated stone/golem guardians,
    /// allied with nothing — hostile to every other faction and to players alike.
    Guardians,
}

/// [`PlayerId`](crate::combat::PlayerId)s of server creatures carry this tag in their top
/// byte (client peer ids are random; a collision would need the same 56 random bits).
pub const CREATURE_ID_TAG: u64 = 0xE4 << 56;

pub fn is_creature_id(id: u64) -> bool {
    id >> 56 == CREATURE_ID_TAG >> 56
}

/// The name the server gives an enemy body of HL class `id` when nothing names it (`PlayerName`); a
/// world boss's own name differs, which is how the client tells it (rc102).
/// `DW_Poacher_Grunt` → `Poacher Grunt`; `Troll_Forest` → `Forest Troll`; `SpiderVenomousTank` → `Venomous Spider Tank`.
pub fn default_name(id: &str) -> String {
    let s = id.strip_prefix("DW_").unwrap_or(id);
    if let Some(rest) = s.strip_prefix("Troll_") {
        return format!("{} Troll", rest.replace('_', " "));
    }
    let mut out = String::new();
    for part in s.split('_') {
        for (i, ch) in part.chars().enumerate() {
            if i > 0 && ch.is_uppercase() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push(ch);
        }
        out.push(' ');
    }
    let out = out.trim().replace("Spider Venomous", "Venomous Spider").replace("Spider Woodlouse", "Woodlouse Spider");
    // HL's own id misspells "Acromantula" with two Cs; the in-game name has one.
    if out == "Spider Accromantula" {
        "Acromantula".to_owned()
    } else if out == "Spider Accromantula Corrupted" {
        "Corrupted Acromantula".to_owned()
    } else {
        out
    }
}

/// Server: the [`PlayerId`](crate::combat::PlayerId) of whoever last hurt this creature
/// (aggro on damage, the loot hook's credit).
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LastAttacker(pub u64);

/// `CreatureState::action` for a taunt / roar (attack actions are 0..).
pub const ACTION_TAUNT: u8 = 9;

/// Where to aim at a creature of `kind`, above its body origin (m): chest height for the
/// crosshair's soft-aim and the bots (a troll's chest is 2.5 m up, a wolf's at the knee).
pub fn aim_height(kind: &str) -> f32 {
    match kind {
        "troll" => 1.6,
        "tombprotector_boss" => 1.4,
        "acromantula" | "graphorn" => 0.6,
        "wolf" | "spider" | "deer" | "dugbog" => -0.25,
        "spiderling" => -0.55,
        "rabbit" | "cat" | "squirrel" | "rat" | "chicken" | "grouse" | "purpletoad" => -0.7,
        _ => 0.35,
    }
}

/// Radius (m) of a sphere around a creature of `kind` (centred ~0.9 m above its body origin),
/// for screen-size decisions on the client — mesh LOD, animation update rate. 1.1 is the human
/// default `net::npcs` was tuned with.
pub fn body_radius(kind: &str) -> f32 {
    match kind {
        "troll" => 2.8,
        "train_engine" | "train_coal" | "train_cart" => 12.0,
        "tombprotector_boss" => 2.6,
        "acromantula" | "tombprotector_minion" | "graphorn" => 1.8,
        "dugbog" | "wolf" | "spider" => 1.4,
        "rabbit" | "cat" | "owl" | "squirrel" | "rat" | "chicken" | "grouse" | "purpletoad" | "spiderling" => 0.5,
        _ => 1.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 2026-10-15 enemy-AI actions and flags: distinct, clear of the attack range (0..9) and of
    /// the taunt, and each special action has its overlay.
    #[test]
    fn special_actions_and_flags() {
        let specials = [ACTION_APPARATE_OUT, ACTION_APPARATE_IN, ACTION_COUNTER_L, ACTION_COUNTER_R, ACTION_COUNTER_FWD, ACTION_BUFF, ACTION_SUMMON, ACTION_SPAWN, ACTION_BURROW, ACTION_BURROW_STRIKE, ACTION_EMERGE];
        for (i, a) in specials.iter().enumerate() {
            assert!(*a > ACTION_TAUNT && special_overlay(*a).is_some(), "{a}");
            assert!(!specials[i + 1..].contains(a));
        }
        assert_eq!(special_overlay(0), None);
        assert_eq!(special_overlay(ACTION_TAUNT), None);
        let flags = [CS_UNBLOCKABLE, CS_CAST, CS_RECOVER, CS_HIDDEN, CS_BUFFED, CS_LURK];
        assert_eq!(flags.iter().fold(0u8, |a, f| a | f).count_ones(), flags.len() as u32, "one bit each");
        assert_eq!(CS_PERSIST & (CS_UNBLOCKABLE | CS_CAST | CS_RECOVER | CS_HIDDEN), 0);
        assert!(hit_body_for("spiderling", false).radius < hit_body_for("spider", false).radius);
    }

    /// Lying in wait hides a creature from targeting; everything else stays targetable.
    #[test]
    fn lurking_creatures_are_not_targets() {
        assert!(lurking(Some(&CreatureState { flags: CS_LURK, ..default() })));
        assert!(!lurking(Some(&CreatureState { flags: CS_UNBLOCKABLE | CS_BUFFED, ..default() })));
        assert!(!lurking(None), "players have no CreatureState");
    }
}
