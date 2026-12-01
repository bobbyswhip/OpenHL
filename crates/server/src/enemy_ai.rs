//! HL's enemy combat rules for the M4b brain (`enemies.rs`; docs/design/enemies.md "Combat AI"):
//! the data-driven parts, kept apart from the ECS so they can be unit-tested.
//!
//! - **Attack tickets** (HL `EnemyAttackParams` / `EnemySubtypeData` / `EnemyTicketCooldownScale`,
//!   each attack's `EnemyAttackData.AttackTicket`): a target hands out at most `NumTickets`
//!   concurrent attacks (+`AttackedTicketsAdd` for the enemy it is fighting back against), at most
//!   `TicketsPerAttacker[n]` of one ticket type with `n` enemies on it; after its attack the holder
//!   rests from that type `TicketCooldownMin..Max` × the cooldown scale for `n` attackers (and the
//!   type rests for everyone its `TypeCooldown`/`GroupCooldown`). That is HL's turn-taking: a pack
//!   of dark wizards trades shots one after another instead of all at once, the rest hold and flank.
//!   Conditional tickets (`ConditionGameplayTag`) gate follow-ups: `TargetInCC` (a grunt's Levioso
//!   juggle only on a target already crowd-controlled), `TargetLevitated`.
//! - **Perception** (HL `DA_Default_TargetSense`): sight cone 70°, 30 m, instant inside 9 m;
//!   hearing 6 m (instant 3 m); awareness builds up over [`AWARE_MAX_S`] at the edge of sight
//!   (HL's `FC_EnterAwareRate` curve is not decoded: linear in distance); half-way it is "sensed
//!   something" (alert + look), full is aggro. Memory: [`REMEMBER_S`] (HL `FOVAndHearingTime` 8 s).
//! - **Positioning** (HL `EnemyCombatPositioningParams` / `EnemyAgilityParams`): attackers of one
//!   target fan out around it ([`slot_angle_deg`]: HL's `AttackAngle` ±120°), keep
//!   `TooCloseTeammateLowerDist` from each other, and re-pick a spot with the agility `MoveChance`.
//! - **Status** (the spell-gameplay agent's `CombatState::incapacitated` / `imperio_master`): a
//!   crowd-controlled body does nothing, then gets up (HL `GetUpTimeSinceLastAttack`) with a chance
//!   to raise its guard (`GetupCounterVsShieldChance`).
//! - **Counters** (HL `CounterAttack*` rows, `EnemyDefenseParams` counter columns; docs/design/
//!   enemies.md §17): deflects in a row ([`Guard`]) earn a dodge-roll / retaliation / apparate
//!   counter ([`pick_counter`]); hits in a short window ([`escape_due`]) an escape. Apparate landing
//!   spots: [`apparate_spots`].
//!
//! Every behaviour here has its own `enemy.ai_*` switch, and `OPENHL_ENEMY_AI=legacy` turns them all
//! off (the pre-2026-10-15 brain).

use std::collections::HashMap;

use bevy::prelude::*;
use rusqlite::{Connection, types::ValueRef};
use shared::combat::CombatState;

/// `enemy.*` AI properties (docs/properties/enemy.md).
pub mod tuning {
    shared::tunables! {
        prefix = "enemy";
        /// HL's attack tickets: enemies on one target take turns (EnemyAttackParams). Off: every
        /// enemy attacks on its own tempo (the old brain).
        #[prop()]
        pub static AI_TICKETS: bool = true;
        /// HL's target sense (sight cone, hearing, awareness build-up, memory). Off: aggro range +
        /// line of sight only (the old brain).
        #[prop()]
        pub static AI_PERCEPTION: bool = true;
        /// Enemy spells wind up (with the attack telegraph) before they leave the wand. Off: instant.
        #[prop()]
        pub static AI_CAST_WINDUP: bool = true;
        /// Crowd control pauses the brain (no attacks, swings or shields while stunned, levitated,
        /// frozen, transformed...), then the body gets up and may raise its guard. Off: the brain
        /// ignores crowd control (only the movement gate applies).
        #[prop()]
        pub static AI_STATUS: bool = true;
        /// Attackers of one target fan out around it and keep apart (flanking). Off: everyone
        /// strafes on the line to the target.
        #[prop()]
        pub static AI_FLANK: bool = true;
        /// Difficulty row of HL's `EnemySubtypeData` (0 easy, 1 medium, 2 hard): concurrent attacks
        /// a target hands out (dark wizards: 1 / 2 / 3).
        #[prop(min = 0.0, max = 2.0)]
        pub static AI_DIFFICULTY: u32 = 1;
        /// HL target sense: sight distance (DA_Default_TargetSense `Distance` 3000 cm).
        #[prop(unit = "m", min = 0.0)]
        pub static SIGHT_M: f32 = 30.0;
        /// HL target sense: half-angle of the sight cone (`FOV` 70).
        #[prop(unit = "deg", min = 0.0, max = 180.0)]
        pub static SIGHT_FOV_DEG: f32 = 70.0;
        /// HL target sense: seen inside this, a player is noticed at once (`DistanceInstant` 900 cm).
        #[prop(unit = "m", min = 0.0)]
        pub static SIGHT_INSTANT_M: f32 = 9.0;
        /// HL target sense: heard (any direction, no sight needed) inside this (`HearingRadius` 600 cm).
        #[prop(unit = "m", min = 0.0)]
        pub static HEARING_M: f32 = 6.0;
        /// HL target sense: heard at once inside this (`HearingRadiusInstant` 300 cm).
        #[prop(unit = "m", min = 0.0)]
        pub static HEARING_INSTANT_M: f32 = 3.0;
        /// Seconds of being seen at the edge of sight before an enemy is fully aware (closer is faster).
        #[prop(unit = "s", min = 0.1)]
        pub static AWARE_MAX_S: f32 = 2.5;
        /// A target out of sight and earshot this long is lost (HL `FOVAndHearingTime` 8 s).
        #[prop(unit = "s", min = 0.0)]
        pub static REMEMBER_S: f32 = 8.0;
        /// Wind-up of an ordinary enemy spell (telegraphed) before it leaves the wand.
        #[prop(unit = "s", min = 0.0)]
        pub static CAST_WINDUP_S: f32 = 0.55;
        /// Wind-up of a heavy / red (unblockable) enemy spell.
        #[prop(unit = "s", min = 0.0)]
        pub static CAST_WINDUP_HEAVY_S: f32 = 0.9;
        /// Multiplier on HL's get-up time after crowd control (`EnemyDefenseParams.GetUpTimeSinceLastAttack`,
        /// 1 s for most enemies): the body stands there recovering, then acts. 0 = no recovery pause.
        #[prop(min = 0.0)]
        pub static RECOVER_MUL: f32 = 1.0;
        /// Chance that a hit during a (non-boss) wind-up staggers it off (HL hit reactions).
        #[prop(min = 0.0, max = 1.0)]
        pub static HIT_INTERRUPT_CHANCE: f32 = 0.35;
        /// Fan step between attackers of one target (HL `MoveChanceStartAngle` 30-60).
        #[prop(unit = "deg", min = 0.0, max = 120.0)]
        pub static FLANK_STEP_DEG: f32 = 40.0;
        /// HL's counter-attacks (`EnemyAttackData` `CounterAttack*` rows): after
        /// `EnemyDefenseParams.CounterAttackDeflectLimit` of the player's attacks in a row are
        /// deflected by its Protego / coloured shield, an enemy answers with a dodge-roll cast, a
        /// retaliation or an apparate-and-cast; captains and bosses hit `EscapeHitLimit` times inside
        /// `EscapeHitTime` apparate away and fire their large attack. Off: no counters.
        #[prop()]
        pub static AI_COUNTERS: bool = true;
        /// Dark wizards apparate (HL `ABL_DW_ApparateOut/In`, `bCanApparateToMove`): counters and
        /// escapes, Rookwood's apparate attack, and a hop when stuck. Off: they never teleport.
        #[prop()]
        pub static AI_APPARATE: bool = true;
        /// Goblin mages buff nearby goblins' damage (HL `Goblin_Attack_Buff`, `NpcDamageBuff`). Off: no buffs.
        #[prop()]
        pub static AI_BUFFS: bool = true;
        /// Acromantulas summon spiderlings (HL `Spider_Attack_Summon`) and destroyed spider egg sacs
        /// hatch them (HL `BP_EggSackA.SpawnEnemySpiders`). Off: neither.
        #[prop()]
        pub static AI_SUMMONS: bool = true;
        /// A counter-attack's cast deals its own HL damage (the `CounterAttack*` row's `DamageLevel` →
        /// `EnemyDamageLevels` × 0.5 × the group scale: `Dmg3_Moderate_1Low` 27.5, `CounterAttackEscape`
        /// `Dmg4_Large_1Low` 37.5), like the enemy's other attacks. Off: the player spell table's damage
        /// (before 2026-10-30). `OPENHL_COUNTER_HL_DAMAGE=0` turns it off at boot.
        #[prop()]
        pub static COUNTER_HL_DAMAGE: bool = !std::env::var("OPENHL_COUNTER_HL_DAMAGE").is_ok_and(|v| v.trim() == "0");
        /// A counter's cast leaves the wand this long after its roll / turn starts (HL's counters
        /// fire mid-animation; a short, red-capable telegraph).
        #[prop(unit = "s", min = 0.0)]
        pub static COUNTER_WINDUP_S: f32 = 0.35;
        /// A deflect-counter is only answered within this long of the last deflect.
        #[prop(unit = "s", min = 0.0)]
        pub static COUNTER_WINDOW_S: f32 = 1.5;
        /// Apparate: the disapparate (`Hu_Travel_Apparate_Out`) plays this long before the body vanishes.
        #[prop(unit = "s", min = 0.0)]
        pub static APPARATE_OUT_S: f32 = 0.4;
        /// Apparate: how long the body is gone between its two spots.
        #[prop(unit = "s", min = 0.1)]
        pub static APPARATE_TRAVEL_S: f32 = 0.6;
        /// Apparate: a hop lands between these distances (m) from the target, around it.
        #[prop(unit = "m", min = 1.0)]
        pub static APPARATE_MIN_M: f32 = 7.0;
        /// Apparate: the far end of a hop's distance from the target.
        #[prop(unit = "m", min = 1.0)]
        pub static APPARATE_MAX_M: f32 = 14.0;
        /// A dark wizard that can't make progress toward its spot for this long apparates there.
        #[prop(unit = "s", min = 0.0)]
        pub static APPARATE_STUCK_S: f32 = 2.5;
        /// Rest between one body's apparate hops that aren't counters (s).
        #[prop(unit = "s", min = 0.0)]
        pub static APPARATE_COOLDOWN_S: f32 = 8.0;
        /// Goblin mage buff: how long it lasts (HL `NpcFxTimers.DamageBuff.TimeStart` 30 s).
        #[prop(unit = "s", min = 0.0)]
        pub static GOBLIN_BUFF_S: f32 = 30.0;
        /// Goblin mage buff: outgoing melee damage multiplier (HL's `NpcDamageBuff` amount is native
        /// code, not data: an estimate).
        #[prop(min = 1.0)]
        pub static GOBLIN_BUFF_DMG_MUL: f32 = 1.5;
        /// Goblin mage buff: allies within this of the mage are buffed.
        #[prop(unit = "m", min = 0.0)]
        pub static GOBLIN_BUFF_RANGE_M: f32 = 20.0;
        /// Goblin mage buff: the cast is this long (HL `Gob_Wrlk_Cmbt_BuffOthers`); a hit during it
        /// always breaks it (HL's duel technique `BlowUpGoblinCasterWhileCharging`).
        #[prop(unit = "s", min = 0.0)]
        pub static GOBLIN_BUFF_WINDUP_S: f32 = 1.2;
        /// Acromantula summon: spiderlings per call.
        #[prop(min = 0.0)]
        pub static SUMMON_COUNT: u32 = 3;
        /// Acromantula summon: no call while this many of its spiderlings are alive.
        #[prop(min = 0.0)]
        pub static SUMMON_MAX_ALIVE: u32 = 6;
        /// Acromantula summon: the call (HL `SPD_Cmbt_Atk_Spawn`) lasts this long before they hatch.
        #[prop(unit = "s", min = 0.0)]
        pub static SUMMON_WINDUP_S: f32 = 1.4;
        /// Spiderlings per destroyed egg sac (HL `BP_EggSackA.SpawnEnemySpiders`).
        #[prop(min = 0.0)]
        pub static EGGSAC_SPIDERS: u32 = 3;
        /// Venomous / woodlouse spiders burrow (HL `Spider_Attack_Burrow_Strike`): dig in, travel
        /// hidden, burst out under the target (red, a blow all round). Off: they never burrow.
        #[prop()]
        pub static AI_BURROW: bool = true;
        /// Burrow: the dig-in (`SPD_Cmbt_Atk_Burrow_Start`) before the spider is gone; the travel is
        /// `enemy.apparate_travel_s`.
        #[prop(unit = "s", min = 0.0)]
        pub static BURROW_S: f32 = 0.6;
    }
}
pub use tuning::*;

/// `OPENHL_ENEMY_AI=legacy`: every behaviour of this module off (the pre-2026-10-15 brain).
pub fn legacy() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let on = std::env::var("OPENHL_ENEMY_AI").is_ok_and(|v| v.eq_ignore_ascii_case("legacy"));
        if on {
            warn!("enemies: OPENHL_ENEMY_AI=legacy: HL tickets / perception / wind-ups / status / flanking all off");
        }
        on
    })
}

/// Whether the AI behaviour behind `flag` is on (its property, unless the legacy escape is set).
pub fn on(flag: &shared::props::Tunable<bool>) -> bool {
    !legacy() && flag.get()
}

// ---------------------------------------------------------------------------
// Status (the spell-gameplay agent's API, one place to adapt)
// ---------------------------------------------------------------------------

/// The body can't act (stunned, levitated, frozen, petrified, pulled, knocked back, transformed,
/// writhing, knocked out).
pub fn incapacitated(st: &CombatState, tick: u32) -> bool {
    st.knocked_out(tick) || st.incapacitated(tick)
}

/// Imperius: the player this body now fights for.
pub fn imperio_master(st: &CombatState, tick: u32) -> Option<u64> {
    st.imperio_master(tick)
}

/// Is `st` crowd-controlled in the sense of HL's `NPC.Enemy.Attack.Select.Target.InCC` tag?
pub fn in_cc(st: &CombatState, tick: u32) -> bool {
    st.stunned(tick) || st.controlled_by(tick).is_some() || st.knocked_back(tick) || st.slowed(tick)
}

// ---------------------------------------------------------------------------
// HL data
// ---------------------------------------------------------------------------

/// A ticket's `ConditionGameplayTag`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TicketCond {
    #[default]
    None,
    /// `NPC.Enemy.Attack.Select.Target.InCC`.
    TargetInCc,
    /// `NPC.Enemy.Attack.Select.Target.Levitated`.
    TargetLevitated,
}

/// One `EnemyAttackParams` row.
#[derive(Clone, Debug, PartialEq)]
pub struct TicketType {
    pub name: String,
    pub cd_min: f32,
    pub cd_max: f32,
    /// Cooldown multiplier by attacker count (1..=10).
    pub cd_scale: [f32; 10],
    /// Concurrent holders of this type by attacker count (1..=10).
    pub per_attacker: [f32; 10],
    pub cond: TicketCond,
    /// After a use, nobody on the target takes this type for this long (`TypeCooldown`, s).
    pub type_cd: f32,
}

impl TicketType {
    fn general() -> TicketType {
        TicketType { name: "AttackGeneral".into(), cd_min: 3.25, cd_max: 3.25, cd_scale: [0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0], per_attacker: [1.0; 10], cond: TicketCond::None, type_cd: 0.0 }
    }
    /// The holder's own rest after a use (HL `TicketCooldownMin..Max` × the scale for `attackers`
    /// enemies on the target; `r` in 0..1 picks in the range).
    pub fn cooldown(&self, attackers: usize, r: f32) -> f32 {
        let n = attackers.clamp(1, 10) - 1;
        (self.cd_min + (self.cd_max - self.cd_min).max(0.0) * r) * self.cd_scale[n]
    }
    pub fn max_holders(&self, attackers: usize) -> usize {
        (self.per_attacker[attackers.clamp(1, 10) - 1].max(1.0)) as usize
    }
}

/// Per-enemy behaviour numbers from HL's level tables (`EnemyDefinition` columns resolved).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    /// Concurrent attacks a target hands out to this subtype, and the extra slot for the enemy it is
    /// fighting back against (`EnemySubtypeData`, at [`AI_DIFFICULTY`]).
    pub num_tickets: u8,
    pub attacked_add: u8,
    /// `EnemyAggressivenessParams`: seconds of repositioning before a first attack.
    pub min_move_s: f32,
    /// ... and the chance / range of an extra pause after an attack.
    pub exec_cd_chance: f32,
    pub exec_cd_min: f32,
    pub exec_cd_max: f32,
    /// `EnemyAgilityParams`: chance per positioning interval to move, to pick a new spot, the extra
    /// new-spot chance after taking damage, and the spot's angle step (deg).
    pub move_chance: f32,
    pub newloc_chance: f32,
    pub newloc_dmg_add: f32,
    pub newloc_min_deg: f32,
    pub newloc_max_deg: f32,
    /// `EnemyCombatPositioningParams`: gap to keep from teammates and (if > 0) from the target (m).
    pub teammate_gap_m: f32,
    pub target_gap_m: f32,
    /// `EnemyDefenseParams`: chance (0..1) to come up guarding, and the get-up time (s).
    pub getup_counter: f32,
    pub getup_s: f32,
    /// `EnemyIdle.Taunt`: chance a lull in the fight is a taunt.
    pub taunt_chance: f32,
    /// `EnemyDefenseParams.CounterAttackDeflectLimit`: deflects in a row before a counter.
    pub counter_deflects: u8,
    /// `EnemyDefenseParams.ApparateAttackCount`: hops in an apparate attack / counter chain.
    pub apparate_hops: u8,
    /// `EnemyDefenseParams.EscapeHitLimit` hits (0 = never) inside `EscapeHitTime` s: escape.
    pub escape_hits: u8,
    pub escape_window_s: f32,
}

impl Default for Profile {
    /// HL's `Default` / `Medium` rows.
    fn default() -> Self {
        Profile {
            num_tickets: 2,
            attacked_add: 1,
            min_move_s: 0.0,
            exec_cd_chance: 0.0,
            exec_cd_min: 0.0,
            exec_cd_max: 0.0,
            move_chance: 0.2,
            newloc_chance: 0.1,
            newloc_dmg_add: 0.1,
            newloc_min_deg: 30.0,
            newloc_max_deg: 50.0,
            teammate_gap_m: 4.5,
            target_gap_m: 3.0,
            getup_counter: 0.0,
            getup_s: 1.0,
            taunt_chance: 0.2,
            counter_deflects: 2,
            apparate_hops: 1,
            escape_hits: 0,
            escape_window_s: 0.0,
        }
    }
}

/// HL's AI tables, read once.
#[derive(Clone, Debug, Default)]
pub struct AiTables {
    pub tickets: Vec<TicketType>,
    by_name: HashMap<String, u16>,
    /// (EnemyID, AttackID) -> ticket index.
    attack_ticket: HashMap<(String, String), u16>,
    profiles: HashMap<String, Profile>,
}

fn f(v: Option<ValueRef>) -> Option<f32> {
    match v? {
        ValueRef::Integer(i) => Some(i as f32),
        ValueRef::Real(r) => Some(r as f32),
        ValueRef::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
        _ => None,
    }
}

fn s(v: Option<ValueRef>) -> Option<String> {
    match v? {
        ValueRef::Text(t) => std::str::from_utf8(t).ok().map(str::to_owned).filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// Every row of `sql` (missing tables / columns: no rows, logged).
fn rows(c: &Connection, sql: &str, mut each: impl FnMut(&rusqlite::Row<'_>)) {
    let Ok(mut st) = c.prepare(sql) else {
        warn!("enemies: HL AI table query failed: {sql}");
        return;
    };
    let Ok(mut it) = st.query([]) else { return };
    while let Ok(Some(r)) = it.next() {
        each(r);
    }
}

impl AiTables {
    /// Reads HL's tables from the game DB (anything missing keeps HL's defaults).
    pub fn load(c: &Connection) -> AiTables {
        let difficulty = AI_DIFFICULTY.get().min(2) as usize;
        let mut scales: HashMap<String, [f32; 10]> = HashMap::new();
        let cols10 = (1..=10).map(|i| format!("Attackers_{i}")).collect::<Vec<_>>().join(", ");
        rows(c, &format!("SELECT Type, {cols10} FROM EnemyTicketCooldownScale"), |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                let mut a = [1.0; 10];
                for (i, v) in a.iter_mut().enumerate() {
                    *v = f(g(i + 1)).unwrap_or(1.0);
                }
                scales.insert(k, a);
            }
        });
        let mut t = AiTables::default();
        let per = (1..=10).map(|i| format!("TicketsPerAttacker{i}")).collect::<Vec<_>>().join(", ");
        rows(c, &format!("SELECT AttackTicket, ConditionGameplayTag, TicketCooldownMin, TicketCooldownMax, TicketCooldownScale, {per}, TypeCooldown, GroupCooldown FROM EnemyAttackParams"), |r| {
            let g = |i: usize| r.get_ref(i).ok();
            let Some(name) = s(g(0)) else { return };
            let cond = match s(g(1)).unwrap_or_default().as_str() {
                c if c.ends_with("Target.InCC") => TicketCond::TargetInCc,
                c if c.ends_with("Target.Levitated") => TicketCond::TargetLevitated,
                _ => TicketCond::None,
            };
            let mut per_attacker = [1.0; 10];
            for (i, v) in per_attacker.iter_mut().enumerate() {
                *v = f(g(i + 5)).unwrap_or(1.0);
            }
            let scale = s(g(4)).and_then(|k| scales.get(&k).copied()).unwrap_or([1.0; 10]);
            t.by_name.insert(name.clone(), t.tickets.len() as u16);
            let type_cd = f(g(15)).unwrap_or(0.0).max(f(g(16)).unwrap_or(0.0)).max(0.0);
            t.tickets.push(TicketType { cd_min: f(g(2)).unwrap_or(3.25), cd_max: f(g(3)).unwrap_or(3.25), cd_scale: scale, per_attacker, cond, name, type_cd });
        });
        if !t.by_name.contains_key("AttackGeneral") {
            t.by_name.insert("AttackGeneral".into(), t.tickets.len() as u16);
            t.tickets.push(TicketType::general());
        }
        let mut pairs = vec![];
        rows(c, "SELECT EnemyID, AttackID, AttackTicket FROM EnemyAttackData", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let (Some(e), Some(a), Some(k)) = (s(g(0)), s(g(1)), s(g(2))) {
                pairs.push((e, a, k));
            }
        });
        for (e, a, k) in pairs {
            if let Some(&i) = t.by_name.get(&k) {
                t.attack_ticket.insert((e, a), i);
            }
        }
        // Level tables, by row name.
        let mut subtype: HashMap<String, (u8, u8)> = HashMap::new();
        rows(c, "SELECT SubtypeID, NumTicketsEasy, AttackedTicketsAddEasy, NumTicketsMedium, AttackedTicketsAddMedium, NumTicketsHard, AttackedTicketsAddHard FROM EnemySubtypeData", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                let n = f(g(1 + difficulty * 2)).unwrap_or(2.0).max(1.0) as u8;
                let a = f(g(2 + difficulty * 2)).unwrap_or(1.0).max(0.0) as u8;
                subtype.insert(k, (n, a));
            }
        });
        let mut aggr: HashMap<String, [f32; 4]> = HashMap::new();
        rows(c, "SELECT Level, MinMoveTimePriorToAttack, AttackExecuteCooldownChance, AttackExecuteCooldownMin, AttackExecuteCooldownMax FROM EnemyAggressivenessParams", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                aggr.insert(k, [f(g(1)).unwrap_or(0.0), f(g(2)).unwrap_or(0.0), f(g(3)).unwrap_or(0.0), f(g(4)).unwrap_or(0.0)]);
            }
        });
        let mut agil: HashMap<String, [f32; 5]> = HashMap::new();
        rows(c, "SELECT Level, MoveChance, NewLocChance, NewLocChanceAddDamage, NewLocMinAngle, NewLocMaxAngle FROM EnemyAgilityParams", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                agil.insert(k, [f(g(1)).unwrap_or(0.2), f(g(2)).unwrap_or(0.1), f(g(3)).unwrap_or(0.1), f(g(4)).unwrap_or(30.0), f(g(5)).unwrap_or(50.0)]);
            }
        });
        let mut pos: HashMap<String, [f32; 2]> = HashMap::new();
        rows(c, "SELECT Level, TooCloseTeammateLowerDist, TooCloseTargetLowerDist FROM EnemyCombatPositioningParams", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                pos.insert(k, [f(g(1)).unwrap_or(450.0) / 100.0, f(g(2)).unwrap_or(300.0) / 100.0]);
            }
        });
        let mut defense: HashMap<String, [f32; 6]> = HashMap::new();
        rows(c, "SELECT EnemyID, GetupCounterVsShieldChance, GetUpTimeSinceLastAttack, CounterAttackDeflectLimit, ApparateAttackCount, EscapeHitLimit, EscapeHitTime FROM EnemyDefenseParams", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                defense.insert(
                    k,
                    [f(g(1)).unwrap_or(0.0).clamp(0.0, 100.0) / 100.0, f(g(2)).unwrap_or(1.0), f(g(3)).unwrap_or(2.0), f(g(4)).unwrap_or(1.0), f(g(5)).unwrap_or(-1.0), f(g(6)).unwrap_or(0.0)],
                );
            }
        });
        let mut idle: HashMap<String, f32> = HashMap::new();
        rows(c, "SELECT Type, Taunt FROM EnemyIdle", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            if let Some(k) = s(g(0)) {
                idle.insert(k, f(g(1)).unwrap_or(0.0));
            }
        });
        rows(c, "SELECT EnemyID, Aggressiveness, Agility, CombatPositioning, Idle FROM EnemyDefinition", |r| {
            let g = |i: usize| r.get_ref(i).ok();
            let Some(id) = s(g(0)) else { return };
            let mut p = Profile::default();
            if let Some(&(n, a)) = subtype.get(subtype_of(&id)) {
                p.num_tickets = n;
                p.attacked_add = a;
            }
            if let Some(a) = s(g(1)).and_then(|k| aggr.get(&k)) {
                [p.min_move_s, p.exec_cd_chance, p.exec_cd_min, p.exec_cd_max] = *a;
            }
            if let Some(a) = s(g(2)).and_then(|k| agil.get(&k)) {
                [p.move_chance, p.newloc_chance, p.newloc_dmg_add, p.newloc_min_deg, p.newloc_max_deg] = *a;
            }
            if let Some(a) = s(g(3)).and_then(|k| pos.get(&k)) {
                [p.teammate_gap_m, p.target_gap_m] = *a;
            }
            if let Some(a) = defense.get(&id) {
                [p.getup_counter, p.getup_s] = [a[0], a[1]];
                p.counter_deflects = a[2].clamp(1.0, 255.0) as u8;
                p.apparate_hops = a[3].clamp(0.0, 8.0) as u8;
                p.escape_hits = if a[4] > 0.0 && a[5] > 0.0 { a[4].min(255.0) as u8 } else { 0 };
                p.escape_window_s = a[5].max(0.0);
            }
            if let Some(&tc) = s(g(4)).and_then(|k| idle.get(&k)) {
                p.taunt_chance = tc;
            }
            t.profiles.insert(id, p);
        });
        t
    }

    /// `attack` of `enemy`'s ticket (its `EnemyAttackData.AttackTicket`), or `AttackGeneral`.
    pub fn ticket_of(&self, enemy: &str, attack: &str) -> u16 {
        self.attack_ticket.get(&(enemy.to_owned(), attack.to_owned())).copied().or_else(|| self.by_name.get("AttackGeneral").copied()).unwrap_or(0)
    }

    pub fn ticket(&self, i: u16) -> &TicketType {
        &self.tickets[(i as usize).min(self.tickets.len().saturating_sub(1))]
    }

    pub fn profile(&self, enemy: &str) -> Profile {
        self.profiles.get(enemy).copied().unwrap_or_default()
    }

    pub fn summary(&self) -> String {
        format!("{} ticket types, {} attack->ticket rows, {} enemy profiles", self.tickets.len(), self.attack_ticket.len(), self.profiles.len())
    }
}

/// HL `EnemySubtypeData` row of an enemy id.
fn subtype_of(id: &str) -> &'static str {
    let l = id.to_ascii_lowercase();
    if l.starts_with("dw_") && !l.contains("wolf") {
        "DarkWizard"
    } else if l.starts_with("goblin") || l.starts_with("ranrak") {
        "Goblin"
    } else if l.starts_with("spider") {
        "Spider"
    } else if l.starts_with("troll") {
        "Troll"
    } else {
        ""
    }
}

// ---------------------------------------------------------------------------
// Tickets
// ---------------------------------------------------------------------------

/// Attack tickets per target (any body: players, and creatures fighting creatures).
#[derive(Resource, Default, Debug)]
pub struct TicketBoard {
    targets: HashMap<Entity, Board>,
}

#[derive(Default, Debug)]
struct Board {
    /// (holder, ticket type, granted at).
    holders: Vec<(Entity, u16, f32)>,
    /// Ticket type -> resting (for everyone) until (`TypeCooldown`).
    rest: HashMap<u16, f32>,
    /// (holder, ticket type) -> that holder's own rest until (`TicketCooldownMin..Max`).
    own_rest: HashMap<(Entity, u16), f32>,
    /// Enemies engaged with this target -> last noted.
    engaged: HashMap<Entity, f32>,
}

/// An engaged enemy not noted for this long stops counting.
const ENGAGED_STALE_S: f32 = 2.0;
/// A ticket held this long without a release is reclaimed (a body that vanished mid-attack).
const HOLD_MAX_S: f32 = 6.0;

impl TicketBoard {
    /// `me` is fighting `target` now (counted as one of its attackers).
    pub fn engage(&mut self, target: Entity, me: Entity, now: f32) {
        self.targets.entry(target).or_default().engaged.insert(me, now);
    }

    /// Enemies currently on `target`.
    pub fn attackers(&self, target: Entity, now: f32) -> usize {
        self.targets.get(&target).map_or(0, |b| b.engaged.values().filter(|t| now - **t < ENGAGED_STALE_S).count())
    }

    /// The position of `me` among `target`'s attackers (stable order) and their count.
    pub fn slot(&self, target: Entity, me: Entity, now: f32) -> (usize, usize) {
        let Some(b) = self.targets.get(&target) else { return (0, 1) };
        let mut v: Vec<Entity> = b.engaged.iter().filter(|(_, t)| now - **t < ENGAGED_STALE_S).map(|(e, _)| *e).collect();
        v.sort_by_key(|e| e.to_bits());
        (v.iter().position(|e| *e == me).unwrap_or(0), v.len().max(1))
    }

    pub fn holds(&self, target: Entity, me: Entity) -> bool {
        self.targets.get(&target).is_some_and(|b| b.holders.iter().any(|h| h.0 == me))
    }

    /// Asks `target` for a `ticket` of type `t` (HL's rules, see the module docs); `max_total` is
    /// the subtype's `NumTickets` (+ `AttackedTicketsAdd` when the target is fighting `me`).
    pub fn request(&mut self, target: Entity, me: Entity, ticket: u16, t: &TicketType, now: f32, max_total: usize) -> bool {
        let attackers = self.attackers(target, now).max(1);
        let b = self.targets.entry(target).or_default();
        b.holders.retain(|h| now - h.2 < HOLD_MAX_S);
        if b.holders.iter().any(|h| h.0 == me) {
            return true;
        }
        if b.rest.get(&ticket).is_some_and(|until| now < *until) || b.own_rest.get(&(me, ticket)).is_some_and(|until| now < *until) {
            return false;
        }
        if b.holders.len() >= max_total.max(1) || b.holders.iter().filter(|h| h.1 == ticket).count() >= t.max_holders(attackers) {
            return false;
        }
        b.holders.push((me, ticket, now));
        true
    }

    /// `me`'s attack on `target` is done: `me` rests from that ticket type, and the type rests for
    /// everyone for its `TypeCooldown` (`r` in 0..1 picks in the range).
    pub fn release(&mut self, target: Entity, me: Entity, t: &TicketType, now: f32, r: f32) {
        let attackers = self.attackers(target, now).max(1);
        if let Some(b) = self.targets.get_mut(&target)
            && let Some(i) = b.holders.iter().position(|h| h.0 == me)
        {
            let (_, ticket, _) = b.holders.swap_remove(i);
            b.own_rest.insert((me, ticket), now + t.cooldown(attackers, r));
            if t.type_cd > 0.0 {
                b.rest.insert(ticket, now + t.type_cd);
            }
        }
    }

    /// `me` gives up whatever it holds without using it (crowd-controlled, defeated, target lost).
    pub fn forfeit(&mut self, me: Entity) {
        for b in self.targets.values_mut() {
            b.holders.retain(|h| h.0 != me);
        }
    }

    /// Forgets targets nobody fights any more.
    pub fn prune(&mut self, now: f32) {
        self.targets.retain(|_, b| {
            b.engaged.retain(|_, t| now - *t < ENGAGED_STALE_S * 4.0);
            b.holders.retain(|h| now - h.2 < HOLD_MAX_S);
            b.own_rest.retain(|_, t| now < *t);
            !b.engaged.is_empty() || !b.holders.is_empty()
        });
    }
}

// ---------------------------------------------------------------------------
// Perception
// ---------------------------------------------------------------------------

/// Is `to` (flat) within the sight cone of a body facing `facing`?
pub fn in_fov(facing: Vec3, to: Vec3) -> bool {
    let (a, b) = (facing.with_y(0.0).normalize_or_zero(), to.with_y(0.0).normalize_or_zero());
    if a == Vec3::ZERO || b == Vec3::ZERO {
        return true;
    }
    a.dot(b) >= SIGHT_FOV_DEG.get().to_radians().cos()
}

/// Awareness (0..1 scale, 1 = aggro) gained over `dt` s of a target at `dist` m, `seen` (in the cone
/// with a clear line). Instant inside HL's instant distances.
pub fn awareness_gain(dist: f32, seen: bool, dt: f32) -> f32 {
    let (inst, sight) = (SIGHT_INSTANT_M.get(), SIGHT_M.get().max(SIGHT_INSTANT_M.get() + 0.1));
    if (seen && dist <= inst) || dist <= HEARING_INSTANT_M.get() {
        return 1.0;
    }
    let full = AWARE_MAX_S.get().max(0.1);
    let mut rate: f32 = 0.0;
    if seen && dist <= sight {
        let k = ((dist - inst) / (sight - inst)).clamp(0.0, 1.0);
        // From ~0.3 of the full time just outside the instant ring to the full time at the edge.
        rate = 1.0 / (full * (0.3 + 0.7 * k));
    }
    if dist <= HEARING_M.get() {
        rate = rate.max(1.0 / full);
    }
    rate * dt
}

// ---------------------------------------------------------------------------
// Positioning
// ---------------------------------------------------------------------------

/// The fan angle (deg) of the `k`-th attacker: 0, +step, -step, +2 step, ... within HL's ±120°.
pub fn slot_angle_deg(k: usize, step_deg: f32) -> f32 {
    if k == 0 {
        return 0.0;
    }
    let ring = k.div_ceil(2) as f32;
    let sign = if k % 2 == 1 { 1.0 } else { -1.0 };
    (sign * ring * step_deg).clamp(-120.0, 120.0)
}

/// Where to stand `dist` m from `target`, `angle_deg` around it from `base` (flat, target -> group).
pub fn flank_spot(target: Vec3, base: Vec3, angle_deg: f32, dist: f32) -> Vec3 {
    let b = base.with_y(0.0).normalize_or(Vec3::Z);
    let d = Quat::from_rotation_y(angle_deg.to_radians()) * b;
    target + d * dist
}

/// A flat push away from teammates closer than `gap` (summed, each scaled by how far inside it is).
pub fn teammate_push(me: Vec3, mates: impl Iterator<Item = Vec3>, gap: f32) -> Vec3 {
    let mut push = Vec3::ZERO;
    if gap <= 0.0 {
        return push;
    }
    for m in mates {
        let away = (me - m).with_y(0.0);
        let d = away.length();
        if d < gap && d > 1e-3 {
            push += away / d * (1.0 - d / gap);
        }
    }
    push
}

// ---------------------------------------------------------------------------
// Counters, escapes, apparate (HL `BT_AttackCounter*`, `DA_DarkWizard_Counter_*`)
// ---------------------------------------------------------------------------

/// HL's counter-attack rows (`EnemyAttackData.AttackID` `CounterAttack*`, ticket `CounterAttack`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CounterKind {
    /// `CounterAttackDodgeRoll`: a roll to one side and a cast out of it
    /// (`ABL_DarkWizard_Counter_RollAttack_Left/Right`, `ABL_Goblin_Counter_RollAttack_*`).
    DodgeRoll,
    /// `CounterAttackRetaliate`: an immediate return cast (`ABL_DarkWizard_Counter_Attack_Retaliate`).
    Retaliate,
    /// `CounterAttackApperate` (HL's spelling): apparate to a new spot, then cast
    /// (`DA_DarkWizard_Counter_Apparate`: `ABL_DW_ApparateOut` → `Counter_Attack_Fwd`, small attack).
    Apparate,
    /// `CounterAttackEscape`: hit `EscapeHitLimit` times inside `EscapeHitTime`, apparate away and fire
    /// the large attack (`DA_DarkWizard_Counter_Escape`: `DA_LargeAttack_DW_*`).
    Escape,
}

impl CounterKind {
    pub fn from_attack_id(id: &str) -> Option<CounterKind> {
        let l = id.to_ascii_lowercase();
        Some(match l.strip_prefix("counterattack")? {
            "dodgeroll" => CounterKind::DodgeRoll,
            "retaliate" => CounterKind::Retaliate,
            // HL's own id is "Apperate".
            "apperate" | "apparate" => CounterKind::Apparate,
            "escape" => CounterKind::Escape,
            _ => return None,
        })
    }
    /// Uses an apparate hop (dark wizards only).
    pub fn apparates(self) -> bool {
        matches!(self, CounterKind::Apparate | CounterKind::Escape)
    }
}

/// One counter row of an enemy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CounterDef {
    pub kind: CounterKind,
    pub weight: f32,
    /// `UnblockableByPlayer` (captains', tanks' and mages' counters are red).
    pub unblockable: bool,
    /// Its `AttackTicket` (HL `CounterAttack`), an index into [`AiTables::tickets`].
    pub ticket: u16,
    /// The row's HL damage (`DamageLevel` → `EnemyDamageLevels` × 0.5); 0 = the spell table's.
    pub damage: f32,
}

/// Picks a deflect counter (`Escape` is its own trigger) by weight; `r` in 0..1.
pub fn pick_counter(defs: &[CounterDef], can_apparate: bool, r: f32) -> Option<CounterDef> {
    let ok = |c: &&CounterDef| c.kind != CounterKind::Escape && c.weight > 0.0 && (can_apparate || !c.kind.apparates());
    let total: f32 = defs.iter().filter(ok).map(|c| c.weight).sum();
    if total <= 0.0 {
        return None;
    }
    let mut x = r.clamp(0.0, 0.9999) * total;
    for c in defs.iter().filter(ok) {
        x -= c.weight;
        if x < 0.0 {
            return Some(*c);
        }
    }
    defs.iter().filter(ok).last().copied()
}

/// Deflects in a row on an enemy's guard (HL `CounterAttackDeflectLimit`), read off the combat state:
/// a plain Protego block opens `CombatState::counter_until`, a coloured-shield bounce counts up
/// `combat::ShieldDeflects`. A landed hit resets the run.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Guard {
    pub deflects: u8,
    pub last_at: f32,
    seen_counter_until: u32,
    seen_shield_count: u8,
}

impl Guard {
    /// Notes the latest state; true when a new deflect happened since the last call.
    pub fn note(&mut self, counter_until: u32, shield_count: u8, hurt: bool, now: f32) -> bool {
        let mut new = false;
        if counter_until > self.seen_counter_until {
            new = true;
        }
        if shield_count > self.seen_shield_count {
            new = true;
        }
        self.seen_counter_until = counter_until;
        self.seen_shield_count = shield_count;
        if hurt {
            self.deflects = 0;
        }
        if new {
            self.deflects = self.deflects.saturating_add(1);
            self.last_at = now;
        }
        new
    }
    /// A counter is due: `limit` deflects in a row, the last within [`COUNTER_WINDOW_S`].
    pub fn due(&self, limit: u8, now: f32) -> bool {
        self.deflects >= limit.max(1) && now - self.last_at <= COUNTER_WINDOW_S.get()
    }
    pub fn spend(&mut self) {
        self.deflects = 0;
    }
}

/// Recent hit times: is an escape due (`limit` hits within `window` s)? Old ones are dropped.
pub fn escape_due(hits: &mut Vec<f32>, now: f32, limit: u8, window: f32) -> bool {
    hits.retain(|t| now - *t <= window);
    limit > 0 && hits.len() >= limit as usize
}

/// Candidate landing spots for an apparate hop around `target`, best first: `n` points on the
/// circle `dist` m out, starting from the side opposite `from` (HL lands its dark wizards off the
/// player's current line), alternating left / right.
pub fn apparate_spots(target: Vec3, from: Vec3, dist: f32, n: usize) -> Vec<Vec3> {
    let base = (from - target).with_y(0.0).normalize_or(Vec3::Z);
    (0..n)
        .map(|k| {
            // 90°, -90°, 135°, -135°, 45°, -45°, 180°, 0° ...
            let order = [90.0, -90.0, 135.0, -135.0, 45.0, -45.0, 180.0, 0.0];
            let a: f32 = order[k % order.len()];
            target + Quat::from_rotation_y(a.to_radians()) * base * dist
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_follow_hl_rows() {
        assert_eq!(CounterKind::from_attack_id("CounterAttackApperate"), Some(CounterKind::Apparate));
        assert_eq!(CounterKind::from_attack_id("CounterAttackDodgeRoll"), Some(CounterKind::DodgeRoll));
        assert_eq!(CounterKind::from_attack_id("CounterAttackEscape"), Some(CounterKind::Escape));
        assert_eq!(CounterKind::from_attack_id("CounterAttackKneeling"), None, "the duel student's kneel isn't an enemy's");
        assert_eq!(CounterKind::from_attack_id("SmAtk_DW_Poacher"), None);
        let defs = [
            CounterDef { kind: CounterKind::Apparate, weight: 10.0, unblockable: true, ticket: 0, damage: 0.0 },
            CounterDef { kind: CounterKind::DodgeRoll, weight: 10.0, unblockable: false, ticket: 0, damage: 0.0 },
            CounterDef { kind: CounterKind::Escape, weight: 10.0, unblockable: true, ticket: 0, damage: 0.0 },
        ];
        assert_eq!(pick_counter(&defs, true, 0.1).map(|c| c.kind), Some(CounterKind::Apparate));
        assert_eq!(pick_counter(&defs, true, 0.9).map(|c| c.kind), Some(CounterKind::DodgeRoll));
        assert_eq!(pick_counter(&defs, false, 0.1).map(|c| c.kind), Some(CounterKind::DodgeRoll), "no apparate: roll");
        assert_eq!(pick_counter(&defs[2..], true, 0.5), None, "escape is never a deflect counter");
        assert_eq!(pick_counter(&[CounterDef { kind: CounterKind::Retaliate, weight: 0.0, unblockable: false, ticket: 0, damage: 0.0 }], true, 0.5), None, "weight 0 never");
    }

    #[test]
    fn guard_counts_deflects_in_a_row() {
        let mut g = Guard::default();
        assert!(!g.note(0, 0, false, 0.0));
        assert!(g.note(100, 0, false, 1.0), "a plain Protego block");
        assert!(!g.due(2, 1.0));
        assert!(g.note(100, 1, false, 1.4), "a coloured-shield bounce");
        assert!(g.due(2, 1.5), "CounterAttackDeflectLimit 2");
        assert!(!g.due(2, 1.4 + COUNTER_WINDOW_S.get() + 0.1), "too long after");
        g.note(100, 1, true, 2.0);
        assert_eq!(g.deflects, 0, "a landed hit restarts the run");
        g.note(140, 0, false, 3.0);
        assert!(g.due(1, 3.0), "captains counter after 1");
        g.spend();
        assert!(!g.due(1, 3.0));
    }

    #[test]
    fn escape_counts_hits_in_its_window() {
        let mut hits = vec![0.0, 1.0, 2.0];
        assert!(!escape_due(&mut hits, 2.0, 4, 6.0));
        hits.push(2.5);
        assert!(escape_due(&mut hits, 2.5, 4, 6.0), "4 hits in 6 s");
        assert!(!escape_due(&mut hits, 7.5, 4, 6.0), "the first ones age out");
        assert!(!escape_due(&mut vec![1.0; 20], 1.0, 0, 6.0), "limit 0: never (grunts)");
    }

    #[test]
    fn apparate_lands_off_the_line() {
        let s = apparate_spots(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0), 10.0, 4);
        assert_eq!(s.len(), 4);
        assert!(s[0].z.abs() < 1e-3 && (s[0].length() - 10.0).abs() < 1e-3, "first to the side: {}", s[0]);
        assert!((s[0].x + s[1].x).abs() < 1e-3, "then the other side");
    }

    fn ticket(per: f32, cd: f32) -> TicketType {
        TicketType { name: "T".into(), cd_min: cd, cd_max: cd, cd_scale: [0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0], per_attacker: [per; 10], cond: TicketCond::None, type_cd: 0.0 }
    }

    #[test]
    fn tickets_take_turns() {
        let mut b = TicketBoard::default();
        let (target, a, c, d) = (Entity::from_bits(1 << 32 | 1), Entity::from_bits(1 << 32 | 2), Entity::from_bits(1 << 32 | 3), Entity::from_bits(1 << 32 | 4));
        let t = ticket(1.0, 3.25);
        for e in [a, c, d] {
            b.engage(target, e, 0.0);
        }
        assert_eq!(b.attackers(target, 0.0), 3);
        assert!(b.request(target, a, 0, &t, 0.0, 2), "first attacker gets the ticket");
        assert!(b.request(target, a, 0, &t, 0.1, 2), "a holder keeps it");
        assert!(!b.request(target, c, 0, &t, 0.1, 2), "one of this type at a time");
        b.release(target, a, &t, 1.0, 0.0);
        assert!(b.request(target, c, 0, &t, 1.1, 2), "the next attacker takes its turn at once");
        b.release(target, c, &t, 2.0, 0.0);
        assert!(!b.request(target, a, 0, &t, 2.1, 2), "a holder rests 3.25 s (3 attackers) after its attack");
        assert!(b.request(target, a, 0, &t, 4.3, 2), "then it may go again");
        b.release(target, a, &t, 4.3, 0.0);
        // A type with a TypeCooldown rests for everyone.
        let mut tc = ticket(1.0, 1.0);
        tc.type_cd = 5.0;
        assert!(b.request(target, c, 3, &tc, 4.4, 2));
        b.release(target, c, &tc, 4.5, 0.0);
        assert!(!b.request(target, d, 3, &tc, 6.0, 2), "TypeCooldown");
        assert!(b.request(target, c, 0, &t, 6.0, 2));
        // A second type still fits under the total of 2.
        let t2 = ticket(1.0, 3.0);
        assert!(b.request(target, d, 1, &t2, 6.0, 2));
        let t3 = ticket(5.0, 1.0);
        assert!(!b.request(target, a, 2, &t3, 6.0, 2), "total cap");
        b.forfeit(c);
        assert!(!b.holds(target, c));
        assert!(b.request(target, a, 2, &t3, 6.1, 2));
    }

    #[test]
    fn lone_attacker_rests_half() {
        let t = ticket(1.0, 3.25);
        assert!((t.cooldown(1, 0.0) - 1.625).abs() < 1e-4);
        assert!((t.cooldown(3, 0.0) - 3.25).abs() < 1e-4);
        assert_eq!(ticket(2.0, 1.0).max_holders(4), 2);
    }

    #[test]
    fn slots_fan_out() {
        assert_eq!(slot_angle_deg(0, 40.0), 0.0);
        assert_eq!(slot_angle_deg(1, 40.0), 40.0);
        assert_eq!(slot_angle_deg(2, 40.0), -40.0);
        assert_eq!(slot_angle_deg(3, 40.0), 80.0);
        assert_eq!(slot_angle_deg(9, 40.0), 120.0);
        let p = flank_spot(Vec3::ZERO, Vec3::Z, 90.0, 10.0);
        assert!((p.length() - 10.0).abs() < 1e-3 && p.z.abs() < 1e-3, "{p}");
        let push = teammate_push(Vec3::ZERO, [Vec3::new(1.0, 0.0, 0.0), Vec3::new(9.0, 0.0, 0.0)].into_iter(), 4.0);
        assert!(push.x < 0.0 && push.z.abs() < 1e-5, "pushed away from the near mate only: {push}");
    }

    #[test]
    fn perception_follows_hl_target_sense() {
        assert_eq!(awareness_gain(5.0, true, 0.1), 1.0, "seen inside 9 m: instant");
        assert_eq!(awareness_gain(2.0, false, 0.1), 1.0, "heard inside 3 m: instant");
        assert_eq!(awareness_gain(20.0, false, 0.1), 0.0, "unseen, out of earshot");
        assert_eq!(awareness_gain(35.0, true, 0.1), 0.0, "beyond sight");
        let near = awareness_gain(10.0, true, 0.1);
        let far = awareness_gain(29.0, true, 0.1);
        assert!(near > far && far > 0.0, "closer notices faster: {near} {far}");
        // At the edge, about AWARE_MAX_S to full.
        assert!((far * 10.0 * AWARE_MAX_S.get() - 1.0).abs() < 0.1);
        assert!(in_fov(Vec3::NEG_Z, Vec3::new(0.3, 0.0, -1.0)));
        assert!(!in_fov(Vec3::NEG_Z, Vec3::new(0.0, 0.0, 1.0)));
    }

    #[test]
    fn loads_hl_tables() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE EnemyTicketCooldownScale(Type, Attackers_1, Attackers_2, Attackers_3, Attackers_4, Attackers_5, Attackers_6, Attackers_7, Attackers_8, Attackers_9, Attackers_10);
             INSERT INTO EnemyTicketCooldownScale VALUES('QtrScaled01',0.25,0.5,1,1,1,1,1,1,1,1);
             CREATE TABLE EnemyAttackParams(AttackTicket, ConditionGameplayTag, TicketCooldownMin, TicketCooldownMax, TicketCooldownScale, TicketsPerAttacker1, TicketsPerAttacker2, TicketsPerAttacker3, TicketsPerAttacker4, TicketsPerAttacker5, TicketsPerAttacker6, TicketsPerAttacker7, TicketsPerAttacker8, TicketsPerAttacker9, TicketsPerAttacker10, TypeCooldown, GroupCooldown);
             INSERT INTO EnemyAttackParams VALUES('DWMelee',NULL,3.25,3.25,'QtrScaled01',2,2,2,2,2,2,2,2,2,2,0,0);
             INSERT INTO EnemyAttackParams VALUES('TargetInCC','NPC.Enemy.Attack.Select.Target.InCC',3.25,3.25,'Default',1,1,1,1,1,1,1,1,1,1,0,2);
             CREATE TABLE EnemyAttackData(EnemyID, AttackID, AttackTicket);
             INSERT INTO EnemyAttackData VALUES('DW_Poacher_Grunt','FollowAtk_DW_Poacher','TargetInCC');
             CREATE TABLE EnemySubtypeData(SubtypeID, NumTicketsEasy, AttackedTicketsAddEasy, NumTicketsMedium, AttackedTicketsAddMedium, NumTicketsHard, AttackedTicketsAddHard);
             INSERT INTO EnemySubtypeData VALUES('DarkWizard',1,1,2,1,3,2);
             CREATE TABLE EnemyAgilityParams(Level, MoveChance, NewLocChance, NewLocChanceAddDamage, NewLocMinAngle, NewLocMaxAngle);
             INSERT INTO EnemyAgilityParams VALUES('DW_Grunt',0.2,0.1,0.1,30,50);
             CREATE TABLE EnemyCombatPositioningParams(Level, TooCloseTeammateLowerDist, TooCloseTargetLowerDist);
             INSERT INTO EnemyCombatPositioningParams VALUES('DW_Grunt',500,400);
             CREATE TABLE EnemyDefenseParams(EnemyID, GetupCounterVsShieldChance, GetUpTimeSinceLastAttack, CounterAttackDeflectLimit, ApparateAttackCount, EscapeHitLimit, EscapeHitTime);
             INSERT INTO EnemyDefenseParams VALUES('DW_Poacher_Grunt',60,1.0,1,2,15,12.0);
             CREATE TABLE EnemyDefinition(EnemyID, Aggressiveness, Agility, CombatPositioning, Idle);
             INSERT INTO EnemyDefinition VALUES('DW_Poacher_Grunt','Medium','DW_Grunt','DW_Grunt','DWGrunt');",
        )
        .unwrap();
        let t = AiTables::load(&c);
        let i = t.ticket_of("DW_Poacher_Grunt", "FollowAtk_DW_Poacher");
        assert_eq!((t.ticket(i).cond, t.ticket(i).type_cd), (TicketCond::TargetInCc, 2.0));
        let g = t.ticket_of("DW_Poacher_Grunt", "SmAtk_DW_Poacher");
        assert_eq!(t.ticket(g).name, "AttackGeneral", "unknown attacks fall back to the general ticket");
        let m = t.ticket(t.by_name["DWMelee"]).clone();
        assert_eq!((m.cd_scale[0], m.max_holders(1)), (0.25, 2));
        let p = t.profile("DW_Poacher_Grunt");
        assert_eq!((p.num_tickets, p.attacked_add), (2, 1));
        assert_eq!((p.counter_deflects, p.apparate_hops, p.escape_hits), (1, 2, 15), "EnemyDefenseParams counter columns");
        assert!((p.escape_window_s - 12.0).abs() < 1e-4);
        assert!((p.teammate_gap_m - 5.0).abs() < 1e-4 && (p.getup_counter - 0.6).abs() < 1e-4);
        assert_eq!(t.profile("Unknown"), Profile::default());
    }

    #[test]
    fn status_wrapper_reads_the_combat_state() {
        let st = CombatState { stun_until: 100, ..default() };
        assert!(incapacitated(&st, 50) && !incapacitated(&st, 150));
        let st = CombatState { ko_until: 100, ..default() };
        assert!(incapacitated(&st, 50));
        assert!(in_cc(&CombatState { slow_until: 10, ..default() }, 5));
    }
}
