//! Gear / inventory / vendors / potions & usable plants (roadmap item 7,
//! docs/design/gear-inventory.md). Reads HL's `GearItems` / `GearAppearanceItems` /
//! `ItemDefinition` / `VendorStocks` / `LootCategories` tables once at startup (the same
//! "open the cached sqlite directly, no `Install`" posture as `floo.rs` / `population.rs`);
//! everything else — equip, loot, trade, consume — is server state, synced to the owning
//! client only (`InventorySync`, never replicated to everyone: nobody else's bag is their
//! business).
//!
//! Integration with roadmap item 6 (collectibles, built concurrently): enemy kills already
//! push a [`crate::enemies::LootDrop`] per roadmap item 6's sibling work in `enemies.rs`
//! (`LootDrops`, "logged, no consumer yet") — [`drain_enemy_loot`] is that consumer, read
//! non-destructively (an index, not a drain) so nothing else watching the same resource loses
//! events. Chest loot (`collectibles.rs::object_use_requests` rolls it, M8 persists the claim
//! as `persist::ChestClaimed`) is granted the same way by [`grant_chest_loot`], reading that
//! same message — see its doc for why the old "this module doesn't touch chests" note was
//! stale (the roll reached the client as a toast and an anti-relook record, never the bag).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{collections::HashMap, path::PathBuf};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use rusqlite::{Connection, OpenFlags};
use shared::{
    Character,
    appearance::{Appearance, GearSlot},
    combat::{CombatState, Vitals},
    inventory::*,
    net::ReliableChannel,
};

use plugin_host::wit_events as pev;

use crate::{ClientInfo, ServerPlayer};

// ---------------------------------------------------------------------------
// Shopkeeper proximity (2026-10-02, docs/design/gear-inventory.md "Vendor NPC placement"):
// `VendorOpen`/`BuyItem`/`SellItem` used to work from anywhere (a global browser); vendors are
// now physical NPCs (`NpcKind::Vendor`, placed by the ordinary M4a schedule system — see
// `shared::ambient::NpcKind::from_subtype`), so trading requires standing near the one whose id
// matches. `VENDOR_INTERACT_M` matches the E-prompt range the client shows over the shopkeeper
// (`client::hlui::vendor::INTERACT_M`).
// ---------------------------------------------------------------------------

/// This module's tunables as `economy.*` properties (docs/properties/economy.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// How close a player must be to a vendor NPC's current (embodied) position to trade with it.
        #[prop(unit = "m", min = 0.0)]
        pub static VENDOR_INTERACT_M: f32 = 6.0;
        /// M07: the most of one item a single purchase may ask for.
        #[prop(min = 0.0)]
        pub static MAX_BUY_QTY: u32 = 99;
        /// A starting purse (new players aren't broke). With M8 persistence a saved character's own
        /// purse replaces it (`persist::apply_restore`); a new character's is audited as "start".
        #[prop(min = 0.0)]
        pub static STARTING_MONEY: u32 = 150;
        /// Owner's ask (docs/design/floo-map.md "Economy"/"Sources"): "a small free allowance, e.g. a
        /// starting stack..." — enough for a couple of short Hogwarts hops before a new player has seen a
        /// vendor. M8 overwrites this for a restored character the same way it overwrites `STARTING_MONEY`.
        #[prop(min = 0.0)]
        pub static STARTING_FLOO_POWDER: u32 = 3;
        /// Stream G: how many pieces a shop lists from each of HL's random gear pools (`VirtualContainerContents`
        /// `GearCategory` containers such as `RONE_Gear_Epic`, 100-300 pieces each, which HL rolls a few of per visit).
        /// A stable pick per shop and pool; 0 lists none.
        #[prop(min = 0.0, max = 400.0, reload = Restart)]
        pub static VENDOR_GEAR_POOL_PICK: u32 = 12;
        /// rc76 (launch economy): what a new student wears: HL's school uniform (`Outfit_003_Basic`, the
        /// look HL's character presets start in) and its traditional school robe (`Back_001_Basic`),
        /// both Basic (no stats) and bound (they can't be sold, traded or posted). The client tints them
        /// in the Sorted house's colours. A comma list of `GearItems.GearID`s; empty = nothing worn
        /// (rc75). Existing characters keep what they wear.
        #[prop()]
        pub static STARTER_KIT: String = "Outfit_003_Basic,Back_001_Basic".to_owned();
        /// rc76 (launch economy): shop prices of gear by rarity, Basic, Common, Rare, Epic, Legendary: the
        /// scaled HL price times this; 0 = the shops don't sell that rarity. HL's Gladrags lists Legendary
        /// pieces at 100 g on the ÷5 scale, a full set in two days of play: Legendary gear is found in T4/T5
        /// dungeons and traded, Epic costs four times HL's price.
        #[prop(reload = Restart)]
        pub static SHOP_GEAR_MUL: String = "1,1,1.5,4,0".to_owned();
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// rc107: shop rules as `shops.*` properties (docs/properties/shops.md).
pub mod shop_tuning {
    shared::tunables! {
        prefix = "shops";
        /// A shop refuses a potion recipe card to a student below the Year whose Potions class teaches that potion
        /// (Maxima and Edurus Year 3, Focus 4, Invisibility 6, Thunderbrew 7). A card no class teaches is never gated.
        #[prop()]
        pub static RECIPE_YEAR_GATE: bool = false;
        /// A shop sells a brewable potion for at least what its ingredients cost at the cheapest shops (HL prices
        /// Wiggenweld at 20 g against 30 g of Horklump Juice and Dittany, so the shop undercut every brewer and its
        /// orders paid under the ingredients). Raises the shop line, its buy-back and the orders' shop cap with it.
        #[prop(reload = Restart)]
        pub static BREW_COST_FLOOR: bool = false;
    }
}

/// rc107 (`shops.recipe_year_gate`, `gate`): the refusal of `card` to a student in `year` (`None`: no school
/// record, never refused), when it is a recipe card of a potion a later Year's Potions class teaches.
pub(crate) fn recipe_year_refusal(cat: Option<&crate::gathering::CraftCatalog>, card: &str, year: Option<u8>, gate: bool) -> Option<String> {
    let (true, Some(cat), Some(year)) = (gate, cat, year) else { return None };
    let taught = crate::gathering::recipe_card_year(cat, card)?;
    (year < taught).then(|| format!("taught in Year {taught} Potions"))
}

/// `OPENHL_DEV_VENDOR_ANYWHERE=1` (dev/admin override, same posture as `OPENHL_DEV_ANCIENT_FULL`
/// in `combat.rs`): restores the old "vendor screen opens from anywhere" behaviour for testing —
/// a scratch server run by whoever controls its console/env, not a per-player flag.
pub(crate) fn vendor_dev_override() -> bool {
    static DEV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEV.get_or_init(|| {
        let on = std::env::var("OPENHL_DEV_VENDOR_ANYWHERE").is_ok_and(|v| v == "1");
        if on {
            warn!("inventory: OPENHL_DEV_VENDOR_ANYWHERE=1 — vendor trading works from anywhere (dev only)");
        }
        on
    })
}

/// Is `at` within [`VENDOR_INTERACT_M`] of a currently-embodied NPC whose `character` is
/// `vendor_id` and whose kind is [`shared::ambient::NpcKind::Vendor`]? A vendor NPC that is
/// nowhere near any player isn't embodied at all (`population::EMBODY_M`), so a player standing
/// close enough to trade always finds it in this query — no separate "virtual position" lookup
/// needed. `None` (no known position for the requester, e.g. between worlds) fails closed.
fn near_vendor(vendor_id: &str, at: Option<Vec3>, npcs: &Query<(&shared::net::Npc, &Position)>, pop: Option<&crate::population::Population>) -> bool {
    if vendor_dev_override() {
        return true;
    }
    shop_in_reach(vendor_id, at, npcs.iter().map(|(npc, pos)| (npc, pos.0)), pop)
}

/// rc125: [`vendor_in_reach`], or at the counter of a shopkeeper at work inside her own shop, who has no body
/// there (`Population::counter_points`; rc124: every buy from Penny was "too far away" standing at her spot).
pub(crate) fn shop_in_reach<'a>(vendor_id: &str, at: Option<Vec3>, npcs: impl Iterator<Item = (&'a shared::net::Npc, Vec3)>, pop: Option<&crate::population::Population>) -> bool {
    vendor_in_reach(vendor_id, at, npcs) || at.zip(pop.and_then(|p| p.counter_points(vendor_id))).is_some_and(|(at, (kind, points))| at_counter(kind, &points, at))
}

/// The pure test behind [`shop_in_reach`]'s counter: a shopkeeper's kind ([`keeps_shop`]'s rule) and `at` within
/// [`VENDOR_INTERACT_M`] of one of the counter's points.
fn at_counter(kind: shared::ambient::NpcKind, points: &[Vec3], at: Vec3) -> bool {
    (kind == shared::ambient::NpcKind::Vendor || hl_shopkeepers()) && points.iter().any(|p| p.distance(at) <= VENDOR_INTERACT_M.get())
}

/// The pure reach test behind [`near_vendor`] (unit-tested without an ECS).
pub(crate) fn vendor_in_reach<'a>(vendor_id: &str, at: Option<Vec3>, mut npcs: impl Iterator<Item = (&'a shared::net::Npc, Vec3)>) -> bool {
    let Some(at) = at else { return false };
    npcs.any(|(npc, pos)| keeps_shop(npc) && npc.character == vendor_id && pos.distance(at) <= VENDOR_INTERACT_M.get())
}

/// rc82: is this NPC minding a shop? HL's `Registry` "Vendor" subtype, or (`OPENHL_HL_SHOPKEEPERS=0`:
/// not) a character of another kind at one of HL's vendor activities: Arn the goblin travelling vendor
/// (`TravelVendor_HS_AI_BigBridge_Morning`, by the castle's bridge: the castle-side Floo Powder and
/// Dittany) and Penny the house-elf (`HM_AvatarShop_PennyVendor`) have `VendorStocks` rows but are no
/// "Vendor", so their shops could never be opened.
fn keeps_shop(npc: &shared::net::Npc) -> bool {
    npc.kind == shared::ambient::NpcKind::Vendor || (hl_shopkeepers() && npc.activity.contains("Vendor"))
}

fn hl_shopkeepers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_HL_SHOPKEEPERS"))
}

/// G23 (upgrade checklist): every shopkeeper is an Overland NPC (`population.rs` embodies them in
/// the one Overland simulation), so a player whose [`shared::net::PlayerWorld`] is a dungeon can
/// never trade, even if the dungeon's local coordinates happen to overlap a shop's. A missing
/// component (not yet assigned) counts as Overland, matching its `Default`.
fn trade_world_ok(world: Option<&shared::net::PlayerWorld>) -> bool {
    matches!(world, None | Some(shared::net::PlayerWorld::Overland))
}

/// G23 (upgrade checklist, 2026-10-05): which shopkeeper this player is currently trading with —
/// set only by a *successful* [`VendorOpen`] (in reach, same world, not barred) and removed by a
/// refused one. `SellItem` carries no vendor id on the wire (HL's sell tab belongs to whichever
/// vendor screen is open), so the server keys selling on this session instead of trusting the
/// client: no session, or the session's vendor no longer within [`VENDOR_INTERACT_M`] in the
/// Overland, means a refusal — remote selling is closed without a protocol bump.
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub struct VendorSession(pub String);

/// The sell-side gate: `Ok(vendor id)` when the player may sell right now, else the refusal text
/// sent back in [`TradeResult::reason`].
fn sell_gate<'a>(
    session: Option<&VendorSession>,
    world: Option<&shared::net::PlayerWorld>,
    at: Vec3,
    npcs: impl Iterator<Item = (&'a shared::net::Npc, Vec3)>,
    dev_anywhere: bool,
    pop: Option<&crate::population::Population>,
) -> Result<String, &'static str> {
    let Some(VendorSession(vendor)) = session else { return Err("talk to a shopkeeper first") };
    if dev_anywhere {
        return Ok(vendor.clone());
    }
    if !trade_world_ok(world) || !shop_in_reach(vendor, Some(at), npcs, pop) {
        return Err("too far away");
    }
    Ok(vendor.clone())
}

/// rc168-gather: [`sell_gate`] widened to an owl office (`owlpost.shop_sales`): out of the keeper's reach, a player
/// with a selling session who stands at an owl office (`by_owl`) sells by owl. `Ok((vendor, by owl))`.
fn owl_gate(gate: Result<String, &'static str>, session: Option<&VendorSession>, by_owl: bool) -> Result<(String, bool), &'static str> {
    match (gate, session) {
        (Ok(v), _) => Ok((v, false)),
        (Err("too far away"), Some(VendorSession(v))) if by_owl => Ok((v.clone(), true)),
        (Err(e), _) => Err(e),
    }
}

/// rc168-gather: the shop a sale by owl ([`OWL_SHOP_ID`]) goes to: the one paying most for one unit of a living line the
/// bag holds (`only`: which items count); on a tie a Hogsmeade shop that takes owl orders (`owlpost.order_shops`: the
/// name a student knows, rc168 walk: a hamlet's shop came up by id), then by shop id; with what that unit pays.
/// `None`: no shop buys any.
pub(crate) fn owl_shop(vendors: &VendorCatalogRes, items: &ItemCatalog, stock: Option<&crate::economy::stock::ShopStock>, inv: &Inventory, only: impl Fn(&str) -> bool) -> Option<(String, u32)> {
    let shops = crate::owlpost::ORDER_SHOPS.get();
    let known = |id: &str| shops.split(',').any(|s| s.trim() == id);
    let mut best: Option<(u32, &str)> = None;
    for s in inv.items.iter().filter(|s| s.qty > 0 && items.is_living(&s.id) && only(&s.id)) {
        let line = shared::inventory::base_item(&s.id);
        for v in &vendors.0 {
            let pays = match stock {
                Some(st) => st.line(&v.id, line).filter(|l| l.room() > 0).map(|l| l.payout(1)),
                None => v.lines.iter().find(|l| l.item_id == line).and_then(|_| items.sell_price(&s.id)),
            };
            if let Some(p) = pays
                && best.is_none_or(|(bp, bid)| (p, known(&v.id), std::cmp::Reverse(v.id.as_str())) > (bp, known(bid), std::cmp::Reverse(bid)))
            {
                best = Some((p, v.id.as_str()));
            }
        }
    }
    best.map(|(p, v)| (v.to_owned(), p))
}

/// rc123: a reach refusal says the shop is closed while its keeper sleeps (no body at the counter:
/// rc122 got "too far away" standing at Pippin's at 01:00), else "too far away".
fn reach_refusal(vendor: &str, pop: Option<&crate::population::Population>) -> String {
    far_text(pop.and_then(|p| p.closed_until(vendor)))
}

pub fn far_text(closed: Option<Option<u16>>) -> String {
    match closed {
        Some(Some(h)) => format!("the shop is closed until {:02}:{:02}", h / 100, h % 100),
        Some(None) => "the shop is closed".into(),
        None => "too far away".into(),
    }
}

// ---------------------------------------------------------------------------
// Catalogs (loaded once from the DB)
// ---------------------------------------------------------------------------

struct GearRow {
    slot: GearSlot,
    ga: String,
    rarity: Rarity,
}

/// `GearItems` (1,124 rows) + `GearAppearanceItems` (465 rows, confirmed a bijection live:
/// every appearance has at least one gear row, every gear row's appearance exists) joined and
/// sorted the same way the client's avatar catalog sorts its per-slot `GearAppearanceID` lists
/// (plain string order — `client::appearance::catalog::Catalog::gear_by_slot`'s doc), so this
/// server computes the identical numeric id the client's catalog would without ever reading
/// `hlconv avatar`'s `catalog.json` itself.
#[derive(Resource)]
pub struct GearCatalog {
    by_id: HashMap<String, GearRow>,
    /// Per [`GearSlot::ALL`]: every `GearAppearanceID` of that slot, sorted — the same id space
    /// `Appearance::gear` indexes into.
    by_slot: [Vec<String>; 6],
}

impl GearCatalog {
    /// Economy Stage F tests: a catalog of (GearID, slot, rarity), one appearance each.
    #[cfg(test)]
    pub(crate) fn for_test(rows: &[(&str, GearSlot, Rarity)]) -> Self {
        let mut by_slot: [Vec<String>; 6] = Default::default();
        let by_id = rows
            .iter()
            .map(|(id, slot, r)| {
                by_slot[*slot as usize].push(format!("GA_{id}"));
                ((*id).to_owned(), GearRow { slot: *slot, ga: format!("GA_{id}"), rarity: *r })
            })
            .collect();
        Self { by_id, by_slot }
    }

    /// Economy Stage F tests: some `GearID` of this rarity.
    #[cfg(test)]
    pub(crate) fn by_rarity_for_test(&self, r: Rarity) -> Option<String> {
        let mut v: Vec<&String> = self.by_id.iter().filter(|(_, g)| g.rarity == r).map(|(id, _)| id).collect();
        v.sort();
        v.first().map(|s| (*s).clone())
    }

    pub(crate) fn load(conn: &Connection) -> Self {
        let mut by_id = HashMap::new();
        let mut slot_ids: [Vec<String>; 6] = Default::default();
        let mut stmt = match conn.prepare("SELECT GearID, SlotID, GearAppearanceID FROM GearItems") {
            Ok(s) => s,
            Err(e) => {
                warn!("inventory: GearItems: {e:#}");
                return Self { by_id, by_slot: slot_ids };
            }
        };
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .map(|it| it.filter_map(Result::ok).collect::<Vec<_>>())
            .unwrap_or_default();
        // Rarity comes from `ItemDefinition.RarityTier` (same `ItemID` as `GearID`); read once.
        // rc124 (owner: challenge rewards have powers and trade as bag items): HL's `GearAesthetic` pieces (its
        // appearance unlocks, all `RarityTier` Legendary) wear at their HL rarity too ([`aesthetic_power`]).
        let types = if aesthetic_power() { "'GearStated', 'GearAesthetic'" } else { "'GearStated'" };
        let rarity: HashMap<String, Rarity> = conn
            .prepare(&format!("SELECT ItemID, RarityTier FROM ItemDefinition WHERE ItemType IN ({types})"))
            .and_then(|mut s| {
                s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?.collect::<Result<Vec<_>, _>>()
            })
            .map(|v| v.into_iter().map(|(id, r)| (id, Rarity::from_db(&r))).collect())
            .unwrap_or_default();
        let mut ga_slot: HashMap<String, GearSlot> = HashMap::new();
        for (gear_id, slot_id, ga) in &rows {
            let Some(slot) = GearSlot::ALL.iter().find(|s| s.key() == slot_id).copied() else { continue };
            ga_slot.entry(ga.clone()).or_insert(slot);
            let r = rarity.get(gear_id).copied().unwrap_or_default();
            by_id.insert(gear_id.clone(), GearRow { slot, ga: ga.clone(), rarity: r });
        }
        let mut gas: Vec<String> = ga_slot.keys().cloned().collect();
        gas.sort_unstable();
        for ga in gas {
            let slot = ga_slot[&ga];
            slot_ids[slot as usize].push(ga);
        }
        info!("inventory: gear catalog {} GearIDs, {} appearances", by_id.len(), slot_ids.iter().map(Vec::len).sum::<usize>());
        Self { by_id, by_slot: slot_ids }
    }

    /// rc167: a gear id's row; a rolled id (`<GearID>~<defence>.<damage>`) is its HL `GearID`'s.
    fn row(&self, gear_id: &str) -> Option<&GearRow> {
        self.by_id.get(shared::inventory::split_roll(gear_id).0)
    }

    pub(crate) fn slot_of(&self, gear_id: &str) -> Option<GearSlot> {
        self.row(gear_id).map(|g| g.slot)
    }

    pub(crate) fn rarity_of(&self, gear_id: &str) -> Rarity {
        self.row(gear_id).map(|g| g.rarity).unwrap_or_default()
    }

    /// rc167: what a worn piece adds: its id's roll, else its rarity's fixed roll.
    pub(crate) fn roll_of(&self, gear_id: &str) -> (u8, u8) {
        shared::inventory::gear_roll(gear_id, self.rarity_of(gear_id))
    }

    /// rc167: every `GearID` of `slot` and `rarity`, sorted (the drop picker's candidates, `gear::pick`).
    pub(crate) fn pieces(&self, slot: GearSlot, rarity: Rarity) -> Vec<String> {
        let mut v: Vec<String> = self.by_id.iter().filter(|(_, g)| g.slot == slot && g.rarity == rarity).map(|(id, _)| id.clone()).collect();
        v.sort_unstable();
        v
    }

    /// The numeric `Appearance::gear` id this `GearID` resolves to for `slot` (1-based; 0 if
    /// unknown — the caller should then refuse the equip rather than show nothing).
    pub(crate) fn appearance_id(&self, gear_id: &str) -> u16 {
        let Some(row) = self.row(gear_id) else { return 0 };
        self.by_slot[row.slot as usize].iter().position(|g| *g == row.ga).map_or(0, |i| (i + 1) as u16)
    }
}

/// `ItemDefinition`: buy/sell price and whether an item can be sold at all (gear, mostly;
/// quest/brewed potions are `Sellable = 0`).
#[derive(Resource, Default)]
pub struct ItemCatalog {
    rows: HashMap<String, ItemRow>,
    /// Economy Stage A: the price scale (`crate::economy::buy_price` / `sell_price`).
    sw: crate::economy::Switches,
    /// rc107: the Exchange base of brewable potions HL prices at 0 ([`ItemCatalog::price_brews`]).
    brew_base: HashMap<String, u32>,
    /// rc124: the HL `EconomyValue` an HL `GearAesthetic` piece (priced 0) takes its Exchange base from: the
    /// cheapest `GearStated` piece of its `RarityTier` ([`ItemCatalog::exchange_base`]).
    aesthetic_base: HashMap<String, u32>,
}

/// rc124 (owner decision): HL's `GearAesthetic` pieces (the challenge rewards, house capes) are worn with their
/// HL `RarityTier`'s gear power and trade on the Exchange at that rarity's stated-gear price.
/// `OPENHL_AESTHETIC_POWER=0`: looks only (Basic), Exchange base the 2 g floor, as rc76-123.
pub(crate) fn aesthetic_power() -> bool {
    shared::social::env_on("OPENHL_AESTHETIC_POWER")
}

#[derive(Clone, Default)]
struct ItemRow {
    sellable: bool,
    buy: u32,
    sell: u32,
    /// `ItemType` `GearStated`: sells only to a shop that stocks gear (economy Stage A).
    gear: bool,
    /// Economy Stage E: HL's `ItemType` (living shop lines, Exchange listings).
    ty: Box<str>,
}

impl ItemCatalog {
    fn load(conn: &Connection) -> Self {
        Self::load_with(conn, crate::economy::Switches::env())
    }

    pub(crate) fn load_with(conn: &Connection, sw: crate::economy::Switches) -> Self {
        let mut rows = HashMap::new();
        let q = conn.prepare("SELECT ItemID, EconomyValue, SellPrice, Sellable, ItemType FROM ItemDefinition").and_then(|mut s| {
            s.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u32,
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u32,
                    r.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0,
                    r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
        });
        match q {
            Ok(v) => {
                for (id, buy, sell, sellable, ty) in v {
                    rows.insert(id, ItemRow { sellable, buy, sell, gear: ty == "GearStated", ty: ty.into() });
                }
            }
            Err(e) => warn!("inventory: ItemDefinition: {e:#}"),
        }
        let mut aesthetic_base = HashMap::new();
        if aesthetic_power() {
            let q = conn.prepare(
                "SELECT a.ItemID, (SELECT MIN(s.EconomyValue) FROM ItemDefinition s WHERE s.ItemType = 'GearStated' AND s.RarityTier = a.RarityTier)
                 FROM ItemDefinition a WHERE a.ItemType = 'GearAesthetic' AND IFNULL(a.EconomyValue, 0) = 0",
            );
            if let Ok(mut s) = q
                && let Ok(v) = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))).and_then(|it| it.collect::<Result<Vec<_>, _>>())
            {
                aesthetic_base.extend(v.into_iter().filter_map(|(id, b)| Some((id, b.filter(|b| *b > 0)? as u32))));
            }
        }
        info!("inventory: item catalog {} rows ({} appearance pieces priced as stated gear on the Exchange)", rows.len(), aesthetic_base.len());
        Self { rows, sw, brew_base: HashMap::new(), aesthetic_base }
    }

    /// Buy price: HL's `EconomyValue` on the economy's price scale, with a floor for rows HL prices
    /// at 0 (e.g. Basic-tier gear), so nothing in a shop is ever free (`crate::economy::buy_price`).
    pub(crate) fn buy_price(&self, id: &str) -> u32 {
        crate::economy::buy_price(self.row(id).map(|r| r.buy).unwrap_or(0), self.sw)
    }

    /// rc107 (bug): the base of the Exchange's reference price: the shop price ([`Self::buy_price`]), except for a
    /// brewable potion HL prices at 0 (Felix Felicis), whose base is its ingredients' cost ([`Self::price_brews`]).
    /// HL's 0 put Felix's band at 1-8 g against ~50 g of ingredients. rc124: an HL appearance piece (`GearAesthetic`,
    /// HL price 0) takes the scaled price of its rarity's stated gear (Legendary: HL 500 -> 100 g, band 25-400 g; the
    /// 2 g floor gave 1-8 g). Shops still neither stock nor pay more for it.
    pub(crate) fn exchange_base(&self, id: &str) -> u32 {
        let id = shared::inventory::base_item(id);
        self.brew_base
            .get(id)
            .copied()
            .or_else(|| self.aesthetic_base.get(id).map(|v| crate::economy::buy_price(*v, self.sw)))
            .unwrap_or_else(|| self.buy_price(id))
    }

    /// rc107: sets [`Self::exchange_base`] of every brewable potion HL prices at 0 to its ingredients' cost a bottle
    /// (each ingredient at the cheapest shop line's price, the brew divided by its yield, rounded up). A potion with
    /// an ingredient no shop sells keeps the shop price. No shop buys these potions back; this is the Exchange only.
    /// Returns the potions priced.
    pub(crate) fn price_brews(&mut self, cat: &crate::gathering::CraftCatalog, vendors: &VendorCatalogRes) -> usize {
        self.brew_base.clear();
        for (id, p) in &cat.potions {
            if self.rows.get(id).is_none_or(|r| r.buy > 0) || p.ingredients.is_empty() {
                continue;
            }
            let cost: Option<u32> = p.ingredients.iter().map(|(i, q)| vendors.cheapest(i).map(|g| g * q)).sum();
            if let Some(c) = cost {
                let base = c.div_ceil(p.yield_qty.max(1)).max(self.buy_price(id));
                self.brew_base.insert(id.clone(), base);
            }
        }
        self.brew_base.len()
    }

    /// Every `ItemDefinition` id (HL's item names are keyed by them: `quests::model::set_item_names`).
    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.rows.keys().map(String::as_str)
    }

    /// rc101: an Exceptional potion is its HL potion's row (type, prices): quality never pays more at a shop.
    fn row(&self, id: &str) -> Option<&ItemRow> {
        self.rows.get(shared::inventory::base_item(id))
    }

    pub(crate) fn sell_price(&self, id: &str) -> Option<u32> {
        let r = self.row(id)?;
        r.sellable.then(|| crate::economy::sell_price(r.sell, self.sw))
    }

    /// rc107: a potion recipe card HL prices at 0 (a story reward), while those lock their potion
    /// (`gathering::story_recipes_locked`; `OPENHL_STORY_RECIPES_LOCKED=0`: none is, shops list them again).
    pub(crate) fn story_recipe(&self, id: &str) -> bool {
        crate::gathering::story_recipes_locked() && self.row(id).is_some_and(|r| &*r.ty == "Recipe_Potion" && r.buy == 0)
    }

    /// rc147 (`scratch/notes/rc147-econ-protocol.md`): a decor recipe (HL `Recipe_Transfig`) while the Room's decor is
    /// unavailable (`ror::decor_enabled` false): nothing can be conjured with it, so no shop lists it (Thomas Brown's
    /// 18, about 4,970 g). `OPENHL_DECOR_RECIPES_ROOM_GATE=0`: listed anyway (rc146).
    pub(crate) fn closed_decor_recipe(&self, id: &str) -> bool {
        decor_recipes_closed() && self.row(id).is_some_and(|r| &*r.ty == "Recipe_Transfig")
    }

    /// HL gear (`GearStated`).
    pub(crate) fn is_gear(&self, id: &str) -> bool {
        self.row(id).is_some_and(|r| r.gear)
    }

    /// Economy Stage E: an HL item (it has an `ItemDefinition` row).
    pub(crate) fn known(&self, id: &str) -> bool {
        self.row(id).is_some()
    }

    /// Economy Stage E: HL's `ItemType` of an item.
    pub(crate) fn item_type(&self, id: &str) -> Option<String> {
        self.row(id).map(|r| r.ty.to_string())
    }

    /// Economy Stage E: goods whose shop lines live (`economy::stock::living_type`).
    pub(crate) fn is_living(&self, id: &str) -> bool {
        id != FLOO_POWDER_ID && self.row(id).is_some_and(|r| crate::economy::stock::living_type(&r.ty))
    }
}

struct VendorDef {
    id: String,
    name: String,
    lines: Vec<VendorLine>,
    /// Stocks HL gear: the only kind of shop that buys gear back (economy Stage A).
    gear_shop: bool,
}

/// Every vendor's resolved stock, built once at startup. No physical placement/proximity yet
/// (`VendorStocks.VendorLocationID` names a shop building, not a world transform we have —
/// see docs/design/gear-inventory.md "Simplifications"), so [`VendorListRequest`] is a global
/// browser rather than "the shopkeeper you're standing in front of".
#[derive(Resource, Default)]
pub struct VendorCatalogRes(Vec<VendorDef>);

impl VendorCatalogRes {
    fn load(conn: &Connection, items: &ItemCatalog) -> Self {
        let vendors: Vec<(String, String)> = conn
            .prepare("SELECT VendorID, ContainerID FROM VendorStocks")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default();
        let mut out = vec![];
        let virtual_stock = virtual_stock_enabled();
        for (id, category) in vendors {
            let mut visited = std::collections::HashSet::new();
            let mut ids = resolve_category(conn, &category, &mut visited, 0, virtual_stock.then_some(id.as_str()));
            // Stream G: a shop whose own HL container is empty but whose HL stock lives in another pool.
            if ids.is_empty()
                && virtual_stock
                && let Some((_, pool)) = STOCK_FALLBACKS.iter().find(|(v, _)| *v == id)
            {
                ids = resolve_category(conn, pool, &mut visited, 0, Some(id.as_str()));
            }
            if ids.is_empty() {
                continue;
            }
            // rc107: HL's price-0 potion recipe cards are story rewards (Edurus, Felix Felicis; Wiggenweld's unlocks
            // nothing). rc102 made them lock their potion (`gathering::story_recipes_locked`), but Pippin still sold
            // `Recipe_Edurus` at the 2 g floor, so a Year 1 learned the Year 3 recipe for 2 g. Off the shelves with the lock.
            let mut lines: Vec<VendorLine> = ids.into_iter().filter(|i| !items.story_recipe(i) && !items.closed_decor_recipe(i)).map(|item_id| VendorLine { price: items.buy_price(&item_id), item_id, stock: u32::MAX }).collect();
            lines.sort_by(|a, b| a.item_id.cmp(&b.item_id));
            lines.dedup_by(|a, b| a.item_id == b.item_id);
            let gear_shop = lines.iter().any(|l| items.is_gear(&l.item_id));
            out.push(VendorDef { name: display_name(&id), id, lines, gear_shop });
        }
        // Floo Powder (docs/design/floo-map.md "Economy"): not a real `VendorStocks` row (HL has
        // none — see `FLOO_POWDER_ID`'s doc), so it's added by hand to two sensible HL vendors
        // instead of coming out of `resolve_category`: J. Pippin's Potions (Hogsmeade's
        // apothecary) and Arn's Wanderer Shop (stand-in "castle-adjacent" vendor). `or_insert`
        // so this still works against a DB where one of these ids resolved no other stock.
        // Economy Stage A: 6 / 9 g (`economy.floo_price_*`; 12 / 20 with `OPENHL_ECON_PRICE_SCALE=0`).
        let (hogsmeade, castle) = crate::economy::floo_prices(items.sw);
        for (id, price) in [("PercivalPippin", hogsmeade), ("Arn", castle)] {
            let line = VendorLine { item_id: FLOO_POWDER_ID.to_owned(), price, stock: u32::MAX };
            match out.iter_mut().find(|v| v.id == id) {
                Some(v) => v.lines.push(line),
                None => out.push(VendorDef { name: display_name(id), id: id.to_owned(), lines: vec![line], gear_shop: false }),
            }
        }
        // Beast-loop pass: Penny's Creature Feed (HL price 0, the 2 g floor) at `vivarium.npc_feed_price`, a fallback
        // dearer than a grower's Mallowsweet.
        for l in out.iter_mut().flat_map(|v| v.lines.iter_mut()).filter(|l| l.item_id == crate::vivarium::NPC_FEED) {
            l.price = crate::vivarium::NPC_FEED_PRICE.get().max(1);
        }
        // ror-decor pass: Tomes and Scrolls also sells HL's first-Room decor recipes (`ror::vendor_lines`;
        // `OPENHL_ROR_RECIPE_SOURCES=0`: not).
        for (vendor, item_id, price) in crate::ror::vendor_lines(conn) {
            if let Some(v) = out.iter_mut().find(|v| v.id == vendor)
                && !v.lines.iter().any(|l| l.item_id == item_id)
            {
                v.lines.push(VendorLine { item_id, price, stock: u32::MAX });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        info!("inventory: {} vendors with resolvable stock", out.len());
        Self(out)
    }

    /// rc76: gear lines priced along [`SHOP_GEAR_MUL`] by rarity, rarities at 0 unlisted
    /// (`OPENHL_SHOP_GEAR_CURVE=0`: HL's scaled prices, every rarity). Returns lines (repriced, dropped).
    pub(crate) fn price_gear(&mut self, cat: &GearCatalog) -> (usize, usize) {
        if !shared::social::env_on("OPENHL_SHOP_GEAR_CURVE") {
            return (0, 0);
        }
        let mul = shop_gear_mul(&SHOP_GEAR_MUL.get());
        let (mut repriced, mut dropped) = (0, 0);
        for v in &mut self.0 {
            v.lines.retain_mut(|l| {
                if cat.slot_of(&l.item_id).is_none() {
                    return true;
                }
                let m = mul[cat.rarity_of(&l.item_id) as usize];
                if m <= 0.0 {
                    dropped += 1;
                    return false;
                }
                if m != 1.0 {
                    l.price = ((l.price as f32 * m).round() as u32).max(1);
                    repriced += 1;
                }
                true
            });
        }
        info!("inventory: shop gear by rarity x{mul:?}: {repriced} line(s) repriced, {dropped} unlisted");
        (repriced, dropped)
    }

    /// rc148 (`scratch\notes\rc148-live-protocol.md`): a shop with nothing for sale (Tomes and Scrolls while the
    /// Room's decor is off) is left out, so the client's talk to its keeper delivers his commission instead of
    /// opening an empty shop window (`client::hlui::vendor::talk_route`). `OPENHL_EMPTY_SHOP_UNLISTED=0`: listed (rc147).
    fn list(&self) -> Vec<(String, String)> {
        let unlisted = empty_shop_unlisted();
        self.0.iter().filter(|v| !(unlisted && v.lines.is_empty())).map(|v| (v.id.clone(), v.name.clone())).collect()
    }

    /// rc78 (`economy::sim_launch`): the prices of the gear `vendor` lists.
    #[cfg(test)]
    pub(crate) fn gear_prices(&self, vendor: &str, items: &ItemCatalog) -> Vec<u32> {
        self.find(vendor).map(|v| v.lines.iter().filter(|l| items.is_gear(&l.item_id)).map(|l| l.price).collect()).unwrap_or_default()
    }

    fn find(&self, id: &str) -> Option<&VendorDef> {
        self.0.iter().find(|v| v.id == id)
    }

    /// Gear pass: every shop line of gear, (item, price) (`economy::sim_loom`).
    pub(crate) fn gear_lines<'a>(&'a self, cat: &'a GearCatalog) -> impl Iterator<Item = (&'a str, u32)> + 'a {
        self.0.iter().flat_map(|v| v.lines.iter()).filter(|l| cat.slot_of(&l.item_id).is_some()).map(|l| (l.item_id.as_str(), l.price))
    }

    /// rc107: the lowest line price any shop lists `item` at (`None`: no shop sells it).
    pub(crate) fn cheapest(&self, item: &str) -> Option<u32> {
        self.0.iter().filter_map(|v| v.lines.iter().find(|l| l.item_id == item)).map(|l| l.price).min()
    }

    /// What one `item` costs at the cheapest shop that lists it right now: each listing at what `handle_buy` charges
    /// (a living line's stock- and market-event-priced unit, else the list price). `None`: no shop sells it.
    pub(crate) fn cheapest_now(&self, item: &str, stock: Option<&crate::economy::stock::ShopStock>) -> Option<u32> {
        self.0.iter().filter_map(|v| v.lines.iter().find(|l| l.item_id == item).map(|l| stock.and_then(|s| s.line(&v.id, item)).map_or(l.price, |live| live.price()))).min()
    }

    /// rc108 (`shops.brew_cost_floor`): raises every shop line of a brewable potion to its ingredients' cost a bottle
    /// (each ingredient at the cheapest shop line, the brew divided by its yield, rounded up). A potion with an
    /// ingredient no shop sells is left alone. Returns the lines raised.
    pub(crate) fn price_brew_lines(&mut self, cat: &crate::gathering::CraftCatalog) -> usize {
        let costs: Vec<(String, u32)> = cat
            .potions
            .iter()
            .filter(|(_, p)| !p.ingredients.is_empty())
            .filter_map(|(id, p)| p.ingredients.iter().map(|(i, q)| self.cheapest(i).map(|g| g * q)).sum::<Option<u32>>().map(|c| (id.clone(), c.div_ceil(p.yield_qty.max(1)))))
            .collect();
        let mut raised = 0;
        for v in &mut self.0 {
            for l in &mut v.lines {
                if let Some((_, c)) = costs.iter().find(|(id, _)| *id == l.item_id)
                    && l.price < *c
                {
                    l.price = *c;
                    raised += 1;
                }
            }
        }
        raised
    }

    /// rc125 (`/economy item`): every shop that lists `item`, with its line price.
    pub(crate) fn stockists(&self, item: &str) -> Vec<(String, u32)> {
        self.0.iter().filter_map(|v| v.lines.iter().find(|l| l.item_id == item).map(|l| (v.id.clone(), l.price))).collect()
    }

    /// Contraband pass (`crate::contraband`): does any shop sell this item?
    pub(crate) fn sold_by_any(&self, item: &str) -> bool {
        self.0.iter().any(|v| v.lines.iter().any(|l| l.item_id == item))
    }

    /// Does this shopkeeper buy gear (it stocks some)? Unknown vendors don't.
    pub(crate) fn buys_gear(&self, id: &str) -> bool {
        self.find(id).is_some_and(|v| v.gear_shop)
    }

    /// A shop's line price (the econ sim, tests and fun pass 2's owl orders).
    pub(crate) fn price(&self, vendor: &str, item: &str) -> Option<u32> {
        self.find(vendor)?.lines.iter().find(|l| l.item_id == item).map(|l| l.price)
    }

    #[cfg(test)]
    pub(crate) fn lines(&self, vendor: &str) -> Vec<VendorLine> {
        self.find(vendor).map(|v| v.lines.clone()).unwrap_or_default()
    }

    /// rc107 (`economy::sim_audit`): every vendor id.
    #[cfg(test)]
    pub(crate) fn vendor_ids(&self) -> Vec<String> {
        self.0.iter().map(|v| v.id.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn load_for_test(conn: &Connection, items: &ItemCatalog) -> Self {
        Self::load(conn, items)
    }
}

/// Every `LootContainerContents` row under `category`, resolved to `ItemDefinition.ItemID`s:
/// an `ITEM_<id>` entry strips its prefix; one that's itself a category (depth-capped at 4,
/// cycle-guarded by `visited`) is expanded; anything else (a dead/self-referential reference —
/// confirmed live on a few rows, e.g. Ollivander's wand category) is skipped. Every row is kept
/// (not randomly rolled): a persistent multiplayer shop's whole catalog, not one single-player
/// visit's random pick — see docs/design/gear-inventory.md "Simplifications".
///
/// Stream G (2026-10-21): HL keeps most shop stock in **virtual containers**
/// (`VirtualContainerList` / `VirtualContainerContents`), which this used to skip: Tomes and Scrolls'
/// `VEND_ThomasBrown` (the "self-referential sentinel" row *is* its virtual container: 18 conjuration
/// recipes), Gladrags' `RONE_Gear_Epic` / `_Rare` / `_Legendary` gear pools and the hamlet vendors'.
/// With `vendor` set (`None` = the old behaviour, `OPENHL_VENDOR_VIRTUAL_STOCK=0`), a container id is
/// expanded into its items; a `GearCategory` pool (hundreds of pieces HL rolls a few from per visit)
/// lists a stable [`VENDOR_GEAR_POOL_PICK`] of them per shop.
fn resolve_category(conn: &Connection, category: &str, visited: &mut std::collections::HashSet<String>, depth: u32, vendor: Option<&str>) -> Vec<String> {
    if depth > 4 || !visited.insert(category.to_owned()) {
        return vec![];
    }
    let rows: Vec<String> = conn
        .prepare("SELECT ContainerID FROM LootContainerContents WHERE LootCategoryID = ?1")
        .and_then(|mut s| s.query_map([category], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
        .unwrap_or_default();
    let mut out = vec![];
    for id in rows {
        if id == category {
            // Self-referential row: HL's virtual container of the same name (VEND_ThomasBrown), or an empty
            // sentinel (VEND_GerboldOllivander, whose container has no rows).
            if let Some(v) = vendor {
                out.extend(virtual_items(conn, &id, v));
            }
            continue;
        }
        let stripped = id.strip_prefix("ITEM_").unwrap_or(&id);
        if let Some(item) = canonical_item(conn, stripped).or_else(|| canonical_item(conn, &id)) {
            out.push(item);
        } else if category_exists(conn, &id) {
            out.extend(resolve_category(conn, &id, visited, depth + 1, vendor));
        } else if let Some(v) = vendor {
            out.extend(virtual_items(conn, &id, v));
        }
        // else: unresolvable (a dead group reference or a currency token like `KNUTS_1-15`) — skipped.
    }
    out
}

/// rc147: decor recipes (HL `Recipe_Transfig`) are dead while the Room's decor is off ([`ItemCatalog::closed_decor_recipe`]).
pub(crate) fn decor_recipes_closed() -> bool {
    shared::social::env_on("OPENHL_DECOR_RECIPES_ROOM_GATE") && !crate::ror::decor_enabled()
}

/// `OPENHL_VENDOR_VIRTUAL_STOCK=0`: shops resolve stock as before stream G (no virtual containers, no
/// fallbacks: Tomes and Scrolls and Ollivanders closed, Gladrags one item).
fn virtual_stock_enabled() -> bool {
    shared::social::env_on("OPENHL_VENDOR_VIRTUAL_STOCK")
}

/// `OPENHL_EMPTY_SHOP_UNLISTED=0`: a shop with nothing for sale stays in the vendor list (rc147).
fn empty_shop_unlisted() -> bool {
    shared::social::env_on("OPENHL_EMPTY_SHOP_UNLISTED")
}

/// Shops whose own HL stock container is empty, and the HL loot category their stock comes from instead:
/// Ollivanders' `VEND_GerboldOllivander` has no rows (HL sells handles through its wand screen), and HL's
/// wand-handle recipes are the `RECIPE_WandSkin` category (`RONE_WandRecipes`, 37 `Recipe_Wand*`).
const STOCK_FALLBACKS: &[(&str, &str)] = &[("GerboldOllivander", "RECIPE_WandSkin")];

/// FNV-1a: a stable hash (the same pick on every run and build).
fn fnv(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain(std::iter::once(0)) {
            h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// The items of HL virtual container `vc` (`VirtualContainerContents`), existing ones only; a
/// `GearCategory` pool is cut to a stable [`VENDOR_GEAR_POOL_PICK`] for shop `vendor`.
fn virtual_items(conn: &Connection, vc: &str, vendor: &str) -> Vec<String> {
    let Ok(subtype) = conn.query_row("SELECT SubtypeID FROM VirtualContainerList WHERE VContainerID = ?1", [vc], |r| r.get::<_, Option<String>>(0)) else { return vec![] };
    let mut items: Vec<String> = conn
        .prepare("SELECT ItemID FROM VirtualContainerContents WHERE VContainerID = ?1")
        .and_then(|mut s| s.query_map([vc], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| canonical_item(conn, &i))
        .collect();
    if subtype.as_deref() == Some("GearCategory") {
        pick_stable(&mut items, vendor, vc, VENDOR_GEAR_POOL_PICK.get() as usize);
    }
    items
}

/// Keeps the `n` items with the lowest stable hash for (`vendor`, `pool`), in their original order.
fn pick_stable(items: &mut Vec<String>, vendor: &str, pool: &str, n: usize) {
    if items.len() <= n {
        return;
    }
    let mut keyed: Vec<(u64, usize)> = items.iter().enumerate().map(|(i, id)| (fnv(&[vendor, pool, id]), i)).collect();
    keyed.sort_unstable();
    let mut keep: Vec<usize> = keyed.into_iter().take(n).map(|k| k.1).collect();
    keep.sort_unstable();
    let picked: Vec<String> = keep.into_iter().map(|i| items[i].clone()).collect();
    *items = picked;
}

/// `id`'s `ItemDefinition.ItemID` as HL spells it (the column is `COLLATE NOCASE`): rc82, HL's Big Bridge vendor
/// stocks `Mandrake_ByProduct`, which sold a stack that never counted as `Mandrake_Byproduct` (orders, projects,
/// assignments, stacking). `OPENHL_STOCK_CANONICAL_IDS=0`: the stock row's own spelling (rc81).
fn canonical_item(conn: &Connection, id: &str) -> Option<String> {
    let row: String = conn.query_row("SELECT ItemID FROM ItemDefinition WHERE ItemID = ?1", [id], |r| r.get(0)).ok()?;
    Some(if shared::social::env_on("OPENHL_STOCK_CANONICAL_IDS") { row } else { id.to_owned() })
}

fn category_exists(conn: &Connection, id: &str) -> bool {
    conn.query_row("SELECT 1 FROM LootCategories WHERE CategoryID = ?1", [id], |_| Ok(())).is_ok()
}

/// `AlbieWeekes` -> "Albie Weekes" (HL's own display names live in a `.locres` string table
/// this DB doesn't carry — a plain camel-case split stands in).
fn display_name(id: &str) -> String {
    let mut out = String::new();
    for (i, c) in id.chars().enumerate() {
        if i > 0 && c.is_uppercase() && id.chars().nth(i - 1).is_some_and(|p| !p.is_uppercase()) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// Per-player state
// ---------------------------------------------------------------------------

/// On a player entity: carried gear/consumables/materials + money. Server-only — never
/// replicated (see the module doc); the owner's copy travels as [`InventorySync`] messages.
#[derive(Component, Default)]
pub struct Inventory {
    pub money: Money,
    pub items: Vec<ItemStack>,
    pub equipped: [Option<String>; 6],
    /// Economy Stage F: gear instances (Loom-upgraded or bound pieces), carried and worn. Never
    /// stacks: nothing stack-based (trade, Owl Post, Exchange, bank, shops) can move them.
    pub gear: Vec<GearInst>,
    /// Economy Stage A: why `money` changed since the last audit baseline (`crate::economy::ledger`).
    pub(crate) ledger: crate::economy::ledger::Ledger,
}

/// M07: trade/use requests handled per link per frame (a flood's rest is dropped).
const MAX_TRADES_PER_FRAME: usize = 8;

impl Inventory {
    pub(crate) fn add(&mut self, id: &str, qty: u32) {
        if qty == 0 {
            return;
        }
        match self.items.iter_mut().find(|s| s.id == id) {
            Some(s) => s.qty = s.qty.saturating_add(qty),
            None => self.items.push(ItemStack { id: id.to_owned(), qty }),
        }
    }

    /// Removes up to `qty`; returns how many were actually removed.
    pub(crate) fn take(&mut self, id: &str, qty: u32) -> u32 {
        let Some(s) = self.items.iter_mut().find(|s| s.id == id) else { return 0 };
        let n = s.qty.min(qty);
        s.qty -= n;
        self.items.retain(|s| s.qty > 0);
        n
    }

    pub(crate) fn qty(&self, id: &str) -> u32 {
        self.items.iter().find(|s| s.id == id).map_or(0, |s| s.qty)
    }

    pub(crate) fn sync(&self) -> InventorySync {
        InventorySync { money: self.money, items: self.items.clone(), equipped: self.equipped.clone(), gear: self.gear.clone() }
    }
}

/// Cooldown bookkeeping for [`UseItem`] (a flat cooldown doesn't need [`shared::combat::ticks`]
/// precision: this is a slow, player-driven action, not a tick-critical combat one).
#[derive(Component, Default)]
pub struct ItemCooldowns(HashMap<String, f32>);


/// G28: HL's currency item in its loot tables (`ItemDefinition` `Knuts`, `ItemType` SPECIAL):
/// a chest roll of it is gold for the purse.
pub const LOOT_MONEY_ITEM: &str = "Knuts";

/// rc147 (`scratch\notes\rc147-econ-protocol.md`): HL's loot roll (`hlassets::gamedb::roll_loot`) with every entry
/// named by its `ItemDefinition` id ([`hl_item_id`]). `OPENHL_LOOT_HL_ITEM_IDS=0`: the roll as it comes (rc146).
pub(crate) fn roll_loot(conn: &rusqlite::Connection, category: Option<&str>, seed: &str) -> Vec<String> {
    roll_loot_with(conn, category, seed, shared::social::env_on("OPENHL_LOOT_DROP_GEAR_PLACEHOLDERS"))
}

/// [`roll_loot`], placeholders left in when `drop_placeholder` is false (rc150: real chest categories swap them for a
/// real piece of their slot, `collectibles::real_chest_roll`).
pub(crate) fn roll_loot_with(conn: &rusqlite::Connection, category: Option<&str>, seed: &str, drop_placeholder: bool) -> Vec<String> {
    let items = hlassets::gamedb::roll_loot(conn, category, seed);
    let drop_unknown = shared::social::env_on("OPENHL_LOOT_DROP_UNKNOWN");
    let keep = |id: &str| (!drop_unknown || hl_defines(conn, id)) && !(drop_placeholder && hl_gear_placeholder(conn, id));
    if !shared::social::env_on("OPENHL_LOOT_HL_ITEM_IDS") {
        return items.into_iter().filter(|s| s.rsplit_once(" x").is_none_or(|(id, _)| keep(id))).collect();
    }
    items
        .into_iter()
        .filter_map(|s| match s.rsplit_once(" x") {
            Some((id, n)) => {
                let id = hl_item_id(conn, id);
                keep(&id).then(|| format!("{id} x{n}"))
            }
            None => Some(s),
        })
        .collect()
}

/// rc149: HL's gear slot placeholders (`Back_Generic_01`, `Head_Generic_01`, `Neck_Generic_01`, ... in the
/// `GRP_Clothing_*` loot groups): `GearStated` items with no `GearItems` row, so no slot piece and no look. HL's
/// loot draws a real piece of that slot in their place; they are nothing to wear, so [`roll_loot`] leaves them out.
/// `OPENHL_LOOT_DROP_GEAR_PLACEHOLDERS=0`: they land in the bag as before (rc148).
pub(crate) fn hl_gear_placeholder(conn: &rusqlite::Connection, id: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM ItemDefinition d WHERE d.ItemID = ?1 COLLATE BINARY AND d.ItemType = 'GearStated' AND NOT EXISTS (SELECT 1 FROM GearItems g WHERE g.GearID = d.ItemID)",
        [id],
        |_| Ok(()),
    )
    .is_ok()
}

/// rc147: HL defines `id` (an `ItemDefinition` row, spelt as HL spells it). A rolled id HL doesn't define
/// (`Back_Aesthetic_01_Common` in `HOGS_Residential`) is no item: [`roll_loot`] leaves it out, said once per id at
/// debug level. `OPENHL_LOOT_DROP_UNKNOWN=0`: it lands in the bag as before (rc146).
pub(crate) fn hl_defines(conn: &rusqlite::Connection, id: &str) -> bool {
    static SAID: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    if conn.query_row("SELECT 1 FROM ItemDefinition WHERE ItemID = ?1 COLLATE BINARY", [id], |_| Ok(())).is_ok() {
        return true;
    }
    if SAID.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(id.to_owned()) {
        debug!("inventory: loot roll named {id}, which HL doesn't define: left out");
    }
    false
}

/// rc147: the `ItemDefinition` item a loot entry means. The roll names an `ITEM_<name>` container `<name>`, but HL's
/// container holds the item under its own id (`ITEM_Invisibility` -> `InvisibilityPotion`, `ITEM_EdurusPotion` ->
/// `Edurus`, `ITEM_Mandrake` -> `Mandrake_Byproduct`), and a few rows spell an id in another case
/// (`Venomoustentacula_Seed`). Such a stack matched no recipe, shop, order or project. HL's loot coin and ids HL
/// doesn't define stay as they are. (rc82's `canonical_item` did the same for shop stock.)
pub(crate) fn hl_item_id(conn: &rusqlite::Connection, id: &str) -> String {
    let exact = |i: &str| conn.query_row("SELECT 1 FROM ItemDefinition WHERE ItemID = ?1 COLLATE BINARY", [i], |_| Ok(())).is_ok();
    let any_case = |i: &str| conn.query_row("SELECT ItemID FROM ItemDefinition WHERE ItemID = ?1 COLLATE NOCASE", [i], |r| r.get::<_, String>(0)).ok();
    if id == LOOT_MONEY_ITEM || exact(id) {
        return id.to_owned();
    }
    let inner: Vec<String> = conn
        .prepare("SELECT DISTINCT ItemID FROM VirtualContainerContents WHERE VContainerID = ?1 AND ItemID IS NOT NULL AND ItemID NOT IN ('', 'None')")
        .and_then(|mut s| s.query_map([format!("ITEM_{id}")], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default();
    if let [one] = inner.as_slice()
        && let Some(item) = any_case(one)
        && item != LOOT_MONEY_ITEM
    {
        return item;
    }
    any_case(id).filter(|i| i != LOOT_MONEY_ITEM).unwrap_or_else(|| id.to_owned())
}


fn on_player_spawned(add: On<Add, ServerPlayer>, mut commands: Commands) {
    let inv = Inventory { money: STARTING_MONEY.get(), items: vec![ItemStack { id: FLOO_POWDER_ID.to_owned(), qty: STARTING_FLOO_POWDER.get() }], ..default() };
    commands.entity(add.entity).insert((inv, GearPower::default(), ItemCooldowns::default()));
}

/// [`SHOP_GEAR_MUL`] parsed: five factors (Basic..Legendary); a short or bad list keeps 1 for the rest.
pub(crate) fn shop_gear_mul(s: &str) -> [f32; 5] {
    let mut out = [1.0; 5];
    for (o, v) in out.iter_mut().zip(s.split(',')) {
        if let Ok(x) = v.trim().parse::<f32>() {
            *o = x.max(0.0);
        }
    }
    out
}

/// rc81: why a sale of `item` found nothing in the bag. A bound piece (the starter robes, Epic and
/// Legendary gear once worn) sits in the bag as an instance the shops never buy: the rc81 walk's
/// "not carried" for the robe in plain view read like a lost item. `OPENHL_SELL_BOUND_TEXT=0`: always
/// "not carried", as before.
pub(crate) fn not_carried_reason(inv: &Inventory, item: &str) -> &'static str {
    if shared::social::env_on("OPENHL_SELL_BOUND_TEXT") && inv.gear.iter().any(|g| g.id == item && g.bound) {
        "bound to you: shops don't buy it"
    } else {
        "not carried"
    }
}

/// rc76: dresses a brand-new character in [`STARTER_KIT`] (`OPENHL_STARTER_ROBES=0`: nothing):
/// each piece the catalog knows is worn as a bound instance in its slot. Returns the pieces worn.
pub(crate) fn starter_kit(cat: &GearCatalog, inv: &mut Inventory) -> Vec<String> {
    if !shared::social::env_on("OPENHL_STARTER_ROBES") {
        return vec![];
    }
    let mut worn = vec![];
    for id in STARTER_KIT.get().split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(slot) = cat.slot_of(id) else {
            warn!("inventory: starter kit piece {id} isn't in the gear catalog");
            continue;
        };
        if inv.equipped[slot as usize].is_some() {
            continue;
        }
        inv.gear.push(GearInst { iid: crate::economy::loom::new_iid(), id: id.to_owned(), bound: true, worn: true, ..Default::default() });
        inv.equipped[slot as usize] = Some(id.to_owned());
        worn.push(id.to_owned());
    }
    worn
}

/// Recomputes [`GearPower`] from every worn piece's roll (rc167: the id's roll, else its rarity's fixed one —
/// the variance stands in for HL's full
/// power-level/identification system), plus economy Stage F's Loom levels and trait on a worn
/// instance (`economy::loom::bonus`).
pub(crate) fn recompute_power(cat: &GearCatalog, inv: &Inventory, gp: &mut GearPower) {
    *gp = GearPower { attrs: gp.attrs, ..GearPower::default() };
    // rc167: each worn piece's roll (its id's, else its rarity's fixed one), Loom levels on top, capped.
    for slot in inv.equipped.iter().flatten() {
        gp.add(cat.roll_of(slot));
    }
    for g in inv.gear.iter().filter(|g| g.worn) {
        let (off, def) = crate::economy::loom::bonus(g, cat.rarity_of(&g.id));
        gp.offence_pct += off;
        gp.defence_pct += def;
    }
    gp.offence_pct = gp.offence_pct.min(crate::gear::DAMAGE_CAP.get());
    gp.defence_pct = gp.defence_pct.min(crate::gear::DEFENCE_CAP.get());
}

/// Economy Stage F: takes off whatever is worn in `slot` (an instance back to the carried
/// instances, a plain piece back to its stack). `true` if something was worn.
fn take_off(cat: &GearCatalog, inv: &mut Inventory, slot: GearSlot) -> bool {
    let Some(old) = inv.equipped[slot as usize].take() else { return false };
    match crate::economy::loom::worn_inst(inv, cat, slot) {
        Some(i) => inv.gear[i].worn = false,
        None => inv.add(&old, 1),
    }
    true
}

/// Wears one piece of a carried stack. Economy Stage F: what was worn comes off first (an instance
/// stays an instance), and Epic and Legendary gear binds on equip (progression.md §6.5;
/// `OPENHL_GEAR_BINDING=0`): it becomes a bound instance and can no longer be traded, posted,
/// listed, banked or sold.
pub(crate) fn equip_stack(cat: &GearCatalog, inv: &mut Inventory, gp: &mut GearPower, look: &mut Appearance, gear_id: &str) -> bool {
    let Some(slot) = cat.slot_of(gear_id) else { return false };
    let aid = cat.appearance_id(gear_id);
    if inv.qty(gear_id) == 0 || aid == 0 {
        return false;
    }
    inv.take(gear_id, 1);
    take_off(cat, inv, slot);
    if crate::economy::loom::binds_on_equip(cat.rarity_of(gear_id)) {
        inv.gear.push(GearInst { iid: crate::economy::loom::new_iid(), id: gear_id.to_owned(), bound: true, worn: true, ..Default::default() });
    }
    inv.equipped[slot as usize] = Some(gear_id.to_owned());
    look.set_gear(slot, aid);
    recompute_power(cat, inv, gp);
    true
}

/// Economy Stage F: wears gear instance `iid` (`EquipGear`). `false`: not carried, or unknown gear.
pub(crate) fn equip_instance(cat: &GearCatalog, inv: &mut Inventory, gp: &mut GearPower, look: &mut Appearance, iid: u64) -> bool {
    let Some(i) = inv.gear.iter().position(|g| g.iid == iid && !g.worn) else { return false };
    let id = inv.gear[i].id.clone();
    let (Some(slot), aid) = (cat.slot_of(&id), cat.appearance_id(&id)) else { return false };
    if aid == 0 {
        return false;
    }
    take_off(cat, inv, slot);
    // `take_off` may have pushed nothing before `i`: instances are only flagged, never reordered.
    inv.gear[i].worn = true;
    inv.equipped[slot as usize] = Some(id);
    look.set_gear(slot, aid);
    recompute_power(cat, inv, gp);
    true
}

/// M8 (`persist::apply_restore`): after a saved inventory is put back, re-derives what follows
/// from `equipped` — the worn gear's looks and the gear power.
pub(crate) fn reapply_equipped(cat: &GearCatalog, inv: &Inventory, gp: &mut GearPower, look: &mut Appearance) {
    for slot in GearSlot::ALL {
        if let Some(id) = &inv.equipped[slot as usize] {
            let aid = cat.appearance_id(id);
            if aid != 0 {
                look.set_gear(slot, aid);
            }
        }
    }
    recompute_power(cat, inv, gp);
}

// ---------------------------------------------------------------------------
// Message handlers
// ---------------------------------------------------------------------------

/// rc149: why `gear_id` can't be worn from the bag (`None`: it can). Every refused equip is answered with it
/// ([`UseResult`], the bag's short refusal); before, a refusal was silence.
pub(crate) fn equip_refusal(cat: &GearCatalog, inv: &Inventory, gear_id: &str) -> Option<&'static str> {
    if inv.qty(gear_id) == 0 {
        Some("not carried")
    } else if cat.slot_of(gear_id).is_none() || cat.appearance_id(gear_id) == 0 {
        Some("can't be worn")
    } else {
        None
    }
}

fn handle_equip(
    cat: Res<GearCatalog>,
    mut links: Query<(&mut MessageReceiver<EquipItem>, &ClientInfo, &mut MessageSender<InventorySync>, &mut MessageSender<UseResult>), With<ClientOf>>,
    mut players: Query<(&mut Inventory, &mut GearPower, &mut Appearance)>,
) {
    for (mut rx, info, mut tx, mut result) in &mut links {
        let Some(EquipItem(gear_id)) = rx.receive().last() else { continue };
        let Some(player) = info.player else { continue };
        let Ok((mut inv, mut gp, mut app)) = players.get_mut(player) else { continue };
        if equip_stack(&cat, &mut inv, &mut gp, &mut app, &gear_id) {
            info!("inventory: {} wears {gear_id} ({}): gear offence +{:.1} %, defence +{:.1} %", info.name.as_deref().unwrap_or("?"), cat.rarity_of(&gear_id).name(), gp.offence_pct, gp.defence_pct);
            tx.send::<ReliableChannel>(inv.sync());
        } else {
            let why = equip_refusal(&cat, &inv, &gear_id).unwrap_or("can't be worn");
            info!("inventory: {}'s equip of {gear_id} refused ({why})", info.name.as_deref().unwrap_or("?"));
            result.send::<ReliableChannel>(UseResult { item_id: gear_id, ok: false, reason: why.to_owned() });
        }
    }
}

fn handle_unequip(
    mut links: Query<(&mut MessageReceiver<UnequipSlot>, &ClientInfo, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<(&mut Inventory, &mut GearPower, &mut Appearance)>,
    cat: Res<GearCatalog>,
) {
    for (mut rx, info, mut tx) in &mut links {
        let Some(UnequipSlot(slot)) = rx.receive().last() else { continue };
        let Some(player) = info.player else { continue };
        let Ok((mut inv, mut gp, mut app)) = players.get_mut(player) else { continue };
        let Some(slot) = GearSlot::ALL.get(slot as usize).copied() else { continue };
        if take_off(&cat, &mut inv, slot) {
            app.set_gear(slot, 0);
            recompute_power(&cat, &inv, &mut gp);
            tx.send::<ReliableChannel>(inv.sync());
        }
    }
}

fn handle_vendor_list(vendors: Res<VendorCatalogRes>, mut links: Query<(&mut MessageReceiver<VendorListRequest>, &mut MessageSender<VendorList>), With<ClientOf>>) {
    for (mut rx, mut tx) in &mut links {
        if rx.receive().last().is_some() {
            tx.send::<ReliableChannel>(VendorList(vendors.list()));
        }
    }
}

fn handle_vendor_open(
    mut commands: Commands,
    vendors: Res<VendorCatalogRes>,
    npcs: Query<(&shared::net::Npc, &Position)>,
    players: Query<(&Position, Option<&shared::net::PlayerWorld>, Option<&Inventory>), With<Character>>,
    mut links: Query<(&mut MessageReceiver<VendorOpen>, &ClientInfo, &mut MessageSender<VendorCatalog>), With<ClientOf>>,
    barred: Option<Res<crate::school::hogsmeade::HogsmeadeBarred>>,
    ids: Query<&shared::combat::PlayerId>,
    mut plugins: Option<ResMut<crate::plugins::PluginHost>>,
    stock: Option<Res<crate::economy::stock::ShopStock>>,
    pop: Option<Res<crate::population::Population>>,
    (items, offices): (Option<Res<ItemCatalog>>, Option<Res<crate::owlpost::PostOffices>>),
) {
    for (mut rx, info, mut tx) in &mut links {
        let Some(VendorOpen(id)) = rx.receive().last() else { continue };
        // Economy Stage G: a player's Market Day stall (`stall:<name>`) answers for itself (`crate::worldloop::stalls`).
        if let Some(p) = info.player
            && crate::worldloop::stalls::claim_open(p, &id)
        {
            continue;
        }
        // Contraband pass: the night smuggler answers for himself (`crate::contraband`).
        if let Some(p) = info.player
            && crate::contraband::claim_open(p, &id)
        {
            continue;
        }
        // G23: a refused open also ends any selling session (`VendorSession`).
        let end_session = |commands: &mut Commands| {
            if let Some(p) = info.player {
                commands.entity(p).try_remove::<VendorSession>();
            }
        };
        // School life: no Hogsmeade permission, no service in the village (`school::hogsmeade`).
        if let Some(why) = info.player.and_then(|p| barred.as_deref()?.refusal(p)) {
            end_session(&mut commands);
            tx.send::<ReliableChannel>(VendorCatalog { vendor_id: id, lines: vec![], ok: false, reason: why });
            continue;
        }
        let me = info.player.and_then(|p| players.get(p).ok());
        let at = me.filter(|(_, w, _)| trade_world_ok(*w)).map(|(p, ..)| p.0);
        // rc168-gather: at an owl office a shop buys gathered goods by owl (`owlpost.shop_sales`); `OWL_SHOP_ID` (the Owl
        // Post page's S) asks for the shop that stocks the most valuable goods carried.
        let by_owl = me.is_some_and(|(p, w, _)| crate::owlpost::shop_sale_here(offices.as_deref(), crate::wardrobe::overland_feet(Some(p), w)));
        let id = if id == OWL_SHOP_ID {
            match me.and_then(|m| m.2).filter(|_| by_owl).zip(items.as_deref()).and_then(|(inv, items)| owl_shop(&vendors, items, stock.as_deref(), inv, |_| true)) {
                Some((v, _)) => v,
                None => {
                    end_session(&mut commands);
                    let reason = if by_owl { "no shop buys what you carry" } else { "sell by owl at the Owlery" };
                    tx.send::<ReliableChannel>(VendorCatalog { vendor_id: id, lines: vec![], ok: false, reason: reason.into() });
                    continue;
                }
            }
        } else {
            id
        };
        let near = near_vendor(&id, at, &npcs, pop.as_deref());
        let owl = !near && by_owl && vendors.find(&id).is_some();
        if !near && !owl {
            end_session(&mut commands);
            let reason = reach_refusal(&id, pop.as_deref());
            tx.send::<ReliableChannel>(VendorCatalog { vendor_id: id, lines: vec![], ok: false, reason });
            continue;
        }
        // Plugins: `vendor-open` (cancellable).
        if let Some(pid) = info.player.and_then(|p| ids.get(p).ok())
            && let Err(why) = crate::plugins::gate(plugins.as_deref_mut(), pev::Event::VendorOpen(pev::VendorOpen { player: pid.0, vendor: id.clone() }))
        {
            end_session(&mut commands);
            tx.send::<ReliableChannel>(VendorCatalog { vendor_id: id, lines: vec![], ok: false, reason: why.unwrap_or_else(|| "closed".into()) });
            continue;
        }
        if let Some(p) = info.player {
            commands.entity(p).try_insert(VendorSession(id.clone()));
        }
        // Always reply, even for an id the catalog doesn't know (not in `VendorList`, a typo, or
        // a `VendorStocks` row that resolved to nothing to sell): silently doing nothing left the
        // client's vendor browser spinning forever with no feedback (found live, backlog item 8).
        let lines = vendors.find(&id).map(|v| live_lines(&id, &v.lines, stock.as_deref())).unwrap_or_default();
        // Lore-loop §3: the shop's line from its real state (`economy::shoptalk`).
        if let Some(p) = info.player
            && vendors.find(&id).is_some()
            && !owl
        {
            crate::economy::shoptalk::opened(p, &id);
        }
        tx.send::<ReliableChannel>(VendorCatalog { vendor_id: id, lines, ok: true, reason: String::new() });
    }
}

fn handle_buy(
    vendors: Res<VendorCatalogRes>,
    npcs: Query<(&shared::net::Npc, &Position)>,
    mut links: Query<(&mut MessageReceiver<BuyItem>, &ClientInfo, &mut MessageSender<TradeResult>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<(&mut Inventory, &Position, Option<&shared::net::PlayerWorld>, Option<&shared::combat::PlayerId>, Option<&mut Appearance>, Option<&crate::school::Student>, Option<&crate::persist::Persisted>)>,
    barred: Option<Res<crate::school::hogsmeade::HogsmeadeBarred>>,
    mut plugins: Option<ResMut<crate::plugins::PluginHost>>,
    quest_bus: Option<Res<crate::quests::feed::GameBus>>,
    wardrobe: Option<Res<crate::wardrobe::WardrobeSwitches>>,
    mut stock: Option<ResMut<crate::economy::stock::ShopStock>>,
    store: Option<Res<crate::store::Store>>,
    crafts: Option<Res<crate::gathering::CraftCatalog>>,
    pop: Option<Res<crate::population::Population>>,
    mut daily: Option<ResMut<crate::economy::EconomyDaily>>,
) {
    for (mut rx, info, mut trade, mut sync) in &mut links {
        // Every request this frame (a fast double-click or a script sends several; `.last()` dropped the rest).
        // M07: bounded per frame (the rest of a flood is dropped with the drain).
        for BuyItem { vendor_id, item_id, qty } in rx.receive().take(MAX_TRADES_PER_FRAME).collect::<Vec<_>>() {
            let Some(player) = info.player else { continue };
            // Shared store phase 6a: no money moves while the database is unreachable.
            if store.as_deref().is_some_and(|s| s.ledgers_closed()) {
                trade.send::<ReliableChannel>(TradeResult { ok: false, reason: crate::store::LEDGERS_CLOSED.into() });
                continue;
            }
            // Economy Stage G: a buy at a player's Market Day stall (`crate::worldloop::stalls`).
            if crate::worldloop::stalls::claim_buy(player, &vendor_id, &item_id, qty) {
                continue;
            }
            // Contraband pass: a buy from the night smuggler (`crate::contraband`).
            if crate::contraband::claim_buy(player, &vendor_id, &item_id, qty) {
                continue;
            }
            let Ok((mut inv, at, world, pid, look, student, persisted)) = players.get_mut(player) else { continue };
            let who = info.name.as_deref().unwrap_or("?");
            let deny = |trade: &mut MessageSender<TradeResult>, why: &str| {
                info!("inventory: {who}'s buy of {item_id} refused ({why})");
                crate::cheats::note_trade(who, why, &item_id);
                trade.send::<ReliableChannel>(TradeResult { ok: false, reason: why.into() })
            };
            if !near_vendor(&vendor_id, trade_world_ok(world).then_some(at.0), &npcs, pop.as_deref()) {
                deny(&mut trade, &reach_refusal(&vendor_id, pop.as_deref()));
                continue;
            }
            // School life: no Hogsmeade permission, no service in the village.
            if let Some(why) = barred.as_deref().and_then(|b| b.refusal(player)) {
                deny(&mut trade, &why);
                continue;
            }
            let Some(v) = vendors.find(&vendor_id) else {
                deny(&mut trade, "unknown vendor");
                continue;
            };
            let Some(line) = v.lines.iter().find(|l| l.item_id == item_id) else {
                deny(&mut trade, "not in stock");
                continue;
            };
            // rc107 (`shops.recipe_year_gate`, off by default): no recipe card ahead of the class that teaches it.
            if let Some(why) = recipe_year_refusal(crafts.as_deref(), &item_id, student.map(|s| s.year), shop_tuning::RECIPE_YEAR_GATE.get()) {
                deny(&mut trade, &why);
                continue;
            }
            // M07: one purchase is at most a stack's worth.
            if qty > MAX_BUY_QTY.get() {
                deny(&mut trade, "too many");
                continue;
            }
            let (mut qty, mut unit) = (qty.max(1), line.price);
            // Economy Stage E: a living line has finite stock, and each unit costs what the shelf asks.
            let living = stock.as_deref().and_then(|s| s.line(&vendor_id, &item_id)).cloned();
            if let Some(l) = &living {
                if qty > l.on_shelf() {
                    deny(&mut trade, if l.on_shelf() == 0 { "sold out" } else { "not that many in stock" });
                    continue;
                }
                unit = l.price();
            }
            // Plugins: `vendor-buy` (cancellable; qty and unit price modifiable).
            if let Some(pid) = pid {
                let t = pev::VendorTrade { player: pid.0, vendor: vendor_id.clone(), item: item_id.clone(), qty, unit_price: unit };
                match crate::plugins::gate(plugins.as_deref_mut(), pev::Event::VendorBuy(t)) {
                    Ok(pev::Event::VendorBuy(t)) => (qty, unit) = (t.qty, t.unit_price),
                    Ok(_) => {}
                    Err(why) => {
                        deny(&mut trade, why.as_deref().unwrap_or("refused"));
                        continue;
                    }
                }
                if qty == 0 {
                    deny(&mut trade, "refused");
                    continue;
                }
            }
            let cost = match &living {
                // Unit by unit along the curve, unless a plugin set its own price.
                Some(l) if unit == l.price() => match l.cost(qty) {
                    Some(c) => c,
                    None => {
                        deny(&mut trade, "not that many in stock");
                        continue;
                    }
                },
                _ => unit.saturating_mul(qty),
            };
            // Beast-loop pass: Penny's Creature Feed is a fallback, `vivarium.npc_feed_daily` an account a day.
            let feed = (item_id == crate::vivarium::NPC_FEED).then(|| crate::economy::account_key(persisted, pid.map_or(0, |p| p.0)));
            if let Some(account) = feed {
                let bought = daily.as_deref_mut().map_or(0, |d| d.tally(account, crate::vivarium::FEED_TALLY));
                if let Some(why) = crate::vivarium::feed_refusal(qty, bought, crate::vivarium::NPC_FEED_DAILY.get()) {
                    deny(&mut trade, &why);
                    continue;
                }
            }
            // Economy Stage A: Floo Powder is its own sink in the ledger.
            let reason = if item_id == FLOO_POWDER_ID { crate::economy::Reason::Floo } else { crate::economy::Reason::Buy };
            if !crate::economy::debit(&mut inv, cost, reason) {
                deny(&mut trade, "not enough money");
                continue;
            }
            inv.add(&item_id, qty);
            if living.is_some()
                && let Some(s) = stock.as_deref_mut()
            {
                s.take(&vendor_id, &item_id, qty);
            }
            if let (Some(account), Some(d)) = (feed, daily.as_deref_mut()) {
                d.add_tally(store.as_deref(), account, crate::vivarium::FEED_TALLY, qty);
            }
            // Stream G: a broom bought is equipped, an upgrade applied, a handle fitted (`wardrobe::on_bought`).
            if let (Some(sw), Some(mut look)) = (wardrobe.as_deref(), look) {
                let mut next = look.clone();
                if crate::wardrobe::on_bought(&item_id, &mut next, *sw) {
                    info!("inventory: {who} put on the {item_id} just bought");
                    *look = next;
                }
            }
            // Quests hook (docs/design/rp-loop.md): a purchase from a shopkeeper (the shops are Hogsmeade's).
            crate::quests::emit(quest_bus.as_deref(), player, crate::quests::model::Ev::Buy { item: item_id.clone(), area: crate::quests::model::Area::Hogsmeade });
            trade.send::<ReliableChannel>(TradeResult { ok: true, reason: String::new() });
            sync.send::<ReliableChannel>(inv.sync());
        }
    }
}

/// G23 (upgrade checklist): selling requires the same physical presence as buying — an open
/// [`VendorSession`] whose shopkeeper is still within [`VENDOR_INTERACT_M`] in the Overland
/// ([`sell_gate`]). Before this, `SellItem` paid out from anywhere, in any world.
fn handle_sell(
    items: Res<ItemCatalog>,
    npcs: Query<(&shared::net::Npc, &Position)>,
    mut links: Query<(&mut MessageReceiver<SellItem>, &ClientInfo, &mut MessageSender<TradeResult>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<(&mut Inventory, &Position, Option<&shared::net::PlayerWorld>, Option<&VendorSession>, Option<&shared::combat::PlayerId>, Option<&crate::persist::Persisted>)>,
    barred: Option<Res<crate::school::hogsmeade::HogsmeadeBarred>>,
    mut plugins: Option<ResMut<crate::plugins::PluginHost>>,
    (vendors, mut daily, switches, store): (Res<VendorCatalogRes>, Option<ResMut<crate::economy::EconomyDaily>>, Option<Res<crate::economy::Switches>>, Option<Res<crate::store::Store>>),
    mut stock: Option<ResMut<crate::economy::stock::ShopStock>>,
    pop: Option<Res<crate::population::Population>>,
    offices: Option<Res<crate::owlpost::PostOffices>>,
) {
    let sw = crate::economy::Switches::of(switches.as_deref());
    for (mut rx, info, mut trade, mut sync) in &mut links {
        // Every request this frame (a fast double-click or a script sends several; `.last()` dropped the rest).
        for SellItem { item_id, qty } in rx.receive().take(MAX_TRADES_PER_FRAME).collect::<Vec<_>>() {
            let Some(player) = info.player else { continue };
            // Shared store phase 6a: no money moves while the database is unreachable.
            if store.as_deref().is_some_and(|s| s.ledgers_closed()) {
                trade.send::<ReliableChannel>(TradeResult { ok: false, reason: crate::store::LEDGERS_CLOSED.into() });
                continue;
            }
            // Contraband pass: a sale to the night smuggler (his vendor session) is his (`crate::contraband`).
            if let Ok((_, _, _, Some(s), _, _)) = players.get(player)
                && crate::contraband::claim_sell(player, &s.0, &item_id, qty)
            {
                continue;
            }
            // School life: no Hogsmeade permission, no service in the village.
            if let Some(why) = barred.as_deref().and_then(|b| b.refusal(player)) {
                trade.send::<ReliableChannel>(TradeResult { ok: false, reason: why });
                continue;
            }
            let Ok((mut inv, at, world, session, pid, persisted)) = players.get_mut(player) else { continue };
            let who = info.name.as_deref().unwrap_or("?");
            let deny = |trade: &mut MessageSender<TradeResult>, why: &str| {
                info!("inventory: {who}'s sale of {item_id} refused ({why})");
                trade.send::<ReliableChannel>(TradeResult { ok: false, reason: why.into() })
            };
            // rc168-gather: out of the keeper's reach, at an owl office, the sale goes by owl (`owlpost.shop_sales`).
            let by_owl = crate::owlpost::shop_sale_here(offices.as_deref(), crate::wardrobe::overland_feet(Some(at), world));
            let gate = owl_gate(sell_gate(session, world, at.0, npcs.iter().map(|(n, p)| (n, p.0)), vendor_dev_override(), pop.as_deref()), session, by_owl);
            let vendor = match gate {
                Ok((v, owl)) => {
                    // Gear is fitted at the counter: by owl only gathered goods (living lines) sell.
                    if owl && !items.is_living(&item_id) {
                        deny(&mut trade, "only ingredients and potions sell by owl");
                        continue;
                    }
                    v
                }
                Err(why) => {
                    let why = match session {
                        Some(VendorSession(v)) if why == "too far away" => reach_refusal(v, pop.as_deref()),
                        _ => why.into(),
                    };
                    deny(&mut trade, &why);
                    continue;
                }
            };
            let mut qty = qty.max(1);
            // Economy Stage E (7.1): goods with living lines sell only to a shop that stocks them, at a
            // share of its current price, while its shelves have room.
            // rc101: an Exceptional potion sells as its HL potion (same line, same pay, back on the shelf as that potion).
            let line_id = shared::inventory::base_item(&item_id).to_owned();
            let living = stock.as_deref().filter(|_| items.is_living(&item_id)).map(|s| s.line(&vendor, &line_id).cloned());
            let mut live_total = None;
            let mut price = match &living {
                Some(None) => {
                    deny(&mut trade, "this shop does not buy that");
                    continue;
                }
                Some(Some(l)) => {
                    qty = qty.min(l.room()).min(inv.qty(&item_id).max(1));
                    if qty == 0 {
                        deny(&mut trade, "the shelves are full");
                        continue;
                    }
                    let total = l.payout(qty);
                    live_total = Some(total);
                    (total / qty).max(1)
                }
                None => {
                    let Some(p) = items.sell_price(&item_id) else {
                        deny(&mut trade, "can't be sold");
                        continue;
                    };
                    if let Some(why) = sale_refusal(&items, &vendors, &item_id, &vendor, sw) {
                        deny(&mut trade, why);
                        continue;
                    }
                    p
                }
            };
            let quoted = price;
            // Plugins: `vendor-sell` (cancellable; qty and unit price modifiable).
            if let Some(pid) = pid {
                let t = pev::VendorTrade { player: pid.0, vendor: vendor.clone(), item: item_id.clone(), qty, unit_price: price };
                match crate::plugins::gate(plugins.as_deref_mut(), pev::Event::VendorSell(t)) {
                    Ok(pev::Event::VendorSell(t)) => (qty, price) = (t.qty, t.unit_price),
                    Ok(_) => {}
                    Err(why) => {
                        deny(&mut trade, why.as_deref().unwrap_or("refused"));
                        continue;
                    }
                }
                if qty == 0 {
                    deny(&mut trade, "refused");
                    continue;
                }
            }
            let sold = inv.take(&item_id, qty);
            if sold == 0 {
                deny(&mut trade, not_carried_reason(&inv, &item_id));
                continue;
            }
            // Economy Stage A: the account's daily buy-back at full price, then a fraction.
            let account = crate::economy::account_key(persisted, pid.map_or(0, |p| p.0));
            // A living line pays unit by unit along the curve (unless a plugin set its own price).
            let (units, unit) = match live_total {
                Some(total) if price == quoted && sold == qty => (1, total),
                Some(_) => {
                    price = price.min(quoted);
                    (sold, price)
                }
                None => (sold, price),
            };
            // rc81: past the day's buy-back a cheap item would pay 0 g: refused, the goods stay in the bag.
            if crate::economy::sale_pays_nothing(units, unit, account, daily.as_deref_mut(), sw) {
                inv.add(&item_id, sold);
                let paid = daily.as_deref_mut().map_or(0, |d| d.buyback_used(account));
                deny(&mut trade, &crate::economy::buyback_spent_text(paid));
                continue;
            }
            let sale = crate::economy::pay_sale(&mut inv, units, unit, account, daily.as_deref_mut(), store.as_deref(), sw);
            if living.is_some()
                && let Some(s) = stock.as_deref_mut()
            {
                s.put(&vendor, &line_id, sold);
            }
            if sale.pay < unit.saturating_mul(units) {
                info!("inventory: {who} sold {sold} x {item_id} for {} g (past the day's {} g buy-back)", sale.pay, crate::economy::BUYBACK_DAILY.get());
            }
            trade.send::<ReliableChannel>(TradeResult { ok: true, reason: String::new() });
            sync.send::<ReliableChannel>(inv.sync());
        }
    }
}

/// Economy Stage E (docs/design/economy.md §7.1): a shop's lines as the counter shows them now (living
/// lines: the current price and the units on the shelf; the rest unchanged).
fn live_lines(vendor: &str, lines: &[VendorLine], stock: Option<&crate::economy::stock::ShopStock>) -> Vec<VendorLine> {
    lines
        .iter()
        .map(|l| match stock.and_then(|s| s.line(vendor, &l.item_id)) {
            Some(live) => VendorLine { item_id: l.item_id.clone(), price: live.price(), stock: live.on_shelf() },
            None => l.clone(),
        })
        .collect()
}

/// Economy Stage E: every living shop line (vendor, item, scaled HL price).
pub(crate) fn living_lines(vendors: &VendorCatalogRes, items: &ItemCatalog) -> Vec<(String, String, u32)> {
    vendors.0.iter().flat_map(|v| v.lines.iter().filter(|l| items.is_living(&l.item_id)).map(|l| (v.id.clone(), l.item_id.clone(), l.price))).collect()
}

/// Economy Stage A (docs/design/economy.md §1.3): why `vendor` won't buy `item` (gear sells only
/// to a shop that stocks gear; `OPENHL_ECON_BUYBACK_CAP=0`: any shopkeeper buys it).
pub(crate) fn sale_refusal(items: &ItemCatalog, vendors: &VendorCatalogRes, item: &str, vendor: &str, sw: crate::economy::Switches) -> Option<&'static str> {
    (sw.buyback_cap && items.is_gear(item) && !vendors.buys_gear(vendor)).then_some("this shop doesn't buy clothing")
}

/// Potions + usable plants (Wiggenweld-equivalent heal, Edurus/Maxima-equivalent buffs, the
/// Invisibility potion, Mandrake) — [`shared::inventory::CONSUMABLES`], applied directly to
/// `Vitals`/`CombatState` the same way a spell would.
fn handle_use(
    timeline: Res<lightyear::prelude::LocalTimeline>,
    mut links: Query<(&mut MessageReceiver<UseItem>, &ClientInfo, &mut MessageSender<UseResult>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    // Potions, gathering & beasts (docs/design/potions-gathering.md): the timed effects
    // (Focus, Thunderbrew, Felix, thrown plants) and the drink animation cue live in `gathering`.
    mut used: MessageWriter<PotionUsed>,
    mut params: ParamSet<(
        Query<(&mut Inventory, &mut Vitals, &mut CombatState, &mut ItemCooldowns, &Position, Option<&crate::combat::MaxHealth>, Option<&mut Appearance>, Option<&shared::combat::PlayerId>)>,
        Query<(Entity, &Position, &CombatState, Has<crate::ServerPlayer>, Option<&shared::net::PlayerWorld>, &shared::combat::PlayerId), (With<Character>, With<Vitals>)>,
    )>,
    mut hits: ResMut<crate::combat::WorldHits>,
    duels: Option<Res<crate::groups::duels::Duels>>,
) {
    let now = timeline.tick().0 as f32 / shared::movement::TICK_HZ as f32;
    let tick = timeline.tick().0;
    for (mut rx, info, mut result, mut sync) in &mut links {
        // Every request this frame (a fast double-click or a script sends several; `.last()` dropped the rest).
        for UseItem(item_id) in rx.receive().take(MAX_TRADES_PER_FRAME).collect::<Vec<_>>() {
            let Some(player) = info.player else { continue };
            let reply = |result: &mut MessageSender<UseResult>, ok: bool, why: &str| {
                result.send::<ReliableChannel>(UseResult { item_id: item_id.clone(), ok, reason: why.into() });
            };
            if item_id == FLOO_POWDER_ID {
                reply(&mut result, false, "used automatically when you Floo travel");
                continue;
            }
            // Stream G: brooms, broom upgrades and wand-handle recipes are "used" by putting them on
            // (`wardrobe::use_item`): the look replicates and persists like any re-dress.
            {
                let mut players = params.p0();
                if let Ok((inv, _, _, _, _, _, Some(mut look), _)) = players.get_mut(player) {
                    let mut next = look.clone();
                    if let Some(r) = crate::wardrobe::use_item(&item_id, &inv, &mut next) {
                        match r {
                            Ok(what) => {
                                info!("inventory: {} used {item_id} ({what})", info.name.as_deref().unwrap_or("?"));
                                if *look != next {
                                    *look = next;
                                }
                                reply(&mut result, true, "");
                            }
                            Err(why) => reply(&mut result, false, why),
                        }
                        continue;
                    }
                }
            }
            let Some(def) = consumable(&item_id) else {
                reply(&mut result, false, "not usable");
                continue;
            };
            // All the player's own state (inventory, cooldown, the direct effects) first, in its
            // own scope so the borrow of `params` ends before `ThrowStun`'s AoE pass (below) needs
            // the other query — Bevy's `ParamSet` only lets one of the two be borrowed at a time.
            let mut throw: Option<(Vec3, f32, f32, f32)> = None;
            {
                let mut players = params.p0();
                let Ok((mut inv, mut vit, mut st, mut cd, pos, max_health, _, pid)) = players.get_mut(player) else { continue };
                if inv.qty(&item_id) == 0 {
                    reply(&mut result, false, "not carried");
                    continue;
                }
                // M07: a knocked-out body can't drink its way back up.
                if st.knocked_out(tick) {
                    info!("inventory: {}'s {item_id} refused (knocked out)", info.name.as_deref().unwrap_or("?"));
                    reply(&mut result, false, "knocked out");
                    continue;
                }
                // rc101 (progression.md §7.1): Exceptional potions are banned in rated PvP.
                if let (Some(d), Some(pid)) = (duels.as_deref(), pid)
                    && let Some(why) = crate::groups::duels::potion_refusal(d, pid.0, &item_id)
                {
                    info!("inventory: {}'s {item_id} refused (rated duel)", info.name.as_deref().unwrap_or("?"));
                    reply(&mut result, false, why);
                    continue;
                }
                // rc101: an Exceptional potion and its HL potion share one cooldown.
                let cd_key = shared::inventory::cooldown_key(&item_id);
                if cd.0.get(cd_key).is_some_and(|&t| now < t) {
                    reply(&mut result, false, "cooldown");
                    continue;
                }
                inv.take(&item_id, 1);
                cd.0.insert(cd_key.to_owned(), now + def.cooldown);
                match def.effect {
                    ConsumeEffect::ThrowStun { radius, secs, damage } => throw = Some((pos.0, radius, secs, damage)),
                    e => drink(e, &mut vit, &mut st, crate::combat::max_hp(max_health), tick),
                }
                info!("inventory: {} used ({:?})", item_id, def.effect);
                used.write(PotionUsed { player, item: item_id.clone(), effect: def.effect, at: pos.0 });
                reply(&mut result, true, "");
                sync.send::<ReliableChannel>(inv.sync());
            }
            if let Some((from, radius, secs, damage)) = throw {
                let others = params.p1();
                // Only bodies in the thrower's world (a dungeon's frame overlaps the castle's).
                let me = others.get(player).ok();
                let world = me.and_then(|o| o.4.cloned()).unwrap_or_default();
                let thrower = me.map(|o| crate::combat::HitParty { entity: player, id: o.5.0, is_player: true, pos: o.1.0 });
                // Gameplay v7: proposed through the hit gate (`pvp=deny`, `entity.damage`) as an
                // `Explosion`; applied by `combat::apply_hits` (stun, damage, and a player at 0 hp is
                // knocked out like any other PvP KO).
                for (e, opos, ost, is_player, ow, oid) in &others {
                    if e == player || opos.0.distance(from) > radius || ost.invulnerable(tick) || ost.knocked_out(tick) || ow.cloned().unwrap_or_default() != world {
                        continue;
                    }
                    let victim = crate::combat::HitParty { entity: e, id: oid.0, is_player, pos: opos.0 };
                    hits.push(victim, thrower, crate::combat::HitCause::Explosion, damage, Some(shared::combat::Effect::Stun { secs }), format!("{}'s {item_id}", info.name.as_deref().unwrap_or("?")), false, true, false);
                }
            }
        }
    }
}

/// A drink's own effect on the drinker at `tick` (an Exceptional potion's numbers are already 25 % more).
fn drink(effect: ConsumeEffect, vit: &mut Vitals, st: &mut CombatState, max_hp: f32, tick: u32) {
    match effect {
        // G30: up to the drinker's level-dependent maximum.
        ConsumeEffect::Heal(amount) => vit.hp = (vit.hp + amount).min(max_hp),
        ConsumeEffect::BuffDefence { secs } => st.buff_defence_until = tick + shared::combat::ticks(secs),
        ConsumeEffect::BuffOffence { secs } => st.buff_offence_until = tick + shared::combat::ticks(secs),
        ConsumeEffect::Stealth { secs } => st.stealth_until = tick + shared::combat::ticks(secs),
        // Thrown by `handle_use`; the timed ones are applied by `gathering::apply_potions` from `PotionUsed`.
        ConsumeEffect::ThrowStun { .. } | ConsumeEffect::Focus { .. } | ConsumeEffect::Thunderbrew { .. } | ConsumeEffect::Felix { .. } | ConsumeEffect::PlantTurret { .. } => {}
        // Unreachable: `handle_use` refuses Floo Powder first.
        ConsumeEffect::FlooPowder => {}
    }
}

/// A consumable was used (docs/design/potions-gathering.md): `gathering` applies the timed
/// effects and bumps the player's replicated drink cue.
#[derive(Message, Clone, Debug)]
pub struct PotionUsed {
    pub player: Entity,
    pub item: String,
    pub effect: ConsumeEffect,
    pub at: Vec3,
}

/// Roadmap item 7 consuming roadmap item 6's `enemies::LootDrops` hook (see the module doc):
/// non-destructive, indexed by how many entries have been seen so far.
#[derive(Resource, Default)]
struct LootCursor(usize);

/// rc127: the roll seed of a kill's `i`th drop (the creature, its HL id, the item and where it fell).
fn drop_seed(drop: &crate::enemies::LootDrop, i: usize) -> u64 {
    let at = drop.feet.x.to_bits() as u64 ^ ((drop.feet.z.to_bits() as u64) << 32);
    shared::gathering::stable_id(&drop.enemy) ^ drop.instance.rotate_left(17) ^ at ^ (i as u64).wrapping_mul(0xD1B5_4A32_D192_ED03)
}

fn drain_enemy_loot(
    mut cursor: Local<LootCursor>,
    // `LootDrops` is owned by `enemies::EnemiesPlugin`, only added when `--enemies > 0`
    // (main.rs): a server started with enemies and wildlife both off (a bare movement/gear
    // test server, or a dedicated indoor/dungeon server) has no such resource at all, and this
    // system must not hard-crash the whole app over there being no loot to drain yet.
    loot: Option<Res<crate::enemies::LootDrops>>,
    cat: Res<GearCatalog>,
    mut players: Query<(&shared::combat::PlayerId, &mut Inventory, &mut GearPower, &ServerPlayer, &avian3d::prelude::Position, Option<&shared::net::PlayerWorld>)>,
    mut links: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    school: Option<Res<crate::school::SchoolData>>,
) {
    let Some(loot) = loot else { return };
    // rc167: a kill's gear is settled at its source tier (`gear::kill_tier`).
    let castle = school.as_deref().and_then(|d| d.great_hall.and_then(|i| d.places.get(i)).map(|p| p.feet)).unwrap_or(Vec3::ZERO);
    let start = cursor.0.min(loot.0.len());
    if start == loot.0.len() {
        return;
    }
    // Fun pass 2: in a study group the drops go round the mates near the kill (`groups::loot_taker`).
    let bodies: Vec<(u64, Vec3, shared::net::PlayerWorld)> = players.iter().map(|(id, _, _, _, p, w)| (id.0, p.0, w.cloned().unwrap_or_default())).collect();
    for drop in &loot.0[start..] {
        if drop.credit == 0 {
            continue;
        }
        let mut taker = crate::groups::loot_taker(drop.credit, drop.feet, &drop.world, &bodies);
        if !players.iter().any(|(id, ..)| id.0 == taker) {
            taker = drop.credit;
        }
        if taker != drop.credit {
            info!("inventory: {} dropped {:?}: {}'s loot turn in the study group", drop.enemy, drop.items, taker);
        }
        let Some((_, mut inv, mut gp, sp, ..)) = players.iter_mut().find(|(id, ..)| id.0 == taker) else { continue };
        // rc127: `combat.byproduct_drop_chance` (1: HL's drop every kill).
        let chance = crate::combat::tuning::BYPRODUCT_DROP_CHANCE.get();
        for (i, item) in drop.items.iter().enumerate() {
            if crate::combat::keeps_drop(chance, drop_seed(drop, i)) {
                let t = crate::gear::kill_tier(&drop.world, drop.feet, castle, drop.level);
                let item = crate::gear::settle(&cat, crate::gear::names(), item, t, &format!("kill#{}#{i}#{taker}", drop.instance));
                inv.add(&item, 1);
            }
        }
        recompute_power(&cat, &inv, &mut gp);
        if let Ok(mut tx) = links.get_mut(sp.link) {
            tx.send::<ReliableChannel>(inv.sync());
        }
    }
    // `enemies.rs` itself trims `LootDrops` (`drain(..128)` past 256): clamp so a shrink
    // between runs can't panic the index, at worst re-reading a few already-granted entries.
    cursor.0 = loot.0.len();
}

/// Roadmap item 7 consuming roadmap item 6's chest loot (`collectibles.rs::object_use_requests`
/// rolls it and writes [`crate::persist::ChestClaimed`] for the M8 audit trail; until this
/// system, nothing ever put the rolled items in the player's actual [`Inventory`] — they only
/// reached the client as a one-off `ChestLooted` toast and a "don't re-loot" record). Same
/// grant shape as [`drain_enemy_loot`], driven by the message instead of a cursor resource since
/// `ChestClaimed` already is one (every reader, including `persist::save_claims`'s, gets every
/// event independently).
pub(crate) fn grant_chest_loot(
    mut chests: MessageReader<crate::persist::ChestClaimed>,
    cat: Res<GearCatalog>,
    mut players: Query<(&mut Inventory, &mut GearPower, &ServerPlayer, Option<&mut crate::economy::AccountChests>)>,
    mut links: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    switches: Option<Res<crate::economy::Switches>>,
) {
    let sw = crate::economy::Switches::of(switches.as_deref());
    for claim in chests.read() {
        let Ok((mut inv, mut gp, sp, mut account_chests)) = players.get_mut(claim.player) else { continue };
        let reason = crate::economy::Reason::of_claim(&claim.id);
        // rc167: gear from a drop source is settled at its tier (ceiling, roll); tier 0 = not a drop.
        let items = crate::gear::settle_loot(&cat, &claim.items, claim.tier, &format!("{}#{}", claim.id, sp.link.to_bits()));
        // Economy Stage A: an Overland chest's Knuts once per account (an alt gets the gear).
        let coin = !crate::economy::coin_once_per_account(&claim.id, sw) || account_chests.as_deref_mut().is_none_or(|a| a.coin_once(&claim.id));
        let mut knuts: u32 = 0;
        for item in &items {
            // `hlassets::gamedb::roll_loot` formats each roll as "<id> x<count>" (display-ready
            // for the `ChestLooted` toast); split it back apart for the grant. A malformed or
            // unparseable entry is skipped rather than granting a qty-1 stack of a mangled id.
            let Some((id, qty)) = item.rsplit_once(" x").and_then(|(id, n)| n.parse::<u32>().ok().map(|n| (id, n))) else {
                warn!("inventory: chest {} rolled unparseable loot entry {item:?}, skipping", claim.id);
                continue;
            };
            // G28: HL's money is the `Knuts` item (`VirtualContainerContents`, e.g. `KNUTS_1-15`),
            // shown as gold: it goes to the purse, never the bag.
            if id == LOOT_MONEY_ITEM {
                knuts = knuts.saturating_add(qty);
            } else {
                inv.add(id, qty);
            }
        }
        if knuts > 0 {
            // Economy Stage A: HL's loot coin is on HL's price scale (quest gold is ours: unscaled).
            let pay = crate::economy::loot_coin(knuts, &reason, sw);
            if coin {
                crate::economy::credit(&mut inv, pay, reason);
            } else {
                info!("inventory: chest {}: {pay} g withheld (this account was paid for it already)", claim.id);
            }
        }
        recompute_power(&cat, &inv, &mut gp);
        if let Ok(mut tx) = links.get_mut(sp.link) {
            tx.send::<ReliableChannel>(inv.sync());
        }
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct InventoryPlugin {
    pub db: PathBuf,
}

impl Plugin for InventoryPlugin {
    fn build(&self, app: &mut App) {
        let conn = match Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(c) => c,
            Err(e) => {
                warn!("inventory: {}: {e:#}; gear/vendors disabled", self.db.display());
                return;
            }
        };
        let gear = GearCatalog::load(&conn);
        let mut items = ItemCatalog::load(&conn);
        let mut vendors = VendorCatalogRes::load(&conn, &items);
        vendors.price_gear(&gear);
        // rc107 (bug): Felix Felicis' Exchange band from its ingredients, not HL's price 0.
        match crate::gathering::CraftCatalog::load(&conn) {
            Ok(cat) => {
                // rc108: and no shop sells a potion under its ingredients (`shops.brew_cost_floor`).
                if shop_tuning::BREW_COST_FLOOR.get() {
                    info!("inventory: {} potion shop line(s) raised to their ingredients' cost", vendors.price_brew_lines(&cat));
                }
                info!("inventory: {} brewable potion(s) priced on the Exchange by their ingredients", items.price_brews(&cat, &vendors))
            }
            Err(e) => warn!("inventory: potion recipes: {e}"),
        }
        // Economy Stage E (§7.1): the shops' living lines (`OPENHL_LIVING_PRICES=0`: none).
        if crate::economy::stock::enabled() {
            // Goods students make refill slowly; their deliveries stock the shelves (`economy.made_restock_frac`).
            let stock = crate::economy::stock::ShopStock::new(living_lines(&vendors, &items)).slow_made(|i| items.item_type(i));
            info!("inventory: {} living shop line(s)", stock.lines.len());
            app.insert_resource(stock);
        }
        app.insert_resource(gear)
            .insert_resource(items)
            .insert_resource(vendors)
            .add_message::<PotionUsed>()
            .add_observer(on_player_spawned)
            .add_systems(
                Update,
                (handle_equip, handle_unequip, handle_vendor_list, handle_vendor_open, handle_buy, handle_sell, handle_use, drain_enemy_loot),
            )
            // M05: the chest's claim row is enqueued before the inventory that receives its loot
            // (`persist::save_changes` sees the change next frame), so a kill between the two jobs
            // can lose that loot but never lets the chest pay out twice.
            .add_systems(Update, grant_chest_loot.after(crate::persist::save_claims));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc76: a new student wears HL's school uniform and robe, Basic (no stats) and bound; a slot
    /// already worn is left alone; unknown ids are skipped.
    #[test]
    fn starter_kit_is_the_school_uniform() {
        let cat = GearCatalog::for_test(&[("Outfit_003_Basic", GearSlot::Outfit, Rarity::Basic), ("Back_001_Basic", GearSlot::Back, Rarity::Basic), ("Head_009_Epic", GearSlot::Head, Rarity::Epic)]);
        let mut inv = Inventory::default();
        assert_eq!(starter_kit(&cat, &mut inv), vec!["Outfit_003_Basic".to_string(), "Back_001_Basic".into()]);
        assert_eq!(inv.equipped[GearSlot::Outfit as usize].as_deref(), Some("Outfit_003_Basic"));
        assert!(inv.gear.iter().all(|g| g.bound && g.worn), "bound: never sold, traded or posted");
        assert!(inv.items.is_empty(), "nothing carried to sell");
        let mut gp = GearPower::default();
        recompute_power(&cat, &inv, &mut gp);
        assert_eq!(gp, GearPower::default(), "school robes grant nothing");
        assert!(starter_kit(&cat, &mut inv).is_empty(), "never twice");
        // rc81: taken off, the robe stays a bound instance; selling it says why, not "not carried".
        assert!(take_off(&cat, &mut inv, GearSlot::Back));
        assert!(inv.gear.iter().any(|g| g.id == "Back_001_Basic" && g.bound && !g.worn), "kept, unworn");
        assert_eq!(not_carried_reason(&inv, "Back_001_Basic"), "bound to you: shops don't buy it");
        assert_eq!(not_carried_reason(&inv, "Spider_Fang"), "not carried");
    }

    /// rc76: shop gear priced by rarity; Legendary unlisted.
    #[test]
    fn shop_gear_curve() {
        assert_eq!(shop_gear_mul("1,1,1.5,4,0"), [1.0, 1.0, 1.5, 4.0, 0.0]);
        assert_eq!(shop_gear_mul("2"), [2.0, 1.0, 1.0, 1.0, 1.0]);
        let cat = GearCatalog::for_test(&[("Back_002_Rare", GearSlot::Back, Rarity::Rare), ("Back_003_Epic", GearSlot::Back, Rarity::Epic), ("Back_004_Legendary", GearSlot::Back, Rarity::Legendary)]);
        let line = |id: &str, price: u32| VendorLine { item_id: id.into(), price, stock: u32::MAX };
        let mut v = VendorCatalogRes(vec![VendorDef { id: "AugustusHill".into(), name: "Gladrags".into(), lines: vec![line("Back_002_Rare", 40), line("Back_003_Epic", 75), line("Back_004_Legendary", 100), line("Moonstone", 4)], gear_shop: true }]);
        assert_eq!(v.price_gear(&cat), (2, 1));
        let prices: Vec<(String, u32)> = v.0[0].lines.iter().map(|l| (l.item_id.clone(), l.price)).collect();
        assert_eq!(prices, vec![("Back_002_Rare".to_string(), 60), ("Back_003_Epic".into(), 300), ("Moonstone".into(), 4)]);
    }

    use shared::{ambient::NpcKind, net::{Npc, PlayerWorld}};

    /// A brand-new character can try Floo before finding a vendor: it spawns with
    /// `economy.starting_floo_powder` (a whole castle hop costs 1) and the starting purse.
    #[test]
    fn new_player_starts_with_floo_powder() {
        assert!(STARTING_FLOO_POWDER.get() >= 1, "a new player must be able to try Floo");
        let mut world = World::new();
        world.add_observer(on_player_spawned);
        let e = world.spawn(crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }).id();
        world.flush();
        let inv = world.get::<Inventory>(e).expect("starting inventory");
        assert_eq!(inv.qty(FLOO_POWDER_ID), STARTING_FLOO_POWDER.get());
        assert_eq!(inv.money, STARTING_MONEY.get());
    }

    fn npc(character: &str, kind: NpcKind) -> Npc {
        Npc { character: character.into(), activity: String::new(), kind, task: Default::default(), look: None }
    }

    /// G23: selling needs an open session with a shopkeeper still in reach, in the Overland.
    #[test]
    fn sell_requires_nearby_session_vendor() {
        let shop = npc("Vendor_Tomes", NpcKind::Vendor);
        let other = npc("Vendor_Robes", NpcKind::Vendor);
        let here = Vec3::new(100.0, 0.0, 100.0);
        let npcs = || [(&shop, here + Vec3::X * 2.0), (&other, Vec3::ZERO)].into_iter();
        let session = VendorSession("Vendor_Tomes".into());

        // No session: refused even right next to the shop (the old remote-sell hole).
        assert_eq!(sell_gate(None, None, here, npcs(), false, None), Err("talk to a shopkeeper first"));
        // Session + in reach + Overland: allowed (missing world = Overland).
        assert_eq!(sell_gate(Some(&session), None, here, npcs(), false, None), Ok("Vendor_Tomes".into()));
        assert_eq!(sell_gate(Some(&session), Some(&PlayerWorld::Overland), here, npcs(), false, None), Ok("Vendor_Tomes".into()));
        // Walked away from the shop after opening it: refused.
        let far = here + Vec3::X * (VENDOR_INTERACT_M.get() + 3.0);
        assert_eq!(sell_gate(Some(&session), None, far, npcs(), false, None), Err("too far away"));
        // Standing near a *different* vendor than the session's: refused.
        assert_eq!(sell_gate(Some(&session), None, Vec3::ZERO, npcs(), false, None), Err("too far away"));
        // Dungeon world with overlapping local coordinates: refused.
        let dungeon = PlayerWorld::Dungeon("Dungeon_04".into());
        assert_eq!(sell_gate(Some(&session), Some(&dungeon), here, npcs(), false, None), Err("too far away"));
        // Dev override keeps the session requirement but skips reach.
        assert_eq!(sell_gate(Some(&session), Some(&dungeon), far, npcs(), true, None), Ok("Vendor_Tomes".into()));
    }

    /// rc168-gather (`owlpost.shop_sales`): at an owl office a shop buys gathered goods by owl through its own buy-back:
    /// the session's shop, out of the keeper's reach, only there; the shop that stocks the most valuable goods carried;
    /// a shop that doesn't stock a line still refuses it; and the day's buy-back is one, by owl or at the counter.
    #[test]
    fn owl_sales_use_the_shops_own_buy_back() {
        let session = VendorSession("PercivalPippin".into());
        // The gate: at the counter as before; away from it only at an owl office; never without a session.
        assert_eq!(owl_gate(Ok("PercivalPippin".into()), Some(&session), false), Ok(("PercivalPippin".into(), false)));
        assert_eq!(owl_gate(Err("too far away"), Some(&session), true), Ok(("PercivalPippin".into(), true)), "by owl from the Owlery");
        assert_eq!(owl_gate(Err("too far away"), Some(&session), false), Err("too far away"), "away from an owl office: refused");
        assert_eq!(owl_gate(Err("talk to a shopkeeper first"), None, true), Err("talk to a shopkeeper first"));
        // Where: the Owlery (and the Post Office when it sends orders), within its range; the switch off: nowhere.
        let offices = crate::owlpost::PostOffices(vec![("HOG_Owlery".into(), Vec3::ZERO), ("HM_PostOffice".into(), Vec3::new(500.0, 0.0, 0.0))]);
        let at = |x: f32, on: bool, post: bool| crate::owlpost::shop_sale_at(Some(&offices), Some(Vec3::new(x, 0.0, 0.0)), on, post);
        assert!(at(1.0, true, false) && !at(100.0, true, false) && !at(1.0, false, false));
        assert!(at(501.0, true, true) && !at(501.0, true, false), "the Post Office only when it sends orders");
        assert!(!crate::owlpost::shop_sale_at(Some(&offices), None, true, true), "not from a dungeon");
        // Which shop: the one stocking the most valuable goods carried.
        let row = |ty: &str| ItemRow { sellable: true, buy: 30, sell: 1, gear: ty == "GearStated", ty: ty.into() };
        let items = ItemCatalog { rows: [("LeechJuice", "Forageable"), ("Moonstone", "Resource"), ("Back_002_Rare", "GearStated")].into_iter().map(|(i, t)| (i.to_owned(), row(t))).collect(), ..Default::default() };
        let line = |id: &str, price: u32| VendorLine { item_id: id.into(), price, stock: u32::MAX };
        let def = |id: &str, lines: Vec<VendorLine>| VendorDef { id: id.into(), name: id.into(), lines, gear_shop: false };
        let vendors = VendorCatalogRes(vec![def("PercivalPippin", vec![line("LeechJuice", 30)]), def("Arn", vec![line("Moonstone", 4)])]);
        let stock = crate::economy::stock::ShopStock::new([("PercivalPippin".to_owned(), "LeechJuice".to_owned(), 30), ("Arn".to_owned(), "Moonstone".to_owned(), 4)]);
        let bag = |items: &[(&str, u32)]| Inventory { items: items.iter().map(|(i, q)| ItemStack { id: (*i).into(), qty: *q }).collect(), ..Default::default() };
        let shop = |stock: Option<&crate::economy::stock::ShopStock>, b: &Inventory| owl_shop(&vendors, &items, stock, b, |_| true).map(|s| s.0);
        assert_eq!(shop(Some(&stock), &bag(&[("Moonstone", 3), ("LeechJuice", 2)])).as_deref(), Some("PercivalPippin"));
        assert_eq!(shop(Some(&stock), &bag(&[("Moonstone", 3)])).as_deref(), Some("Arn"));
        assert_eq!(shop(None, &bag(&[("LeechJuice", 1)])).as_deref(), Some("PercivalPippin"), "fixed prices");
        assert_eq!(shop(Some(&stock), &bag(&[("Back_002_Rare", 1)])), None, "gear is fitted at the counter");
        // A tie: the Hogsmeade shop that takes owl orders, not a hamlet's shop first by id.
        let tied = VendorCatalogRes(vec![def("FatimahLawang", vec![line("LeechJuice", 30)]), def("PercivalPippin", vec![line("LeechJuice", 30)])]);
        let tied_stock = crate::economy::stock::ShopStock::new([("FatimahLawang".to_owned(), "LeechJuice".to_owned(), 30), ("PercivalPippin".to_owned(), "LeechJuice".to_owned(), 30)]);
        if crate::owlpost::ORDER_SHOPS.get().contains("PercivalPippin") {
            assert_eq!(owl_shop(&tied, &items, Some(&tied_stock), &bag(&[("LeechJuice", 1)]), |_| true).map(|s| s.0).as_deref(), Some("PercivalPippin"));
        }
        assert_eq!(owl_shop(&vendors, &items, Some(&stock), &bag(&[("Moonstone", 3), ("LeechJuice", 2)]), |i| i == "Moonstone").map(|s| s.0).as_deref(), Some("Arn"), "only the goods asked about");
        assert_eq!(owl_shop(&vendors, &items, Some(&stock), &bag(&[("LeechJuice", 2)]), |_| true).map(|s| s.1), stock.line("PercivalPippin", "LeechJuice").map(|l| l.payout(1)), "what one unit pays");
        // A shop that doesn't stock the line has none to sell into (`handle_sell`: "this shop does not buy that").
        assert!(stock.line("Arn", "LeechJuice").is_none() && stock.line("PercivalPippin", "LeechJuice").is_some());
        // One buy-back a day: an owl sale and a counter sale draw on the same allowance (the same `pay_sale`).
        let sw = crate::economy::Switches::ON;
        let mut daily = crate::economy::EconomyDaily::default();
        daily.pinned_day = Some(1);
        let mut inv = bag(&[]);
        let full = crate::economy::BUYBACK_DAILY.get();
        let owl = crate::economy::pay_sale(&mut inv, 1, full, 7, Some(&mut daily), None, sw);
        let counter = crate::economy::pay_sale(&mut inv, 1, full, 7, Some(&mut daily), None, sw);
        assert_eq!(owl.pay, full, "the owl sale at full price");
        assert!(counter.pay < full, "the counter sale after it is past the day's full-price allowance: {counter:?}");
        assert_eq!(inv.money, owl.pay + counter.pay, "paid at once");
    }

    /// rc123: a sleeping shopkeeper's shop says closed (with its opening time when known); else "too far away".
    #[test]
    fn closed_shop_says_closed() {
        assert_eq!(far_text(Some(Some(600))), "the shop is closed until 06:00");
        assert_eq!(far_text(Some(None)), "the shop is closed");
        assert_eq!(far_text(None), "too far away");
        assert_eq!(reach_refusal("PercivalPippin", None), "too far away", "no population (--npcs 0)");
    }

    #[test]
    fn non_vendor_npc_with_vendor_id_does_not_count() {
        let student = npc("Vendor_Tomes", NpcKind::Townsperson);
        assert!(!vendor_in_reach("Vendor_Tomes", Some(Vec3::ZERO), [(&student, Vec3::ZERO)].into_iter()));
        assert!(!vendor_in_reach("Vendor_Tomes", None, std::iter::empty()));
    }

    /// rc125: a shopkeeper inside her own shop (no body) trades at its counter points, within reach only; a house-elf
    /// only as an HL shopkeeper (`OPENHL_HL_SHOPKEEPERS`); no population: the body rule alone.
    #[test]
    fn a_keeper_inside_her_shop_trades_at_the_counter() {
        let pts = [Vec3::new(379.1, -2.2, -685.2), Vec3::new(380.0, -2.2, -684.0)];
        let here = Vec3::new(379.6, -2.2, -684.2);
        assert_eq!(at_counter(NpcKind::HouseElf, &pts, here), hl_shopkeepers());
        assert!(at_counter(NpcKind::Vendor, &pts, here));
        assert!(at_counter(NpcKind::Vendor, &pts[1..], pts[1] + Vec3::X * (VENDOR_INTERACT_M.get() - 0.1)), "the doorway");
        assert!(!at_counter(NpcKind::Vendor, &pts, here + Vec3::X * (VENDOR_INTERACT_M.get() + 2.0)));
        assert!(!at_counter(NpcKind::Vendor, &[], here));
        assert!(!shop_in_reach("Penny", Some(here), std::iter::empty(), None));
        assert!(!shop_in_reach("Penny", None, std::iter::empty(), None));
    }

    /// rc82: HL's shopkeepers of another kind (Arn the goblin, Penny the house-elf) trade while at their
    /// vendor activity; off it (asleep) they don't, nor does a townsperson who only shares an id.
    #[test]
    fn hl_shopkeepers_of_other_kinds_trade_at_their_stalls() {
        let at = |kind, activity: &str| Npc { character: "Arn".into(), activity: activity.into(), kind, task: Default::default(), look: None };
        let arn = at(NpcKind::Goblin, "TravelVendor_HS_AI_BigBridge_Morning");
        let asleep = at(NpcKind::Goblin, "GoToBed");
        let idle = at(NpcKind::Townsperson, "Hamlet_Marunweem_CO_AT_FreeTime");
        let reach = |n: &Npc| vendor_in_reach("Arn", Some(Vec3::ZERO), [(n, Vec3::X)].into_iter());
        assert_eq!(reach(&arn), hl_shopkeepers(), "OPENHL_HL_SHOPKEEPERS=0: only Registry vendors");
        assert!(!reach(&asleep) && !reach(&idle));
        let penny = Npc { character: "Penny".into(), activity: "HM_AvatarShop_PennyVendor".into(), kind: NpcKind::HouseElf, task: Default::default(), look: None };
        assert_eq!(vendor_in_reach("Penny", Some(Vec3::ZERO), [(&penny, Vec3::X)].into_iter()), hl_shopkeepers());
    }

    /// The trade systems' queries must not conflict (initialise-in-World, per the build rules).
    #[test]
    fn trade_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((handle_vendor_open, handle_buy, handle_sell, handle_use));
        schedule.initialize(&mut world).expect("trade systems initialise");
    }

    /// rc101: an Exceptional potion's drink lasts 25 % longer than its HL potion's (Wiggenweld heals 25 % more),
    /// and the two share one cooldown.
    #[test]
    fn exceptional_potions_last_longer_when_drunk() {
        let tick = 1_000;
        let drunk = |id: &str| {
            let (mut vit, mut st) = (Vitals { hp: 1.0, ..Default::default() }, CombatState::default());
            drink(consumable(id).unwrap().effect, &mut vit, &mut st, 500.0, tick);
            (vit.hp - 1.0, st.buff_defence_until.saturating_sub(tick), st.buff_offence_until.saturating_sub(tick), st.stealth_until.saturating_sub(tick))
        };
        let t = shared::combat::ticks;
        assert_eq!(drunk("Edurus").1, t(20.0));
        assert_eq!(drunk("Edurus_Exceptional").1, t(25.0));
        assert_eq!((drunk("Maxima").2, drunk("Maxima_Exceptional").2), (t(20.0), t(25.0)));
        assert_eq!((drunk("InvisibilityPotion").3, drunk("InvisibilityPotion_Exceptional").3), (t(10.0), t(12.5)));
        assert_eq!((drunk("WoundCleaning").0, drunk("WoundCleaning_Exceptional").0), (50.0, 62.5));
        assert_eq!(shared::inventory::cooldown_key("Edurus_Exceptional"), "Edurus");
    }

    /// rc101: an Exceptional potion is its HL potion to every shop and listing check (known, type, living), and
    /// sells for exactly its HL potion's buy-back: quality creates no gold. No shop stocks it.
    #[test]
    fn exceptional_potions_price_as_their_potion() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT);
             INSERT INTO ItemDefinition VALUES ('Edurus', 300, 75, 1, 'PotionUsable'), ('Moonstone', 40, 10, 1, 'Resource');",
        )
        .unwrap();
        for sw in [crate::economy::Switches::ON, crate::economy::Switches::OFF] {
            let items = ItemCatalog::load_with(&c, sw);
            assert_eq!(items.sell_price("Edurus_Exceptional"), items.sell_price("Edurus"));
            assert!(items.sell_price("Edurus").is_some_and(|p| p > 0));
            assert_eq!(items.buy_price("Edurus_Exceptional"), items.buy_price("Edurus"), "the Exchange's reference starts at the HL price");
            assert!(items.known("Edurus_Exceptional") && items.is_living("Edurus_Exceptional") && !items.is_gear("Edurus_Exceptional"));
            assert_eq!(items.item_type("Edurus_Exceptional").as_deref(), Some("PotionUsable"));
            assert!(!items.known("Moonstone_Exceptional"), "only potions have an Exceptional variant");
        }
    }

    /// Stream G: HL's shop stock in virtual containers (a self-referencing vendor container, a gear pool
    /// cut to a stable pick, a fallback category for an empty vendor), on a miniature of HL's tables.
    #[test]
    fn vendor_stock_reads_virtual_containers() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE LootCategories (CategoryID TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT);
             CREATE TABLE VirtualContainerList (VContainerID TEXT, SubtypeID TEXT);
             CREATE TABLE VirtualContainerContents (VContainerID TEXT, ItemID TEXT);
             CREATE TABLE VendorStocks (VendorID TEXT, ContainerID TEXT);
             INSERT INTO VendorStocks VALUES ('ThomasBrown','VEND_ThomasBrown'), ('AugustusHill','VEND_AugustusHill'), ('GerboldOllivander','VEND_GerboldOllivander');
             INSERT INTO LootCategories VALUES ('VEND_ThomasBrown'), ('VEND_AugustusHill'), ('VEND_GerboldOllivander'), ('RECIPE_WandSkin');
             INSERT INTO LootContainerContents VALUES ('VEND_ThomasBrown','VEND_ThomasBrown'), ('VEND_AugustusHill','ITEM_Back_001_Common'),
               ('VEND_AugustusHill','RONE_Gear_Epic'), ('VEND_GerboldOllivander','VEND_GerboldOllivander'), ('RECIPE_WandSkin','RONE_WandRecipes');
             INSERT INTO VirtualContainerList VALUES ('VEND_ThomasBrown','VendorStock'), ('RONE_Gear_Epic','GearCategory'), ('VEND_GerboldOllivander','VendorStock'), ('RONE_WandRecipes','LootDrop');
             INSERT INTO VirtualContainerContents VALUES ('VEND_ThomasBrown','Recipe_Transfiguration_Sanc_HoppingPot'), ('VEND_ThomasBrown','Recipe_Transfiguration_Biome_ToyBox'),
               ('RONE_WandRecipes','Recipe_Wand01_Var1'), ('RONE_WandRecipes','Recipe_Wand02_Var3');",
        )
        .unwrap();
        let mut items = vec!["Back_001_Common", "Recipe_Transfiguration_Sanc_HoppingPot", "Recipe_Transfiguration_Biome_ToyBox", "Recipe_Wand01_Var1", "Recipe_Wand02_Var3"];
        let gear: Vec<String> = (0..40).map(|i| format!("Head_{i:03}_Epic")).collect();
        items.extend(gear.iter().map(String::as_str));
        for i in &items {
            c.execute("INSERT INTO ItemDefinition VALUES (?1, 100, 10, 1, 'X', 'Epic')", [i]).unwrap();
        }
        for g in &gear {
            c.execute("INSERT INTO VirtualContainerContents VALUES ('RONE_Gear_Epic', ?1)", [g]).unwrap();
        }
        let cat = ItemCatalog::load(&c);
        let v = VendorCatalogRes::load(&c, &cat);
        let n = |id: &str| v.find(id).map_or(0, |d| d.lines.len());
        assert_eq!(n("ThomasBrown"), 2, "Tomes and Scrolls: its virtual container");
        assert_eq!(n("GerboldOllivander"), 2, "Ollivanders: HL's wand-handle recipes");
        let pick = VENDOR_GEAR_POOL_PICK.get() as usize;
        assert_eq!(n("AugustusHill"), 1 + pick.min(40), "Gladrags: the plain item + a stable pick of the pool");
        let again = VendorCatalogRes::load(&c, &cat);
        assert_eq!(again.find("AugustusHill").unwrap().lines, v.find("AugustusHill").unwrap().lines, "the pick is stable");
    }

    /// rc107: a shop never sells a story recipe card (HL price 0: Edurus, Felix Felicis), which would teach its locked
    /// potion for the 2 g floor (rc102's lock); priced cards stay on the shelf.
    /// rc147: no shop lists a decor recipe while the Room's decor is off (the defaults); other lines stay.
    #[test]
    fn decor_recipes_are_not_sold_while_the_room_is_shut() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE LootCategories (CategoryID TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT);
             CREATE TABLE VirtualContainerList (VContainerID TEXT, SubtypeID TEXT);
             CREATE TABLE VirtualContainerContents (VContainerID TEXT, ItemID TEXT);
             CREATE TABLE VendorStocks (VendorID TEXT, ContainerID TEXT);
             INSERT INTO VendorStocks VALUES ('ThomasBrown','VEND_ThomasBrown');
             INSERT INTO LootCategories VALUES ('VEND_ThomasBrown');
             INSERT INTO LootContainerContents VALUES ('VEND_ThomasBrown','VEND_ThomasBrown');
             INSERT INTO VirtualContainerList VALUES ('VEND_ThomasBrown','VendorStock');
             INSERT INTO VirtualContainerContents VALUES ('VEND_ThomasBrown','Recipe_Transfiguration_Sanc_HoppingPot'), ('VEND_ThomasBrown','Moonstone');
             INSERT INTO ItemDefinition VALUES ('Recipe_Transfiguration_Sanc_HoppingPot', 2500, 0, 0, 'Recipe_Transfig', 'Common'), ('Moonstone', 20, 4, 1, 'Resource', 'Common');",
        )
        .unwrap();
        let cat = ItemCatalog::load(&c);
        assert!(!crate::ror::decor_enabled());
        assert!(cat.closed_decor_recipe("Recipe_Transfiguration_Sanc_HoppingPot") && !cat.closed_decor_recipe("Moonstone"));
        let v = VendorCatalogRes::load(&c, &cat);
        let lines: Vec<String> = v.find("ThomasBrown").unwrap().lines.iter().map(|l| l.item_id.clone()).collect();
        assert_eq!(lines, vec!["Moonstone".to_owned()]);
    }

    /// rc148: a shop left with nothing for sale (Tomes and Scrolls while decor is off) is not in the vendor list,
    /// so the client's talk to its keeper delivers instead of opening an empty window; its catalog entry stays
    /// (a `VendorOpen` still answers). Stock back, listed again.
    #[test]
    fn a_shop_with_nothing_for_sale_is_unlisted() {
        let line = |id: &str| VendorLine { item_id: id.into(), price: 1, stock: u32::MAX };
        let def = |id: &str, lines: Vec<VendorLine>| VendorDef { id: id.into(), name: id.into(), lines, gear_shop: false };
        let mut v = VendorCatalogRes(vec![def("PercivalPippin", vec![line("Maxima")]), def("ThomasBrown", vec![])]);
        let ids = |v: &VendorCatalogRes| v.list().into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids(&v), vec!["PercivalPippin".to_owned()]);
        assert!(v.find("ThomasBrown").is_some(), "still answers an open");
        v.0[1].lines.push(line("Recipe_Transfiguration_Sanc_HoppingPot"));
        assert_eq!(ids(&v), vec!["PercivalPippin".to_owned(), "ThomasBrown".to_owned()]);
    }

    /// rc147: a loot entry names the `ItemDefinition` item: an `ITEM_<name>` container's one item, an id in another
    /// case, else as it is (HL's coin and ids HL lacks).
    #[test]
    fn loot_entries_name_hl_items() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT);
             CREATE TABLE VirtualContainerContents (VContainerID TEXT, ItemID TEXT);
             INSERT INTO ItemDefinition VALUES ('InvisibilityPotion'), ('VenomousTentacula_Seed'), ('Knuts'), ('Dittany_Seed');
             INSERT INTO VirtualContainerContents VALUES ('ITEM_Invisibility', 'InvisibilityPotion'), ('ITEM_SingleKnut', 'Knuts');",
        )
        .unwrap();
        assert_eq!(hl_item_id(&c, "Invisibility"), "InvisibilityPotion");
        assert_eq!(hl_item_id(&c, "Venomoustentacula_Seed"), "VenomousTentacula_Seed");
        assert_eq!(hl_item_id(&c, "Dittany_Seed"), "Dittany_Seed");
        assert_eq!(hl_item_id(&c, "SingleKnut"), "SingleKnut", "no new coin");
        assert_eq!(hl_item_id(&c, "Back_Aesthetic_01_Common"), "Back_Aesthetic_01_Common", "HL lacks it: as it is");
        // rc147: and a roll leaves it out.
        assert!(!hl_defines(&c, "Back_Aesthetic_01_Common") && !hl_defines(&c, "Back_Aesthetic_01_Common"), "said once, still false");
        assert!(hl_defines(&c, "Dittany_Seed") && hl_defines(&c, "Knuts"));
    }

    /// rc149: `Back/Head_Generic_01` (HL's `GRP_Clothing_Mid`) are `GearStated` with no `GearItems` row: a roll leaves
    /// them out and keeps the real piece and the coin; an equip of one is refused with a reason, never silence.
    #[test]
    fn gear_placeholders_are_not_loot_and_never_go_unanswered() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE LootCategories (CategoryID TEXT, TypeID TEXT, ContainerRollsLow INT, ContainerRollsHigh INT, RollType TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT, ContainerRandomWeight REAL, ItemRollCount INT);
             CREATE TABLE VirtualContainerList (VContainerID TEXT, SubtypeID TEXT);
             CREATE TABLE VirtualContainerContents (VContainerID TEXT, ItemID TEXT, ItemQuantity INT, ItemQuantityHigh INT, ItemRandomWeight REAL, ContainerID TEXT);
             CREATE TABLE ItemDefinition (ItemID TEXT, ItemType TEXT);
             CREATE TABLE GearItems (GearID TEXT, SlotID TEXT, GearAppearanceID TEXT);
             INSERT INTO LootCategories VALUES ('Clothing_M','Common',3,3,'RandomByWeight');
             INSERT INTO LootContainerContents VALUES ('Clothing_M','GRP_Clothing_Mid',300,1), ('Clothing_M','KNUTS_1-15',100,1);
             INSERT INTO VirtualContainerList VALUES ('GRP_Clothing_Mid','LootDrop'), ('KNUTS_1-15','LootDrop');
             INSERT INTO VirtualContainerContents VALUES ('GRP_Clothing_Mid','Back_Generic_01',1,1,100,'None'), ('GRP_Clothing_Mid','Head_Generic_01',1,1,100,'None'),
               ('GRP_Clothing_Mid','Back_056_Common',1,1,100,'None'), ('KNUTS_1-15','Knuts',1,15,10,'None');
             INSERT INTO ItemDefinition VALUES ('Back_Generic_01','GearStated'), ('Head_Generic_01','GearStated'), ('Back_056_Common','GearStated'), ('Knuts','SPECIAL');
             INSERT INTO GearItems VALUES ('Back_056_Common','Back','GA_Back_056');",
        )
        .unwrap();
        assert!(hl_gear_placeholder(&c, "Back_Generic_01") && hl_gear_placeholder(&c, "Head_Generic_01"));
        assert!(!hl_gear_placeholder(&c, "Back_056_Common") && !hl_gear_placeholder(&c, "Knuts") && !hl_gear_placeholder(&c, "Nope"));
        let mut seen = std::collections::HashSet::new();
        for i in 0..200 {
            for e in roll_loot(&c, Some("Clothing_M"), &format!("chest{i}")) {
                let id = e.rsplit_once(" x").map_or(e.as_str(), |(id, _)| id).to_owned();
                assert!(!id.contains("Generic"), "a placeholder landed: {e}");
                seen.insert(id);
            }
        }
        assert!(seen.contains("Back_056_Common") && seen.contains("Knuts"), "{seen:?}");
        // The equip side: a bag that still holds one (rolled before rc149).
        let cat = GearCatalog::for_test(&[("Back_056_Common", GearSlot::Back, Rarity::Common)]);
        let mut inv = Inventory::default();
        inv.add("Back_Generic_01", 1);
        inv.add("Back_056_Common", 1);
        assert_eq!(equip_refusal(&cat, &inv, "Back_Generic_01"), Some("can't be worn"));
        assert_eq!(equip_refusal(&cat, &inv, "Head_Generic_01"), Some("not carried"));
        assert_eq!(equip_refusal(&cat, &inv, "Back_056_Common"), None);
        let (mut gp, mut look) = (GearPower::default(), Appearance::default());
        assert!(!equip_stack(&cat, &mut inv, &mut gp, &mut look, "Back_Generic_01"));
        assert_eq!(inv.qty("Back_Generic_01"), 1, "a refusal keeps it in the bag");
        assert!(equip_stack(&cat, &mut inv, &mut gp, &mut look, "Back_056_Common"));
    }

    #[test]
    fn handle_equip_initialises_in_world() {
        let mut app = App::new();
        app.insert_resource(GearCatalog::for_test(&[])).add_systems(Update, handle_equip);
        app.update();
    }

    #[test]
    fn story_recipe_cards_are_not_sold() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE LootCategories (CategoryID TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT);
             CREATE TABLE VendorStocks (VendorID TEXT, ContainerID TEXT);
             INSERT INTO VendorStocks VALUES ('PercivalPippin','VEND_PercivalPippin');
             INSERT INTO LootCategories VALUES ('VEND_PercivalPippin');
             INSERT INTO LootContainerContents VALUES ('VEND_PercivalPippin','ITEM_Recipe_Edurus'), ('VEND_PercivalPippin','ITEM_Recipe_FelixFelicis'),
               ('VEND_PercivalPippin','ITEM_Recipe_Maxima'), ('VEND_PercivalPippin','ITEM_Dittany_Seed'), ('VEND_PercivalPippin','ITEM_Edurus');
             INSERT INTO ItemDefinition VALUES ('Recipe_Edurus', 0, 0, 1, 'Recipe_Potion', ''), ('Recipe_FelixFelicis', 0, 0, 1, 'Recipe_Potion', ''),
               ('Recipe_Maxima', 500, 0, 1, 'Recipe_Potion', ''), ('Dittany_Seed', 0, 0, 1, 'Recipe_Plant', ''), ('Edurus', 300, 5, 1, 'PotionUsable', '');",
        )
        .unwrap();
        let cat = ItemCatalog::load_with(&c, crate::economy::Switches::ON);
        assert!(cat.story_recipe("Recipe_Edurus") && cat.story_recipe("Recipe_FelixFelicis"));
        assert!(!cat.story_recipe("Recipe_Maxima") && !cat.story_recipe("Dittany_Seed"), "a priced card, a free seed");
        let v = VendorCatalogRes::load(&c, &cat);
        let ids: Vec<String> = v.lines("PercivalPippin").into_iter().map(|l| l.item_id).filter(|i| i != FLOO_POWDER_ID).collect();
        assert_eq!(ids, ["Dittany_Seed", "Edurus", "Recipe_Maxima"], "the story cards are off the shelf");
        assert!(!v.sold_by_any("Recipe_Edurus"));
        assert_eq!(v.price("PercivalPippin", "Recipe_Maxima"), Some(100));
    }

    /// rc107 (`shops.recipe_year_gate`): off (the default), every card sells to every Year; on, a card whose potion a
    /// later Year's Potions class teaches is refused below that Year, through the shop's refusal text; a card no
    /// class teaches, an item that is no card and a body with no school record are never refused.
    #[test]
    fn recipe_cards_follow_the_class_year() {
        use crate::gathering::{CraftCatalog, PotionRow};
        assert!(!shop_tuning::RECIPE_YEAR_GATE.get(), "off by default");
        let mut cat = CraftCatalog::default();
        let row = |id: &str, card: Option<&str>| PotionRow { id: id.into(), ingredients: vec![], brew_s: 30, yield_qty: 1, recipe_item: card.map(Into::into) };
        cat.potions.insert("Maxima".into(), row("Maxima", Some("Recipe_Maxima")));
        cat.potions.insert("AutoDamagePotion".into(), row("AutoDamagePotion", Some("Recipe_AutoDamage")));
        cat.potions.insert("Mystery".into(), row("Mystery", Some("Recipe_Mystery")));
        assert_eq!(crate::gathering::recipe_card_year(&cat, "Recipe_Maxima"), Some(3));
        assert_eq!(crate::gathering::recipe_card_year(&cat, "Recipe_Mystery"), None, "no class teaches it");
        for y in 1..=7 {
            assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_Maxima", Some(y), false), None, "gate off: Year {y} buys");
        }
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_Maxima", Some(1), true).as_deref(), Some("taught in Year 3 Potions"));
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_Maxima", Some(2), true).as_deref(), Some("taught in Year 3 Potions"));
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_Maxima", Some(3), true), None, "the class's own Year buys");
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_AutoDamage", Some(6), true).as_deref(), Some("taught in Year 7 Potions"));
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_AutoDamage", Some(7), true), None);
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_Mystery", Some(1), true), None, "no class year: never gated");
        assert_eq!(recipe_year_refusal(Some(&cat), "Dittany_Seed", Some(1), true), None, "not a potion card");
        assert_eq!(recipe_year_refusal(Some(&cat), "Recipe_Maxima", None, true), None, "no school record");
        assert_eq!(recipe_year_refusal(None, "Recipe_Maxima", Some(1), true), None, "no craft catalog");
    }

    /// rc107 (bug): a brewable potion HL prices at 0 takes its Exchange base from its ingredients at the cheapest
    /// shop price (a bottle, rounded up); a priced potion and an unbrewable item keep the shop price; a potion with
    /// an ingredient no shop sells keeps it too.
    #[test]
    fn exchange_base_of_unpriced_brews() {
        use crate::gathering::{CraftCatalog, PotionRow};
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE LootCategories (CategoryID TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT);
             CREATE TABLE VendorStocks (VendorID TEXT, ContainerID TEXT);
             INSERT INTO VendorStocks VALUES ('PercivalPippin','VEND_A'), ('Arn','VEND_B');
             INSERT INTO LootCategories VALUES ('VEND_A'), ('VEND_B');
             INSERT INTO LootContainerContents VALUES ('VEND_A','ITEM_Leaf'), ('VEND_B','ITEM_Leaf'), ('VEND_A','ITEM_Horn');
             INSERT INTO ItemDefinition VALUES ('Leaf', 50, 5, 1, 'Ingredient', ''), ('Horn', 100, 5, 1, 'Ingredient', ''), ('Rare', 100, 5, 1, 'Ingredient', ''),
               ('FelixFelicis', 0, 0, 1, 'PotionUsable', ''), ('Edurus', 300, 5, 1, 'PotionUsable', ''), ('Odd', 0, 0, 1, 'PotionUsable', '');",
        )
        .unwrap();
        let mut items = ItemCatalog::load_with(&c, crate::economy::Switches::ON);
        let v = VendorCatalogRes::load(&c, &items);
        assert_eq!((v.cheapest("Leaf"), v.cheapest("Horn"), v.cheapest("Rare")), (Some(10), Some(20), None));
        let mut cat = CraftCatalog::default();
        let row = |id: &str, ing: &[(&str, u32)], y: u32| PotionRow { id: id.into(), ingredients: ing.iter().map(|(i, q)| (i.to_string(), *q)).collect(), brew_s: 30, yield_qty: y, recipe_item: None };
        cat.potions.insert("FelixFelicis".into(), row("FelixFelicis", &[("Leaf", 3), ("Horn", 1)], 1));
        cat.potions.insert("Edurus".into(), row("Edurus", &[("Leaf", 1)], 1));
        cat.potions.insert("Odd".into(), row("Odd", &[("Leaf", 1), ("Rare", 1)], 1));
        let before = (items.exchange_base("FelixFelicis"), items.exchange_base("Edurus"));
        assert_eq!(items.price_brews(&cat, &v), 1);
        assert_eq!(items.exchange_base("FelixFelicis"), 50, "3 x 10 + 20 g of ingredients (was {})", before.0);
        assert_eq!(items.exchange_base("Edurus"), before.1, "a priced potion keeps its shop price");
        assert_eq!(items.exchange_base("Odd"), items.buy_price("Odd"), "an ingredient no shop sells: unchanged");
        assert_eq!(items.buy_price("FelixFelicis"), before.0, "the shop price itself is unchanged");
        cat.potions.get_mut("FelixFelicis").unwrap().yield_qty = 3;
        items.price_brews(&cat, &v);
        assert_eq!(items.exchange_base("FelixFelicis"), 17, "50 g a brew of 3 bottles, rounded up");
    }

    /// A miniature of HL's tables for the challenge rewards: an appearance piece (`GearAesthetic`, Legendary, HL
    /// 0 / 0, as `Face_011_Legendary`), a stated Legendary (HL 500 / 200) and a stated Common.
    fn aesthetic_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE GearItems (GearID TEXT, SlotID TEXT, GearAppearanceID TEXT);
             INSERT INTO ItemDefinition VALUES ('Face_011_Legendary', 0, 0, 1, 'GearAesthetic', 'Legendary'),
               ('Back_010_Legendary', 500, 200, 1, 'GearStated', 'Legendary'), ('Face_002_Common', 165, 60, 1, 'GearStated', 'Common');
             INSERT INTO GearItems VALUES ('Face_011_Legendary', 'Face', 'GA_Face_011'), ('Back_010_Legendary', 'Back', 'GA_Back_010'), ('Face_002_Common', 'Face', 'GA_Face_002');",
        )
        .unwrap();
        c
    }

    /// rc124 (owner: challenge rewards have powers): HL's appearance piece wears at its HL `RarityTier`, the same as a
    /// stated piece of that rarity (gear power, Loom, bind on equip); shops neither stock it nor pay more for it.
    #[test]
    fn appearance_rewards_wear_at_their_hl_rarity() {
        let c = aesthetic_db();
        let cat = GearCatalog::load(&c);
        assert_eq!(cat.rarity_of("Face_011_Legendary"), Rarity::Legendary);
        assert_eq!(cat.rarity_of("Face_011_Legendary"), cat.rarity_of("Back_010_Legendary"));
        let (mut gp, mut look) = (GearPower::default(), Appearance::default());
        let mut inv = Inventory::default();
        inv.add("Face_002_Common", 1);
        inv.add("Face_011_Legendary", 1);
        assert!(equip_stack(&cat, &mut inv, &mut gp, &mut look, "Face_002_Common"));
        assert_eq!((gp.offence_pct, gp.defence_pct), (1.0, 1.0), "Common: its fixed roll 1/1");
        assert!(equip_stack(&cat, &mut inv, &mut gp, &mut look, "Face_011_Legendary"));
        assert_eq!((gp.offence_pct, gp.defence_pct), (6.0, 6.0), "rc167: a plain Legendary wears its fixed 6/6, the Common came off");
        assert_eq!(inv.qty("Face_002_Common"), 1);
        assert!(inv.gear.iter().any(|g| g.id == "Face_011_Legendary" && g.worn && g.bound), "Legendary binds when worn");
        let mut again = GearPower::default();
        recompute_power(&cat, &inv, &mut again);
        assert_eq!(again, gp, "a relog recomputes the same power");
        let loom = crate::economy::loom::LoomCatalog::for_test(vec![((Rarity::Legendary, shared::crafts::GearStat::Offence, 1), vec![("Phoenix_Byproduct", 1)])], vec![]);
        assert!(crate::economy::loom::pieces(&loom, &cat, &inv).iter().any(|p| p.id == "Face_011_Legendary"), "the Loom works it as Legendary");
        let items = ItemCatalog::load_with(&c, crate::economy::Switches::ON);
        assert_eq!((items.buy_price("Face_011_Legendary"), items.sell_price("Face_011_Legendary")), (2, Some(1)), "shop prices unchanged");
        assert_eq!(items.exchange_base("Face_011_Legendary"), items.buy_price("Back_010_Legendary"), "Exchange base: stated Legendary");
        assert_eq!(crate::economy::exchange::band(items.exchange_base("Face_011_Legendary")), (25, 400));
        assert_eq!(items.exchange_base("Face_002_Common"), items.buy_price("Face_002_Common"), "stated gear keeps its price");
    }

    /// rc124: an unworn appearance piece changes hands in the trade window and on the Exchange (listed in the
    /// band, bought by another account, delivered by owl), and wears for the buyer with the same power.
    #[test]
    fn appearance_rewards_trade_with_their_power() {
        use crate::economy::exchange::{Market, Order, band, carry_refusal, take_escrow};
        use shared::exchange::Side;
        let c = aesthetic_db();
        let (cat, items) = (GearCatalog::load(&c), ItemCatalog::load_with(&c, crate::economy::Switches::ON));
        let piece = "Face_011_Legendary";
        let ok = |i: &str| crate::trade::Untradeable::default().allows(i, crate::economy::Switches::ON);
        assert!(ok(piece));
        // The trade window.
        let mut a = Inventory { money: 0, items: crate::trade::stacks(&[(piece, 1)]), ..default() };
        let mut b = Inventory { money: 0, ..default() };
        let give = shared::trade::Offer { items: crate::trade::stacks(&[(piece, 1)]), gold: 0 };
        assert_eq!(crate::trade::settle(&mut a, &mut b, &give, &shared::trade::Offer::default(), ok), Ok(()));
        assert_eq!((a.qty(piece), b.qty(piece)), (0, 1));
        // The Exchange: b lists it at 60 g (inside 25-400), a buys it.
        let (lo, hi) = band(items.exchange_base(piece));
        assert!(lo <= 60 && 60 <= hi);
        let mut m = Market::default();
        m.loaded = true;
        assert_eq!(m.check(2, Side::Sell, piece, 1, 60, items.exchange_base(piece)), Ok(()));
        assert_eq!(carry_refusal(&b, Side::Sell, piece, 1), None);
        b.money = 5;
        let fee = take_escrow(&mut b, Side::Sell, piece, 1, 60, 0).unwrap();
        assert_eq!(b.qty(piece), 0, "in escrow");
        let mut n = 0;
        let mut mint = || {
            n += 1;
            n
        };
        let order = |id: i64, account: i64, side: Side| Order { id, account, character: account * 10, name: format!("p{account}"), side, item: piece.into(), price: 60, qty: 1, open: 1, fee, placed_at: 0, expires_at: 1000 };
        m.place(order(1, 2, Side::Sell), 50, 0, 120, &mut mint);
        a.money = 70;
        take_escrow(&mut a, Side::Buy, piece, 1, 60, 0).unwrap();
        let fill = m.place(order(2, 1, Side::Buy), 50, 1, 120, &mut mint);
        assert_eq!(fill.filled, 1);
        let letter = fill.commit.letters.iter().find(|l| l.recipient_id == 10).expect("the buyer's owl");
        assert_eq!(letter.items, vec![(piece.to_string(), 1)]);
        for (i, q) in &letter.items {
            a.add(i, *q);
        }
        // The buyer wears it: Legendary power, now bound to the buyer (no stack left to list again).
        let (mut gp, mut look) = (GearPower::default(), Appearance::default());
        assert!(equip_stack(&cat, &mut a, &mut gp, &mut look, piece));
        assert_eq!((gp.offence_pct, gp.defence_pct), (6.0, 6.0));
        assert_eq!(carry_refusal(&a, Side::Sell, piece, 1), Some("you don't carry that many"), "worn: bound");
    }

    /// rc167: a rolled piece is a plain stack: the trade window, a Market Day stall, the Exchange and an owl move it with
    /// its roll; HL data (slot, rarity, appearance, prices, band) is its GearID's; worn, it adds its own roll. Pieces
    /// granted before rolls (plain ids, no migration) wear their rarity's fixed roll.
    #[test]
    fn rolled_gear_trades_and_keeps_its_roll() {
        use crate::economy::exchange::{Market, Order, band, take_escrow};
        use shared::exchange::Side;
        let c = aesthetic_db();
        let (cat, items) = (GearCatalog::load(&c), ItemCatalog::load_with(&c, crate::economy::Switches::ON));
        let piece = "Face_002_Common~2.1";
        assert_eq!((cat.slot_of(piece), cat.rarity_of(piece), cat.roll_of(piece)), (Some(GearSlot::Face), Rarity::Common, (2, 1)));
        assert_eq!(cat.appearance_id(piece), cat.appearance_id("Face_002_Common"));
        assert_eq!((items.buy_price(piece), items.sell_price(piece), items.exchange_base(piece)), (items.buy_price("Face_002_Common"), items.sell_price("Face_002_Common"), items.exchange_base("Face_002_Common")));
        // Trade window.
        let ok = |i: &str| crate::trade::Untradeable::default().allows(i, crate::economy::Switches::ON);
        assert!(ok(piece));
        let mut a = Inventory { money: 0, items: crate::trade::stacks(&[(piece, 1), ("Face_002_Common~0.2", 1)]), ..default() };
        let mut b = Inventory { money: 200, ..default() };
        let give = shared::trade::Offer { items: crate::trade::stacks(&[(piece, 1)]), gold: 0 };
        assert_eq!(crate::trade::settle(&mut a, &mut b, &give, &shared::trade::Offer::default(), ok), Ok(()));
        assert_eq!((b.qty(piece), a.qty("Face_002_Common~0.2")), (1, 1), "the roll moved with it; the other roll stayed apart");
        // A Market Day stall: listed at its GearID's band, sold with its roll.
        let mut lines = vec![];
        let (lo, hi) = band(items.exchange_base(piece));
        assert!(crate::worldloop::stalls::list(&mut lines, piece, 1, lo, (lo, hi)).is_ok());
        let mut line = lines[0].clone();
        let mut c2 = Inventory { money: 500, ..default() };
        assert!(crate::worldloop::stalls::sell(&mut b, &mut c2, &mut line, 1, 25).is_ok());
        assert_eq!((b.qty(piece), c2.qty(piece)), (0, 1));
        // The Exchange and the owl: the letter carries the rolled id.
        let mut m = Market::default();
        m.loaded = true;
        let price = (lo + hi) / 2;
        assert_eq!(m.check(2, Side::Sell, piece, 1, price, items.exchange_base(piece)), Ok(()));
        c2.money = 50;
        let fee = take_escrow(&mut c2, Side::Sell, piece, 1, price, 0).unwrap();
        let mut n = 0;
        let mut mint = || {
            n += 1;
            n
        };
        let order = |id: i64, account: i64, side: Side| Order { id, account, character: account * 10, name: format!("p{account}"), side, item: piece.into(), price, qty: 1, open: 1, fee, placed_at: 0, expires_at: 1000 };
        m.place(order(1, 2, Side::Sell), 50, 0, 120, &mut mint);
        let mut d = Inventory { money: 500, ..default() };
        take_escrow(&mut d, Side::Buy, piece, 1, price, 0).unwrap();
        let fill = m.place(order(2, 1, Side::Buy), 50, 1, 120, &mut mint);
        assert_eq!(fill.filled, 1);
        let letter = fill.commit.letters.iter().find(|l| l.recipient_id == 10).expect("the buyer's owl");
        assert_eq!(letter.items, vec![(piece.to_string(), 1)]);
        for (i, q) in &letter.items {
            d.add(i, *q);
        }
        // Worn: its own roll. A plain piece (granted before rolls): its rarity's fixed roll.
        let (mut gp, mut look) = (GearPower::default(), Appearance::default());
        assert!(equip_stack(&cat, &mut d, &mut gp, &mut look, piece));
        assert_eq!((gp.defence_pct, gp.offence_pct), (2.0, 1.0));
        assert_eq!(d.equipped[GearSlot::Face as usize].as_deref(), Some(piece));
        let mut old = Inventory { items: crate::trade::stacks(&[("Face_011_Legendary", 1)]), ..default() };
        assert!(equip_stack(&cat, &mut old, &mut gp, &mut look, "Face_011_Legendary"));
        assert_eq!((gp.defence_pct, gp.offence_pct), (6.0, 6.0), "a Legendary from before rolls keeps working: 6/6, no clawback");
    }

    /// rc108 (`shops.brew_cost_floor`): a shop line of a potion priced under its ingredients is raised to them (a
    /// bottle, rounded up); a potion already above them, and one with an ingredient no shop sells, keep their price.
    #[test]
    fn brew_lines_cost_their_ingredients() {
        use crate::gathering::{CraftCatalog, PotionRow};
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, EconomyValue INTEGER, SellPrice INTEGER, Sellable INTEGER, ItemType TEXT, RarityTier TEXT);
             CREATE TABLE LootCategories (CategoryID TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT);
             CREATE TABLE VendorStocks (VendorID TEXT, ContainerID TEXT);
             INSERT INTO VendorStocks VALUES ('PercivalPippin','VEND_A'), ('Arn','VEND_B');
             INSERT INTO LootCategories VALUES ('VEND_A'), ('VEND_B');
             INSERT INTO LootContainerContents VALUES ('VEND_A','ITEM_Leaf'), ('VEND_A','ITEM_Horn'), ('VEND_A','ITEM_WoundCleaning'), ('VEND_B','ITEM_WoundCleaning'), ('VEND_A','ITEM_Edurus'), ('VEND_A','ITEM_Odd');
             INSERT INTO ItemDefinition VALUES ('Leaf', 50, 5, 1, 'Ingredient', ''), ('Horn', 100, 5, 1, 'Ingredient', ''), ('Rare', 100, 5, 1, 'Ingredient', ''),
               ('WoundCleaning', 100, 5, 1, 'PotionUsable', ''), ('Edurus', 300, 5, 1, 'PotionUsable', ''), ('Odd', 0, 0, 1, 'PotionUsable', '');",
        )
        .unwrap();
        let items = ItemCatalog::load_with(&c, crate::economy::Switches::ON);
        let mut v = VendorCatalogRes::load(&c, &items);
        let mut cat = CraftCatalog::default();
        let row = |id: &str, ing: &[(&str, u32)], y: u32| PotionRow { id: id.into(), ingredients: ing.iter().map(|(i, q)| (i.to_string(), *q)).collect(), brew_s: 30, yield_qty: y, recipe_item: None };
        cat.potions.insert("WoundCleaning".into(), row("WoundCleaning", &[("Leaf", 1), ("Horn", 1)], 1));
        cat.potions.insert("Edurus".into(), row("Edurus", &[("Leaf", 1)], 1));
        cat.potions.insert("Odd".into(), row("Odd", &[("Leaf", 1), ("Rare", 1)], 1));
        let before = (v.price("PercivalPippin", "WoundCleaning"), v.price("PercivalPippin", "Edurus"), v.price("PercivalPippin", "Odd"));
        assert_eq!(before.0, Some(20));
        assert_eq!(v.price_brew_lines(&cat), 2, "both shops' Wiggenweld");
        assert_eq!((v.price("PercivalPippin", "WoundCleaning"), v.price("Arn", "WoundCleaning")), (Some(30), Some(30)), "10 + 20 g of ingredients");
        assert_eq!((v.price("PercivalPippin", "Edurus"), v.price("PercivalPippin", "Odd")), (before.1, before.2), "already above them / an unsold ingredient");
        assert!(!shop_tuning::BREW_COST_FLOOR.get(), "off by default");
    }

    /// Stream G against the player's real HL data, when this machine has it (skipped otherwise).
    #[test]
    fn hl_shops_have_stock() {
        let Some(home) = shared::paths::openhl_home() else { return };
        let Some(db) = std::fs::read_dir(home.join("cache")).ok().into_iter().flatten().flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()) else { return };
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let cat = ItemCatalog::load(&c);
        let v = VendorCatalogRes::load(&c, &cat);
        let n = |id: &str| v.find(id).map_or(0, |d| d.lines.len());
        println!("Tomes {} Ollivander {} Gladrags {} Spintwitches {}", n("ThomasBrown"), n("GerboldOllivander"), n("AugustusHill"), n("AlbieWeekes"));
        // rc147: Tomes and Scrolls' HL stock is its 18 decor recipes, off the shelf while the Room's decor is.
        if cat.closed_decor_recipe("Recipe_Transfiguration_Sanc_HoppingPot") {
            assert_eq!(n("ThomasBrown"), 0, "Tomes and Scrolls: decor recipes only");
        } else {
            assert!(n("ThomasBrown") >= 10, "Tomes and Scrolls");
        }
        assert!(n("GerboldOllivander") >= 30, "Ollivanders");
        assert!(n("AugustusHill") > 10, "Gladrags");
        assert!(v.find("AlbieWeekes").unwrap().lines.iter().any(|l| shared::brooms::broom_id(&l.item_id).is_some()), "Spintwitches sells brooms");
        assert!(v.find("AlbieWeekes").unwrap().lines.iter().any(|l| shared::brooms::upgrade_tier(&l.item_id).is_some()), "and HL's broom upgrades");
    }

    /// Beast-loop pass: against the player's real HL data (skipped without it), Penny sells HL's Creature Feed at
    /// `vivarium.npc_feed_price` (HL prices it 0: the 2 g floor before), dearer than a Mallowsweet seed's share
    /// (HL 40 g a seed for 3 harvests of 5), and no shop buys it back.
    #[test]
    fn pennys_feed_is_a_fallback() {
        let Some(home) = shared::paths::openhl_home() else { return };
        let Some(db) = std::fs::read_dir(home.join("cache")).ok().into_iter().flatten().flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()) else { return };
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let items = ItemCatalog::load(&c);
        let v = VendorCatalogRes::load(&c, &items);
        assert_eq!(items.buy_price(crate::vivarium::NPC_FEED), 2, "HL's 0 on the floor");
        assert_eq!(v.stockists(crate::vivarium::NPC_FEED), [("Penny".to_owned(), crate::vivarium::NPC_FEED_PRICE.get())]);
        assert!(crate::vivarium::NPC_FEED_PRICE.get() > items.buy_price("Mallowsweet_Seed").div_ceil(15), "dearer than growing it");
        assert_eq!(items.sell_price(crate::vivarium::NPC_FEED), None, "never sold back");
        assert!(!items.is_living(crate::vivarium::NPC_FEED), "a fixed line");
    }

    /// rc82 (Room closed): against the player's real HL data (skipped without it), every potion ingredient and
    /// seed is sold by a shopkeeper who stands somewhere (HL `Registry` "Vendor", or a vendor activity in
    /// `Schedule_Overland`), and every item the launch board, the house projects and the Year 1-2
    /// assignments ask for comes from such a shop, a brew of such goods or a seed such a shop sells.
    #[test]
    fn every_launch_craft_has_a_source() {
        let Some(home) = shared::paths::openhl_home() else { return };
        let Some(db) = std::fs::read_dir(home.join("cache")).ok().into_iter().flatten().flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()) else { return };
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let v = VendorCatalogRes::load(&c, &ItemCatalog::load(&c));
        let col = |sql: &str| -> Vec<String> { c.prepare(sql).unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().filter_map(Result::ok).collect() };
        let mut keepers: std::collections::HashSet<String> = col("SELECT RegistryID FROM Registry WHERE SubtypeID = 'Vendor'").into_iter().collect();
        if hl_shopkeepers() {
            keepers.extend(col("SELECT CharacterID FROM Schedule_Overland WHERE ActivityID LIKE '%Vendor%'"));
        }
        let sold = |item: &str| v.0.iter().filter(|d| keepers.contains(&d.id) && d.lines.iter().any(|l| l.item_id == item)).map(|d| d.id.clone()).collect::<Vec<_>>();
        let mut potions: HashMap<String, Vec<String>> = HashMap::new();
        for (p, i) in c.prepare("SELECT PotionID, Ingredient1, Ingredient2, Ingredient3 FROM PotionDefinition").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, [r.get::<_, Option<String>>(1)?, r.get(2)?, r.get(3)?]))).unwrap().filter_map(Result::ok) {
            potions.insert(p, i.into_iter().flatten().collect());
        }
        let seeds: HashMap<String, String> = c.prepare("SELECT p.Plant_Product, i.ItemID FROM PlantDefinition p JOIN ItemDefinition i ON i.LockID = p.Plant_LockID AND i.ItemType = 'Recipe_Plant'").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap().filter_map(Result::ok).collect();
        let source = |item: &str| -> Option<String> {
            if let Some(s) = sold(item).first() {
                return Some(format!("shop {s}"));
            }
            if let Some(ins) = potions.get(item).filter(|ins| ins.iter().all(|i| !sold(i).is_empty())) {
                return Some(format!("brew {ins:?}"));
            }
            seeds.get(item).filter(|s| !sold(s).is_empty()).map(|s| format!("grow {s}"))
        };
        let mut missing = vec![];
        for i in potions.values().flatten().chain(seeds.values()) {
            if sold(i).is_empty() {
                missing.push(format!("{i}: no shop"));
            }
        }
        let board = crate::quests::commissions::COMMISSIONS_ROOM_CLOSED.get();
        let wanted: Vec<String> = board
            .split(',')
            .filter_map(|r| r.split(':').nth(1).map(str::to_owned))
            .chain(crate::school::house::parse_projects(&crate::school::house::PROJECTS.get()).into_iter().flat_map(|p| p.needs.into_iter().map(|n| n.0)))
            .chain(["WoundCleaning", "Maxima", "Edurus", "AMFillPotion", "AutoDamagePotion", "InvisibilityPotion", "FelixFelicis", "Mandrake_Byproduct", "VenomousTentacula_Byproduct", "ChompingCabbage_Byproduct"].map(str::to_owned))
            .collect();
        for i in &wanted {
            match source(i) {
                Some(s) => println!("{i}: {s}"),
                None => missing.push(format!("{i}: no launch source")),
            }
        }
        println!("Dittany_Byproduct sold by {:?}; Dittany_Seed by {:?}", sold("Dittany_Byproduct"), sold("Dittany_Seed"));
        assert!(missing.is_empty(), "{missing:?}");
        assert!(sold("Dittany_Byproduct").iter().any(|s| s == "TimothyTeasdale"), "The Magic Neep sells Dittany (HL's VEND_TimothyTeasdale)");
        // Every line is HL's own spelling of the id (Arn's stock row says `Mandrake_ByProduct`).
        let odd: Vec<String> = v.0.iter().flat_map(|d| d.lines.iter()).filter(|l| l.item_id != FLOO_POWDER_ID).filter(|l| c.query_row("SELECT 1 FROM ItemDefinition WHERE ItemID = ?1 COLLATE BINARY", [&l.item_id], |_| Ok(())).is_err()).map(|l| l.item_id.clone()).collect();
        assert_eq!(odd.is_empty(), shared::social::env_on("OPENHL_STOCK_CANONICAL_IDS"), "{odd:?}");
        assert!(sold("Mandrake_Byproduct").iter().any(|s| s == "Arn") || !hl_shopkeepers() || !shared::social::env_on("OPENHL_STOCK_CANONICAL_IDS"));
    }
    /// RC63 (RC62 gate: group loot turns unverified live, the bots never landed a kill): through the
    /// real `drain_enemy_loot` in a World, four drops credited to Ada go round Ada and Ben (both at
    /// the fight in a study group) into their bags; Cal (200 m off) and a solo kill are untouched.
    #[test]
    fn group_drops_land_in_turn_in_the_mates_bags() {
        use shared::combat::PlayerId;
        let _g = crate::groups::lock_published();
        crate::groups::publish_for_test(&[(1, 77, vec![2, 3]), (2, 77, vec![1, 3]), (3, 77, vec![1, 2])]);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(GearCatalog::for_test(&[])).add_systems(Update, drain_enemy_loot);
        let sp = |id: u64| ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None };
        let body = |app: &mut App, id: u64, x: f32| app.world_mut().spawn((PlayerId(id), Inventory::default(), shared::inventory::GearPower::default(), sp(id), Position(Vec3::new(x, 0.0, 0.0)), PlayerWorld::Overland)).id();
        let (ada, ben, cal, dot) = (body(&mut app, 1, 0.0), body(&mut app, 2, 5.0), body(&mut app, 3, 200.0), body(&mut app, 9, 0.0));
        let drop = |credit: u64| crate::enemies::LootDrop { enemy: "SpiderVenomous".into(), kind: "spider".into(), level: 1, items: vec!["Spider_Fang".into()], feet: Vec3::ZERO, credit, instance: 0, world: PlayerWorld::Overland };
        app.insert_resource(crate::enemies::LootDrops((0..4).map(|_| drop(1)).chain([drop(9)]).collect()));
        app.update();
        let fangs = |app: &App, e: Entity| app.world().get::<Inventory>(e).unwrap().qty("Spider_Fang");
        let got = (fangs(&app, ada), fangs(&app, ben), fangs(&app, cal), fangs(&app, dot));
        crate::groups::publish_for_test(&[]);
        if crate::groups::switches().loot_turns {
            assert_eq!(got, (2, 2, 0, 1), "Ada's kills go round Ada and Ben; Cal is too far; Dot is solo");
        } else {
            assert_eq!(got, (4, 0, 0, 1), "OPENHL_GROUP_LOOT_TURNS=0: the last hit takes it");
        }
    }

    /// rc127 (`combat.byproduct_drop_chance`): 1 (the default) keeps every kill's drop, as HL; below 1 that share
    /// of kills drops, the same kill always rolling the same.
    #[test]
    fn drop_chance_scales_kill_drops() {
        use crate::combat::keeps_drop;
        assert_eq!(crate::combat::tuning::BYPRODUCT_DROP_CHANCE.get(), 1.0, "HL's one a kill by default");
        let kill = |n: u64| crate::enemies::LootDrop { enemy: "WolfPack".into(), kind: "wolf".into(), level: 5, items: vec!["Wolf_Byproduct".into()], feet: Vec3::new(n as f32 * 0.37, 0.0, -(n as f32) * 1.3), credit: 1, instance: 4_000_000 + n, world: PlayerWorld::Overland };
        let kept = |chance: f32| (0..10_000u64).filter(|n| keeps_drop(chance, drop_seed(&kill(*n), 0))).count();
        assert_eq!(kept(1.0), 10_000);
        assert_eq!(kept(0.0), 0);
        let half = kept(0.5);
        assert!((4_800..=5_200).contains(&half), "{half} of 10,000 at 0.5");
        assert!((2_300..=2_700).contains(&kept(0.25)));
        assert_eq!(keeps_drop(0.5, drop_seed(&kill(7), 0)), keeps_drop(0.5, drop_seed(&kill(7), 0)), "deterministic");
        assert_ne!(drop_seed(&kill(7), 0), drop_seed(&kill(7), 1), "each of a kill's drops rolls on its own");
    }
}
