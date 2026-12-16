//! Combat XP and Combat Level (docs/design/progression.md §2.1, §8.2): the second progression
//! track, earned only by fighting.
//!
//! - **PvM**: reads the enemies agent's hooks (`enemies::CombatXpEvents` for non-fatal damage,
//!   `enemies::LootDrops` for the kill) with cursors, never draining them (`inventory` reads the
//!   same `LootDrops`). Every player who dealt ≥ 10 % of the creature's max HP, plus whoever
//!   landed the fatal hit, is credited; each gets `10 × level × rank × diff × group share`.
//! - **Enemy level** = the spawn's zone band (distance from the castle: T1 1–14 … T5 40–50,
//!   deeper in the band = higher) + HL's archetype tier offset (+0/+0/+1/+2/+3/+4). Dungeon
//!   creatures sit in T1 (the castle-adjacent dungeons) until the world-tiers census exists; with
//!   `dungeon.enemy_level_by_tier` (rc138) they take their dungeon's band ([`dungeon_enemy_level`]).
//! - **The Year cap**: CL never passes `8 + 6 × Year`. At the cap the bar fills, and up to one
//!   more level's XP is *banked* for the next promotion; the rest is discarded (told once).
//! - **PvP** (open-world knock-outs between students): `40 × opponent CL × diff × repeat`, the
//!   same-account-pair decay over 24 h, the minimum-engagement rule (no AFK feeding) and the
//!   daily soft cap. Every win is recorded in `pvp_results` (store migration 4), rewarded or not.
//!
//! XP is flushed to the store on every level-up and at most every 5 s otherwise.

use std::collections::HashMap;

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, MessageSender, server::ClientOf};
use shared::{
    combat::{CombatState, Cooldowns, PlayerId, Vitals},
    enemy::{Creature, LastAttacker},
    net::{PlayerName, PlayerWorld},
    school::*,
};

use super::{SchoolData, Student, commit};
use crate::{ServerPlayer, store::Store, store::school::SchoolOp};

/// `enemies.rs` trims its hook vectors when they grow past these (`drain(..half)`).
const LOOT_TRIM: (usize, usize) = (256, 128);
const DMG_TRIM: (usize, usize) = (512, 256);

/// A creature's tracked damage, by attacker.
#[derive(Default)]
struct Credit {
    by: HashMap<u64, f32>,
    last: f32,
}

#[derive(Resource, Default)]
pub struct CombatXp {
    dmg_cursor: usize,
    loot_cursor: usize,
    credit: HashMap<u64, Credit>,
    /// PvP fights by (lower pid, higher pid).
    fights: HashMap<(u64, u64), Fight>,
    /// Per player: previous hp, previous `last_hit`, previous `global_ready`, knocked out.
    seen: HashMap<u64, (f32, u32, u32, bool)>,
    /// Accepted casts (real s) by player, for the engagement rule.
    casts: HashMap<u64, Vec<f32>>,
    pub stats: XpStats,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct XpStats {
    pub kills_credited: u32,
    pub xp_granted: u64,
    pub levels: u32,
    pub discarded: u64,
    pub pvp_wins: u32,
    pub pvp_rewarded: u32,
}

#[derive(Default, Clone, Copy)]
struct Fight {
    start: f32,
    last: f32,
    /// Damage dealt by the lower / higher pid.
    dealt: (f32, f32),
}

/// Archetype offset of HL's `EnemyDefinition.Level` tier 0-5.
fn tier_offset(tier: u8) -> u8 {
    [0, 0, 1, 2, 3, 4][tier.min(5) as usize]
}

/// The zone band (floor, top) by distance from the castle (metres).
pub fn band(dist_m: f32) -> (u8, u8) {
    match dist_m {
        d if d < 600.0 => (1, 14),
        d if d < 1200.0 => (12, 22),
        d if d < 1800.0 => (20, 32),
        d if d < 2500.0 => (30, 42),
        _ => (40, 50),
    }
}

/// A spawn's enemy level: its band, its depth in the band, plus the archetype offset.
pub fn enemy_level(dist_m: f32, dungeon: bool, tier: u8) -> u8 {
    let (lo, hi, frac) = if dungeon {
        (2, 14, 0.25)
    } else {
        let (lo, hi) = band(dist_m);
        let (a, b) = match lo {
            1 => (0.0, 600.0),
            12 => (600.0, 1200.0),
            20 => (1200.0, 1800.0),
            30 => (1800.0, 2500.0),
            _ => (2500.0, 4000.0),
        };
        (lo, hi, ((dist_m - a) / (b - a)).clamp(0.0, 1.0))
    };
    let span = (hi - lo).saturating_sub(4) as f32;
    (lo + (span * frac).round() as u8 + tier_offset(tier)).clamp(1, MAX_COMBAT_LEVEL)
}

/// The zone bands (floor, top) T1..T5 (progression.md §6.1; [`band`] by distance).
pub const BANDS: [(u8, u8); 5] = [(1, 14), (12, 22), (20, 32), (30, 42), (40, 50)];

/// rc138 (`dungeon.enemy_level_by_tier`): a dungeon enemy's level from its danger band: the band's middle plus the
/// archetype offset (T1 6-10, T2 15-19, T3 24-28, T4 34-38, T5 43-47).
pub fn dungeon_enemy_level(band: u8, tier: u8) -> u8 {
    let (lo, hi) = BANDS[band.clamp(1, 5) as usize - 1];
    let span = (hi - lo).saturating_sub(4) as f32;
    (lo + (span * 0.5).round() as u8 + tier_offset(tier)).clamp(1, MAX_COMBAT_LEVEL)
}

/// The level of an enemy of archetype `tier` in `world`, `dist_m` from the castle: [`enemy_level`], or with
/// `by_tier` (`dungeon.enemy_level_by_tier`) a dungeon's band ([`dungeon_enemy_level`]; `cfg` is read once, on first need).
fn level_in(world: Option<&PlayerWorld>, dist_m: f32, tier: u8, by_tier: bool, cfg: &mut Option<crate::dungeon_loot::LootConfig>) -> u8 {
    match world {
        Some(PlayerWorld::Dungeon(key)) if by_tier => {
            dungeon_enemy_level(cfg.get_or_insert_with(crate::dungeon_loot::LootConfig::load_or_default).band_of(key), tier)
        }
        w => enemy_level(dist_m, matches!(w, Some(PlayerWorld::Dungeon(_))), tier),
    }
}

/// Rank multiplier: dungeon bosses 25, elites ("Jacked", top tier) 3, everyone else 1.
pub fn rank_mult(kind: &str, def: &str, tier: u8) -> f32 {
    let d = def.to_ascii_lowercase();
    if matches!(kind, "tombprotector_boss" | "goblin_ranrok" | "rookwood") {
        25.0
    } else if d.contains("jacked") || d.contains("elite") || tier >= 5 {
        3.0
    } else {
        1.0
    }
}

/// Adds XP to a record, levelling up within the Year cap. Returns (levels gained, discarded).
pub fn grant(st: &mut Student, amount: i64) -> (u8, i64) {
    if amount <= 0 {
        return (0, 0);
    }
    st.xp += amount;
    settle(st)
}

/// Converts XP into levels up to the cap; overflow at the cap goes to the bank (one level max).
pub fn settle(st: &mut Student) -> (u8, i64) {
    let cap = if st.gated { cl_cap(st.year) } else { MAX_COMBAT_LEVEL };
    let mut gained = 0;
    // A promotion raised the cap: the bank is spent first.
    if st.cl < cap && st.banked_xp > 0 {
        st.xp += std::mem::take(&mut st.banked_xp);
    }
    loop {
        let need = xp_to_next(st.cl) as i64;
        if need == 0 {
            // CL 50: nothing further to earn.
            let lost = st.xp.max(0);
            st.xp = 0;
            return (gained, lost);
        }
        if st.xp < need {
            return (gained, 0);
        }
        if st.cl >= cap {
            // Full bar at the cap; the rest banks (up to one level) or is discarded.
            let over = st.xp - need;
            st.xp = need;
            let room = (xp_to_next(cap) as i64 - st.banked_xp).max(0);
            let banked = over.min(room);
            st.banked_xp += banked;
            return (gained, over - banked);
        }
        st.xp -= need;
        st.cl += 1;
        gained += 1;
    }
}

/// Inserts [`LastAttacker`] on players (creatures already have it; `combat`'s projectile and
/// blast paths and the cone hook write it), so PvP knock-outs have an attacker.
pub fn tag_players(mut commands: Commands, q: Query<Entity, (Added<ServerPlayer>, Without<LastAttacker>)>) {
    for e in &q {
        commands.entity(e).insert(LastAttacker::default());
    }
}

/// PvM: damage and kills from the enemies hooks.
pub fn pvm(
    time: Res<Time<Real>>,
    mut xp: ResMut<CombatXp>,
    dmg: Option<Res<crate::enemies::CombatXpEvents>>,
    loot: Option<Res<crate::enemies::LootDrops>>,
    data: Res<SchoolData>,
    store: Option<Res<Store>>,
    creatures: Query<(&PlayerId, &Creature, &Position, &PlayerWorld, Has<crate::worldboss::WorldBoss>)>,
    mut students: Query<(&PlayerId, &PlayerName, &ServerPlayer, &mut Student)>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    (clears, bodies): (Option<ResMut<crate::enemies::CampClears>>, Query<(&PlayerId, &Position, &PlayerWorld), (With<Student>, Without<Creature>)>),
) {
    let now = time.elapsed_secs();
    let xp = &mut *xp;
    if let Some(dmg) = dmg {
        let start = cursor(&mut xp.dmg_cursor, dmg.0.len(), DMG_TRIM);
        for ev in &dmg.0[start..] {
            let c = xp.credit.entry(ev.instance).or_default();
            *c.by.entry(ev.attacker).or_default() += ev.amount.max(0.0);
            c.last = now;
        }
        xp.dmg_cursor = dmg.0.len();
    }
    let castle = data.great_hall.map_or(Vec3::ZERO, |i| data.places[i].feet);
    let (mut bands, by_tier) = (None, crate::dungeon_loot::ENEMY_LEVEL_BY_TIER.get());
    // A bandit camp cleared (HL `Challenge_Progress_BanditCamps`): its bonus to the players there.
    if let Some(mut clears) = clears
        && !clears.0.is_empty()
    {
        for c in std::mem::take(&mut clears.0) {
            let bonus = XP_CAMP_CLEAR.get();
            if bonus <= 0.0 {
                continue;
            }
            let who: Vec<u64> = bodies.iter().filter(|b| *b.2 == c.world && b.1.0.distance(c.center) <= c.radius).map(|b| b.0.0).take(5).collect();
            if who.is_empty() {
                continue;
            }
            let dist = Vec3::new(c.center.x - castle.x, 0.0, c.center.z - castle.z).length();
            let level = level_in(Some(&c.world), dist, 0, by_tier, &mut bands);
            let n = who.len();
            for id in who {
                let Some((_, name, sp, mut st)) = students.iter_mut().find(|s| s.0.0 == id) else { continue };
                let got = (group_share(bonus, n) * diff_mult(level as i32, st.cl as i32)).round() as i64;
                if got < 1 {
                    continue;
                }
                let what = format!("clearing camp {} ({} defeated, level {level}{})", c.camp, c.defeated, if n > 1 { format!(", {n} sharing") } else { String::new() });
                award(&mut xp.stats, store.as_deref(), &mut links, name, sp, &mut st, got, &what, "camp");
            }
        }
    }
    let Some(loot) = loot else { return };
    let start = cursor(&mut xp.loot_cursor, loot.0.len(), LOOT_TRIM);
    for drop in &loot.0[start..] {
        let credit = xp.credit.remove(&drop.instance).unwrap_or_default();
        let found = creatures.iter().find(|c| c.0.0 == drop.instance);
        // rc102: a world boss pays its own credit (`crate::worldboss::credit`, through [`award_world_boss`]).
        if found.is_some_and(|c| c.4) {
            continue;
        }
        let max_hp = found.map_or(100.0, |c| c.1.max_hp).max(1.0);
        let dist = Vec3::new(drop.feet.x - castle.x, 0.0, drop.feet.z - castle.z).length();
        let level = level_in(found.map(|c| c.3), dist, drop.level, by_tier, &mut bands);
        let rank = rank_mult(&drop.kind, &drop.enemy, drop.level);
        // Credited: ≥ 10 % of max HP, plus the fatal hit; the top 5 by damage share.
        let mut who: Vec<(u64, f32)> = credit.by.into_iter().filter(|(_, d)| *d >= CREDIT_SHARE.get() * max_hp).collect();
        if drop.credit != 0 && !who.iter().any(|w| w.0 == drop.credit) {
            who.push((drop.credit, f32::MAX));
        }
        who.retain(|(id, _)| students.iter().any(|s| s.0.0 == *id));
        // Social pass: study group mates near the kill are credited too (the party share below
        // splits it: `group_share`), after everyone who fought for it.
        let fought: std::collections::HashSet<u64> = who.iter().map(|w| w.0).collect();
        if !fought.is_empty() {
            let near: Vec<(u64, Vec3, PlayerWorld)> = bodies.iter().map(|b| (b.0.0, b.1.0, b.2.clone())).collect();
            who.extend(crate::groups::credit_mates(&fought, drop.feet, &drop.world, &near).into_iter().map(|m| (m, 0.0)));
        }
        who.sort_by(|a, b| b.1.total_cmp(&a.1));
        who.truncate(5);
        if who.is_empty() {
            continue;
        }
        let n = who.len();
        // HL's family weights (`ExperienceActions` `*Kill`) on every non-boss kill.
        let family = if XP_HL_FAMILIES.get() && rank < 25.0 { family_weight(&drop.kind) } else { 1.0 };
        let base = kill_xp_base(level, rank) * family;
        for (id, _) in who {
            let Some((_, name, sp, mut st)) = students.iter_mut().find(|s| s.0.0 == id) else { continue };
            let mult = diff_mult(level as i32, st.cl as i32);
            let got = group_share(base, n) * mult;
            xp.stats.kills_credited += 1;
            if got < 1.0 {
                info!("school: {} defeats {} (level {level}): grey, no combat XP (CL {})", name.0, drop.enemy, st.cl);
                continue;
            }
            let got = got.round() as i64;
            award(&mut xp.stats, store.as_deref(), &mut links, name, sp, &mut st, got, &format!("{} (level {level}{})", drop.enemy, if n > 1 { format!(", {n} sharing") } else { String::new() }), "kill");
        }
    }
    xp.loot_cursor = loot.0.len();
    // Creatures that recovered or left: forget stale damage.
    xp.credit.retain(|_, c| now - c.last < 300.0);
}

/// rc102 (`crate::worldboss`, progression §2.1): one credited student's world-boss kill XP: `rank` × the kill XP at
/// `level`, the group share for `n` credited (at most 5 share it, as any kill), the level difference. Returns the XP.
pub(crate) fn award_world_boss(
    xp: &mut CombatXp,
    store: Option<&Store>,
    links: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    (name, sp, st): (&PlayerName, &ServerPlayer, &mut Student),
    level: u8,
    rank: f32,
    n: usize,
    what: &str,
) -> i64 {
    xp.stats.kills_credited += 1;
    let got = (group_share(kill_xp_base(level, rank), n.clamp(1, 5)) * diff_mult(level as i32, st.cl as i32)).round() as i64;
    if got < 1 {
        info!("school: {} defeats {what} (level {level}): grey, no combat XP (CL {})", name.0, st.cl);
        return 0;
    }
    award(&mut xp.stats, store, links, name, sp, st, got, &format!("{what} (level {level}, world boss{})", if n > 1 { format!(", {n} credited") } else { String::new() }), "worldboss");
    got
}

/// Where to resume reading a hook vector the producer trims by `drain(..half)` past `max`.
fn cursor(cur: &mut usize, len: usize, (_, half): (usize, usize)) -> usize {
    if len < *cur {
        // A trim happened since the last read: the unread tail moved down by `half`.
        *cur = cur.saturating_sub(half).min(len);
    }
    *cur
}

/// Grants combat XP to one student and tells them.
fn award(
    stats: &mut XpStats,
    store: Option<&Store>,
    links: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    name: &PlayerName,
    sp: &ServerPlayer,
    st: &mut Student,
    got: i64,
    what: &str,
    source: &str,
) {
    let before = st.cl;
    // rc100: Well Fed at a meal (+5 %).
    let fed = super::wellfed::fed(st, crate::store::now());
    let got = (super::wellfed::boost(st, crate::store::now(), got as f32) * st.sheet.mul(shared::bloodline::Attr::Scholarship)).round() as i64;
    let what = if fed { format!("{what}, Well Fed") } else { what.to_owned() };
    let what = what.as_str();
    let (up, lost) = grant(st, got);
    stats.xp_granted += got as u64;
    stats.discarded += lost.max(0) as u64;
    st.dirty = true;
    st.xp_unsaved = true;
    info!("school: {} +{got} combat XP for {what} (CL {} {}/{}, banked {})", name.0, st.cl, st.xp, xp_to_next(st.cl), st.banked_xp);
    super::event(links, sp.link, SchoolEventKind::Combat, format!("+{got} combat XP ({what})"), 0);
    if up > 0 {
        stats.levels += up as u32;
        info!("school: {} reaches Combat Level {} (was {before})", name.0, st.cl);
        super::event(links, sp.link, SchoolEventKind::Combat, format!("Combat Level {}!", st.cl), 0);
        if let Some((_, c)) = st.ids {
            commit(
                store,
                st,
                None,
                vec![st.progress_op(), SchoolOp::Ledger { track: "combat".into(), delta: up as i64, source_kind: source.into(), source_ref: what.into(), idem: format!("cl:{c}:{}", st.cl) }],
            );
            st.xp_unsaved = false;
        }
    }
    if lost > 0 {
        info!("school: {} is at the Year {} cap (CL {}); {lost} XP over the banked level discarded", name.0, st.year, st.cl);
        if !st.cap_told {
            st.cap_told = true;
            super::event(
                links,
                sp.link,
                SchoolEventKind::Combat,
                format!("{} (one level's XP is banked)", cap_text(st.year)),
                0,
            );
        }
    }
}

/// PvP: knock-outs between students (open world), with the anti-farm rules.
pub fn pvp(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut xp: ResMut<CombatXp>,
    store: Option<Res<Store>>,
    mut students: Query<(&PlayerId, &PlayerName, &ServerPlayer, &Vitals, &CombatState, &Cooldowns, &LastAttacker, &mut Student)>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let xp = &mut *xp;
    // 1. Hits, casts and knock-outs since last frame.
    let mut kos: Vec<(u64, u64)> = vec![];
    for (pid, _, _, vit, st, cd, la, _) in &students {
        let ko = st.knocked_out(tick);
        let prev = xp.seen.insert(pid.0, (vit.hp, st.last_hit, cd.global_ready, ko));
        let Some((hp0, hit0, gcd0, ko0)) = prev else { continue };
        if cd.global_ready != gcd0 {
            xp.casts.entry(pid.0).or_default().push(now);
        }
        let hit_by_player = st.last_hit != hit0 && la.0 != 0 && la.0 != pid.0;
        if hit_by_player && vit.hp < hp0 {
            let key = (pid.0.min(la.0), pid.0.max(la.0));
            let f = xp.fights.entry(key).or_insert(Fight { start: now, last: now, dealt: (0.0, 0.0) });
            if now - f.last > 60.0 {
                *f = Fight { start: now, last: now, dealt: (0.0, 0.0) };
            }
            f.last = now;
            if la.0 == key.0 {
                f.dealt.0 += hp0 - vit.hp;
            } else {
                f.dealt.1 += hp0 - vit.hp;
            }
        }
        if ko && !ko0 && la.0 != 0 && la.0 != pid.0 {
            kos.push((la.0, pid.0));
        }
    }
    for v in xp.casts.values_mut() {
        v.retain(|t| now - *t < 120.0);
    }
    xp.fights.retain(|_, f| now - f.last < 120.0);
    // 2. Each knock-out by a student: a PvP result.
    for (winner, loser) in kos {
        let (Some(w), Some(l)) = (students.iter().find(|s| s.0.0 == winner), students.iter().find(|s| s.0.0 == loser)) else { continue };
        let key = (winner.min(loser), winner.max(loser));
        let f = xp.fights.remove(&key).unwrap_or(Fight { start: now, last: now, dealt: (0.0, 0.0) });
        let loser_damage = if loser == key.0 { f.dealt.0 } else { f.dealt.1 };
        let duration = now - f.start;
        let loser_casts = xp.casts.get(&loser).map_or(0, |v| v.iter().filter(|t| **t >= f.start - 1.0).count() as u32);
        let (opp_cl, opp_acct, opp_char, opp_name) = (l.7.cl, l.7.ids.map_or(-(loser as i64), |i| i.0), l.7.ids.map_or(0, |i| i.1), l.1.0.clone());
        let my_cl = w.7.cl;
        let unix = crate::store::now();
        let Some((_, wname, wsp, _, _, _, _, mut wst)) = students.iter_mut().find(|s| s.0.0 == winner) else { continue };
        let prior = wst.pvp_recent.iter().filter(|(a, at)| *a == opp_acct && unix - at < 86_400).count() as u32;
        // G30: the winner's real (level-dependent) maximum, the same `health_for` `combat::MaxHealth` holds.
        let engaged = pvp_engaged(loser_damage, health_for(my_cl), duration, loser_casts);
        let mut flags = vec![];
        let mut got = 0.0;
        if !engaged {
            flags.push("no-engagement");
        } else {
            got = pvp_xp(opp_cl, my_cl, prior);
            if prior > 0 {
                flags.push("repeat");
            }
            if wst.day_pvp_wins >= PVP_DAILY_FULL.get() {
                got *= PVP_AFTER_CAP.get();
                flags.push("daily-cap");
            }
            if got < 1.0 {
                flags.push("no-xp");
            }
        }
        let got = got.round() as i64;
        xp.stats.pvp_wins += 1;
        info!(
            "school: PvP — {} knocks out {opp_name} (CL {opp_cl} vs {my_cl}): {duration:.0} s, loser dealt {loser_damage:.0} in {loser_casts} cast(s), win #{} vs that account today → {got} XP [{}]",
            wname.0,
            prior + 1,
            flags.join(",")
        );
        wst.pvp_recent.push((opp_acct, unix));
        let mut ops = vec![SchoolOp::Pvp {
            kind: "open-world".into(),
            winner_acct: wst.ids.map_or(-(winner as i64), |i| i.0),
            loser_acct: opp_acct,
            loser_char: opp_char,
            duration_ms: (duration * 1000.0) as i64,
            loser_damage,
            loser_casts,
            xp: got,
            flags: flags.join(","),
        }];
        if got > 0 {
            xp.stats.pvp_rewarded += 1;
            wst.day_pvp_wins += 1;
            ops.push(SchoolOp::Counter { day: utc_day(unix), key: "pvp_wins".into(), delta: 1 });
        } else if !engaged {
            super::event(&mut links, wsp.link, SchoolEventKind::Combat, format!("No combat XP: {opp_name} didn't fight back"), 0);
        } else {
            super::event(&mut links, wsp.link, SchoolEventKind::Combat, format!("No combat XP for beating {opp_name} again today"), 0);
        }
        commit(store.as_deref(), &wst, None, ops);
        if got > 0 {
            let what = format!("defeating {opp_name}");
            award(&mut xp.stats, store.as_deref(), &mut links, wname, wsp, &mut wst, got, &what, "pvp");
        }
    }
}

/// Unsaved XP goes to the store every 5 s.
pub fn flush(time: Res<Time<Real>>, mut next: Local<f32>, store: Option<Res<Store>>, mut q: Query<&mut Student>) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 5.0;
    for mut st in &mut q {
        if st.xp_unsaved {
            st.xp_unsaved = false;
            commit(store.as_deref(), &st, None, vec![st.progress_op()]);
        }
    }
}

/// G30 (upgrade checklist): keeps every student's [`crate::combat::MaxHealth`] on
/// `health_for(Combat Level)` — primed (clamp only) when the record loads, raised with a heal of
/// the gained maximum on a real level-up, lowered (clamp) if an admin or Year change lowers CL.
/// Writes `Vitals` only when the health actually moves, so replication stays change-only.
pub fn sync_max_health(mut q: Query<(&Student, &mut crate::combat::MaxHealth, &mut Vitals)>) {
    for (st, mut mh, mut vit) in &mut q {
        if !st.loaded || (mh.primed && mh.cl == st.cl && vit.hp <= mh.max) {
            continue;
        }
        let (mut m, mut hp) = (*mh, vit.hp);
        if m.retarget(st.cl, &mut hp) {
            *mh = m;
            if hp != vit.hp {
                vit.hp = hp;
            }
        }
    }
}

/// The Year cap's line (the notice when XP is first lost; rc133: the guide's line while capped).
pub fn cap_text(year: u8) -> String {
    format!("Combat Level is capped at {} in Year {year}: pass your exam to go further", cl_cap(year))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::appearance::House;

    fn student(year: u8, gated: bool) -> Student {
        let mut s = Student::new(House::Gryffindor, gated, None);
        s.year = year;
        s
    }

    #[test]
    fn levels_cap_and_bank() {
        let mut s = student(1, true);
        assert_eq!(grant(&mut s, 119), (0, 0));
        assert_eq!(s.cl, 1);
        assert_eq!(grant(&mut s, 1), (1, 0));
        assert_eq!((s.cl, s.xp), (2, 0));
        // Way past the Year 1 cap (14): full bar, one level banked, the rest discarded.
        let (_, lost) = grant(&mut s, 10_000_000);
        assert_eq!(s.cl, 14);
        assert_eq!(s.xp, xp_to_next(14) as i64);
        assert_eq!(s.banked_xp, xp_to_next(14) as i64);
        assert!(lost > 0);
        // Promotion: the bar and the bank turn into levels.
        s.year = 2;
        let (up, _) = settle(&mut s);
        assert!(up >= 1 && s.cl > 14 && s.cl <= cl_cap(2));
        assert_eq!(s.banked_xp, 0);
        // Ungated players are only capped at 50.
        let mut free = student(1, false);
        grant(&mut free, 100_000);
        assert!(free.cl > 14);
    }

    /// G30: max health follows Combat Level; loading clamps, a level-up heals the gained max.
    #[test]
    fn max_health_follows_level() {
        use crate::combat::MaxHealth;
        let mut world = World::new();
        let mut st = student(3, true);
        st.cl = 20;
        st.loaded = false;
        let e = world.spawn((st, MaxHealth::default(), Vitals { hp: 150.0, ..Vitals::default() })).id();
        let mut schedule = Schedule::default();
        schedule.add_systems(sync_max_health);
        schedule.run(&mut world);
        // Not loaded yet: untouched.
        assert_eq!(world.get::<Vitals>(e).unwrap().hp, 150.0);
        world.get_mut::<Student>(e).unwrap().loaded = true;
        schedule.run(&mut world);
        let max20 = health_for(20);
        assert_eq!(world.get::<MaxHealth>(e).unwrap().max, max20);
        assert_eq!(world.get::<Vitals>(e).unwrap().hp, max20.min(150.0));
        // Hurt, then a real level-up: the gained maximum is added, not a full heal.
        world.get_mut::<Vitals>(e).unwrap().hp = 50.0;
        world.get_mut::<Student>(e).unwrap().cl = 30;
        schedule.run(&mut world);
        assert_eq!(world.get::<Vitals>(e).unwrap().hp, 50.0 + health_for(30) - max20);
        // Knocked out (0 hp) players are not revived by a level-up.
        world.get_mut::<Vitals>(e).unwrap().hp = 0.0;
        world.get_mut::<Student>(e).unwrap().cl = 31;
        schedule.run(&mut world);
        assert_eq!(world.get::<Vitals>(e).unwrap().hp, 0.0);
        // CL lowered (Year change/admin): clamped down.
        world.get_mut::<Vitals>(e).unwrap().hp = health_for(31);
        world.get_mut::<Student>(e).unwrap().cl = 1;
        schedule.run(&mut world);
        assert_eq!(world.get::<Vitals>(e).unwrap().hp, 100.0);
        assert_eq!(crate::combat::max_hp(world.get::<MaxHealth>(e)), 100.0);
        assert_eq!(crate::combat::max_hp(None), shared::combat::MAX_HEALTH.get());
    }

    #[test]
    fn zone_levels() {
        assert_eq!(enemy_level(0.0, false, 0), 1);
        assert_eq!(enemy_level(599.0, false, 5), 14);
        assert_eq!(enemy_level(700.0, false, 1), 13);
        assert!(enemy_level(5000.0, false, 5) == 50);
        assert_eq!(rank_mult("goblin_ranrok", "Ranrok", 5), 25.0);
        assert_eq!(rank_mult("troll", "DW_Troll_Jacked", 3), 3.0);
        assert_eq!(rank_mult("spider", "Spider_Small", 1), 1.0);
    }

    /// rc138: `dungeon.enemy_level_by_tier` off (the default) keeps rc137's 4-8 in every dungeon; on, each band's
    /// enemies sit in the Combat Level band its entry warning names, an at-level student earns XP and a far
    /// over-level one none. The Overland never changes.
    #[test]
    fn dungeon_levels_by_tier() {
        assert!(!crate::dungeon_loot::ENEMY_LEVEL_BY_TIER.get(), "off by default");
        let cfg = crate::dungeon_loot::LootConfig::default();
        let w = |k: &str| PlayerWorld::Dungeon(k.into());
        let mut c = Some(cfg.clone());
        for key in ["Castle_Dungeon_1", "Pensieve_Tomb_1", "Sanctum_Dungeon_Cavern2"] {
            for tier in 0..=5 {
                let l = level_in(Some(&w(key)), 0.0, tier, false, &mut c);
                assert!(l == enemy_level(0.0, true, tier) && (4..=8).contains(&l), "off: {key} tier {tier} level {l}");
            }
        }
        // Today a Year 3 at the T3 floor (CL 20) earns nothing in a T3 dungeon.
        assert_eq!(diff_mult(enemy_level(0.0, true, 5) as i32, 20), 0.0);
        for on in [false, true] {
            assert_eq!(level_in(Some(&PlayerWorld::Overland), 700.0, 1, on, &mut c), enemy_level(700.0, false, 1));
            assert_eq!(level_in(None, 700.0, 1, on, &mut c), enemy_level(700.0, false, 1));
        }
        for (key, band) in [("Castle_Dungeon_1", 1), ("Cav_Dungeon_05", 2), ("Sanctum_Dungeon_Cavern2", 2), ("Cairn_Dungeon_8", 3), ("GobMine_Dungeon_07", 4), ("Pensieve_Tomb_1", 5)] {
            assert_eq!(cfg.band_of(key), band, "{key}");
            let (lo, hi) = BANDS[band as usize - 1];
            assert_eq!(lo, crate::dungeon_loot::band_requirement(band).1, "T{band} starts at the warning's Combat Level");
            for tier in 0..=5 {
                let l = level_in(Some(&w(key)), 0.0, tier, true, &mut c);
                assert!((lo..=hi).contains(&l), "T{band} tier {tier}: level {l} not in {lo}-{hi}");
                assert!(kill_xp_base(l, 1.0) * diff_mult(l as i32, l as i32) >= 10.0 * lo as f32, "an at-level student earns XP");
                assert_eq!(diff_mult(l as i32, l as i32 + 8), 0.0, "8 levels over: grey");
            }
        }
        // A Year 6 at CL 35 in the T2 crypt: grey.
        assert_eq!(diff_mult(level_in(Some(&w("Sanctum_Dungeon_Cavern2")), 0.0, 5, true, &mut c) as i32, 35), 0.0);
        assert_eq!((dungeon_enemy_level(1, 0), dungeon_enemy_level(2, 0), dungeon_enemy_level(3, 0), dungeon_enemy_level(4, 0), dungeon_enemy_level(5, 5)), (6, 15, 24, 34, 47));
    }

    /// rc138: `pvm` prices a dungeon kill at the dungeon's level (default: rc137's 4-8).
    #[test]
    fn pvm_dungeon_kill_level() {
        use crate::enemies::{CampClears, LootDrop, LootDrops};
        use shared::enemy::Creature;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.init_resource::<CombatXp>().init_resource::<SchoolData>().init_resource::<LootDrops>().init_resource::<CampClears>();
        app.add_systems(Update, pvm);
        let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(7), placed: true, spawned_at: 0.0, cell: None };
        let mut st = student(7, false);
        st.cl = 1;
        let world = PlayerWorld::Dungeon("Pensieve_Tomb_1".into());
        app.world_mut().spawn((PlayerId(7), PlayerName("Delver".into()), sp, st, Position(Vec3::ZERO), world.clone()));
        let body = Creature { kind: "darkwizard".into(), def: "DW_Test".into(), variant: 0, hostile: true, level: 0, max_hp: 100.0 };
        app.world_mut().spawn((PlayerId(100), body, Position(Vec3::ZERO), world.clone()));
        app.world_mut().resource_mut::<LootDrops>().0.push(LootDrop { enemy: "DW_Test".into(), kind: "darkwizard".into(), level: 0, items: vec![], feet: Vec3::ZERO, credit: 7, instance: 100, world });
        app.update();
        let level = if crate::dungeon_loot::ENEMY_LEVEL_BY_TIER.get() { dungeon_enemy_level(5, 0) } else { enemy_level(0.0, true, 0) };
        let want = (kill_xp_base(level, 1.0) * diff_mult(level as i32, 1)).round() as u64;
        assert_eq!(app.world().resource::<CombatXp>().stats.xp_granted, want, "level {level}");
    }

    /// rc138 report (ignored; needs the HL data): per danger band, each open dungeon's roster from HL's spawn volumes
    /// (`encounters.json`, the mean of each group's min-max), its combat XP a clear and an hour (two clears, the econ
    /// sims' rate) for a student at the band's level, with `dungeon.enemy_level_by_tier` off and on, against the
    /// Overland at the same level (`economy::sim_week`'s fighter: 40 kills an hour of its own level).
    /// `cargo test -p server dungeon_xp_hour_by_tier -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn dungeon_xp_hour_by_tier() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            println!("no HL data; skipped");
            return;
        };
        let dir = db.parent().unwrap();
        let enc = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path().join("encounters.json")).find(|p| p.is_file()).expect("encounters.json");
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(enc).unwrap()).unwrap();
        let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut tiers: HashMap<String, u8> = HashMap::new();
        let mut q = conn.prepare("SELECT EnemyID, Level FROM EnemyDefinition").unwrap();
        for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1).unwrap_or(1.0)))).unwrap().flatten() {
            tiers.insert(r.0, r.1 as u8);
        }
        let cfg = crate::dungeon_loot::LootConfig::default();
        let keys: Vec<String> = cfg.dungeon_bands.keys().filter(|k| !shared::net::dungeon_sealed(k, k)).cloned().collect();
        let world_of = |level: &str| -> Option<String> {
            let l = level.to_ascii_lowercase();
            if l.contains("/missions/") || l.contains("/worldevents/") || l.contains("/challenges/") || l.starts_with("/game/levels/overland") {
                return None;
            }
            let leaf = l.rsplit('/').next().unwrap_or("").to_owned();
            hlassets::worldindex::dungeon_key_for_level(level)
                .filter(|k| keys.contains(k))
                .or_else(|| keys.iter().find(|k| leaf.starts_with(&format!("sub_{}_", k.to_ascii_lowercase())) || leaf == k.to_ascii_lowercase()).cloned())
        };
        // world -> [(enemy id, mean count)]
        let mut roster: std::collections::BTreeMap<String, Vec<(String, f32)>> = Default::default();
        for d in v.get("dovs").and_then(|d| d.as_array()).into_iter().flatten() {
            let Some(w) = world_of(d.get("level").and_then(|x| x.as_str()).unwrap_or("")) else { continue };
            for i in d.get("items").and_then(|x| x.as_array()).into_iter().flatten().filter(|i| i.get("ty").and_then(|t| t.as_str()) == Some("EnemyDefinition")) {
                let (Some(id), Some(lo), Some(hi)) = (i.get("name").and_then(|x| x.as_str()), i.get("min").and_then(|x| x.as_u64()), i.get("max").and_then(|x| x.as_u64())) else { continue };
                if crate::enemies::kind_of(id).is_some() {
                    roster.entry(w.clone()).or_default().push((id.to_owned(), (lo + hi) as f32 / 2.0));
                }
            }
        }
        let clear = |w: &str, band: u8, cl: u8, on: bool| -> (f32, f32) {
            let (mut n, mut xp) = (0.0, 0.0);
            for (id, k) in roster.get(w).into_iter().flatten() {
                let kind = crate::enemies::kind_of(id).unwrap();
                let tier = tiers.get(id).copied().unwrap_or(1);
                let level = if on { dungeon_enemy_level(band, tier) } else { enemy_level(0.0, true, tier) };
                let rank = rank_mult(kind, id, tier);
                let family = if XP_HL_FAMILIES.get() && rank < 25.0 { family_weight(kind) } else { 1.0 };
                n += k;
                xp += k * kill_xp_base(level, rank) * family * diff_mult(level as i32, cl as i32);
            }
            (n, xp)
        };
        println!("\n| tier | at CL | dungeon | enemies a clear | XP a clear off | XP a clear on | XP/h off | XP/h on | Overland XP/h at the CL |");
        println!("|---|---:|---|---:|---:|---:|---:|---:|---:|");
        for band in 1..=5u8 {
            let cl = dungeon_enemy_level(band, 0);
            let overland = 40.0 * kill_xp_base(cl, 1.0);
            for w in keys.iter().filter(|k| cfg.band_of(k) == band) {
                let ((n, off), (_, on)) = (clear(w, band, cl, false), clear(w, band, cl, true));
                println!("| T{band} | {cl} | {w} | {n:.0} | {off:.0} | {on:.0} | {:.0} | {:.0} | {overland:.0} |", off * 2.0, on * 2.0);
            }
        }
    }

    /// `pvm` with the family weights and the camp-clear bonus (World test with the enemies hooks).
    #[test]
    fn pvm_family_weights_and_camp_bonus() {
        use crate::enemies::{CampClears, CampCleared, LootDrop, LootDrops};
        use bevy::time::TimeUpdateStrategy;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(16)));
        app.init_resource::<CombatXp>().init_resource::<SchoolData>().init_resource::<LootDrops>().init_resource::<CampClears>();
        app.add_systems(Update, pvm);
        let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(7), placed: true, spawned_at: 0.0, cell: None };
        let mut st = student(7, false);
        st.cl = 1;
        let me = app.world_mut().spawn((PlayerId(7), PlayerName("Hunter".into()), sp, st, Position(Vec3::new(5.0, 0.0, 0.0)), PlayerWorld::Overland)).id();
        let drop = |kind: &str, instance: u64| LootDrop { enemy: kind.into(), kind: kind.into(), level: 0, items: vec![], feet: Vec3::ZERO, credit: 7, instance, world: PlayerWorld::Overland };
        // Level 1 (at the castle), CL 1: a dark wizard pays 10, a goblin 5, a troll 25.
        app.world_mut().resource_mut::<LootDrops>().0.extend([drop("darkwizard", 1), drop("goblin_melee", 2), drop("troll", 3)]);
        app.update();
        let xp_of = |app: &App| { let s = app.world().get::<Student>(me).unwrap(); (s.cl, s.xp) };
        let total = |app: &App| app.world().resource::<CombatXp>().stats.xp_granted;
        assert_eq!(total(&app), if XP_HL_FAMILIES.get() { 10 + 5 + 25 } else { 30 });
        // A camp cleared 10 m away: the bonus (HL 80 at level 1); one 500 m away pays nobody.
        app.world_mut().resource_mut::<CampClears>().0.extend([
            CampCleared { camp: "BC_TEST".into(), center: Vec3::new(15.0, 0.0, 0.0), radius: 40.0, world: PlayerWorld::Overland, defeated: 4 },
            CampCleared { camp: "BC_FAR".into(), center: Vec3::new(500.0, 0.0, 0.0), radius: 40.0, world: PlayerWorld::Overland, defeated: 4 },
        ]);
        let before = total(&app);
        app.update();
        assert_eq!(total(&app) - before, XP_CAMP_CLEAR.get().round() as u64);
        assert!(app.world().resource::<CampClears>().0.is_empty(), "taken");
        assert!(xp_of(&app).0 >= 1);
    }

    #[test]
    fn cursor_follows_trims() {
        let mut c = 256;
        // 257 pushed, trimmed to 129: the one unread entry is the last.
        assert_eq!(cursor(&mut c, 129, LOOT_TRIM), 128);
        let mut c = 10;
        assert_eq!(cursor(&mut c, 12, LOOT_TRIM), 10);
    }
}
