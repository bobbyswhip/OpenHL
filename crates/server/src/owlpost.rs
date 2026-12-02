//! Economy Stage D (docs/design/economy.md §6.2, §1.4, §9): the **Owl Post**.
//!
//! - **Where**: letters are sent, and parcels (items, galleons, Cash on Delivery) collected, at the
//!   Owlery (HL `Locations` `HOG_Owlery`) or the Hogsmeade Post Office (`HM_PostOffice`,
//!   `HM_PostOffice_Vendor`'s counter) within [`RANGE_M`]: owls deliver there. Text-only letters
//!   are read and filed anywhere (the Field Guide's Owl Post page).
//! - **A letter**: text ≤ `shared::trade::MAIL_MAX_TEXT` characters, up to
//!   `shared::trade::MAIL_MAX_STACKS` stacks + galleons, optional Cash on Delivery, to any
//!   character by name, online or not. Postage is a gold sink (ledger reason `postage`):
//!   [`POSTAGE_LETTER`] + [`POSTAGE_PER_STACK`] per stack + [`COD_PCT`] % of the COD.
//! - **Delivery** after [`DELIVERY_GAME_MIN`] game minutes (1 game hour = 2 real minutes at
//!   `clock.scale` 0.5); the recipient, if online, gets HL's owl notification.
//! - **Escrow**: on sending, the parcel leaves the sender's inventory in the transaction that
//!   writes the letter (`Repo::commit_mail` `Send`); collecting is a second transaction that marks
//!   the letter collected only if it still waits (`Collect`), with the COD's galleons travelling
//!   back to the sender as a new letter in the same transaction. Both inventories' audit rows carry
//!   the mail id (kind `mail`, detail `mail <id> to|from <character id>`).
//! - **Expiry**: a letter uncollected for [`EXPIRY_DAYS`] goes back to its sender (a refused COD
//!   goes back at once, `MailRequest::Return`). Returned letters and COD payments never expire.
//! - **Limits**: [`INBOX_MAX`] letters waiting per character (returns always get through);
//!   characters with less than [`GOLD_MIN_PLAYTIME_H`] hours played can't send galleons (§9 gold
//!   sellers); `owlpost.requests_per_s` per player (`cheats` `mail_rate`); Floo Powder and HL's
//!   bound items can't be posted (`trade::Untradeable`).
//!
//! Escape: `OPENHL_OWLPOST=0` (no Owl Post: every request refused). Properties: `owlpost.*`.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::{
    collections::HashSet,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    inventory::{InventorySync, ItemStack},
    net::{PlayerName, PlayerWorld, ReliableChannel},
    social::env_on,
    trade::{MAIL_MAX_STACKS, MAIL_MAX_TEXT, MailArrived, MailEntry, MailList, MailRequest, MailSend, Offer, postage},
};

use crate::{
    ClientInfo, ServerPlayer,
    economy::{Reason, Switches},
    inventory::Inventory,
    persist::Persisted,
    store::{
        AuditEntry, InvSnapshot, Store, now,
        trade::{MailOp, MailRow, Recipient},
    },
    trade::Untradeable,
};

/// `owlpost.*` properties (docs/properties/owlpost.md).
pub mod tuning {
    shared::tunables! {
        prefix = "owlpost";
        /// HL `Locations` rows where letters are sent and parcels collected (comma-separated).
        #[prop(reload = Restart)]
        pub static OFFICES: String = "HOG_Owlery,HM_PostOffice,HM_PostOffice_Vendor".to_owned();
        /// How close to an Owlery / Post Office location a player must stand.
        #[prop(unit = "m", min = 1.0, max = 100.0)]
        pub static RANGE_M: f32 = 12.0;
        /// Postage for a letter (§1.4; a gold sink).
        #[prop(unit = "g", min = 0.0)]
        pub static POSTAGE_LETTER: u32 = 2;
        /// Postage per parcel stack.
        #[prop(unit = "g", min = 0.0)]
        pub static POSTAGE_PER_STACK: u32 = 1;
        /// Cash on Delivery surcharge, percent of the COD (rounded up).
        #[prop(unit = "%", min = 0.0, max = 100.0)]
        pub static COD_PCT: f32 = 2.0;
        /// Delivery time in game minutes (converted with `clock.scale` when sent).
        #[prop(unit = "game min", min = 0.0, max = 10080.0)]
        pub static DELIVERY_GAME_MIN: f32 = 60.0;
        /// Real days before an uncollected letter goes back to its sender.
        #[prop(unit = "d", min = 0.01, max = 365.0)]
        pub static EXPIRY_DAYS: f32 = 7.0;
        /// Letters that may wait for one character (returned letters always get through).
        #[prop(min = 1.0, max = 1000.0)]
        pub static INBOX_MAX: u32 = 40;
        /// Hours a character must have played before sending galleons (§9; 0: any).
        #[prop(unit = "h", min = 0.0, max = 1000.0)]
        pub static GOLD_MIN_PLAYTIME_H: f32 = 5.0;
        /// Owl Post requests one player may send per second (more are refused and counted).
        #[prop(min = 1.0, max = 100.0)]
        pub static REQUESTS_PER_S: u32 = 4;
        /// Fun pass 2 (fun-review §5.1): the Hogsmeade shopkeepers who take owl orders
        /// (`/owl order <item> [qty]` at the Owlery or the Post Office; the goods come by owl). Years 1-2
        /// may not visit the village on weekdays, so this is their way to its shelves. Empty: none.
        #[prop()]
        pub static ORDER_SHOPS: String = "PercivalPippin,TimothyTeasdale,FlorenceGreen,LeonaPeck,ThomasBrown".to_owned();
        /// HL `ItemType`s an owl order may ask for: seeds, recipes, ingredients, potions, Fertiliser,
        /// Moonstone (no gear and no brooms: those are fitted in the shop).
        #[prop()]
        pub static ORDER_TYPES: String = "Recipe_Plant,Recipe_Potion,PlantByProduct,PlantUsable,PotionUsable,SanctuaryItem,EnemyDrop,CreatureByProduct,Resource".to_owned();
        /// The shop's owl-order surcharge, percent of the goods (progression.md §1A.5: 10 %), with a
        /// letter's postage on top: buying in person stays cheaper.
        #[prop(unit = "%", min = 0.0, max = 100.0)]
        pub static ORDER_FEE_PCT: f32 = 10.0;
        /// The most units one owl order may ask for.
        #[prop(min = 1.0, max = 100.0)]
        pub static ORDER_MAX_QTY: u32 = 10;
        /// rc168-gather: at an owl office that sends orders (the Owlery; the Post Office too under
        /// `OPENHL_POST_OFFICE_ORDERS`), gathered goods sell by owl to the shop that stocks them: the shop's own
        /// buy-back (same price, same daily cap, paid at once). False: goods sell only at the shop's counter.
        #[prop()]
        pub static SHOP_SALES: bool = true;
    }
}
pub use tuning::*;

/// rc168-gather: may a player standing at Overland `feet` sell to a shop by owl ([`SHOP_SALES`])?
pub fn shop_sale_here(offices: Option<&PostOffices>, feet: Option<Vec3>) -> bool {
    shop_sale_at(offices, feet, SHOP_SALES.get() && enabled(), crate::economy::exchange::post_office_orders())
}

/// [`shop_sale_here`] with its switches given (tests).
pub fn shop_sale_at(offices: Option<&PostOffices>, feet: Option<Vec3>, on: bool, post_office: bool) -> bool {
    on && feet.is_some_and(|f| offices.is_some_and(|o| o.0.iter().any(|(id, at)| crate::economy::exchange::sends_orders(id, post_office) && at.distance(f) <= RANGE_M.get())))
}

/// Requests read per link per frame.
const MAX_REQUESTS_PER_FRAME: usize = 4;
/// A letter this close to going back can't be collected (the expiry sweep may move it).
const EXPIRY_MARGIN_S: i64 = 120;
/// Seconds between arrival checks / expiry sweeps.
const NOTICE_EVERY_S: f32 = 5.0;
const SWEEP_EVERY_S: f32 = 60.0;
/// Collected letters are pruned after this long.
const PRUNE_AFTER_S: i64 = 30 * 86_400;

/// `OPENHL_OWLPOST=0`: no Owl Post.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_OWLPOST"))
}

/// `OPENHL_OWL_ORDERS=0`: no owl orders from the Hogsmeade shops (fun pass 2).
pub fn orders_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_OWL_ORDERS"))
}

/// Fun pass 2: what an owl order of goods worth `goods` costs on top: the shop's surcharge
/// (`owlpost.order_fee_pct`, rounded up) and a one-parcel letter's postage.
pub fn order_fee(goods: u32) -> u32 {
    let fee = ((goods as f64) * (ORDER_FEE_PCT.get().max(0.0) as f64) / 100.0 - 1e-9).ceil().max(0.0) as u32;
    fee + postage(1, 0, POSTAGE_LETTER.get(), POSTAGE_PER_STACK.get(), COD_PCT.get())
}

/// Fun pass 2: an owl order's text, `<item> [qty]`.
pub fn parse_order(text: &str) -> Option<(String, u32)> {
    let mut w = text.split_whitespace();
    let item = w.next()?.to_owned();
    let qty = w.next().map_or(Some(1), |q| q.parse::<u32>().ok())?;
    (qty > 0).then_some((item, qty))
}

/// Fun pass 2: the shop an owl order goes to: the cheapest of `shops` that sells `qty` of the item
/// (`cost` per shop: None = not stocked or not that many on the shelf).
pub fn pick_shop(shops: &[&str], cost: impl Fn(&str) -> Option<u32>) -> Option<(String, u32)> {
    shops.iter().filter_map(|s| cost(s).map(|c| ((*s).to_owned(), c))).min_by_key(|(s, c)| (*c, s.clone()))
}

/// What an owl order reads: the shops' catalog, their living shelves, and who the Ministry is watching.
#[derive(bevy::ecs::system::SystemParam)]
pub struct OrderWorld<'w> {
    items: Option<Res<'w, crate::inventory::ItemCatalog>>,
    vendors: Option<Res<'w, crate::inventory::VendorCatalogRes>>,
    stock: Option<ResMut<'w, crate::economy::stock::ShopStock>>,
    barred: Option<Res<'w, crate::school::hogsmeade::HogsmeadeBarred>>,
    ids: ResMut<'w, MailIds>,
}

/// Fun pass 2 (fun-review §5.1 "Years 1-2 on weekdays"): an owl order to the Hogsmeade shops, sent from
/// the Owlery or the Post Office. The goods leave the shop's shelf at its living price, the galleons
/// leave the bag with the surcharge and postage (sinks `buy` and `postage`), and the goods come back as
/// a parcel from the shop by the usual owl, all in one transaction. `Ok`: what was ordered.
fn owl_order(body: &mut PostBodyItem, send: &MailSend, at_post: bool, w: &mut OrderWorld, store: &Store, delay: i64) -> Result<String, String> {
    if !orders_enabled() || ORDER_SHOPS.get().trim().is_empty() {
        return Err("the Hogsmeade shops don't take owl orders on this server".into());
    }
    if !at_post {
        return Err("owl orders are sent from the Owlery or the Post Office".into());
    }
    let shops_s = ORDER_SHOPS.get();
    let shops: Vec<&str> = shops_s.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    let (Some(items), Some(vendors)) = (w.items.as_deref(), w.vendors.as_deref()) else { return Err("the shops' catalogues haven't arrived".into()) };
    let Some((item, qty)) = parse_order(&send.text) else {
        return Err("write /owl order <item> [qty], e.g. /owl order Mallowsweet_Seed 2".into());
    };
    if w.barred.as_deref().is_some_and(|b| b.1.contains(&body.entity)) {
        return Err("no shopkeeper will fill your order: the Ministry has been asking about you".into());
    }
    let types = ORDER_TYPES.get();
    let ty = items.item_type(&item).unwrap_or_default();
    if item == shared::inventory::FLOO_POWDER_ID || !types.split(',').any(|t| t.trim().eq_ignore_ascii_case(&ty)) {
        return Err(format!("the shops don't send {item} by owl"));
    }
    if qty > ORDER_MAX_QTY.get() {
        return Err(format!("an owl carries at most {} of anything", ORDER_MAX_QTY.get()));
    }
    let stock = w.stock.as_deref();
    let cost = |shop: &str| {
        let unit = vendors.price(shop, &item)?;
        match stock.and_then(|s| s.line(shop, &item)) {
            Some(l) => (l.on_shelf() >= qty).then(|| l.cost(qty)).flatten(),
            None => Some(unit.saturating_mul(qty)),
        }
    };
    let Some((shop, goods)) = pick_shop(&shops, cost) else {
        return Err(if shops.iter().any(|s| vendors.price(s, &item).is_some()) { format!("not that many {item} on the shelves") } else { format!("no Hogsmeade shop sells {item}") });
    };
    let fee = order_fee(goods);
    if body.inv.money < goods.saturating_add(fee) {
        return Err(format!("not enough galleons: {} g with the owl", goods + fee));
    }
    let Some(p) = body.persisted.as_deref_mut() else { return Err("?".into()) };
    let pre = crate::persist::take_inventory_change_as(p, &body.inv, None);
    crate::economy::debit(&mut body.inv, goods, Reason::Buy);
    crate::economy::debit(&mut body.inv, fee, Reason::Postage);
    if let Some(s) = w.stock.as_deref_mut() {
        s.take(&shop, &item, qty);
    }
    let unix = now();
    let id = w.ids.mint();
    let shop_name = crate::quests::commissions::shop(&shop).0;
    let label = crate::quests::model::item_label(&item);
    let row = MailRow {
        id,
        sender_id: None,
        sender_name: shop_name.to_owned(),
        recipient_id: p.character_id,
        kind: "order".into(),
        text: format!("Your order: {qty} {label}. With thanks, {shop_name}."),
        gold: 0,
        cod: 0,
        postage: fee,
        items: vec![(item.clone(), qty)],
        sent_at: unix,
        deliver_at: unix + delay,
        expires_at: 0,
    };
    let (snap, audit) = booked(p, &body.inv, pre, "buy", &format!("owl order {id} from {shop}"));
    let (account, character) = (p.account_id, p.character_id);
    info!("owlpost: {} orders {qty} x {item} from {shop} by owl: {goods} g + {fee} g owl (letter {id}, in {delay} s)", row.sender_name);
    let op = MailOp::Send(row);
    store.exec(move |r| match r.commit_mail(account, character, Some((&snap, &audit)), &op, now()) {
        Ok(true) => {}
        other => error!("store: owl order not stored: {other:?}"),
    });
    Ok(format!("{shop_name} will send {qty} {label} by owl ({goods} g, {fee} g for the owl). Collect it at the Owlery."))
}

/// The Owlery and Post Office spots (feet, world frame).
#[derive(Resource, Clone, Debug, Default)]
pub struct PostOffices(pub Vec<(String, Vec3)>);

impl PostOffices {
    pub fn load(db: &std::path::Path, origin: [f32; 3]) -> Self {
        let Ok(conn) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return Self::default() };
        PostOffices(OFFICES.get().split(',').map(str::trim).filter(|s| !s.is_empty()).filter_map(|id| crate::wardrobe::hl_location(&conn, id, origin).map(|(at, _)| (id.to_owned(), at))).collect())
    }

    /// Standing at one (Overland feet)?
    pub fn at(&self, feet: Option<Vec3>) -> bool {
        feet.is_some_and(|f| self.0.iter().any(|(_, at)| at.distance(f) <= RANGE_M.get()))
    }
}

/// Real seconds a letter takes at this clock scale (game minutes per real second).
pub fn delivery_s(game_min: f32, scale: f32) -> i64 {
    let scale = if scale > 0.0 { scale } else { crate::clock::SCALE.get().max(0.01) };
    (game_min.max(0.0) / scale).ceil() as i64
}

/// The galleons a letter costs its sender: (attached gold, postage).
pub fn send_cost(send: &MailSend) -> (u32, u32) {
    send_cost_with(send, false)
}

/// [`send_cost`]; `free`: a letter between a mentor and their mentee travels postage-free
/// (polish pass, fun review backlog 11; `crate::groups::post_free`).
pub fn send_cost_with(send: &MailSend, free: bool) -> (u32, u32) {
    (send.gold, if free { 0 } else { postage(send.items.len(), send.cod, POSTAGE_LETTER.get(), POSTAGE_PER_STACK.get(), COD_PCT.get()) })
}

/// Checks a letter against the sender's inventory and the rules (not the recipient).
pub fn check_send(inv: &Inventory, send: &MailSend, playtime_h: f32, ok: impl Fn(&str) -> bool) -> Result<(), String> {
    check_send_with(inv, send, playtime_h, ok, false)
}

/// The refusal of galleons in a letter from a character with `playtime_h` hours played (anti-RMT, §9: a fresh
/// character can't pass gold on), worded like the trade window's (`trade::gold_gate`): when galleons unlock.
pub fn gold_gate_text(playtime_h: f32) -> String {
    format!("galleons can be sent by owl after {} hours of play ({:.1} h so far); goods can be sent now", GOLD_MIN_PLAYTIME_H.get(), playtime_h.max(0.0))
}

/// Economy consistency pass (2026-12-01): paying Cash on Delivery sends galleons too (the recipient's, to the
/// sender), so it follows the same playtime rule as galleons in a letter or the trade window. Without it a fresh
/// character could pay any sum to anyone for one junk parcel. `OPENHL_COD_GOLD_GATE=0`: no gate (as before).
pub fn cod_gate(cod: u32, playtime_h: f32) -> Result<(), String> {
    if cod > 0 && playtime_h < GOLD_MIN_PLAYTIME_H.get() && shared::social::env_on("OPENHL_COD_GOLD_GATE") {
        return Err(format!(
            "Cash on Delivery is paid in galleons, which can be sent after {} hours of play ({:.1} h so far); send the letter back or collect it then",
            GOLD_MIN_PLAYTIME_H.get(),
            playtime_h.max(0.0)
        ));
    }
    Ok(())
}

/// [`check_send`] with the postage waived (`free`).
pub fn check_send_with(inv: &Inventory, send: &MailSend, playtime_h: f32, ok: impl Fn(&str) -> bool, free: bool) -> Result<(), String> {
    if send.to.trim().is_empty() {
        return Err("to whom?".into());
    }
    if send.text.chars().count() > MAIL_MAX_TEXT {
        return Err("that letter is too long".into());
    }
    if send.text.trim().is_empty() && send.items.is_empty() && send.gold == 0 {
        return Err("an empty envelope".into());
    }
    if send.gold > 0 && playtime_h < GOLD_MIN_PLAYTIME_H.get() {
        return Err(gold_gate_text(playtime_h));
    }
    if send.cod > 0 && send.items.is_empty() {
        return Err("Cash on Delivery needs a parcel".into());
    }
    let offer = Offer { items: send.items.clone(), gold: 0 };
    crate::trade::check_offer(inv, &offer, MAIL_MAX_STACKS, ok)?;
    let (gold, post) = send_cost_with(send, free);
    if inv.money < gold.saturating_add(post) {
        return Err("not enough galleons for that and the postage".into());
    }
    Ok(())
}

/// Takes the parcel, the gold and the postage from the sender (all checked first).
pub fn take_parcel(inv: &mut Inventory, send: &MailSend) -> Vec<(String, u32)> {
    take_parcel_with(inv, send, false)
}

/// [`take_parcel`] with the postage waived (`free`).
pub fn take_parcel_with(inv: &mut Inventory, send: &MailSend, free: bool) -> Vec<(String, u32)> {
    let (gold, post) = send_cost_with(send, free);
    let mut items = vec![];
    for s in &send.items {
        let n = inv.take(&s.id, s.qty);
        items.push((s.id.clone(), n));
    }
    if gold > 0 {
        crate::economy::debit(inv, gold, Reason::Mail);
    }
    if post > 0 {
        crate::economy::debit(inv, post, Reason::Postage);
    }
    items
}

/// Gives a letter's parcel to its recipient and pays its COD; `Err` if the COD can't be paid.
pub fn open_parcel(inv: &mut Inventory, m: &MailRow) -> Result<(), &'static str> {
    if m.cod > 0 && inv.money < m.cod {
        return Err("not enough galleons for the Cash on Delivery");
    }
    if m.cod > 0 {
        crate::economy::debit(inv, m.cod, Reason::Cod);
    }
    for (id, q) in &m.items {
        inv.add(id, *q);
    }
    if m.gold > 0 {
        let r = if m.kind == "cod_payment" { Reason::Cod } else { Reason::Mail };
        crate::economy::credit(inv, m.gold, r);
    }
    Ok(())
}

/// Undoes [`open_parcel`] (the store said the letter was gone).
fn close_parcel(inv: &mut Inventory, m: &MailRow) {
    for (id, q) in &m.items {
        inv.take(id, *q);
    }
    if m.gold > 0 {
        crate::economy::debit_upto(inv, m.gold, if m.kind == "cod_payment" { Reason::Cod } else { Reason::Mail });
    }
    if m.cod > 0 {
        crate::economy::credit(inv, m.cod, Reason::Cod);
    }
}

pub fn entry(m: &MailRow) -> MailEntry {
    MailEntry {
        id: m.id,
        from: m.sender_name.clone(),
        text: m.text.clone(),
        items: m.items.iter().map(|(id, qty)| ItemStack { id: id.clone(), qty: *qty }).collect(),
        gold: m.gold,
        cod: m.cod,
        kind: m.kind.clone(),
        delivered_at: m.deliver_at,
        expires_at: m.expires_at,
    }
}

/// A store answer this player waits for.
enum Job {
    Inbox(mpsc::Receiver<anyhow::Result<Vec<MailRow>>>),
    Lookup(MailSend, mpsc::Receiver<anyhow::Result<Option<Recipient>>>),
    /// A collect committed optimistically (the parcel is already in the bag).
    Collect(MailRow, mpsc::Receiver<anyhow::Result<bool>>),
    Return(i64, mpsc::Receiver<anyhow::Result<bool>>),
}

/// On a player: their inbox as last loaded and the store answers in flight.
#[derive(Component, Default)]
pub struct PostBox {
    pub inbox: Vec<MailRow>,
    /// Letters being collected / returned.
    busy: HashSet<i64>,
    jobs: Mutex<Vec<Job>>,
    rate: (u32, u32),
}

impl PostBox {
    fn push(&self, j: Job) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).push(j);
    }

    fn over_rate(&mut self, t: f32) -> bool {
        let sec = t as u32;
        if self.rate.0 != sec {
            self.rate = (sec, 0);
        }
        self.rate.1 += 1;
        self.rate.1 > REQUESTS_PER_S.get().max(1)
    }
}

/// Mints mail ids unique across restarts.
#[derive(Resource, Default)]
pub struct MailIds(u32);

impl MailIds {
    pub fn mint(&mut self) -> i64 {
        self.0 = self.0.wrapping_add(1);
        // Shared store phase 3: unique across realms too (`store::mint_id`).
        crate::store::mint_id(self.0)
    }
}

/// A player's body as the Owl Post reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct PostBody {
    entity: Entity,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    persisted: Option<&'static mut Persisted>,
    name: Option<&'static PlayerName>,
    sp: &'static ServerPlayer,
    post: Option<&'static mut PostBox>,
}

type Senders<'w, 's> = Query<'w, 's, (&'static mut MessageSender<MailList>, &'static mut MessageSender<InventorySync>, &'static mut MessageSender<MailArrived>), With<ClientOf>>;

fn list_of(post: &PostBox, at_post: bool, reason: &str) -> MailList {
    MailList { ok: reason.is_empty(), reason: reason.to_owned(), letters: post.inbox.iter().map(entry).collect(), at_post }
}

fn here(offices: &PostOffices, pos: &Position, world: Option<&PlayerWorld>) -> bool {
    offices.at(crate::wardrobe::overland_feet(Some(pos), world))
}

#[allow(clippy::too_many_arguments)]
fn handle_requests(
    mut commands: Commands,
    time: Res<Time>,
    store: Option<Res<Store>>,
    sw: Option<Res<Switches>>,
    offices: Res<PostOffices>,
    untradeable: Option<Res<Untradeable>>,
    clock: Option<Res<crate::clock::GameClock>>,
    mut links: Query<(Entity, &mut MessageReceiver<MailRequest>, &ClientInfo), With<ClientOf>>,
    mut senders: Senders,
    mut players: Query<PostBody>,
    mut orders: OrderWorld,
    mut notice_tx: Query<&mut MessageSender<shared::net::ServerNotice>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    let sw = Switches::of(sw.as_deref());
    let empty = Untradeable::default();
    let bound = untradeable.as_deref().unwrap_or(&empty);
    let ok = |id: &str| bound.allows(id, sw);
    let unix = now();
    let delay = delivery_s(DELIVERY_GAME_MIN.get(), clock.as_ref().map_or(crate::clock::SCALE.get(), |c| c.scale));
    for (link, mut rx, info) in &mut links {
        let reqs: Vec<MailRequest> = rx.receive().take(MAX_REQUESTS_PER_FRAME).collect();
        let Some(me) = info.player else { continue };
        let who = info.name.clone().unwrap_or_else(|| "?".into());
        let Ok((mut tx, mut inv_tx, _)) = senders.get_mut(link) else { continue };
        let Ok(mut body) = players.get_mut(me) else { continue };
        let Some(mut post) = body.post.take() else {
            commands.entity(me).try_insert(PostBox::default());
            if !reqs.is_empty() {
                tx.send::<ReliableChannel>(MailList { reason: "the owls are on their way".into(), ..default() });
            }
            continue;
        };
        let at_post = here(&offices, body.pos, body.world);
        for req in reqs {
            let refuse = |tx: &mut MessageSender<MailList>, post: &PostBox, why: &str| {
                info!("owlpost: {who}'s request refused ({why})");
                tx.send::<ReliableChannel>(list_of(post, at_post, why));
            };
            if !enabled() {
                refuse(&mut tx, &post, "the Owl Post is closed on this server");
                continue;
            }
            let Some(store) = store.as_deref() else {
                refuse(&mut tx, &post, "the Owl Post is closed on this server");
                continue;
            };
            if post.over_rate(t) {
                crate::cheats::note(&who, crate::cheats::Check::MailRate, "");
                continue;
            }
            let Some(p) = body.persisted.as_deref() else { continue };
            if !p.ready_for_craft() {
                refuse(&mut tx, &post, "your belongings are still being fetched");
                continue;
            }
            let character = p.character_id;
            // Shared store phase 6a: no parcels or galleons move while the database is unreachable.
            if store.ledgers_closed() && !matches!(req, MailRequest::List) {
                refuse(&mut tx, &post, crate::store::LEDGERS_CLOSED);
                continue;
            }
            match req {
                MailRequest::List => {
                    let rx = store.call(move |r| r.load_inbox(character, now()));
                    post.push(Job::Inbox(rx));
                }
                // Fun pass 2: a letter to the Hogsmeade shops is an owl order.
                MailRequest::Send(send) if send.to == shared::trade::ORDER_TO => match owl_order(&mut body, &send, at_post, &mut orders, store, delay) {
                    Ok(text) => {
                        inv_tx.send::<ReliableChannel>(body.inv.sync());
                        tx.send::<ReliableChannel>(list_of(&post, at_post, ""));
                        if let Ok(mut n) = notice_tx.get_mut(link) {
                            n.send::<ReliableChannel>(shared::net::ServerNotice { text, kicked: false });
                        }
                    }
                    Err(why) => refuse(&mut tx, &post, &why),
                },
                MailRequest::Send(send) => {
                    if !at_post {
                        refuse(&mut tx, &post, "letters are sent from the Owlery or the Post Office");
                        continue;
                    }
                    let playtime_h = (p.playtime_s(t) / 3600.0) as f32;
                    // The recipient isn't known yet: a student with a mentoring pact may be writing
                    // postage-free, so only `send_letter` (recipient known) asks for the postage.
                    let maybe_free = crate::groups::has_pact(character);
                    if let Err(why) = check_send_with(&body.inv, &send, playtime_h, ok, maybe_free) {
                        if why == "you don't carry that" || why == "that can't be traded" || why == "Floo Powder can't be traded" || why == "that offer is malformed" {
                            crate::cheats::note(&who, crate::cheats::Check::TradeInvalid, &why);
                        }
                        refuse(&mut tx, &post, &why);
                        continue;
                    }
                    let to = send.to.trim().to_owned();
                    let rx = store.call(move |r| r.mail_recipient(&to));
                    post.push(Job::Lookup(send, rx));
                }
                MailRequest::Collect(id) => {
                    let Some(m) = post.inbox.iter().find(|m| m.id == id).cloned() else {
                        refuse(&mut tx, &post, "that letter isn't here");
                        continue;
                    };
                    if post.busy.contains(&id) {
                        continue;
                    }
                    let parcel = m.gold > 0 || m.cod > 0 || !m.items.is_empty();
                    if parcel && !at_post {
                        refuse(&mut tx, &post, "parcels wait at the Owlery or the Post Office");
                        continue;
                    }
                    if m.expires_at > 0 && m.expires_at - unix < EXPIRY_MARGIN_S {
                        refuse(&mut tx, &post, "that owl is already on its way back");
                        continue;
                    }
                    let Some(p) = body.persisted.as_deref_mut() else { continue };
                    if let Err(why) = cod_gate(m.cod, (p.playtime_s(t) / 3600.0) as f32) {
                        refuse(&mut tx, &post, &why);
                        continue;
                    }
                    let pre = crate::persist::take_inventory_change_as(p, &body.inv, None);
                    if let Err(why) = open_parcel(&mut body.inv, &m) {
                        refuse(&mut tx, &post, why);
                        continue;
                    }
                    let reply = (m.cod > 0 && m.sender_id.is_some()).then(|| MailRow {
                        id: m.id ^ (1 << 62),
                        sender_id: Some(character),
                        sender_name: body.name.map(|n| n.0.clone()).unwrap_or_default(),
                        recipient_id: m.sender_id.unwrap_or(0),
                        kind: "cod_payment".into(),
                        text: String::new(),
                        gold: m.cod,
                        cod: 0,
                        postage: 0,
                        items: vec![],
                        sent_at: unix,
                        deliver_at: unix + delay,
                        expires_at: 0,
                    });
                    let detail = format!("mail {} from {}", m.id, m.sender_id.unwrap_or(0));
                    let (snap, audit) = booked(p, &body.inv, pre, "mail", &detail);
                    let (account, op) = (p.account_id, MailOp::Collect { id: m.id, recipient: character, reply });
                    let rx = store.call(move |r| r.commit_mail(account, character, Some((&snap, &audit)), &op, now()));
                    post.busy.insert(id);
                    post.push(Job::Collect(m, rx));
                    inv_tx.send::<ReliableChannel>(body.inv.sync());
                }
                MailRequest::Return(id) => {
                    let Some(m) = post.inbox.iter().find(|m| m.id == id) else {
                        refuse(&mut tx, &post, "that letter isn't here");
                        continue;
                    };
                    if post.busy.contains(&id) {
                        continue;
                    }
                    if m.sender_id.is_none() || m.kind != "letter" {
                        refuse(&mut tx, &post, "that owl has nowhere to go");
                        continue;
                    }
                    let deliver_at = unix + delay;
                    let op = MailOp::Return { id, recipient: character, deliver_at };
                    let rx = store.call(move |r| r.commit_mail(0, character, None, &op, now()));
                    post.busy.insert(id);
                    post.push(Job::Return(id, rx));
                }
            }
        }
    }
}

/// Every player gets a post box.
fn ensure_postbox(mut commands: Commands, players: Query<Entity, (With<ServerPlayer>, Without<PostBox>)>) {
    for e in &players {
        commands.entity(e).try_insert(PostBox::default());
    }
}

/// The inventory's change booked as one or two sets of rows: whatever changed before (own
/// kinds), then this op's (kind `reason`, `detail`).
fn booked(p: &mut Persisted, inv: &Inventory, pre: Option<(InvSnapshot, Vec<AuditEntry>)>, reason: &'static str, detail: &str) -> (InvSnapshot, Vec<AuditEntry>) {
    let change = crate::persist::take_inventory_change(p, inv, reason);
    let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    if let Some((_, rows)) = &change {
        audit.extend(rows.iter().cloned().map(|mut r| {
            r.detail = detail.to_owned();
            r
        }));
    }
    let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(inv));
    (snap, audit)
}

/// Store answers: inbox loads, recipient lookups (then the send itself), collect / return results.
#[allow(clippy::too_many_arguments)]
fn finish_jobs(
    time: Res<Time>,
    store: Option<Res<Store>>,
    sw: Option<Res<Switches>>,
    offices: Res<PostOffices>,
    clock: Option<Res<crate::clock::GameClock>>,
    untradeable: Option<Res<Untradeable>>,
    mut ids: ResMut<MailIds>,
    mut senders: Senders,
    mut players: Query<PostBody>,
) {
    let Some(store) = store.as_deref() else { return };
    let t = time.elapsed_secs();
    let sw = Switches::of(sw.as_deref());
    let empty = Untradeable::default();
    let bound = untradeable.as_deref().unwrap_or(&empty);
    let scale = clock.as_ref().map_or(crate::clock::SCALE.get(), |c| c.scale);
    for mut body in &mut players {
        let Some(mut post) = body.post.take() else { continue };
        let jobs = std::mem::take(&mut *post.jobs.lock().unwrap_or_else(|e| e.into_inner()));
        let mut keep = vec![];
        let at_post = here(&offices, body.pos, body.world);
        let who = body.name.map(|n| n.0.clone()).unwrap_or_default();
        let mut list: Option<String> = None;
        let mut inv_changed = false;
        for job in jobs {
            match job {
                Job::Inbox(rx) => match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => keep.push(Job::Inbox(rx)),
                    Ok(Ok(rows)) => {
                        post.inbox = rows;
                        list = Some(String::new());
                    }
                    Ok(Err(e)) => {
                        error!("owlpost: loading {who}'s inbox failed: {e:#}");
                        list = Some("the owls are confused; try again".into());
                    }
                    Err(_) => {}
                },
                Job::Lookup(send, rx) => match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => keep.push(Job::Lookup(send, rx)),
                    Ok(Ok(found)) => {
                        let why = send_letter(&mut body, &send, found, at_post, scale, t, bound, sw, store, &mut ids);
                        inv_changed |= why.is_empty();
                        list = Some(why);
                    }
                    Ok(Err(e)) => {
                        error!("owlpost: recipient lookup failed: {e:#}");
                        list = Some("the owls are confused; try again".into());
                    }
                    Err(_) => {}
                },
                Job::Collect(m, rx) => match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => keep.push(Job::Collect(m, rx)),
                    Ok(Ok(true)) => {
                        post.busy.remove(&m.id);
                        post.inbox.retain(|x| x.id != m.id);
                        info!("owlpost: {who} collected letter {} from {} ({} g, {} stack(s), COD {})", m.id, m.sender_name, m.gold, m.items.len(), m.cod);
                        list = Some(String::new());
                    }
                    other => {
                        // The letter was gone (or the write failed): the parcel goes back out of the bag.
                        post.busy.remove(&m.id);
                        post.inbox.retain(|x| x.id != m.id);
                        error!("owlpost: {who}'s collect of letter {} was not stored ({other:?}); undoing it", m.id);
                        close_parcel(&mut body.inv, &m);
                        inv_changed = true;
                        list = Some("that letter is no longer here".into());
                    }
                },
                Job::Return(id, rx) => match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => keep.push(Job::Return(id, rx)),
                    Ok(r) => {
                        post.busy.remove(&id);
                        post.inbox.retain(|x| x.id != id);
                        list = Some(if matches!(r, Ok(true)) { String::new() } else { "that letter is no longer here".into() });
                    }
                    Err(_) => {}
                },
            }
        }
        post.jobs.lock().unwrap_or_else(|e| e.into_inner()).extend(keep);
        if let Ok((mut tx, mut inv_tx, _)) = senders.get_mut(body.sp.link) {
            if inv_changed {
                inv_tx.send::<ReliableChannel>(body.inv.sync());
            }
            if let Some(why) = list {
                tx.send::<ReliableChannel>(list_of(&post, at_post, &why));
            }
        }
    }
}

/// The recipient is known: re-check, take the parcel, write the letter. `""` = sent.
#[allow(clippy::too_many_arguments)]
fn send_letter(body: &mut PostBodyItem, send: &MailSend, found: Option<Recipient>, at_post: bool, scale: f32, t: f32, bound: &Untradeable, sw: Switches, store: &Store, ids: &mut MailIds) -> String {
    let Some((to_id, to_account, to_name, waiting)) = found else { return "no student of that name".into() };
    let Some(p) = body.persisted.as_deref_mut() else { return "?".into() };
    if to_id == p.character_id {
        return "you can't write to yourself".into();
    }
    if waiting >= INBOX_MAX.get() {
        return format!("{to_name}'s owl is overloaded");
    }
    if !at_post {
        return "letters are sent from the Owlery or the Post Office".into();
    }
    let playtime_h = (p.playtime_s(t) / 3600.0) as f32;
    let free = crate::groups::post_free(p.character_id, to_id);
    if let Err(why) = check_send_with(&body.inv, send, playtime_h, |id| bound.allows(id, sw), free) {
        return why;
    }
    let unix = now();
    let id = ids.mint();
    let pre = crate::persist::take_inventory_change_as(p, &body.inv, None);
    let items = take_parcel_with(&mut body.inv, send, free);
    let (_, post) = send_cost_with(send, free);
    let deliver_at = unix + delivery_s(DELIVERY_GAME_MIN.get(), scale);
    let row = MailRow {
        id,
        sender_id: Some(p.character_id),
        sender_name: body.name.map(|n| n.0.clone()).unwrap_or_default(),
        recipient_id: to_id,
        kind: "letter".into(),
        text: send.text.chars().take(MAIL_MAX_TEXT).collect(),
        gold: send.gold,
        cod: send.cod,
        postage: post,
        items,
        sent_at: unix,
        deliver_at,
        expires_at: deliver_at + (EXPIRY_DAYS.get() as f64 * 86_400.0) as i64,
    };
    let (snap, audit) = booked(p, &body.inv, pre, "mail", &format!("mail {id} to {to_id}"));
    let (account, character) = (p.account_id, p.character_id);
    let who = row.sender_name.clone();
    // §9 gold sellers: galleons for nothing to another account are flagged (not blocked).
    if send.gold >= 50 && send.items.is_empty() && to_account != account {
        crate::cheats::note(&who, crate::cheats::Check::TradeFlag, &format!("{} g by owl to {to_name}", send.gold));
    }
    info!("owlpost: {who} sends letter {id} to {to_name} ({} g, {} stack(s), COD {}, postage {post} g), arriving in {} s", row.gold, row.items.len(), row.cod, deliver_at - unix);
    let op = MailOp::Send(row);
    store.exec(move |r| match r.commit_mail(account, character, Some((&snap, &audit)), &op, now()) {
        Ok(true) => {}
        other => error!("store: owl post send failed: {other:?}"),
    });
    String::new()
}

/// Every few seconds: owls that arrived for online players (HL's notification), and the expiry sweep.
fn notices(
    time: Res<Time>,
    store: Option<Res<Store>>,
    clock: Option<Res<crate::clock::GameClock>>,
    mut state: Local<(f32, f32, Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(i64, String)>>>>>)>,
    mut senders: Senders,
    players: Query<(&Persisted, &ServerPlayer)>,
) {
    let Some(store) = store.as_deref() else { return };
    if !enabled() {
        return;
    }
    let t = time.elapsed_secs();
    if let Some(rx) = state.2.take() {
        let got = rx.lock().map(|r| r.try_recv()).map_err(|_| ());
        match got {
            Ok(Err(mpsc::TryRecvError::Empty)) => state.2 = Some(rx),
            Ok(Ok(Ok(arrived))) => {
                for (character, from) in arrived {
                    if let Some((_, sp)) = players.iter().find(|(p, _)| p.character_id == character)
                        && let Ok((_, _, mut tx)) = senders.get_mut(sp.link)
                    {
                        tx.send::<ReliableChannel>(MailArrived { from });
                    }
                }
            }
            Ok(Ok(Err(e))) => error!("owlpost: arrival check failed: {e:#}"),
            _ => {}
        }
    }
    if t >= state.0 && state.2.is_none() {
        state.0 = t + NOTICE_EVERY_S;
        let online: Vec<i64> = players.iter().filter(|(p, _)| !p.frozen).map(|(p, _)| p.character_id).collect();
        if !online.is_empty() {
            state.2 = Some(Mutex::new(store.call(move |r| r.mail_due(&online, now()))));
        }
    }
    if t >= state.1 {
        state.1 = t + SWEEP_EVERY_S;
        let scale = clock.as_ref().map_or(crate::clock::SCALE.get(), |c| c.scale);
        let unix = now();
        let deliver_at = unix + delivery_s(DELIVERY_GAME_MIN.get(), scale);
        store.save("owl post expiry", move |r| {
            let n = r.expire_mail(deliver_at, unix, unix - PRUNE_AFTER_S)?;
            if n > 0 {
                info!("owlpost: {n} uncollected letter(s) went back to their senders");
            }
            Ok(())
        });
    }
}

pub struct OwlPostPlugin {
    pub db: Option<std::path::PathBuf>,
    pub origin: [f32; 3],
}

impl Plugin for OwlPostPlugin {
    fn build(&self, app: &mut App) {
        let offices = self.db.as_deref().map(|db| PostOffices::load(db, self.origin)).unwrap_or_default();
        if enabled() {
            info!("owlpost: on; {} post office(s): {}", offices.0.len(), offices.0.iter().map(|o| o.0.as_str()).collect::<Vec<_>>().join(", "));
        } else {
            info!("owlpost: off (OPENHL_OWLPOST=0)");
        }
        app.insert_resource(offices).init_resource::<MailIds>().add_systems(Update, (ensure_postbox, handle_requests, finish_jobs, notices).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bag(money: u32, items: &[(&str, u32)]) -> Inventory {
        Inventory { money, items: crate::trade::stacks(items), ..Default::default() }
    }

    fn letter(to: &str, items: &[(&str, u32)], gold: u32, cod: u32) -> MailSend {
        MailSend { to: to.into(), text: "hello".into(), items: crate::trade::stacks(items), gold, cod }
    }

    /// Fun pass 2: owl orders cost the goods, a 10 % surcharge and a letter's postage, and go to the
    /// cheapest Hogsmeade shop that has them.
    #[test]
    fn owl_orders_cost_more_than_the_counter() {
        assert_eq!(order_fee(40), 4 + 3, "10 % of 40 g, plus 2 g a letter and 1 g a stack");
        assert_eq!(order_fee(1), 1 + 3, "rounded up");
        assert_eq!(order_fee(0), 3);
        assert_eq!(parse_order("Mallowsweet_Seed 2"), Some(("Mallowsweet_Seed".into(), 2)));
        assert_eq!(parse_order("Recipe_Maxima"), Some(("Recipe_Maxima".into(), 1)));
        assert_eq!(parse_order("Recipe_Maxima x"), None);
        assert_eq!(parse_order("Recipe_Maxima 0"), None);
        assert_eq!(parse_order(""), None);
        let cost = |s: &str| match s {
            "TimothyTeasdale" => Some(80),
            "FlorenceGreen" => Some(70),
            _ => None,
        };
        assert_eq!(pick_shop(&["PercivalPippin", "TimothyTeasdale", "FlorenceGreen"], cost), Some(("FlorenceGreen".into(), 70)));
        assert_eq!(pick_shop(&["PercivalPippin"], cost), None);
        assert!(ORDER_SHOPS.get().split(',').all(|s| crate::quests::commissions::shop(s).1.starts_with("HM_")), "Hogsmeade's shops");
    }

    #[test]
    fn sending_rules() {
        let bound = Untradeable::default();
        let ok = |id: &str| bound.allows(id, Switches::ON);
        let inv = bag(40, &[("Spider_Fang", 5), (shared::inventory::FLOO_POWDER_ID, 3)]);
        assert!(check_send(&inv, &letter("Bea", &[("Spider_Fang", 2)], 10, 0), 10.0, ok).is_ok());
        // Floo Powder never travels by owl (owner decision §11.1 #10); the Stage A escape allows it.
        assert_eq!(check_send(&inv, &letter("Bea", &[(shared::inventory::FLOO_POWDER_ID, 1)], 0, 0), 10.0, ok), Err("Floo Powder can't be traded".into()));
        assert!(check_send(&inv, &letter("Bea", &[(shared::inventory::FLOO_POWDER_ID, 1)], 0, 0), 10.0, |id| bound.allows(id, Switches::OFF)).is_ok());
        // Anti-RMT: a fresh character can't post galleons, and is told when they unlock (goods go now).
        assert_eq!(check_send(&inv, &letter("Bea", &[], 5, 0), 1.0, ok), Err(format!("galleons can be sent by owl after {} hours of play (1.0 h so far); goods can be sent now", GOLD_MIN_PLAYTIME_H.get())));
        assert!(check_send(&inv, &letter("Bea", &[("Spider_Fang", 1)], 0, 0), 1.0, ok).is_ok(), "goods only: fine before the hours");
        assert_eq!(check_send(&inv, &letter("Bea", &[], 0, 5), 10.0, ok), Err("Cash on Delivery needs a parcel".into()));
        assert_eq!(check_send(&inv, &letter("Bea", &[("Spider_Fang", 9)], 0, 0), 10.0, ok), Err("you don't carry that".into()));
        assert_eq!(check_send(&inv, &letter("Bea", &[("Spider_Fang", 1)], 38, 0), 10.0, ok), Err("not enough galleons for that and the postage".into()));
        let mut long = letter("Bea", &[], 0, 0);
        long.text = "x".repeat(MAIL_MAX_TEXT + 1);
        assert_eq!(check_send(&inv, &long, 10.0, ok), Err("that letter is too long".into()));
        assert_eq!(check_send(&inv, &letter("", &[], 0, 0), 10.0, ok), Err("to whom?".into()));
        // Paying Cash on Delivery is sending galleons: the same playtime rule on the recipient.
        let need = GOLD_MIN_PLAYTIME_H.get();
        if shared::social::env_on("OPENHL_COD_GOLD_GATE") {
            assert_eq!(cod_gate(500, 0.5), Err(format!("Cash on Delivery is paid in galleons, which can be sent after {need} hours of play (0.5 h so far); send the letter back or collect it then")));
        }
        assert!(cod_gate(0, 0.5).is_ok(), "a parcel without COD: fine at once");
        assert!(cod_gate(500, need).is_ok());
        // The parcel, the gold and the postage leave together, through the ledger.
        let mut inv = inv;
        let items = take_parcel(&mut inv, &letter("Bea", &[("Spider_Fang", 2)], 10, 0));
        assert_eq!((items, inv.money, inv.qty("Spider_Fang")), (vec![("Spider_Fang".to_owned(), 2)], 40 - 10 - 3, 3));
        let mut led = inv.ledger.peek();
        led.sort();
        assert_eq!(led, vec![("mail".to_string(), -10), ("postage".to_string(), -3)]);
    }

    #[test]
    fn parcels_open_and_close() {
        let m = MailRow { items: vec![("Spider_Fang".into(), 2)], gold: 4, cod: 30, kind: "letter".into(), ..Default::default() };
        let mut poor = bag(10, &[]);
        assert_eq!(open_parcel(&mut poor, &m), Err("not enough galleons for the Cash on Delivery"));
        assert_eq!(poor.money, 10);
        let mut inv = bag(50, &[]);
        open_parcel(&mut inv, &m).unwrap();
        assert_eq!((inv.money, inv.qty("Spider_Fang")), (24, 2));
        close_parcel(&mut inv, &m);
        assert_eq!((inv.money, inv.qty("Spider_Fang")), (50, 0), "undone exactly");
        assert_eq!(delivery_s(60.0, 0.5), 120);
        assert_eq!(delivery_s(60.0, 1.0), 60);
        assert!(delivery_s(60.0, 0.0) > 0, "a paused clock still delivers");
    }

    #[test]
    fn offices_need_the_overland_and_reach() {
        let o = PostOffices(vec![("HOG_Owlery".into(), Vec3::new(10.0, 0.0, 0.0))]);
        assert!(o.at(Some(Vec3::new(15.0, 0.0, 0.0))));
        assert!(!o.at(Some(Vec3::new(40.0, 0.0, 0.0))));
        assert!(!o.at(None));
    }

    /// The plugin's systems initialise and run together in a World (B0001), with a real store.
    #[test]
    fn owlpost_systems_initialise() {
        let (store, _thread) = Store::spawn(Box::new(crate::store::sqlite::SqliteRepo::memory().unwrap()));
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(store).add_plugins(OwlPostPlugin { db: None, origin: [0.0; 3] });
        for _ in 0..3 {
            app.update();
        }
    }
}
