//! Economy Stage G (docs/design/economy.md §6.4, §1.4): **Market Day stalls**, "the Exchange with a
//! face". A student with a Market stall licence keeps a stall in Hogsmeade's Plaza (HL's
//! `HM_ThePlaza` volume) on Market Day and sells a fixed list at fixed prices to anyone who walks up.
//!
//! - **Licence**: [`STALL_LICENCE`] galleons once per character, Year [`STALL_MIN_YEAR`]+ (ledger
//!   `licence`, a sink; the school record keeps it as the title [`LICENCE_TITLE`], written in the same
//!   transaction as the payment).
//! - **Pitch**: inside the Plaza, at least [`STALL_SPACING_M`] from another stall; [`STALL_RENT`]
//!   galleons a Market Day (ledger `stall_rent`, a sink; paid once per character and day). The stall
//!   packs away when its keeper walks [`STALL_LEAVE_M`] off the pitch, leaves, or the day ends.
//! - **Goods**: up to [`STALL_LINES`] lines (`/stall sell <item> <qty> <price>`), priced inside the
//!   Exchange's band (0.25 × - 4 × the item's reference); the goods stay in the keeper's bag until sold.
//! - **Buying in person**: HL's vendor screen opened on vendor id `stall:<name>` (client `/stall visit
//!   <name>`; `inventory::handle_vendor_open` / `handle_buy` hand those ids here), or `/stall buy <name>
//!   <item> <qty>`, within [`STALL_REACH_M`] of the stall. Both characters' inventories and paired audit
//!   rows (`stall`, a transfer; the keeper's `stall_tax`, a sink at the Exchange's tax in force: 2.5 % on
//!   Market Day) are one store transaction.
//!
//! Commands (chat lines `/stall ...`, taken from the plugin command path by [`intercept`]): `licence`,
//! `open`, `sell <item> <qty> <price>`, `unlist <item>`, `close`, `list`, `show <name>`,
//! `buy <name> <item> <qty>`. Escape: `OPENHL_MARKET_STALLS=0` (no stalls; `/stall` goes to the plugins).

use std::{collections::HashSet, sync::Mutex};

use avian3d::prelude::Position;
use bevy::{ecs::system::SystemParam, prelude::*};
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    inventory::{InventorySync, TradeResult, VendorCatalog, VendorLine},
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use crate::{
    ClientInfo, ServerPlayer,
    economy::{Reason, Switches},
    inventory::Inventory,
    persist::Persisted,
    school::Student,
    store::{Store, now, school::SchoolOp},
};

pub mod tuning {
    shared::tunables! {
        prefix = "market";
        /// Economy Stage G (docs/design/economy.md §6.4, §1.4): the Market stall licence, once per character (g).
        #[prop(unit = "g", min = 0.0)]
        pub static STALL_LICENCE: u32 = 100;
        /// The lowest school Year that may buy the licence.
        #[prop(min = 1.0, max = 7.0)]
        pub static STALL_MIN_YEAR: u32 = 3;
        /// rc157: on Market Day the licence is sold from this Year (the lower of this and `market.stall_min_year`),
        /// so a Year 1-2 grower who walks to Hogsmeade on the Saturday can sell from a stall.
        #[prop(min = 1.0, max = 7.0)]
        pub static STALL_MIN_YEAR_MARKET_DAY: u32 = 3;
        /// Pitch rent a Market Day (g, a sink).
        #[prop(unit = "g", min = 0.0)]
        pub static STALL_RENT: u32 = 10;
        /// Lines a stall may list.
        #[prop(min = 1.0, max = 32.0)]
        pub static STALL_LINES: u32 = 8;
        /// Two stalls stand at least this far apart (m).
        #[prop(unit = "m", min = 0.0)]
        pub static STALL_SPACING_M: f32 = 3.0;
        /// A buyer stands within this of the stall (m).
        #[prop(unit = "m", min = 1.0)]
        pub static STALL_REACH_M: f32 = 6.0;
        /// The stall packs away when its keeper is this far from the pitch (m).
        #[prop(unit = "m", min = 1.0)]
        pub static STALL_LEAVE_M: f32 = 4.0;
        /// HL's `Locations` volume the stalls stand in.
        #[prop()]
        pub static STALL_PITCH: String = "HM_ThePlaza".to_owned();
        /// rc159: the goblins' least cut of a stall sale (to a player or the crowd) worth 2 g or more (g; never more than
        /// half the sale), as `exchange.tax_min` is the Exchange's. 0: the per-mille tax alone (before).
        #[prop(unit = "g", min = 0.0, max = 100.0)]
        pub static STALL_TAX_MIN: u32 = 0;
    }
}
pub use tuning::*;

/// The school title that records a character's licence.
pub const LICENCE_TITLE: &str = "Market Stall Licence";
/// Vendor ids of stalls: `stall:<keeper's name>`.
pub const VENDOR_PREFIX: &str = "stall:";

/// `OPENHL_MARKET_STALLS=0`: no stalls.
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_MARKET_STALLS"))
}

/// One listed line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub item: String,
    pub qty: u32,
    pub price: u32,
}

/// An open stall.
#[derive(Clone, Debug)]
pub struct Stall {
    pub keeper: Entity,
    pub name: String,
    pub account: i64,
    pub character: i64,
    pub at: Vec3,
    pub day: i64,
    pub lines: Vec<Line>,
}

impl Stall {
    pub fn vendor_id(&self) -> String {
        format!("{VENDOR_PREFIX}{}", self.name)
    }
}

/// The open stalls, the rents paid, and the day's takings (for `/worldevent` and the sim).
#[derive(Resource, Default)]
pub struct Stalls {
    pub open: Vec<Stall>,
    /// (UTC day, character) whose rent is paid.
    pub rent_paid: HashSet<(i64, i64)>,
    pub rent_total: u64,
    pub sales: u64,
    pub sold_gold: u64,
    pub tax_total: u64,
    /// rc159: (UTC day, galleons of stall licences and rents paid that day in this realm), for the crowd's purse
    /// (`crowd::fee_part`).
    pub fees: (i64, u32),
}

impl Stalls {
    fn by_name(&self, name: &str) -> Option<usize> {
        self.open.iter().position(|s| s.name.eq_ignore_ascii_case(name))
    }
    fn by_keeper(&self, e: Entity) -> Option<usize> {
        self.open.iter().position(|s| s.keeper == e)
    }
    /// rc159: counts `gold` of licence or rent paid at `unix` toward that UTC day's fees.
    pub fn add_fee(&mut self, unix: i64, gold: u32) {
        let day = unix.div_euclid(86_400);
        if self.fees.0 != day {
            self.fees = (day, 0);
        }
        self.fees.1 = self.fees.1.saturating_add(gold);
    }
    /// rc159: the stall licences and rents paid on UTC `day` (0 for any other day).
    pub fn fees_on(&self, day: i64) -> u32 {
        if self.fees.0 == day { self.fees.1 } else { 0 }
    }
}

/// rc159: the goblins' cut of a stall sale worth `gold` at `tax_pm` (‰), at least [`STALL_TAX_MIN`] (never more than
/// half the sale).
pub fn stall_tax(gold: u32, tax_pm: u32) -> u32 {
    crate::economy::exchange::sale_tax(gold, tax_pm, STALL_TAX_MIN.get())
}

// ---------------------------------------------------------------------------
// The rules (pure; the system and the sim use them)
// ---------------------------------------------------------------------------

/// May this character buy the licence (on a day that is not Market Day)?
pub fn licence_check(year: u8, has: bool, money: u32) -> Result<(), String> {
    licence_check_on(year, has, money, false)
}

/// rc157: the lowest Year the licence is sold to today: `min_year` ([`STALL_MIN_YEAR`]), or on Market Day the lower
/// of it and `md_year` ([`STALL_MIN_YEAR_MARKET_DAY`]).
pub fn licence_year(market_day: bool, min_year: u32, md_year: u32) -> u32 {
    if market_day { min_year.min(md_year) } else { min_year }
}

/// [`licence_check`] on Market Day or not (rc157).
pub fn licence_check_on(year: u8, has: bool, money: u32, market_day: bool) -> Result<(), String> {
    licence_rule(year, has, money, market_day, STALL_MIN_YEAR.get(), STALL_MIN_YEAR_MARKET_DAY.get())
}

/// [`licence_check_on`] with the Years given.
pub fn licence_rule(year: u8, has: bool, money: u32, market_day: bool, min_year: u32, md_year: u32) -> Result<(), String> {
    if has {
        return Err("you already hold a Market stall licence".into());
    }
    if (year as u32) < licence_year(market_day, min_year, md_year) {
        let y = licence_year(true, min_year, md_year);
        return Err(if y < min_year && (year as u32) >= y {
            format!("the traders license students from Year {y} only on Market Day")
        } else {
            format!("the traders only license students from Year {min_year}")
        });
    }
    if money < STALL_LICENCE.get() {
        return Err(format!("the licence costs {} Galleons", STALL_LICENCE.get()));
    }
    Ok(())
}

/// Pays for the licence (ledger `licence`).
pub fn buy_licence(inv: &mut Inventory) -> bool {
    crate::economy::debit(inv, STALL_LICENCE.get(), Reason::Kind("licence"))
}

/// Pays the day's pitch rent (ledger `stall_rent`).
pub fn pay_rent(inv: &mut Inventory) -> bool {
    crate::economy::debit(inv, STALL_RENT.get(), Reason::Kind("stall_rent"))
}

/// Is `feet` a free pitch: inside the Plaza volume (`plaza`: contains), clear of the other stalls?
pub fn pitch_check(feet: Vec3, in_plaza: bool, others: &[Vec3]) -> Result<(), &'static str> {
    if !in_plaza {
        return Err("stalls stand in the Plaza in Hogsmeade");
    }
    if others.iter().any(|o| o.distance(feet) < STALL_SPACING_M.get()) {
        return Err("another stall stands here");
    }
    Ok(())
}

/// Lists (or re-prices) `item` on `lines`: the band, the line count.
pub fn list(lines: &mut Vec<Line>, item: &str, qty: u32, price: u32, band: (u32, u32)) -> Result<(), String> {
    if qty == 0 {
        return Err("list at least one".into());
    }
    if price < band.0 || price > band.1 {
        return Err(format!("the traders' guild won't let that go for {price} g (between {} and {} g)", band.0, band.1));
    }
    if let Some(l) = lines.iter_mut().find(|l| l.item == item) {
        l.qty = qty;
        l.price = price;
        return Ok(());
    }
    if lines.len() >= STALL_LINES.get() as usize {
        return Err(format!("a stall holds {} lines", STALL_LINES.get()));
    }
    lines.push(Line { item: item.to_owned(), qty, price });
    Ok(())
}

/// One sale: `qty` of the line from `seller` to `buyer` at the line's price, the goblins' `tax_pm`
/// (‰) on the seller. Returns (galleons paid, tax).
pub fn sell(seller: &mut Inventory, buyer: &mut Inventory, line: &mut Line, qty: u32, tax_pm: u32) -> Result<(u32, u32), String> {
    let have = seller.qty(&line.item).min(line.qty);
    if qty == 0 || qty > have {
        return Err(format!("the stall has {have} of those"));
    }
    let gold = qty.checked_mul(line.price).ok_or("too many")?;
    if buyer.money < gold {
        return Err(format!("that comes to {gold} Galleons"));
    }
    let tax = stall_tax(gold, tax_pm);
    if !crate::economy::debit(buyer, gold, Reason::Kind("stall")) {
        return Err(format!("that comes to {gold} Galleons"));
    }
    seller.take(&line.item, qty);
    buyer.add(&line.item, qty);
    crate::economy::credit(seller, gold, Reason::Kind("stall"));
    crate::economy::debit_upto(seller, tax, Reason::Kind("stall_tax"));
    line.qty -= qty;
    Ok((gold, tax))
}

/// The catalog a buyer sees: each line, its stock what the keeper still carries.
pub fn catalog(s: &Stall, keeper: &Inventory) -> Vec<VendorLine> {
    s.lines.iter().map(|l| VendorLine { item_id: l.item.clone(), price: l.price, stock: keeper.qty(&l.item).min(l.qty) }).filter(|l| l.stock > 0).collect()
}

// ---------------------------------------------------------------------------
// Requests (from chat lines and HL's vendor screen)
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Req {
    /// A `/stall ...` line from a client link.
    Line { link: Entity, line: String },
    /// HL's vendor screen opened on a stall.
    Open { player: Entity, vendor: String },
    /// HL's vendor screen buy at a stall.
    Buy { player: Entity, vendor: String, item: String, qty: u32 },
}

static QUEUE: Mutex<Vec<Req>> = Mutex::new(Vec::new());

fn push(r: Req) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(r);
}

/// A player's chat command line: `/stall ...` is taken here (`plugins::dispatch`); `true` = taken.
pub fn intercept(link: Entity, line: &str) -> bool {
    let w = line.trim().trim_start_matches('/');
    if !enabled() || !(w == "stall" || w.starts_with("stall ")) {
        return false;
    }
    push(Req::Line { link, line: w.to_owned() });
    true
}

/// `inventory::handle_vendor_open`: a stall's vendor id is answered here; `true` = taken.
pub fn claim_open(player: Entity, vendor: &str) -> bool {
    if !vendor.starts_with(VENDOR_PREFIX) {
        return false;
    }
    push(Req::Open { player, vendor: vendor.to_owned() });
    true
}

/// `inventory::handle_buy`: a buy at a stall is handled here; `true` = taken.
pub fn claim_buy(player: Entity, vendor: &str, item: &str, qty: u32) -> bool {
    if !vendor.starts_with(VENDOR_PREFIX) {
        return false;
    }
    push(Req::Buy { player, vendor: vendor.to_owned(), item: item.to_owned(), qty });
    true
}

/// The world a request reads.
#[derive(SystemParam)]
pub struct StallWorld<'w> {
    store: Option<Res<'w, Store>>,
    school: Option<Res<'w, crate::school::SchoolData>>,
    barred: Option<Res<'w, crate::school::hogsmeade::HogsmeadeBarred>>,
    items: Option<Res<'w, crate::inventory::ItemCatalog>>,
    market: Option<Res<'w, crate::economy::exchange::Market>>,
    events: Option<Res<'w, crate::quests::happenings::MarketEvents>>,
    untradeable: Option<Res<'w, crate::trade::Untradeable>>,
    sw: Option<Res<'w, Switches>>,
}

/// A player as a stall request reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct StallBody {
    entity: Entity,
    name: &'static PlayerName,
    sp: &'static ServerPlayer,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    persisted: Option<&'static mut Persisted>,
    student: Option<&'static mut Student>,
}

type Links<'w, 's> = Query<'w, 's, (&'static mut MessageSender<QuestNotice>, &'static mut MessageSender<VendorCatalog>, &'static mut MessageSender<TradeResult>, &'static mut MessageSender<InventorySync>), With<ClientOf>>;

fn tell(links: &mut Links, link: Entity, text: impl Into<String>) {
    if let Ok((mut tx, ..)) = links.get_mut(link) {
        tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Market stall"), text: Txt::en(text.into()), have: 0, need: 0, quest: None });
    }
}

fn sync_inv(links: &mut Links, link: Entity, inv: &Inventory) {
    if let Ok((_, _, _, mut tx)) = links.get_mut(link) {
        tx.send::<ReliableChannel>(inv.sync());
    }
}

/// Writes one character's changed inventory (its own earlier changes first, then `kind`'s rows).
fn commit_one(store: Option<&Store>, p: &mut Persisted, inv: &Inventory, pre: Option<(crate::store::InvSnapshot, Vec<crate::store::AuditEntry>)>, kind: &'static str, detail: &str) -> Option<crate::store::nodes::InvCommit> {
    let change = crate::persist::take_inventory_change(p, inv, kind);
    let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    if let Some((_, rows)) = &change {
        audit.extend(rows.iter().cloned().map(|mut r| {
            r.detail = detail.to_owned();
            r
        }));
    }
    let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0))?;
    let side = crate::store::nodes::InvCommit { account: p.account_id, character: p.character_id, snap, audit };
    if let Some(s) = store {
        let one = side.clone();
        s.save("stall", move |r| r.commit_inventories(std::slice::from_ref(&one), now()));
    }
    Some(side)
}

/// Handles every queued stall request, then packs away stalls whose keeper left (once a second).
pub fn handle(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut stalls: ResMut<Stalls>,
    w: StallWorld,
    infos: Query<&ClientInfo>,
    mut players: Query<StallBody>,
    mut links: Links,
) {
    let reqs: Vec<Req> = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    let unix = now();
    // Economy integrity: one rent per Market Day (the game Saturday), not per UTC day.
    let today = super::market_day_id(unix);
    let md = super::market_day(unix);
    let feet_of = |pos: &Position, world: Option<&PlayerWorld>| crate::wardrobe::overland_feet(Some(pos), world);
    let plaza = w.school.as_deref().and_then(|s| s.ix.get(STALL_PITCH.get().as_str()).and_then(|&i| s.places.get(i)));
    let tax_pm = crate::economy::exchange::tax_permille(unix, w.events.as_deref().and_then(|e| e.tax_permille()));
    for r in reqs {
        match r {
            Req::Line { link, line } => {
                let Some(me) = infos.get(link).ok().and_then(|i| i.player) else { continue };
                let words: Vec<&str> = line.split_whitespace().skip(1).collect();
                let Ok(mut p) = players.get_mut(me) else { continue };
                let who = p.name.0.clone();
                let link = p.sp.link;
                if !enabled() {
                    tell(&mut links, link, "There are no stalls on this server.");
                    continue;
                }
                match words.first().copied() {
                    Some("licence" | "license") => {
                        let Some(st) = p.student.as_deref_mut().filter(|s| s.loaded && s.ids.is_some()) else {
                            tell(&mut links, link, "Your school record is still being fetched.");
                            continue;
                        };
                        let has = st.titles.iter().any(|t| t == LICENCE_TITLE);
                        if let Err(why) = licence_check_on(st.year, has, p.inv.money, md) {
                            tell(&mut links, link, why);
                            continue;
                        }
                        let Some(pers) = p.persisted.as_deref_mut().filter(|x| x.ready_for_craft()) else {
                            tell(&mut links, link, "Your belongings are still being fetched.");
                            continue;
                        };
                        let pre = crate::persist::take_inventory_change_as(pers, &p.inv, None);
                        if !buy_licence(&mut p.inv) {
                            continue;
                        }
                        let change = crate::persist::take_inventory_change(pers, &p.inv, "licence");
                        let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
                        let snap = change.as_ref().map(|c| c.0.clone()).or_else(|| pre.map(|c| c.0));
                        if let Some((_, rows)) = change {
                            audit.extend(rows.into_iter().map(|mut r| {
                                r.detail = "market stall licence".into();
                                r
                            }));
                        }
                        stalls.add_fee(unix, STALL_LICENCE.get());
                        st.titles.push(LICENCE_TITLE.to_owned());
                        st.dirty = true;
                        let cid = st.ids.map_or(0, |i| i.1);
                        let ops = vec![
                            SchoolOp::Title { id: LICENCE_TITLE.to_owned() },
                            SchoolOp::Ledger { track: "title".into(), delta: 1, source_kind: "licence".into(), source_ref: "market_stall".into(), idem: format!("licence:market_stall:{cid}") },
                        ];
                        crate::school::commit(w.store.as_deref(), st, snap.map(|s| (s, audit)), ops);
                        info!("market: {who} bought a Market stall licence ({} g)", STALL_LICENCE.get());
                        tell(&mut links, link, format!("The traders of Hogsmeade license you to keep a stall on Market Day ({} Galleons).", STALL_LICENCE.get()));
                        sync_inv(&mut links, link, &p.inv);
                    }
                    Some("open") => {
                        if !md {
                            tell(&mut links, link, "Stalls go up on Market Day (Saturday).");
                            continue;
                        }
                        if stalls.by_keeper(me).is_some() {
                            tell(&mut links, link, "Your stall is already up.");
                            continue;
                        }
                        if !p.student.as_deref().is_some_and(|s| s.titles.iter().any(|t| t == LICENCE_TITLE)) {
                            tell(&mut links, link, format!("You need a Market stall licence first (/stall licence, {} Galleons).", STALL_LICENCE.get()));
                            continue;
                        }
                        if let Some(why) = w.barred.as_deref().and_then(|b| b.refusal(me)) {
                            tell(&mut links, link, why);
                            continue;
                        }
                        let Some(feet) = feet_of(p.pos, p.world) else {
                            tell(&mut links, link, "Stalls stand in the Plaza in Hogsmeade.");
                            continue;
                        };
                        let others: Vec<Vec3> = stalls.open.iter().map(|s| s.at).collect();
                        if let Err(why) = pitch_check(feet, plaza.is_some_and(|pl| pl.contains(feet, 0.0)), &others) {
                            tell(&mut links, link, why);
                            continue;
                        }
                        let Some(pers) = p.persisted.as_deref_mut().filter(|x| x.ready_for_craft()) else {
                            tell(&mut links, link, "Your belongings are still being fetched.");
                            continue;
                        };
                        let (account, character) = (pers.account_id, pers.character_id);
                        if !stalls.rent_paid.contains(&(today, character)) {
                            let pre = crate::persist::take_inventory_change_as(pers, &p.inv, None);
                            if !pay_rent(&mut p.inv) {
                                tell(&mut links, link, format!("The pitch costs {} Galleons for the day.", STALL_RENT.get()));
                                continue;
                            }
                            commit_one(w.store.as_deref(), pers, &p.inv, pre, "stall_rent", &format!("stall rent day {today}"));
                            stalls.rent_paid.insert((today, character));
                            stalls.rent_total += STALL_RENT.get() as u64;
                            stalls.add_fee(unix, STALL_RENT.get());
                            if let Some(s) = w.store.as_deref() {
                                let k = format!("{}rent:{today}:{character}", super::WS_PREFIX);
                                s.save("stall rent", move |r| r.set_world_state(&k, Some("paid"), now()));
                            }
                            sync_inv(&mut links, link, &p.inv);
                        }
                        stalls.open.push(Stall { keeper: me, name: who.clone(), account, character, at: feet, day: today, lines: vec![] });
                        info!("market: {who} opened a stall at ({:.1}, {:.1}, {:.1})", feet.x, feet.y, feet.z);
                        tell(&mut links, link, format!("Your stall is up (rent {} Galleons for the day). List goods with /stall sell <item> <qty> <price>.", STALL_RENT.get()));
                    }
                    Some("sell") => {
                        let Some(ix) = stalls.by_keeper(me) else {
                            tell(&mut links, link, "Open your stall first (/stall open).");
                            continue;
                        };
                        let (Some(item), Some(Ok(qty)), Some(Ok(price))) = (words.get(1).copied(), words.get(2).map(|q| q.parse::<u32>()), words.get(3).map(|q| q.parse::<u32>())) else {
                            tell(&mut links, link, "/stall sell <item> <qty> <price>");
                            continue;
                        };
                        let sw = Switches::of(w.sw.as_deref());
                        let known = w.items.as_deref().is_some_and(|c| c.known(item));
                        // Contraband pass: contraband isn't sold in the open (`crate::contraband::smuggler_only`).
                        if !known || w.untradeable.as_deref().is_some_and(|u| !u.allows(item, sw)) || crate::economy::untradeable(item, sw) || crate::contraband::smuggler_only(item) {
                            tell(&mut links, link, "That can't be sold at a stall.");
                            continue;
                        }
                        if p.inv.qty(item) < qty {
                            tell(&mut links, link, format!("You carry {} of those.", p.inv.qty(item)));
                            continue;
                        }
                        let base = w.items.as_deref().map_or(1, |c| c.buy_price(item));
                        let reference = w.market.as_deref().map_or(base, |m| m.reference(item, base, unix));
                        match list(&mut stalls.open[ix].lines, item, qty, price, crate::economy::exchange::band(reference)) {
                            Ok(()) => tell(&mut links, link, format!("Listed {qty} {} at {price} Galleons each.", crate::quests::model::item_label(item))),
                            Err(why) => tell(&mut links, link, why),
                        }
                    }
                    Some("unlist") => {
                        if let (Some(ix), Some(item)) = (stalls.by_keeper(me), words.get(1)) {
                            stalls.open[ix].lines.retain(|l| l.item != *item);
                            tell(&mut links, link, "Taken off the stall.");
                        }
                    }
                    Some("close") => {
                        if let Some(ix) = stalls.by_keeper(me) {
                            stalls.open.remove(ix);
                            tell(&mut links, link, "You pack your stall away.");
                        }
                    }
                    Some("list") | Some("show") | Some("visit") => {
                        let name = words.get(1).copied().unwrap_or(who.as_str());
                        let text = match stalls.by_name(name) {
                            Some(ix) => {
                                let s = &stalls.open[ix];
                                let lines: Vec<String> = s.lines.iter().map(|l| format!("{} x{} at {} g", crate::quests::model::item_label(&l.item), l.qty, l.price)).collect();
                                format!("{}'s stall: {}", s.name, if lines.is_empty() { "nothing listed yet".to_owned() } else { lines.join(", ") })
                            }
                            None if stalls.open.is_empty() => "No stalls are up.".to_owned(),
                            None => format!("Stalls up: {}", stalls.open.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")),
                        };
                        tell(&mut links, link, text);
                    }
                    Some("buy") => {
                        let (Some(name), Some(item), Some(Ok(qty))) = (words.get(1), words.get(2), words.get(3).map(|q| q.parse::<u32>())) else {
                            tell(&mut links, link, "/stall buy <name> <item> <qty>");
                            continue;
                        };
                        let reply = buy(&mut stalls, &w, &mut players, me, name, item, qty, md, today, tax_pm, &mut links);
                        if let Err(why) = reply {
                            tell(&mut links, link, why);
                        }
                    }
                    _ => tell(&mut links, link, "/stall licence | open | sell <item> <qty> <price> | unlist <item> | close | list | show <name> | buy <name> <item> <qty> (and /stall visit <name> to browse)"),
                }
            }
            Req::Open { player, vendor } => {
                let Ok(p) = players.get(player) else { continue };
                let link = p.sp.link;
                let name = vendor.trim_start_matches(VENDOR_PREFIX);
                let reply = match stalls.by_name(name) {
                    _ if !enabled() => Err("there are no stalls on this server".to_owned()),
                    None => Err("that stall isn't up".to_owned()),
                    Some(ix) => {
                        let s = &stalls.open[ix];
                        match (feet_of(p.pos, p.world), players.get(s.keeper)) {
                            (Some(f), Ok(k)) if f.distance(s.at) <= STALL_REACH_M.get() => Ok(catalog(s, k.inv)),
                            (_, Err(_)) => Err("that stall isn't up".to_owned()),
                            _ => Err("too far away".to_owned()),
                        }
                    }
                };
                if let Ok((_, mut tx, ..)) = links.get_mut(link) {
                    tx.send::<ReliableChannel>(match reply {
                        Ok(lines) => VendorCatalog { vendor_id: vendor, lines, ok: true, reason: String::new() },
                        Err(why) => VendorCatalog { vendor_id: vendor, lines: vec![], ok: false, reason: why },
                    });
                }
            }
            Req::Buy { player, vendor, item, qty } => {
                let name = vendor.trim_start_matches(VENDOR_PREFIX).to_owned();
                let reply = buy(&mut stalls, &w, &mut players, player, &name, &item, qty, md, today, tax_pm, &mut links);
                let Ok(p) = players.get(player) else { continue };
                if let Ok((_, mut cat, mut tx, _)) = links.get_mut(p.sp.link) {
                    tx.send::<ReliableChannel>(TradeResult { ok: reply.is_ok(), reason: reply.clone().err().unwrap_or_default() });
                    // The stall's stock as it stands now.
                    if let Some(ix) = stalls.by_name(&name)
                        && let Ok(k) = players.get(stalls.open[ix].keeper)
                    {
                        cat.send::<ReliableChannel>(VendorCatalog { vendor_id: vendor.clone(), lines: catalog(&stalls.open[ix], k.inv), ok: true, reason: String::new() });
                    }
                }
            }
        }
    }
    // Pack away stalls whose keeper left the pitch, the game, or the day.
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 1.0;
    let mut gone = vec![];
    for (i, s) in stalls.open.iter().enumerate() {
        let why = match players.get(s.keeper) {
            Err(_) => Some("its keeper left"),
            Ok(_) if !md || s.day != today => Some("Market Day is over"),
            Ok(k) if feet_of(k.pos, k.world).is_none_or(|f| f.distance(s.at) > STALL_LEAVE_M.get()) => Some("you walked away from it"),
            _ => None,
        };
        if let Some(why) = why {
            gone.push((i, why));
        }
    }
    for (i, why) in gone.into_iter().rev() {
        let s = stalls.open.remove(i);
        info!("market: {}'s stall packed away ({why})", s.name);
        if let Ok(k) = players.get(s.keeper) {
            tell(&mut links, k.sp.link, format!("Your stall is packed away: {why}."));
        }
    }
}

/// A buy at a stall: the checks, the sale, both inventories in one transaction.
fn buy(stalls: &mut Stalls, w: &StallWorld, players: &mut Query<StallBody>, buyer: Entity, name: &str, item: &str, qty: u32, md: bool, today: i64, tax_pm: u32, links: &mut Links) -> Result<(), String> {
    if !enabled() {
        return Err("there are no stalls on this server".into());
    }
    let ix = stalls.by_name(name).ok_or("that stall isn't up")?;
    let s = stalls.open[ix].clone();
    if !md || s.day != today {
        return Err("Market Day is over".into());
    }
    if s.keeper == buyer {
        return Err("that's your own stall".into());
    }
    if let Some(why) = w.barred.as_deref().and_then(|b| b.refusal(buyer)) {
        return Err(why);
    }
    let li = s.lines.iter().position(|l| l.item == item).ok_or("that isn't on the stall")?;
    let Ok([mut b, mut k]) = players.get_many_mut([buyer, s.keeper]) else { return Err("that stall isn't up".into()) };
    let near = crate::wardrobe::overland_feet(Some(b.pos), b.world).is_some_and(|f| f.distance(s.at) <= STALL_REACH_M.get());
    if !near {
        return Err("too far away".into());
    }
    let (Some(bp), Some(kp)) = (b.persisted.as_deref_mut(), k.persisted.as_deref_mut()) else { return Err("not now".into()) };
    if !bp.ready_for_craft() || !kp.ready_for_craft() {
        return Err("belongings are still being fetched".into());
    }
    if bp.account_id == s.account || kp.character_id != s.character {
        return Err("you can't buy from your own account's stall".into());
    }
    let (bpre, kpre) = (crate::persist::take_inventory_change_as(bp, &b.inv, None), crate::persist::take_inventory_change_as(kp, &k.inv, None));
    let mut line = stalls.open[ix].lines[li].clone();
    let (gold, tax) = sell(&mut k.inv, &mut b.inv, &mut line, qty, tax_pm)?;
    stalls.open[ix].lines[li] = line;
    stalls.open[ix].lines.retain(|l| l.qty > 0);
    let detail = format!("stall {} -> {}", s.character, bp.character_id);
    let mut sides = vec![];
    for (p, inv, pre) in [(bp, &b.inv, bpre), (kp, &k.inv, kpre)] {
        let change = crate::persist::take_inventory_change(p, inv, "stall");
        let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
        if let Some((_, rows)) = &change {
            audit.extend(rows.iter().cloned().map(|mut r| {
                r.detail = detail.clone();
                r
            }));
        }
        if let Some(snap) = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)) {
            sides.push(crate::store::nodes::InvCommit { account: p.account_id, character: p.character_id, snap, audit });
        }
    }
    if let Some(store) = w.store.as_deref()
        && !sides.is_empty()
    {
        store.save("stall sale", move |r| r.commit_inventories(&sides, now()));
    }
    stalls.sales += 1;
    stalls.sold_gold += gold as u64;
    stalls.tax_total += tax as u64;
    let label = crate::quests::model::item_label(item);
    info!("market: {} bought {qty} x {item} at {}'s stall for {gold} g (tax {tax} g)", b.name.0, s.name);
    tell(links, k.sp.link, format!("{} bought {qty} {label} for {gold} Galleons (the goblins took {tax}).", b.name.0));
    tell(links, b.sp.link, format!("You bought {qty} {label} from {} for {gold} Galleons.", s.name));
    sync_inv(links, b.sp.link, &b.inv);
    sync_inv(links, k.sp.link, &k.inv);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc157: the pricing profile sells the licence to Years 1-2 on Market Day only (`market.stall_min_year_market_day`).
    #[test]
    fn the_profile_licenses_young_students_on_market_day() {
        // Off (the defaults): Year 3+ on any day, Market Day too, with rc154's live refusal.
        assert_eq!(STALL_MIN_YEAR_MARKET_DAY.default_value(), STALL_MIN_YEAR.default_value());
        let (min, md) = (STALL_MIN_YEAR.default_value(), STALL_MIN_YEAR_MARKET_DAY.default_value());
        assert_eq!(licence_rule(1, false, 500, true, min, md), Err("the traders only license students from Year 3".to_owned()));
        assert_eq!(licence_rule(2, false, 500, false, min, md), licence_check(2, false, 500));
        assert!(licence_rule(3, false, 500, true, min, md).is_ok());
        // On.
        let on = crate::economy::profile::values(crate::economy::profile::RECOMMENDED).unwrap().into_iter().find(|(p, _)| p.key() == "market.stall_min_year_market_day").map(|(_, v)| v);
        assert_eq!(on, Some(shared::props::PropValue::Int(1)));
        assert!(licence_rule(1, false, 500, true, min, 1).is_ok(), "a Year 1 on Market Day");
        assert!(licence_rule(2, false, 500, true, min, 1).is_ok());
        assert_eq!(licence_rule(1, false, 500, false, min, 1), Err("the traders license students from Year 1 only on Market Day".to_owned()));
        assert!(licence_rule(3, false, 500, false, min, 1).is_ok(), "Year 3+ any day, as before");
        assert!(licence_rule(1, false, 99, true, min, 1).is_err(), "the price is the same");
        assert!(licence_rule(1, true, 500, true, min, 1).is_err());
    }

    /// rc159: the stall's least tax (`market.stall_tax_min`, 0 by default: the per-mille tax alone, as before) and the
    /// day's fees the crowd's purse reads (`crowd::fee_part`).
    #[test]
    fn stall_tax_min_and_the_days_fees() {
        assert_eq!(STALL_TAX_MIN.default_value(), 0);
        for (gold, pm) in [(1u32, 70u32), (14, 70), (15, 70), (120, 25), (1000, 50)] {
            assert_eq!(crate::economy::exchange::sale_tax(gold, pm, STALL_TAX_MIN.default_value()), shared::exchange::tax(gold, pm), "default: unchanged");
        }
        assert_eq!(stall_tax(15, 70), crate::economy::exchange::sale_tax(15, 70, STALL_TAX_MIN.get()));
        // At 1 g (rc158 e3's 15 g stall sale paid 1 g, the 1 g crowd sale 0 g): the Exchange's rule.
        assert_eq!(crate::economy::exchange::sale_tax(15, 70, 1), 1);
        assert_eq!(crate::economy::exchange::sale_tax(4, 25, 1), 1);
        assert_eq!(crate::economy::exchange::sale_tax(1, 25, 1), 0, "a 1 g sale pays none");
        let mut s = Stalls::default();
        let day = 20_781i64;
        assert_eq!(s.fees_on(day), 0);
        s.add_fee(day * 86_400 + 36_000, STALL_LICENCE.default_value());
        s.add_fee(day * 86_400 + 36_010, STALL_RENT.default_value());
        assert_eq!(s.fees_on(day), 110);
        assert_eq!(s.fees_on(day + 1), 0);
        s.add_fee((day + 1) * 86_400 + 5, 10);
        assert_eq!((s.fees_on(day), s.fees_on(day + 1)), (0, 10), "a new UTC day starts from nothing");
    }

    #[test]
    fn licence_pitch_list_and_sale() {
        assert!(licence_check(2, false, 500).is_err(), "Year 3+");
        assert!(licence_check(3, true, 500).is_err());
        assert!(licence_check(3, false, 99).is_err());
        assert!(licence_check(3, false, 100).is_ok());
        let mut inv = Inventory { money: 120, ..default() };
        assert!(buy_licence(&mut inv) && pay_rent(&mut inv));
        assert_eq!(inv.money, 10);
        assert!(inv.ledger.peek().contains(&("licence".into(), -100)) && inv.ledger.peek().contains(&("stall_rent".into(), -10)));
        assert!(pitch_check(Vec3::ZERO, false, &[]).is_err());
        assert!(pitch_check(Vec3::ZERO, true, &[Vec3::X]).is_err(), "too close to another stall");
        assert!(pitch_check(Vec3::ZERO, true, &[Vec3::X * 5.0]).is_ok());
        let mut lines = vec![];
        assert!(list(&mut lines, "Maxima", 5, 100, (15, 240)).is_ok());
        assert!(list(&mut lines, "Maxima", 5, 10, (15, 240)).is_err(), "below the band");
        assert!(list(&mut lines, "Maxima", 4, 60, (15, 240)).is_ok() && lines.len() == 1 && lines[0].price == 60, "re-priced");
        for i in 1..STALL_LINES.get() {
            assert!(list(&mut lines, &format!("Item{i}"), 1, 20, (1, 99)).is_ok());
        }
        assert!(list(&mut lines, "OneMore", 1, 20, (1, 99)).is_err(), "line limit");
        // The sale: the buyer pays, the keeper gets it less the goblins' 2.5 %.
        let mut keeper = Inventory { money: 0, items: crate::trade::stacks(&[("Maxima", 3)]), ..default() };
        let mut buyer = Inventory { money: 200, ..default() };
        let mut line = Line { item: "Maxima".into(), qty: 4, price: 60 };
        assert!(sell(&mut keeper, &mut buyer, &mut line, 4, 25).is_err(), "only 3 carried");
        assert_eq!(sell(&mut keeper, &mut buyer, &mut line, 2, 25), Ok((120, 3)));
        assert_eq!((keeper.money, buyer.money, buyer.qty("Maxima"), keeper.qty("Maxima"), line.qty), (117, 80, 2, 1, 2));
        let mut poor = Inventory { money: 50, ..default() };
        assert!(sell(&mut keeper, &mut poor, &mut line, 1, 25).is_err(), "50 g doesn't buy a 60 g Maxima");
        let k = keeper.ledger.peek();
        assert!(k.contains(&("stall".into(), 120)) && k.contains(&("stall_tax".into(), -3)));
        assert!(buyer.ledger.peek().contains(&("stall".into(), -120)));
        assert!(crate::economy::ledger::is_transfer("stall") && !crate::economy::ledger::is_transfer("stall_tax"));
        let s = Stall { keeper: Entity::PLACEHOLDER, name: "Ada".into(), account: 1, character: 10, at: Vec3::ZERO, day: 0, lines: vec![Line { item: "Maxima".into(), qty: 5, price: 60 }] };
        assert_eq!(s.vendor_id(), "stall:Ada");
        assert_eq!(catalog(&s, &keeper), vec![VendorLine { item_id: "Maxima".into(), price: 60, stock: 1 }]);
        assert!(claim_open(Entity::PLACEHOLDER, "stall:Ada") && !claim_open(Entity::PLACEHOLDER, "PercivalPippin"));
        assert!(!claim_buy(Entity::PLACEHOLDER, "AugustusHill", "x", 1));
        QUEUE.lock().unwrap().clear();
    }

    /// The stall system initialises and runs in a World (B0001).
    #[test]
    fn stall_system_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Stalls>().add_systems(Update, handle);
        app.update();
        app.update();
    }
}
