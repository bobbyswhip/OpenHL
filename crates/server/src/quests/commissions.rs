//! Economy Stage E (docs/design/economy.md §7.2, §7.3): the Hogsmeade shopkeepers' **commissions**,
//! the main budgeted gold tap and the main material sink.
//!
//! - **The board**: every UTC day the shopkeepers post orders from [`COMMISSIONS`] (J. Pippin wants
//!   Maxima and Focus, the Magic Neep Mallowsweet and Knotgrass, Brood and Peck by-products, ...),
//!   plus whatever the day's market events ask for (`happenings::MarketEvent::commissions`).
//! - **The budget**: [`BUDGET_PER_ACTIVE_HOUR`] galleons × yesterday's active player-hours (at least
//!   [`MIN_ACTIVE_HOURS`]). The board is sized so its orders never promise more than the budget, and
//!   a delivery is stored only if the day's paid total stays within it (`store::exchange::deliver`).
//! - **Pay**: [`PAY_MUL`] × the scaled NPC price per unit (× [`MARKET_DAY_MUL`] on the real UTC Saturday, not on
//!   every game-week Market Day (`worldloop::market_day`), × the
//!   event's own multiplier), plus a house point per [`HP_PER_UNITS`] units. Delivered at the shop
//!   (`QuestAction::Deliver`, `/deliver`), partial deliveries welcome, first come; one account
//!   delivers at most [`ACCOUNT_SHARE`] of an order (§9 alt farming).
//! - **On the quest screen**: each commission is a `QuestKind::Commission` definition with a
//!   `Matcher::Deliver` objective (the units this character delivered) and the shop's waypoint; the
//!   definitions are replaced each day (`Quests::catalog`).
//!
//! Escapes: `OPENHL_COMMISSIONS=0` (no board), `OPENHL_MARKET_EVENTS=0` (no market events).

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    inventory::InventorySync,
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestKind, QuestNotice, Txt},
};

use super::{
    Quests,
    happenings::{MarketEvent, MarketEvents, MarketWorld},
    model::{Ev, Matcher, ObjDef, QuestDef, Repeat},
};
use crate::{
    ServerPlayer,
    economy::Reason,
    inventory::Inventory,
    persist::Persisted,
    store::{
        Store,
        InvSnapshot,
        exchange::{CommissionDay, CommissionRow, Delivery},
        now,
    },
};

pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// Economy Stage E (docs/design/economy.md §7.2): the daily commission board, as
        /// `shopkeeper:HL item:units` entries (comma-separated); scaled down to fit the day's budget.
        /// Lore-loop §1: Gladrags' 30 Moonstone moved to Tomes and Scrolls (20 -> 50; Gladrags keeps its
        /// Rare gear order, `worldloop.rare_gear_commission`), so the board's value is unchanged.
        #[prop()]
        pub static COMMISSIONS: String = "PercivalPippin:Maxima:10,PercivalPippin:AMFillPotion:5,PercivalPippin:AutoDamagePotion:2,TimothyTeasdale:Mallowsweet_Byproduct:20,TimothyTeasdale:Knotgrass_Byproduct:15,FlorenceGreen:Mandrake_Byproduct:3,FlorenceGreen:VenomousTentacula_Byproduct:2,LeonaPeck:Puffskein_Byproduct:5,LeonaPeck:Kneazle_Byproduct:3,AlbieWeekes:Fwooper_Byproduct:10,AlbieWeekes:Jobberknoll_Byproduct:10,ThomasBrown:Moonstone:50,LeonaPeck:Unicorn_Byproduct:2,LeonaPeck:Thestral_Byproduct:3".to_owned();
        /// Galleons of commissions per active player-hour of the day before (§1.2: 40 at Year 4).
        #[prop(unit = "g", min = 0.0)]
        pub static COMMISSION_BUDGET_PER_ACTIVE_HOUR: u32 = 40;
        /// The board as written ([`COMMISSIONS`]) is sized for this many active player-hours the day
        /// before (30 players × 4 h); each order's units scale with yesterday's hours ÷ this (at least
        /// one unit), so commission gold per player stays the same at any population (econ-smuggler
        /// pass 2: the fixed board paid 62 g a player-day at 20 players and 8.5 g at 150, while the
        /// budget above it was never reached). 0: the fixed board (before).
        #[prop(unit = "h", min = 0.0)]
        pub static COMMISSION_BOARD_HOURS: f32 = 120.0;
        /// The fewest active hours a day's budget is sized from (a new or quiet server still has a board).
        #[prop(unit = "h", min = 0.0)]
        pub static COMMISSION_MIN_ACTIVE_HOURS: f32 = 2.0;
        /// A commission pays this × the scaled NPC price per unit.
        #[prop(min = 0.0, max = 10.0)]
        pub static COMMISSION_PAY_MUL: f32 = 1.2;
        /// Commission pay × this on the real Saturday (UTC), the weekly "grand market"; the game-week Market Days in
        /// between (every game Saturday) don't pay it (§6.4).
        #[prop(min = 1.0, max = 10.0)]
        pub static COMMISSION_MARKET_DAY_MUL: f32 = 1.5;
        /// The share of one commission a single account may deliver (§9 alt farming).
        #[prop(min = 0.05, max = 1.0)]
        pub static COMMISSION_ACCOUNT_SHARE: f32 = 0.5;
        /// A house point for every this many units delivered (0: none).
        #[prop(min = 0.0)]
        pub static COMMISSION_HP_PER_UNITS: u32 = 5;
        /// The chance a UTC day has a day-long market event (Dragon Pox, Troll Season, Goblin Unrest).
        #[prop(min = 0.0, max = 1.0)]
        pub static MARKET_EVENT_CHANCE: f32 = 0.35;
        /// Economy integrity (fun review 2026-10-31): `commission_pay_mul` applies to an item's living
        /// value, its Exchange median once it has this many trades this week ...
        #[prop(min = 1.0)]
        pub static COMMISSION_MIN_TRADES: u32 = 5;
        /// ... else this share of the scaled shop price (never above the shop price).
        #[prop(min = 0.0, max = 1.0)]
        pub static COMMISSION_NO_HISTORY_FRAC: f32 = 0.5;
        /// The day's budget and each order open in this many equal slices across the UTC day (1: all at
        /// midnight, the race Stage E had; 4: the integrity pass's six-hour slices). Fun pass 2: hourly,
        /// so the board trickles out through the day instead of in four races.
        #[prop(min = 1.0, max = 96.0)]
        pub static COMMISSION_TRANCHES: u32 = 24;
        /// The most commission gold one account takes a day: this share of the day's budget ...
        #[prop(min = 0.0, max = 1.0)]
        pub static COMMISSION_ACCOUNT_DAILY_SHARE: f32 = 0.25;
        /// ... but at least this many galleons (a quiet server's small budget still pays a regular).
        #[prop(unit = "g", min = 0.0)]
        pub static COMMISSION_ACCOUNT_DAILY_MIN: u32 = 60;
        /// Fun pass 2 (fun-review §3.1 "happening rewards"): the share of the day's budget the board
        /// leaves unposted for the orders a cleared happening posts (a poacher raid's Brood and Peck
        /// order, an incursion's recovered goods). The day's budget is unchanged. 0: the board takes it
        /// all (before).
        #[prop(min = 0.0, max = 0.9)]
        pub static HAPPENING_RESERVE: f32 = 0.15;
        /// Fun pass 2: the order a cleared happening posts, as `happening id:shopkeeper:HL item:units`
        /// (units sized for `commission_board_hours`, like the board). Empty: none.
        #[prop()]
        pub static HAPPENING_ORDERS: String = "poacher_raid:LeonaPeck:Mallowsweet_Byproduct:20,incursion_poacher:LeonaPeck:Dittany_Byproduct:15,incursion_ashwinder:PercivalPippin:WoundCleaning:10,incursion_goblin:ThomasBrown:Moonstone:20,incursion_spider:PercivalPippin:Spider_Fang:15".to_owned();
        /// Fun pass 2: for this long after it is posted, only the accounts that took part in the
        /// happening may deliver to its order (then anyone). 0: open to all at once.
        #[prop(unit = "s", min = 0.0)]
        pub static HAPPENING_PRIORITY_S: u32 = 900;
        /// Lore-loop §1: during Goblin Unrest, HL's pro-wizard goblin Lodgok posts this order
        /// (`shopkeeper:HL item:units`, units sized like the board) from the happening reserve; HL spawns
        /// no body for him in Hogsmeade, so it is delivered at Gringotts' agent in his name. Empty: none.
        #[prop()]
        pub static UNREST_ORDER: String = "Lodgok:Moonstone:20".to_owned();
        /// Lore-loop §3: on each game Friday the shopkeeper here asks for this "before the Saturday rush"
        /// (`shopkeeper:HL item:units`, units sized like the board), from the happening reserve, so the
        /// day's budget doesn't grow. Empty: none.
        #[prop()]
        pub static RUSH_ORDER: String = "PercivalPippin:WoundCleaning:10".to_owned();
        /// Lore-loop §5: the share of the day's commission budget the board holds back for the Market Day
        /// crowd's buys at player stalls (`worldloop::crowd`). 0.03: the share that passed the gold gate
        /// (`sim_fun2::crowd_world_holds`, RC66: 0.10 / 0.08 / 0.06 / 0.05 made gold 1.5-2.5 g a player-hour easier
        /// at 20 players). 0: none, the board is exactly RC65's.
        #[prop(min = 0.0, max = 0.5)]
        pub static CROWD_SHARE: f32 = 0.03;
        /// rc78 (launch): the board while the Room of Requirement is closed (`ror.enabled` false), as
        /// `shopkeeper:HL item:units`. [`COMMISSIONS`] less the beast by-products nothing regrows with the
        /// Room closed (they went unfilled), and two orders players can fill with the Room closed: Brood and Peck's
        /// Dittany (grown or gathered) and Spintwitches' wolf hide (fought for), sized so the launch world's gold
        /// stays where it was (`economy::sim_launch`: 64.8 -> 64.9 g a player-hour at 20 players; the full beast
        /// orders' value on fillable goods made it 70.4). Empty: [`COMMISSIONS`] whatever the Room.
        /// rc150: J. Pippin also asks for Wiggenweld (`WoundCleaning`, the potion Year 1 brews), within the same daily
        /// budget (not on [`COMMISSIONS`]: with the Room open, `sim_e`'s bots fill it and their gold keeps growing).
        /// Beast-loop pass: since rc124 kept beasts produce outside the Room, so Brood and Peck asks for Puffskein fur
        /// and Kneazle whiskers and Spintwitches for Fwooper and Jobberknoll feathers. Their 550 g of shop value came
        /// off the growers' lines (Mallowsweet 20 -> 8, Knotgrass 15 -> 8, Mandrake 3 -> 2; Mallowsweet now goes to
        /// keepers as feed), so the board promises what it did.
        /// Role pass: J. Pippin also buys fight drops (Spider Fang, Troll Mucus, Dugbog Pellets) and Dogweed and Deathcap
        /// the night-picked herbs (Shrivelfig, Fluxweed, Leaping Toadstool). Their 530 g of shop value came off the
        /// growers' lines (Mallowsweet, Knotgrass and Dittany 1 each) and Moonstone (50 -> 30), so the board promises
        /// no more than it did (`economy::sim_audit::roles_stay_even`).
        #[prop()]
        pub static COMMISSIONS_ROOM_CLOSED: String = "PercivalPippin:Maxima:10,PercivalPippin:AMFillPotion:5,PercivalPippin:AutoDamagePotion:2,PercivalPippin:WoundCleaning:10,TimothyTeasdale:Mallowsweet_Byproduct:1,TimothyTeasdale:Knotgrass_Byproduct:1,FlorenceGreen:Mandrake_Byproduct:2,FlorenceGreen:VenomousTentacula_Byproduct:2,ThomasBrown:Moonstone:30,LeonaPeck:Dittany_Byproduct:1,AlbieWeekes:Wolf_Byproduct:10,LeonaPeck:Puffskein_Byproduct:4,LeonaPeck:Kneazle_Byproduct:2,AlbieWeekes:Fwooper_Byproduct:3,AlbieWeekes:Jobberknoll_Byproduct:4,PercivalPippin:Spider_Fang:13,PercivalPippin:TrollMucus:8,PercivalPippin:Dugbog_Pellet:3,FlorenceGreen:Shrivelfig_Byproduct:2,FlorenceGreen:Fluxweed_Byproduct:2,FlorenceGreen:LeapingToadstool_Byproduct:2".to_owned();
        /// rc78: an order for an item a shop sells pays at most this share of the least that shop line ever
        /// asks (its floor, `economy.price_min_mul` x the scaled price), Market Day included, so buying from
        /// the shop to deliver never pays (arbitrage). 0: no cap (rc77).
        #[prop(min = 0.0, max = 10.0)]
        pub static COMMISSION_SHOP_PAY_CAP: f32 = 0.95;
        /// rc157: an order whose inputs cost more than it pays is lifted so a student who brings its dearest input
        /// from a player (or grew or gathered it) at its living value covers the inputs and this margin more; never to
        /// what buying every input from the shops costs (that still loses at least 1 g) nor past the shop cap. The
        /// board is sized at the lifted pay: the day's budget is unchanged. 0: off (`lift_pay`).
        #[prop(min = 0.0, max = 1.0)]
        pub static COMMISSION_LIFT_MARGIN: f32 = 0.0;
        /// rc157: the fewest units of the day's Year 2-4 potion order (`mid_year_brew`) when the budget holds them
        /// (the lines at the back give way); an order this small may be filled by one account. 1: as sized (`brew_floor`).
        #[prop(min = 1.0, max = 10.0)]
        pub static COMMISSION_BREW_MIN_UNITS: u32 = 1;
        /// Hamlet boards: what each hamlet shopkeeper may ask for, as `shopkeeper:HL item:units` (units sized like
        /// the board). A shopkeeper posts one of its entries a day, in turn, and a second when a market event in force
        /// wants one of them; never what its own shop sells. Empty: no hamlet orders. Role pass: Eddie Thistlewood asks
        /// for Spider Fangs in place of Knotgrass (the same shop value).
        #[prop()]
        pub static HAMLET_ORDERS: String = "AgnesCoffey:Knotgrass_Byproduct:8,AgnesCoffey:Fwooper_Byproduct:4,BernardNdiaye:WoundCleaning:6,BernardNdiaye:Mandrake_Byproduct:2,ClaireBeaumont:Dittany_Byproduct:8,ClaireBeaumont:Maxima:3,CliffordCromwell:WoundCleaning:6,CliffordCromwell:Puffskein_Byproduct:3,EdgarAdley:Mallowsweet_Byproduct:8,EdgarAdley:StenchOfTheDead:3,EddieThistlewood:Spider_Fang:24,EddieThistlewood:Jobberknoll_Byproduct:4,FatimahLawang:Mallowsweet_Byproduct:8,FatimahLawang:Kneazle_Byproduct:2,HermenegildaNavarro:Dittany_Byproduct:8,HermenegildaNavarro:Mooncalf_Byproduct:3,IndiraWolff:WoundCleaning:6,IndiraWolff:InvisibilityPotion:2,JalalSehmi:Mallowsweet_Byproduct:8,JalalSehmi:Mooncalf_Byproduct:3,PadraicHaggarty:Dittany_Byproduct:8,PadraicHaggarty:Edurus:3".to_owned();
        /// Hamlet boards: the most of the Hogsmeade board's promised galleons the hamlet orders take (at least one unit
        /// of a Year 1-2 good while the board holds it); the Hogsmeade orders shrink by what they take, so the day
        /// promises no more than before. 0: no hamlet orders.
        #[prop(min = 0.0, max = 0.9)]
        pub static HAMLET_SHARE: f32 = 0.2;
    }
}
pub use tuning::{
    COMMISSION_ACCOUNT_SHARE as ACCOUNT_SHARE, COMMISSION_BUDGET_PER_ACTIVE_HOUR as BUDGET_PER_ACTIVE_HOUR, COMMISSION_HP_PER_UNITS as HP_PER_UNITS, COMMISSION_MARKET_DAY_MUL as MARKET_DAY_MUL,
    COMMISSION_MIN_ACTIVE_HOURS as MIN_ACTIVE_HOURS, COMMISSION_PAY_MUL as PAY_MUL, COMMISSIONS, MARKET_EVENT_CHANCE,
    COMMISSION_ACCOUNT_DAILY_MIN, COMMISSION_ACCOUNT_DAILY_SHARE, COMMISSION_BOARD_HOURS, COMMISSION_MIN_TRADES, COMMISSION_NO_HISTORY_FRAC, COMMISSION_TRANCHES, HAPPENING_ORDERS, HAPPENING_PRIORITY_S,
    CROWD_SHARE, HAPPENING_RESERVE, RUSH_ORDER, UNREST_ORDER, COMMISSIONS_ROOM_CLOSED, COMMISSION_SHOP_PAY_CAP, COMMISSION_BREW_MIN_UNITS, COMMISSION_LIFT_MARGIN,
    HAMLET_ORDERS, HAMLET_SHARE,
};

/// rc78: the board to post: [`COMMISSIONS_ROOM_CLOSED`] while the Room of Requirement is closed, else
/// [`COMMISSIONS`] (`OPENHL_LAUNCH_BOARD=0`, or an empty closed board: [`COMMISSIONS`] always, rc77).
pub fn board_spec() -> String {
    let closed = COMMISSIONS_ROOM_CLOSED.get();
    let (spec, default) = if !shared::ror::enabled() && shared::social::env_on("OPENHL_LAUNCH_BOARD") && !closed.trim().is_empty() {
        (closed, COMMISSIONS_ROOM_CLOSED.default_value())
    } else {
        (COMMISSIONS.get(), COMMISSIONS.default_value())
    };
    board_with_wiggenweld(spec, &default, shared::social::env_on("OPENHL_BOARD_WIGGENWELD"))
}

/// rc150: J. Pippin's Wiggenweld order on the default boards.
pub const WIGGENWELD_ORDER: &str = "PercivalPippin:WoundCleaning:10";

/// rc150 (`OPENHL_BOARD_WIGGENWELD=0`): a board left at its default (`default`) without [`WIGGENWELD_ORDER`],
/// as rc149's; a board the server sets is posted as written either way.
pub fn board_with_wiggenweld(spec: String, default: &str, on: bool) -> String {
    if on || spec != default {
        return spec;
    }
    spec.split(',').filter(|e| e.trim() != WIGGENWELD_ORDER).collect::<Vec<_>>().join(",")
}

/// rc78: the most an order for `item` may pay a unit: [`COMMISSION_SHOP_PAY_CAP`] x the least any shop line
/// of it ever asks (its floor; market events only raise shop prices). None: no shop sells it, or no cap
/// (`OPENHL_COMMISSION_SHOP_CAP=0`).
pub fn shop_cap(item: &str, stock: Option<&crate::economy::stock::ShopStock>) -> Option<u32> {
    let cap = COMMISSION_SHOP_PAY_CAP.get();
    if cap <= 0.0 || !shared::social::env_on("OPENHL_COMMISSION_SHOP_CAP") {
        return None;
    }
    let floor = stock?.lines.iter().filter(|((_, i), _)| i == item).map(|(_, l)| crate::economy::stock::unit_price(l.base, f32::MAX, l.target, 1.0)).min()?;
    Some(((floor as f32 * cap).floor() as u32).max(1))
}

/// rc78: `pay` within [`shop_cap`].
pub fn capped(item: &str, pay: u32, stock: Option<&crate::economy::stock::ShopStock>) -> u32 {
    shop_cap(item, stock).map_or(pay, |c| pay.min(c))
}

/// rc78: every row's pay within [`shop_cap`] (newly planned rows).
pub fn cap_rows(rows: &mut [CommissionRow], stock: Option<&crate::economy::stock::ShopStock>) {
    for r in rows {
        r.unit_pay = capped(&r.item, r.unit_pay, stock);
    }
}

/// Lore-loop §3: the happening id of the game Friday's order (event `happening:saturday_rush`).
pub const RUSH_HAPPENING: &str = "saturday_rush";

/// [`RUSH_ORDER`] parsed: (shopkeeper, HL item, units).
pub fn rush_order() -> Option<(String, String, u32)> {
    parse_board(&RUSH_ORDER.get()).into_iter().next()
}

/// Lore-loop §3: why an order is on the board, said first in its description: the market event that
/// posted it, the happening it follows, else the shop's standing trade.
pub fn why(r: &CommissionRow) -> String {
    if let Some(ev) = MarketEvent::ALL.iter().find(|e| e.id() == r.event) {
        return ev.text().to_owned();
    }
    if let Some(h) = r.event.strip_prefix("happening:") {
        return happening_text(h, &r.vendor, &r.item, r.qty);
    }
    if let Some(h) = hamlet(&r.vendor) {
        return format!("Nobody near {} makes these.", h.hamlet);
    }
    match r.vendor.as_str() {
        "PercivalPippin" => "J. Pippin brews with these for his shelves.",
        "TimothyTeasdale" => "The Magic Neep sells these on to the village's gardeners.",
        "FlorenceGreen" => "Dogweed and Deathcap keeps these for its rarer plants.",
        "LeonaPeck" => "Brood and Peck keeps these for its beasts and its customers.",
        "AugustusHill" => "Gladrags is restocking its window with Rare pieces.",
        "AlbieWeekes" => "Spintwitches trims its Quidditch kit with these.",
        "ThomasBrown" => "Tomes and Scrolls conjures with Moonstone.",
        _ => "",
    }
    .to_owned()
}

/// rc124: a player this close (m) to a shop's waypoint stands at it (the closed-shop refusal of a plain `/deliver`).
pub const CLOSED_SHOP_M: f32 = 25.0;

/// Lore-loop §1: HL's pro-wizard goblin (`CharacterDefinition.Lodgok`), who posts the Goblin Unrest order.
pub const LODGOK: &str = "Lodgok";
/// The happening id his order is posted under (event `happening:goblin_unrest`).
pub const UNREST_HAPPENING: &str = "goblin_unrest";

/// [`UNREST_ORDER`] parsed: (shopkeeper, HL item, units).
pub fn unrest_order() -> Option<(String, String, u32)> {
    parse_board(&UNREST_ORDER.get()).into_iter().next()
}

/// Lore-loop §1: is a delivery to `vendor`'s order in reach? At the shopkeeper's own body; Lodgok has
/// none in HL's Hogsmeade schedules, so Gringotts' agent takes his order for him.
pub fn vendor_near(vendor: &str, at: Option<Vec3>, npcs: &[(&shared::net::Npc, Vec3)], pop: Option<&crate::population::Population>) -> bool {
    let reach = |id: &str| crate::inventory::shop_in_reach(id, at, npcs.iter().copied(), pop);
    reach(vendor) || (vendor == LODGOK && reach(shared::bank::BANKER_ID))
}

/// rc124: the shop's closed line while the shopkeeper who takes `vendor`'s orders sleeps (Gringotts' agent for
/// Lodgok), as the shops say it (`inventory::far_text`; rc123: "Bring it to Tomes and Scrolls." at the counter at night).
pub fn closed_text(vendor: &str, pop: Option<&crate::population::Population>) -> Option<String> {
    let id = if vendor == LODGOK { shared::bank::BANKER_ID } else { vendor };
    Some(closed_line(pop?.closed_until(id)?))
}

/// "The shop is closed until 06:00." (`None`: opening hours unknown).
pub fn closed_line(opens: Option<u16>) -> String {
    let line = crate::inventory::far_text(Some(opens));
    let mut c = line.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect()) + "."
}

/// Where an order's goods are brought (the refusal when out of reach).
pub fn bring_to(vendor: &str) -> String {
    if vendor == LODGOK { "Bring it to Gringotts' agent behind Honeydukes' counter, who takes it for Lodgok.".to_owned() } else { format!("Bring it to {}.", shop(vendor).0) }
}

/// A plain `/deliver` that fills nothing: at a shop on today's board, or anywhere else (a classroom after a castle
/// request, the open world), where "this shop" would make no sense.
pub fn nothing_wanted(at_a_board_shop: bool) -> &'static str {
    if at_a_board_shop { "Nothing you carry is wanted at this shop today." } else { "Commissions are delivered at the shop that posted them." }
}

/// `OPENHL_COMMISSIONS=0`: no commission board.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_COMMISSIONS"))
}

/// `OPENHL_COMMISSION_LIVING_PAY=0`: commissions pay `commission_pay_mul` × the static scaled shop price.
pub fn living_pay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_COMMISSION_LIVING_PAY"))
}

/// `OPENHL_COMMISSION_SPREAD=0`: the whole budget and every order open at midnight UTC, and an account
/// is limited only by its share of each order.
pub fn spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_COMMISSION_SPREAD"))
}

/// The value a commission's pay is based on: the item's living value (economy integrity), or the
/// scaled shop price with `OPENHL_COMMISSION_LIVING_PAY=0`.
pub fn pay_basis(shop: u32, market: Option<&crate::economy::exchange::Market>, item: &str, now: i64) -> u32 {
    if living_pay() { crate::economy::living_value(market, item, shop, now, COMMISSION_MIN_TRADES.get(), COMMISSION_NO_HISTORY_FRAC.get()) } else { shop }
}

/// The most commission gold one account takes in a day with this budget.
pub fn account_daily_cap(budget: u32) -> u32 {
    ((budget as f32 * COMMISSION_ACCOUNT_DAILY_SHARE.get()).ceil() as u32).max(COMMISSION_ACCOUNT_DAILY_MIN.get())
}

/// Why a delivery can take nothing more now (economy integrity): an order's or the day's slice not
/// open yet, or the account's day used up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Free,
    NotYet,
    AccountDay,
}

/// [`units_to_take`] with the day spread out (`OPENHL_COMMISSION_SPREAD=0`: just that): only the
/// slices of the order and of the budget opened by `unix`, and within the account's day
/// (`account_paid`: its commission gold today).
pub fn units_to_take_now(carried: u32, row: &CommissionRow, account_delivered: u32, account_paid: u32, book: &CommissionDay, unix: i64) -> (u32, Held) {
    if !spread() {
        return (units_to_take(carried, row, account_delivered, book), Held::Free);
    }
    units_to_take_at(carried, row, account_delivered, account_paid, book, unix, COMMISSION_TRANCHES.get(), crate::economy::ACCOUNT_PACE_FLOOR.get())
}

/// rc154 (`OPENHL_COMMISSION_WHOLE_UNIT=0`: a unit waits until the opened slices cover its whole pay).
pub fn whole_unit_pace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_COMMISSION_WHOLE_UNIT"))
}

/// [`units_to_take_now`] with the slices and the account's pace given (the econ sims compare them):
/// the order's and the budget's slices opened by `unix` (`tranches`), and the account's daily cap
/// paced through the day (`economy::paced`, `pace_floor` ≥ 1: the whole cap at once).
#[allow(clippy::too_many_arguments)]
pub fn units_to_take_at(carried: u32, row: &CommissionRow, account_delivered: u32, account_paid: u32, book: &CommissionDay, unix: i64, tranches: u32, pace_floor: f32) -> (u32, Held) {
    units_to_take_paced(carried, row, account_delivered, account_paid, book, unix, tranches, pace_floor, whole_unit_pace())
}

/// [`units_to_take_at`] with rc154's whole-unit rule given ([`whole_unit_pace`]).
#[allow(clippy::too_many_arguments)]
pub fn units_to_take_paced(carried: u32, row: &CommissionRow, account_delivered: u32, account_paid: u32, book: &CommissionDay, unix: i64, tranches: u32, pace_floor: f32, whole: bool) -> (u32, Held) {
    let n = units_to_take(carried, row, account_delivered, book);
    if n == 0 {
        return (n, Held::Free);
    }
    let pay = row.unit_pay.max(1);
    let order_open = crate::economy::released(row.qty, unix, tranches).saturating_sub(row.delivered);
    let budget_open = crate::economy::released(book.budget, unix, tranches).saturating_sub(book.paid);
    let mut open = order_open.min(budget_open / pay);
    let cap = account_daily_cap(book.budget);
    let pace_open = crate::economy::paced(cap, unix, tranches, pace_floor).saturating_sub(account_paid);
    let mut mine = pace_open / pay;
    // rc154: a unit dearer than one slice is taken whole once anything of the slices is open (the day's budget and
    // the account's cap still hold it); before, a 60 g Focus on an 80 g board waited for 23:00 UTC. Cheaper units
    // keep the hourly trickle.
    if whole {
        let t = tranches.max(1);
        if open == 0 && order_open > 0 && budget_open > 0 && pay > book.budget.div_ceil(t) {
            open = 1;
        }
        if mine == 0 && pace_open > 0 && pay > cap.div_ceil(t) && cap.saturating_sub(account_paid) >= pay {
            mine = 1;
        }
    }
    let take = n.min(open).min(mine);
    let held = if take > 0 {
        Held::Free
    } else if cap.saturating_sub(account_paid) < pay {
        Held::AccountDay
    } else {
        Held::NotYet
    };
    (take, held)
}

/// `OPENHL_HAPPENING_ORDERS=0`: no happening orders and no reserve for them (fun pass 2).
pub fn happening_orders_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_HAPPENING_ORDERS"))
}

/// The share the board holds back for happenings (0 with `OPENHL_HAPPENING_ORDERS=0`).
fn reserve() -> f32 {
    if happening_orders_enabled() { HAPPENING_RESERVE.get().clamp(0.0, 0.9) } else { 0.0 }
}

/// `OPENHL_CROWD_BUYS=0`: no Market Day crowd buys and no hold-back for them (lore-loop §5).
pub fn crowd_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_CROWD_BUYS"))
}

/// Lore-loop §5: the share of the day's budget the board holds back for the Market Day crowd's buys
/// (0 with `OPENHL_CROWD_BUYS=0`).
pub fn crowd_share() -> f32 {
    if crowd_enabled() { CROWD_SHARE.get().clamp(0.0, 0.5) } else { 0.0 }
}

/// The part of the day's budget the board itself may promise (the rest waits for happenings and the crowd).
pub fn board_budget(budget: u32) -> u32 {
    board_budget_for(budget, crowd_share())
}

/// [`board_budget`] with the crowd's share given (the sims compare it).
pub fn board_budget_for(budget: u32, crowd: f32) -> u32 {
    (budget as f32 * (1.0 - reserve() - crowd).max(0.0)).floor() as u32
}

/// The board's orders less the happening reserve and the crowd's share (each order's units × the rest,
/// at least one): on a server whose board doesn't reach the budget they still come out of the board, so
/// happenings' orders and the crowd never add gold to the day.
pub fn reserve_board(board: &[(String, String, u32)]) -> Vec<(String, String, u32)> {
    reserve_board_for(board, crowd_share())
}

/// [`reserve_board`] with the crowd's share given.
pub fn reserve_board_for(board: &[(String, String, u32)], crowd: f32) -> Vec<(String, String, u32)> {
    let keep = (1.0 - reserve() - crowd).max(0.05);
    board.iter().map(|(v, i, q)| (v.clone(), i.clone(), ((*q as f32 * keep).floor() as u32).max(1))).collect()
}

/// What happenings may still post today: the reserve the board gave up (its own orders' value ×
/// reserve / (1 - reserve - crowd)) less what happenings already posted, within the budget left.
pub fn happening_room(rows: &[CommissionRow], budget: u32) -> u32 {
    happening_room_for(rows, budget, crowd_share())
}

/// [`happening_room`] with the crowd's share given.
pub fn happening_room_for(rows: &[CommissionRow], budget: u32, crowd: f32) -> u32 {
    let value = |f: &dyn Fn(&CommissionRow) -> bool| rows.iter().filter(|r| f(r)).map(|r| r.qty as u64 * r.unit_pay as u64).sum::<u64>();
    let board = value(&|r| r.event.is_empty());
    let happenings = value(&|r| r.event.starts_with("happening:"));
    let committed = value(&|_| true);
    let r = reserve() as f64;
    let keep = (1.0 - r - crowd as f64).max(0.05);
    let pot = if r >= 1.0 { 0 } else { (board as f64 * r / keep).floor() as u64 };
    pot.saturating_sub(happenings).min((budget as u64).saturating_sub(committed)).min(u32::MAX as u64) as u32
}

/// Lore-loop §5: the crowd's pot for a day with this budget.
pub fn crowd_pot(budget: u32, crowd: f32) -> u32 {
    (budget as f32 * crowd.max(0.0)).floor() as u32
}

/// Fun pass 2: the order a cleared happening posts ([`HAPPENING_ORDERS`]): (shopkeeper, HL item, units).
pub fn happening_order(happening: &str) -> Option<(String, String, u32)> {
    HAPPENING_ORDERS.get().split(',').find_map(|e| {
        let mut p = e.trim().split(':');
        let (h, v, i, q) = (p.next()?, p.next()?, p.next()?, p.next()?.parse::<u32>().ok()?);
        (h == happening && !v.is_empty() && !i.is_empty() && q > 0).then(|| (v.to_owned(), i.to_owned(), q))
    })
}

/// Fun pass 2: appends a cleared happening's order to the day's `rows`, sized to what `book`'s budget
/// doesn't already pay or promise (the econ sims use it directly).
pub fn post_happening_row(rows: &mut Vec<CommissionRow>, book: &CommissionDay, day: i64, happening: &str, serial: u32, order: (String, String, u32), unit_pay: u32) -> Option<CommissionRow> {
    post_happening_row_for(rows, book, day, happening, serial, order, unit_pay, crowd_share())
}

/// [`post_happening_row`] with the crowd's share given (the sims).
#[allow(clippy::too_many_arguments)]
pub fn post_happening_row_for(rows: &mut Vec<CommissionRow>, book: &CommissionDay, day: i64, happening: &str, serial: u32, order: (String, String, u32), unit_pay: u32, crowd: f32) -> Option<CommissionRow> {
    let left = book.budget.saturating_sub(book.paid).saturating_sub(promised(rows).min(u32::MAX as u64) as u32).min(happening_room_for(rows, book.budget, crowd));
    let (vendor, item, qty) = order;
    let wants = vec![(format!("commission_{happening}_{serial}"), vendor, item, qty, unit_pay, format!("happening:{happening}"))];
    let row = fit(day, left, &wants).into_iter().find(|r| !rows.iter().any(|x| x.id == r.id))?;
    rows.push(row.clone());
    Some(row)
}

/// The shopkeeper's line for a happening's order.
pub fn happening_text(happening: &str, vendor: &str, item: &str, qty: u32) -> String {
    let label = super::model::item_label(item);
    match happening {
        "poacher_raid" => format!("Leona Peck has taken in the beasts the poachers had penned at the den. She needs {qty} {label} to feed them."),
        "incursion_poacher" => format!("Leona Peck is treating beasts the poachers hurt and needs {qty} {label} for their wounds."),
        "incursion_ashwinder" => format!("J. Pippin is short of potions for the wardens hurt fighting the Ashwinders: {qty} {label} wanted."),
        "incursion_goblin" => format!("Ranrok's loyalists wrecked the market stalls. Tomes and Scrolls wants {qty} {label} to conjure the repairs."),
        "incursion_spider" => format!("The swarm is broken, and J. Pippin will brew Maxima from what it left: {qty} {label} wanted."),
        RUSH_HAPPENING => format!("{} wants {qty} {label} before the Saturday rush.", shop(vendor).0),
        UNREST_HAPPENING if vendor == LODGOK => format!("Lodgok, who stands with the wizards against Ranrok, wants {qty} {label} kept out of the loyalists' hands. Gringotts' agent behind Honeydukes' counter takes it for him."),
        _ => format!("{} posts an order for {qty} {label}.", shop(vendor).0),
    }
}

/// `OPENHL_MARKET_EVENTS=0`: no market events.
pub fn events_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_MARKET_EVENTS"))
}

static QUEUE: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// A player asked to deliver to a commission (`inst`; empty = the shop they stand at).
pub fn queue_delivery(name: &str, inst: String) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_owned(), inst));
}

fn take_queue() -> Vec<(String, String)> {
    std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// HL's shop names and their `Locations` rows (the waypoint).
fn beast_shop_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_BEAST_SHOP_PLACE"))
}

/// Hamlet boards: a hamlet's shopkeeper (HL `VendorStocks`), how the board names them, their hamlet (HL
/// `HamletLocations`) and the `Locations` row of their counter (`Schedule_Overland`'s vendor activity).
pub struct HamletShop {
    pub vendor: &'static str,
    pub name: &'static str,
    pub hamlet: &'static str,
    pub place: &'static str,
}

/// Every hamlet with a shopkeeper (Crispin Dunn's stall in Aranshire opens only after his quest, so Edgar Adley's
/// takes Aranshire's orders; Marianne Moffett has no counter in HL's schedules).
pub const HAMLET_SHOPS: &[HamletShop] = &[
    HamletShop { vendor: "AgnesCoffey", name: "Agnes Coffey in Bainburgh", hamlet: "Bainburgh", place: "HAM_BaghanTaigh_Vendor" },
    HamletShop { vendor: "BernardNdiaye", name: "Bernard Ndiaye in Feldcroft", hamlet: "Feldcroft", place: "HAM_Feldcroft_Vendor" },
    HamletShop { vendor: "ClaireBeaumont", name: "Claire Beaumont in Upper Hogsfield", hamlet: "Upper Hogsfield", place: "HAM_Stirling_Vendor" },
    HamletShop { vendor: "CliffordCromwell", name: "Clifford Cromwell in Marunweem", hamlet: "Marunweem", place: "HAM_Marunweem_Vendor" },
    HamletShop { vendor: "EdgarAdley", name: "Edgar Adley in Aranshire", hamlet: "Aranshire", place: "HAM_Hearth_Vendor_Eddie" },
    HamletShop { vendor: "EddieThistlewood", name: "Eddie Thistlewood in Brocburrow", hamlet: "Brocburrow", place: "HAM_Motherwell_Vendor" },
    HamletShop { vendor: "FatimahLawang", name: "Fatimah Lawang in Keenbridge", hamlet: "Keenbridge", place: "HAM_Keenbridge_Vendor" },
    HamletShop { vendor: "HermenegildaNavarro", name: "Hermenegilda Navarro in Cragcroft", hamlet: "Cragcroft", place: "HAM_Cragcroft_Vendor" },
    HamletShop { vendor: "IndiraWolff", name: "Indira Wolff in Pitt-Upon-Ford", hamlet: "Pitt-Upon-Ford", place: "HAM_PittUponFord_Vendor" },
    HamletShop { vendor: "JalalSehmi", name: "Jalal Sehmi in Lower Hogsfield", hamlet: "Lower Hogsfield", place: "HAM_Larkhall_Vendor" },
    HamletShop { vendor: "PadraicHaggarty", name: "Padraic Haggarty in Irondale", hamlet: "Irondale", place: "HAM_Irondale_Vendor" },
];

/// A hamlet's shopkeeper, if `vendor` is one.
pub fn hamlet(vendor: &str) -> Option<&'static HamletShop> {
    HAMLET_SHOPS.iter().find(|h| h.vendor == vendor)
}

pub fn shop(vendor: &str) -> (&'static str, &'static str) {
    if let Some(h) = hamlet(vendor) {
        return (h.name, h.place);
    }
    match vendor {
        "PercivalPippin" => ("J. Pippin's Potions", "HM_JPippensPotions"),
        "TimothyTeasdale" => ("The Magic Neep", "HM_MagicNeep"),
        "FlorenceGreen" => ("Dogweed and Deathcap", "HM_DogweednDeathcap"),
        // rc150: HL's place for Brood and Peck is `HM_BeastShop`; `HM_BroodandPeck` is no HL location, so its orders had no
        // waypoint and its closed-shop rule never found the door. `OPENHL_BEAST_SHOP_PLACE=0`: the old id.
        "LeonaPeck" => ("Brood and Peck", if beast_shop_place() { "HM_BeastShop" } else { "HM_BroodandPeck" }),
        "AugustusHill" => ("Gladrags Wizardwear", "HM_GladragsWizardwear"),
        "AlbieWeekes" => ("Spintwitches Sporting Needs", "HM_Spintwitches"),
        "ThomasBrown" => ("Tomes and Scrolls", "HM_TomesnScrolls"),
        // Lore-loop §1: no body of his in Hogsmeade; his order waits at Gringotts' agent.
        LODGOK => ("Lodgok", "HM_HoneydukesCounter"),
        _ => ("a Hogsmeade shop", "HM_ThePlaza"),
    }
}

/// `vendor:item:units` entries.
pub fn parse_board(s: &str) -> Vec<(String, String, u32)> {
    s.split(',')
        .filter_map(|e| {
            let mut p = e.trim().split(':');
            let (v, i, q) = (p.next()?, p.next()?, p.next()?.parse().ok()?);
            (!v.is_empty() && !i.is_empty() && q > 0).then(|| (v.to_owned(), i.to_owned(), q))
        })
        .collect()
}

/// One unit's pay for an item of scaled NPC price `price`.
pub fn unit_pay(price: u32, mul: f32, market_day: bool) -> u32 {
    let m = PAY_MUL.get() * mul.max(0.0) * if market_day { MARKET_DAY_MUL.get() } else { 1.0 };
    ((price as f64 * m as f64 - 1e-3).ceil() as u32).max(1)
}

/// The day's budget from yesterday's active seconds.
pub fn budget_for(yesterday_active_s: i64) -> u32 {
    let h = (yesterday_active_s.max(0) as f32 / 3600.0).max(MIN_ACTIVE_HOURS.get());
    (h * BUDGET_PER_ACTIVE_HOUR.get() as f32).floor() as u32
}

/// [`COMMISSIONS`]' orders scaled to yesterday's active time ([`COMMISSION_BOARD_HOURS`]).
pub fn scale_board(board: &[(String, String, u32)], yesterday_active_s: i64) -> Vec<(String, String, u32)> {
    scale_board_for(board, yesterday_active_s, COMMISSION_BOARD_HOURS.get())
}

/// [`scale_board`] for a board sized for `per` active hours (0: unscaled).
pub fn scale_board_for(board: &[(String, String, u32)], yesterday_active_s: i64, per: f32) -> Vec<(String, String, u32)> {
    if per <= 0.0 {
        return board.to_vec();
    }
    let f = (yesterday_active_s.max(0) as f32 / 3600.0).max(MIN_ACTIVE_HOURS.get()) / per;
    board.iter().map(|(v, i, q)| (v.clone(), i.clone(), ((*q as f32 * f).round() as u32).max(1))).collect()
}

/// The galleons a board still promises: undelivered units × their pay.
pub fn promised(rows: &[CommissionRow]) -> u64 {
    rows.iter().map(|r| r.qty.saturating_sub(r.delivered) as u64 * r.unit_pay as u64).sum()
}

/// Hamlet boards ([`HAMLET_ORDERS`] parsed as `spec`): the day's hamlet orders (shopkeeper, HL item, units). Each
/// hamlet shopkeeper posts its entries in turn by the day, and a second order for an entry a market event in force
/// wants (`events`); never an item its own shop sells (`own`: shopkeeper, item). Year 1-2 goods come first.
pub fn hamlet_wants(day: i64, spec: &[(String, String, u32)], events: &[MarketEvent], own: impl Fn(&str, &str) -> bool) -> Vec<(String, String, u32)> {
    let wanted: Vec<&str> = events.iter().flat_map(|e| e.commissions()).map(|c| c.1).collect();
    let mut vendors: Vec<&str> = vec![];
    for (v, _, _) in spec {
        if hamlet(v).is_some() && !vendors.contains(&v.as_str()) {
            vendors.push(v);
        }
    }
    let mut out = vec![];
    for (n, v) in vendors.into_iter().enumerate() {
        let mine: Vec<&(String, String, u32)> = spec.iter().filter(|e| e.0 == v && !own(v, &e.1)).collect();
        if mine.is_empty() {
            continue;
        }
        let turn = mine[(day + n as i64).rem_euclid(mine.len() as i64) as usize];
        if let Some(ev) = mine.iter().find(|e| wanted.contains(&e.1.as_str()))
            && ev.1 != turn.1
        {
            out.push((*ev).clone());
        }
        out.push(turn.clone());
    }
    // A Year 1-2 student's goods first, so a small budget still posts one of them.
    out.sort_by_key(|w| !year_two_good(&w.1));
    out
}

/// A good a Year 1-2 student makes: the Potions classes' potion or a by-product of the Herbology classes' seeds in
/// Years 1-2 (`shared::school::practical`).
pub fn year_two_good(item: &str) -> bool {
    taught_potion(item, 1, 2) || (1..=2).any(|y| (0..3).any(|s| shared::school::practical::class_seed(y, s).strip_suffix("_Seed").is_some_and(|p| item.strip_suffix("_Byproduct") == Some(p))))
}

/// Hamlet boards: the day's Hogsmeade board (`rows`, as it would be posted) shares its promise with the hamlet orders
/// `wants` at `pay` a unit. The hamlet orders get at most [`HAMLET_SHARE`] of what `rows` promise; the board's own
/// orders (not events' or happenings') give up spare units for what they took and none is dropped, so the day
/// never promises more than `rows` did alone.
pub fn share_with_hamlets(day: i64, mut rows: Vec<CommissionRow>, wants: &[(String, String, u32)], pay: impl Fn(&str) -> u32) -> Vec<CommissionRow> {
    let before = promised(&rows);
    if wants.is_empty() || before == 0 {
        return rows;
    }
    let defs: Vec<_> = wants.iter().enumerate().map(|(k, (v, i, q))| (format!("commission_hamlet_{k}"), v.clone(), i.clone(), *q, pay(i), String::new())).collect();
    // At least one unit of the first order (a Year 1-2 good, `hamlet_wants`) while the board holds it.
    let pot = (before as f64 * HAMLET_SHARE.get().clamp(0.0, 0.9) as f64).floor().min(u32::MAX as f64) as u32;
    let pot = if HAMLET_SHARE.get() > 0.0 { pot.max(defs[0].4).min(before.min(u32::MAX as u64) as u32) } else { 0 };
    let mut hamlets = fit(day, pot, &defs);
    let took = promised(&hamlets);
    if took == 0 {
        return rows;
    }
    let alone = rows.clone();
    let over = |rows: &[CommissionRow], hamlets: &[CommissionRow]| promised(rows) + promised(hamlets) > before;
    // A unit off each board order in turn, from the back, until the day fits. No board order is dropped whole:
    // when every order is down to one unit, the hamlets give up orders instead.
    while over(&rows, &hamlets) {
        let mut cut = false;
        for k in (0..rows.len()).rev() {
            if rows[k].event.is_empty() && rows[k].qty > 1 && over(&rows, &hamlets) {
                rows[k].qty -= 1;
                cut = true;
            }
        }
        if cut {
            continue;
        }
        if hamlets.pop().is_none() {
            break;
        }
    }
    if hamlets.is_empty() {
        return alone;
    }
    for r in rows.iter_mut().filter(|r| r.event.is_empty()) {
        r.house_points = house_points_of(r.qty);
    }
    rows.extend(hamlets);
    rows
}

/// Sizes orders to fit `budget`: `wants` = (definition id, vendor, item, units, pay per unit, event);
/// every order shrinks by the same factor; an order that would round to nothing keeps one unit while
/// the budget allows; the total promised never passes the budget.
pub fn fit(day: i64, budget: u32, wants: &[(String, String, String, u32, u32, String)]) -> Vec<CommissionRow> {
    let total: u64 = wants.iter().map(|w| w.3 as u64 * w.4 as u64).sum();
    let f = if total == 0 { 1.0 } else { (budget as f64 / total as f64).min(1.0) };
    let mut left = budget as u64;
    let mut out = vec![];
    for (def, vendor, item, qty, pay, event) in wants {
        if *pay == 0 {
            continue;
        }
        let mut q = ((*qty as f64) * f).floor() as u32;
        if q == 0 {
            q = 1;
        }
        q = q.min((left / *pay as u64) as u32);
        if q == 0 {
            continue;
        }
        left -= q as u64 * *pay as u64;
        out.push(CommissionRow { id: format!("{def}@d{day}"), day, vendor: vendor.clone(), item: item.clone(), qty: q, delivered: 0, unit_pay: *pay, house_points: house_points_of(q), event: event.clone() });
    }
    out
}

/// The day's board: the market events' orders first, then the usual board rotated by the day; rc153: with at
/// least one order a Year 2-4 student brews ([`brew_demand`]).
pub fn plan(day: i64, budget: u32, board: &[(String, String, u32)], events: &[MarketEvent], price: impl Fn(&str) -> u32, market_day: bool) -> Vec<CommissionRow> {
    plan_with(day, budget, board, events, price, market_day, brew_demand())
}

/// rc153 (`OPENHL_BOARD_BREW_DEMAND=0`: rc152's board, fit from the front of the day's rotation).
pub fn brew_demand() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_BOARD_BREW_DEMAND"))
}

/// rc153: a potion the Potions curriculum teaches (HL `PotionDefinition.PotionID`, `practical::class_potion`) in
/// Years `from..=to`.
fn taught_potion(item: &str, from: u8, to: u8) -> bool {
    let item = shared::inventory::base_item(item);
    (from..=to).any(|y| (0..2).any(|s| shared::school::practical::class_potion(y, s) == item))
}

/// rc153: a potion a Year 2-4 student brews and a Year 1 does not (Edurus, Maxima, Focus).
pub fn mid_year_brew(item: &str) -> bool {
    taught_potion(item, 2, 4) && !taught_potion(item, 1, 1)
}

/// [`plan`] with rc153's brew demand given. The board is fit from the front of the day's rotation, so on a small
/// budget only its first few lines are posted (rc152 live: no potion above Wiggenweld on days 20780 and 20781). On,
/// a day whose board carries no [`mid_year_brew`] order moves one of the board's such lines (taken in turn by the
/// day) to the front of the board, behind the market events' orders, and keeps the brewed lines that were posted
/// (Wiggenweld on its days); the lines at the back give way. Same orders, units and pay, and the same budget.
pub fn plan_with(day: i64, budget: u32, board: &[(String, String, u32)], events: &[MarketEvent], price: impl Fn(&str) -> u32, market_day: bool, demand: bool) -> Vec<CommissionRow> {
    plan_capped(day, budget, board, events, price, market_day, |_, p| p, demand)
}

/// [`plan_with`] with each order's pay cap (`post_today`: [`capped`], the shop cap; the caller still caps the rows).
/// The board is fit as rc152 (sized at the uncapped pay); a day that already asks for a [`mid_year_brew`] is posted
/// so. Else (`demand`) the moved board is sized at the pay it offers: sized before the cap, a Saturday's Maxima takes
/// 54 g of an 80 g day's board and pays 39 g, which pushed Wiggenweld off. It then promises no more than the rc152
/// board would have paid, or than the events' orders, the potion and the kept brewed lines alone, if more; the lines
/// at the back give way.
pub fn plan_capped(day: i64, budget: u32, board: &[(String, String, u32)], events: &[MarketEvent], price: impl Fn(&str) -> u32, market_day: bool, cap: impl Fn(&str, u32) -> u32, demand: bool) -> Vec<CommissionRow> {
    plan_full(day, budget, board, events, price, market_day, cap, demand, |_, p| p, 1)
}

/// rc157: [`plan_capped`] with the pricing profile's two board rules: each order's pay through `lift` ([`lifter`]:
/// [`COMMISSION_LIFT_MARGIN`]) before the board is sized, and the Year 2-4 potion order at `brew_min` units at
/// least when the budget holds them ([`brew_floor`]). `|_, p| p` and 1: [`plan_capped`] exactly.
pub fn plan_full(day: i64, budget: u32, board: &[(String, String, u32)], events: &[MarketEvent], price: impl Fn(&str) -> u32, market_day: bool, cap: impl Fn(&str, u32) -> u32, demand: bool, lift: impl Fn(&str, u32) -> u32, brew_min: u32) -> Vec<CommissionRow> {
    let rows = plan_lifted(day, budget, board, events, price, market_day, &cap, demand, lift);
    brew_floor(rows, budget, brew_min, &cap)
}

#[allow(clippy::too_many_arguments)]
fn plan_lifted(day: i64, budget: u32, board: &[(String, String, u32)], events: &[MarketEvent], price: impl Fn(&str) -> u32, market_day: bool, cap: &impl Fn(&str, u32) -> u32, demand: bool, lift: impl Fn(&str, u32) -> u32) -> Vec<CommissionRow> {
    let mut wants = vec![];
    for ev in events {
        for (k, (v, i, q, mul)) in ev.commissions().into_iter().enumerate() {
            wants.push((format!("commission_{}_{k}", ev.id()), v.to_owned(), i.to_owned(), q, lift(i, unit_pay(price(i), mul, market_day)), ev.id().to_owned()));
        }
    }
    let n = board.len().max(1);
    let start = day.rem_euclid(n as i64) as usize;
    let mut lines = vec![];
    for k in 0..board.len() {
        let (v, i, q) = &board[(start + k) % n];
        lines.push((format!("commission_{k}"), v.clone(), i.clone(), *q, lift(i, unit_pay(price(i), 1.0, market_day)), String::new()));
    }
    let events_n = wants.len();
    wants.extend(lines.iter().cloned());
    let rows = fit(day, budget, &wants);
    if !demand || rows.iter().any(|r| mid_year_brew(&r.item)) {
        return rows;
    }
    let posted = |rows: &[CommissionRow], def: &str| rows.iter().any(|r| r.id.split('@').next() == Some(def));
    let def = |r: &CommissionRow| r.id.split('@').next().unwrap_or(&r.id).to_owned();
    let paid = |rows: &[CommissionRow]| rows.iter().map(|r| r.qty as u64 * cap(&r.item, r.unit_pay) as u64).sum::<u64>();
    let old_paid = paid(&rows);
    for w in &mut wants {
        w.4 = cap(&w.2, w.4);
    }
    for l in &mut lines {
        l.4 = cap(&l.2, l.4);
    }
    // The board's Year 2-4 potion lines in board order, taken in turn by the day.
    let mut picks: Vec<usize> = (0..lines.len()).filter(|&k| mid_year_brew(&lines[k].2)).collect();
    picks.sort_by_key(|&k| (k + start) % n);
    if picks.is_empty() {
        return rows;
    }
    let turn = day.rem_euclid(picks.len() as i64) as usize;
    picks.rotate_left(turn);
    let kept: Vec<usize> = (0..lines.len()).filter(|&k| taught_potion(&lines[k].2, 1, 7) && posted(&rows, &lines[k].0)).collect();
    let mut fallback = None;
    for c in picks {
        let mut order = vec![c];
        order.extend(kept.iter().copied().filter(|&k| k != c));
        let rest: Vec<usize> = (0..lines.len()).filter(|k| !order.contains(k)).collect();
        order.extend(rest.iter().copied());
        let moved: Vec<_> = wants[..events_n].iter().cloned().chain(order.iter().map(|&k| lines[k].clone())).collect();
        let mut got = fit(day, budget, &moved);
        if !posted(&got, &lines[c].0) {
            continue;
        }
        // No more gold than before: the lines at the back give way.
        let back = |r: &CommissionRow| rest.iter().any(|&k| lines[k].0 == def(r));
        let front: Vec<CommissionRow> = got.iter().filter(|r| !back(r)).cloned().collect();
        let limit = old_paid.max(paid(&front));
        while paid(&got) > limit {
            let Some(at) = got.iter().rposition(back) else { break };
            got.remove(at);
        }
        if kept.iter().all(|&k| posted(&got, &lines[k].0)) {
            return got;
        }
        // No pick fits beside them: the one leaving the most orders.
        if fallback.as_ref().is_none_or(|f: &Vec<CommissionRow>| got.len() > f.len()) {
            fallback = Some(got);
        }
    }
    fallback.unwrap_or(rows)
}

/// The most units of an order of `qty` one account may deliver ([`ACCOUNT_SHARE`]).
pub fn account_share(qty: u32) -> u32 {
    ((qty as f32 * ACCOUNT_SHARE.get()).ceil() as u32).max(1)
}

/// rc157: the most units of `row` one account may deliver: [`account_share`], or all of a board's Year 2-4 potion
/// order no bigger than [`COMMISSION_BREW_MIN_UNITS`] (> 1), the order [`brew_floor`] sized for one brewer's day.
pub fn row_share(row: &CommissionRow) -> u32 {
    row_share_with(row, COMMISSION_BREW_MIN_UNITS.get())
}

/// [`row_share`] at a given [`COMMISSION_BREW_MIN_UNITS`].
pub fn row_share_with(row: &CommissionRow, min: u32) -> u32 {
    if min > 1 && row.qty <= min && row.event.is_empty() && mid_year_brew(&row.item) { row.qty } else { account_share(row.qty) }
}

/// rc157: the board's first Year 2-4 potion order ([`mid_year_brew`], not an event's) raised to `min` units when the
/// day's `budget` holds them at the capped pay; the other board lines at the back (not events', not potions) give way
/// first. When even that does not fit, the board as planned. `min` <= 1: unchanged.
pub fn brew_floor(rows: Vec<CommissionRow>, budget: u32, min: u32, cap: &impl Fn(&str, u32) -> u32) -> Vec<CommissionRow> {
    if min <= 1 {
        return rows;
    }
    let Some(at) = rows.iter().position(|r| r.event.is_empty() && mid_year_brew(&r.item)) else { return rows };
    if rows[at].qty >= min {
        return rows;
    }
    let paid = |rows: &[CommissionRow]| rows.iter().map(|r| r.qty as u64 * cap(&r.item, r.unit_pay) as u64).sum::<u64>();
    let mut got = rows.clone();
    got[at].qty = min;
    got[at].house_points = house_points_of(min);
    let id = got[at].id.clone();
    while paid(&got) > budget as u64 {
        let Some(k) = got.iter().rposition(|r| r.id != id && r.event.is_empty() && !taught_potion(&r.item, 1, 7)) else { break };
        got.remove(k);
    }
    if paid(&got) <= budget as u64 { got } else { rows }
}

/// rc157: an order's pay `pay` lifted ([`COMMISSION_LIFT_MARGIN`] `margin` > 0) for a brew whose `inputs` are (scaled
/// shop price, the least a shop asks, living value, units) per brew of `yield_qty`: to what the inputs cost with the
/// one input that saves the most bought at its living value (a player's, or grown or gathered) and the rest at the
/// shops, plus `margin`; never to what every input costs at the shops' floors (buying them all still loses at least
/// 1 g: the gatherer stays needed) nor past `own_cap` (the potion's own [`shop_cap`]: buying it at the shop to deliver
/// never pays). A pay already above that, or a brew no input of which is cheaper from a player, is unchanged.
pub fn lift_pay(pay: u32, inputs: &[(u32, u32, u32, u32)], yield_qty: u32, margin: f32, own_cap: Option<u32>) -> u32 {
    if margin <= 0.0 || inputs.is_empty() {
        return pay;
    }
    let y = yield_qty.max(1) as f64;
    let shop = inputs.iter().map(|(s, _, _, q)| *s as f64 * *q as f64).sum::<f64>() / y;
    let floor = inputs.iter().map(|(_, f, _, q)| *f as f64 * *q as f64).sum::<f64>() / y;
    let save = inputs.iter().map(|(s, _, fair, q)| s.saturating_sub(*fair) as f64 * *q as f64).fold(0.0, f64::max) / y;
    if save <= 0.0 {
        return pay;
    }
    let target = ((shop - save) * (1.0 + margin as f64) - 1e-3).ceil().max(0.0) as u32;
    let ceiling = (floor.ceil() as u32).saturating_sub(1);
    pay.max(target.min(ceiling).min(own_cap.unwrap_or(u32::MAX)))
}

/// rc157: the least any shop line of `item` ever asks (its floor), if a shop sells it.
pub fn shop_floor(item: &str, stock: Option<&crate::economy::stock::ShopStock>) -> Option<u32> {
    stock?.lines.iter().filter(|((_, i), _)| i == item).map(|(_, l)| crate::economy::stock::unit_price(l.base, f32::MAX, l.target, 1.0)).min()
}

/// rc157: [`lift_pay`] for a board order (`plan_full`'s `lift`): HL's recipe for the potion (`crafts`), its
/// ingredients' scaled shop prices (`buy`), floors (`stock`) and living values (`fair`), at `margin`. Not a brew,
/// or `margin` 0: the pay as it is.
pub fn lifter<'a>(crafts: Option<&'a crate::gathering::CraftCatalog>, buy: impl Fn(&str) -> u32 + 'a, fair: impl Fn(&str) -> u32 + 'a, stock: Option<&'a crate::economy::stock::ShopStock>, margin: f32) -> impl Fn(&str, u32) -> u32 + 'a {
    move |item: &str, pay: u32| {
        if margin <= 0.0 {
            return pay;
        }
        let Some(p) = crafts.and_then(|c| c.potions.get(shared::inventory::base_item(item))).filter(|p| !p.ingredients.is_empty()) else { return pay };
        let inputs: Vec<(u32, u32, u32, u32)> = p.ingredients.iter().map(|(i, q)| {
            let s = buy(i);
            (s, shop_floor(i, stock).unwrap_or(s), fair(i), *q)
        }).collect();
        lift_pay(pay, &inputs, p.yield_qty, margin, shop_cap(item, stock))
    }
}

/// rc124: the house points one account can earn on an order of `qty` (one per [`HP_PER_UNITS`] of its share;
/// rc123 promised one on a 1-unit order, which paid none).
pub fn account_house_points(qty: u32) -> u32 {
    account_share(qty).checked_div(HP_PER_UNITS.get()).unwrap_or(0)
}

/// rc124: the house points a whole order of `qty` pays (stored on its row; rc123 stored at least one).
pub fn house_points_of(qty: u32) -> u32 {
    qty.checked_div(HP_PER_UNITS.get()).unwrap_or(0)
}

/// How many units one delivery takes: what is carried, what the order still wants, the account's
/// share left, and what the day's budget still covers.
pub fn units_to_take(carried: u32, row: &CommissionRow, account_delivered: u32, book: &CommissionDay) -> u32 {
    let share = row_share(row);
    let budget_units = book.budget.saturating_sub(book.paid) / row.unit_pay.max(1);
    carried.min(row.qty.saturating_sub(row.delivered)).min(share.saturating_sub(account_delivered)).min(budget_units)
}

type BoardLoad = Mutex<mpsc::Receiver<anyhow::Result<crate::store::exchange::Board>>>;

/// The day's board, its book, and each account's deliveries.
#[derive(Resource, Default)]
pub struct Board {
    pub day: i64,
    pub rows: Vec<CommissionRow>,
    pub book: CommissionDay,
    /// Active player-seconds yesterday (sizes today's budget).
    pub yesterday_s: i64,
    /// (commission, account) → units delivered.
    pub accounts: HashMap<(String, i64), u32>,
    pub loaded: bool,
    loading: Option<BoardLoad>,
    /// Event ids whose orders are on today's board.
    posted_events: HashSet<String>,
    /// Definitions on the quest screen need replacing.
    defs_dirty: bool,
    /// Fun pass 2: a happening's order -> (until Unix s, the accounts that took part): only they may
    /// deliver to it until then (in memory: a restart opens it to all).
    pub priority: HashMap<String, (i64, HashSet<i64>)>,
    /// Lore-loop §1: today's Goblin Unrest order was looked at (posted, or no room for it).
    unrest_tried: bool,
    /// Lore-loop §3: the game Friday (`worldloop::market_day_id`) whose rush order was looked at.
    rush_tried: Option<i64>,
    /// Shared store phase 3: deliveries waiting for the stored board's room.
    reserved: Vec<Reserved>,
    /// Shared store phase 3: reload the board from the store in the background (another realm changed it).
    pub refresh: bool,
    refreshing: Option<BoardLoad>,
}

impl Board {
    /// Adds the orders of events that started (sized to what the budget doesn't already promise).
    pub fn post_events(&mut self, events: &[MarketEvent], price: impl Fn(&str) -> u32, market_day: bool, stock: Option<&crate::economy::stock::ShopStock>) -> Vec<CommissionRow> {
        let new: Vec<MarketEvent> = events.iter().copied().filter(|e| !self.posted_events.contains(e.id()) && !e.commissions().is_empty()).collect();
        if new.is_empty() {
            return vec![];
        }
        let left = self.book.budget.saturating_sub(self.book.paid).saturating_sub(promised(&self.rows).min(u32::MAX as u64) as u32);
        let mut rows: Vec<CommissionRow> = plan(self.day, left, &[], &new, price, market_day).into_iter().filter(|r| !self.rows.iter().any(|x| x.id == r.id)).collect();
        cap_rows(&mut rows, stock);
        for e in &new {
            self.posted_events.insert(e.id().to_owned());
        }
        self.rows.extend(rows.iter().cloned());
        self.defs_dirty = true;
        rows
    }

    /// Fun pass 2: posts a cleared happening's order (`serial` keeps ids apart within the day), sized
    /// to what the day's budget doesn't already promise; `accounts` have first claim until `until`.
    pub fn post_happening(&mut self, happening: &str, serial: u32, order: (String, String, u32), unit_pay: u32, accounts: HashSet<i64>, until: i64) -> Option<CommissionRow> {
        let row = post_happening_row(&mut self.rows, &self.book, self.day, happening, serial, order, unit_pay)?;
        if until > 0 && !accounts.is_empty() {
            self.priority.insert(row.id.clone(), (until, accounts));
        }
        self.defs_dirty = true;
        Some(row)
    }

    /// Fun pass 2: may `account` deliver to `row` now? (`Err`: open to all from this Unix second.)
    pub fn priority_for(&self, row: &str, account: i64, unix: i64) -> Result<(), i64> {
        match self.priority.get(row) {
            Some((until, who)) if unix < *until && !who.contains(&account) => Err(*until),
            _ => Ok(()),
        }
    }

    fn row(&self, inst: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.id == inst || r.id.split('@').next() == Some(inst))
    }
}

/// The quest definition shown for a commission.
pub fn def_of(r: &CommissionRow, at: Option<Vec3>) -> QuestDef {
    let (shop_name, _) = shop(&r.vendor);
    // Economy Stage G: a gear-class order (Gladrags' "Rare gear, any slot") has its own name.
    let item = crate::worldloop::class_label(&r.item).unwrap_or_else(|| super::model::item_label(&r.item));
    // rc124: the house point only where one account's share can earn it.
    let points = if account_house_points(r.qty) > 0 { format!(", and a house point for every {} you deliver", HP_PER_UNITS.get()) } else { String::new() };
    let pay = format!("{} Galleons for each{points}. Anyone may deliver; it closes when it is full.", r.unit_pay);
    let reason = why(r);
    let text = if r.vendor == LODGOK || r.event.starts_with("happening:") {
        format!("{reason} {pay}")
    } else if reason.is_empty() {
        format!("{shop_name} wants {} {item}. Bring them to the shop: {pay}", r.qty)
    } else {
        format!("{reason} {shop_name} wants {} {item}. Bring them to the shop: {pay}", r.qty)
    };
    let mut d = QuestDef::new(r.id.split('@').next().unwrap_or(&r.id), QuestKind::Commission, Txt::en(format!("{shop_name}: {} x {item}", r.qty)), Txt::en(text));
    d.giver = Some(shop_name.to_owned());
    d.repeat = Repeat::Daily;
    d.auto = true;
    let commission = deliver_to_order().then(|| d.id.clone());
    d.objectives = vec![ObjDef::new(Matcher::Deliver { item: r.item.clone(), commission }, r.qty, format!("Deliver {item} to {shop_name}")).at(at)];
    d
}

/// rc155: a delivery advances only the journal entry of the order it filled (`OPENHL_COMMISSION_DELIVER_TO=0`: every
/// open order for the same item, rc154: live, Moonstone delivered to Tomes and Scrolls also completed Lodgok's Moonstone
/// order in the journal, unpaid, and Lodgok's own delivery later advanced nothing).
pub fn deliver_to_order() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_COMMISSION_DELIVER_TO"))
}

/// The scaled NPC price of an item (the catalog's buy price).
fn price_of<'a>(items: Option<&'a crate::inventory::ItemCatalog>, market: Option<&'a crate::economy::exchange::Market>, now: i64) -> impl Fn(&str) -> u32 + 'a {
    // Economy Stage G: a gear-class order is priced by its class (`worldloop.rare_gear_price`).
    // Economy integrity: goods by their living value (`pay_basis`).
    move |i: &str| crate::worldloop::class_price(i).unwrap_or_else(|| pay_basis(items.map_or(1, |c| c.buy_price(i)), market, i, now))
}

/// The day's board: load (or plan and post) it, keep the quest definitions in step, follow the market
/// events, and count active player time.
fn tick_board(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut board: ResMut<Board>,
    mut events: ResMut<MarketEvents>,
    mut quests: ResMut<Quests>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
    school: Option<Res<crate::school::SchoolData>>,
    season: Option<Res<crate::seasons::ServerSeason>>,
    climate: Option<Res<crate::gathering::Climate>>,
    happenings: Res<super::happenings::Happenings>,
    // Economy integrity: the Exchange's price history (commission pay follows living values).
    market: Option<Res<crate::economy::exchange::Market>>,
    online: Query<&Persisted, With<ServerPlayer>>,
    mut next: Local<(f32, f32)>,
    (refresh, mut seen, stock, crafts): (Option<Res<crate::realm_sync::Refresh>>, Local<u64>, Option<Res<crate::economy::stock::ShopStock>>, Option<Res<crate::gathering::CraftCatalog>>),
) {
    let t = time.elapsed_secs();
    let unix = now();
    let day = unix.div_euclid(86_400);
    // Market events (every second).
    if t >= next.0 {
        next.0 = t + 1.0;
        let current = happenings.current.as_ref().map(|r| r.kind.id());
        let w = MarketWorld {
            holiday: season.as_deref().map_or(0, |s| s.holiday),
            full_moon: climate.as_deref().is_some_and(|c| c.full_moon),
            ashwinder_incursion: current.as_deref() == Some("incursion_ashwinder"),
            poacher_raid: current.as_deref() == Some("poacher_raid"),
        };
        if events.update(unix, w, MARKET_EVENT_CHANCE.get(), events_enabled()) {
            info!("economy: market events now: {}", if events.active.is_empty() { "none".to_owned() } else { events.titles() });
        }
    }
    // Active player time (every minute), for tomorrow's budget.
    if t >= next.1 {
        next.1 = t + 60.0;
        let secs = 60 * online.iter().filter(|p| !p.frozen).count() as i64;
        if secs > 0 {
            board.book.active_s += secs;
            if let Some(store) = store.as_deref() {
                store.save("commission active time", move |r| r.add_active_time(day, secs));
            }
        }
    }
    if !enabled() {
        return;
    }
    let market_day = crate::economy::exchange::market_day(unix);
    if board.day != day {
        *board = Board { day, ..default() };
    }
    if !board.loaded {
        match (board.loading.take(), store.as_deref()) {
            (None, Some(store)) => board.loading = Some(Mutex::new(store.call(move |r| r.load_commissions(day)))),
            (None, None) => {
                board.loaded = true;
                post_today(&mut board, None, &events, items.as_deref(), market.as_deref(), market_day, stock.as_deref(), crafts.as_deref());
            }
            (Some(rx), _) => {
                let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
                match got {
                    Err(mpsc::TryRecvError::Empty) => board.loading = Some(rx),
                    Ok(Ok((rows, days, accounts))) => {
                        board.yesterday_s = days.iter().find(|d| d.day == day - 1).map_or(0, |d| d.active_s);
                        if let Some(b) = days.iter().find(|d| d.day == day) {
                            board.book = *b;
                        }
                        board.accounts = accounts.into_iter().map(|(c, a, n)| ((c, a), n)).collect();
                        board.posted_events = rows.iter().filter(|r| !r.event.is_empty()).map(|r| r.event.clone()).collect();
                        board.rows = rows;
                        board.loaded = true;
                        board.defs_dirty = true;
                        if board.rows.is_empty() {
                            post_today(&mut board, store.as_deref(), &events, items.as_deref(), market.as_deref(), market_day, stock.as_deref(), crafts.as_deref());
                        }
                        info!("economy: commission board for day {day}: {} order(s), budget {} g, {} g paid", board.rows.len(), board.book.budget, board.book.paid);
                    }
                    other => {
                        error!("economy: loading the commission board failed ({:?}); retrying", other.err());
                    }
                }
            }
        }
        if !board.loaded {
            return;
        }
    }
    // Shared store phase 3: another realm changed the board (or a delivery found it stale): reloaded in the
    // background, the cached board serving meanwhile.
    if let Some(g) = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::BOARD))
        && g != *seen
    {
        *seen = g;
        board.refresh = true;
    }
    if let Some(rx) = board.refreshing.take() {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => board.refreshing = Some(rx),
            Ok(Ok((rows, days, accounts))) if !rows.is_empty() => {
                if let Some(b) = days.iter().find(|d| d.day == day) {
                    board.book = *b;
                }
                board.accounts = accounts.into_iter().map(|(c, a, n)| ((c, a), n)).collect();
                let events: Vec<String> = rows.iter().filter(|r| !r.event.is_empty()).map(|r| r.event.clone()).collect();
                board.posted_events.extend(events);
                board.rows = rows;
                board.defs_dirty = true;
            }
            Ok(Ok(_)) => {}
            other => warn!("economy: reloading the commission board failed ({:?})", other.err()),
        }
    } else if std::mem::take(&mut board.refresh)
        && let Some(store) = store.as_deref()
    {
        board.refreshing = Some(Mutex::new(store.call(move |r| r.load_commissions(day))));
    }
    // Events that started today post their orders.
    let active: Vec<MarketEvent> = events.active.iter().map(|a| a.0).collect();
    let added = board.post_events(&active, price_of(items.as_deref(), market.as_deref(), unix), market_day, stock.as_deref());
    if !added.is_empty() {
        info!("economy: market events post {} commission(s)", added.len());
        if let Some(store) = store.as_deref() {
            let (b, rows) = (board.book, added);
            store.save("commissions", move |r| r.post_commissions(&b, &rows));
        }
    }
    events.dirty = false;
    if std::mem::take(&mut board.defs_dirty) {
        let at = |vendor: &str| school.as_deref().and_then(|s| s.ix.get(shop(vendor).1).and_then(|&i| s.places.get(i))).map(|p| p.feet);
        let defs: Vec<QuestDef> = board.rows.iter().map(|r| def_of(r, at(&r.vendor))).collect();
        let cat = &mut quests.catalog;
        cat.quests.retain(|d| d.kind != QuestKind::Commission);
        cat.quests.extend(defs);
    }
    // rc124: full orders leave everyone's quest screen (`Book::close_filled`).
    let filled = filled_defs(&board.rows);
    if filled != quests.filled {
        quests.filled = filled;
    }
}

/// rc124: the definition ids of the orders that are full.
pub fn filled_defs(rows: &[CommissionRow]) -> HashSet<String> {
    rows.iter().filter(|r| r.delivered >= r.qty).map(|r| r.id.split('@').next().unwrap_or(&r.id).to_owned()).collect()
}

/// Plans and posts today's board (budget from yesterday's active time).
fn post_today(board: &mut Board, store: Option<&Store>, events: &MarketEvents, items: Option<&crate::inventory::ItemCatalog>, market: Option<&crate::economy::exchange::Market>, market_day: bool, stock: Option<&crate::economy::stock::ShopStock>, crafts: Option<&crate::gathering::CraftCatalog>) {
    let budget = budget_for(board.yesterday_s).max(board.book.budget);
    let evs: Vec<MarketEvent> = events.active.iter().map(|a| a.0).collect();
    // Economy Stage G: plus Gladrags' gear order (`worldloop.rare_gear_commission`; `OPENHL_RARE_GEAR_COMMISSION=0`: none).
    // rc78: the Room-closed board while the Room is closed (`board_spec`).
    let mut tpl = scale_board(&parse_board(&board_spec()), board.yesterday_s);
    tpl.extend(crate::worldloop::extra_board());
    let tpl = reserve_board(&tpl);
    // Fun pass 2: the board leaves `economy.happening_reserve` of the budget for happenings' orders.
    // rc153: with at least one Year 2-4 potion order, sized at the capped pay (`plan_capped`).
    // rc157: and the pricing profile's lift and Year 2-4 potion floor (`plan_full`; both off by default).
    let at = now();
    let lift = lifter(crafts, |i| items.map_or(1, |c| c.buy_price(i)), price_of(items, market, at), stock, COMMISSION_LIFT_MARGIN.get());
    board.rows = plan_full(board.day, board_budget(budget), &tpl, &evs, price_of(items, market, at), market_day, |i, p| capped(i, p, stock), brew_demand(), lift, COMMISSION_BREW_MIN_UNITS.get());
    // rc78: no order pays more than a shop's floor for what the shop sells (`shop_cap`).
    cap_rows(&mut board.rows, stock);
    // Hamlet boards: the hamlets' orders take their share of the board's promise.
    let wants = scale_board(&hamlet_wants(board.day, &parse_board(&HAMLET_ORDERS.get()), &evs, |v, i| stock.is_some_and(|s| s.line(v, i).is_some())), board.yesterday_s);
    let price = price_of(items, market, at);
    board.rows = share_with_hamlets(board.day, std::mem::take(&mut board.rows), &wants, |i| capped(i, unit_pay(price(i), 1.0, market_day), stock));
    board.posted_events = evs.iter().map(|e| e.id().to_owned()).collect();
    board.book = CommissionDay { day: board.day, budget, paid: board.book.paid, active_s: board.book.active_s };
    board.defs_dirty = true;
    info!("economy: day {} commission board posted: {} order(s) promising {} g of a {budget} g budget", board.day, board.rows.len(), promised(&board.rows));
    if let Some(store) = store {
        let (b, rows) = (board.book, board.rows.clone());
        store.save("commissions", move |r| r.post_commissions(&b, &rows));
    }
}

/// A player's body as a delivery reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct Deliverer {
    entity: Entity,
    name: &'static PlayerName,
    sp: &'static ServerPlayer,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    persisted: Option<&'static mut Persisted>,
    student: Option<&'static mut crate::school::Student>,
}

/// Shared store phase 3: a delivery the stored board was asked to make room for (its units and galleons
/// reserved in the database before the deliverer is paid).
struct Reserved {
    who: String,
    d: Delivery,
    /// The account's units on that commission before this delivery.
    mine: u32,
    rx: Mutex<mpsc::Receiver<anyhow::Result<bool>>>,
}

/// Gives a reservation back (the deliverer left, or no longer carries the units) and takes it off the cache.
fn unreserve(board: &mut Board, store: Option<&Store>, d: &Delivery) {
    if let Some(ix) = board.row(&d.commission) {
        board.rows[ix].delivered = board.rows[ix].delivered.saturating_sub(d.units);
    }
    board.book.paid = board.book.paid.saturating_sub(d.gold);
    if let Some(n) = board.accounts.get_mut(&(d.commission.clone(), d.account)) {
        *n = n.saturating_sub(d.units);
    }
    if let Some(store) = store {
        let d = d.clone();
        store.save("commission reservation given back", move |r| r.reserve_commission(&d, true).map(|_| ()));
    }
}

/// Deliveries asked for (`QuestAction::Deliver`): checked, then (shared store phase 3) the units and galleons
/// reserved on the stored board, and only then taken and paid (without a store: at once).
fn deliver_requests(
    mut board: ResMut<Board>,
    store: Option<Res<Store>>,
    bus: Option<Res<super::feed::GameBus>>,
    mut ledger: Option<ResMut<crate::school::house::HouseLedger>>,
    barred: Option<Res<crate::school::hogsmeade::HogsmeadeBarred>>,
    npcs: Query<(&shared::net::Npc, &Position)>,
    mut players: Query<Deliverer>,
    mut notices: Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    // Economy Stage G: gear-class orders read the gear catalog; holiday orders pay HL's house capes.
    (gear, capes, mut awards): (Option<Res<crate::inventory::GearCatalog>>, Option<Res<crate::worldloop::HouseCapes>>, Option<ResMut<crate::worldloop::HolidayAwards>>),
    // rc124: a sleeping shopkeeper's shop is closed; the shop's waypoint says which shop a player stands at.
    // Delivered units go on the shop's shelf (`economy::stock::ShopStock::deliver`).
    (pop, school, mut stock): (Option<Res<crate::population::Population>>, Option<Res<crate::school::SchoolData>>, Option<ResMut<crate::economy::stock::ShopStock>>),
) {
    // The stored board's answers to earlier reservations.
    let mut answers = vec![];
    for r in std::mem::take(&mut board.reserved) {
        let got = r.rx.lock().map(|x| x.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
        match got {
            Err(mpsc::TryRecvError::Empty) => board.reserved.push(r),
            Ok(Ok(ok)) => answers.push((r, ok)),
            other => {
                error!("store: commission reservation {} failed ({:?})", r.d.commission, other.err());
                answers.push((r, false));
            }
        }
    }
    let reqs = take_queue();
    if reqs.is_empty() && answers.is_empty() {
        return;
    }
    let unix = now();
    let npc_list: Vec<(&shared::net::Npc, Vec3)> = npcs.iter().map(|(n, q)| (n, q.0)).collect();
    let work = reqs.into_iter().map(|(who, inst)| (who, inst, None)).chain(answers.into_iter().map(|(r, ok)| (r.who.clone(), r.d.commission.clone(), Some((r, ok)))));
    for (who, inst, answer) in work {
        let Some(mut p) = players.iter_mut().find(|p| p.name.0 == who) else {
            if let Some((r, true)) = &answer {
                unreserve(&mut board, store.as_deref(), &r.d);
            }
            continue;
        };
        let link = p.sp.link;
        let mut tell = |text: String| {
            if let Ok((mut tx, _)) = notices.get_mut(link) {
                tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Commission"), text: Txt::en(text), have: 0, need: 0, quest: None });
            }
        };
        // Economy Stage G: units carried, a gear-class order counting its class's plain stacks.
        let carried = |inv: &Inventory, item: &str| if crate::worldloop::is_class(item) { crate::worldloop::class_carried(inv, gear.as_deref(), item) } else { inv.qty(item) };
        let (ix, row, units, gold, mine, account, character) = match answer {
            Some((r, ok)) => {
                let Some(ix) = board.row(&r.d.commission).filter(|_| ok) else {
                    // Another realm filled it (or spent the day's budget) first: this realm's board is stale.
                    if ok {
                        unreserve(&mut board, store.as_deref(), &r.d);
                    } else {
                        unreserve(&mut board, None, &r.d);
                    }
                    board.refresh = true;
                    tell("Someone else filled that order first.".into());
                    continue;
                };
                let ready = p.persisted.as_deref().is_some_and(|x| x.ready_for_craft() && x.character_id == r.d.character);
                if !ready || carried(&p.inv, &board.rows[ix].item) < r.d.units {
                    unreserve(&mut board, store.as_deref(), &r.d);
                    tell("You no longer carry them.".into());
                    continue;
                }
                (ix, board.rows[ix].clone(), r.d.units, r.d.gold, r.mine, r.d.account, r.d.character)
            }
            None => {
                if !enabled() || !board.loaded {
                    tell("No commissions are posted today.".into());
                    continue;
                }
                // Shared store phase 6a: no money moves while the database is unreachable.
                if store.as_deref().is_some_and(|s| s.ledgers_closed()) {
                    tell(crate::store::LEDGERS_CLOSED.into());
                    continue;
                }
                if crate::cheats::note_delivery(&who, unix) {
                    continue;
                }
                if let Some(why) = barred.as_deref().and_then(|b| b.refusal(p.entity)) {
                    tell(why);
                    continue;
                }
                let at = crate::wardrobe::overland_feet(Some(p.pos), p.world).map(|f| f + Vec3::Y * shared::movement::FLOAT_HEIGHT);
                let near = |vendor: &str| crate::inventory::vendor_dev_override() || vendor_near(vendor, at, &npc_list, pop.as_deref());
                // The commission asked for, or the first open one of the shop this player stands at that they can fill.
                // rc124: at the shop = by its keeper, or (keeper asleep or walked off) within CLOSED_SHOP_M of its waypoint.
                let door = |vendor: &str| school.as_deref().and_then(|s| s.ix.get(shop(vendor).1).and_then(|&i| s.places.get(i))).map(|pl| pl.feet);
                let at_door = |vendor: &str| at.zip(door(vendor)).is_some_and(|(a, d)| a.distance(d) <= CLOSED_SHOP_M);
                // rc124: else a full one there (so the refusal says it is filled).
                let fillable = |r: &CommissionRow| near(&r.vendor) && carried(&p.inv, &r.item) > 0;
                let full_here = |r: &CommissionRow| (near(&r.vendor) || at_door(&r.vendor)) && carried(&p.inv, &r.item) > 0;
                let pick = if inst.is_empty() {
                    board.rows.iter().position(|r| r.delivered < r.qty && fillable(r)).or_else(|| board.rows.iter().position(|r| r.delivered >= r.qty && full_here(r)))
                } else {
                    board.row(&inst)
                };
                let Some(ix) = pick else {
                    // rc124: at a closed shop that wants what they carry, the shop's closed line.
                    let shut = inst.is_empty().then(|| {
                        board.rows.iter().filter(|r| r.delivered < r.qty && carried(&p.inv, &r.item) > 0 && at_door(&r.vendor)).find_map(|r| closed_text(&r.vendor, pop.as_deref()))
                    });
                    tell(match shut.flatten() {
                        Some(why) => why,
                        None if inst.is_empty() => nothing_wanted(board.rows.iter().any(|r| near(&r.vendor) || at_door(&r.vendor))).into(),
                        None => "That commission isn't posted today.".into(),
                    });
                    continue;
                };
                let row = board.rows[ix].clone();
                // rc124: a full order says so wherever the player is, before anything is taken (rc123: a second
                // deliverer would have walked there for nothing).
                if row.delivered >= row.qty {
                    tell("That commission is already filled.".into());
                    continue;
                }
                if !near(&row.vendor) {
                    tell(closed_text(&row.vendor, pop.as_deref()).unwrap_or_else(|| bring_to(&row.vendor)));
                    continue;
                }
                let Some(persisted) = p.persisted.as_deref_mut() else { continue };
                if !persisted.ready_for_craft() {
                    tell("Your belongings are still being fetched.".into());
                    continue;
                }
                let (account, character) = (persisted.account_id, persisted.character_id);
                // Fun pass 2: a happening's order goes first to the students who answered it.
                if let Err(until) = board.priority_for(&row.id, account, unix) {
                    let mins = ((until - unix) as f32 / 60.0).ceil() as i64;
                    tell(format!("{} is keeping that order for the students who answered the call. Anyone may deliver in {mins} min.", shop(&row.vendor).0));
                    continue;
                }
                let mine = board.accounts.get(&(row.id.clone(), account)).copied().unwrap_or(0);
                // Economy integrity: the account's commission gold today (its daily cap).
                let paid_today: u32 = board.rows.iter().map(|r| board.accounts.get(&(r.id.clone(), account)).copied().unwrap_or(0) * r.unit_pay).sum();
                let (units, held) = units_to_take_now(carried(&p.inv, &row.item), &row, mine, paid_today, &board.book, unix);
                if units == 0 {
                    let why = if row.delivered >= row.qty {
                        "That commission is already filled.".to_owned()
                    } else if carried(&p.inv, &row.item) == 0 {
                        "You don't carry any.".to_owned()
                    } else if board.book.paid >= board.book.budget {
                        "The shopkeepers have spent today's budget.".to_owned()
                    } else if held == Held::NotYet {
                        format!("{} wants the rest after {}.", shop(&row.vendor).0, crate::economy::next_release(unix, COMMISSION_TRANCHES.get()))
                    } else if held == Held::AccountDay {
                        "You've done your share of today's commissions.".to_owned()
                    } else {
                        "You've delivered your share of that commission.".to_owned()
                    };
                    tell(why);
                    continue;
                }
                let gold = units * row.unit_pay;
                // The cache takes the delivery now (a second request this frame sees it).
                board.rows[ix].delivered += units;
                board.book.paid += gold;
                *board.accounts.entry((row.id.clone(), account)).or_default() += units;
                if let Some(store) = store.as_deref() {
                    // Shared store phase 3: the stored board makes room first; the deliverer is paid on its yes.
                    let d = Delivery { commission: row.id.clone(), day: board.day, account, character, units, gold, inv: InvSnapshot::default(), audit: vec![] };
                    let ask = d.clone();
                    let rx = store.call(move |r| r.reserve_commission(&ask, false));
                    board.reserved.push(Reserved { who: who.clone(), d, mine, rx: Mutex::new(rx) });
                    continue;
                }
                (ix, row, units, gold, mine, account, character)
            }
        };
        let Some(persisted) = p.persisted.as_deref_mut() else { continue };
        let pre = crate::persist::take_inventory_change_as(persisted, &p.inv, None);
        if crate::worldloop::is_class(&row.item) {
            crate::worldloop::class_take(&mut p.inv, gear.as_deref(), &row.item, units);
        } else {
            p.inv.take(&row.item, units);
        }
        crate::economy::credit(&mut p.inv, gold, Reason::Kind("commission"));
        // What the shop sells is what students brought.
        let shelved = stock.as_deref_mut().map_or(0, |s| s.deliver(&row.vendor, &row.item, units));
        // Economy Stage G: the account's first Halloween / Christmas order this year also pays HL's
        // house cape (`REW_HouseChest_*`), in the same transaction (`OPENHL_HOLIDAY_COSMETICS=0`: none).
        let cape = match (awards.as_deref_mut(), capes.as_deref(), p.student.as_deref()) {
            (Some(aw), Some(c), Some(st)) => aw.award(c, &row.event, unix, account, st.house),
            _ => None,
        };
        if let Some((ids, _)) = &cape {
            for id in ids {
                // rc167: a fixed reward, held to `gear.fixed_tier` and rolled (`gear::settle`).
                let id = match gear.as_deref() {
                    Some(gc) => crate::gear::settle(gc, crate::gear::names(), id, crate::gear::FIXED_TIER.get() as u8, &format!("{}#{account}", row.id)),
                    None => id.clone(),
                };
                p.inv.add(&id, 1);
            }
        }
        // ror-decor pass: Tomes and Scrolls adds one of HL's decor recipes to a large delivery, in the
        // same transaction (`ror::commission_gift`; `OPENHL_ROR_RECIPE_SOURCES=0`: none).
        let ror_gift = crate::ror::commission_gift(&row.vendor, units, character, unix, &p.inv);
        if let Some(id) = &ror_gift {
            p.inv.add(id, 1);
        }
        let change = crate::persist::take_inventory_change(persisted, &p.inv, "commission");
        let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
        if let Some((_, rows)) = &change {
            audit.extend(rows.iter().cloned().map(|mut r| {
                r.detail = format!("commission {}", row.id);
                r
            }));
        }
        let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(&p.inv));
        if let Some(store) = store.as_deref() {
            let commission = row.id.clone();
            store.exec(move |r| {
                if let Err(e) = r.save_inventory(account, character, &snap, &audit, now()) {
                    error!("store: commission delivery {commission} not stored ({e:#})");
                }
            });
        }
        // House points: one per HP_PER_UNITS units (the account's running total decides).
        let per = HP_PER_UNITS.get();
        let hp = ((mine + units).checked_div(per).unwrap_or(0) - mine.checked_div(per).unwrap_or(0)) as i32;
        if hp > 0
            && let (Some(st), Some(ledger)) = (p.student.as_deref_mut(), ledger.as_deref_mut())
        {
            let op = ledger.award(st, hp, "commission", &row.id, format!("{}:{account}:{}", row.id, mine + units));
            crate::school::commit(store.as_deref(), st, None, vec![op]);
        }
        super::feed::emit(bus.as_deref(), p.entity, Ev::Deliver { item: row.item.clone(), qty: units, commission: row.id.split('@').next().unwrap_or(&row.id).to_owned() });
        info!("economy: {who} delivered {units} x {} to {} for {gold} g ({}/{} filled; day {} g of {} g paid; {shelved} on the shelf)", row.item, row.vendor, board.rows[ix].delivered, row.qty, board.book.paid, board.book.budget);
        if let Some((ids, key)) = cape {
            info!("economy: {who} earned {ids:?} for a holiday commission ({key})");
            if let Some(store) = store.as_deref() {
                let v = character.to_string();
                store.save("holiday cosmetic", move |r| r.set_world_state(&key, Some(&v), now()));
            }
            let gifts: Vec<String> = ids.iter().map(|i| super::model::item_label(i)).collect();
            tell(format!("{} adds a gift for the season: {}.", shop(&row.vendor).0, gifts.join(" and ")));
        }
        if let Some(id) = ror_gift {
            info!("economy: {who} earned {id} with a Tomes and Scrolls commission");
            tell(format!("{} adds a gift: {}.", shop(&row.vendor).0, super::model::item_label(&id)));
        }
        let label = crate::worldloop::class_label(&row.item).unwrap_or_else(|| super::model::item_label(&row.item));
        tell(format!("{} took {units} {label} for {gold} Galleons.", shop(&row.vendor).0));
        if let Ok((_, mut inv_tx)) = notices.get_mut(link) {
            inv_tx.send::<ReliableChannel>(p.inv.sync());
        }
    }
}

/// Fun pass 2 (fun-review §3.1 "happening rewards", Stage C's hand-off): when a poacher raid or an
/// incursion reaches its goal, a shopkeeper posts the order [`HAPPENING_ORDERS`] names, from the part of
/// the day's budget the board left free ([`HAPPENING_RESERVE`]). The students who took part have it to
/// themselves for [`HAPPENING_PRIORITY_S`] and are told where to bring it, so a happening ends with
/// them meeting at the shop instead of scattering. No new gold: the day's budget is unchanged.
#[allow(clippy::too_many_arguments)]
fn happening_orders(
    happenings: Res<super::happenings::Happenings>,
    mut board: ResMut<Board>,
    store: Option<Res<Store>>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
    market: Option<Res<crate::economy::exchange::Market>>,
    players: Query<(Entity, &ServerPlayer, Option<&Persisted>)>,
    mut notices: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
    mut done: Local<Option<u32>>,
    stock: Option<Res<crate::economy::stock::ShopStock>>,
) {
    let Some(r) = happenings.current.as_ref().filter(|r| r.paid) else { return };
    let key = r.ends_at.to_bits();
    if *done == Some(key) || !enabled() || !happening_orders_enabled() || !board.loaded {
        return;
    }
    *done = Some(key);
    let id = r.kind.id();
    let Some((vendor, item, qty)) = happening_order(&id) else { return };
    let unix = now();
    let qty = scale_board(&[(vendor.clone(), item.clone(), qty)], board.yesterday_s).first().map_or(qty, |o| o.2);
    let pay = capped(&item, unit_pay(price_of(items.as_deref(), market.as_deref(), unix)(&item), 1.0, crate::economy::exchange::market_day(unix)), stock.as_deref());
    let accounts: HashSet<i64> = players.iter().filter(|p| r.joined.contains(&p.0)).filter_map(|p| p.2.map(|x| x.account_id)).collect();
    let tag = format!("happening:{id}");
    // Shared store phase 3: each realm's happenings post their own orders (the realm's slot keeps ids apart).
    let serial = board.rows.iter().filter(|x| x.event == tag).count() as u32 + 1 + crate::store::realm::slot() * 1000;
    let until = unix + HAPPENING_PRIORITY_S.get() as i64;
    let Some(row) = board.post_happening(&id, serial, (vendor, item, qty), pay, accounts, until) else {
        info!("economy: {} cleared, but today's commission budget has nothing left for its order", r.kind.title());
        return;
    };
    info!("economy: {} cleared: {} posts {} x {} at {} g ({} account(s) first)", r.kind.title(), row.vendor, row.qty, row.item, row.unit_pay, board.priority.get(&row.id).map_or(0, |p| p.1.len()));
    if let Some(store) = store.as_deref() {
        let (b, rows) = (board.book, vec![row.clone()]);
        store.save("commissions", move |r| r.post_commissions(&b, &rows));
    }
    let text = happening_text(&id, &row.vendor, &row.item, row.qty);
    let first = if HAPPENING_PRIORITY_S.get() > 0 { format!(" Yours to fill first for {} min, {} g each.", HAPPENING_PRIORITY_S.get().div_ceil(60), row.unit_pay) } else { format!(" {} g each.", row.unit_pay) };
    for (e, sp, _) in &players {
        if r.joined.contains(&e)
            && let Ok(mut tx) = notices.get_mut(sp.link)
        {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(shop(&row.vendor).0), text: Txt::en(format!("{text}{first}")), have: 0, need: 0, quest: None });
        }
    }
}

/// Lore-loop §1 (fun-review §3.2 "Ranrok's loyalists"): while Goblin Unrest runs, Lodgok posts
/// [`UNREST_ORDER`] once a day from the part of the budget the board holds back for happenings
/// ([`HAPPENING_RESERVE`]), so the day pays no more gold; it pays house points like every order
/// (inside the weekly cap). Everyone online is told.
fn unrest_orders(
    events: Res<MarketEvents>,
    mut board: ResMut<Board>,
    store: Option<Res<Store>>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
    market: Option<Res<crate::economy::exchange::Market>>,
    players: Query<&ServerPlayer>,
    mut notices: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
    stock: Option<Res<crate::economy::stock::ShopStock>>,
) {
    if !enabled() || !board.loaded || board.unrest_tried || !events.has(MarketEvent::GoblinUnrest) {
        return;
    }
    board.unrest_tried = true;
    let tag = format!("happening:{UNREST_HAPPENING}");
    let Some((vendor, item, qty)) = unrest_order().filter(|_| !board.rows.iter().any(|r| r.event == tag)) else { return };
    let unix = now();
    let qty = scale_board(&[(vendor.clone(), item.clone(), qty)], board.yesterday_s).first().map_or(qty, |o| o.2);
    let pay = capped(&item, unit_pay(price_of(items.as_deref(), market.as_deref(), unix)(&item), 1.0, crate::economy::exchange::market_day(unix)), stock.as_deref());
    let Some(row) = board.post_happening(UNREST_HAPPENING, 1, (vendor, item, qty), pay, HashSet::new(), 0) else {
        info!("economy: Goblin Unrest, but today's commission budget has no room for {LODGOK}'s order");
        return;
    };
    info!("economy: Goblin Unrest: {} posts {} x {} at {} g", row.vendor, row.qty, row.item, row.unit_pay);
    if let Some(store) = store.as_deref() {
        let (b, rows) = (board.book, vec![row.clone()]);
        store.save("commissions", move |r| r.post_commissions(&b, &rows));
    }
    let text = format!("{} {} g each.", happening_text(UNREST_HAPPENING, &row.vendor, &row.item, row.qty), row.unit_pay);
    for sp in &players {
        if let Ok(mut tx) = notices.get_mut(sp.link) {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(LODGOK), text: Txt::en(text.clone()), have: 0, need: 0, quest: None });
        }
    }
}

/// Lore-loop §3 "the Saturday rush": each game Friday, [`RUSH_ORDER`] is posted once from the happening
/// reserve (the day's budget is unchanged), and everyone online is told. Its id carries the Friday's
/// id, so a restart doesn't post it twice.
fn rush_orders(
    mut board: ResMut<Board>,
    store: Option<Res<Store>>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
    market: Option<Res<crate::economy::exchange::Market>>,
    players: Query<&ServerPlayer>,
    mut notices: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
    stock: Option<Res<crate::economy::stock::ShopStock>>,
) {
    let unix = now();
    if !enabled() || !board.loaded || crate::worldloop::game_weekday(unix) != 5 {
        return;
    }
    let friday = crate::worldloop::market_day_id(unix);
    if board.rush_tried == Some(friday) {
        return;
    }
    board.rush_tried = Some(friday);
    let Some((vendor, item, qty)) = rush_order() else { return };
    let qty = scale_board(&[(vendor.clone(), item.clone(), qty)], board.yesterday_s).first().map_or(qty, |o| o.2);
    let pay = capped(&item, unit_pay(price_of(items.as_deref(), market.as_deref(), unix)(&item), 1.0, crate::economy::exchange::market_day(unix)), stock.as_deref());
    let serial = friday.rem_euclid(1_000_000) as u32;
    let Some(row) = board.post_happening(RUSH_HAPPENING, serial, (vendor, item, qty), pay, HashSet::new(), 0) else {
        info!("economy: game Friday, but no room (or already posted) for the Saturday rush order");
        return;
    };
    info!("economy: the Saturday rush: {} posts {} x {} at {} g", row.vendor, row.qty, row.item, row.unit_pay);
    if let Some(store) = store.as_deref() {
        let (b, rows) = (board.book, vec![row.clone()]);
        store.save("commissions", move |r| r.post_commissions(&b, &rows));
    }
    let text = format!("{} {} g each.", happening_text(RUSH_HAPPENING, &row.vendor, &row.item, row.qty), row.unit_pay);
    for sp in &players {
        if let Ok(mut tx) = notices.get_mut(sp.link) {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(shop(&row.vendor).0), text: Txt::en(text.clone()), have: 0, need: 0, quest: None });
        }
    }
}

pub struct CommissionsPlugin;

impl Plugin for CommissionsPlugin {
    fn build(&self, app: &mut App) {
        info!(
            "economy: commissions {} ({} g per active hour), market events {}",
            if enabled() { "on" } else { "off (OPENHL_COMMISSIONS=0)" },
            BUDGET_PER_ACTIVE_HOUR.get(),
            if events_enabled() { "on" } else { "off (OPENHL_MARKET_EVENTS=0)" }
        );
        app.init_resource::<Board>().init_resource::<MarketEvents>().add_systems(Update, (tick_board, unrest_orders, rush_orders, happening_orders, deliver_requests).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc150: every shop a commission names stands at one of HL's `Locations` (its waypoint and its closed-shop
    /// door); Brood and Peck's was `HM_BroodandPeck`, which HL doesn't have (it is `HM_BeastShop`).
    #[test]
    fn every_commission_shop_is_an_hl_place() {
        let Some(conn) = shared::paths::openhl_home()
            .and_then(|h| std::fs::read_dir(h.join("cache")).ok())
            .and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()))
            .and_then(|p| rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok())
        else {
            println!("every_commission_shop_is_an_hl_place: no HL data on this machine; skipped");
            return;
        };
        let mut vendors: Vec<String> = parse_board(&COMMISSIONS.get()).into_iter().map(|r| r.0).collect();
        vendors.extend(["AugustusHill".to_owned(), LODGOK.to_owned()]);
        vendors.sort();
        vendors.dedup();
        for v in vendors {
            let place = shop(&v).1;
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM Locations WHERE LocationID = ?1", [place], |r| r.get(0)).unwrap();
            assert_eq!(n, 1, "{v}'s shop place {place} is one of HL's Locations");
        }
        assert_eq!(shop("LeonaPeck").1, "HM_BeastShop");
    }

    /// Loopcheck (live run): a plain `/deliver` in the Potions classroom once its castle request was done said
    /// "Nothing you carry is wanted at this shop today", with no shop anywhere near. Away from every shop on the
    /// board it says where commissions go; at one, the shop's line as before.
    #[test]
    fn deliver_away_from_any_shop_says_where_commissions_go() {
        assert_eq!(nothing_wanted(true), "Nothing you carry is wanted at this shop today.");
        let away = nothing_wanted(false);
        assert!(!away.contains("this shop") && away.contains("the shop that posted them"), "{away}");
    }

    /// Hamlet boards: every hamlet shopkeeper's counter is one of HL's `Locations`, outside Hogsmeade, nearest the
    /// hamlet the board names (HL `HamletLocations`), where HL's schedule puts that shopkeeper at work; the board
    /// names them as HL's character id reads; every good a hamlet asks for is an HL item.
    #[test]
    fn hamlet_shops_stand_in_their_hamlets() {
        let Some(conn) = shared::paths::openhl_home()
            .and_then(|h| std::fs::read_dir(h.join("cache")).ok())
            .and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()))
            .and_then(|p| rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok())
        else {
            println!("hamlet_shops_stand_in_their_hamlets: no HL data on this machine; skipped");
            return;
        };
        let xy = |sql: &str, id: &str| conn.query_row(sql, [id], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?))).unwrap();
        let hamlets: Vec<(String, f64, f64)> = conn.prepare("SELECT Name, XPos, YPos FROM HamletLocations").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect();
        // `Hamlet_Pitt-Upon_Ford_FO_AV` -> "Pitt-Upon-Ford", `Hamlet_LowerHogsfield_HN_BG` -> "Lower Hogsfield".
        let readable = |n: &str| {
            let core: Vec<&str> = n.trim_start_matches("Hamlet_").split('_').collect();
            let core = core[..core.len() - 2].join("-");
            core.chars().enumerate().fold(String::new(), |mut s, (i, c)| {
                if i > 0 && c.is_uppercase() && !s.ends_with('-') {
                    s.push(' ');
                }
                s.push(c);
                s
            })
        };
        for h in HAMLET_SHOPS {
            assert!(!h.place.starts_with("HM_"), "{} is outside Hogsmeade", h.vendor);
            let (x, y) = xy("SELECT XPos, YPos FROM Locations WHERE LocationID = ?1", h.place);
            let near = hamlets.iter().min_by(|a, b| ((a.1 - x).hypot(a.2 - y)).total_cmp(&(b.1 - x).hypot(b.2 - y))).unwrap();
            assert_eq!(readable(&near.0), h.hamlet, "{}'s counter {} is in {}", h.vendor, h.place, near.0);
            let (wx, wy) = xy(
                "SELECT l.XPos, l.YPos FROM Schedule_Overland s JOIN ActivityDefinition a ON a.ActivityID = s.ActivityID JOIN Locations l ON l.LocationID = COALESCE(s.OverrideLocationID, a.LocationID) WHERE s.CharacterID = ?1 AND s.ActivityID LIKE '%Vendor%' LIMIT 1",
                h.vendor,
            );
            assert!((wx - x).hypot(wy - y) < 2500.0, "{} works within 25 m of {}", h.vendor, h.place);
            let mut spaced = String::new();
            for (i, c) in h.vendor.chars().enumerate() {
                if i > 0 && c.is_uppercase() {
                    spaced.push(' ');
                }
                spaced.push(c);
            }
            assert_eq!(h.name, format!("{spaced} in {}", h.hamlet));
        }
        for (v, item, _) in parse_board(&HAMLET_ORDERS.get()) {
            assert!(hamlet(&v).is_some(), "{v} keeps a hamlet shop");
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM ItemDefinition WHERE ItemID = ?1", [&item], |r| r.get(0)).unwrap();
            assert_eq!(n, 1, "{item} is an HL item");
        }
    }

    /// Hamlet boards: the hamlets' orders take at most `hamlet_share` of the Hogsmeade board's promise and the day
    /// never promises more than the board alone (nor the budget); every day a Year 1-2 student can fill one of them
    /// outside Hogsmeade; a hamlet never asks for what its own shop sells; a market event's goods come first where a
    /// hamlet wants them.
    #[test]
    fn hamlet_boards_share_the_budget() {
        let board = parse_board(&COMMISSIONS_ROOM_CLOSED.get());
        let spec = parse_board(&HAMLET_ORDERS.get());
        // Jalal Sehmi sells Wiggenweld and Maxima, Indira Wolff the beast by-products.
        let shops = crate::economy::stock::ShopStock::new([("JalalSehmi".to_owned(), "Mallowsweet_Byproduct".to_owned(), 30), ("IndiraWolff".to_owned(), "WoundCleaning".to_owned(), 20)]);
        let own = |v: &str, i: &str| shops.line(v, i).is_some();
        for budget in [80, 400, 2000, 10_000] {
            for day in 20_760..20_788 {
                let rows = plan(day, board_budget(budget), &board, &[], price, false);
                let before = promised(&rows);
                let wants = hamlet_wants(day, &spec, &[], own);
                assert!(wants.iter().all(|(v, i, _)| !own(v, i)), "a hamlet never asks for its own goods");
                assert!(wants.iter().any(|(_, i, _)| year_two_good(i)), "day {day}: something for Years 1-2");
                let shared = share_with_hamlets(day, rows.clone(), &wants, |i| unit_pay(price(i), 1.0, false));
                let ham: Vec<&CommissionRow> = shared.iter().filter(|r| hamlet(&r.vendor).is_some()).collect();
                assert!(promised(&shared) <= before && before <= budget as u64, "day {day}, budget {budget}: {} > {before}", promised(&shared));
                let took: u64 = ham.iter().map(|r| r.qty as u64 * r.unit_pay as u64).sum();
                let first = unit_pay(price(&wants[0].1), 1.0, false) as f64;
                assert!(took as f64 <= (before as f64 * HAMLET_SHARE.get() as f64).max(first) + 1e-9, "the hamlets take at most their share, or one unit");
                assert!(shared.iter().all(|r| r.qty > 0) && shared.iter().map(|r| &r.id).collect::<HashSet<_>>().len() == shared.len());
                // Loopcheck (live run): the hamlets used to delete the board's last orders (the beast and rare-gear ones).
                assert!(rows.iter().all(|r| shared.iter().any(|s| s.id == r.id)), "day {day}, budget {budget}: no board order is dropped for a hamlet");
                // The hamlets are paid out of spare units: a board of single-unit orders posts none.
                let spare: u64 = rows.iter().map(|r| (r.qty as u64 - 1) * r.unit_pay as u64).sum();
                if spare as f64 >= first {
                    assert!(ham.iter().any(|r| year_two_good(&r.item)), "day {day}, budget {budget}: a Year 1-2 order is posted");
                }
                if budget >= 10_000 {
                    assert!(ham.len() >= HAMLET_SHOPS.len() - 1, "day {day}: {} hamlet orders", ham.len());
                }
            }
        }
        // One hamlet order a day each, a second on an event day for the event's goods.
        assert!(hamlet_wants(5, &spec, &[], |_, _| false).len() == HAMLET_SHOPS.len());
        let moon = hamlet_wants(5, &spec, &[MarketEvent::FullMoon], |_, _| false);
        for v in ["HermenegildaNavarro", "JalalSehmi"] {
            let mine: Vec<&str> = moon.iter().filter(|w| w.0 == v).map(|w| w.1.as_str()).collect();
            assert!(mine.contains(&"Mooncalf_Byproduct") && mine.len() <= 2, "{v}: the full moon's goods, and at most two orders: {mine:?}");
        }
        // Nothing to share: the board is unchanged.
        let rows = plan(5, 400, &board, &[], price, false);
        assert_eq!(share_with_hamlets(5, rows.clone(), &[], |_| 10), rows);
    }

    /// Shelves pass: no loop of deliveries and shop trades pays. A commission pays at most `commission_shop_pay_cap`
    /// of the least any shop ever asks (Market Day and event pay included), so delivering and buying the same goods
    /// back always loses; a shop buys at `sellback_frac` of its price, so buying at one shop and selling at another
    /// always loses too, however full or empty either shelf is.
    #[test]
    fn deliveries_never_buy_back_at_a_profit() {
        use crate::economy::stock::{Line, ShopStock};
        let ty = |_: &str| Some("PotionUsable".to_owned());
        for base in [2u32, 20, 60, 200] {
            let mut s = ShopStock::new([("PercivalPippin".to_owned(), "Maxima".to_owned(), base), ("JalalSehmi".to_owned(), "Maxima".to_owned(), base)]).slow_made(ty);
            for mul in [1.0, 1.5, 3.0] {
                for market_day in [false, true] {
                    let pay = capped("Maxima", unit_pay(base, mul, market_day), Some(&s));
                    for start in [0.0, 3.0, 20.0, 40.0, 160.0] {
                        for v in ["PercivalPippin", "JalalSehmi"] {
                            s.lines.values_mut().for_each(|l| l.stock = start);
                            // The galleons of every unit delivered and bought back (a unit not back on any shelf is
                            // simply sold to the order).
                            let (mut gold, mut back) = (0i64, 0u32);
                            for q in 1..=8u32 {
                                s.deliver("PercivalPippin", "Maxima", q);
                                let l = s.line(v, "Maxima").unwrap().clone();
                                let n = q.min(l.on_shelf());
                                gold += (n * pay) as i64 - l.cost(n).unwrap() as i64;
                                s.take(v, "Maxima", n);
                                back += n;
                                // At a 2 g item the 1 g floors meet (pay 1, price 1): even, never up.
                                assert!(gold < 0 || back == 0 || (base <= 2 && gold == 0), "base {base} mul {mul} market day {market_day} from {start} at {v}: up {gold} g on {back} units");
                            }
                        }
                    }
                }
            }
            // Buy at one shop, sell at the other, at every pair of shelves (an event's price multiplier is the same
            // for every shop: `MarketEvent::stock_effects` sets them for "*").
            for m in [1.0, 1.5] {
                for a in 0..=160 {
                    for b in 0..=160 {
                        let la = Line { stock: a as f32, mul: m, ..Line::new(base, "Maxima") };
                        let lb = Line { stock: b as f32, mul: m, ..Line::new(base, "Maxima") };
                        if la.on_shelf() > 0 && lb.room() > 0 {
                            let (buy, sell) = (la.cost(1).unwrap(), lb.payout(1));
                            // At a 2 g item rounding can make them meet: even, never up.
                            assert!(sell < buy || (base <= 2 && sell == buy), "base {base}: buy at {a} for {buy}, sell at {b} for {sell}");
                        }
                    }
                }
            }
        }
        // Every price-multiplying event is the same for every shop, so the pair above covers them.
        for e in MarketEvent::ALL {
            for f in e.stock_effects() {
                if matches!(f.op, crate::economy::stock::StockOp::PriceMul(_)) {
                    assert_eq!(f.vendor, "*", "{}: a price change for one shop would open a gap between shops", e.id());
                }
            }
        }
    }

    fn price(i: &str) -> u32 {
        match i {
            "Maxima" => 60,
            "AMFillPotion" => 100,
            "AutoDamagePotion" => 200,
            "WoundCleaning" => 20,
            "Moonstone" => 4,
            _ => 30,
        }
    }

    #[test]
    fn the_board_fits_the_budget() {
        let board = parse_board(&COMMISSIONS.get());
        assert_eq!(board.len(), 14);
        // Lore-loop §1: Gladrags asks for no Moonstone (its order is Rare gear); Tomes and Scrolls took the 30.
        assert!(!board.iter().any(|(v, i, _)| v == "AugustusHill" && i == "Moonstone"));
        assert_eq!(board.iter().filter(|(_, i, _)| i == "Moonstone").map(|o| (o.0.as_str(), o.2)).collect::<Vec<_>>(), vec![("ThomasBrown", 50)]);
        assert_eq!(board[0], ("PercivalPippin".into(), "Maxima".into(), 10));
        assert_eq!(unit_pay(60, 1.0, false), 72, "1.2 x the scaled price");
        assert_eq!(unit_pay(60, 1.0, true), 108, "Market Day x 1.5");
        // 2 active hours yesterday (the floor): 80 g.
        assert_eq!(budget_for(0), 80);
        assert_eq!(budget_for(10 * 3600), 400);
        for budget in [0, 80, 400, 2000, 100_000] {
            for day in 0..14 {
                let rows = plan(day, budget, &board, &[], price, day % 7 == 2);
                assert!(promised(&rows) <= budget as u64, "day {day}: {} > {budget}", promised(&rows));
                assert!(rows.iter().all(|r| r.qty > 0 && r.id.ends_with(&format!("@d{day}"))));
            }
        }
        let rich = plan(5, 100_000, &board, &[], price, false);
        assert_eq!(rich.len(), 14, "a big budget posts the whole board at full size");
        assert_eq!(rich.iter().find(|r| r.item == "Maxima").map(|r| r.qty), Some(10));
        // Events come first: Dragon Pox's Wiggenweld at x3 pay.
        let pox = plan(5, 400, &board, &[MarketEvent::DragonPox], price, false);
        assert_eq!((pox[0].item.as_str(), pox[0].unit_pay, pox[0].event.as_str()), ("WoundCleaning", 72, "dragon_pox"));
        assert!(promised(&pox) <= 400);
    }

    /// rc150: J. Pippin asks for Wiggenweld on the Room-closed (launch) board, inside the day's budget
    /// (`OPENHL_BOARD_WIGGENWELD`).
    #[test]
    fn pippin_asks_for_wiggenweld() {
        let b = COMMISSIONS_ROOM_CLOSED.default_value();
        assert!(parse_board(&b).contains(&("PercivalPippin".into(), "WoundCleaning".into(), 10)), "{b}");
        let old = board_with_wiggenweld(b.clone(), &b, false);
        assert!(!old.contains("WoundCleaning") && parse_board(&old).len() + 1 == parse_board(&b).len(), "off: rc149's board");
        assert_eq!(board_with_wiggenweld(b.clone(), &b, true), b);
        assert!(!COMMISSIONS.default_value().contains("WoundCleaning"), "the Room-open board is rc149's");
        let own = "PercivalPippin:WoundCleaning:10,ThomasBrown:Moonstone:5".to_owned();
        assert_eq!(board_with_wiggenweld(own.clone(), &b, false), own, "a server's own board is posted as written");
        // A fresh server's 80 g: Wiggenweld (12 g with no Exchange history: 0.5 x 20 g x 1.2) comes up in the rotation
        // and the promise never passes the budget.
        let board = parse_board(&COMMISSIONS_ROOM_CLOSED.default_value());
        let pay = |i: &str| price(i) / 2;
        let mut seen = 0;
        for day in 0..board.len() as i64 {
            let rows = plan(day, 80, &scale_board(&board, 0), &[], pay, false);
            assert!(promised(&rows) <= 80);
            if let Some(r) = rows.iter().find(|r| r.item == "WoundCleaning") {
                assert_eq!((r.vendor.as_str(), r.unit_pay), ("PercivalPippin", 12));
                seen += 1;
            }
        }
        assert!(seen > 0, "Wiggenweld is on the board some days");
    }

    /// Beast-loop pass: the Room-closed board asks keepers for beast by-products (Brood and Peck's Puffskein fur and
    /// Kneazle whiskers, Spintwitches' Fwooper and Jobberknoll feathers); the role pass, fighters for their drops and
    /// night foragers for their herbs. It promises what the rc160 board did: the same shop value at the scaled prices and
    /// no more pay at the living-value rule, so no new gold; any day's budget still caps what is posted.
    #[test]
    fn the_closed_board_asks_keepers_for_by_products() {
        const RC160: &str = "PercivalPippin:Maxima:10,PercivalPippin:AMFillPotion:5,PercivalPippin:AutoDamagePotion:2,PercivalPippin:WoundCleaning:10,TimothyTeasdale:Mallowsweet_Byproduct:20,TimothyTeasdale:Knotgrass_Byproduct:15,FlorenceGreen:Mandrake_Byproduct:3,FlorenceGreen:VenomousTentacula_Byproduct:2,ThomasBrown:Moonstone:50,LeonaPeck:Dittany_Byproduct:6,AlbieWeekes:Wolf_Byproduct:10";
        // HL `EconomyValue` / 5.
        let shop_price = |i: &str| match i {
            "Moonstone" => 4,
            "Wolf_Byproduct" | "Spider_Fang" => 10,
            "WoundCleaning" | "Mallowsweet_Byproduct" | "Dittany_Byproduct" | "TrollMucus" | "Dugbog_Pellet" => 20,
            "Knotgrass_Byproduct" | "Puffskein_Byproduct" | "Jobberknoll_Byproduct" | "Shrivelfig_Byproduct" | "Fluxweed_Byproduct" | "LeapingToadstool_Byproduct" => 30,
            "Fwooper_Byproduct" => 50,
            "Maxima" => 60,
            "Kneazle_Byproduct" => 80,
            "AMFillPotion" | "Mandrake_Byproduct" => 100,
            "VenomousTentacula_Byproduct" => 120,
            "AutoDamagePotion" => 200,
            other => panic!("{other} unpriced"),
        };
        let (old, new) = (parse_board(RC160), parse_board(&COMMISSIONS_ROOM_CLOSED.default_value()));
        let added: Vec<(&str, &str)> = new.iter().filter(|(_, i, _)| !old.iter().any(|o| o.1 == *i)).map(|(v, i, _)| (v.as_str(), i.as_str())).collect();
        let beasts = [("LeonaPeck", "Puffskein_Byproduct"), ("LeonaPeck", "Kneazle_Byproduct"), ("AlbieWeekes", "Fwooper_Byproduct"), ("AlbieWeekes", "Jobberknoll_Byproduct")];
        let roles = [("PercivalPippin", "Spider_Fang"), ("PercivalPippin", "TrollMucus"), ("PercivalPippin", "Dugbog_Pellet"), ("FlorenceGreen", "Shrivelfig_Byproduct"), ("FlorenceGreen", "Fluxweed_Byproduct"), ("FlorenceGreen", "LeapingToadstool_Byproduct")];
        assert_eq!(added, beasts.iter().chain(roles.iter()).copied().collect::<Vec<_>>());
        assert!(added.iter().all(|(v, _)| shop(v).0 != shop("").0 && !why(&CommissionRow { vendor: (*v).into(), ..Default::default() }).is_empty()), "named shopkeepers");
        let value = |b: &[(String, String, u32)], unit: &dyn Fn(&str) -> u32| b.iter().map(|(_, i, q)| unit(i) * q).sum::<u32>();
        assert_eq!(value(&new, &shop_price), value(&old, &shop_price), "the same shop value");
        // A fresh Exchange: each order pays 1.2 x half the shop price (`pay_basis`); the board promises no more (Moonstone's
        // pay rounds up, and the role pass asks for less of it).
        let pay = |i: &str| unit_pay(shop_price(i) / 2, 1.0, false);
        assert!(value(&new, &pay) <= value(&old, &pay), "no more promised gold: {} > {}", value(&new, &pay), value(&old, &pay));
        for yesterday_h in [0, 4, 30, 120] {
            let tpl = reserve_board(&scale_board(&new, yesterday_h * 3600));
            let budget = board_budget(budget_for(yesterday_h * 3600));
            for day in 0..new.len() as i64 {
                let rows = plan(day, budget, &tpl, &[], |i| shop_price(i) / 2, false);
                assert!(promised(&rows) <= budget as u64, "{yesterday_h} h, day {day}: {} > {budget}", promised(&rows));
            }
        }
        let rich = plan(3, 100_000, &new, &[], |i| shop_price(i) / 2, false);
        assert!(added.iter().all(|(_, b)| rich.iter().any(|r| r.item == *b)), "a big budget posts every new order");
    }

    /// Role pass: each hamlet entry asks for no more shop value than e93a820's in its place.
    #[test]
    fn hamlet_orders_keep_their_value() {
        const E93A820: &str = "AgnesCoffey:Knotgrass_Byproduct:8,AgnesCoffey:Fwooper_Byproduct:4,BernardNdiaye:WoundCleaning:6,BernardNdiaye:Mandrake_Byproduct:2,ClaireBeaumont:Dittany_Byproduct:8,ClaireBeaumont:Maxima:3,CliffordCromwell:WoundCleaning:6,CliffordCromwell:Puffskein_Byproduct:3,EdgarAdley:Mallowsweet_Byproduct:8,EdgarAdley:StenchOfTheDead:3,EddieThistlewood:Knotgrass_Byproduct:8,EddieThistlewood:Jobberknoll_Byproduct:4,FatimahLawang:Mallowsweet_Byproduct:8,FatimahLawang:Kneazle_Byproduct:2,HermenegildaNavarro:Dittany_Byproduct:8,HermenegildaNavarro:Mooncalf_Byproduct:3,IndiraWolff:WoundCleaning:6,IndiraWolff:InvisibilityPotion:2,JalalSehmi:Mallowsweet_Byproduct:8,JalalSehmi:Mooncalf_Byproduct:3,PadraicHaggarty:Dittany_Byproduct:8,PadraicHaggarty:Edurus:3";
        let shop_price = |i: &str| match i {
            "Spider_Fang" => 10,
            "Knotgrass_Byproduct" => 30,
            _ => 0,
        };
        let (old, new) = (parse_board(E93A820), parse_board(&HAMLET_ORDERS.default_value()));
        assert_eq!(old.len(), new.len());
        for (o, n) in old.iter().zip(&new) {
            assert_eq!(o.0, n.0, "the same shopkeepers in order");
            if o != n {
                assert!(shop_price(&n.1) * n.2 <= shop_price(&o.1) * o.2 && shop_price(&n.1) > 0, "{n:?} for {o:?}");
            }
        }
        assert!(new.iter().any(|e| e.1 == "Spider_Fang"), "a hamlet asks for a fight drop");
    }

    /// rc153: the board's template as `post_today` builds it (the Room-closed default, Gladrags' gear line, the reserve).
    fn launch_template(yesterday_s: i64) -> Vec<(String, String, u32)> {
        let mut tpl = scale_board(&parse_board(&COMMISSIONS_ROOM_CLOSED.default_value()), yesterday_s);
        tpl.extend(crate::worldloop::extra_board());
        reserve_board(&tpl)
    }

    fn cap_test(rows: &mut [CommissionRow], cap: impl Fn(&str, u32) -> u32) {
        for r in rows {
            r.unit_pay = cap(&r.item, r.unit_pay);
        }
    }

    #[test]
    fn mid_year_brews_are_the_year_two_to_four_potions() {
        for p in ["Edurus", "Maxima", "AMFillPotion"] {
            assert!(mid_year_brew(p), "{p}");
        }
        for p in ["WoundCleaning", "InvisibilityPotion", "AutoDamagePotion", "Moonstone", "Dittany_Byproduct"] {
            assert!(!mid_year_brew(p), "{p}");
        }
    }

    /// rc153 (`OPENHL_BOARD_BREW_DEMAND`): rc152 played days 20780 and 20781 and neither board asked for a potion above
    /// Wiggenweld. Every day of a month from 20780, at a fresh server's 80 g and at a 4-hour day's 160 g, the board now
    /// asks for one a Year 2-4 student brews, keeps every brewed line the old board posted (Wiggenweld on its days),
    /// never promises more than the budget, and changes nothing on a day that already had one.
    #[test]
    fn every_board_asks_for_a_mid_year_brew() {
        let pay = |i: &str| price(i) / 2;
        let mut changed = 0;
        let mut focus = 0;
        for yesterday_h in [0, 4] {
            let tpl = launch_template(yesterday_h * 3600);
            let budget = board_budget(budget_for(yesterday_h * 3600));
            for day in 20_780..20_810 {
                let md = crate::economy::exchange::market_day(day * 86_400);
                let old = plan_with(day, budget, &tpl, &[], pay, md, false);
                let new = plan_with(day, budget, &tpl, &[], pay, md, true);
                assert!(promised(&new) <= budget as u64, "day {day}: {} > {budget}", promised(&new));
                assert!(new.iter().any(|r| mid_year_brew(&r.item)), "day {day} at {budget} g: {:?}", new.iter().map(|r| &r.item).collect::<Vec<_>>());
                let brew = new.iter().find(|r| mid_year_brew(&r.item)).map_or(0, |r| r.qty * r.unit_pay);
                for r in old.iter().filter(|r| taught_potion(&r.item, 1, 7)) {
                    let kept = new.iter().any(|n| n.id == r.id && n.qty == r.qty && n.unit_pay == r.unit_pay);
                    // Only where both cannot fit (a Saturday's pay on the smallest board).
                    assert!(kept || brew + r.qty * r.unit_pay > budget, "day {day} at {budget} g: {} kept", r.item);
                }
                // No more gold than the old board, or than the brewed lines alone.
                let brewed: u64 = new.iter().filter(|r| taught_potion(&r.item, 1, 7)).map(|r| r.qty as u64 * r.unit_pay as u64).sum();
                assert!(promised(&new) <= promised(&old).max(brewed), "day {day}: {} > {}", promised(&new), promised(&old));
                // The same lines at the same pay: only which of them fit changes.
                for r in &new {
                    assert!(tpl.iter().any(|(v, i, _)| *v == r.vendor && *i == r.item) && r.unit_pay == unit_pay(pay(&r.item), 1.0, md), "{r:?}");
                }
                if old.iter().any(|r| mid_year_brew(&r.item)) {
                    assert_eq!(old, new, "day {day}: unchanged when it already asked");
                } else {
                    changed += 1;
                }
                focus += new.iter().any(|r| r.item == "AMFillPotion") as u32;
            }
        }
        assert!(changed > 0, "the old rotation left days without one");
        assert!(focus > 0, "Focus comes up in turn");
        // rc152's day 20780 at 80 g, before: no Year 2-4 potion.
        let old = plan_with(20_780, board_budget(80), &launch_template(0), &[], pay, false, false);
        assert!(!old.iter().any(|r| mid_year_brew(&r.item)));
        // A Saturday at 80 g with HL's shop caps (Maxima 39 g, Wiggenweld 13 g): sized at the capped pay, both fit.
        let cap = |i: &str, p: u32| match i {
            "Maxima" => p.min(39),
            "WoundCleaning" => p.min(13),
            _ => p,
        };
        for day in (20_780..20_810).filter(|d| crate::economy::exchange::market_day(d * 86_400)) {
            let tpl = launch_template(0);
            let mut old = plan_capped(day, board_budget(80), &tpl, &[], pay, true, cap, false);
            cap_test(&mut old, cap);
            let new = plan_capped(day, board_budget(80), &tpl, &[], pay, true, cap, true);
            let mut new = new;
            cap_test(&mut new, cap);
            let brewed: u64 = new.iter().filter(|r| taught_potion(&r.item, 1, 7)).map(|r| r.qty as u64 * r.unit_pay as u64).sum();
            assert!(promised(&new) <= board_budget(80) as u64 && new.iter().any(|r| mid_year_brew(&r.item)), "day {day}");
            assert!(promised(&new) <= promised(&old).max(brewed), "day {day}: no more gold than before");
            if old.iter().any(|r| r.item == "WoundCleaning") {
                assert!(new.iter().any(|r| r.item == "WoundCleaning"), "day {day}: Wiggenweld kept");
            }
        }
        // Market events still come first; an event's own brewed order counts (Ashwinder incursion's Edurus).
        let tpl = launch_template(0);
        let pox = plan_with(20_780, board_budget(80), &tpl, &[MarketEvent::DragonPox], pay, false, true);
        assert_eq!(pox[0].event, "dragon_pox");
        assert!(promised(&pox) <= board_budget(80) as u64);
        let ash = plan_with(20_780, board_budget(400), &tpl, &[MarketEvent::AshwinderIncursion], pay, false, true);
        assert_eq!((ash[0].item.as_str(), ash[0].event.as_str()), ("Edurus", "ashwinder_incursion"));
        // A board with no Year 2-4 potion line is posted as before; an events-only plan (`post_events`) too.
        let plain = parse_board("ThomasBrown:Moonstone:5,LeonaPeck:Dittany_Byproduct:6");
        assert_eq!(plan_with(3, 50, &plain, &[], pay, false, true), plan_with(3, 50, &plain, &[], pay, false, false));
        assert_eq!(plan_with(3, 50, &[], &[MarketEvent::FullMoon], pay, false, true), plan_with(3, 50, &[], &[MarketEvent::FullMoon], pay, false, false));
    }

    /// rc153: the board for 30 days from 20780 with HL's prices, before and after (`--ignored --nocapture`): the day's
    /// rolled market event, then per budget the orders and the galleons promised.
    #[test]
    #[ignore = "board table: cargo test -p server board_demand_table -- --ignored --nocapture"]
    fn board_demand_table() {
        let Some(conn) = shared::paths::openhl_home()
            .and_then(|h| std::fs::read_dir(h.join("cache")).ok())
            .and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()))
            .and_then(|p| rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok())
        else {
            println!("board_demand_table: no HL data on this machine; skipped");
            return;
        };
        let items = crate::inventory::ItemCatalog::load_with(&conn, crate::economy::Switches::ON);
        let vendors = crate::inventory::VendorCatalogRes::load_for_test(&conn, &items);
        let shops = crate::economy::stock::ShopStock::new(crate::inventory::living_lines(&vendors, &items));
        let short = |r: &CommissionRow| format!("{}x{}@{}", r.item.trim_end_matches("_Byproduct"), r.qty, r.unit_pay);
        // A fresh server (80 g) and rc152's day 20781 (159 g: 3.975 active hours the day before).
        for yesterday_s in [0i64, 14_310] {
            let budget = budget_for(yesterday_s);
            let mut tpl = scale_board(&parse_board(&board_spec()), yesterday_s);
            tpl.extend(crate::worldloop::extra_board());
            let tpl = reserve_board(&tpl);
            println!("\nbudget {budget} g (board {} g)\n| day | event | before | g | after | g |\n|---|---|---|---:|---|---:|", board_budget(budget));
            let (mut with_old, mut with_new) = (0, 0);
            for day in 20_780..20_810i64 {
                let evs: Vec<MarketEvent> = MarketEvents::roll_weighted(day, MARKET_EVENT_CHANCE.get(), MarketEvents::default().weights).map(|e| e.0).into_iter().collect();
                let md = crate::economy::exchange::market_day(day * 86_400);
                let run = |on: bool| {
                    let mut rows = plan_capped(day, board_budget(budget), &tpl, &evs, price_of(Some(&items), None, day * 86_400), md, |i, p| capped(i, p, Some(&shops)), on);
                    cap_rows(&mut rows, Some(&shops));
                    rows
                };
                let (old, new) = (run(false), run(true));
                with_old += old.iter().any(|r| mid_year_brew(&r.item)) as u32;
                with_new += new.iter().any(|r| mid_year_brew(&r.item)) as u32;
                let list = |rows: &[CommissionRow]| rows.iter().map(short).collect::<Vec<_>>().join(" ");
                let ev = evs.first().map_or("-".to_owned(), |e| e.id().to_owned());
                println!("| {day}{} | {ev} | {} | {} | {} | {} |", if md { " Sat" } else { "" }, list(&old), promised(&old), if old == new { "same".to_owned() } else { list(&new) }, promised(&new));
            }
            println!("days with a Year 2-4 potion order: before {with_old}/30, after {with_new}/30");
        }
    }

    /// Econ-smuggler pass 2: the board's units follow yesterday's active player-hours.
    #[test]
    fn the_board_scales_with_yesterdays_players() {
        let board = parse_board(&COMMISSIONS.get());
        let at = |h: i64, per: f32| scale_board_for(&board, h * 3600, per);
        let maxima = |b: Vec<(String, String, u32)>| b.iter().find(|r| r.1 == "Maxima").map(|r| r.2);
        assert_eq!(at(80, 80.0), board, "the board as written: 80 player-hours");
        assert_eq!(maxima(at(240, 80.0)), Some(30), "60 players: three times the orders");
        assert_eq!(maxima(at(600, 80.0)), Some(75));
        assert!(at(0, 80.0).iter().all(|r| r.2 >= 1), "a quiet server: at least one unit an order");
        assert_eq!(at(600, 0.0), board, "0: the fixed board (before)");
        assert_eq!(scale_board(&board, 600 * 3600), at(600, COMMISSION_BOARD_HOURS.get()));
    }

    #[test]
    fn deliveries_respect_order_share_and_budget() {
        let row = CommissionRow { id: "commission_0@d1".into(), day: 1, vendor: "PercivalPippin".into(), item: "Maxima".into(), qty: 10, delivered: 0, unit_pay: 72, house_points: 2, event: String::new() };
        let book = CommissionDay { day: 1, budget: 1000, paid: 0, active_s: 0 };
        assert_eq!(units_to_take(3, &row, 0, &book), 3);
        assert_eq!(units_to_take(20, &row, 0, &book), 5, "one account: half the order");
        assert_eq!(units_to_take(20, &row, 4, &book), 1);
        assert_eq!(units_to_take(20, &CommissionRow { delivered: 9, ..row.clone() }, 0, &book), 1, "what the order still wants");
        assert_eq!(units_to_take(20, &row, 0, &CommissionDay { paid: 900, ..book }), 1, "the budget left covers one");
        assert_eq!(units_to_take(20, &row, 0, &CommissionDay { paid: 990, ..book }), 0);
    }

    #[test]
    fn events_post_into_what_is_left() {
        let mut b = Board { day: 3, loaded: true, book: CommissionDay { day: 3, budget: 500, paid: 100, active_s: 0 }, ..default() };
        b.rows = plan(3, 300, &parse_board(&COMMISSIONS.get()), &[], price, false);
        let promised_before = promised(&b.rows);
        let added = b.post_events(&[MarketEvent::FullMoon], price, false, None);
        assert!(!added.is_empty());
        assert!(promised(&b.rows) + 100 <= 500, "promised {} + paid 100 within 500 (before: {promised_before})", promised(&b.rows));
        assert!(b.post_events(&[MarketEvent::FullMoon], price, false, None).is_empty(), "posted once");
        let d = def_of(&added[0], None);
        assert_eq!((d.kind, d.repeat, d.id.as_str()), (QuestKind::Commission, Repeat::Daily, "commission_full_moon_0"));
        assert!(matches!(&d.objectives[0].matcher, Matcher::Deliver { item, .. } if item == "Mooncalf_Byproduct"));
    }

    /// rc157: the pricing profile's board rules, off (the defaults) and on: a losing brew is lifted to a player's
    /// input plus the margin but never to the shops' inputs or past the potion's own shop cap, and the Year 2-4
    /// potion order holds two units when the budget does, both for one account.
    #[test]
    fn the_profile_lifts_losing_brews_and_floors_the_potion_order() {
        use shared::props::PropValue;
        // The lift is in the profile; the two-unit floor and the brew cost floor are its measured extras.
        let on = |key: &str| crate::economy::profile::values(crate::economy::profile::RECOMMENDED).unwrap().into_iter().chain(crate::economy::profile::extras()).find(|(p, _)| p.key() == key).map(|(_, v)| v).unwrap();
        assert_eq!((COMMISSION_LIFT_MARGIN.default_value(), COMMISSION_BREW_MIN_UNITS.default_value()), (0.0, 1));
        assert_eq!((on("economy.commission_lift_margin"), on("economy.commission_brew_min_units"), on("shops.brew_cost_floor")), (PropValue::Float(0.15), PropValue::Int(2), PropValue::Bool(true)));
        // Wiggenweld: Horklump Juice 10 g + Dittany 20 g at the shops (floors 7 + 14), living values 5 + 10; pays 12.
        let wig = [(10, 7, 5, 1), (20, 14, 10, 1)];
        assert_eq!(lift_pay(12, &wig, 1, 0.0, Some(13)), 12, "off: as planned");
        // On, beside HL's 20 g Wiggenweld line (cap 13): never more than buying the potion at the shop to deliver.
        assert_eq!(lift_pay(12, &wig, 1, 0.15, Some(13)), 13);
        // On, with `shops.brew_cost_floor` (the line at its 30 g of inputs: cap 19): Dittany from a player at 10 g
        // plus shop Horklump is 20 g (+15 % = 23), held under the shops' 21 g floors and the cap.
        assert_eq!(lift_pay(12, &wig, 1, 0.15, Some(19)), 19);
        assert_eq!(lift_pay(12, &wig, 1, 0.15, None), 20, "buying every input at the shops still loses 1 g");
        // Maxima (Leech Juice 30 + Spider Fang 10, living 15 + 5) at 36 already pays a player's input: unchanged.
        assert_eq!(lift_pay(36, &[(30, 21, 15, 1), (10, 7, 5, 1)], 1, 0.15, Some(57)), 36);
        assert_eq!(lift_pay(5, &[(10, 7, 10, 1)], 1, 0.15, None), 5, "no input is cheaper from a player");
        assert_eq!(lift_pay(5, &wig, 2, 0.15, None), 10, "two bottles a brew halve the inputs");
        // The board's Year 2-4 potion order at two units.
        let cap = |_: &str, p: u32| p;
        let r = |k: u32, item: &str, pay: u32| CommissionRow { id: format!("commission_{k}@d1"), day: 1, vendor: "PercivalPippin".into(), item: item.into(), qty: 1, delivered: 0, unit_pay: pay, house_points: 0, event: String::new() };
        let board = vec![r(0, "Maxima", 36), r(1, "WoundCleaning", 12), r(2, "Dittany_Byproduct", 12), r(3, "Moonstone", 2)];
        assert_eq!(brew_floor(board.clone(), 90, 1, &cap), board, "off: as planned");
        assert_eq!(brew_floor(board.clone(), 65, 2, &cap), board, "an 80 g day's board holds no two Maxima: as planned");
        let got = brew_floor(board.clone(), 90, 2, &cap);
        assert_eq!(got.iter().map(|r| (r.item.as_str(), r.qty)).collect::<Vec<_>>(), [("Maxima", 2), ("WoundCleaning", 1)], "the back lines give way, the brewed ones stay");
        assert!(crate::quests::commissions::promised(&got) <= 90);
        assert_eq!(brew_floor(board.clone(), 200, 2, &cap).len(), 4);
        let ev = vec![CommissionRow { event: "goblin_unrest".into(), ..r(9, "Maxima", 36) }];
        assert_eq!(brew_floor(ev.clone(), 200, 2, &cap), ev, "an event's order is its own");
        // Off one account delivers half an order (one of two); on, the whole of a two-unit potion order.
        assert_eq!(row_share_with(&got[0], 1), 1);
        assert_eq!(row_share_with(&got[0], 2), 2);
        assert_eq!(row_share_with(&CommissionRow { qty: 3, ..got[0].clone() }, 2), account_share(3), "a bigger order keeps the share");
        assert_eq!(row_share_with(&got[1], 2), 1, "Wiggenweld is not a Year 2-4 potion");
        assert_eq!(row_share(&got[0]), account_share(2), "the default");
        // plan_full off is plan_capped.
        let tpl = launch_template(8 * 3600);
        for day in 20_780..20_790 {
            assert_eq!(plan_full(day, 262, &tpl, &[], price, false, |_, p| p, true, |_, p| p, 1), plan_capped(day, 262, &tpl, &[], price, false, |_, p| p, true));
        }
    }

    /// Fun pass 2: the board trickles out hourly, and an account's share follows the day, so the first
    /// delivery after the reset buys an hour's slice, not a quarter of the day.
    #[test]
    fn the_board_trickles_and_an_account_keeps_pace() {
        let day = 20_000i64;
        let row = CommissionRow { id: "commission_0@d20000".into(), day, vendor: "PercivalPippin".into(), item: "Maxima".into(), qty: 400, delivered: 0, unit_pay: 10, house_points: 1, event: String::new() };
        let book = CommissionDay { day, budget: 4000, paid: 0, active_s: 0 };
        let at = |h: i64, m: i64| day * 86_400 + h * 3600 + m * 60;
        // The integrity pass (4 slices, no pace): a quarter of the order at 00:01.
        assert_eq!(units_to_take_at(1000, &row, 0, 0, &book, at(0, 1), 4, 1.0), (100, Held::Free));
        // Fun pass 2 (24 slices, pace floor 0.25): an hour's slice.
        assert_eq!(units_to_take_at(1000, &row, 0, 0, &book, at(0, 1), 24, 0.25), (16, Held::Free));
        // The same hour again: nothing more until 01:00.
        let taken = CommissionRow { delivered: 16, ..row.clone() };
        let paid = CommissionDay { paid: 160, ..book };
        assert_eq!(units_to_take_at(1000, &taken, 16, 160, &paid, at(0, 30), 24, 0.25), (0, Held::NotYet));
        assert!(units_to_take_at(1000, &taken, 16, 160, &paid, at(1, 0), 24, 0.25).0 > 0, "the next hour's slice");
        // An account's own pace (`economy::paced`): a quarter of its 1,000 g day at once, the rest as the day opens.
        let paced = |h, m, floor| crate::economy::paced(account_daily_cap(book.budget), at(h, m), 24, floor);
        assert_eq!((paced(0, 1, 0.25), paced(12, 0, 0.25), paced(23, 30, 0.25)), (250, 542, 1000));
        assert_eq!(paced(0, 1, 1.0), 1000, "pace floor 1: the whole day at once (before)");
        // The account's day used up.
        assert_eq!(units_to_take_at(1000, &row, 0, 1000, &book, at(23, 0), 24, 0.25), (0, Held::AccountDay));
    }

    /// rc154 (`OPENHL_COMMISSION_WHOLE_UNIT`): on a fresh server's 80 g board (account cap 60 g) rc153's one-bottle
    /// potion orders were held by the hourly slices until late in the UTC day: Maxima (36 g) until 14:00, Focus
    /// (60 g) until 23:00. Now a unit is taken whole once anything of the slice is open; the day's budget, the
    /// account's cap and the slices after it still hold.
    #[test]
    fn a_dear_unit_is_not_held_until_late() {
        let day = 20_781i64;
        let at = |h: i64, m: i64| day * 86_400 + h * 3600 + m * 60;
        let row = |item: &str, pay: u32| CommissionRow { id: "commission_0@d20781".into(), day, vendor: "PercivalPippin".into(), item: item.into(), qty: 1, delivered: 0, unit_pay: pay, house_points: 0, event: String::new() };
        let book = CommissionDay { day, budget: 80, paid: 0, active_s: 0 };
        assert_eq!(account_daily_cap(book.budget), 60);
        let take = |r: &CommissionRow, paid: u32, b: &CommissionDay, t: i64, whole: bool| units_to_take_paced(1, r, 0, paid, b, t, 24, 0.25, whole);
        let (maxima, focus) = (row("Maxima", 36), row("AMFillPotion", 60));
        // Before: held until the slices cover the whole pay.
        assert_eq!(take(&maxima, 0, &book, at(6, 0), false), (0, Held::NotYet));
        assert_eq!(take(&maxima, 0, &book, at(13, 59), false).0, 0);
        assert_eq!(take(&maxima, 0, &book, at(14, 0), false).0, 1);
        assert_eq!(take(&focus, 0, &book, at(22, 59), false).0, 0);
        assert_eq!(take(&focus, 0, &book, at(23, 0), false).0, 1);
        // rc154: at 00:00 and 06:00 alike.
        for t in [at(0, 0), at(6, 0), at(22, 59)] {
            assert_eq!(take(&maxima, 0, &book, t, true), (1, Held::Free));
            assert_eq!(take(&focus, 0, &book, t, true), (1, Held::Free));
        }
        // The account's pace still holds: after a 36 g bottle at 06:00 (15 g paced) nothing more until it catches up.
        let wig = row("WoundCleaning", 12);
        let spent = CommissionDay { paid: 36, ..book };
        assert_eq!(take(&wig, 36, &spent, at(6, 30), true), (0, Held::NotYet));
        assert_eq!(take(&wig, 36, &spent, at(14, 0), true).0, 1, "paced 38 g by 14:00: 2 g open, the 12 g unit taken whole");
        assert_eq!(take(&wig, 36, &spent, at(13, 0), true).0, 0, "paced 35 g by 13:00: nothing open");
        // ... and its day: 60 g taken, nothing more; a unit dearer than what is left of the cap is refused.
        assert_eq!(take(&wig, 60, &CommissionDay { paid: 60, ..book }, at(23, 0), true), (0, Held::AccountDay));
        assert_eq!(take(&focus, 36, &CommissionDay { paid: 0, ..book }, at(23, 0), true), (0, Held::AccountDay), "24 g of the cap left");
        // ... and the day's budget: a unit it cannot cover is not taken.
        assert_eq!(take(&focus, 0, &CommissionDay { paid: 30, ..book }, at(12, 0), true).0, 0, "80 - 30 < 60");
        // The order's own slices: a filled order stays filled.
        assert_eq!(take(&CommissionRow { delivered: 1, ..maxima.clone() }, 0, &book, at(12, 0), true).0, 0);
        // A big order keeps rc153's hourly trickle: 16 of 400 at 00:01, then nothing more in that hour.
        let big = CommissionRow { qty: 400, unit_pay: 10, ..maxima.clone() };
        let rich = CommissionDay { budget: 4000, ..book };
        assert_eq!(units_to_take_paced(1000, &big, 0, 0, &rich, at(0, 1), 24, 0.25, true), (16, Held::Free));
        let taken = CommissionRow { delivered: 16, ..big.clone() };
        assert_eq!(units_to_take_paced(1000, &taken, 16, 160, &CommissionDay { paid: 160, ..rich }, at(0, 30), 24, 0.25, true), (0, Held::NotYet), "a 10 g unit is cheaper than the hour's 167 g");
    }

    /// Fun pass 2: a cleared happening posts its order from the reserve the board left, and the
    /// students who answered it have it first.
    #[test]
    fn a_cleared_happening_posts_its_order_from_the_reserve() {
        assert_eq!(happening_order("poacher_raid"), Some(("LeonaPeck".into(), "Mallowsweet_Byproduct".into(), 20)));
        assert_eq!(happening_order("incursion_spider").map(|o| o.1), Some("Spider_Fang".into()));
        assert!(happening_order("page_hunt").is_none() && happening_order("duelling_hour").is_none());
        // 15 % held back for happenings, plus the Market Day crowd's share (lore-loop §5, 0.03).
        let board = (1000.0 * (1.0 - 0.15 - crowd_share())).floor() as u32;
        assert_eq!(board_budget_for(1000, 0.0), 850, "15 % held back");
        assert_eq!(board_budget(1000), board, "and the crowd's share");
        let mut b = Board { day: 3, loaded: true, book: CommissionDay { day: 3, budget: 1000, paid: 0, active_s: 0 }, ..default() };
        b.rows = plan(3, board_budget(1000), &parse_board(&COMMISSIONS.get()), &[], price, false);
        assert!(promised(&b.rows) <= board as u64);
        let row = b.post_happening("poacher_raid", 1, happening_order("poacher_raid").unwrap(), 36, HashSet::from([7i64]), 5_000).expect("posted");
        assert!(promised(&b.rows) <= 1000, "the day's budget never grows");
        assert_eq!((row.vendor.as_str(), row.event.as_str(), row.id.as_str()), ("LeonaPeck", "happening:poacher_raid", "commission_poacher_raid_1@d3"));
        assert_eq!(b.priority_for(&row.id, 9, 4_000), Err(5_000), "first claim to the raiders");
        assert_eq!(b.priority_for(&row.id, 7, 4_000), Ok(()));
        assert_eq!(b.priority_for(&row.id, 9, 5_000), Ok(()), "then anyone");
        assert!(happening_text("poacher_raid", &row.vendor, &row.item, row.qty).starts_with("Leona Peck has taken in the beasts"));
        let mut spent = Board { day: 3, loaded: true, book: CommissionDay { day: 3, budget: 100, paid: 100, active_s: 0 }, ..default() };
        assert!(spent.post_happening("poacher_raid", 1, happening_order("poacher_raid").unwrap(), 36, HashSet::new(), 0).is_none(), "a spent day posts nothing");
    }

    /// Fun pass 2: in a World, a happening whose goal was reached posts its order once.
    #[test]
    fn a_reached_goal_posts_once_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(CommissionsPlugin);
        app.insert_resource(Quests::for_test(super::super::model::Catalog::default())).init_resource::<super::super::happenings::Happenings>();
        app.update();
        let before = app.world().resource::<Board>().rows.len();
        {
            let mut h = app.world_mut().resource_mut::<super::super::happenings::Happenings>();
            h.start(super::super::happenings::Kind::Incursion { family: "spider", label: "Spider Swarm" }, 0.0, 600.0);
            h.current.as_mut().unwrap().paid = true;
        }
        app.update();
        app.update();
        let b = app.world().resource::<Board>();
        let posted: Vec<&CommissionRow> = b.rows.iter().filter(|r| r.event == "happening:incursion_spider").collect();
        assert_eq!((b.rows.len(), posted.len()), (before + 1, 1), "one order, once");
        assert_eq!(posted[0].item, "Spider_Fang");
    }

    /// Lore-loop §1: Goblin Unrest has Lodgok post his order once, from the happening reserve, and it
    /// is delivered at Gringotts' agent (HL has no Lodgok body in Hogsmeade).
    #[test]
    fn goblin_unrest_posts_lodgoks_order_once_in_a_world() {
        assert_eq!(unrest_order(), Some((LODGOK.into(), "Moonstone".into(), 20)));
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(CommissionsPlugin);
        app.insert_resource(Quests::for_test(super::super::model::Catalog::default())).init_resource::<super::super::happenings::Happenings>();
        app.update();
        let budget = app.world().resource::<Board>().book.budget;
        app.world_mut().resource_mut::<MarketEvents>().active.push((MarketEvent::GoblinUnrest, i64::MAX));
        for _ in 0..3 {
            app.update();
        }
        let b = app.world().resource::<Board>();
        let lodgok: Vec<&CommissionRow> = b.rows.iter().filter(|r| r.vendor == LODGOK).collect();
        assert_eq!(lodgok.len(), 1, "posted once");
        assert_eq!((lodgok[0].item.as_str(), lodgok[0].event.as_str()), ("Moonstone", "happening:goblin_unrest"));
        assert!(promised(&b.rows) <= budget as u64, "the day's budget never grows");
        let q = &app.world().resource::<Quests>().catalog.quests;
        let d = q.iter().find(|d| d.id == "commission_goblin_unrest_1").expect("on the quest screen");
        assert!(d.desc.text().contains("Gringotts' agent"), "{}", d.desc.text());
        // Delivered at the agent's counter, never at a Lodgok body.
        let agent = shared::net::Npc { character: shared::bank::BANKER_ID.into(), activity: String::new(), kind: shared::ambient::NpcKind::Vendor, task: shared::ambient::NpcTask::Idle, look: None };
        let at = Some(Vec3::ZERO);
        assert!(vendor_near(LODGOK, at, &[(&agent, Vec3::new(1.0, 0.0, 0.0))], None));
        assert!(!vendor_near(LODGOK, at, &[(&agent, Vec3::new(50.0, 0.0, 0.0))], None));
        assert!(!vendor_near("ThomasBrown", at, &[(&agent, Vec3::new(1.0, 0.0, 0.0))], None), "only Lodgok's order goes to the agent");
        assert!(bring_to(LODGOK).contains("Honeydukes"));
    }

    /// rc124 (rc123 four-player run): a 1-unit order promised a house point and paid none; the promise now follows what
    /// one account can earn. A closed shop's refusal is the shops' own line; a full order is off the quest screens.
    #[test]
    fn promises_match_payouts_and_closed_shops_say_so() {
        let row = |qty| CommissionRow { id: "commission_3@d20778".into(), day: 20778, vendor: "TimothyTeasdale".into(), item: "Mallowsweet_Byproduct".into(), qty, unit_pay: 13, ..Default::default() };
        let per = HP_PER_UNITS.get();
        let one = def_of(&row(1), None).desc.text().to_owned();
        assert!(!one.contains("house point") && one.contains("13 Galleons for each. Anyone may deliver"), "{one}");
        assert_eq!((house_points_of(1), account_house_points(1)), (0, 0));
        // An account may deliver half an order: ten units let it earn one.
        let ten = def_of(&row(2 * per), None).desc.text().to_owned();
        assert!(ten.contains(&format!("13 Galleons for each, and a house point for every {per} you deliver.")), "{ten}");
        assert_eq!((house_points_of(2 * per), account_house_points(2 * per)), (2, 1));
        assert_eq!(account_house_points(2 * per - 2), 0, "a share of 4: no point, none promised");
        assert!(!def_of(&row(2 * per - 2), None).desc.text().contains("house point"));
        assert!(fit(1, 1000, &[("commission_0".into(), "TimothyTeasdale".into(), "Mallowsweet_Byproduct".into(), 1, 13, String::new())])[0].house_points == 0, "the stored row agrees");
        assert_eq!(closed_line(Some(600)), "The shop is closed until 06:00.");
        assert_eq!(closed_line(None), "The shop is closed.");
        assert_eq!(closed_text("ThomasBrown", None), None, "no population: the reach refusal as before");
        let rows = vec![CommissionRow { delivered: 1, ..row(1) }, CommissionRow { id: "commission_4@d20778".into(), ..row(5) }];
        assert_eq!(filled_defs(&rows), ["commission_3".to_owned()].into());
    }

    /// The board's systems initialise and run together in a World (B0001).
    #[test]
    fn commission_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(CommissionsPlugin);
        app.insert_resource(Quests::for_test(super::super::model::Catalog::default())).init_resource::<super::super::happenings::Happenings>();
        app.update();
        app.update();
        let b = app.world().resource::<Board>();
        assert!(b.loaded && !b.rows.is_empty(), "no store: today's board is planned in memory");
        let n = app.world().resource::<Quests>().catalog.quests.iter().filter(|d| d.kind == QuestKind::Commission).count();
        assert_eq!(n, b.rows.len(), "every order is on the quest screen");
    }
}
