//! Economy Stage D (docs/design/economy.md §6.1, §6.5, §9): the player-to-player **trade window**.
//!
//! - **Invite** a player by name within [`RANGE_M`] (both in the same world, neither knocked out
//!   nor hit within `floo.combat_lock_s`, neither already trading). An invitation the other side
//!   also sent opens the trade at once; otherwise the invitee answers ([`TradeRequest::Respond`]).
//! - **Offers**: up to `shared::trade::TRADE_MAX_STACKS` carried stacks plus galleons each. Any change
//!   resets both accepts. Things that never change hands ([`Untradeable`]: HL's quest and
//!   curriculum items, the House Token, and Floo Powder via `economy::untradeable`) are refused.
//! - **Two-step lock**: both *Accept* → the offers freeze for `shared::trade::TRADE_FREEZE_S` → both
//!   *Confirm* → the server re-checks both inventories and commits.
//! - **One transaction** (`Repo::commit_trade`): both inventories, paired `audit_log` rows (kind
//!   `trade`, detail `trade <id> with <character id>`) and the `trades` row with the trade id
//!   (idempotency key). Each side's changes since its last save are booked first under their own
//!   kinds, and the persist baselines move with the commit, so the 30 s diff never sees half a trade.
//! - **Cancelled** when either side moves [`MOVE_CANCEL_M`] from where the trade opened, leaves the
//!   range or the world, is hit or knocked out, or disconnects.
//! - Rate limit `trade.requests_per_s` per player (over it: refused, `cheats` `trade_rate`); bad
//!   offers count as `trade_invalid`; galleons given for nothing are flagged (`trade_flag`, not blocked).
//!
//! Escape: `OPENHL_TRADE=0` (no trade window: every request refused). Properties: `trade.*`.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    combat::CombatState,
    inventory::{InventorySync, ItemStack},
    net::{PlayerName, PlayerWorld, ReliableChannel},
    social::env_on,
    trade::{Offer, TRADE_FREEZE_S, TRADE_MAX_STACKS, TradePhase, TradeRequest, TradeSync},
};

use crate::{
    ClientInfo, ServerPlayer,
    economy::{Reason, Switches},
    inventory::Inventory,
    persist::Persisted,
    store::{AuditEntry, Store, now, trade::{TradeCommit, TradeSide}},
};

/// `trade.*` properties (docs/properties/trade.md).
pub mod tuning {
    shared::tunables! {
        prefix = "trade";
        /// How close two players stand to open and keep a trade.
        #[prop(unit = "m", min = 1.0, max = 50.0)]
        pub static RANGE_M: f32 = shared::trade::TRADE_RANGE_M;
        /// Moving this far from where the trade opened cancels it.
        #[prop(unit = "m", min = 0.5, max = 50.0)]
        pub static MOVE_CANCEL_M: f32 = 2.0;
        /// An unanswered invitation lapses after this long.
        #[prop(unit = "s", min = 5.0, max = 600.0)]
        pub static INVITE_TIMEOUT_S: f32 = 30.0;
        /// Trade-window requests one player may send per second (more are refused and counted).
        #[prop(min = 1.0, max = 100.0)]
        pub static REQUESTS_PER_S: u32 = 10;
    }
}
pub use tuning::*;

/// Requests read per link per frame (a flood's rest is dropped).
const MAX_REQUESTS_PER_FRAME: usize = 8;

/// `OPENHL_TRADE=0`: no trade window.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_TRADE"))
}

/// Items that never change hands by trade or Owl Post (§6.1): HL's quest items (`MissionItem*`),
/// curriculum items, systemic items (the House Token), plus Floo Powder (`economy::untradeable`,
/// owner decision §11.1 #10). Loaded from HL's `ItemDefinition` (read-only).
#[derive(Resource, Clone, Debug, Default)]
pub struct Untradeable(pub HashSet<String>);

/// HL `ItemType`s that stay with their character.
const BOUND_TYPES: [&str; 5] = ["MissionItem", "MissionItemSpawn", "MissionContainerSpawn", "Curriculum", "SystemicItem"];

impl Untradeable {
    pub fn load(db: &std::path::Path) -> Self {
        let mut set: HashSet<String> = ["HouseToken".to_owned()].into();
        if let Ok(conn) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
            let sql = format!("SELECT ItemID FROM ItemDefinition WHERE ItemType IN ({})", BOUND_TYPES.iter().map(|t| format!("'{t}'")).collect::<Vec<_>>().join(","));
            if let Ok(mut st) = conn.prepare(&sql)
                && let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0))
            {
                set.extend(rows.flatten());
            }
        }
        Untradeable(set)
    }

    /// May `item` change hands?
    pub fn allows(&self, item: &str, sw: Switches) -> bool {
        !crate::economy::untradeable(item, sw) && !self.0.contains(item)
    }
}

/// Checks an offer against the carried inventory: well-formed, carried, tradeable, affordable.
/// rc76 (launch audit A8): a character with fewer than `owlpost.gold_min_playtime_h` hours played can't offer
/// galleons in the trade window either (an alt's gold to a main; `OPENHL_TRADE_GOLD_GATE=0`: no gate, rc75).
/// rc77: the refusal says when galleons unlock (rc76: "new students can't trade galleons yet").
pub fn gold_gate(gold: u32, playtime_h: f32) -> Result<(), String> {
    let need = crate::owlpost::GOLD_MIN_PLAYTIME_H.get();
    if gold > 0 && playtime_h < need && shared::social::env_on("OPENHL_TRADE_GOLD_GATE") {
        return Err(format!("galleons can be traded after {need} hours of play ({:.1} h so far); goods can be traded now", playtime_h.max(0.0)));
    }
    Ok(())
}

pub fn check_offer(inv: &Inventory, offer: &Offer, max_stacks: usize, ok: impl Fn(&str) -> bool) -> Result<(), &'static str> {
    if offer.malformed(max_stacks) {
        return Err("that offer is malformed");
    }
    if offer.gold > inv.money {
        return Err("not enough galleons");
    }
    for s in &offer.items {
        if !ok(&s.id) {
            return Err(if s.id == shared::inventory::FLOO_POWDER_ID { "Floo Powder can't be traded" } else { "that can't be traded" });
        }
        if inv.qty(&s.id) < s.qty {
            return Err("you don't carry that");
        }
    }
    Ok(())
}

/// Moves both offers between two inventories, or nothing (both are checked first). Galleons
/// go through the ledger (`Reason::Trade`).
pub fn settle(a: &mut Inventory, b: &mut Inventory, oa: &Offer, ob: &Offer, ok: impl Fn(&str) -> bool) -> Result<(), &'static str> {
    check_offer(a, oa, TRADE_MAX_STACKS, &ok)?;
    check_offer(b, ob, TRADE_MAX_STACKS, &ok)?;
    give(a, b, oa);
    give(b, a, ob);
    Ok(())
}

/// Moves one (checked) offer from `from` to `to`.
fn give(from: &mut Inventory, to: &mut Inventory, o: &Offer) {
    for s in &o.items {
        let n = from.take(&s.id, s.qty);
        to.add(&s.id, n);
    }
    if o.gold > 0 && crate::economy::debit(from, o.gold, Reason::Trade) {
        crate::economy::credit(to, o.gold, Reason::Trade);
    }
}

/// The refusal of a Confirm pressed `left` seconds before the freeze ends.
pub fn settle_text(left: f32) -> String {
    format!("confirm in {:.0} s: the offers stay frozen for {:.0} s after both accept, so both can check them", left.ceil().max(1.0), TRADE_FREEZE_S)
}

/// One open trade.
#[derive(Clone, Debug)]
pub struct Session {
    pub id: i64,
    pub players: [Entity; 2],
    pub names: [String; 2],
    pub offers: [Offer; 2],
    pub accepted: [bool; 2],
    pub confirmed: [bool; 2],
    /// When both accepted (game seconds).
    pub locked_at: Option<f32>,
    /// Feet where the trade opened.
    pub anchor: [Vec3; 2],
    /// Tick the trade opened (a hit after it cancels).
    pub opened_tick: u32,
}

impl Session {
    pub fn side(&self, e: Entity) -> Option<usize> {
        self.players.iter().position(|p| *p == e)
    }

    /// Replaces one side's offer; resets both accepts. Refused while frozen.
    pub fn set_offer(&mut self, side: usize, offer: Offer) -> Result<(), &'static str> {
        if self.locked_at.is_some() {
            return Err("the offers are locked");
        }
        self.offers[side] = offer;
        self.accepted = [false; 2];
        self.confirmed = [false; 2];
        Ok(())
    }

    /// One side accepts; both: the offers freeze.
    pub fn accept(&mut self, side: usize, t: f32) -> Result<(), &'static str> {
        if self.offers.iter().all(Offer::is_empty) {
            return Err("nothing offered yet");
        }
        self.accepted[side] = true;
        if self.accepted == [true; 2] && self.locked_at.is_none() {
            self.locked_at = Some(t);
        }
        Ok(())
    }

    /// Seconds before *Confirm* is allowed (0 when it is; the freeze when not locked).
    pub fn freeze_left(&self, t: f32) -> f32 {
        self.locked_at.map_or(TRADE_FREEZE_S, |at| (TRADE_FREEZE_S - (t - at)).max(0.0))
    }

    /// One side confirms; `Ok(true)` when both have (commit now). Anti-scam: Confirm opens only after the
    /// offers have stood frozen for `TRADE_FREEZE_S`, so both sides see the final offers before either can
    /// commit to them; the refusal says how long is left.
    pub fn confirm(&mut self, side: usize, t: f32) -> Result<bool, String> {
        if self.locked_at.is_none() {
            return Err("both must accept first".into());
        }
        let left = self.freeze_left(t);
        if left > 0.0 {
            return Err(settle_text(left));
        }
        self.confirmed[side] = true;
        Ok(self.confirmed == [true; 2])
    }

    /// What `side` sees.
    pub fn sync(&self, side: usize, t: f32, phase: TradePhase, reason: &str) -> TradeSync {
        let o = 1 - side;
        TradeSync {
            phase,
            partner: self.names[o].clone(),
            mine: self.offers[side].clone(),
            theirs: self.offers[o].clone(),
            accepted: (self.accepted[side], self.accepted[o]),
            confirmed: (self.confirmed[side], self.confirmed[o]),
            freeze_ms: if self.locked_at.is_some() { (self.freeze_left(t) * 1000.0).round() as u32 } else { 0 },
            reason: reason.to_owned(),
        }
    }

    pub fn phase(&self) -> TradePhase {
        if self.locked_at.is_some() { TradePhase::Locked } else { TradePhase::Open }
    }
}

/// An invitation waiting for an answer.
#[derive(Clone, Debug)]
struct Invite {
    to: Entity,
    at: f32,
}

/// Every open trade and invitation (in memory; a restart closes them, nothing has moved).
#[derive(Resource, Default)]
pub struct Trades {
    sessions: HashMap<i64, Session>,
    by_player: HashMap<Entity, i64>,
    invites: HashMap<Entity, Invite>,
    counter: u32,
    /// Requests per player in the current second: (second, count).
    rate: HashMap<Entity, (u32, u32)>,
    /// Committed trades this run (`/trade` console).
    pub committed: u64,
}

impl Trades {
    /// A trade id unique across restarts (Unix seconds × 2^20 + a counter).
    pub fn mint(&mut self) -> i64 {
        self.counter = self.counter.wrapping_add(1);
        // Shared store phase 3: unique across realms too (`store::mint_id`).
        crate::store::mint_id(self.counter)
    }

    fn open(&mut self, s: Session) {
        for p in s.players {
            self.by_player.insert(p, s.id);
            self.invites.remove(&p);
        }
        self.sessions.insert(s.id, s);
    }

    fn close(&mut self, id: i64) -> Option<Session> {
        let s = self.sessions.remove(&id)?;
        for p in s.players {
            self.by_player.remove(&p);
        }
        Some(s)
    }

    /// Over the per-second request limit?
    fn over_rate(&mut self, e: Entity, t: f32) -> bool {
        let sec = t as u32;
        let r = self.rate.entry(e).or_insert((sec, 0));
        if r.0 != sec {
            *r = (sec, 0);
        }
        r.1 += 1;
        r.1 > REQUESTS_PER_S.get().max(1)
    }
}

/// Why `e` can't trade right now (combat / KO), as Floo travel's rule (`floo.combat_lock_s`).
fn busy(combat: Option<&CombatState>, tick: u32) -> Option<&'static str> {
    let st = combat?;
    if st.knocked_out(tick) {
        return Some("not while knocked out");
    }
    if st.last_hit != 0 && tick.saturating_sub(st.last_hit) < shared::combat::ticks(crate::floo::FLOO_COMBAT_LOCK_S.get()) {
        return Some("not during combat");
    }
    None
}

/// A player's body as the trade window reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct Body {
    entity: Entity,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    combat: Option<&'static CombatState>,
    persisted: Option<&'static mut Persisted>,
    name: Option<&'static PlayerName>,
    sp: &'static ServerPlayer,
}

/// Outgoing messages gathered while the links are borrowed.
#[derive(Default)]
struct Outbox {
    trade: Vec<(Entity, TradeSync)>,
    inv: Vec<(Entity, InventorySync)>,
}

impl Outbox {
    fn refuse(&mut self, link: Entity, reason: &str, current: Option<TradeSync>) {
        let mut s = current.unwrap_or_default();
        s.reason = reason.to_owned();
        self.trade.push((link, s));
    }
}

fn feet_of(p: &Position) -> Vec3 {
    p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT
}

type Senders<'w, 's> = Query<'w, 's, (&'static mut MessageSender<TradeSync>, &'static mut MessageSender<InventorySync>), With<ClientOf>>;

#[allow(clippy::too_many_arguments)]
fn handle_requests(
    time: Res<Time>,
    store: Option<Res<Store>>,
    sw: Option<Res<Switches>>,
    untradeable: Option<Res<Untradeable>>,
    timeline: Option<Res<LocalTimeline>>,
    mut trades: ResMut<Trades>,
    mut links: Query<(Entity, &mut MessageReceiver<TradeRequest>, &ClientInfo), With<ClientOf>>,
    mut senders: Senders,
    mut players: Query<Body>,
) {
    let t = time.elapsed_secs();
    let tick = timeline.map_or(0, |tl| tl.tick().0);
    let sw = Switches::of(sw.as_deref());
    let empty = Untradeable::default();
    let bound = untradeable.as_deref().unwrap_or(&empty);
    let ok = |id: &str| bound.allows(id, sw);
    let mut out = Outbox::default();
    for (link, mut rx, info) in &mut links {
        let reqs: Vec<TradeRequest> = rx.receive().take(MAX_REQUESTS_PER_FRAME).collect();
        let Some(me) = info.player else { continue };
        let who = info.name.clone().unwrap_or_else(|| "?".into());
        for req in reqs {
            if !enabled() {
                out.refuse(link, "trading is closed on this server", None);
                continue;
            }
            if trades.over_rate(me, t) {
                crate::cheats::note(&who, crate::cheats::Check::TradeRate, "");
                continue;
            }
            let need_store = store.is_some();
            // Shared store phase 6a: no money moves while the database is unreachable (a trade can still be cancelled).
            if store.as_deref().is_some_and(|s| s.ledgers_closed()) && !matches!(req, TradeRequest::Cancel) {
                out.refuse(link, crate::store::LEDGERS_CLOSED, None);
                continue;
            }
            match req {
                TradeRequest::Invite(name) => invite(&mut trades, &players.as_readonly(), &mut out, me, link, &who, &name, t, tick, need_store),
                TradeRequest::Respond { accept } => respond(&mut trades, &players.as_readonly(), &mut out, me, link, accept, t, tick, need_store),
                TradeRequest::Cancel => {
                    if let Some(id) = trades.by_player.get(&me).copied() {
                        cancel(&mut trades, &players.as_readonly(), &mut out, id, &format!("{who} cancelled the trade"), t);
                    } else if let Some(inv) = trades.invites.remove(&me) {
                        out.refuse(link, "", None);
                        if let Ok(p) = players.get(inv.to) {
                            out.refuse(p.sp.link, &format!("{who} withdrew the invitation"), None);
                        }
                    }
                }
                TradeRequest::Offer(offer) => {
                    let Some(id) = trades.by_player.get(&me).copied() else {
                        out.refuse(link, "you are not trading", None);
                        continue;
                    };
                    let checked = players.get(me).map_err(|_| "you are not here".to_owned()).and_then(|p| {
                        // rc76 (launch audit A8): galleons need the same playtime as galleons by owl.
                        let hours = p.persisted.map_or(f32::MAX, |x| (x.playtime_s(t) / 3600.0) as f32);
                        gold_gate(offer.gold, hours)?;
                        check_offer(p.inv, &offer, TRADE_MAX_STACKS, ok).map_err(str::to_owned)
                    });
                    let Some(s) = trades.sessions.get_mut(&id) else { continue };
                    let side = s.side(me).unwrap_or(0);
                    if let Err(why) = checked {
                        crate::cheats::note(&who, crate::cheats::Check::TradeInvalid, &why);
                        out.refuse(link, &why, Some(s.sync(side, t, s.phase(), "")));
                        continue;
                    }
                    match s.set_offer(side, offer) {
                        Ok(()) => broadcast(s, &players.as_readonly(), &mut out, t, ""),
                        Err(why) => out.refuse(link, why, Some(s.sync(side, t, s.phase(), ""))),
                    }
                }
                TradeRequest::Accept => {
                    let Some(s) = trades.by_player.get(&me).copied().and_then(|id| trades.sessions.get_mut(&id)) else { continue };
                    let side = s.side(me).unwrap_or(0);
                    match s.accept(side, t) {
                        Ok(()) => broadcast(s, &players.as_readonly(), &mut out, t, ""),
                        Err(why) => out.refuse(link, why, Some(s.sync(side, t, s.phase(), ""))),
                    }
                }
                TradeRequest::Confirm => {
                    let Some(id) = trades.by_player.get(&me).copied() else { continue };
                    let Some(s) = trades.sessions.get_mut(&id) else { continue };
                    let side = s.side(me).unwrap_or(0);
                    match s.confirm(side, t) {
                        Ok(false) => broadcast(s, &players.as_readonly(), &mut out, t, ""),
                        Ok(true) => commit(&mut trades, &mut players, &mut out, id, store.as_deref(), ok, t),
                        Err(why) => out.refuse(link, &why, Some(s.sync(side, t, s.phase(), ""))),
                    }
                }
            }
        }
    }
    flush(out, &mut senders);
}

fn flush(out: Outbox, senders: &mut Senders) {
    for (link, s) in out.trade {
        if let Ok((mut tx, _)) = senders.get_mut(link) {
            tx.send::<ReliableChannel>(s);
        }
    }
    for (link, s) in out.inv {
        if let Ok((_, mut tx)) = senders.get_mut(link) {
            tx.send::<ReliableChannel>(s);
        }
    }
}

/// The read-only body query the helpers take.
type Bodies<'w, 's> = Query<'w, 's, <Body as bevy::ecs::query::QueryData>::ReadOnly>;

fn broadcast(s: &Session, players: &Bodies, out: &mut Outbox, t: f32, reason: &str) {
    for (side, p) in s.players.iter().enumerate() {
        if let Ok(q) = players.get(*p) {
            out.trade.push((q.sp.link, s.sync(side, t, s.phase(), reason)));
        }
    }
}

fn cancel(trades: &mut Trades, players: &Bodies, out: &mut Outbox, id: i64, reason: &str, t: f32) {
    let Some(s) = trades.close(id) else { return };
    info!("trade {id}: {} / {} closed ({reason})", s.names[0], s.names[1]);
    for (side, p) in s.players.iter().enumerate() {
        if let Ok(q) = players.get(*p) {
            out.trade.push((q.sp.link, s.sync(side, t, TradePhase::Closed, reason)));
        }
    }
}

/// Can `e` trade with `other` right now? (`None`: yes.)
fn trade_refusal(players: &Bodies, e: Entity, other: Entity, tick: u32, need_store: bool) -> Option<&'static str> {
    let (Ok(a), Ok(b)) = (players.get(e), players.get(other)) else { return Some("they are not here") };
    if a.world != b.world {
        return Some("they are not here");
    }
    if feet_of(a.pos).distance(feet_of(b.pos)) > RANGE_M.get() {
        return Some("too far away");
    }
    if let Some(why) = busy(a.combat, tick).or(busy(b.combat, tick)) {
        return Some(why);
    }
    let ready = |p: Option<&Persisted>| p.is_some_and(Persisted::ready_for_craft);
    if need_store && !(ready(a.persisted) && ready(b.persisted)) {
        return Some("belongings are still being fetched");
    }
    None
}

fn entity_named(players: &Bodies, name: &str) -> Option<(Entity, String)> {
    let want = name.trim();
    players.iter().find_map(|q| q.name.filter(|n| n.0.eq_ignore_ascii_case(want)).map(|n| (q.entity, n.0.clone())))
}

#[allow(clippy::too_many_arguments)]
fn invite(trades: &mut Trades, players: &Bodies, out: &mut Outbox, me: Entity, link: Entity, who: &str, name: &str, t: f32, tick: u32, need_store: bool) {
    if trades.by_player.contains_key(&me) {
        out.refuse(link, "you are already trading", None);
        return;
    }
    let Some((other, their_name)) = entity_named(players, name) else {
        out.refuse(link, "no one of that name is here", None);
        return;
    };
    if other == me {
        out.refuse(link, "you can't trade with yourself", None);
        return;
    }
    if trades.by_player.contains_key(&other) {
        out.refuse(link, "they are already trading", None);
        return;
    }
    if let Some(why) = trade_refusal(players, me, other, tick, need_store) {
        out.refuse(link, why, None);
        return;
    }
    // They invited us first: that is a yes.
    if trades.invites.get(&other).is_some_and(|i| i.to == me && t - i.at <= INVITE_TIMEOUT_S.get()) {
        start(trades, players, out, other, me, t, tick);
        return;
    }
    trades.invites.insert(me, Invite { to: other, at: t });
    info!("trade: {who} invites {their_name}");
    out.trade.push((link, TradeSync { phase: TradePhase::Inviting, partner: their_name, ..default() }));
    if let Ok(q) = players.get(other) {
        out.trade.push((q.sp.link, TradeSync { phase: TradePhase::Invited, partner: who.to_owned(), ..default() }));
    }
}

#[allow(clippy::too_many_arguments)]
fn respond(trades: &mut Trades, players: &Bodies, out: &mut Outbox, me: Entity, link: Entity, accept: bool, t: f32, tick: u32, need_store: bool) {
    let from = trades.invites.iter().find(|(_, i)| i.to == me && t - i.at <= INVITE_TIMEOUT_S.get()).map(|(f, _)| *f);
    let Some(from) = from else {
        out.refuse(link, "that invitation has lapsed", None);
        return;
    };
    if !accept {
        trades.invites.remove(&from);
        out.refuse(link, "", None);
        if let Ok(q) = players.get(from) {
            out.refuse(q.sp.link, "they declined", None);
        }
        return;
    }
    if trades.by_player.contains_key(&from) || trades.by_player.contains_key(&me) {
        trades.invites.remove(&from);
        out.refuse(link, "they are already trading", None);
        return;
    }
    if let Some(why) = trade_refusal(players, me, from, tick, need_store) {
        out.refuse(link, why, None);
        return;
    }
    start(trades, players, out, from, me, t, tick);
}

fn start(trades: &mut Trades, players: &Bodies, out: &mut Outbox, a: Entity, b: Entity, t: f32, tick: u32) {
    let (Ok(qa), Ok(qb)) = (players.get(a), players.get(b)) else { return };
    let names = [qa.name.map(|n| n.0.clone()).unwrap_or_default(), qb.name.map(|n| n.0.clone()).unwrap_or_default()];
    let s = Session {
        id: trades.mint(),
        players: [a, b],
        names,
        offers: Default::default(),
        accepted: [false; 2],
        confirmed: [false; 2],
        locked_at: None,
        anchor: [feet_of(qa.pos), feet_of(qb.pos)],
        opened_tick: tick,
    };
    info!("trade {}: {} and {} open a trade", s.id, s.names[0], s.names[1]);
    broadcast(&s, players, out, t, "");
    trades.open(s);
}

/// One side's store write, built after [`settle`].
fn side_commit(inv: &Inventory, persisted: Option<&mut Persisted>, pre: Option<(crate::store::InvSnapshot, Vec<AuditEntry>)>, id: i64, other_char: i64, gave: &Offer) -> Option<TradeSide> {
    let p = persisted?;
    let change = crate::persist::take_inventory_change(p, inv, "trade");
    let mut audit: Vec<AuditEntry> = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    let detail = format!("trade {id} with {other_char}");
    if let Some((_, rows)) = &change {
        audit.extend(rows.iter().cloned().map(|mut r| {
            r.detail = detail.clone();
            r
        }));
    }
    let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(inv));
    Some(TradeSide { account: p.account_id, character: p.character_id, inv: snap, audit, gave_gold: gave.gold, gave_items: gave.items.iter().map(|x| (x.id.clone(), x.qty)).collect() })
}

/// Both confirmed: re-check, move, commit in one transaction, tell both.
fn commit(trades: &mut Trades, players: &mut Query<Body>, out: &mut Outbox, id: i64, store: Option<&Store>, ok: impl Fn(&str) -> bool, t: f32) {
    let Some(s) = trades.sessions.get(&id).cloned() else { return };
    let why: Option<&'static str> = match players.get_many_mut(s.players) {
        Err(_) => Some("the trade fell through"),
        Ok([mut a, mut b]) => {
            let ready = |p: &Option<Mut<Persisted>>| p.as_deref().is_some_and(Persisted::ready_for_craft);
            if store.is_some() && !(ready(&a.persisted) && ready(&b.persisted)) {
                Some("belongings are still being fetched")
            } else if let Err(why) = check_offer(&a.inv, &s.offers[0], TRADE_MAX_STACKS, &ok).and(check_offer(&b.inv, &s.offers[1], TRADE_MAX_STACKS, &ok)) {
                Some(why)
            } else {
                // Book whatever changed since each side's last save under its own kinds first.
                let pre_a = a.persisted.as_deref_mut().and_then(|p| crate::persist::take_inventory_change_as(p, &a.inv, None));
                let pre_b = b.persisted.as_deref_mut().and_then(|p| crate::persist::take_inventory_change_as(p, &b.inv, None));
                if let Err(why) = settle(&mut a.inv, &mut b.inv, &s.offers[0], &s.offers[1], &ok) {
                    error!("trade {id}: settle failed after its checks: {why}");
                }
                let chars = [a.persisted.as_deref().map_or(0, |p| p.character_id), b.persisted.as_deref().map_or(0, |p| p.character_id)];
                let sa = side_commit(&a.inv, a.persisted.as_deref_mut(), pre_a, id, chars[1], &s.offers[0]);
                let sb = side_commit(&b.inv, b.persisted.as_deref_mut(), pre_b, id, chars[0], &s.offers[1]);
                if let (Some(store), Some(sa), Some(sb)) = (store, sa, sb) {
                    let c = TradeCommit { id, sides: [sa, sb] };
                    store.exec(move |r| {
                        if let Err(e) = r.commit_trade(&c, now()) {
                            error!("store: trade {} commit failed: {e:#}", c.id);
                        }
                    });
                }
                out.inv.push((a.sp.link, a.inv.sync()));
                out.inv.push((b.sp.link, b.inv.sync()));
                None
            }
        }
    };
    if let Some(why) = why {
        cancel(trades, &players.as_readonly(), out, id, why, t);
        return;
    }
    // §9: galleons for nothing are flagged (not blocked).
    for (i, who) in s.names.iter().enumerate() {
        let (gave, got) = (&s.offers[i], &s.offers[1 - i]);
        if gave.gold >= 50 && gave.items.is_empty() && got.items.is_empty() {
            crate::cheats::note(who, crate::cheats::Check::TradeFlag, &format!("{} g to {} for nothing", gave.gold, s.names[1 - i]));
        }
    }
    trades.close(id);
    trades.committed += 1;
    info!("trade {id}: {} gave {} g + {} stack(s), {} gave {} g + {} stack(s)", s.names[0], s.offers[0].gold, s.offers[0].items.len(), s.names[1], s.offers[1].gold, s.offers[1].items.len());
    let ro = players.as_readonly();
    for (side, p) in s.players.iter().enumerate() {
        if let Ok(q) = ro.get(*p) {
            out.trade.push((q.sp.link, s.sync(side, t, TradePhase::Done, "")));
        }
    }
}

/// Cancels trades whose players moved, left, were hit, or dropped; lapses old invitations.
fn watch_sessions(
    time: Res<Time>,
    timeline: Option<Res<LocalTimeline>>,
    mut trades: ResMut<Trades>,
    mut senders: Senders,
    players: Bodies,
    links: Query<(), With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    let tick = timeline.map_or(0, |tl| tl.tick().0);
    let mut out = Outbox::default();
    let mut closing: Vec<(i64, &'static str)> = vec![];
    for s in trades.sessions.values() {
        let why = (|| {
            let (Ok(a), Ok(b)) = (players.get(s.players[0]), players.get(s.players[1])) else { return Some("the other player left") };
            if links.get(a.sp.link).is_err() || links.get(b.sp.link).is_err() {
                return Some("the other player left");
            }
            if a.world != b.world {
                return Some("the other player left");
            }
            let (fa, fb) = (feet_of(a.pos), feet_of(b.pos));
            if fa.distance(s.anchor[0]) > MOVE_CANCEL_M.get() || fb.distance(s.anchor[1]) > MOVE_CANCEL_M.get() || fa.distance(fb) > RANGE_M.get() {
                return Some("someone walked away");
            }
            for c in [a.combat, b.combat].into_iter().flatten() {
                if c.knocked_out(tick) {
                    return Some("someone was knocked out");
                }
                if c.last_hit != 0 && c.last_hit > s.opened_tick {
                    return Some("combat broke out");
                }
            }
            None
        })();
        if let Some(w) = why {
            closing.push((s.id, w));
        }
    }
    for (id, why) in closing {
        cancel(&mut trades, &players, &mut out, id, why, t);
    }
    let lapsed: Vec<Entity> = trades.invites.iter().filter(|(_, i)| t - i.at > INVITE_TIMEOUT_S.get()).map(|(e, _)| *e).collect();
    for e in lapsed {
        trades.invites.remove(&e);
    }
    trades.rate.retain(|_, (sec, _)| t as u32 <= *sec + 1);
    flush(out, &mut senders);
}

pub struct TradePlugin {
    pub db: Option<std::path::PathBuf>,
}

impl Plugin for TradePlugin {
    fn build(&self, app: &mut App) {
        let bound = self.db.as_deref().map(Untradeable::load).unwrap_or_default();
        info!("trade: {} ({} HL items never change hands)", if enabled() { "on" } else { "off (OPENHL_TRADE=0)" }, bound.0.len());
        app.insert_resource(bound).init_resource::<Trades>().add_systems(Update, (handle_requests, watch_sessions).chain());
    }
}

/// `ItemStack`s of `(id, qty)` pairs (tests and the console).
pub fn stacks(items: &[(&str, u32)]) -> Vec<ItemStack> {
    items.iter().map(|(i, q)| ItemStack { id: (*i).to_owned(), qty: *q }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bag(money: u32, items: &[(&str, u32)]) -> Inventory {
        Inventory { money, items: stacks(items), ..Default::default() }
    }

    /// rc76 (A8): trade gold follows the owl's playtime gate.
    #[test]
    fn trade_gold_needs_playtime() {
        if shared::social::env_on("OPENHL_TRADE_GOLD_GATE") {
            assert_eq!(gold_gate(10, 0.5), Err(format!("galleons can be traded after {} hours of play (0.5 h so far); goods can be traded now", crate::owlpost::GOLD_MIN_PLAYTIME_H.get())));
        }
        assert!(gold_gate(0, 0.5).is_ok(), "goods only: fine");
        assert!(gold_gate(10, crate::owlpost::GOLD_MIN_PLAYTIME_H.get()).is_ok());
    }

    fn offer(items: &[(&str, u32)], gold: u32) -> Offer {
        Offer { items: stacks(items), gold }
    }

    fn session() -> Session {
        Session { id: 1, players: [Entity::from_bits(1 << 32 | 1), Entity::from_bits(1 << 32 | 2)], names: ["Ada".into(), "Bea".into()], offers: Default::default(), accepted: [false; 2], confirmed: [false; 2], locked_at: None, anchor: [Vec3::ZERO; 2], opened_tick: 0 }
    }

    #[test]
    fn settle_moves_both_offers_or_nothing() {
        let any = |_: &str| true;
        let mut a = bag(100, &[("Wiggenweld", 3), ("Spider_Fang", 2)]);
        let mut b = bag(40, &[("Mallowsweet", 5)]);
        settle(&mut a, &mut b, &offer(&[("Wiggenweld", 2)], 10), &offer(&[("Mallowsweet", 5)], 30), any).unwrap();
        assert_eq!((a.money, a.qty("Wiggenweld"), a.qty("Mallowsweet")), (120, 1, 5));
        assert_eq!((b.money, b.qty("Wiggenweld"), b.qty("Mallowsweet")), (20, 2, 0));
        assert_eq!(a.ledger.peek(), vec![("trade".to_string(), 20)], "gold through the ledger (net per reason)");
        // Either side short: nothing moves at all.
        let (a0, b0) = (a.sync(), b.sync());
        assert_eq!(settle(&mut a, &mut b, &offer(&[("Wiggenweld", 1)], 0), &offer(&[], 999), any), Err("not enough galleons"));
        assert_eq!(settle(&mut a, &mut b, &offer(&[("Spider_Fang", 9)], 0), &offer(&[], 1), any), Err("you don't carry that"));
        assert_eq!((a.sync(), b.sync()), (a0, b0));
        // Conservation over a run of trades.
        let total = |a: &Inventory, b: &Inventory| (a.money + b.money, a.qty("Wiggenweld") + b.qty("Wiggenweld"));
        let before = total(&a, &b);
        for k in 0..20u32 {
            let _ = settle(&mut a, &mut b, &offer(&[("Wiggenweld", 1)], k % 3), &offer(&[], k % 5), any);
            let _ = settle(&mut b, &mut a, &offer(&[("Wiggenweld", 1)], k % 2), &offer(&[], 1), any);
        }
        assert_eq!(total(&a, &b), before);
    }

    #[test]
    fn untradeable_items_are_refused() {
        let bound = Untradeable(["KeyOfAdmittance".to_owned(), "HouseToken".to_owned()].into());
        let sw = Switches::ON;
        let ok = |id: &str| bound.allows(id, sw);
        let inv = bag(10, &[(shared::inventory::FLOO_POWDER_ID, 5), ("KeyOfAdmittance", 1), ("Wiggenweld", 1)]);
        assert_eq!(check_offer(&inv, &offer(&[(shared::inventory::FLOO_POWDER_ID, 1)], 0), 8, ok), Err("Floo Powder can't be traded"));
        assert_eq!(check_offer(&inv, &offer(&[("KeyOfAdmittance", 1)], 0), 8, ok), Err("that can't be traded"));
        assert!(check_offer(&inv, &offer(&[("Wiggenweld", 1)], 10), 8, ok).is_ok());
        assert_eq!(check_offer(&inv, &offer(&[("Wiggenweld", 1), ("Wiggenweld", 1)], 0), 8, ok), Err("that offer is malformed"));
        // The Stage A escape lets Floo Powder move again.
        assert!(bound.allows(shared::inventory::FLOO_POWDER_ID, crate::economy::Switches::OFF));
    }

    #[test]
    fn two_step_lock() {
        let mut s = session();
        assert_eq!(s.accept(0, 0.0), Err("nothing offered yet"));
        s.set_offer(0, offer(&[("Wiggenweld", 1)], 0)).unwrap();
        s.accept(0, 1.0).unwrap();
        // A change resets both accepts.
        s.set_offer(1, offer(&[], 5)).unwrap();
        assert_eq!(s.accepted, [false; 2]);
        assert_eq!(s.confirm(0, 2.0), Err("both must accept first".into()));
        s.accept(0, 2.0).unwrap();
        s.accept(1, 2.5).unwrap();
        assert_eq!(s.phase(), TradePhase::Locked);
        assert_eq!(s.set_offer(1, offer(&[], 6)), Err("the offers are locked"));
        // Anti-scam freeze: a Confirm 1.5 s after the lock is refused, and the refusal says how long is left.
        assert_eq!(s.confirm(0, 4.0), Err("confirm in 2 s: the offers stay frozen for 3 s after both accept, so both can check them".into()));
        assert!((s.freeze_left(4.0) - 1.5).abs() < 1e-4);
        assert_eq!(settle_text(0.01), "confirm in 1 s: the offers stay frozen for 3 s after both accept, so both can check them", "never \"in 0 s\"");
        assert_eq!(s.confirmed, [false; 2], "a refused Confirm doesn't count");
        assert_eq!(s.confirm(0, 5.6), Ok(false));
        assert_eq!(s.confirm(1, 5.7), Ok(true));
        let v = s.sync(1, 5.7, TradePhase::Done, "");
        assert_eq!((v.partner.as_str(), v.mine.gold, v.theirs.items.len(), v.confirmed), ("Ada", 5, 1, (true, true)));
    }

    #[test]
    fn ids_are_unique_and_rates_limit() {
        let mut t = Trades::default();
        let ids: HashSet<i64> = (0..1000).map(|_| t.mint()).collect();
        assert_eq!(ids.len(), 1000);
        let e = Entity::from_bits(1 << 32 | 9);
        let over = (0..REQUESTS_PER_S.get() + 3).filter(|_| t.over_rate(e, 10.2)).count();
        assert_eq!(over, 3);
        assert!(!t.over_rate(e, 11.0), "a new second");
    }

    /// The plugin's systems initialise and run together in a World (B0001).
    #[test]
    fn trade_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(TradePlugin { db: None });
        app.update();
        app.update();
        assert_eq!(app.world().resource::<Trades>().committed, 0);
    }
}
