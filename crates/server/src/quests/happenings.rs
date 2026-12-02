//! Server-wide happenings (docs/design/rp-loop.md §7): short timed events everyone online shares,
//! rotating on a real-time cadence (`quests.happening_every_s`, `quests.happening_len_s`).
//!
//! - **Duelling Club Hour**: every duel win pays its house extra points.
//! - **Incursion**: one enemy family (Ashwinders, goblins, spiders, poachers) is the target; every
//!   kill counts toward a shared server goal and pays the killer's house a point; reaching the goal
//!   pays everyone who took part.
//! - **Field Guide Hunt**: pages found pay house points.
//!
//! Rewards stay inside the two-track rule: house points and Galleons only.

use std::collections::HashSet;

use bevy::prelude::*;
use shared::quests::HappeningSync;

use super::model::{Ev, Reward};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    DuellingHour,
    Incursion { family: &'static str, label: &'static str },
    PageHunt,
    /// Economy Stage C (docs/design/economy.md §4.3): a poacher camp by a beast den cluster; its dens
    /// refill slowly and refuse captures until the camp is cleared (`crate::vivarium` places it).
    PoacherRaid,
}

impl Kind {
    /// The rotation (a happening id → its kind).
    pub fn rotation() -> Vec<Kind> {
        vec![
            Kind::Incursion { family: "ashwinder", label: "Ashwinder Incursion" },
            Kind::DuellingHour,
            Kind::Incursion { family: "goblin", label: "Goblin Raid" },
            Kind::PageHunt,
            Kind::Incursion { family: "spider", label: "Spider Swarm" },
            Kind::Incursion { family: "poacher", label: "Poacher Sweep" },
        ]
        .into_iter()
        // Economy Stage C (append-only): `OPENHL_POACHER_RAIDS=0` leaves it out.
        .chain(shared::social::env_on("OPENHL_POACHER_RAIDS").then_some(Kind::PoacherRaid))
        .collect()
    }
    /// Lore-loop §8: `rot` in a weighted order (smooth weighted round-robin over one cycle of the weights'
    /// sum): each kind comes `weight` times a cycle, spread out. A kind missing from `weights`, or weighted 0,
    /// still comes once (reweight, never remove); equal weights give `rot` as it is.
    pub fn weighted(rot: Vec<Kind>, weights: &[(String, u32)]) -> Vec<Kind> {
        let w: Vec<u32> = rot.iter().map(|k| weights.iter().find(|(id, _)| *id == k.id()).map_or(1, |x| x.1)).collect();
        spread_weighted(&rot, &w)
    }
    /// rc134: the students a happening needs online to be done at all (Duelling Club Hour: a duel takes two).
    pub fn min_students(&self) -> usize {
        if *self == Kind::DuellingHour { 2 } else { 1 }
    }
    /// An Incursion or a Poacher Raid: a raid the school clears or doesn't (lore-loop §8's Threat).
    pub fn is_raid(&self) -> bool {
        matches!(self, Kind::Incursion { .. } | Kind::PoacherRaid)
    }
    pub fn id(&self) -> String {
        match self {
            Kind::DuellingHour => "duelling_hour".into(),
            Kind::Incursion { family, .. } => format!("incursion_{family}"),
            Kind::PageHunt => "page_hunt".into(),
            Kind::PoacherRaid => "poacher_raid".into(),
        }
    }
    pub fn title(&self) -> String {
        match self {
            Kind::DuellingHour => "Duelling Club Hour".into(),
            Kind::Incursion { label, .. } => (*label).into(),
            Kind::PageHunt => "Field Guide Hunt".into(),
            Kind::PoacherRaid => "Poacher Raid".into(),
        }
    }
    pub fn text(&self) -> String {
        match self {
            Kind::DuellingHour => "Duel your fellow students: every win earns your house 3 points.".into(),
            Kind::Incursion { label, family } => format!("{label}! Defeat {}s anywhere in the Highlands: each one is a point for your house, and the whole school shares the goal.", super::model::item_label(family).to_lowercase()),
            Kind::PageHunt => "Loose Field Guide pages are everywhere: each one you find earns your house 2 points.".into(),
            Kind::PoacherRaid => "Poachers have made camp by a beast den. Its beasts can't be caught until the camp is cleared: every poacher defeated counts for the school.".into(),
        }
    }
}

/// One cycle of `items` by `weights` (smooth weighted round-robin; each weight at least 1, reduced by their
/// common divisor, so equal weights give `items` once in order).
pub fn spread_weighted<T: Clone>(items: &[T], weights: &[u32]) -> Vec<T> {
    let mut w: Vec<i64> = items.iter().enumerate().map(|(i, _)| weights.get(i).copied().unwrap_or(1).max(1) as i64).collect();
    let g = w.iter().fold(0i64, |a, &b| gcd(a, b)).max(1);
    w.iter_mut().for_each(|x| *x /= g);
    let total: i64 = w.iter().sum();
    let mut cur = vec![0i64; items.len()];
    let mut out = Vec::with_capacity(total as usize);
    for _ in 0..total {
        for (c, x) in cur.iter_mut().zip(&w) {
            *c += x;
        }
        let Some(i) = (0..items.len()).max_by_key(|&i| (cur[i], std::cmp::Reverse(i))) else { break };
        cur[i] -= total;
        out.push(items[i].clone());
    }
    out
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[derive(Clone, Debug)]
pub struct Running {
    pub kind: Kind,
    pub ends_at: f32,
    pub goal: Option<(u32, u32)>,
    /// rc114: kills the goal asks of each student who joined (`quests.incursion_goal_per_player`, read at the
    /// start; 0: the fixed goal) and the most it asks (`quests.incursion_goal`).
    pub per_player: u32,
    pub full: u32,
    pub joined: HashSet<Entity>,
    /// The shared goal was reached.
    pub paid: bool,
    /// Its reward went out (once).
    pub settled: bool,
    /// Economy Stage C: where it is (the poacher camp), for the waypoint.
    pub at: Option<Vec3>,
}

/// rc114: an incursion's goal for `joined` students (at least one: the goal a first student sees) at `per_player`
/// kills each, up to `full` (`per_player` 0: `full`, the fixed goal).
pub fn scaled_goal(per_player: u32, full: u32, joined: usize) -> u32 {
    let full = full.max(1);
    if per_player == 0 {
        return full;
    }
    per_player.saturating_mul(joined.max(1).min(u32::MAX as usize) as u32).min(full)
}

impl Running {
    /// rc114: an incursion asks `per_player` kills of each student who joined (0: the fixed `full`); the count so far
    /// stays. Anything else keeps its own goal.
    pub fn scale_goal(&mut self, per_player: u32) {
        let Some((_, need)) = self.goal.as_mut().filter(|_| matches!(self.kind, Kind::Incursion { .. })) else { return };
        self.per_player = per_player;
        *need = scaled_goal(per_player, self.full, self.joined.len());
    }
}

#[derive(Resource, Default)]
pub struct Happenings {
    pub current: Option<Running>,
    pub next_at: Option<f32>,
    pub turn: usize,
    /// Something changed: broadcast.
    pub dirty: bool,
    /// Lore-loop §8: the term's tale reweights the rotation ([`Kind::weighted`]; empty: the plain rotation).
    pub weights: Vec<(String, u32)>,
}

/// What the happening adds to one event: (house points for the actor's house, joined).
pub fn bonus(r: &Running, ev: &Ev) -> Option<i32> {
    match (&r.kind, ev) {
        (Kind::DuellingHour, Ev::DuelWin) => Some(3),
        (Kind::Incursion { family, .. }, Ev::Defeat { family: f, .. }) if f == family => Some(1),
        (Kind::PageHunt, Ev::Collect { kind, .. }) if kind == "field_guide_page" => Some(2),
        (Kind::PoacherRaid, Ev::Defeat { family: f, .. }) if f == "poacher" => Some(2),
        _ => None,
    }
}

impl Happenings {
    /// Starts `kind` now (console or rotation).
    pub fn start(&mut self, kind: Kind, now: f32, len: f32) {
        let goal = match kind {
            Kind::Incursion { .. } => Some((0, super::tuning::INCURSION_GOAL.get())),
            Kind::PoacherRaid => Some((0, crate::vivarium::RAID.get().0.goal.max(1))),
            _ => None,
        };
        // Economy Stage C: a raid stands for its own length (`vivarium.raid`).
        let len = if kind == Kind::PoacherRaid { crate::vivarium::RAID.get().0.len_s.max(1.0) } else { len };
        info!("quests: happening {} starts ({len:.0} s)", kind.title());
        let full = goal.map_or(0, |g| g.1);
        let mut r = Running { kind, ends_at: now + len, goal, per_player: 0, full, joined: HashSet::new(), paid: false, settled: false, at: None };
        // rc114: an incursion's goal follows who joins it.
        r.scale_goal(super::tuning::INCURSION_GOAL_PER_PLAYER.get());
        self.current = Some(r);
        self.dirty = true;
    }

    /// Advances the rotation; returns the happening that just ended (to settle). rc134: a kind that needs more than
    /// `students` online ([`Kind::min_students`]) is passed over for the next one (0: not counted, the plain rotation).
    pub fn tick(&mut self, now: f32, every: f32, len: f32, enabled: bool, students: usize) -> Option<Running> {
        let mut ended = None;
        if self.current.as_ref().is_some_and(|c| now >= c.ends_at) {
            ended = self.current.take();
            self.dirty = true;
        }
        let next = *self.next_at.get_or_insert(now + every.min(300.0));
        if enabled && self.current.is_none() && now >= next {
            let rot = if self.weights.is_empty() { Kind::rotation() } else { Kind::weighted(Kind::rotation(), &self.weights) };
            let mut k = rot[self.turn % rot.len()].clone();
            self.turn += 1;
            for _ in 1..rot.len() {
                if students == 0 || k.min_students() <= students {
                    break;
                }
                k = rot[self.turn % rot.len()].clone();
                self.turn += 1;
            }
            self.start(k, now, len);
            self.next_at = Some(now + every);
        }
        ended
    }

    /// An event during a happening: the house points it adds, and whether the shared goal was
    /// just reached (pay everyone who joined).
    pub fn on_event(&mut self, who: Entity, ev: &Ev) -> (Option<i32>, bool) {
        self.on_event_counted(who, ev, true)
    }

    /// [`Self::on_event`]; `counts` false: the same defeat as one already counted, credited to another student
    /// (they join and earn the house points, the goal does not move twice).
    pub fn on_event_counted(&mut self, who: Entity, ev: &Ev, counts: bool) -> (Option<i32>, bool) {
        let Some(r) = self.current.as_mut() else { return (None, false) };
        let Some(hp) = bonus(r, ev) else { return (None, false) };
        if r.joined.insert(who) && r.per_player > 0 && !r.paid {
            // rc114: a new student raises the goal by their share (never past `full`; a reached goal stays).
            let pp = r.per_player;
            r.scale_goal(pp);
        }
        let mut reached = false;
        if let Some((have, need)) = r.goal.as_mut().filter(|_| counts) {
            *have += 1;
            if *have >= *need && !r.paid {
                r.paid = true;
                reached = true;
            }
        }
        self.dirty = true;
        (Some(hp), reached)
    }

    pub fn sync(&self, now: f32) -> HappeningSync {
        match &self.current {
            Some(r) => HappeningSync { id: r.kind.id(), title: r.kind.title(), text: r.kind.text(), secs_left: (r.ends_at - now).max(0.0) as u32, goal: r.goal, at: r.at },
            None => HappeningSync::default(),
        }
    }
}

/// What everyone who joined a reached goal gets (`quests.happening_goal_gold`; 0: house points only).
pub fn goal_rewards() -> Vec<Reward> {
    let gold = super::tuning::HAPPENING_GOAL_GOLD.get();
    (gold > 0).then_some(Reward::Gold(gold)).into_iter().chain([Reward::HousePoints(5)]).collect()
}

/// rc107: `rewards` for a character already paid goal gold for `paid_today` goals today, under
/// `quests.happening_goal_daily_max` `max` (0: no cap). Past the cap the gold is dropped; every other
/// reward stays. Returns the rewards and whether they pay gold (a goal to count).
pub fn capped_goal_rewards(rewards: Vec<Reward>, paid_today: u32, max: u32) -> (Vec<Reward>, bool) {
    let capped = max > 0 && paid_today >= max;
    let out: Vec<Reward> = rewards.into_iter().filter(|r| !(capped && matches!(r, Reward::Gold(_)))).collect();
    let gold = out.iter().any(|r| matches!(r, Reward::Gold(_)));
    (out, gold)
}

/// rc107: the day-book tally (`economy::EconomyDaily`) of goal golds a character was paid today.
pub fn goal_tally(character: i64) -> String {
    format!("hgoal.{character}")
}

/// rc107: what a reached goal pays one character (`account`, `character`) under the daily cap `max`
/// (`quests.happening_goal_daily_max`; 0: `rewards` as they are, nothing counted). A goal that pays gold is
/// counted in today's book (saved with the account's day row, so a relog or restart keeps the count).
pub fn settle_goal_rewards(daily: Option<&mut crate::economy::EconomyDaily>, store: Option<&crate::store::Store>, account: i64, character: i64, rewards: &[Reward], max: u32) -> Vec<Reward> {
    settle_goal_rewards_with(daily, store, account, character, rewards, max, goal_gold_per_account())
}

/// Economy consistency pass (2026-12-01): the goal-gold cap counts per **account**, like every other daily gold
/// cap (the guide: "extra characters don't earn more"); rc107 counted per character, so each alt took its own two
/// goals a day. `OPENHL_HAPPENING_GOAL_PER_ACCOUNT=0`: per character again.
pub fn goal_gold_per_account() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_HAPPENING_GOAL_PER_ACCOUNT"))
}

/// The account's day-book tally of goal golds (every character together).
pub const ACCOUNT_GOAL_TALLY: &str = "hgoal";

/// [`settle_goal_rewards`] with the cap counted per account (`per_account`) or per character (rc107).
pub fn settle_goal_rewards_with(daily: Option<&mut crate::economy::EconomyDaily>, store: Option<&crate::store::Store>, account: i64, character: i64, rewards: &[Reward], max: u32, per_account: bool) -> Vec<Reward> {
    let Some(d) = daily.filter(|_| max > 0) else { return rewards.to_vec() };
    let tally = if per_account { ACCOUNT_GOAL_TALLY.to_owned() } else { goal_tally(character) };
    let (out, gold) = capped_goal_rewards(rewards.to_vec(), d.tally(account, &tally), max);
    if gold {
        d.add_tally(store, account, &tally, 1);
    }
    out
}

/// What everyone who joined a reached goal of `kind` gets. Economy Stage C: clearing a poacher
/// raid pays house points only (its galleons come as a Brood & Peck commission, Stage E).
pub fn goal_rewards_for(kind: &Kind) -> Vec<Reward> {
    match kind {
        Kind::PoacherRaid => vec![Reward::HousePoints(crate::vivarium::RAID.get().0.house_points)],
        _ => goal_rewards(),
    }
}

/// rc114: what everyone who joined the reached goal of `r` gets: [`goal_rewards_for`], with a scaled incursion goal
/// (`per_player` > 0) paying `share` of its galleons (`quests.incursion_goal_gold_share`, rounded; the house
/// points stay). The same at every group size, so goal gold a player-hour does not depend on how many joined.
pub fn goal_rewards_of(r: &Running, share: f32) -> Vec<Reward> {
    let rewards = goal_rewards_for(&r.kind);
    if r.per_player == 0 || !matches!(r.kind, Kind::Incursion { .. }) {
        return rewards;
    }
    let share = share.clamp(0.0, 1.0);
    rewards
        .into_iter()
        .filter_map(|x| match x {
            Reward::Gold(g) => Some((g as f32 * share).round() as u32).filter(|g| *g > 0).map(Reward::Gold),
            other => Some(other),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Economy Stage E (docs/design/economy.md §7.3): events that move markets (append-only).
// ---------------------------------------------------------------------------

/// A market event. The day-long ones roll once per UTC day; the holidays follow HL's calendar
/// (`seasons::ServerSeason`); the full moon follows `gathering::Climate`; the Ashwinder incursion and
/// the poacher raid follow the happening rotation above.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MarketEvent {
    DragonPox,
    TrollSeason,
    GoblinUnrest,
    FullMoon,
    Halloween,
    Christmas,
    AshwinderIncursion,
    PoacherRaid,
}

/// A commission an event posts: (shopkeeper, HL item, units, pay × the usual rate).
pub type EventCommission = (&'static str, &'static str, u32, f32);

impl MarketEvent {
    /// The ones that roll for a whole UTC day (and how many days they last).
    /// Every market event (lore-loop §3: an order's reason is its event's line).
    pub const ALL: [MarketEvent; 8] = [
        MarketEvent::DragonPox,
        MarketEvent::TrollSeason,
        MarketEvent::GoblinUnrest,
        MarketEvent::FullMoon,
        MarketEvent::Halloween,
        MarketEvent::Christmas,
        MarketEvent::AshwinderIncursion,
        MarketEvent::PoacherRaid,
    ];

    pub const DAILY: [(MarketEvent, i64); 3] = [(MarketEvent::DragonPox, 1), (MarketEvent::TrollSeason, 2), (MarketEvent::GoblinUnrest, 1)];

    pub fn id(self) -> &'static str {
        match self {
            MarketEvent::DragonPox => "dragon_pox",
            MarketEvent::TrollSeason => "troll_season",
            MarketEvent::GoblinUnrest => "goblin_unrest",
            MarketEvent::FullMoon => "full_moon",
            MarketEvent::Halloween => "halloween",
            MarketEvent::Christmas => "christmas",
            MarketEvent::AshwinderIncursion => "ashwinder_incursion",
            MarketEvent::PoacherRaid => "poacher_raid",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            MarketEvent::DragonPox => "Dragon Pox Scare",
            MarketEvent::TrollSeason => "Troll Season",
            MarketEvent::GoblinUnrest => "Goblin Unrest",
            MarketEvent::FullMoon => "Full Moon",
            MarketEvent::Halloween => "Halloween",
            MarketEvent::Christmas => "Christmas",
            MarketEvent::AshwinderIncursion => "Ashwinder Incursion",
            MarketEvent::PoacherRaid => "Poacher Raid",
        }
    }

    /// The lore line shown with it.
    pub fn text(self) -> &'static str {
        match self {
            MarketEvent::DragonPox => "Word of Dragon Pox has Hogsmeade in a panic: J. Pippin is out of Wiggenweld and paying well for every flask.",
            MarketEvent::TrollSeason => "Trolls are down from the hills. Troll Mucus is everywhere and cheap, and Invisibility Potions are wanted.",
            MarketEvent::GoblinUnrest => "Ranrok's loyalists are stirring. The goblins at the counter are nervous, and their cut on the Exchange is up.",
            MarketEvent::FullMoon => "The moon is full: the Mooncalves dance, and Brood and Peck wants what they leave behind.",
            MarketEvent::Halloween => "Halloween in Hogsmeade: the shops want something spooky for their windows.",
            MarketEvent::Christmas => "Christmas in Hogsmeade: the shops want greenery for the season.",
            MarketEvent::AshwinderIncursion => "Ashwinders on the roads: J. Pippin wants Edurus Potions for the wardens.",
            MarketEvent::PoacherRaid => "Poachers are working the dens. Beast by-products are scarce and dear until they are driven off.",
        }
    }

    /// What it does to the shops (`economy::stock`).
    pub fn stock_effects(self) -> Vec<crate::economy::stock::StockEffect> {
        use crate::economy::stock::{StockEffect, StockOp};
        let e = |vendor: &str, item: &str, op| StockEffect { id: format!("{}:{vendor}:{item}", self.id()), vendor: vendor.into(), item: item.into(), op };
        match self {
            MarketEvent::DragonPox => vec![e("PercivalPippin", "WoundCleaning", StockOp::StockMul(0.0))],
            MarketEvent::TrollSeason => vec![e("*", "TrollMucus", StockOp::StockMul(3.0))],
            MarketEvent::PoacherRaid => vec![e("*", "BeastByProduct", StockOp::PriceMul(1.5))],
            _ => vec![],
        }
    }

    /// The commissions it posts (from the same daily budget as the board).
    pub fn commissions(self) -> Vec<EventCommission> {
        match self {
            MarketEvent::DragonPox => vec![("PercivalPippin", "WoundCleaning", 15, 3.0)],
            MarketEvent::TrollSeason => vec![("PercivalPippin", "InvisibilityPotion", 4, 1.0)],
            MarketEvent::FullMoon => vec![("LeonaPeck", "Mooncalf_Byproduct", 6, 1.0)],
            MarketEvent::Halloween => vec![("FlorenceGreen", "VenomousTentacula_Byproduct", 2, 1.0), ("PercivalPippin", "StenchOfTheDead", 6, 1.0)],
            MarketEvent::Christmas => vec![("TimothyTeasdale", "Mallowsweet_Byproduct", 12, 1.0), ("TimothyTeasdale", "Dittany_Byproduct", 12, 1.0)],
            MarketEvent::AshwinderIncursion => vec![("PercivalPippin", "Edurus", 6, 1.0)],
            MarketEvent::PoacherRaid => vec![("LeonaPeck", "Puffskein_Byproduct", 5, 1.0), ("LeonaPeck", "Kneazle_Byproduct", 2, 1.0)],
            MarketEvent::GoblinUnrest => vec![],
        }
    }

    /// The goblins' tax while it runs (permille), if it changes it.
    pub fn tax_permille(self) -> Option<u32> {
        (self == MarketEvent::GoblinUnrest).then(|| crate::economy::exchange::UNREST_TAX_PERMILLE.get())
    }
}

/// The market events in force.
#[derive(Resource, Default, Debug)]
pub struct MarketEvents {
    /// (event, ends at Unix s; 0 = while its condition holds).
    pub active: Vec<(MarketEvent, i64)>,
    /// The UTC day the daily roll last ran.
    pub rolled_day: Option<i64>,
    /// Changed since the last read (commissions post event orders, clients are told).
    pub dirty: bool,
    /// Lore-loop §8: the daily roll's weights, by [`MarketEvent::DAILY`] (0 counts as 1: never removed).
    pub weights: [u32; 3],
}

/// The world facts a market event depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarketWorld {
    /// `seasons::ServerSeason::holiday`: 0 none, 1 Halloween, 2 Christmas.
    pub holiday: u8,
    /// `gathering::Climate::full_moon` (a game night under a real full moon).
    pub full_moon: bool,
    pub ashwinder_incursion: bool,
    pub poacher_raid: bool,
}

impl MarketEvents {
    /// Today's roll for the day-long events: one in `chance` (0-1) days, picked by a stable hash of
    /// the day (the same on every restart).
    pub fn roll(day: i64, chance: f32) -> Option<(MarketEvent, i64)> {
        Self::roll_weighted(day, chance, [1; 3])
    }

    /// [`MarketEvents::roll`] with the day's event picked by `weights` (lore-loop §8; each at least 1, so
    /// every event stays possible). Whether a day rolls at all is unchanged; equal weights pick as `roll`.
    pub fn roll_weighted(day: i64, chance: f32, weights: [u32; 3]) -> Option<(MarketEvent, i64)> {
        let h = super::model::stable_hash(&format!("market:{day}"));
        if (h % 1000) as f32 >= chance.clamp(0.0, 1.0) * 1000.0 {
            return None;
        }
        let w = weights.map(|x| x.max(1) as u64);
        let g = w.iter().fold(0i64, |a, &b| gcd(a, b as i64)).max(1) as u64;
        let w = w.map(|x| x / g);
        let mut pick = (h / 1000) % w.iter().sum::<u64>();
        let mut i = 0;
        while pick >= w[i] {
            pick -= w[i];
            i += 1;
        }
        let (ev, days) = MarketEvent::DAILY[i];
        Some((ev, (day + days) * 86_400))
    }

    /// Brings the set up to date; `true` if it changed.
    pub fn update(&mut self, now: i64, w: MarketWorld, chance: f32, enabled: bool) -> bool {
        let before: Vec<MarketEvent> = self.active.iter().map(|a| a.0).collect();
        if !enabled {
            self.active.clear();
        } else {
            self.active.retain(|(_, end)| *end == 0 || *end > now);
            let day = now.div_euclid(86_400);
            if self.rolled_day != Some(day) {
                self.rolled_day = Some(day);
                if let Some((ev, end)) = MarketEvents::roll_weighted(day, chance, self.weights)
                    && !self.active.iter().any(|a| a.0 == ev)
                {
                    self.active.push((ev, end));
                }
            }
            for (ev, on) in [
                (MarketEvent::Halloween, w.holiday == 1),
                (MarketEvent::Christmas, w.holiday == 2),
                (MarketEvent::FullMoon, w.full_moon),
                (MarketEvent::AshwinderIncursion, w.ashwinder_incursion),
                (MarketEvent::PoacherRaid, w.poacher_raid),
            ] {
                let have = self.active.iter().any(|a| a.0 == ev);
                if on && !have {
                    self.active.push((ev, 0));
                } else if !on && have {
                    self.active.retain(|a| !(a.0 == ev && a.1 == 0));
                }
            }
        }
        let after: Vec<MarketEvent> = self.active.iter().map(|a| a.0).collect();
        let changed = before != after;
        self.dirty |= changed;
        changed
    }

    /// Every active event's effect on the shops.
    pub fn stock_effects(&self) -> Vec<crate::economy::stock::StockEffect> {
        self.active.iter().flat_map(|(e, _)| e.stock_effects()).collect()
    }

    /// The goblins' tax override in force (the highest), if any.
    pub fn tax_permille(&self) -> Option<u32> {
        self.active.iter().filter_map(|(e, _)| e.tax_permille()).max()
    }

    pub fn has(&self, ev: MarketEvent) -> bool {
        self.active.iter().any(|a| a.0 == ev)
    }

    /// The titles in force ("Goblin Unrest · Full Moon").
    pub fn titles(&self) -> String {
        self.active.iter().map(|(e, _)| e.title()).collect::<Vec<_>>().join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quests::model::Area;

    #[test]
    fn rotation_goal_and_bonus() {
        let mut h = Happenings::default();
        assert!(h.tick(0.0, 600.0, 120.0, true, 1).is_none());
        assert!(h.current.is_none(), "the first one waits");
        h.tick(301.0, 600.0, 120.0, true, 1);
        let r = h.current.clone().expect("started");
        assert_eq!(r.kind.id(), "incursion_ashwinder");
        let e = Entity::from_bits(42);
        let ash = Ev::Defeat { family: "ashwinder".into(), enemy: "DW_Extortionist_Grunt".into(), named: false, area: Area::Overland };
        assert_eq!(h.on_event(e, &Ev::DuelWin), (None, false));
        let need = h.current.as_ref().unwrap().goal.unwrap().1;
        for _ in 1..need {
            assert_eq!(h.on_event(e, &ash), (Some(1), false));
        }
        assert_eq!(h.on_event(e, &ash), (Some(1), true));
        assert_eq!(h.on_event(e, &ash), (Some(1), false), "paid once");
        let ended = h.tick(301.0 + 121.0, 600.0, 120.0, true, 1);
        assert!(ended.is_some_and(|r| r.joined.contains(&e)));
        assert!(h.sync(500.0).id.is_empty());
        // Disabled: nothing new starts.
        let mut h = Happenings::default();
        h.tick(0.0, 10.0, 5.0, false, 1);
        h.tick(1000.0, 10.0, 5.0, false, 1);
        assert!(h.current.is_none());
    }

    /// rc134: Duelling Club Hour comes only with two students online; alone, the rotation moves on to the next kind.
    #[test]
    fn duelling_hour_waits_for_a_second_student() {
        let run = |students: usize| {
            let mut h = Happenings::default();
            let mut ids = vec![];
            h.tick(0.0, 600.0, 120.0, true, students);
            for i in 0..4 {
                h.tick(i as f32 * 1000.0 + 301.0, 600.0, 120.0, true, students);
                ids.extend(h.current.take().map(|r| r.kind.id()));
            }
            ids
        };
        assert_eq!(run(2), ["incursion_ashwinder", "duelling_hour", "incursion_goblin", "page_hunt"]);
        assert_eq!(run(1), ["incursion_ashwinder", "incursion_goblin", "page_hunt", "incursion_spider"]);
        assert_eq!(run(0), run(2), "nobody online: the plain rotation");
    }

    #[test]
    fn market_events_follow_the_world() {
        let mut m = MarketEvents::default();
        let day = 20_400;
        let now = day * 86_400 + 100;
        // The daily roll is stable per day.
        assert_eq!(MarketEvents::roll(day, 0.35), MarketEvents::roll(day, 0.35));
        assert_eq!(MarketEvents::roll(day, 0.0), None);
        assert!(MarketEvents::roll(day, 1.0).is_some());
        let w = MarketWorld { holiday: 1, full_moon: true, ..Default::default() };
        assert!(m.update(now, w, 0.0, true));
        assert!(m.has(MarketEvent::Halloween) && m.has(MarketEvent::FullMoon));
        assert!(!m.update(now + 10, w, 0.0, true), "nothing changed");
        // The moon sets: its event goes; a raid starts: by-products cost more.
        let w2 = MarketWorld { holiday: 1, poacher_raid: true, ..Default::default() };
        assert!(m.update(now + 20, w2, 0.0, true));
        assert!(!m.has(MarketEvent::FullMoon) && m.has(MarketEvent::PoacherRaid));
        assert_eq!(m.stock_effects().len(), 1);
        // A daily event ends after its days.
        let mut g = MarketEvents { active: vec![(MarketEvent::GoblinUnrest, now + 50)], rolled_day: Some(day), ..Default::default() };
        assert_eq!(g.tax_permille(), Some(crate::economy::exchange::UNREST_TAX_PERMILLE.get()));
        g.update(now + 51, MarketWorld::default(), 0.0, true);
        assert_eq!(g.tax_permille(), None);
        // Off: nothing runs.
        assert!(m.update(now + 30, w2, 1.0, false) && m.active.is_empty());
        assert!(MarketEvent::DragonPox.commissions()[0].3 > 1.0, "Dragon Pox: the Wiggenweld commission pays x3");
    }

    /// Economy consistency pass: the goal-gold cap is per account. After an account's two paid goals, another of its
    /// characters gets the house points but no gold (rc107 paid each character its own two); another account and the
    /// next day pay again. `OPENHL_HAPPENING_GOAL_PER_ACCOUNT=0` (`per_account` false) is rc107's count.
    #[test]
    fn goal_gold_cap_is_per_account() {
        let gold = |r: &[Reward]| r.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let base = goal_rewards();
        let mut d = crate::economy::EconomyDaily::pinned(700);
        let paid: Vec<u32> = [11, 11, 12].iter().map(|c| gold(&settle_goal_rewards_with(Some(&mut d), None, 1, *c, &base, 2, true))).collect();
        assert_eq!(paid, [40, 40, 0], "an alt of the same account is not paid past the account's two");
        assert!(settle_goal_rewards_with(Some(&mut d), None, 1, 12, &base, 2, true).iter().any(|r| matches!(r, Reward::HousePoints(_))), "the house points still pay");
        assert_eq!(gold(&settle_goal_rewards_with(Some(&mut d), None, 2, 21, &base, 2, true)), 40, "another account is paid");
        assert_eq!(d.tally(1, ACCOUNT_GOAL_TALLY), 2);
        d.pinned_day = Some(701);
        assert_eq!(gold(&settle_goal_rewards_with(Some(&mut d), None, 1, 12, &base, 2, true)), 40, "the next day pays again");
        // The escape: rc107's per-character count.
        let mut d = crate::economy::EconomyDaily::pinned(700);
        let paid: Vec<u32> = [11, 11, 12].iter().map(|c| gold(&settle_goal_rewards_with(Some(&mut d), None, 1, *c, &base, 2, false))).collect();
        assert_eq!(paid, [40, 40, 40]);
        if goal_gold_per_account() {
            let mut d = crate::economy::EconomyDaily::pinned(700);
            let paid: Vec<u32> = [11, 11, 12].iter().map(|c| gold(&settle_goal_rewards(Some(&mut d), None, 1, *c, &base, 2))).collect();
            assert_eq!(paid, [40, 40, 0], "the default counts per account");
        }
    }

    /// rc107: `quests.happening_goal_gold` (40) pays every goal at the default cap 0; with a cap of 2 a
    /// character's third goal of the day pays the house points but no gold, another character of the account
    /// (per-character count, the escape) and the next day pay again, and a poacher raid (no gold) is never counted.
    #[test]
    fn goal_gold_daily_cap() {
        let settle_goal_rewards = |d: Option<&mut crate::economy::EconomyDaily>, s: Option<&crate::store::Store>, a: i64, c: i64, r: &[Reward], m: u32| settle_goal_rewards_with(d, s, a, c, r, m, false);
        let gold = |r: &[Reward]| r.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let hp = |r: &[Reward]| r.iter().any(|r| matches!(r, Reward::HousePoints(_)));
        let base = goal_rewards();
        assert_eq!(gold(&base), 40, "the default goal gold");
        assert!(hp(&base));
        let mut d = crate::economy::EconomyDaily::pinned(500);
        for _ in 0..10 {
            assert_eq!(settle_goal_rewards(Some(&mut d), None, 1, 11, &base, 0), base, "cap 0: every goal pays as before");
        }
        assert_eq!(d.tally(1, &goal_tally(11)), 0, "cap 0 counts nothing");
        assert_eq!(settle_goal_rewards(None, None, 1, 11, &base, 2), base, "no day book: as before");
        let raid = goal_rewards_for(&Kind::PoacherRaid);
        for _ in 0..3 {
            assert_eq!(settle_goal_rewards(Some(&mut d), None, 1, 11, &raid, 2), raid);
        }
        assert_eq!(d.tally(1, &goal_tally(11)), 0, "a goal without gold is not counted");
        let paid: Vec<Vec<Reward>> = (0..3).map(|_| settle_goal_rewards(Some(&mut d), None, 1, 11, &base, 2)).collect();
        assert_eq!(paid.iter().map(|r| gold(r)).collect::<Vec<_>>(), [40, 40, 0], "the third goal of the day pays no gold");
        assert!(hp(&paid[2]), "but still its house points");
        assert_eq!(gold(&settle_goal_rewards(Some(&mut d), None, 1, 12, &base, 2)), 40, "per character");
        d.pinned_day = Some(501);
        assert_eq!(gold(&settle_goal_rewards(Some(&mut d), None, 1, 11, &base, 2)), 40, "the next day pays again");
        let (r, g) = capped_goal_rewards(base.clone(), 5, 0);
        assert!(g && r == base, "0 = no cap");
    }

    /// rc115: one defeat credited to three students moves the goal once; all three join and earn house points.
    #[test]
    fn a_shared_defeat_counts_once() {
        let ash = Ev::Defeat { family: "ashwinder".into(), enemy: "DW_Extortionist_Grunt".into(), named: false, area: Area::Overland };
        let mut h = Happenings::default();
        h.start(Kind::Incursion { family: "ashwinder", label: "Ashwinder Incursion" }, 0.0, 600.0);
        h.current.as_mut().unwrap().scale_goal(4);
        let [a, b, c] = [1, 2, 3].map(Entity::from_bits);
        for kill in 1..=12u32 {
            let reached = [h.on_event_counted(a, &ash, true), h.on_event_counted(b, &ash, false), h.on_event_counted(c, &ash, false)];
            assert!(reached.iter().all(|r| r.0 == Some(1)), "house points for each");
            assert_eq!(h.current.as_ref().unwrap().goal, Some((kill, 12)));
            assert_eq!(reached.iter().any(|r| r.1), kill == 12, "kill {kill}");
        }
        assert_eq!(h.current.as_ref().unwrap().joined.len(), 3);
    }

    /// rc114: `quests.incursion_goal_per_player` asks each student who joins for that many kills, up to
    /// `quests.incursion_goal`; 0 keeps the fixed goal; a raid keeps its own; a reached goal stays reached.
    #[test]
    fn incursion_goal_scales_with_who_joins() {
        assert_eq!([0, 1, 2, 3, 7, 8, 50].map(|n| scaled_goal(4, 30, n)), [4, 4, 8, 12, 28, 30, 30]);
        assert_eq!([1, 3, 8].map(|n| scaled_goal(0, 30, n)), [30, 30, 30], "0: the fixed goal");
        assert_eq!(scaled_goal(40, 30, 1), 30, "never past the full goal");
        assert_eq!(scaled_goal(u32::MAX, 30, usize::MAX), 30);
        let ash = Ev::Defeat { family: "ashwinder".into(), enemy: "DW_Extortionist_Grunt".into(), named: false, area: Area::Overland };
        let run = |per_player: u32, players: u64, kills_each: u32| {
            let mut h = Happenings::default();
            h.start(Kind::Incursion { family: "ashwinder", label: "Ashwinder Incursion" }, 0.0, 600.0);
            h.current.as_mut().unwrap().scale_goal(per_player);
            let mut reached_at = None;
            let mut n = 0;
            for _ in 0..kills_each {
                for p in 0..players {
                    n += 1;
                    if h.on_event(Entity::from_bits(100 + p), &ash).1 {
                        reached_at = Some(n);
                    }
                }
            }
            (h.current.unwrap(), reached_at)
        };
        // Solo at the measured 4 kills: reached on the 4th. A party of 3: 12. Eight: the full 30.
        let (r, at) = run(4, 1, 4);
        assert_eq!((r.goal, at, r.paid), (Some((4, 4)), Some(4), true));
        assert_eq!(run(4, 3, 4).1, Some(12));
        let (r, at) = run(4, 8, 4);
        assert_eq!((r.goal.unwrap().1, at), (30, Some(30)));
        assert_eq!(run(4, 1, 3).1, None, "3 of 4 is not the goal");
        // Before rc114 (0): 30 whoever joins; a solo and a party of 3 never reach it.
        assert_eq!((run(0, 1, 4).1, run(0, 3, 4).1, run(0, 8, 4).1), (None, None, Some(30)));
        // The first student sees the solo goal before any kill.
        let mut h = Happenings::default();
        h.start(Kind::Incursion { family: "spider", label: "Spider Swarm" }, 0.0, 600.0);
        h.current.as_mut().unwrap().scale_goal(4);
        assert_eq!(h.sync(1.0).goal, Some((0, 4)));
        // A student joining after the goal was reached does not raise it again.
        let mut h = Happenings { current: Some(run(4, 1, 4).0), ..Default::default() };
        assert_eq!(h.on_event(Entity::from_bits(999), &ash), (Some(1), false));
        assert_eq!(h.current.as_ref().unwrap().goal, Some((5, 4)), "a reached goal stays");
        // A poacher raid keeps its own goal and pays no gold either way.
        let mut h = Happenings::default();
        h.start(Kind::PoacherRaid, 0.0, 600.0);
        let raid = h.current.as_mut().unwrap();
        let g = raid.goal;
        raid.scale_goal(4);
        assert_eq!((raid.goal, raid.per_player), (g, 0));
    }

    /// rc114: a scaled incursion goal pays `quests.incursion_goal_gold_share` of `quests.happening_goal_gold` to each
    /// student who joined, the same at any group size; the fixed goal (per player 0) pays all of it; house points stay.
    #[test]
    fn scaled_goal_pays_a_share() {
        let gold = |r: &[Reward]| r.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let hp = |r: &[Reward]| r.iter().any(|r| matches!(r, Reward::HousePoints(5)));
        let full = crate::quests::tuning::HAPPENING_GOAL_GOLD.get();
        let mut h = Happenings::default();
        h.start(Kind::Incursion { family: "goblin", label: "Goblin Raid" }, 0.0, 600.0);
        let r = h.current.as_mut().unwrap();
        r.scale_goal(0);
        assert_eq!(gold(&goal_rewards_of(r, 0.25)), full, "fixed goal: the whole goal gold, as before");
        r.scale_goal(4);
        let paid = goal_rewards_of(r, 0.25);
        assert_eq!(gold(&paid), (full as f32 * 0.25).round() as u32);
        assert!(hp(&paid));
        // Group size does not change what one student gets.
        for n in [1u64, 3, 8, 20] {
            for p in 0..n {
                r.joined.insert(Entity::from_bits(500 + p));
            }
            assert_eq!(gold(&goal_rewards_of(r, 0.25)), gold(&paid), "{n} joined");
        }
        assert_eq!(gold(&goal_rewards_of(r, 1.0)), full);
        let none = goal_rewards_of(r, 0.0);
        assert!(gold(&none) == 0 && hp(&none) && !none.iter().any(|x| matches!(x, Reward::Gold(_))), "share 0: house points only");
        assert_eq!(gold(&goal_rewards_of(r, 7.0)), full, "a share past 1 is 1");
        h.start(Kind::PoacherRaid, 0.0, 600.0);
        assert_eq!(goal_rewards_of(h.current.as_ref().unwrap(), 0.25), goal_rewards_for(&Kind::PoacherRaid));
    }
}
