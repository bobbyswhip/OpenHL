//! Lore-loop §4: **the Relief Fund**. While a day-long market event runs (Dragon Pox, Troll Season, Goblin
//! Unrest: `MarketEvent::DAILY`), anyone may give galleons at the Owlery or the Post Office (`/fund <n>g`;
//! `/fund` alone shows the pot) to end it early: Pippin's Pox remedies paid for, the trolls driven back, the
//! goblins calmed (the Exchange tax falls back from `exchange.unrest_tax_permille`). The gold is destroyed
//! (audit kind `relief_fund`, a pure sink). The goal is [`FUND_G_PER_ACTIVE_HOUR`] × yesterday's active
//! player-hours, at least [`FUND_MIN_GOAL`]. Givers are named in the Daily Prophet; nothing else is paid,
//! ever (no house points, no stat, no title: owner Q5 default).
//!
//! Store: one `world_state` row per fund (`fund:<event>:<event end>`, JSON [`Pot`]), written in the same
//! transaction as the giver's inventory (`Repo::commit_with_state`). A fund that reached its goal keeps its
//! event ended across a restart.
//!
//! Escape: `OPENHL_RELIEF_FUND=0` (no fund; `/fund` says so).

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::HashMap,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    inventory::InventorySync,
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use super::Reason;
use crate::{
    ClientInfo, ServerPlayer,
    inventory::Inventory,
    persist::Persisted,
    quests::happenings::{MarketEvent, MarketEvents},
    store::{Store, now},
};

pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// Lore-loop §4: the Relief Fund's goal per active player-hour of the day before (20 players x 4 h:
        /// about 200 g).
        #[prop(unit = "g", min = 0.0)]
        pub static FUND_G_PER_ACTIVE_HOUR: f32 = 2.5;
        /// The smallest goal (a quiet server still has to mean it).
        #[prop(unit = "g", min = 1.0)]
        pub static FUND_MIN_GOAL: u32 = 100;
    }
}
pub use tuning::*;

/// The audit kind of a gift.
pub const KIND: &str = "relief_fund";
pub const WS_PREFIX: &str = "fund:";

/// `OPENHL_RELIEF_FUND=0`: no Relief Fund.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_RELIEF_FUND"))
}

/// The goal for a day after `yesterday_s` active player-seconds.
pub fn goal_for(yesterday_s: i64) -> u32 {
    ((yesterday_s.max(0) as f32 / 3600.0 * FUND_G_PER_ACTIVE_HOUR.get()).round() as u32).max(FUND_MIN_GOAL.get())
}

/// What a fund can end.
pub fn fundable(ev: MarketEvent) -> bool {
    MarketEvent::DAILY.iter().any(|d| d.0 == ev)
}

/// What ending it does, said to everyone.
pub fn relief_line(ev: MarketEvent) -> &'static str {
    match ev {
        MarketEvent::DragonPox => "The Relief Fund has paid for J. Pippin's remedies: the Dragon Pox scare is over early.",
        MarketEvent::TrollSeason => "The Relief Fund has paid the wardens to drive the trolls back into the hills early.",
        MarketEvent::GoblinUnrest => "The Relief Fund has calmed the goblins at the counter: their cut on the Exchange is back to usual.",
        _ => "The Relief Fund has done its work.",
    }
}

/// One fund (`world_state` JSON).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Pot {
    pub pot: u32,
    pub goal: u32,
    /// Givers' names, in order of their first gift.
    pub givers: Vec<String>,
    pub ended: bool,
}

impl Pot {
    /// A gift of at most `want`: what is taken (never past the goal).
    pub fn give(&mut self, want: u32, who: &str) -> u32 {
        let take = want.min(self.goal.saturating_sub(self.pot));
        if take > 0 {
            self.pot += take;
            if !self.givers.iter().any(|g| g == who) {
                self.givers.push(who.to_owned());
            }
            self.ended |= self.pot >= self.goal;
        }
        take
    }
}

/// Shared store phase 3: a gift the fund no longer had room for (another realm's givers reached the goal
/// first), back to the giver by owl.
fn refund(character: i64, gold: u32, now: i64) -> crate::store::trade::MailRow {
    crate::store::trade::MailRow {
        id: crate::economy::exchange::mint_id(),
        sender_name: "The Relief Fund".into(),
        recipient_id: character,
        kind: "returned".into(),
        text: format!("The fund reached its goal before your gift arrived: here are the {gold} Galleons it didn't need."),
        gold,
        sent_at: now,
        deliver_at: now,
        ..Default::default()
    }
}

/// `fund:<event id>:<event end>`.
pub fn key(ev: MarketEvent, end: i64) -> String {
    format!("{WS_PREFIX}{}:{end}", ev.id())
}

/// `/fund`, `/fund 50`, `/fund 50g`: `Some(None)` = the status, `Some(Some(n))` = a gift.
pub fn parse(line: &str) -> Option<Option<u32>> {
    let w = line.trim().trim_start_matches('/');
    let rest = w.strip_prefix("fund")?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let arg = rest.trim().trim_end_matches(['g', 'G']).trim();
    if arg.is_empty() {
        return Some(None);
    }
    Some(arg.parse::<u32>().ok().filter(|n| *n > 0).map(Some).unwrap_or(Some(0)))
}

static QUEUE: Mutex<Vec<(Entity, String)>> = Mutex::new(Vec::new());

/// The chat line `/fund ...` (from `plugins`' chat routing): `true` = taken.
pub fn intercept(link: Entity, line: &str) -> bool {
    if parse(line).is_none() {
        return false;
    }
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((link, line.to_owned()));
    true
}

static CONSOLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console `/fund <name> <n>` (operators and tests): the gift goes through [`handle`] as if `<name>` had
/// typed `/fund <n>g` (same reach, gold and store rules).
pub fn push_console(line: String) {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

fn console(players: Query<(&PlayerName, &ServerPlayer)>) {
    for line in std::mem::take(&mut *CONSOLE.lock().unwrap_or_else(|e| e.into_inner())) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.get(1), w.get(2)) {
            (Some(name), Some(n)) => match players.iter().find(|(p, _)| p.0.eq_ignore_ascii_case(name)) {
                Some((_, sp)) => {
                    intercept(sp.link, &format!("/fund {n}"));
                    println!("/fund: {name} gives {n}");
                }
                None => println!("/fund: no player named {name}"),
            },
            _ => println!("usage: /fund <name> <n>"),
        }
    }
}

type StateLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>;

#[derive(Resource, Default)]
pub struct Funds {
    pub loaded: bool,
    loading: Option<StateLoad>,
    /// Shared store phase 3: gifts written (key, the fund as stored after it), to put in the cache.
    stored: Vec<Mutex<mpsc::Receiver<anyhow::Result<(String, String)>>>>,
    /// key → pot.
    pub pots: HashMap<String, Pot>,
}

/// The day-long event a gift goes to now (the first in force), with its end.
fn current(events: &MarketEvents) -> Option<(MarketEvent, i64)> {
    events.active.iter().copied().find(|(e, _)| fundable(*e))
}

fn load(store: Option<Res<Store>>, mut funds: ResMut<Funds>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>) {
    // Shared store phase 3: the funds as stored after this realm's gifts (other realms give too).
    for rx in std::mem::take(&mut funds.stored) {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => funds.stored.push(rx),
            Ok(Ok((k, v))) => {
                if let Ok(p) = serde_json::from_str::<Pot>(&v) {
                    funds.pots.insert(k, p);
                }
            }
            other => error!("store: relief fund gift not stored ({:?})", other.err()),
        }
    }
    // Another realm changed the shared world state: the funds are reloaded in the background.
    let changed = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD)).is_some_and(|g| std::mem::replace(&mut *seen, g) != g);
    if funds.loaded && !changed && funds.loading.is_none() {
        return;
    }
    let Some(store) = store.as_deref() else {
        funds.loaded = true;
        return;
    };
    match funds.loading.take() {
        None => funds.loading = Some(Mutex::new(store.call(|r| r.world_state()))),
        Some(rx) => match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => funds.loading = Some(rx),
            Ok(Ok(rows)) => {
                for (k, v) in rows.into_iter().filter(|(k, _)| k.starts_with(WS_PREFIX)) {
                    if let Ok(p) = serde_json::from_str::<Pot>(&v) {
                        funds.pots.insert(k, p);
                    }
                }
                if !funds.loaded {
                    info!("relief fund: {} fund(s) on record", funds.pots.len());
                }
                funds.loaded = true;
            }
            other => error!("relief fund: loading world_state failed ({:?}); the fund waits", other.err()),
        },
    }
}

/// A player's body as a gift reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct Giver {
    name: &'static PlayerName,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    persisted: Option<&'static mut Persisted>,
}

/// Gifts and status requests; a fund that reached its goal ends its event (and keeps it ended).
fn handle(
    store: Option<Res<Store>>,
    mut funds: ResMut<Funds>,
    events: Option<ResMut<MarketEvents>>,
    board: Option<Res<crate::quests::commissions::Board>>,
    offices: Option<Res<crate::owlpost::PostOffices>>,
    infos: Query<&ClientInfo>,
    mut players: Query<Giver>,
    everyone: Query<&ServerPlayer>,
    mut links: Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>,
) {
    let reqs = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(mut events) = events else { return };
    // Ended funds keep their events ended (a restart rolls the day's event again).
    let ended: Vec<String> = funds.pots.iter().filter(|(_, p)| p.ended).map(|(k, _)| k.clone()).collect();
    if !ended.is_empty() {
        let n = events.active.len();
        events.active.retain(|(e, end)| !ended.contains(&key(*e, *end)));
        events.dirty |= events.active.len() != n;
    }
    let tell = |links: &mut Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>, link: Entity, text: String| {
        if let Ok((mut tx, _)) = links.get_mut(link) {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Relief Fund"), text: Txt::en(text), have: 0, need: 0, quest: None });
        }
    };
    for (link, line) in reqs {
        let Some(want) = parse(&line) else { continue };
        if !enabled() {
            tell(&mut links, link, "There's no Relief Fund on this server.".into());
            continue;
        }
        if !funds.loaded {
            tell(&mut links, link, "The Post Office is still counting the fund.".into());
            continue;
        }
        let Some((ev, end)) = current(&events) else {
            tell(&mut links, link, "There's nothing to relieve today: the Relief Fund opens during Dragon Pox, Troll Season or Goblin Unrest.".into());
            continue;
        };
        let k = key(ev, end);
        let goal = funds.pots.get(&k).map_or_else(|| goal_for(board.as_deref().map_or(0, |b| b.yesterday_s)), |p| p.goal);
        let pot = funds.pots.entry(k.clone()).or_insert_with(|| Pot { goal, ..default() }).clone();
        let Some(want) = want else {
            tell(&mut links, link, format!("The Relief Fund against the {}: {} of {} g. Give at the Owlery or the Post Office: /fund <n>g", ev.title(), pot.pot, pot.goal));
            continue;
        };
        let Some(player) = infos.get(link).ok().and_then(|i| i.player) else { continue };
        let Ok(mut g) = players.get_mut(player) else { continue };
        if want == 0 {
            tell(&mut links, link, "Write /fund <n>g, e.g. /fund 50g".into());
            continue;
        }
        // Shared store phase 6a: no money moves while the database is unreachable.
        if store.as_deref().is_some_and(|s| s.ledgers_closed()) {
            tell(&mut links, link, crate::store::LEDGERS_CLOSED.into());
            continue;
        }
        let feet = crate::wardrobe::overland_feet(Some(g.pos), g.world);
        if !offices.as_deref().is_some_and(|o| o.at(feet)) {
            tell(&mut links, link, "Gifts to the Relief Fund are taken at the Owlery or the Post Office.".into());
            continue;
        }
        let Some(p) = g.persisted.as_deref_mut().filter(|p| p.ready_for_craft()) else {
            tell(&mut links, link, "Your belongings are still being fetched.".into());
            continue;
        };
        let room = pot.goal.saturating_sub(pot.pot);
        let amount = want.min(room);
        if amount == 0 {
            continue;
        }
        if g.inv.money < amount {
            tell(&mut links, link, format!("You don't have {amount} galleons."));
            continue;
        }
        let pre = crate::persist::take_inventory_change_as(p, &g.inv, None);
        super::debit(&mut g.inv, amount, Reason::Kind(KIND));
        let change = crate::persist::take_inventory_change(p, &g.inv, KIND);
        let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
        if let Some((_, rows)) = &change {
            audit.extend(rows.iter().cloned().map(|mut r| {
                r.detail = format!("relief fund {k}");
                r
            }));
        }
        let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(&g.inv));
        let who = g.name.0.clone();
        let entry = funds.pots.entry(k.clone()).or_default();
        entry.give(amount, &who);
        let next = entry.clone();
        if let Some(store) = store.as_deref() {
            // Shared store phase 3: the gift lands on the stored fund under its lock (other realms give to it
            // too); what the goal no longer has room for goes back to the giver by owl.
            let (a, c, key, giver) = (p.account_id, p.character_id, k.clone(), who.clone());
            let rx = store.call(move |r| {
                let mut f = |stored: Option<&str>| {
                    let mut pot: Pot = stored.and_then(|v| serde_json::from_str(v).ok()).unwrap_or(Pot { goal, ..Default::default() });
                    let back = amount - pot.give(amount, &giver);
                    let letters = if back > 0 { vec![refund(c, back, now())] } else { vec![] };
                    (serde_json::to_string(&pot).unwrap_or_default(), letters)
                };
                r.update_with_state(a, c, (&snap, &audit), &key, &mut f, now()).map(|v| (key.clone(), v))
            });
            funds.stored.push(Mutex::new(rx));
        }
        info!("relief fund: {who} gave {amount} g against the {} ({} of {} g)", ev.title(), next.pot, next.goal);
        crate::prophet::note_relief(ev.title(), &next.givers, next.pot, next.goal, next.ended);
        if let Ok((_, mut inv_tx)) = links.get_mut(link) {
            inv_tx.send::<ReliableChannel>(g.inv.sync());
        }
        tell(&mut links, link, format!("You gave {amount} g to the Relief Fund against the {}: {} of {} g.", ev.title(), next.pot, next.goal));
        if next.ended {
            events.active.retain(|(e, _)| *e != ev);
            events.dirty = true;
            info!("relief fund: the {} ends early ({} giver(s))", ev.title(), next.givers.len());
            let line = relief_line(ev).to_owned();
            for sp in &everyone {
                if let Ok((mut tx, _)) = links.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en("Relief Fund"), text: Txt::en(line.clone()), have: 0, need: 0, quest: None });
                }
            }
        }
    }
}

pub struct FundPlugin;

impl Plugin for FundPlugin {
    fn build(&self, app: &mut App) {
        info!("relief fund: {}", if enabled() { "on" } else { "off (OPENHL_RELIEF_FUND=0)" });
        app.init_resource::<Funds>().add_systems(Update, (load, console, handle).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fund_rules() {
        assert_eq!(parse("/fund"), Some(None));
        assert_eq!(parse("/fund 50g"), Some(Some(50)));
        assert_eq!(parse("/fund 50"), Some(Some(50)));
        assert_eq!(parse("/fund lots"), Some(Some(0)));
        assert_eq!(parse("/funds"), None);
        assert_eq!(parse("/stall"), None);
        assert_eq!(goal_for(80 * 3600), 200, "20 players x 4 h");
        assert_eq!(goal_for(0), FUND_MIN_GOAL.get());
        assert!(fundable(MarketEvent::DragonPox) && fundable(MarketEvent::GoblinUnrest) && !fundable(MarketEvent::FullMoon));
        let mut p = Pot { goal: 100, ..Default::default() };
        assert_eq!(p.give(60, "Ada"), 60);
        assert_eq!(p.give(60, "Bea"), 40, "never past the goal");
        assert_eq!(p.give(10, "Ada"), 0);
        assert!(p.ended);
        assert_eq!(p.givers, vec!["Ada".to_owned(), "Bea".to_owned()]);
        assert_eq!(key(MarketEvent::DragonPox, 9), "fund:dragon_pox:9");
        // The chat route (`plugins`): `/fund ...` is taken, other lines are not.
        let link = Entity::from_bits(77);
        assert!(intercept(link, "/fund 25g") && intercept(link, "/fund") && !intercept(link, "/w Bea hi") && !intercept(link, "/funds"));
    }

    /// The fund's systems initialise in a World; an ended fund keeps its event ended.
    #[test]
    fn fund_systems_initialise_and_keep_an_ended_event_ended() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(FundPlugin).init_resource::<MarketEvents>();
        app.world_mut().resource_mut::<MarketEvents>().active.push((MarketEvent::DragonPox, 5));
        app.update();
        assert_eq!(app.world().resource::<MarketEvents>().active.len(), 1);
        app.world_mut().resource_mut::<Funds>().pots.insert(key(MarketEvent::DragonPox, 5), Pot { pot: 100, goal: 100, givers: vec!["Ada".into()], ended: true });
        app.update();
        assert!(app.world().resource::<MarketEvents>().active.is_empty());
    }
}
