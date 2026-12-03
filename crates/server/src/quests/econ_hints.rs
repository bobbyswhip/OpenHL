//! Guidance pass (docs/design/fun-review.md backlog 1): "What next?" knows the economy.
//!
//! [`hints`] turns one player's economy facts ([`Facts`]) into guide suggestions: hungry or
//! unbrushed beasts and by-products ready, pots / brews / generators / offspring done, Room of
//! Requirement rent due, owls waiting, commissions the bag can fill, house-project needs carried,
//! Market Day, and for Years 1-2 barred from Hogsmeade the Owlery's Owl Post and Exchange.
//! [`gather`] builds the facts from the economy's own state ([`crate::gathering::Crafting`], the owl
//! inbox, the commission [`Board`], the house [`Projects`]) every `quests.suggest_every_s` and keeps
//! them on the player ([`EconHints`]); `guide::suggest` places them after the class and the happening.
//!
//! Escape: `OPENHL_GUIDE_ECONOMY=0` (the guide as before: no economy suggestions).

use std::{
    collections::HashMap,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use shared::{net::PlayerWorld, quests::Suggestion};

use super::commissions::Board;
use crate::{ServerPlayer, persist::Persisted, school::house::Projects, store::Store};

/// `OPENHL_GUIDE_ECONOMY=0`: the guide never suggests economy chores.
pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_GUIDE_ECONOMY")
}

/// rc154: an open order for a potion points its brewer at it and a gatherer carrying one of its ingredients at the
/// Exchange (`OPENHL_GUIDE_POTION_ORDERS=0`: only a player carrying the potion hears of the order, rc153).
pub fn potion_order_hints() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_GUIDE_POTION_ORDERS"))
}

/// rc158: a student who has fought and carries no Wiggenweld (from Year 3 no Maxima or Edurus either) hears that another
/// student sells it on the Exchange at or under the shops' price (`OPENHL_GUIDE_POTION_SELLERS=0`: no such line, rc157).
pub fn potion_seller_hints() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_GUIDE_POTION_SELLERS"))
}

/// rc158: the combat potions [`potion_seller_hints`] looks for, and the Year a student starts wanting each (HL's Year 3
/// Potions teaches Maxima and Edurus; the T3 dungeons expect Year 3).
pub const FIGHT_POTIONS: [(&str, u8); 3] = [("WoundCleaning", 1), ("Maxima", 3), ("Edurus", 3)];

/// rc158: [`Facts::potion_offers`] from the Exchange's open sell orders of other accounts than `account` and the shops'
/// prices (`shop`: the cheapest shop price of an item, `None` where no shop sells it).
pub fn potion_offers(year: u8, carried: &HashMap<String, u32>, account: Option<i64>, asks: &[(i64, String, u32)], shop: &dyn Fn(&str) -> Option<u32>) -> Vec<(String, String, u32, Option<u32>)> {
    let mut out = vec![];
    for (id, from_year) in FIGHT_POTIONS {
        let have = carried.iter().filter(|(i, _)| shared::inventory::base_item(i) == id).map(|(_, n)| *n).sum::<u32>();
        if year < from_year || have > 0 {
            continue;
        }
        let cap = shop(id);
        let Some(ask) = asks.iter().filter(|(a, i, p)| Some(*a) != account && i == id && cap.is_none_or(|c| *p <= c)).map(|(_, _, p)| *p).min() else { continue };
        out.push((id.to_owned(), super::model::item_label(id), ask, cap));
    }
    out
}

/// rc155: a guide line follows the state under it: a character's owls are recounted as soon as their post box changes
/// (a collect, a list), and a player's economy lines are rebuilt, and the guide re-sent, as soon as their finished jobs,
/// bag, purse or owl count change (`OPENHL_GUIDE_FRESH=0`: rc154, a recount every [`OWL_CHECK_S`] and a rebuild every
/// `quests.suggest_every_s`, so "1 owl is waiting" stayed up to 30 s after the collect).
pub fn fresh_guide() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_GUIDE_FRESH"))
}

/// rc80: under the soft Hogsmeade rule (`school.hogsmeade_hard_bar` false) the hints don't call the shops shut
/// (`OPENHL_SOFT_BAR_HINTS=0`: rc79's lines, the owl-order route on every school day).
pub fn soft_bar_hints() -> bool {
    shared::social::env_on("OPENHL_SOFT_BAR_HINTS")
}

/// At most this many economy suggestions at once (quests keep room in the guide's six).
pub const MAX_HINTS: usize = 3;
/// Rent counts as due this long before it lapses (real s).
pub const RENT_WARN_S: i64 = 6 * 3600;
/// How often each online character's owl inbox is counted (real s).
pub const OWL_CHECK_S: f32 = 30.0;

/// A commission on today's board, as the guide needs it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Order {
    pub shop: String,
    pub item: String,
    pub label: String,
    /// Units still wanted.
    pub open: u32,
    pub at: Option<Vec3>,
    /// rc124: the shop's closed line while its keeper sleeps (`commissions::closed_text`).
    pub closed: Option<String>,
    /// First-hour pass: a hamlet's shop (`commissions::hamlet`), open to Years 1-2 any day.
    pub hamlet: bool,
}

/// One player's economy, as plain data.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub now: i64,
    pub year: u8,
    /// Timed jobs: (slot, kind, item, ready_at). Kinds: grow, brew, gen, breed.
    pub jobs: Vec<(String, String, String, i64)>,
    /// Owned beasts: (fed for this cycle, brushed for this cycle, by-products due).
    pub beasts: Vec<(bool, bool, bool)>,
    /// The Room of Requirement plot's rent paid until (`None`: no plot).
    pub rent_until: Option<i64>,
    /// Delivered letters waiting at a post office.
    pub owls: u32,
    pub carried: HashMap<String, u32>,
    pub orders: Vec<Order>,
    /// Your house's project: (title, [(item, units still needed)]).
    pub project: Option<(String, Vec<(String, u32)>)>,
    pub market_day: bool,
    /// rc159: the goblins' tax in force is not below the usual (Goblin Unrest), so Market Day lowers nothing.
    pub market_tax_up: bool,
    /// Why Hogsmeade's shops would refuse this student now (`None`: they'd serve).
    pub hogsmeade_barred: Option<&'static str>,
    pub inside_room: bool,
    // Waypoints.
    pub room_door: Option<Vec3>,
    pub chest: Option<Vec3>,
    pub owlery: Option<Vec3>,
    /// rc123: the post office nearest the player (Overland), where waiting owls are collected too.
    pub owl_post: Option<(&'static str, Vec3)>,
    pub plaza: Option<Vec3>,
    /// A greenhouse station's position by id (for `pot:<id>:` / `brew:<id>` jobs).
    pub stations: HashMap<u64, Vec3>,
    /// rc78: galleons carried, the cheapest title not yet owned (`sinks`), and Tomes and Scrolls' door.
    pub money: u32,
    pub next_title: Option<(String, u32)>,
    pub titles_at: Option<Vec3>,
    /// rc98: the craft trained most and its next tier (`crafts::guide_line`): (text, why).
    pub craft_tier: Option<(String, String)>,
    /// rc154: today's open potion orders: (index into `orders`, the potion's ingredients as (item, name), this student
    /// knows its recipe).
    pub potion_orders: Vec<(usize, Vec<(String, String)>, bool)>,
    /// rc158: for a student who has fought, the combat potions they carry none of that another student sells on the
    /// Exchange at or under the shops' price, best first: (potion, name, the student's ask, the cheapest shop's price).
    pub potion_offers: Vec<(String, String, u32, Option<u32>)>,
}

/// On a player: the economy suggestions of the last [`gather`].
#[derive(Component, Default, Clone, Debug, PartialEq)]
pub struct EconHints(pub Vec<Suggestion>);

/// rc168-gather: on a player holding gathered goods a shop buys by owl (`owlpost.shop_sales`) while today's buy-back
/// still pays for them: the nearest owl office that takes the sale, and whether they stand at one (the guide's
/// "Sell at the Owlery", `super::guide::sell_lead`). `None`: nothing to sell by owl now.
#[derive(Component, Default, Clone, Copy, Debug, PartialEq)]
pub struct SellLead(pub Option<(Vec3, bool)>);

/// rc168-gather: HL `ItemType`s the sell lead counts as gathered goods (no potions or drops carried from elsewhere).
pub const GATHERED_TYPES: [&str; 3] = ["Forageable", "PlantByProduct", "Resource"];

/// rc168-gather: the owl office nearest `feet` that takes a sale by owl, and whether `feet` stand at it.
pub fn sell_spot(offices: &[(String, Vec3)], feet: Vec3, post_office: bool) -> Option<(Vec3, bool)> {
    let at = offices.iter().filter(|(id, _)| crate::economy::exchange::sends_orders(id, post_office)).map(|(_, p)| *p).min_by(|a, b| a.distance(feet).total_cmp(&b.distance(feet)))?;
    Some((at, at.distance(feet) <= crate::owlpost::RANGE_M.get()))
}

fn sug(text: String, why: String, at: Option<Vec3>) -> Suggestion {
    Suggestion { text, why, at, quest: None }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// The station a job's slot names (`pot:<id>:<size>`, `brew:<id>`), if any.
fn station_of(slot: &str) -> Option<u64> {
    let rest = slot.strip_prefix("pot:").or_else(|| slot.strip_prefix("brew:"))?;
    rest.split(':').next()?.parse().ok()
}

/// The economy suggestions for these facts, most pressing first (at most [`MAX_HINTS`]).
pub fn hints(f: &Facts) -> Vec<Suggestion> {
    let mut out = vec![];
    // Where the Room's chores are done: inside it, else its door.
    let room = if f.inside_room { None } else { f.room_door };
    let room_why = |what: &str| if f.inside_room { what.to_owned() } else { format!("{what}: in the Room of Requirement") };
    // rc76 (launch audit A5): while the Room of Requirement is closed its chores (beasts, rent, generators)
    // can't be done, so they are no "What next?" (`OPENHL_HIDE_CLOSED_ROOM=0`: shown anyway, rc75).
    let room_open = shared::ror::enabled() || !shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM");
    // Beasts first: a hungry beast stops producing. rc124: with the Room closed they are cared for anywhere
    // (`vivarium.care_outside_room`).
    let outside = crate::vivarium::care_outside_room();
    let beasts_due = room_open || outside;
    let beast_why = |what: &str| if outside { (what.to_owned(), None) } else { (room_why(what), room) };
    let hungry = if beasts_due { f.beasts.iter().filter(|b| !b.0).count() as u32 } else { 0 };
    let unbrushed = if beasts_due { f.beasts.iter().filter(|b| b.0 && !b.1).count() as u32 } else { 0 };
    let ready = if beasts_due { f.beasts.iter().filter(|b| b.0 && b.1 && b.2).count() as u32 } else { 0 };
    let chore = if hungry > 0 {
        Some((format!("Feed your beasts ({} hungry)", hungry), "Creature Feed or Mallowsweet; a hungry beast makes nothing"))
    } else if unbrushed > 0 {
        Some((format!("Brush your beasts ({} need it)", unbrushed), "Brushed beasts give their by-products"))
    } else if ready > 0 {
        Some((format!("Collect by-products from {}", plural(ready, "beast", "beasts")), if outside { "Ready to collect" } else { "Ready in the Vivarium" }))
    } else {
        None
    };
    if let Some((text, why)) = chore {
        let (why, at) = beast_why(why);
        out.push(sug(text, why, at));
    }
    // Rent before the plot lapses.
    if let Some(until) = f.rent_until.filter(|_| room_open)
        && until <= f.now + RENT_WARN_S
    {
        let why = if until <= f.now { "Rent is overdue: your pots have stopped growing".to_owned() } else { format!("Due in {} h", ((until - f.now) as f32 / 3600.0).ceil()) };
        out.push(sug("Pay your Room of Requirement plot's rent".into(), room_why(&why), room));
    }
    // Finished jobs, grouped by kind.
    let done: Vec<&(String, String, String, i64)> = f.jobs.iter().filter(|j| j.3 <= f.now && j.1 != "node").collect();
    for (kind, text) in [("grow", "Harvest your pots"), ("brew", "Collect your potions"), ("gen", "Collect from your generators"), ("breed", "A new beast is ready")] {
        if !room_open && matches!(kind, "gen" | "breed") {
            continue;
        }
        let of: Vec<&&(String, String, String, i64)> = done.iter().filter(|j| j.1 == kind).collect();
        let Some(first) = of.first() else { continue };
        let at = station_of(&first.0).and_then(|s| f.stations.get(&s).copied()).or(if station_of(&first.0).is_none() { room } else { None });
        let what = if of.len() == 1 { super::model::item_label(&first.2) } else { format!("{} ready", of.len()) };
        let why = if station_of(&first.0).is_some() { format!("{what} at the greenhouse or potion station") } else { room_why(&what) };
        out.push(sug(text.into(), why, at));
    }
    // Owls.
    if f.owls > 0 {
        let (name, at) = f.owl_post.map_or(("the Owlery", f.owlery), |(n, p)| (n, Some(p)));
        out.push(sug(format!("{} waiting at {name}", plural(f.owls, "owl is", "owls are")), "Collect them at the Owlery or the Post Office (open the Owl Post)".into(), at));
    }
    // Commissions the bag can fill (largest share first).
    let mut fills: Vec<(u32, &Order)> = f.orders.iter().filter(|o| o.open > 0).filter_map(|o| f.carried.get(&o.item).copied().filter(|n| *n > 0).map(|n| (n.min(o.open), o))).collect();
    fills.sort_by_key(|f| std::cmp::Reverse(f.0));
    if let Some((n, o)) = fills.first() {
        let why = match (f.hogsmeade_barred.filter(|_| !o.hamlet), &o.closed) {
            (Some(why), _) => format!("You carry {n} of the {} they want; the shop won't serve you yet ({why})", o.open),
            // rc124: not "press C at the counter" while the shopkeeper sleeps.
            (None, Some(shut)) => format!("You carry {n} of the {} they want. {shut}", o.open),
            (None, None) => format!("You carry {n} of the {} they want: press C at the counter", o.open),
        };
        out.push(sug(format!("{} wants {}", o.shop, o.label), why, o.at));
    } else if potion_order_hints() {
        // rc154: rc153's potion order on the board, heard of by its brewer, and by whoever gathers what it takes.
        let open = |k: &usize| f.orders.get(*k).filter(|o| o.open > 0);
        let brew = f.potion_orders.iter().find(|(k, _, known)| *known && open(k).is_some());
        let feed = f.potion_orders.iter().filter(|(k, _, known)| !*known && open(k).is_some()).find_map(|(k, inputs, _)| inputs.iter().find(|(i, _)| f.carried.get(i).is_some_and(|n| *n > 0)).map(|i| (k, i)));
        if let Some((k, inputs, _)) = brew {
            let o = &f.orders[*k];
            let names: Vec<&str> = inputs.iter().map(|(_, n)| n.as_str()).collect();
            // First-hour pass: a Year 1 on a school day heard "press C at the counter" of a village shop shut to them.
            let then = match f.hogsmeade_barred.filter(|_| !o.hamlet) {
                Some(why) => format!("; the shop won't serve you yet ({why})"),
                None => ", then press C at the counter".to_owned(),
            };
            out.push(sug(format!("{} wants {}", o.shop, o.label), format!("Brew it from {}{then}", names.join(", ")), o.at));
        }
        if let Some((k, (_, name))) = feed {
            let o = &f.orders[*k];
            let at = f.owl_post.map(|p| p.1).or(f.owlery);
            out.push(sug(format!("Sell your {name} on the Gringotts Exchange"), format!("{} wants {}, brewed from it", o.shop, o.label), at));
        }
    }
    // rc158: a potion for the next fight, from a student who brewed it.
    if let Some((_, label, ask, shop)) = f.potion_offers.first() {
        let shop = shop.map_or(String::new(), |p| format!("; the apothecary asks {p} g"));
        out.push(sug(format!("A student sells {label} for {ask} g"), format!("On the Gringotts Exchange{shop}"), f.owl_post.map(|p| p.1).or(f.owlery)));
    }
    // House project needs carried.
    if let Some((title, needs)) = &f.project
        && let Some((item, n)) = needs.iter().filter(|(_, open)| *open > 0).find_map(|(i, open)| f.carried.get(i).copied().filter(|n| *n > 0).map(|n| (i, n.min(*open))))
    {
        out.push(sug(format!("Donate {n} {} to {title}", super::model::item_label(item)),"At your house chest in the common room: house points for your house".into(), f.chest));
    }
    // Market Day.
    if f.market_day && f.hogsmeade_barred.is_none() {
        let why = if f.market_tax_up { "Stalls in the Plaza, commissions pay more" } else { "Stalls in the Plaza, lower Exchange tax, commissions pay more" };
        out.push(sug("It's Market Day in Hogsmeade".into(), why.into(), f.plaza));
    }
    // Years 1-2 on a school day: the Owlery is their market.
    if f.year <= 2 && f.hogsmeade_barred.is_some() {
        // Fun pass 2: the shops themselves take owl orders (`owlpost::owl_order`).
        // rc166-walk: the line names the way in without a chat command (the Owl Post page's X, [`EXCHANGE_WAY`]).
        let why = if !typed_lines() {
            "Hogsmeade's shops are shut to you today, but the Gringotts Exchange is open at the Owlery: Owl Post (Esc), then X"
        } else if crate::owlpost::orders_enabled() {
            "Hogsmeade's shops are shut to you today, but they take owl orders at the Owlery (/owl order <item>), and so does the Gringotts Exchange"
        } else {
            "Hogsmeade's shops are shut to you today, but the Gringotts Exchange takes owl orders at the Owlery"
        };
        out.push(sug("Trade by owl at the Owlery".into(), why.into(), f.owlery));
    }
    // rc78: a full purse has something worth buying (`sinks`): a title, else the house banner.
    if let Some((t, p)) = f.next_title.as_ref().filter(|(_, p)| f.money >= p + 250)
        && crate::sinks::titles_enabled()
    {
        out.push(sug(format!("Have \"{t}\" lettered for your nameplate"), format!("{p} g at Tomes and Scrolls (/titles)"), f.titles_at));
    } else if f.money >= 500 && crate::sinks::banner_enabled() {
        out.push(sug("Give to your house's banner".into(), "/banner <n>g at the Owlery or the Post Office: the Daily Prophet names you".into(), f.owlery));
    }
    // rc98: what the next craft tier gives (progression §7.1), last: a goal, never a chore.
    if let Some((text, why)) = &f.craft_tier {
        out.push(sug(text.clone(), why.clone(), None));
    }
    out.truncate(MAX_HINTS);
    out
}

/// rc149 (rc148 audit: in two hours a new student never met beasts, growing or the Exchange, though open to them): on a
/// player, one first step into each such system they haven't tried, that they can take now; `guide::suggest` offers one at a
/// time once the starter chain has nothing left to do (`OPENHL_GUIDE_FIRST_STEPS=0`: none, rc148).
#[derive(Component, Default, Clone, Debug, PartialEq)]
pub struct FirstSteps(pub Vec<Suggestion>);

/// `OPENHL_GUIDE_FIRST_STEPS=0`: no first steps.
pub fn first_steps_on() -> bool {
    shared::social::env_on("OPENHL_GUIDE_FIRST_STEPS")
}

/// What [`first_steps`] reads: for each system, `None` when it was tried or can't be done now.
#[derive(Clone, Debug, Default)]
pub struct FirstFacts {
    /// The nearest den with a beast to rescue now: (its name, centre, metres).
    pub den: Option<(String, Vec3, f32)>,
    /// A seed carried and the nearest potting table: (the seed's name, table, metres).
    pub plant: Option<(String, Vec3, f32)>,
    /// No seed carried: the cheapest seed the shops send by owl that the purse covers: (item id, name, galleons with the owl).
    pub seed_order: Option<(String, String, u32)>,
    /// The most valuable goods carried that the Exchange takes (its name).
    pub sell: Option<String>,
    pub owlery: Option<Vec3>,
}

/// rc166-walk: how the guide names the Exchange: the Owl Post page (Field Guide, Esc) has an X for it.
pub const EXCHANGE_WAY: &str = "Owl Post (Esc), then X";

/// rc166-walk: `OPENHL_GUIDE_TYPED_LINES=1`: guide lines name chat commands again (`/ex`, `/owl order <item>`), as before.
pub fn typed_lines() -> bool {
    std::env::var("OPENHL_GUIDE_TYPED_LINES").is_ok_and(|v| v.trim() == "1")
}

/// The first steps for these facts: a beast to rescue, a seed to plant (or to order), something to sell.
pub fn first_steps(f: &FirstFacts) -> Vec<Suggestion> {
    let mut out = vec![];
    if let Some((name, at, d)) = &f.den {
        out.push(sug(format!("Rescue a {name} with your Nab-Sack"), format!("{d:.0} m away"), Some(*at)));
    }
    if let Some((seed, at, d)) = &f.plant {
        out.push(sug(format!("Plant your {seed}"), format!("At a potting table, {d:.0} m away"), Some(*at)));
    } else if let Some((id, name, cost)) = &f.seed_order
        && typed_lines()
    {
        // rc166-walk: an owl order has no screen (only `/owl order`), so the line is left out unless typed lines are on.
        out.push(sug(format!("Order a {name} by owl"), format!("/owl order {id} at the Owlery, {cost} g"), f.owlery));
    }
    if let Some(name) = &f.sell {
        let why = if typed_lines() { "/ex at the Owlery".to_owned() } else { format!("At the Owlery: {EXCHANGE_WAY}") };
        out.push(sug(format!("Sell your {name} on the Gringotts Exchange"), why, f.owlery));
    }
    out
}

/// One online character's inbox count in flight.
type OwlCount = Mutex<mpsc::Receiver<anyhow::Result<usize>>>;

/// The owl inbox counts, by character id (refreshed every [`OWL_CHECK_S`]).
#[derive(Resource, Default)]
pub struct OwlCounts {
    pub by_char: HashMap<i64, u32>,
    pending: HashMap<i64, OwlCount>,
    next: f32,
    /// rc155: characters whose post box changed while their count was in flight (counted again when it lands).
    again: std::collections::HashSet<i64>,
}

/// Counts each online character's delivered letters off-thread: all of them every [`OWL_CHECK_S`], and (rc155,
/// [`fresh_guide`]) one character whenever their post box changes.
pub fn count_owls(time: Res<Time<Real>>, store: Option<Res<Store>>, mut counts: ResMut<OwlCounts>, players: Query<(&Persisted, Option<Ref<crate::owlpost::PostBox>>), With<ServerPlayer>>) {
    if !enabled() || !crate::owlpost::enabled() {
        return;
    }
    let mut got = vec![];
    counts.pending.retain(|c, rx| match rx.get_mut().map(|r| r.try_recv()) {
        Ok(Err(mpsc::TryRecvError::Empty)) => true,
        Ok(Ok(Ok(n))) => {
            got.push((*c, n as u32));
            false
        }
        _ => false,
    });
    for (c, n) in got {
        counts.by_char.insert(c, n);
    }
    let t = time.elapsed_secs();
    let Some(store) = store.as_deref() else { return };
    let due = if t >= counts.next {
        counts.next = t + OWL_CHECK_S;
        let online: Vec<i64> = players.iter().filter(|p| !p.0.frozen).map(|p| p.0.character_id).collect();
        counts.by_char.retain(|c, _| online.contains(c));
        online
    } else if fresh_guide() {
        let pending = &counts.pending;
        players.iter().filter(|(p, post)| !p.frozen && (post.as_ref().is_some_and(|b| b.is_changed()) || (counts.again.contains(&p.character_id) && !pending.contains_key(&p.character_id)))).map(|p| p.0.character_id).collect()
    } else {
        return;
    };
    for c in due {
        if counts.pending.contains_key(&c) {
            if fresh_guide() {
                counts.again.insert(c);
            }
            continue;
        }
        counts.again.remove(&c);
        let now = crate::store::now();
        counts.pending.insert(c, Mutex::new(store.call(move |r| r.load_inbox(c, now).map(|v| v.iter().filter(|m| m.deliver_at <= now).count()))));
    }
}

/// rc123: the post office ([`crate::owlpost::PostOffices`]) nearest these Overland feet, by name (rc122: at
/// the Hogsmeade Post Office the guide sent the player to the castle's Owlery).
fn nearest_post(offices: &[(String, Vec3)], feet: Option<Vec3>) -> Option<(&'static str, Vec3)> {
    let feet = feet?;
    offices.iter().min_by(|a, b| a.1.distance(feet).total_cmp(&b.1.distance(feet))).map(|(id, p)| (if id.starts_with("HOG_") { "the Owlery" } else { "the Post Office" }, *p))
}

/// The world facts [`gather`] reads (references into the server's resources).
#[derive(bevy::ecs::system::SystemParam)]
pub struct EconWorld<'w> {
    board: Option<Res<'w, Board>>,
    projects: Option<Res<'w, Projects>>,
    owls: Res<'w, OwlCounts>,
    school: Option<Res<'w, crate::school::SchoolData>>,
    settings: Option<Res<'w, crate::school::SchoolSettings>>,
    clock: Option<Res<'w, crate::clock::GameClock>>,
    dungeons: Option<Res<'w, crate::dungeons::DungeonPoints>>,
    keys: Option<Res<'w, crate::flykeys::FlyingKeys>>,
    places: Option<Res<'w, crate::gathering::Placements>>,
    offices: Option<Res<'w, crate::owlpost::PostOffices>>,
    pop: Option<Res<'w, crate::population::Population>>,
    events: Option<Res<'w, super::happenings::MarketEvents>>,
    first: FirstWorld<'w>,
    /// rc168-gather: today's buy-back (the sell lead ends once it would pay nothing).
    daily: Option<ResMut<'w, crate::economy::EconomyDaily>>,
}

/// rc149: what [`FirstFacts`] read.
#[derive(bevy::ecs::system::SystemParam)]
pub struct FirstWorld<'w> {
    beasts: Option<Res<'w, crate::beasts::Beasts>>,
    cat: Option<Res<'w, crate::gathering::CraftCatalog>>,
    items: Option<Res<'w, crate::inventory::ItemCatalog>>,
    vendors: Option<Res<'w, crate::inventory::VendorCatalogRes>>,
    market: Option<Res<'w, crate::economy::exchange::Market>>,
    /// rc158: the shops' living lines (what a potion costs at the counter now).
    stock: Option<Res<'w, crate::economy::stock::ShopStock>>,
    untradeable: Option<Res<'w, crate::trade::Untradeable>>,
    sw: Option<Res<'w, crate::economy::Switches>>,
}

impl FirstWorld<'_> {
    /// One player's [`FirstFacts`] (`feet`: in the Overland).
    fn facts(&self, book: &super::model::Book, craft: Option<&crate::gathering::Crafting>, inv: Option<&crate::inventory::Inventory>, account: Option<i64>, feet: Option<Vec3>, night: bool, places: Option<&crate::gathering::Placements>, owlery: Option<Vec3>) -> FirstFacts {
        let mut f = FirstFacts { owlery, ..default() };
        let (Some(cat), Some(inv)) = (self.cat.as_deref(), inv) else { return f };
        // Beasts: no Year gate on a rescue (Howin's work waits for Year 3); a den whose beast is out now and can be bagged.
        if book.counter("capture") == 0
            && craft.is_none_or(|c| c.beasts.is_empty())
            && let (Some(b), Some(feet)) = (self.beasts.as_deref(), feet)
        {
            let ok = |sp: &&str| cat.creatures.get(*sp).is_some_and(|r| r.capturable && !r.only_kneeling) && crate::beasts::spec(sp).is_some_and(|s| night || !s.night_only);
            f.den = b
                .den_centers()
                .into_iter()
                .filter(|(sp, _)| ok(sp))
                .map(|(sp, at)| (sp, at, at.distance(feet)))
                .min_by(|a, b| a.2.total_cmp(&b.2))
                .map(|(sp, at, d)| (crate::beasts::spec(sp).map_or(sp, |s| s.display).to_owned(), at, d));
        }
        // Growing: a seed carried goes in a potting table's pot; none carried, the shops send one by owl.
        let grown = craft.is_some_and(|c| c.skills.points(shared::crafts::Craft::Herbology) > 0 || c.jobs.values().any(|j| j.kind == "grow"));
        if !grown {
            let carried = inv.items.iter().filter(|s| s.qty > 0 && cat.seeds.contains_key(&s.id)).map(|s| s.id.clone()).min();
            let table = |at: Vec3| places.and_then(|p| p.station_list().filter(|s| s.1 == shared::gathering::StationKind::Potting).map(|s| (s.2, s.2.distance(at))).min_by(|a, b| a.1.total_cmp(&b.1)));
            match (carried, feet) {
                (Some(seed), Some(feet)) => f.plant = table(feet).map(|(at, d)| (super::model::item_label(&seed), at, d)),
                (Some(_), None) => {}
                (None, _) if crate::owlpost::enabled() && crate::owlpost::orders_enabled() => {
                    let shops_s = crate::owlpost::ORDER_SHOPS.get();
                    let shops: Vec<&str> = shops_s.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
                    f.seed_order = self.vendors.as_deref().and_then(|v| {
                        cat.seeds
                            .keys()
                            .filter_map(|seed| shops.iter().filter_map(|s| v.price(s, seed)).min().map(|p| (seed, p + crate::owlpost::order_fee(p))))
                            .filter(|(_, cost)| *cost <= inv.money)
                            .min_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(b.0)))
                            .map(|(seed, cost)| (seed.clone(), super::model::item_label(seed), cost))
                    });
                }
                _ => {}
            }
        }
        // The Exchange (by owl from the Owlery for Years 1-2 on a school day): the most valuable thing carried it takes.
        let traded = book.counter(super::model::TRADE_KEY) > 0 || account.is_some_and(|a| self.market.as_deref().is_some_and(|m| m.orders.values().any(|o| o.account == a)));
        if !traded
            && crate::economy::exchange::enabled()
            && crate::owlpost::enabled()
            && let Some(items) = self.items.as_deref()
        {
            let sw = crate::economy::Switches::of(self.sw.as_deref());
            // Goods only (the owl-order types: ingredients, by-products, potions, seeds), never a worn piece or a reward look.
            let goods_s = crate::owlpost::ORDER_TYPES.get();
            let goods = |id: &str| items.item_type(id).is_some_and(|t| goods_s.split(',').any(|g| g.trim().eq_ignore_ascii_case(&t)));
            let takes = |id: &str| id != shared::inventory::FLOO_POWDER_ID && items.known(id) && goods(id) && !crate::economy::untradeable(id, sw) && self.untradeable.as_deref().is_none_or(|u| u.allows(id, sw));
            f.sell = inv.items.iter().filter(|s| s.qty > 0 && takes(&s.id)).max_by_key(|s| (items.exchange_base(&s.id), std::cmp::Reverse(s.id.clone()))).map(|s| super::model::item_label(&s.id));
        }
        f
    }
}

/// rc155: what one player's economy lines read that changes between rebuilds: their owl count, which jobs are finished,
/// their bag and purse. Order-free (a sum of per-entry hashes), so a `HashMap`'s order doesn't matter.
pub fn stamp(now: i64, owls: u32, craft: Option<&crate::gathering::Crafting>, inv: Option<&crate::inventory::Inventory>) -> u64 {
    use std::hash::{Hash, Hasher};
    let h = |v: &dyn Fn(&mut std::collections::hash_map::DefaultHasher)| {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        v(&mut s);
        s.finish()
    };
    let mut out = h(&|s| (owls, inv.map(|i| i.money)).hash(s));
    for j in craft.into_iter().flat_map(|c| c.jobs.values()) {
        out = out.wrapping_add(h(&|s| (&j.slot, &j.kind, &j.item, j.ready_at <= now).hash(s)));
    }
    for st in inv.into_iter().flat_map(|i| i.items.iter()) {
        out = out.wrapping_add(h(&|s| (1u8, &st.id, st.qty).hash(s)));
    }
    out
}

/// Every `quests.suggest_every_s`: rebuilds each player's [`EconHints`]; rc155 ([`fresh_guide`]): also, in between, the
/// player whose [`stamp`] moved, and their guide is re-sent at once when the lines changed.
#[allow(clippy::type_complexity)]
pub fn gather(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut stamps: Local<HashMap<Entity, u64>>,
    mut w: EconWorld,
    mut players: Query<(Entity, &ServerPlayer, Option<&crate::gathering::Crafting>, Option<&crate::inventory::Inventory>, Option<&crate::school::Student>, Option<&Persisted>, Option<&PlayerWorld>, Option<&EconHints>, &Position, (Option<&mut super::Quester>, Option<&FirstSteps>, Option<&SellLead>, Option<&shared::combat::PlayerId>))>,
) {
    let t = time.elapsed_secs();
    let due = t >= *next;
    if due {
        *next = t + super::SUGGEST_EVERY_S.get();
    }
    let fresh = fresh_guide();
    if !enabled() || !(due || fresh) {
        return;
    }
    let now = crate::store::now();
    // rc155: who to rebuild: everyone when due, else whoever's stamp moved.
    let mut todo = std::collections::HashSet::new();
    for (e, sp, craft, inv, _, pers, ..) in &players {
        if !sp.placed {
            continue;
        }
        let owls = pers.and_then(|p| w.owls.by_char.get(&p.character_id).copied()).unwrap_or(0);
        let k = stamp(now, owls, craft, inv);
        if stamps.insert(e, k) != Some(k) || due {
            todo.insert(e);
        }
    }
    if due {
        stamps.retain(|e, _| todo.contains(e));
    }
    if todo.is_empty() {
        return;
    }
    let place = |id: &str| w.school.as_deref().and_then(|s| s.ix.get(id).and_then(|&i| s.places.get(i))).map(|p| p.feet);
    // RC63: no waypoint to a closed Room (`ror.enabled`).
    let room_door = w.dungeons.as_deref().filter(|_| shared::ror::enabled()).and_then(|d| d.0.iter().find(|m| !m.is_exit && crate::dungeons::is_room_of_requirement(&m.world_key)).map(|m| m.pos));
    let orders: Vec<Order> = w
        .board
        .as_deref()
        .map(|b| {
            b.rows
                .iter()
                .map(|r| {
                    let (shop, loc) = super::commissions::shop(&r.vendor);
                    let label = crate::worldloop::class_label(&r.item).unwrap_or_else(|| super::model::item_label(&r.item));
                    Order { shop: shop.into(), item: r.item.clone(), label, open: r.qty.saturating_sub(r.delivered), at: place(loc), closed: super::commissions::closed_text(&r.vendor, w.pop.as_deref()), hamlet: super::commissions::hamlet(&r.vendor).is_some() }
                })
                .collect()
        })
        .unwrap_or_default();
    let market_day = crate::worldloop::market_day(now);
    let market_tax_up = crate::economy::exchange::tax_permille(now, w.events.as_deref().and_then(|e| e.tax_permille())) >= crate::economy::exchange::TAX_PERMILLE.get();
    let curfew = w.settings.as_deref().map_or((2230, 600), |s| s.curfew);
    let night = w.clock.as_deref().is_none_or(|c| !(5.0 * 60.0..20.0 * 60.0).contains(&c.minutes));
    for (e, sp, craft, inv, student, pers, world, old, pos, (mut quester, old_first, old_lead, pid)) in &mut players {
        if !sp.placed || !todo.contains(&e) {
            continue;
        }
        let year = student.filter(|s| s.loaded).map_or(1, |s| s.year);
        let house = student.map(|s| s.house).unwrap_or_default();
        // rc80: only the hard bar shuts the shops; under rc76's soft rule they serve everyone (staff may send a
        // student back), so "the shops are shut to you" lines would be false.
        let barred = match (student.filter(|s| s.loaded && s.gated), w.clock.as_deref()) {
            (Some(s), Some(c)) if crate::school::hogsmeade::HOGSMEADE_HARD_BAR.get() || !soft_bar_hints() => s.hogsmeade_permission(now, c.day, c.hhmm(), curfew).err(),
            _ => None,
        };
        let mut f = Facts {
            now,
            year,
            owls: pers.and_then(|p| w.owls.by_char.get(&p.character_id).copied()).unwrap_or(0),
            carried: inv.map(|i| i.items.iter().fold(HashMap::new(), |mut m, s| {
                *m.entry(s.id.clone()).or_insert(0) += s.qty;
                m
            })).unwrap_or_default(),
            orders: orders.clone(),
            market_day,
            market_tax_up,
            hogsmeade_barred: barred,
            inside_room: matches!(world, Some(PlayerWorld::Dungeon(k)) if crate::dungeons::is_room_of_requirement(k)),
            room_door,
            chest: w.keys.as_deref().and_then(|k| k.house_chest(house)),
            owlery: place("HOG_Owlery"),
            owl_post: w.offices.as_deref().and_then(|o| nearest_post(&o.0, crate::wardrobe::overland_feet(Some(pos), world))),
            plaza: place("HM_ThePlaza"),
            money: inv.map_or(0, |i| i.money),
            next_title: crate::sinks::titles().into_iter().filter(|(t, _)| student.is_none_or(|s| !s.titles.contains(t))).min_by_key(|t| t.1),
            titles_at: place(super::commissions::shop(&crate::sinks::TITLE_VENDOR.get()).1),
            ..default()
        };
        if let Some(c) = craft {
            f.jobs = c.jobs.values().filter(|j| j.kind != "node" && j.kind != "soil" && j.kind != crate::school::practical::CLASS_KIND).map(|j| (j.slot.clone(), j.kind.clone(), j.item.clone(), j.ready_at)).collect();
            f.jobs.sort_by(|a, b| a.0.cmp(&b.0));
            f.beasts = c.beasts.iter().map(|b| (crate::vivarium::fed(b), b.brushed_until >= b.byproduct_at, b.byproduct_at <= now)).collect();
            f.rent_until = c.plot.filter(|p| p.0 > 0).map(|p| p.1);
            f.craft_tier = crate::crafts::guide_line(&c.skills, year);
            // rc154: the open orders for a potion, its ingredients and whether this student knows it.
            if let (Some(cat), Some(inv)) = (w.first.cat.as_deref(), inv) {
                f.potion_orders = f
                    .orders
                    .iter()
                    .enumerate()
                    .filter_map(|(k, o)| cat.potions.get(shared::inventory::base_item(&o.item)).map(|p| (k, p)))
                    .map(|(k, p)| {
                        let inputs = p.ingredients.iter().map(|(i, _)| (i.clone(), super::model::item_label(i))).collect();
                        (k, inputs, p.recipe_item.as_ref().is_none_or(|r| crate::gathering::knows_recipe(r, inv, &c.taught)))
                    })
                    .collect();
            }
            if let Some(places) = w.places.as_deref() {
                f.stations = f.jobs.iter().filter_map(|j| station_of(&j.0)).filter_map(|s| places.station_pos(s).map(|p| (s, p))).collect();
            }
        }
        if let Some(pr) = w.projects.as_deref()
            && let Some(info) = pr.info(house, pers.map(|p| p.character_id), now)
            && !info.done
        {
            f.project = Some((info.title.clone(), info.needs.iter().map(|(i, need, got)| (i.clone(), need.saturating_sub(*got))).collect()));
        }
        // rc158: potions other students sell, for a student who has fought.
        if potion_seller_hints()
            && quester.as_deref().is_some_and(|q| q.loaded && q.book.counter("kill:any") > 0)
            && let Some(m) = w.first.market.as_deref()
        {
            let asks: Vec<(i64, String, u32)> = m.orders.values().filter(|o| o.side == shared::exchange::Side::Sell && o.open > 0 && FIGHT_POTIONS.iter().any(|(p, _)| *p == o.item)).map(|o| (o.account, o.item.clone(), o.price)).collect();
            // The cheapest shelf with a bottle on it now (no living lines: no shop price to beat).
            let shop = |id: &str| w.first.stock.as_deref().and_then(|s| s.lines.iter().filter(|((_, i), l)| i == id && l.on_shelf() > 0).map(|(_, l)| l.price()).min());
            f.potion_offers = potion_offers(year, &f.carried, pers.map(|p| p.account_id), &asks, &shop);
        }
        let h = EconHints(hints(&f));
        if old != Some(&h) {
            commands.entity(e).insert(h);
            // rc155: the guide is rebuilt with the new lines next frame, not at its own next turn.
            if fresh && let Some(q) = quester.as_deref_mut() {
                q.next_suggest = 0.0;
            }
        }
        // rc149: the first steps into the systems not yet tried.
        let first = match quester.as_deref().filter(|q| q.loaded && first_steps_on()) {
            Some(q) => FirstSteps(first_steps(&w.first.facts(&q.book, craft, inv, pers.map(|p| p.account_id), crate::wardrobe::overland_feet(Some(pos), world), night, w.places.as_deref(), f.owlery))),
            None => FirstSteps::default(),
        };
        if old_first.is_none_or(|o| *o != first) {
            commands.entity(e).insert(first);
        }
        // rc168-gather: gathered goods a shop buys by owl, today's buy-back still paying: the way to the Owlery.
        let feet = crate::wardrobe::overland_feet(Some(pos), world);
        let lead = match (inv, feet, w.first.vendors.as_deref(), w.first.items.as_deref(), w.offices.as_deref()) {
            (Some(inv), Some(feet), Some(vendors), Some(items), Some(offices)) if crate::owlpost::SHOP_SALES.get() && crate::owlpost::enabled() => {
                let gathered = |id: &str| items.item_type(id).is_some_and(|t| GATHERED_TYPES.contains(&t.as_str()));
                let account = crate::economy::account_key(pers, pid.map_or(e.to_bits(), |p| p.0));
                let sw = crate::economy::Switches::of(w.first.sw.as_deref());
                crate::inventory::owl_shop(vendors, items, w.first.stock.as_deref(), inv, gathered)
                    .filter(|(_, unit)| !crate::economy::sale_pays_nothing(1, *unit, account, w.daily.as_deref_mut(), sw))
                    .and_then(|_| sell_spot(&offices.0, feet, crate::economy::exchange::post_office_orders()))
            }
            _ => None,
        };
        if old_lead.is_none_or(|o| o.0 != lead) {
            commands.entity(e).insert(SellLead(lead));
            if fresh && let Some(q) = quester.as_deref_mut() {
                q.next_suggest = 0.0;
                q.next_track = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32) -> Option<Vec3> {
        Some(Vec3::new(x, 0.0, 0.0))
    }

    fn base() -> Facts {
        Facts { now: 100_000, year: 3, room_door: at(1.0), chest: at(2.0), owlery: at(3.0), plaza: at(4.0), ..default() }
    }

    #[test]
    fn hungry_beasts_and_ready_pots_come_first() {
        let mut f = base();
        f.beasts = vec![(false, false, true), (true, true, true)];
        f.jobs = vec![("plot:0".into(), "grow".into(), "Dittany_Byproduct".into(), 99_000), ("plot:1".into(), "grow".into(), "Mallowsweet".into(), 200_000)];
        let h = hints(&f);
        // rc124: with the Room closed beasts are cared for anywhere: no waypoint (rc76 A5, the switch off: no hint).
        if crate::vivarium::care_outside_room() {
            assert!(h[0].text.contains("Feed your beasts (1 hungry)") && h[0].at.is_none() && !h[0].why.contains("Room"), "{h:?}");
            assert_eq!(h[1].text, "Harvest your pots");
            return;
        }
        if !shared::ror::enabled() {
            assert!(!h.iter().any(|x| x.text.contains("beast")), "{h:?}");
            assert_eq!(h[0].text, "Harvest your pots");
            return;
        }
        assert!(h[0].text.contains("Feed your beasts (1 hungry)") && h[0].at == at(1.0), "{h:?}");
        assert!(h[1].text == "Harvest your pots" && h[1].why.contains("Dittany") && h[1].at == at(1.0), "{h:?}");
        // Inside the Room: no waypoint to its door.
        f.inside_room = true;
        assert_eq!(hints(&f)[0].at, None);
        // Fed but not brushed; then everything done: collect.
        f.beasts = vec![(true, false, true)];
        assert!(hints(&f)[0].text.starts_with("Brush"));
        f.beasts = vec![(true, true, true)];
        assert!(hints(&f)[0].text.starts_with("Collect by-products from 1 beast"));
        f.beasts = vec![(true, true, false)];
        f.jobs.clear();
        assert!(hints(&f).is_empty(), "nothing due: no economy chores");
    }

    /// rc154 (`OPENHL_GUIDE_POTION_ORDERS`): rc153's Maxima order, live: the Year 4 brewer's guide never named it and
    /// the Year 1 gatherer carrying its Leech Juice was sent to the house chest. Now the brewer hears of the order and
    /// what it is brewed from, the gatherer that the Exchange is where it goes; carrying the potion still says "press C".
    /// rc158: a student who has fought and carries no Wiggenweld hears of another student's cheaper bottle on the Exchange;
    /// their own listing, one dearer than the shop, one they already carry, or a Year 2 and Maxima never make the line.
    #[test]
    fn a_fighter_hears_of_a_students_potion() {
        let shop = |id: &str| match id {
            "WoundCleaning" => Some(20),
            "Maxima" => Some(60),
            _ => None,
        };
        let asks = vec![(7, "WoundCleaning".to_owned(), 14), (9, "WoundCleaning".to_owned(), 12), (7, "Maxima".to_owned(), 61), (7, "Edurus".to_owned(), 30)];
        let none = HashMap::new();
        let o = potion_offers(4, &none, Some(1), &asks, &shop);
        assert_eq!(o.iter().map(|x| (x.0.as_str(), x.2, x.3)).collect::<Vec<_>>(), [("WoundCleaning", 12, Some(20)), ("Edurus", 30, None)], "Maxima asks more than the shop");
        assert_eq!(potion_offers(4, &none, Some(9), &asks, &shop)[0].2, 14, "not their own listing");
        assert!(potion_offers(2, &none, Some(1), &asks, &shop).iter().all(|x| x.0 == "WoundCleaning"), "Maxima and Edurus from Year 3");
        let carried: HashMap<String, u32> = [("WoundCleaning_Exceptional".to_owned(), 1)].into();
        assert!(potion_offers(4, &carried, Some(1), &asks, &shop).iter().all(|x| x.0 != "WoundCleaning"), "carries one");
        let mut f = base();
        f.owl_post = Some(("the Post Office", Vec3::new(9.0, 0.0, 0.0)));
        f.potion_offers = o;
        let h = hints(&f);
        let line = h.iter().find(|s| s.text.starts_with("A student sells")).expect("the line");
        assert_eq!(line.text, format!("A student sells {} for 12 g", crate::quests::model::item_label("WoundCleaning")));
        assert_eq!((line.why.as_str(), line.at), ("On the Gringotts Exchange; the apothecary asks 20 g", at(9.0)));
    }

    #[test]
    fn a_potion_order_reaches_its_brewer_and_its_gatherer() {
        if !potion_order_hints() {
            return;
        }
        let maxima = Order { shop: "J. Pippin's Potions".into(), item: "Maxima".into(), label: "Maxima Potion".into(), open: 1, at: at(8.0), ..default() };
        let inputs = vec![("LeechJuice".to_owned(), "Leech Juice".to_owned()), ("Spider_Fang".to_owned(), "Spider Fang".to_owned())];
        let mut brewer = base();
        brewer.orders = vec![Order { shop: "Tomes and Scrolls".into(), item: "Moonstone".into(), label: "Moonstone".into(), open: 1, at: at(9.0), ..default() }, maxima.clone()];
        brewer.potion_orders = vec![(1, inputs.clone(), true)];
        let h = hints(&brewer);
        assert_eq!((h[0].text.as_str(), h[0].why.as_str(), h[0].at), ("J. Pippin's Potions wants Maxima Potion", "Brew it from Leech Juice, Spider Fang, then press C at the counter", at(8.0)), "{h:?}");
        // Carrying the potion: the fill line, as before.
        brewer.carried.insert("Maxima".into(), 1);
        assert_eq!(hints(&brewer)[0].why, "You carry 1 of the 1 they want: press C at the counter");
        // A filled order is no hint.
        let mut filled = base();
        filled.orders = vec![Order { open: 0, ..maxima.clone() }];
        filled.potion_orders = vec![(0, inputs.clone(), true)];
        assert!(hints(&filled).is_empty(), "{:?}", hints(&filled));
        // The gatherer: doesn't know Maxima, carries Leech Juice. To the nearest post office when there is one.
        let mut gatherer = base();
        gatherer.year = 1;
        gatherer.orders = vec![maxima.clone()];
        gatherer.potion_orders = vec![(0, inputs.clone(), false)];
        gatherer.carried.insert("LeechJuice".into(), 3);
        gatherer.project = Some(("Restock the Potions Classroom".into(), vec![("LeechJuice".into(), 40)]));
        let h = hints(&gatherer);
        assert_eq!((h[0].text.as_str(), h[0].why.as_str(), h[0].at), ("Sell your Leech Juice on the Gringotts Exchange", "J. Pippin's Potions wants Maxima Potion, brewed from it", at(3.0)), "{h:?}");
        assert!(h[1].text.starts_with("Donate 3 Leech Juice"), "the house project still follows, the item by its one name: {h:?}");
        gatherer.owl_post = Some(("the Post Office", Vec3::new(400.0, 0.0, -745.0)));
        assert_eq!(hints(&gatherer)[0].at, Some(Vec3::new(400.0, 0.0, -745.0)));
        // rc154 live: a Year 1 knows Wiggenweld, so its brew line came alone; both lines now, the brew first.
        let wig = Order { shop: "J. Pippin's Potions".into(), item: "WoundCleaning".into(), label: "Wiggenweld Potion".into(), open: 1, at: at(8.0), ..default() };
        let mut both = gatherer.clone();
        both.orders = vec![maxima.clone(), wig];
        both.potion_orders = vec![(0, inputs.clone(), false), (1, vec![("HorklumpJuice".into(), "Horklump Juice".into()), ("Dittany_Byproduct".into(), "Dittany Byproduct".into())], true)];
        let h = hints(&both);
        assert_eq!((h[0].text.as_str(), h[1].text.as_str()), ("J. Pippin's Potions wants Wiggenweld Potion", "Sell your Leech Juice on the Gringotts Exchange"), "{h:?}");
        // Nothing of it carried, recipe unknown: no line.
        gatherer.carried.clear();
        gatherer.project = None;
        assert!(hints(&gatherer).is_empty(), "{:?}", hints(&gatherer));
    }

    #[test]
    fn greenhouse_jobs_point_at_their_station() {
        let mut f = base();
        f.jobs = vec![("brew:77".into(), "brew".into(), "Maxima".into(), 1)];
        f.stations.insert(77, Vec3::new(9.0, 0.0, 0.0));
        let h = hints(&f);
        assert_eq!((h[0].text.as_str(), h[0].at), ("Collect your potions", at(9.0)));
    }

    #[test]
    fn rent_due_owls_commissions_projects() {
        let mut f = base();
        f.rent_until = Some(f.now + 3600);
        f.owls = 2;
        f.carried = [("Knotgrass".to_owned(), 8), ("Dittany_Byproduct".to_owned(), 12)].into();
        f.orders = vec![Order { shop: "The Magic Neep".into(), item: "Knotgrass".into(), label: "Knotgrass".into(), open: 15, at: at(7.0), ..default() }, Order { shop: "J. Pippin's Potions".into(), item: "Maxima".into(), label: "Maxima Potion".into(), open: 5, at: at(8.0), ..default() }];
        // rc76 (A5): with the Room closed there's no rent to pay.
        if !shared::ror::enabled() {
            f.rent_until = None;
        }
        let h = hints(&f);
        if !shared::ror::enabled() {
            assert!(h[0].text.contains("2 owls are waiting") && h[1].text == "The Magic Neep wants Knotgrass", "{h:?}");
            return;
        }
        assert!(h[0].text.contains("rent") && h[0].why.contains("Due in 1 h"), "{h:?}");
        assert!(h[1].text.contains("2 owls are waiting") && h[1].at == at(3.0), "{h:?}");
        assert!(h[2].text == "The Magic Neep wants Knotgrass" && h[2].why.contains("You carry 8 of the 15") && h[2].at == at(7.0), "{h:?}");
        // The project's need shows once the rest are done.
        f.rent_until = None;
        f.owls = 0;
        f.orders.clear();
        f.project = Some(("Restore the Greenhouses".into(), vec![("Mandrake_Byproduct".into(), 60), ("Dittany_Byproduct".into(), 100)]));
        let h = hints(&f);
        assert!(h[0].text == "Donate 12 Dittany Byproduct to Restore the Greenhouses" && h[0].at == at(2.0), "{h:?}");
    }

    /// rc123: waiting owls point at the nearer post office (the Hogsmeade one when standing there); no
    /// Overland position (a dungeon) keeps the Owlery.
    #[test]
    fn owls_point_at_the_nearer_post() {
        let offices = vec![("HOG_Owlery".to_owned(), Vec3::new(0.0, 0.0, 0.0)), ("HM_PostOffice".to_owned(), Vec3::new(400.0, 0.0, -745.0))];
        let near_hm = nearest_post(&offices, Some(Vec3::new(405.0, 8.0, -745.0)));
        assert_eq!(near_hm, Some(("the Post Office", Vec3::new(400.0, 0.0, -745.0))));
        assert_eq!(nearest_post(&offices, Some(Vec3::new(5.0, 0.0, 0.0))).map(|p| p.0), Some("the Owlery"));
        assert_eq!(nearest_post(&offices, None), None);
        let mut f = base();
        f.owls = 1;
        f.owl_post = near_hm;
        let h = hints(&f);
        assert!(h[0].text == "1 owl is waiting at the Post Office" && h[0].at == Some(Vec3::new(400.0, 0.0, -745.0)), "{h:?}");
        f.owl_post = None;
        assert!(hints(&f)[0].text == "1 owl is waiting at the Owlery" && hints(&f)[0].at == at(3.0));
    }

    #[test]
    fn market_day_and_the_owlery_route_for_young_years() {
        let mut f = base();
        f.market_day = true;
        assert_eq!(hints(&f)[0].at, at(4.0));
        assert!(hints(&f)[0].why.contains("lower Exchange tax"));
        // rc159: under Goblin Unrest the tax is not lower.
        f.market_tax_up = true;
        assert_eq!(hints(&f)[0].why, "Stalls in the Plaza, commissions pay more");
        // A Year 1 on a weekday: the shops are shut, the Owlery is the market.
        f.year = 1;
        f.hogsmeade_barred = Some("Years 1 and 2 only visit at weekends");
        let h = hints(&f);
        assert_eq!(h.len(), 1, "no Market Day for a barred student: {h:?}");
        assert!(h[0].text == "Trade by owl at the Owlery" && h[0].at == at(3.0));
        // A commission they could fill says the shop won't serve them yet.
        f.carried = [("Spider_Fang".to_owned(), 3)].into();
        f.orders = vec![Order { shop: "J. Pippin's Potions".into(), item: "Spider_Fang".into(), label: "Spider Fang".into(), open: 10, at: at(8.0), ..default() }];
        assert!(hints(&f)[0].why.contains("won't serve you yet"));
        // First-hour pass: a hamlet's shop serves Years 1-2 any day.
        f.orders[0].hamlet = true;
        assert!(hints(&f)[0].why.ends_with("press C at the counter"), "{:?}", hints(&f));
        // A potion order they could brew: not "press C at the counter" of a shut village shop.
        if potion_order_hints() {
            f.carried.clear();
            f.orders = vec![Order { shop: "J. Pippin's Potions".into(), item: "WoundCleaning".into(), label: "Wiggenweld Potion".into(), open: 1, at: at(8.0), ..default() }];
            f.potion_orders = vec![(0, vec![("HorklumpJuice".into(), "Horklump Juice".into())], true)];
            let h = hints(&f);
            assert_eq!(h[0].why, "Brew it from Horklump Juice; the shop won't serve you yet (Years 1 and 2 only visit at weekends)", "{h:?}");
            f.hogsmeade_barred = None;
            assert_eq!(hints(&f)[0].why, "Brew it from Horklump Juice, then press C at the counter");
        }
    }

    /// rc124 (rc123 four-player run: at night the guide kept saying "press C at the counter" at Tomes and Scrolls):
    /// a closed shop's order says when it opens instead.
    #[test]
    fn a_closed_shop_says_when_it_opens() {
        let mut f = base();
        f.carried = [("Moonstone".to_owned(), 30)].into();
        let order = Order { shop: "Tomes and Scrolls".into(), item: "Moonstone".into(), label: "Moonstone".into(), open: 1, at: at(9.0), closed: Some("The shop is closed until 06:00.".into()), hamlet: false };
        f.orders = vec![order.clone()];
        let h = hints(&f);
        assert!(h[0].text == "Tomes and Scrolls wants Moonstone" && h[0].why == "You carry 1 of the 1 they want. The shop is closed until 06:00.", "{h:?}");
        f.orders = vec![Order { closed: None, ..order }];
        assert!(hints(&f)[0].why.ends_with("press C at the counter"));
    }

    #[test]
    fn at_most_three() {
        let mut f = base();
        f.beasts = vec![(false, false, false)];
        f.rent_until = Some(0);
        f.owls = 1;
        f.jobs = vec![("plot:0".into(), "grow".into(), "Dittany_Byproduct".into(), 0)];
        f.market_day = true;
        assert_eq!(hints(&f).len(), MAX_HINTS);
    }

    /// rc98: the next craft tier is the last economy line, after every chore.
    #[test]
    fn the_next_craft_tier_comes_last() {
        let mut f = base();
        f.craft_tier = Some(("Herbology 12: at 25, your pots grow 10 % faster".into(), "Year 1 stops at 15; Year 2 lets it reach 25".into()));
        assert_eq!(hints(&f)[0].text, "Herbology 12: at 25, your pots grow 10 % faster");
        f.jobs = vec![("plot:0".into(), "grow".into(), "Dittany_Byproduct".into(), 0)];
        f.owls = 1;
        let h = hints(&f);
        assert!(h.last().unwrap().text.starts_with("Herbology 12") && h.len() <= MAX_HINTS, "{h:?}");
        f.beasts = vec![(false, false, false)];
        f.rent_until = Some(0);
        f.market_day = true;
        assert!(hints(&f).iter().all(|s| !s.text.starts_with("Herbology")), "chores first: it drops off a full list");
    }

    /// rc78: a full purse is pointed at a title it can afford, else at the house banner; an empty one at neither.
    #[test]
    fn a_full_purse_hears_of_the_sinks() {
        let mut f = base();
        assert!(hints(&f).iter().all(|h| !h.text.contains("lettered") && !h.text.contains("banner")));
        f.next_title = Some(("Village Regular".into(), 300));
        f.money = 549;
        assert!(hints(&f).iter().all(|h| !h.text.contains("lettered")), "keeps 250 g in hand");
        f.money = 550;
        if crate::sinks::titles_enabled() {
            assert!(hints(&f).iter().any(|h| h.text.contains("\"Village Regular\"") && h.why.contains("/titles")));
        }
        f.next_title = None;
        if crate::sinks::banner_enabled() {
            assert!(hints(&f).iter().any(|h| h.text.contains("banner") && h.why.contains("/banner")));
        }
    }

    #[test]
    fn the_stamp_moves_when_a_guide_line_would() {
        use crate::{gathering::Crafting, inventory::Inventory, store::JobRow};
        let job = |slot: &str, ready_at: i64| JobRow { slot: slot.into(), kind: "brew".into(), item: "Maxima".into(), qty: 1, started: 0, ready_at, left: -1, fertilised: false };
        let mut c = Crafting::default();
        c.jobs.insert("brew:1".into(), job("brew:1", 50));
        c.jobs.insert("brew:2".into(), job("brew:2", 500));
        let mut inv = Inventory::default();
        inv.items.push(shared::inventory::ItemStack { id: "LeechJuice".into(), qty: 2 });
        let k = stamp(100, 1, Some(&c), Some(&inv));
        // Nothing changed: the same stamp (a `HashMap` rebuilt in another order too).
        let mut c2 = Crafting::default();
        c2.jobs.insert("brew:2".into(), job("brew:2", 500));
        c2.jobs.insert("brew:1".into(), job("brew:1", 50));
        assert_eq!(stamp(100, 1, Some(&c2), Some(&inv)), k);
        assert_eq!(stamp(101, 1, Some(&c), Some(&inv)), k, "time alone moves nothing until a job finishes");
        // The owls collected ("1 owl is waiting" stayed 30 s, rc154).
        assert_ne!(stamp(100, 0, Some(&c), Some(&inv)), k);
        // The potions collected ("Collect your potions" stayed 2 s).
        c2.jobs.remove("brew:1");
        assert_ne!(stamp(100, 1, Some(&c2), Some(&inv)), k);
        // A second brew finishes; the bag or the purse changes.
        assert_ne!(stamp(500, 1, Some(&c), Some(&inv)), k);
        let mut inv2 = Inventory::default();
        inv2.items.push(shared::inventory::ItemStack { id: "LeechJuice".into(), qty: 1 });
        assert_ne!(stamp(100, 1, Some(&c), Some(&inv2)), k);
        inv2.items[0].qty = 2;
        assert_eq!(stamp(100, 1, Some(&c), Some(&inv2)), k);
        inv2.money = 5;
        assert_ne!(stamp(100, 1, Some(&c), Some(&inv2)), k);
    }

    #[test]
    fn econ_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((count_owls, gather));
        s.initialize(&mut world).expect("guidance systems initialise");
    }
}
