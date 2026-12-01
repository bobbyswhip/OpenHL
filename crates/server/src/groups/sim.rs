//! Social pass proof (docs/design/social.md §6): a study group and solo players play the same week
//! through the real code paths: the quest engine (`quests::content` catalog, `model::Book`, daily /
//! weekly tasks, gold once per account and period), the kill-credit share (`party::mates_near` via
//! [`super::credit_mates`]), the dungeon rolls (`dungeon_loot::roll`), the daily purse
//! (`economy::EconomyDaily::purse`) and the cache split (`party::split_cache`).
//!
//! The same four characters (their daily tasks are seeded by character) play 7 days, two T1 dungeon
//! visits and an Overland patrol a day, three ways:
//! - **solo, full effort**: each alone (its own dungeon: no race for the cache, the best case for a
//!   solo player), killing enough to finish every kill task on its own;
//! - **group**: the four in one study group, each doing a quarter of that killing, with shared credit;
//! - **group, shared credit off**: the same quarter effort, each credited only for their own kills.
//!
//! (One account can't have two characters online at once: a newer session freezes the older one. A
//! player with a second *account* in their group gets that account's share of a cache, which is a
//! split of one roll, never an extra roll: `party::tests::a_split_cache_never_pays_more_and_alts_add_nothing`.)
//!
//! Pass: shared credit lets a group finish what each member alone (at a quarter of the effort)
//! couldn't; the group's gold per account never exceeds what a solo player earns by doing it all
//! (quest gold stays once per account and period; the cache is split, never multiplied).
//! `cargo test -p server study_group_sim -- --nocapture` prints the table.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use shared::net::PlayerWorld;

use super::party::{Groups, split_cache};
use crate::{
    dungeon_loot::{ChestKind, LootConfig, roll},
    economy::{EconomyDaily, PurseCheck},
    quests::{
        content::{WorldFacts, build},
        model::{Area, Book, Ctx, Ev, Outcome, Reward},
    },
};

const DAYS: i64 = 7;
/// Monday 2026-11-02 (UTC day number).
const FIRST_DAY: i64 = 20_760;
/// A solo player's kills per dungeon visit and per Overland patrol (a group member does a quarter).
const KILLS_PER_VISIT: u32 = 12;
const OVERLAND_KILLS: u32 = 8;
const STASHES: u32 = 3;

struct Bot {
    id: u64,
    acct: i64,
    chr: i64,
    book: Book,
    quest_gold: u32,
    purse_gold: u32,
    credited: u32,
    completed: u32,
}

#[derive(Default)]
struct Report {
    /// account → gold (quests, purse).
    gold: HashMap<i64, (u32, u32)>,
    credited: Vec<u32>,
    completed: Vec<u32>,
}

fn families(i: u32) -> &'static str {
    ["goblin", "spider", "darkwizard"][(i % 3) as usize]
}

struct World {
    cat: crate::quests::model::Catalog,
    cfg: LootConfig,
    daily: EconomyDaily,
    claims: HashSet<(i64, String)>,
}

impl World {
    fn ctx(bot: &Bot, now: i64) -> Ctx<'static> {
        Ctx { year: 2, now, character: bot.chr, own_room: None, dungeon: None }
    }

    fn apply(&mut self, bot: &mut Bot, now: i64, ev: &Ev) {
        let ctx = Self::ctx(bot, now);
        for o in bot.book.apply(&self.cat, &ctx, ev) {
            if let Outcome::Completed { inst, def } = o {
                bot.completed += 1;
                let Some(d) = self.cat.quest(&def) else { continue };
                // Quest gold once per account (and period, which the instance id carries).
                if self.claims.insert((bot.acct, inst.clone())) {
                    bot.quest_gold += d.rewards.iter().map(|r| if let Reward::Gold(n) = r { *n } else { 0 }).sum::<u32>();
                }
            }
        }
    }

    fn start_day(&mut self, bot: &mut Bot, now: i64) {
        let ctx = Self::ctx(bot, now);
        let offered = Book::offered(&self.cat, &ctx, "Hufflepuff", 3, 2, 0);
        for o in bot.book.refresh(&self.cat, &ctx, &offered) {
            if let Outcome::Available { inst } = o {
                bot.book.accept(&inst);
            }
        }
    }

    /// A chest's gold for `acct`: the roll's gold if this is the account's purse of the day.
    fn purse(&mut self, acct: i64, dungeon: &str, stamp: i64) -> bool {
        self.daily.purse(None, acct, dungeon, stamp, crate::dungeon_loot::PURSES_DAILY.get()) == PurseCheck::Pays
    }
}

/// One visit of `party` (bot indices) to `dungeon`: kills, stashes, the cache.
#[allow(clippy::too_many_arguments)]
fn visit(w: &mut World, bots: &mut [Bot], party: &[usize], dungeon: &str, stamp: i64, now: i64, shared_credit: bool, seed: u64, kills: u32) {
    let world = PlayerWorld::Dungeon(dungeon.into());
    let bodies: Vec<(u64, Vec3, PlayerWorld)> = party.iter().map(|&b| (bots[b].id, Vec3::new(b as f32, 0.0, 0.0), world.clone())).collect();
    for &b in party {
        let ev = Ev::EnterDungeon { key: dungeon.into() };
        w.apply(&mut bots[b], now, &ev);
    }
    // Every member lands `kills` kills; mates present share the credit.
    for &killer in party {
        for k in 0..kills {
            let mut who: HashSet<u64> = [bots[killer].id].into();
            if shared_credit {
                who.extend(super::credit_mates(&who, Vec3::ZERO, &world, &bodies));
            }
            let ev = Ev::Defeat { family: families(k).into(), enemy: "sim".into(), named: false, area: Area::Dungeon };
            for &b in party {
                if who.contains(&bots[b].id) {
                    bots[b].credited += 1;
                    w.apply(&mut bots[b], now, &ev);
                }
            }
        }
    }
    // Stashes: one roll each per player (the real rule), gold only with the account's purse.
    for &b in party {
        for s in 0..STASHES {
            let r = roll(&w.cfg, 1, ChestKind::Stash, &format!("{dungeon}|stash{s}|{}|{seed}", bots[b].id), |_, _| vec![], |_, _| None);
            if r.gold > 0 && w.purse(bots[b].acct, dungeon, stamp) {
                bots[b].purse_gold += r.gold;
            }
            w.apply(&mut bots[b], now, &Ev::Chest { dungeon: true });
        }
    }
    // The cache: one roll; alone the opener takes it, a group splits it across its accounts.
    let opener = party[(seed as usize) % party.len()];
    let r = roll(&w.cfg, 1, ChestKind::Cache, &format!("{dungeon}|cache|{seed}"), |_, _| vec![], |_, _| None);
    let mut sharers = vec![(bots[opener].id, bots[opener].acct, true)];
    sharers.extend(party.iter().filter(|&&b| b != opener).map(|&b| (bots[b].id, bots[b].acct, true)));
    for s in sharers.iter_mut() {
        s.2 = r.gold == 0 || w.purse(s.1, dungeon, stamp);
    }
    for share in split_cache(&sharers, r.gold, &r.items) {
        let Some(b) = party.iter().copied().find(|&b| bots[b].id == share.player) else { continue };
        bots[b].purse_gold += share.gold;
        w.apply(&mut bots[b], now, &Ev::Chest { dungeon: true });
    }
}

/// One week of the four characters, in a group (with or without shared credit) or alone.
fn run(grouped: bool, shared_credit: bool) -> Report {
    let (cat, _) = build(None, &WorldFacts::default());
    let mut w = World { cat, cfg: LootConfig::stage_a(), daily: EconomyDaily::default(), claims: HashSet::new() };
    let mut bots: Vec<Bot> = (1..=4).map(|i| Bot { id: i, acct: i as i64, chr: i as i64, book: Book::default(), quest_gold: 0, purse_gold: 0, credited: 0, completed: 0 }).collect();
    let all: Vec<usize> = (0..4).collect();
    let mut g = Groups::default();
    if grouped {
        for m in 2..=4 {
            g.invite(1, m, 5, 0.0).unwrap();
            g.accept(m, 5, 0.0).unwrap();
        }
    }
    let _l = super::lock_published();
    super::publish(&g, &HashMap::new());
    let (kills, patrol) = if grouped { (KILLS_PER_VISIT / 4, OVERLAND_KILLS / 4) } else { (KILLS_PER_VISIT, OVERLAND_KILLS) };
    let mut seed = 0u64;
    for d in 0..DAYS {
        let day = FIRST_DAY + d;
        w.daily.pinned_day = Some(day);
        let now = day * 86_400 + 18 * 3600;
        for b in bots.iter_mut() {
            w.start_day(b, now);
        }
        for v in 0..2 {
            let stamp = now + v * 3600;
            if grouped {
                seed += 1;
                visit(&mut w, &mut bots, &all, &format!("Cave_T1_{v}"), stamp, now, shared_credit, seed, kills);
            } else {
                for &s in &all {
                    seed += 1;
                    visit(&mut w, &mut bots, &[s], &format!("Cave_T1_{v}_solo{s}"), stamp, now, shared_credit, seed, kills);
                }
            }
        }
        // An Overland patrol (together when grouped).
        let ov = PlayerWorld::Overland;
        let bodies: Vec<(u64, Vec3, PlayerWorld)> = if grouped { bots.iter().map(|b| (b.id, Vec3::ZERO, ov.clone())).collect() } else { vec![] };
        for killer in 0..bots.len() {
            for k in 0..patrol {
                let mut who: HashSet<u64> = [bots[killer].id].into();
                if shared_credit {
                    who.extend(super::credit_mates(&who, Vec3::ZERO, &ov, &bodies));
                }
                let ev = Ev::Defeat { family: families(k).into(), enemy: "sim".into(), named: false, area: Area::Overland };
                for bot in bots.iter_mut().filter(|b| who.contains(&b.id)) {
                    bot.credited += 1;
                    w.apply(bot, now, &ev);
                }
            }
        }
    }
    *super::PUBLISHED.write().unwrap_or_else(|e| e.into_inner()) = None;
    let mut r = Report::default();
    for b in &bots {
        let e = r.gold.entry(b.acct).or_default();
        e.0 += b.quest_gold;
        e.1 += b.purse_gold;
        r.credited.push(b.credited);
        r.completed.push(b.completed);
    }
    r
}

fn per_account(r: &Report) -> f32 {
    r.gold.values().map(|(q, p)| (q + p) as f32).sum::<f32>() / r.gold.len().max(1) as f32
}

fn mean(v: &[u32]) -> f32 {
    v.iter().sum::<u32>() as f32 / v.len().max(1) as f32
}

#[test]
fn study_group_sim() {
    let solo = run(false, false);
    let group = run(true, true);
    let group_off = run(true, false);
    let line = |label: &str, r: &Report| {
        let (q, p): (u32, u32) = r.gold.values().fold((0, 0), |a, g| (a.0 + g.0, a.1 + g.1));
        format!(
            "{label:<34} gold/account {:>6.1} (quests {q:>4}, purse+cache {p:>4}) | kills credited/char {:>5.1} | tasks done/char {:>4.1}",
            per_account(r),
            mean(&r.credited),
            mean(&r.completed)
        )
    };
    println!("study_group_sim: 4 characters, {DAYS} days, 2 T1 dungeons + a patrol a day");
    println!("{}", line("solo, full effort", &solo));
    println!("{}", line("group, quarter effort each", &group));
    println!("{}", line("group, quarter effort, no sharing", &group_off));
    // Shared credit: each member is credited for the group's kills, not just their own.
    assert!(mean(&group.credited) >= mean(&group_off.credited) * 3.5, "mates share the kills");
    assert!(mean(&group.completed) > mean(&group_off.completed), "shared credit finishes tasks a quarter of the effort can't");
    // No faucet: grouping never pays an account more than doing everything alone.
    assert!(per_account(&group) <= per_account(&solo) * 1.001, "group {:.1} g/account vs solo {:.1}", per_account(&group), per_account(&solo));
    let cache = |r: &Report| r.gold.values().map(|g| g.1).sum::<u32>();
    assert!(cache(&group) <= cache(&solo), "the cache split: {} vs {}", cache(&group), cache(&solo));
}
