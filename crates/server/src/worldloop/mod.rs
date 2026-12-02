//! Economy Stage G (docs/design/economy.md §6.4, §7.3, §8, §10 "Stage G"): the **world loop**, which
//! turns the server's market events and the weekly Market Day into changes in the world, not just
//! in prices.
//!
//! - **Events that change the world** ([`EVENT_SPAWNS`], [`EVENT_PATROLS`]): while a market event runs
//!   (`quests::happenings::MarketEvents`), HL's spawn volumes of its enemy families wake with more
//!   members (Troll Season: trolls × 1.5; Goblin Unrest: Ranrok's loyalists × 1.5 and Harlow's poachers
//!   × 1.25), and extra groups patrol out from HL's goblin camps and troll haunts. Both are read by
//!   `enemies::spawners` ([`surge_count`], [`patrol_orders`]); when the event ends no volume wakes
//!   surged again and the patrol groups are retired (a fight in progress finishes first).
//! - **Market Day** (the game Saturday, about every 5.6 real hours: [`market_day`]; `OPENHL_MARKET_DAY_GAME_WEEK=0`
//!   the UTC Saturday, `economy::exchange::market_day`; the commission ×1.5 stays on the UTC Saturday): the Plaza's HL crowd rows
//!   (`SeatFillerSchedule` `HM_ThePlaza*`) swell by [`MARKET_CROWD_MUL`] (`population`), and players
//!   with a licence keep stalls there ([`stalls`]).
//! - **Announcements**: every start and end goes to everyone online as HL's happening toast
//!   (`QuestNotice` `NoticeKind::Happening`), with its lore line; a player who joins during one is told.
//! - **Holiday commissions** pay HL cosmetics: the first Halloween / Christmas commission an account
//!   fills each year also gives the character HL's house cape (`REW_HouseChest_*`: Back_099..102,
//!   Legendary), once per account and holiday ([`HolidayAwards`], kept in `world_state`).
//! - **Gladrags' "Rare gear, any slot"** commission: the gear-class item [`RARE_GEAR`] on the board
//!   (`quests::commissions`), filled from carried Rare gear stacks (Stage F's bound instances never move).
//!
//! Escapes (docs/properties/env-escapes.md, "economy Stage G"): `OPENHL_EVENT_SPAWNS=0`,
//! `OPENHL_MARKET_CROWD=0`, `OPENHL_EVENT_ANNOUNCE=0`, `OPENHL_HOLIDAY_COSMETICS=0`,
//! `OPENHL_RARE_GEAR_COMMISSION=0`, `OPENHL_MARKET_STALLS=0`. Console: `/worldevent`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

pub mod stalls;
// Lore-loop §5: the Market Day crowd buys at player stalls.
pub mod crowd;

use std::{
    collections::HashSet,
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    appearance::House,
    net::ReliableChannel,
    quests::{NoticeKind, QuestNotice, Txt},
    social::env_on,
};

use crate::{
    ServerPlayer,
    quests::happenings::{MarketEvent, MarketEvents},
    store::{Store, now},
};

pub mod tuning {
    shared::tunables! {
        prefix = "worldloop";
        /// Economy Stage G (docs/design/economy.md §7.3): how a market event changes HL's spawn volumes,
        /// as `event:family:multiplier` entries (families `troll`, `goblin`, `poacher`): a volume of that
        /// family wakes with this × its rolled members while the event runs.
        #[prop()]
        pub static EVENT_SPAWNS: String = "troll_season:troll:1.5,goblin_unrest:goblin:1.5,goblin_unrest:poacher:1.25".to_owned();
        /// Extra groups an event sends out, as `event:anchor family:HL enemy id:count` entries: each
        /// (event, family) places one group per anchor (HL's camps of that family; troll volumes for
        /// trolls), up to `worldloop.patrol_groups`, `worldloop.patrol_offset_m` out from it.
        #[prop()]
        pub static EVENT_PATROLS: String = "goblin_unrest:goblin:GoblinMelee:2,goblin_unrest:goblin:GoblinSniper:1,troll_season:troll:Troll_Forest:1".to_owned();
        /// How many anchors each (event, family) sends a patrol from.
        #[prop(min = 0.0, max = 64.0)]
        pub static PATROL_GROUPS: u32 = 6;
        /// How far from its anchor a patrol group stands (m).
        #[prop(unit = "m", min = 0.0, max = 200.0)]
        pub static PATROL_OFFSET_M: f32 = 30.0;
        /// On Market Day the Plaza's HL crowd rows (`HM_ThePlaza*`) hold this × their count (at most 40).
        #[prop(min = 1.0, max = 4.0)]
        pub static MARKET_CROWD_MUL: f32 = 1.5;
        /// Gladrags' gear commission (§7.2): `shopkeeper:units` of Rare gear, any slot.
        #[prop()]
        pub static RARE_GEAR_COMMISSION: String = "AugustusHill:2".to_owned();
        /// The scaled price a Rare gear piece is reckoned at for that commission (§1.1: Rare sells for 18 g).
        #[prop(unit = "g", min = 1.0)]
        pub static RARE_GEAR_PRICE: u32 = 18;
    }
}
pub use tuning::*;

/// The gear-class item id of Gladrags' commission: any carried Rare gear piece.
pub const RARE_GEAR: &str = "@RareGear";

fn flag(var: &'static str, cell: &'static std::sync::OnceLock<bool>) -> bool {
    *cell.get_or_init(|| env_on(var))
}

/// `OPENHL_EVENT_SPAWNS=0`: market events don't change spawns (no surge, no patrols).
pub fn spawns_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag("OPENHL_EVENT_SPAWNS", &V)
}
/// `OPENHL_MARKET_CROWD=0`: the Plaza crowd is HL's count on Market Day too.
pub fn crowd_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag("OPENHL_MARKET_CROWD", &V)
}
/// `OPENHL_EVENT_ANNOUNCE=0`: no server-wide toasts for events and Market Day.
pub fn announce_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag("OPENHL_EVENT_ANNOUNCE", &V)
}
/// `OPENHL_HOLIDAY_COSMETICS=0`: holiday commissions pay galleons and points only (Stage E).
pub fn holiday_cosmetics_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag("OPENHL_HOLIDAY_COSMETICS", &V)
}
/// `OPENHL_RARE_GEAR_COMMISSION=0`: no Gladrags gear commission on the board.
pub fn rare_gear_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag("OPENHL_RARE_GEAR_COMMISSION", &V)
}

// ---------------------------------------------------------------------------
// Spawns: the surge and the patrols (read by `enemies::spawners`)
// ---------------------------------------------------------------------------

/// The event family of an HL enemy id (the ones events move): `troll`, `goblin` (Ranrok's
/// loyalists; never Ranrok himself), `poacher` (Harlow's men; not their named boss).
pub fn enemy_family(id: &str) -> Option<&'static str> {
    let l = id.to_ascii_lowercase();
    if l.starts_with("troll_") {
        Some("troll")
    } else if l.starts_with("goblin") {
        Some("goblin")
    } else if l.starts_with("dw_poacher_") && !l.contains("boss") {
        Some("poacher")
    } else {
        None
    }
}

/// `event:a:b...` entries, split.
fn entries(s: &str) -> Vec<Vec<String>> {
    s.split(',').map(|e| e.trim().split(':').map(|p| p.trim().to_owned()).collect::<Vec<_>>()).filter(|p| p.len() >= 3 && p.iter().all(|x| !x.is_empty())).collect()
}

/// The multipliers in force for these events: (family, ×), the highest per family.
pub fn surge_for(table: &str, events: &[&str]) -> Vec<(String, f32)> {
    let mut out: Vec<(String, f32)> = vec![];
    for p in entries(table) {
        let Ok(m) = p[2].parse::<f32>() else { continue };
        if !events.contains(&p[0].as_str()) || m <= 0.0 {
            continue;
        }
        match out.iter_mut().find(|(f, _)| *f == p[1]) {
            Some(x) => x.1 = x.1.max(m),
            None => out.push((p[1].clone(), m)),
        }
    }
    out
}

/// One patrol member line in force: (event, anchor family, HL enemy id, count).
#[derive(Clone, Debug, PartialEq)]
pub struct PatrolOrder {
    pub event: String,
    pub family: String,
    pub enemy: String,
    pub count: u32,
}

pub fn patrols_for(table: &str, events: &[&str]) -> Vec<PatrolOrder> {
    entries(table)
        .into_iter()
        .filter(|p| p.len() >= 4 && events.contains(&p[0].as_str()))
        .filter_map(|p| Some(PatrolOrder { event: p[0].clone(), family: p[1].clone(), enemy: p[2].clone(), count: p[3].parse().ok().filter(|n| *n > 0)? }))
        .collect()
}

/// A patrol group to place: its tag (`event:family:anchor`), centre and members.
#[derive(Clone, Debug, PartialEq)]
pub struct PatrolPlan {
    pub tag: String,
    pub center: Vec3,
    pub members: Vec<(String, u32)>,
}

/// Where the orders' groups stand: for each (event, family), the first `groups` anchors (by name) of
/// that family, each sending one group `offset_m` out in a direction fixed by its name.
/// `anchors`: (spawner name, centre, the families it holds).
pub fn plan_patrols(anchors: &[(String, Vec3, Vec<&'static str>)], orders: &[PatrolOrder], groups: u32, offset_m: f32) -> Vec<PatrolPlan> {
    let mut keys: Vec<(String, String)> = vec![];
    for o in orders {
        let k = (o.event.clone(), o.family.clone());
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let mut out = vec![];
    for (event, family) in keys {
        let members: Vec<(String, u32)> = orders.iter().filter(|o| o.event == event && o.family == family).map(|o| (o.enemy.clone(), o.count)).collect();
        let mut picks: Vec<&(String, Vec3, Vec<&'static str>)> = anchors.iter().filter(|a| a.2.contains(&family.as_str())).collect();
        picks.sort_by(|a, b| a.0.cmp(&b.0));
        picks.dedup_by(|a, b| a.0 == b.0);
        for a in picks.into_iter().take(groups as usize) {
            let h = crate::quests::model::stable_hash(&a.0);
            let ang = (h % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
            out.push(PatrolPlan { tag: format!("{event}:{family}:{}", a.0), center: a.1 + Vec3::new(ang.cos(), 0.0, ang.sin()) * offset_m, members: members.clone() });
        }
    }
    out
}

/// How many patrol groups these events would place from these anchors (the sim, `/worldevent`).
pub fn patrol_plan_count(anchors: &[(String, Vec3, Vec<&'static str>)], events: &[&str]) -> usize {
    plan_patrols(anchors, &patrols_for(&EVENT_PATROLS.get(), events), PATROL_GROUPS.get(), PATROL_OFFSET_M.get()).len()
}

static SURGE: RwLock<Vec<(String, f32)>> = RwLock::new(Vec::new());
static PATROLS: RwLock<Vec<PatrolOrder>> = RwLock::new(Vec::new());
static CROWD: AtomicBool = AtomicBool::new(false);

/// Members a volume of HL enemy `id` wakes with, from its rolled `n` and a 0-1 roll `r` (the
/// fraction of a member past the whole ones joins when `r` is below it). Overland volumes only
/// (`enemies::spawners` asks only for those).
pub fn surge_count(id: &str, n: u32, r: f32) -> u32 {
    let Some(fam) = enemy_family(id) else { return n };
    let m = SURGE.read().map(|s| s.iter().find(|(f, _)| f == fam).map_or(1.0, |x| x.1)).unwrap_or(1.0);
    scaled(n, m, r)
}

/// `n` × `m`, the fractional member by the roll `r`.
pub fn scaled(n: u32, m: f32, r: f32) -> u32 {
    if n == 0 || m == 1.0 {
        return n;
    }
    let x = n as f32 * m.max(0.0);
    let whole = x.floor();
    whole as u32 + u32::from(r < x - whole)
}

/// The patrol lines in force (`enemies::spawners` places and retires their groups).
pub fn patrol_orders() -> Vec<PatrolOrder> {
    PATROLS.read().map(|p| p.clone()).unwrap_or_default()
}

/// The spawn multipliers in force: (family, ×).
pub fn surge_now() -> Vec<(String, f32)> {
    SURGE.read().map(|s| s.clone()).unwrap_or_default()
}

/// Market Day's Plaza crowd is on (`population::CrowdRow::wanted`).
pub fn market_crowd() -> bool {
    CROWD.load(Ordering::Relaxed)
}

/// A crowd row's count on Market Day: HL's `count` × [`MARKET_CROWD_MUL`] for the Plaza's rows
/// (schedule keys `HM_ThePlaza*`), at most 40.
pub fn crowd_count(key: &str, count: u16) -> u16 {
    if !market_crowd() || !key.starts_with("HM_ThePlaza") {
        return count;
    }
    ((count as f32 * MARKET_CROWD_MUL.get()).round() as u16).clamp(count, 40.max(count))
}

/// Puts the world's state where `enemies` and `population` read it.
pub fn publish(events: &[&str], market_day: bool) {
    let (surge, patrols) = if spawns_enabled() { (surge_for(&EVENT_SPAWNS.get(), events), patrols_for(&EVENT_PATROLS.get(), events)) } else { (vec![], vec![]) };
    if let Ok(mut s) = SURGE.write() {
        *s = surge;
    }
    if let Ok(mut p) = PATROLS.write() {
        *p = patrols;
    }
    CROWD.store(market_day && crowd_enabled(), Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Announcements
// ---------------------------------------------------------------------------

/// What an event changes in the world, said with its start.
pub fn world_line(ev: MarketEvent) -> &'static str {
    match ev {
        MarketEvent::TrollSeason => "More trolls roam the Highlands, and some have come down toward the roads.",
        MarketEvent::GoblinUnrest => "Ranrok's loyalists patrol out from their camps, and Harlow's poachers range wider while the Ministry looks the other way.",
        _ => "",
    }
}

/// Events the world loop announces: the day-long ones and the holidays. The Ashwinder incursion and
/// the poacher raid are happenings (their own banner), and the full moon follows the game's nights
/// (it turns on and off every 48 minutes), so they would only be noise.
pub fn announced(ev: MarketEvent) -> bool {
    matches!(ev, MarketEvent::DragonPox | MarketEvent::TrollSeason | MarketEvent::GoblinUnrest | MarketEvent::Halloween | MarketEvent::Christmas)
}

/// The toast for an event starting or ending.
pub fn event_toast(ev: MarketEvent, started: bool) -> (String, String) {
    if started {
        let w = world_line(ev);
        (ev.title().to_owned(), if w.is_empty() { ev.text().to_owned() } else { format!("{} {w}", ev.text()) })
    } else {
        (
            ev.title().to_owned(),
            match ev {
                MarketEvent::TrollSeason => "The trolls have gone back up into the hills.".to_owned(),
                MarketEvent::GoblinUnrest => "The loyalists are back behind their palisades; the goblins at the counter breathe easier.".to_owned(),
                MarketEvent::DragonPox => "The Dragon Pox scare has passed, and J. Pippin's shelves are filling again.".to_owned(),
                MarketEvent::Halloween | MarketEvent::Christmas => "The shops take their decorations down.".to_owned(),
                _ => "It's over.".to_owned(),
            },
        )
    }
}

pub const MARKET_DAY_TITLE: &str = "Market Day";

/// rc159: the goblins' cut as the Market Day toast says it, from the tax in force (`tax_pm`: Goblin Unrest's
/// outranks Market Day's).
pub fn market_cut(tax_pm: u32) -> String {
    let usual = crate::economy::exchange::TAX_PERMILLE.get();
    if tax_pm * 2 == usual {
        format!("half their usual cut ({tax_pm}‰)")
    } else if tax_pm < usual {
        format!("a smaller cut ({tax_pm}‰)")
    } else {
        format!("{tax_pm}‰")
    }
}

/// The Market Day toast; `tax_pm` is the goblins' tax in force ([`crate::economy::exchange::tax_permille`]).
pub fn market_day_toast(open: bool, tax_pm: u32) -> String {
    if open {
        // Economy integrity: the commission bonus belongs to the real Saturday's board (the "grand
        // market"); a game-week Market Day on another real day doesn't promise it.
        let grand = !game_week() || crate::economy::exchange::market_day(now());
        format!(
            "It's Market Day in Hogsmeade. The Plaza is full, the goblins take {}, {}and licensed students keep stalls (/stall).",
            market_cut(tax_pm),
            if grand { format!("the shopkeepers pay {}× for commissions, ", crate::quests::commissions::MARKET_DAY_MUL.get()) } else { String::new() }
        )
    } else {
        "Market Day is over: the stalls are packed away.".to_owned()
    }
}

/// A Market Day pin for tests and the console (`/worldevent marketday on|off|auto`): Some = forced.
static MARKET_DAY_PIN: RwLock<Option<bool>> = RwLock::new(None);

/// Economy integrity (fun review 2026-10-31, "Exams vs Market Day"): Market Day is the GAME Saturday,
/// the day exams are sat, so it comes round every game week (about every 5.6 real hours at
/// `clock.scale` 0.5) and every time zone and weekday-only player sees the stalls.
/// `OPENHL_MARKET_DAY_GAME_WEEK=0`: the real UTC Saturday (Stage G). The commission board's ×1.5 stays
/// on the real Saturday either way (posted once a UTC day: the weekly "grand market").
pub fn game_week() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_MARKET_DAY_GAME_WEEK"))
}

/// The game clock as last published: (weekday, Unix second the game day began, published at).
static GAME_DAY: RwLock<Option<(u8, i64, i64)>> = RwLock::new(None);

/// The published game day, if `unix` is now (the game clock describes the present only; another time
/// falls back to the calendar).
fn game_day_at(unix: i64) -> Option<(u8, i64)> {
    if !game_week() {
        return None;
    }
    GAME_DAY.read().ok().and_then(|g| *g).filter(|g| (unix - g.2).abs() <= 10).map(|g| (g.0, g.1))
}

/// Publishes the game clock's weekday each frame (and when the game day began, which names the
/// Market Day for stall rent).
fn publish_game_day(clock: Option<Res<crate::clock::GameClock>>, mut began: Local<Option<(u8, i64)>>) {
    let Some(clock) = clock else { return };
    let unix = now();
    let start = match *began {
        Some((d, s)) if d == clock.day => s,
        _ => {
            let since = if clock.scale > 0.0 { (clock.minutes / clock.scale) as i64 } else { 0 };
            unix - since
        }
    };
    *began = Some((clock.day, start));
    if let Ok(mut g) = GAME_DAY.write() {
        *g = Some((clock.day, start, unix));
    }
}

/// Market Day now: an operator's pin, else the game Saturday (when the game clock runs), else the UTC
/// Saturday.
pub fn market_day(unix: i64) -> bool {
    MARKET_DAY_PIN.read().ok().and_then(|p| *p).unwrap_or_else(|| match game_day_at(unix) {
        Some((weekday, _)) => weekday == 6,
        None => crate::economy::exchange::market_day(unix),
    })
}

/// Lore-loop §3: the weekday now (0 Sunday .. 6 Saturday): the game clock's (when it runs), else the
/// UTC calendar's, the same rule [`market_day`] uses.
pub fn game_weekday(unix: i64) -> u8 {
    game_day_at(unix).map_or((unix.div_euclid(86_400) + 4).rem_euclid(7) as u8, |(w, _)| w)
}

/// The id of the market day `unix` falls in (stall rent is paid once per id): the Unix minute the game
/// day began, else the UTC day.
pub fn market_day_id(unix: i64) -> i64 {
    game_day_at(unix).map_or(unix.div_euclid(86_400), |(_, began)| began.div_euclid(60))
}

#[cfg(test)]
pub(crate) fn publish_game_day_for_test(weekday: u8, began: i64, at: i64) {
    if let Ok(mut g) = GAME_DAY.write() {
        *g = Some((weekday, began, at));
    }
}

/// The loop's memory: what was announced.
#[derive(Resource, Default)]
pub struct WorldLoop {
    /// Events in force at the last check.
    pub active: Vec<MarketEvent>,
    pub market_day: Option<bool>,
    /// Players told about the current state on joining.
    greeted: HashSet<Entity>,
    /// Toasts sent (for `/worldevent` and the tests).
    pub toasts: u32,
}

/// What changed between two checks: (started, ended).
pub fn diff(before: &[MarketEvent], after: &[MarketEvent]) -> (Vec<MarketEvent>, Vec<MarketEvent>) {
    let started = after.iter().copied().filter(|e| !before.contains(e)).collect();
    let ended = before.iter().copied().filter(|e| !after.contains(e)).collect();
    (started, ended)
}

static CMDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console lines (`/worldevent ...`, forwarded by main's console).
pub fn push_command(line: String) {
    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// The day-long events an operator may start (`/worldevent start <id> [days]`).
fn daily_by_id(id: &str) -> Option<MarketEvent> {
    MarketEvent::DAILY.iter().map(|d| d.0).find(|e| e.id() == id)
}

/// Starts a day-long event for `days` from `unix` (the console and the sim).
pub fn force_event(events: &mut MarketEvents, ev: MarketEvent, unix: i64, days: i64) {
    events.active.retain(|a| a.0 != ev);
    events.active.push((ev, unix + days.clamp(1, 7) * 86_400));
    events.dirty = true;
}

fn console(events: &mut MarketEvents, unix: i64) {
    for line in std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner())) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.get(1).copied(), w.get(2).copied()) {
            (Some("start"), Some(id)) => match daily_by_id(id) {
                Some(ev) => {
                    let days: i64 = w.get(3).and_then(|d| d.parse().ok()).unwrap_or(1);
                    force_event(events, ev, unix, days);
                    println!("/worldevent: {} for {} day(s)", ev.title(), days.clamp(1, 7));
                }
                None => println!("/worldevent: start one of {}", MarketEvent::DAILY.iter().map(|d| d.0.id()).collect::<Vec<_>>().join(", ")),
            },
            (Some("stop"), Some(id)) => {
                let n = events.active.len();
                events.active.retain(|a| a.0.id() != id);
                events.dirty |= events.active.len() != n;
                println!("/worldevent: {}", if events.active.len() != n { format!("{id} stopped") } else { "nothing stopped".to_owned() });
            }
            (Some("marketday"), Some(v)) => {
                let pin = match v {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                };
                if let Ok(mut p) = MARKET_DAY_PIN.write() {
                    *p = pin;
                }
                println!(
                    "/worldevent: Market Day {}",
                    match pin {
                        Some(true) => "pinned on",
                        Some(false) => "pinned off",
                        None => "follows the calendar",
                    }
                );
            }
            _ => {
                println!(
                    "world loop: events {} | Market Day {} | surge {:?} | {} patrol line(s)",
                    if events.active.is_empty() { "none".to_owned() } else { events.titles() },
                    market_day(unix),
                    surge_now(),
                    patrol_orders().len()
                );
                println!("usage: /worldevent [list] | start <troll_season|goblin_unrest|dragon_pox> [days] | stop <id> | marketday on|off|auto");
            }
        }
    }
}

/// Follows the market events and Market Day (every second): publishes the spawn surge, patrols and
/// crowd; tells everyone what started and ended; tells a player who joins what is on.
fn follow(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut lp: ResMut<WorldLoop>,
    events: Option<ResMut<MarketEvents>>,
    players: Query<(Entity, &ServerPlayer)>,
    mut links: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    let unix = now();
    let mut events = events;
    if let Some(ev) = events.as_deref_mut() {
        console(ev, unix);
    }
    if t < *next {
        return;
    }
    *next = t + 1.0;
    let active: Vec<MarketEvent> = events.as_deref().map(|e| e.active.iter().map(|a| a.0).collect()).unwrap_or_default();
    let md = market_day(unix);
    let tax_pm = crate::economy::exchange::tax_permille(unix, events.as_deref().and_then(|e| e.tax_permille()));
    let ids: Vec<&str> = active.iter().map(|e| e.id()).collect();
    let (started, ended) = diff(&lp.active, &active);
    let md_flip = lp.market_day.is_some_and(|m| m != md);
    let first = lp.market_day.is_none();
    if !started.is_empty() || !ended.is_empty() || md_flip || first {
        publish(&ids, md);
        info!(
            "world loop: events {:?} (started {:?}, ended {:?}); Market Day {md}; surge {:?}; {} patrol line(s)",
            ids,
            started.iter().map(|e| e.id()).collect::<Vec<_>>(),
            ended.iter().map(|e| e.id()).collect::<Vec<_>>(),
            surge_now(),
            patrol_orders().len()
        );
    }
    let mut toasts: Vec<(String, String)> = vec![];
    if !first {
        toasts.extend(started.iter().filter(|e| announced(**e)).map(|e| event_toast(*e, true)));
        toasts.extend(ended.iter().filter(|e| announced(**e)).map(|e| event_toast(*e, false)));
        if md_flip {
            toasts.push((MARKET_DAY_TITLE.to_owned(), market_day_toast(md, tax_pm)));
        }
    }
    lp.active = active.clone();
    lp.market_day = Some(md);
    if !announce_enabled() {
        return;
    }
    let send = |links: &mut Query<&mut MessageSender<QuestNotice>, With<ClientOf>>, link: Entity, (h, x): &(String, String)| {
        if let Ok(mut tx) = links.get_mut(link) {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(h.clone()), text: Txt::en(x.clone()), have: 0, need: 0, quest: None });
        }
    };
    // What's on, for a player who just joined (the events that change the world, and Market Day).
    let mut on: Vec<(String, String)> = active.iter().filter(|e| announced(**e)).map(|e| event_toast(*e, true)).collect();
    if md {
        on.push((MARKET_DAY_TITLE.to_owned(), market_day_toast(true, tax_pm)));
    }
    let mut seen = HashSet::new();
    for (e, sp) in &players {
        seen.insert(e);
        if lp.greeted.insert(e) {
            for x in &on {
                send(&mut links, sp.link, x);
                lp.toasts += 1;
            }
            continue;
        }
        for x in &toasts {
            send(&mut links, sp.link, x);
            lp.toasts += 1;
        }
    }
    lp.greeted.retain(|e| seen.contains(e));
    for (h, x) in &toasts {
        info!("world loop: announced \"{h}: {x}\"");
    }
}

// ---------------------------------------------------------------------------
// Holiday cosmetics and the gear-class commission (used by `quests::commissions`)
// ---------------------------------------------------------------------------

/// HL's holiday cosmetics: the house capes (`REW_HouseChest_*`), by house, and the seasonal Room of
/// Requirement decorations' conjuration recipes (`Recipe_Transfiguration_Sanc_HalloweenPumpkins`,
/// `..._ChristmasTree`; HL's `SancDecorationsSeasonal`), by holiday.
#[derive(Resource, Default, Clone, Debug)]
pub struct HouseCapes {
    pub capes: Vec<(House, String)>,
    pub seasonal: Vec<(String, String)>,
}

impl HouseCapes {
    pub fn load(db: &std::path::Path) -> HouseCapes {
        let mut m = vec![];
        let Ok(c) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return HouseCapes::default() };
        let seasonal: Vec<(String, String)> = c
            .prepare("SELECT ItemID FROM ItemDefinition WHERE ItemID LIKE 'Recipe_Transfiguration_Sanc_%' AND (ItemID LIKE '%Halloween%' OR ItemID LIKE '%Christmas%')")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default()
            .into_iter()
            .map(|id| (if id.contains("Halloween") { "halloween" } else { "christmas" }.to_owned(), id))
            .collect();
        let rows: Vec<(String, String)> = c
            .prepare("SELECT LootCategoryID, ContainerID FROM LootContainerContents WHERE LootCategoryID LIKE 'REW_HouseChest_%'")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default();
        for (cat, item) in rows {
            let house = match cat.trim_start_matches("REW_HouseChest_") {
                "Gryff" => House::Gryffindor,
                "Huff" => House::Hufflepuff,
                "Raven" => House::Ravenclaw,
                "Slyth" => House::Slytherin,
                _ => continue,
            };
            m.push((house, item.trim_start_matches("ITEM_").to_owned()));
        }
        HouseCapes { capes: m, seasonal }
    }
}

/// UTC civil year of a Unix time.
pub fn year_of(unix: i64) -> i64 {
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let (m, _) = crate::seasons::month_day(unix);
    yoe + era * 400 + i64::from(m <= 2)
}

/// The holiday a commission's event belongs to, and the year it counts for (Christmas in January
/// belongs to the December before).
pub fn holiday_key(event: &str, unix: i64) -> Option<String> {
    let y = year_of(unix);
    match event {
        "halloween" => Some(format!("halloween:{y}")),
        "christmas" => {
            let (m, _) = crate::seasons::month_day(unix);
            Some(format!("christmas:{}", if m == 1 { y - 1 } else { y }))
        }
        _ => None,
    }
}

/// `world_state` keys this stage writes.
pub const WS_PREFIX: &str = "stageg:";

type StateLoad = Mutex<std::sync::mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>;

/// Holiday cosmetics already given (`world_state` keys `stageg:holiday:<holiday>:<year>:<account>`),
/// loaded once at start with the day's stall rents (`stageg:rent:<day>:<character>`).
#[derive(Resource, Default)]
pub struct HolidayAwards {
    pub loaded: bool,
    pub given: HashSet<String>,
    loading: Option<StateLoad>,
}

impl HolidayAwards {
    pub fn key(holiday: &str, account: i64) -> String {
        format!("{WS_PREFIX}holiday:{holiday}:{account}")
    }

    /// What this delivery earns, if anything: a holiday commission, the account's first of that
    /// holiday this year: the house's cape and the holiday's decoration recipe. Marks it given:
    /// (HL item ids, `world_state` key).
    pub fn award(&mut self, hl: &HouseCapes, event: &str, unix: i64, account: i64, house: House) -> Option<(Vec<String>, String)> {
        if !holiday_cosmetics_enabled() || !self.loaded {
            return None;
        }
        let k = Self::key(&holiday_key(event, unix)?, account);
        let items: Vec<String> = hl.capes.iter().filter(|c| c.0 == house).map(|c| c.1.clone()).chain(hl.seasonal.iter().filter(|s| s.0 == event).map(|s| s.1.clone())).collect();
        if items.is_empty() {
            return None;
        }
        self.given.insert(k.clone()).then_some((items, k))
    }
}

fn load_awards(store: Option<Res<Store>>, mut aw: ResMut<HolidayAwards>, mut stalls: ResMut<stalls::Stalls>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>) {
    // Shared store phase 3: another realm changed the shared world state (a cape given there counts here).
    if let Some(g) = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD))
        && g != *seen
        && aw.loading.is_none()
    {
        *seen = g;
        aw.loaded = false;
    }
    if aw.loaded {
        return;
    }
    let Some(store) = store.as_deref() else {
        aw.loaded = true;
        return;
    };
    match aw.loading.take() {
        None => aw.loading = Some(Mutex::new(store.call(|r| r.world_state()))),
        Some(rx) => {
            let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(std::sync::mpsc::TryRecvError::Disconnected));
            match got {
                Err(std::sync::mpsc::TryRecvError::Empty) => aw.loading = Some(rx),
                Ok(Ok(rows)) => {
                    let rent = format!("{WS_PREFIX}rent:");
                    for (k, _) in rows.into_iter().filter(|(k, _)| k.starts_with(WS_PREFIX)) {
                        if let Some(rest) = k.strip_prefix(&rent) {
                            let mut p = rest.split(':');
                            if let (Some(Ok(d)), Some(Ok(c))) = (p.next().map(str::parse::<i64>), p.next().map(str::parse::<i64>)) {
                                stalls.rent_paid.insert((d, c));
                            }
                        } else {
                            aw.given.insert(k);
                        }
                    }
                    aw.loaded = true;
                    info!("world loop: {} holiday cosmetic(s) given, {} stall rent(s) on record", aw.given.len(), stalls.rent_paid.len());
                }
                other => error!("world loop: loading world_state failed ({:?}); holiday cosmetics wait", other.err()),
            }
        }
    }
}

/// Is `item` a gear-class commission item?
pub fn is_class(item: &str) -> bool {
    item == RARE_GEAR
}

/// Gladrags' commission line for the board, if on.
pub fn extra_board() -> Vec<(String, String, u32)> {
    if !rare_gear_enabled() {
        return vec![];
    }
    let s = RARE_GEAR_COMMISSION.get();
    let mut p = s.split(':');
    match (p.next().map(str::trim), p.next().and_then(|q| q.trim().parse::<u32>().ok())) {
        (Some(v), Some(q)) if !v.is_empty() && q > 0 => vec![(v.to_owned(), RARE_GEAR.to_owned(), q)],
        _ => vec![],
    }
}

/// A class item's price for the commission's pay.
pub fn class_price(item: &str) -> Option<u32> {
    is_class(item).then(|| RARE_GEAR_PRICE.get())
}

/// A class item's name on the quest screen.
pub fn class_label(item: &str) -> Option<String> {
    is_class(item).then(|| "Rare gear (any slot)".to_owned())
}

fn rare_stacks<'a>(inv: &'a crate::inventory::Inventory, g: &'a crate::inventory::GearCatalog) -> impl Iterator<Item = &'a shared::inventory::ItemStack> + 'a {
    inv.items.iter().filter(move |s| g.slot_of(&s.id).is_some() && g.rarity_of(&s.id) == shared::inventory::Rarity::Rare)
}

/// Carried units of a class item (plain gear stacks; worn pieces and Stage F instances don't count).
pub fn class_carried(inv: &crate::inventory::Inventory, gear: Option<&crate::inventory::GearCatalog>, item: &str) -> u32 {
    let Some(g) = gear.filter(|_| is_class(item)) else { return 0 };
    rare_stacks(inv, g).map(|s| s.qty).sum()
}

/// Takes `n` units of a class item from the plain stacks (smallest first, so whole stacks go);
/// returns the ids and counts taken.
pub fn class_take(inv: &mut crate::inventory::Inventory, gear: Option<&crate::inventory::GearCatalog>, item: &str, n: u32) -> Vec<(String, u32)> {
    let Some(g) = gear.filter(|_| is_class(item)) else { return vec![] };
    let mut ids: Vec<(String, u32)> = rare_stacks(inv, g).map(|s| (s.id.clone(), s.qty)).collect();
    ids.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    let mut left = n;
    let mut out = vec![];
    for (id, _) in ids {
        if left == 0 {
            break;
        }
        let k = inv.take(&id, left);
        left -= k;
        out.push((id, k));
    }
    out
}

pub struct WorldLoopPlugin {
    pub db: Option<std::path::PathBuf>,
}

impl Plugin for WorldLoopPlugin {
    fn build(&self, app: &mut App) {
        let capes = self.db.as_deref().map(HouseCapes::load).unwrap_or_default();
        info!("world loop: holiday cosmetics {:?} / {:?}", capes.capes, capes.seasonal);
        info!(
            "world loop: event spawns {}, Market Day crowd {}, announcements {}, holiday capes {} ({} houses), rare gear commission {}, stalls {}",
            if spawns_enabled() { "on" } else { "off (OPENHL_EVENT_SPAWNS=0)" },
            if crowd_enabled() { "on" } else { "off" },
            if announce_enabled() { "on" } else { "off" },
            if holiday_cosmetics_enabled() { "on" } else { "off" },
            capes.capes.len(),
            if rare_gear_enabled() { "on" } else { "off" },
            if stalls::enabled() { "on" } else { "off (OPENHL_MARKET_STALLS=0)" },
        );
        app.insert_resource(capes).init_resource::<WorldLoop>().init_resource::<HolidayAwards>().init_resource::<stalls::Stalls>().add_systems(Update, (publish_game_day, load_awards, follow, stalls::handle).chain()).add_plugins(crowd::CrowdPlugin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surge_and_patrol_tables() {
        assert_eq!(enemy_family("Troll_Mountain"), Some("troll"));
        assert_eq!(enemy_family("GoblinSniper"), Some("goblin"));
        assert_eq!(enemy_family("DW_Poacher_Grunt"), Some("poacher"));
        assert_eq!(enemy_family("DW_Poacher_Boss_L4"), None);
        assert_eq!(enemy_family("Ranrak"), None);
        let t = EVENT_SPAWNS.get();
        assert_eq!(surge_for(&t, &[]), vec![]);
        assert_eq!(surge_for(&t, &["troll_season"]), vec![("troll".to_owned(), 1.5)]);
        let g = surge_for(&t, &["goblin_unrest", "dragon_pox"]);
        assert_eq!(g, vec![("goblin".to_owned(), 1.5), ("poacher".to_owned(), 1.25)]);
        // 2 × 1.5 = 3; 3 × 1.5 = 4.5 → 5 or 4 by the roll; 0 stays 0; × 1 unchanged.
        assert_eq!(scaled(2, 1.5, 0.9), 3);
        assert_eq!((scaled(3, 1.5, 0.4), scaled(3, 1.5, 0.6)), (5, 4));
        assert_eq!(scaled(0, 1.5, 0.0), 0);
        assert_eq!(scaled(5, 1.0, 0.0), 5);
        let p = patrols_for(&EVENT_PATROLS.get(), &["goblin_unrest"]);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].enemy.as_str(), p[0].count), ("GoblinMelee", 2));
        let anchors = vec![
            ("camp_b".to_owned(), Vec3::new(100.0, 0.0, 0.0), vec!["goblin"]),
            ("camp_a".to_owned(), Vec3::ZERO, vec!["goblin", "poacher"]),
            ("trolls".to_owned(), Vec3::new(0.0, 0.0, 500.0), vec!["troll"]),
        ];
        let plan = plan_patrols(&anchors, &p, 6, 30.0);
        assert_eq!(plan.len(), 2, "one group per goblin anchor");
        assert_eq!(plan[0].tag, "goblin_unrest:goblin:camp_a");
        assert!((plan[0].center.distance(Vec3::ZERO) - 30.0).abs() < 0.01);
        assert_eq!(plan[0].members, vec![("GoblinMelee".to_owned(), 2), ("GoblinSniper".to_owned(), 1)]);
        assert_eq!(plan_patrols(&anchors, &p, 1, 30.0).len(), 1);
        assert!(plan_patrols(&anchors, &[], 6, 30.0).is_empty());
    }

    #[test]
    fn holidays_crowd_and_gear_class() {
        // 2026-10-31 (Saturday, Halloween) and 2027-01-02 (Christmas of 2026).
        let oct31 = 1_793_448_000;
        let jan2 = oct31 + 63 * 86_400;
        assert_eq!(year_of(oct31), 2026);
        assert_eq!(year_of(jan2), 2027);
        assert_eq!(holiday_key("halloween", oct31).as_deref(), Some("halloween:2026"));
        assert_eq!(holiday_key("christmas", jan2).as_deref(), Some("christmas:2026"));
        assert_eq!(holiday_key("full_moon", oct31), None);
        let capes = HouseCapes { capes: vec![(House::Hufflepuff, "Back_100_Legendary".to_owned())], seasonal: vec![("halloween".into(), "Recipe_Transfiguration_Sanc_HalloweenPumpkins".into())] };
        let mut aw = HolidayAwards { loaded: true, ..default() };
        let want = holiday_cosmetics_enabled().then(|| vec!["Back_100_Legendary".to_owned(), "Recipe_Transfiguration_Sanc_HalloweenPumpkins".to_owned()]);
        assert_eq!(aw.award(&capes, "halloween", oct31, 7, House::Hufflepuff).map(|a| a.0), want);
        assert_eq!(aw.award(&capes, "halloween", oct31 + 3600, 7, House::Hufflepuff), None, "once per account and holiday");
        assert_eq!(aw.award(&capes, "dragon_pox", oct31, 8, House::Hufflepuff), None);
        assert_eq!(aw.award(&capes, "christmas", jan2, 8, House::Slytherin), None, "nothing for that house and holiday in this table");
        let mut cold = HolidayAwards::default();
        assert_eq!(cold.award(&capes, "halloween", oct31, 9, House::Hufflepuff), None, "not before the record is loaded");
        // The crowd: only the Plaza's rows, only on Market Day.
        assert_eq!(crowd_count("HM_HogsheadAlleyT4", 12), 12);
        // Gladrags: Rare gear of any slot, plain stacks only.
        use shared::{appearance::GearSlot, inventory::Rarity};
        let cat = crate::inventory::GearCatalog::for_test(&[("Back_001_Rare", GearSlot::Back, Rarity::Rare), ("Hand_002_Rare", GearSlot::Hand, Rarity::Rare), ("Back_003_Epic", GearSlot::Back, Rarity::Epic)]);
        let mut inv = crate::inventory::Inventory { items: crate::trade::stacks(&[("Back_001_Rare", 1), ("Hand_002_Rare", 2), ("Back_003_Epic", 1), ("Moonstone", 5)]), ..default() };
        assert_eq!(class_carried(&inv, Some(&cat), RARE_GEAR), 3);
        assert_eq!(class_carried(&inv, Some(&cat), "Moonstone"), 0);
        let took = class_take(&mut inv, Some(&cat), RARE_GEAR, 2);
        assert_eq!(took.iter().map(|t| t.1).sum::<u32>(), 2);
        assert_eq!(class_carried(&inv, Some(&cat), RARE_GEAR), 1);
        assert_eq!(inv.qty("Back_003_Epic"), 1);
        assert_eq!(extra_board(), if rare_gear_enabled() { vec![("AugustusHill".to_owned(), RARE_GEAR.to_owned(), 2)] } else { vec![] });
        assert_eq!(class_price(RARE_GEAR), Some(18));
    }

    #[test]
    fn toasts_and_diffs() {
        let (s, e) = diff(&[MarketEvent::FullMoon], &[MarketEvent::FullMoon, MarketEvent::TrollSeason]);
        assert_eq!((s, e), (vec![MarketEvent::TrollSeason], vec![]));
        let (h, t) = event_toast(MarketEvent::TrollSeason, true);
        assert_eq!(h, "Troll Season");
        assert!(t.contains("Troll Mucus") && t.contains("toward the roads"));
        assert!(event_toast(MarketEvent::GoblinUnrest, false).1.contains("palisades"));
        assert!(announced(MarketEvent::TrollSeason) && announced(MarketEvent::Halloween));
        assert!(!announced(MarketEvent::FullMoon) && !announced(MarketEvent::PoacherRaid) && !announced(MarketEvent::AshwinderIncursion));
        assert!(market_day_toast(true, 25).contains("stall"));
        let mut m = MarketEvents::default();
        force_event(&mut m, MarketEvent::TrollSeason, 1000, 2);
        assert_eq!(m.active, vec![(MarketEvent::TrollSeason, 1000 + 2 * 86_400)]);
    }

    /// rc159 (rc158 e3: the toast said 25‰ while Goblin Unrest's 70‰ was charged): the toast quotes the tax in force.
    #[test]
    fn the_market_day_toast_quotes_the_tax_charged() {
        let usual = crate::economy::exchange::TAX_PERMILLE.get();
        let md = crate::economy::exchange::MARKET_DAY_TAX_PERMILLE.get();
        let unrest = crate::economy::exchange::UNREST_TAX_PERMILLE.get();
        let quiet = market_day_toast(true, md);
        assert!(quiet.contains(&format!("({md}‰)")), "{quiet}");
        assert_eq!(usual == md * 2, quiet.contains("half their usual cut"), "{quiet}");
        let t = market_day_toast(true, unrest);
        assert!(t.contains(&format!("the goblins take {unrest}‰,")) && !t.contains(&format!("{md}‰")) && !t.contains("cut"), "{t}");
        assert_eq!(market_cut(usual - 1), format!("a smaller cut ({}‰)", usual - 1));
        // What `follow` passes: Unrest outranks Market Day (`exchange::tax_permille`).
        let mut ev = MarketEvents::default();
        force_event(&mut ev, MarketEvent::GoblinUnrest, now(), 1);
        assert_eq!(crate::economy::exchange::tax_permille(now(), ev.tax_permille()), unrest);
    }

    /// The loop's systems initialise and run together in a World (B0001), with and without the market events.
    #[test]
    fn world_loop_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(WorldLoopPlugin { db: None });
        app.update();
        app.insert_resource(MarketEvents { active: vec![(MarketEvent::TrollSeason, now() + 3600)], ..default() });
        app.update();
        app.update();
        assert!(app.world().resource::<HolidayAwards>().loaded, "no store: nothing to load");
        assert!(app.world().resource::<WorldLoop>().market_day.is_some());
    }
}
