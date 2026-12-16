//! Gear / inventory / vendors / potions (roadmap item 7, docs/design/gear-inventory.md):
//! what both sides need to know about a player's carried and worn items, and the curated
//! consumable table (the same posture as `combat::SPELLS`: HL's own ids, our own numbers).
//!
//! Item identity on the wire is HL's own string id (`ItemDefinition.ItemID` for consumables
//! and materials, `GearItems.GearID` for gear) — not interned into a compact catalog id like
//! `appearance::Appearance` does, because inventory messages are rare (on a change, not per
//! tick) and both client and server already open the player's own `PhoenixGameData.sqlite`
//! directly (same posture as `population.rs` / the client's `loot.rs`), so neither side needs
//! the other to carry display data over the wire.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Rarity and gear power
// ---------------------------------------------------------------------------

/// HL `ItemDefinition.RarityTier` / `GearItems` id suffix (`_Basic`, `_Common`...). `Default`/
/// `NULL` rows (plain materials, not gear) collapse to [`Rarity::Basic`].
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Rarity {
    #[default]
    Basic,
    Common,
    Rare,
    Epic,
    Legendary,
}

impl Rarity {
    pub fn from_db(s: &str) -> Rarity {
        match s {
            "Common" => Rarity::Common,
            "Rare" => Rarity::Rare,
            "Epic" => Rarity::Epic,
            "Legendary" => Rarity::Legendary,
            _ => Rarity::Basic,
        }
    }

    /// A worn piece of this rarity's total offence+defence contribution (ours: a flat
    /// per-tier number standing in for HL's full power-level/identification/trait system
    /// (`GearPowerStats`, `GearGeneration`, `GearAbilityDefinition` — far deeper than a
    /// PvP-balance table needs; see docs/design/gear-inventory.md "Simplifications"). Split
    /// evenly between offence and defence by [`crate::inventory::GearPower::add`].
    pub fn stat_pct(self) -> f32 {
        match self {
            Rarity::Basic => 0.0,
            Rarity::Common => 2.0,
            Rarity::Rare => 5.0,
            Rarity::Epic => 9.0,
            Rarity::Legendary => 14.0,
        }
    }

    /// rc167: the (defence, damage) % a piece with no roll on its id wears (shop stock, and every piece granted
    /// before rolls existed): a modest fixed roll per rarity, below a dropped piece's average.
    pub fn plain_roll(self) -> (u8, u8) {
        let v = match self {
            Rarity::Basic => 0,
            Rarity::Common => 1,
            Rarity::Rare => 2,
            Rarity::Epic => 4,
            Rarity::Legendary => 6,
        };
        (v, v)
    }

    pub fn name(self) -> &'static str {
        match self {
            Rarity::Basic => "Basic",
            Rarity::Common => "Common",
            Rarity::Rare => "Rare",
            Rarity::Epic => "Epic",
            Rarity::Legendary => "Legendary",
        }
    }

    /// UI colour (HL's rarity colour language, close enough for our plain-text lists).
    pub fn color(self) -> [f32; 3] {
        match self {
            Rarity::Basic => [0.75, 0.75, 0.75],
            Rarity::Common => [0.6, 0.85, 0.5],
            Rarity::Rare => [0.4, 0.65, 1.0],
            Rarity::Epic => [0.72, 0.45, 0.95],
            Rarity::Legendary => [1.0, 0.72, 0.25],
        }
    }
}

/// Server-only cache of a player's total gear bonus (recomputed on equip/unequip from the
/// [`Rarity`] of everything worn — `server::inventory::recompute_power`), read by
/// `server::combat` when it applies a hit. Not replicated: only the resulting (already
/// scaled) damage numbers ever reach a client.
#[derive(Component, Clone, Copy, Debug, PartialEq, Default)]
pub struct GearPower {
    pub offence_pct: f32,
    pub defence_pct: f32,
    /// The character's attribute percentages (`crate::bloodline`; kept by `server::school`, not by gear):
    /// Dark Arts, Charms, Defence, Transfiguration.
    pub attrs: AttrPower,
}

/// The combat side of a character's attributes, in percent each.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct AttrPower {
    pub dark_arts: f32,
    pub charms: f32,
    pub defence: f32,
    pub transfiguration: f32,
}

impl GearPower {
    /// rc167: one worn piece's roll ([`gear_roll`]): its defence and damage %.
    pub fn add(&mut self, (defence, damage): (u8, u8)) {
        self.offence_pct += damage as f32;
        self.defence_pct += defence as f32;
    }

    /// Outgoing damage scale from this caster's gear (+ an active Maxima-equivalent potion
    /// buff, applied by the caller — see `server::combat::resolve_hit`).
    pub fn offence_mul(&self, potion_buff: bool) -> f32 {
        1.0 + (self.offence_pct + if potion_buff { crate::combat::POTION_BUFF_PCT.get() } else { 0.0 }) / 100.0
    }

    /// [`Self::offence_mul`] for `spell`: the caster's attribute for that kind of spell on top.
    pub fn offence_for(&self, spell: crate::combat::Spell, potion_buff: bool) -> f32 {
        let attr = match crate::bloodline::damage_attr(spell) {
            Some(crate::bloodline::Attr::DarkArts) => self.attrs.dark_arts,
            Some(_) => self.attrs.charms,
            None => 0.0,
        };
        self.offence_mul(potion_buff) * (1.0 + attr / 100.0)
    }

    /// A spell's cooldown after the caster's Transfiguration (control spells only).
    pub fn cooldown_mul(&self, spell: crate::combat::Spell) -> f32 {
        if crate::combat::category(spell) == crate::combat::SpellCategory::Control { 1.0 - self.attrs.transfiguration / 100.0 } else { 1.0 }
    }

    /// Incoming damage scale (capped: gear + a potion buff can never make a player immune), the
    /// Defence attribute on top.
    pub fn defence_mul(&self, potion_buff: bool) -> f32 {
        (1.0 - (self.defence_pct + if potion_buff { crate::combat::POTION_BUFF_PCT.get() } else { 0.0 }) / 100.0).max(0.25) * (1.0 - self.attrs.defence / 100.0)
    }
}

// ---------------------------------------------------------------------------
// Items
// ---------------------------------------------------------------------------

/// One carried stack: `id` is a `GearItems.GearID` (gear) or `ItemDefinition.ItemID`
/// (consumable / material); either way both sides resolve its name/rarity/price locally.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ItemStack {
    pub id: String,
    pub qty: u32,
}

/// Economy Stage F (docs/design/economy.md §5.3): one piece of gear with its own state. Plain gear
/// stays a stack in [`InventorySync::items`]; a piece becomes an instance when the Enchanted Loom
/// upgrades it or when it binds on equip (Epic and Legendary, progression.md §6.5). Instances never
/// enter a stack, so the trade window, Owl Post, the Exchange, the bank and the shops (all
/// stack-based) can't move them: bound gear stays with its character.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct GearInst {
    /// Server-unique instance id.
    pub iid: u64,
    /// HL `GearItems.GearID`.
    pub id: String,
    /// Loom upgrade levels 0..=3 (HL `GearStatUpgrade.StatType` 0 = offence, 1 = defence).
    pub off: u8,
    pub def: u8,
    /// HL `GearTraitRecipeDefinition.GearAbility` woven in (e.g. `Gear_Armor_Troll_2`).
    pub trait_id: Option<String>,
    pub bound: bool,
    /// Worn in its slot (the slot's `InventorySync::equipped` entry names the same `GearID`).
    pub worn: bool,
}

/// Galleons (HL's currency; knuts/sickles are collapsed into this one integer on grant —
/// `server::inventory::loot_table::money_from_token`).
pub type Money = u32;

// ---------------------------------------------------------------------------
// Messages (all on `shared::net::ReliableChannel`)
// ---------------------------------------------------------------------------

/// Server → owner, whenever the inventory changes (login, loot, equip, trade, use).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct InventorySync {
    pub money: Money,
    pub items: Vec<ItemStack>,
    /// Per [`GearSlot::ALL`]: the equipped `GearID`, if any.
    pub equipped: [Option<String>; 6],
    /// Economy Stage F (appended, protocol 0036): gear instances, carried and worn.
    pub gear: Vec<GearInst>,
}

/// Client → server (economy Stage F): wear a gear instance ([`GearInst::iid`]).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EquipGear(pub u64);

/// Client → server: equip a carried gear item (its slot comes from `GearItems.SlotID`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct EquipItem(pub String);

/// Client → server: bare a slot (the piece returns to the carried list).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnequipSlot(pub u8);

/// Client → server: consume a potion / usable plant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UseItem(pub String);

/// Server → caller: the use was applied or refused (cooldown, not carried, not usable).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UseResult {
    pub item_id: String,
    pub ok: bool,
    pub reason: String,
}

/// Client → server: list every known vendor (no physical placement yet — see
/// docs/design/gear-inventory.md "Simplifications" — so this is a global browser, not a
/// proximity check against a shopkeeper NPC).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct VendorListRequest;

/// One vendor's catalog line: an item id, its buy price, and how many are in stock
/// (`u32::MAX` = unlimited — most of HL's shop stock is).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VendorLine {
    pub item_id: String,
    pub price: Money,
    pub stock: u32,
}

/// Server → client: every vendor's id + display name (from `CharacterDefinition` /
/// `VendorStocks`), once.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct VendorList(pub Vec<(String, String)>);

/// Client → server: open one vendor's stock list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VendorOpen(pub String);

/// rc168-gather: the [`VendorOpen`] id the Owl Post page sends to sell by owl: the server opens the shop that stocks
/// the most valuable goods carried and answers with its real id (`server::owlpost::SHOP_SALES`).
pub const OWL_SHOP_ID: &str = "owl";

/// Server → client: a vendor's current stock, or a refusal (shopkeeper NPCs, 2026-10-02:
/// `VendorOpen`/`BuyItem`/`SellItem` now require standing near the shopkeeper — `server::inventory`'s
/// `near_vendor`). `lines` is empty and `ok` is false when refused (`reason` e.g. "too far away");
/// the client shows `reason` instead of "this shop has nothing for sale".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VendorCatalog {
    pub vendor_id: String,
    pub lines: Vec<VendorLine>,
    pub ok: bool,
    pub reason: String,
}

/// Client → server: buy `qty` of `item_id` from `vendor_id` (its last-opened catalog).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BuyItem {
    pub vendor_id: String,
    pub item_id: String,
    pub qty: u32,
}

/// Client → server: sell `qty` of a carried `item_id` (HL `ItemDefinition.SellPrice`; gear
/// not `Sellable` or materials with no price are refused).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SellItem {
    pub item_id: String,
    pub qty: u32,
}

/// Server → client: a buy/sell outcome.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TradeResult {
    pub ok: bool,
    pub reason: String,
}

// ---------------------------------------------------------------------------
// Curated consumables (potions + usable plants) — ours, like `combat::SPELLS`
// ---------------------------------------------------------------------------

/// What a consumable does (applied directly to `Vitals`/`CombatState` server-side).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConsumeEffect {
    Heal(f32),
    /// Sets [`crate::combat::CombatState::buff_defence_until`].
    BuffDefence { secs: f32 },
    /// Sets [`crate::combat::CombatState::buff_offence_until`].
    BuffOffence { secs: f32 },
    /// Sets [`crate::combat::CombatState::stealth_until`] (same as the Disillusionment spell).
    Stealth { secs: f32 },
    /// A short-range AoE stun centred on the user (HL: throwing a Mandrake).
    ThrowStun { radius: f32, secs: f32, damage: f32 },
    /// Focus Potion (`AMFillPotion`): spell cooldowns shortened (docs/design/potions-gathering.md).
    Focus { secs: f32 },
    /// Thunderbrew (`AutoDamagePotion`): a storm around the drinker stuns and damages enemies.
    Thunderbrew { secs: f32 },
    /// Felix Felicis: luck (ours: an extra unit from every harvest while it lasts).
    Felix { secs: f32 },
    /// A thrown combat plant that keeps attacking enemies near where it lands (Chinese Chomping
    /// Cabbage bites, Venomous Tentacula spits).
    PlantTurret { secs: f32, radius: f32, period: f32, damage: f32, stun: f32 },
    /// Floo Powder (docs/design/floo-map.md "Economy"): never actually applied — carrying it in
    /// [`CONSUMABLES`] only buys it the shared name/icon/listing machinery every other item gets.
    /// `server::inventory::handle_use` refuses a direct `UseItem` on it before this would ever be
    /// matched: it's spent automatically, one per trip, by `server::floo::receive_requests`.
    FlooPowder,
}

pub struct ConsumableDef {
    /// HL `ItemDefinition.ItemID`.
    pub id: &'static str,
    pub name: &'static str,
    pub cooldown: f32,
    pub effect: ConsumeEffect,
}

/// HL names these by fan-facing potion names; `id` is the DB's actual `ItemDefinition.ItemID`
/// (confirmed live: `ItemType = 'PotionUsable'`) or a plant byproduct id (`PlantDefinition`).
/// Durations are HL's `RPGAbilityDurationDefinition` (Edurus / Maxima 20 s, Focus 15 s,
/// Thunderbrew 30 s, Felix Felicis 48 min; Invisibility 4 s base / 10 s with HL's talent — we have
/// no talents, so the talented number); heal amounts, cooldowns and plant numbers are ours
/// (HL keeps those in ability blueprints). docs/design/potions-gathering.md.
pub static CONSUMABLES: &[ConsumableDef] = &[
    WIGGENWELD,
    EDURUS,
    MAXIMA,
    INVISIBILITY,
    FOCUS,
    THUNDERBREW,
    FELIX,
    ConsumableDef { id: "Mandrake_Byproduct", name: "Mandrake", cooldown: 15.0, effect: ConsumeEffect::ThrowStun { radius: 4.0, secs: 2.0, damage: 10.0 } },
    ConsumableDef {
        id: "ChompingCabbage_Byproduct",
        name: "Chinese Chomping Cabbage",
        cooldown: 15.0,
        effect: ConsumeEffect::PlantTurret { secs: 15.0, radius: 5.0, period: 1.2, damage: 9.0, stun: 0.4 },
    },
    ConsumableDef {
        id: "VenomousTentacula_Byproduct",
        name: "Venomous Tentacula",
        cooldown: 20.0,
        effect: ConsumeEffect::PlantTurret { secs: 20.0, radius: 8.0, period: 1.5, damage: 7.0, stun: 0.0 },
    },
    // Floo Powder: an invented HL-style id (`FLOO_POWDER_ID`) — HL's own `ItemDefinition` has no
    // such row (Floo travel is free/unlimited in single-player HL; confirmed empty by a direct
    // query, docs/design/floo-map.md "Economy"). `cooldown` is irrelevant (never reaches the
    // cooldown-charging path, see `ConsumeEffect::FlooPowder`'s doc).
    ConsumableDef { id: FLOO_POWDER_ID, name: "Floo Powder", cooldown: 0.0, effect: ConsumeEffect::FlooPowder },
];

// HL's seven brewable potions (`PotionDefinition`), each also in [`EXCEPTIONAL`].
const WIGGENWELD: ConsumableDef = ConsumableDef { id: "WoundCleaning", name: "Wiggenweld Potion", cooldown: 20.0, effect: ConsumeEffect::Heal(50.0) };
const EDURUS: ConsumableDef = ConsumableDef { id: "Edurus", name: "Edurus Potion", cooldown: 30.0, effect: ConsumeEffect::BuffDefence { secs: 20.0 } };
const MAXIMA: ConsumableDef = ConsumableDef { id: "Maxima", name: "Maxima Potion", cooldown: 30.0, effect: ConsumeEffect::BuffOffence { secs: 20.0 } };
const INVISIBILITY: ConsumableDef = ConsumableDef { id: "InvisibilityPotion", name: "Invisibility Potion", cooldown: 40.0, effect: ConsumeEffect::Stealth { secs: 10.0 } };
const FOCUS: ConsumableDef = ConsumableDef { id: "AMFillPotion", name: "Focus Potion", cooldown: 30.0, effect: ConsumeEffect::Focus { secs: 15.0 } };
const THUNDERBREW: ConsumableDef = ConsumableDef { id: "AutoDamagePotion", name: "Thunderbrew", cooldown: 40.0, effect: ConsumeEffect::Thunderbrew { secs: 30.0 } };
const FELIX: ConsumableDef = ConsumableDef { id: "FelixFelicis", name: "Felix Felicis", cooldown: 60.0, effect: ConsumeEffect::Felix { secs: 48.0 * 60.0 } };

// ---------------------------------------------------------------------------
// Exceptional potions (progression.md §7.1 Potioneering 75 = economy.md §5.1's Potioneering master)
// ---------------------------------------------------------------------------

/// An Exceptional potion's id is its HL potion id with this suffix (`Edurus_Exceptional`): a plain item
/// everywhere items go (bag, bank, trade, Owl Post, the Exchange), named and drawn from its HL potion.
pub const EXCEPTIONAL_SUFFIX: &str = "_Exceptional";

/// The word before an Exceptional potion's HL name.
pub const EXCEPTIONAL_WORD: &str = "Exceptional";

/// "+25 % duration". Wiggenweld heals at once (no duration), so its heal is the number that grows.
pub const EXCEPTIONAL_MUL: f32 = 1.25;

const fn longer(e: ConsumeEffect) -> ConsumeEffect {
    let k = EXCEPTIONAL_MUL;
    match e {
        ConsumeEffect::Heal(a) => ConsumeEffect::Heal(a * k),
        ConsumeEffect::BuffDefence { secs } => ConsumeEffect::BuffDefence { secs: secs * k },
        ConsumeEffect::BuffOffence { secs } => ConsumeEffect::BuffOffence { secs: secs * k },
        ConsumeEffect::Stealth { secs } => ConsumeEffect::Stealth { secs: secs * k },
        ConsumeEffect::Focus { secs } => ConsumeEffect::Focus { secs: secs * k },
        ConsumeEffect::Thunderbrew { secs } => ConsumeEffect::Thunderbrew { secs: secs * k },
        ConsumeEffect::Felix { secs } => ConsumeEffect::Felix { secs: secs * k },
        other => other,
    }
}

const fn exceptional(base: ConsumableDef, id: &'static str, name: &'static str) -> ConsumableDef {
    ConsumableDef { id, name, cooldown: base.cooldown, effect: longer(base.effect) }
}

/// One Exceptional variant per brewable potion. It shares its HL potion's cooldown (`cooldown_key`).
pub static EXCEPTIONAL: &[ConsumableDef] = &[
    exceptional(WIGGENWELD, "WoundCleaning_Exceptional", "Exceptional Wiggenweld Potion"),
    exceptional(EDURUS, "Edurus_Exceptional", "Exceptional Edurus Potion"),
    exceptional(MAXIMA, "Maxima_Exceptional", "Exceptional Maxima Potion"),
    exceptional(INVISIBILITY, "InvisibilityPotion_Exceptional", "Exceptional Invisibility Potion"),
    exceptional(FOCUS, "AMFillPotion_Exceptional", "Exceptional Focus Potion"),
    exceptional(THUNDERBREW, "AutoDamagePotion_Exceptional", "Exceptional Thunderbrew"),
    exceptional(FELIX, "FelixFelicis_Exceptional", "Exceptional Felix Felicis"),
];

/// The HL potion an Exceptional potion id is made from (`None`: not an Exceptional potion).
pub fn exceptional_base(id: &str) -> Option<&str> {
    let base = id.strip_suffix(EXCEPTIONAL_SUFFIX)?;
    EXCEPTIONAL.iter().any(|d| d.id == id).then_some(base)
}

/// The Exceptional id of an HL potion (`None`: it has no Exceptional variant).
pub fn exceptional_of(potion: &str) -> Option<&'static str> {
    EXCEPTIONAL.iter().map(|d| d.id).find(|id| id.strip_suffix(EXCEPTIONAL_SUFFIX) == Some(potion))
}

/// The HL item an id stands for: its own id, a rolled gear piece's HL `GearID` ([`split_roll`]), or an
/// Exceptional potion's HL potion (HL data: name, icon, item type, prices, sounds).
pub fn base_item(id: &str) -> &str {
    let id = split_roll(id).0;
    exceptional_base(id).unwrap_or(id)
}

// ---------------------------------------------------------------------------
// Rolled gear (rc167, scratch/notes/rc167-gear-protocol.md)
// ---------------------------------------------------------------------------

/// A dropped gear piece carries its roll on its id: `<GearID>~<defence>.<damage>` (whole %), so it stays a
/// plain stack that trades, posts, lists, banks and sells like any other item. A `GearID` with no roll wears
/// its rarity's [`Rarity::plain_roll`].
pub const ROLL_SEP: char = '~';

/// The most either number on an id can carry (a typed or tampered id is clamped to it).
pub const ROLL_MAX: u8 = 30;

/// `(GearID, roll)`: `Back_002_Rare~3.1` -> (`Back_002_Rare`, Some((3, 1))); any other id -> (id, None).
pub fn split_roll(id: &str) -> (&str, Option<(u8, u8)>) {
    let Some((base, roll)) = id.split_once(ROLL_SEP) else { return (id, None) };
    let num = |s: &str| s.parse::<u8>().ok().map(|v| v.min(ROLL_MAX));
    match roll.split_once('.').and_then(|(d, o)| Some((num(d)?, num(o)?))) {
        Some(r) => (base, Some(r)),
        None => (base, None),
    }
}

/// The id of `gear` rolled at `defence` / `damage` %.
pub fn rolled_id(gear: &str, defence: u8, damage: u8) -> String {
    format!("{}{ROLL_SEP}{}.{}", split_roll(gear).0, defence.min(ROLL_MAX), damage.min(ROLL_MAX))
}

/// A gear piece's (defence, damage) %: its id's roll, else `rarity`'s [`Rarity::plain_roll`].
pub fn gear_roll(id: &str, rarity: Rarity) -> (u8, u8) {
    split_roll(id).1.unwrap_or_else(|| rarity.plain_roll())
}

/// The slot an HL gear id names (`<Slot>_<NNN>_<Rarity>`, rolled or not); `None` for anything else.
pub fn gear_slot_of_id(id: &str) -> Option<crate::appearance::GearSlot> {
    let prefix = base_item(id).split('_').next()?;
    crate::appearance::GearSlot::ALL.into_iter().find(|s| s.key() == prefix)
}

/// HL's localisation key of a gear slot's title (`GearSlot_Back`).
pub fn slot_title_key(slot: crate::appearance::GearSlot) -> &'static str {
    ["GearSlot_Head", "GearSlot_Face", "GearSlot_Neck", "GearSlot_Back", "GearSlot_Hand", "GearSlot_Outfit"][slot as usize]
}

/// A gear slot's title when HL's string table is not at hand: the name a piece shows when HL has none for it.
pub fn slot_word(slot: crate::appearance::GearSlot) -> &'static str {
    ["Headwear", "Facewear", "Neckwear", "Cloaks and Robes", "Handwear", "Outfit"][slot as usize]
}

/// The cooldown a use starts: an Exceptional potion and its HL potion share one.
pub fn cooldown_key(id: &str) -> &str {
    base_item(id)
}

pub fn consumable(id: &str) -> Option<&'static ConsumableDef> {
    CONSUMABLES.iter().chain(EXCEPTIONAL).find(|c| c.id == id)
}

/// HL `ItemDefinition.ItemID`-style id for the invented Floo Powder item (docs/design/floo-map.md
/// "Economy"). A stackable handful spent 1+ per trip (distance/danger-scaled) by
/// `server::floo::receive_requests`.
pub const FLOO_POWDER_ID: &str = "FlooPowder";

/// Buy price per handful at J. Pippin's Potions (Hogsmeade's apothecary — already stocks the real
/// potion ingredients, so the established shop undercuts the travelling one). Within the owner's
/// 10-25 g band, docs/design/progression.md §7.3.
pub const FLOO_POWDER_PRICE_HOGSMEADE: Money = 12;
/// Buy price per handful at Arn's Wanderer Shop (this repo's stand-in "castle-adjacent" vendor —
/// no shop sits inside the castle in HL itself, so a travelling merchant working the castle
/// grounds/road is the closest fit among the resolvable `VendorStocks` ids; convenience markup
/// over Hogsmeade).
pub const FLOO_POWDER_PRICE_CASTLE: Money = 20;

#[cfg(test)]
mod tests {
    use super::*;

    /// rc101: every brewable potion has one Exceptional variant lasting 25 % longer (Wiggenweld: healing
    /// 25 % more), on its HL potion's cooldown, and the ids map both ways.
    #[test]
    fn exceptional_potions_last_a_quarter_longer() {
        let secs = |e: ConsumeEffect| match e {
            ConsumeEffect::Heal(a) => a,
            ConsumeEffect::BuffDefence { secs } | ConsumeEffect::BuffOffence { secs } | ConsumeEffect::Stealth { secs } | ConsumeEffect::Focus { secs } | ConsumeEffect::Thunderbrew { secs } | ConsumeEffect::Felix { secs } => secs,
            _ => f32::NAN,
        };
        assert_eq!(EXCEPTIONAL.len(), 7);
        for x in EXCEPTIONAL {
            let base = exceptional_base(x.id).expect("an Exceptional id");
            let b = consumable(base).expect("its HL potion is a consumable");
            assert_eq!(consumable(x.id).map(|d| d.id), Some(x.id));
            assert_eq!(exceptional_of(base), Some(x.id));
            assert_eq!((base_item(x.id), cooldown_key(x.id), cooldown_key(base)), (base, base, base));
            assert_eq!(x.cooldown, b.cooldown);
            assert!((secs(x.effect) - secs(b.effect) * 1.25).abs() < 1e-3, "{}: {:?} vs {:?}", x.id, x.effect, b.effect);
            assert_eq!(x.name, format!("{EXCEPTIONAL_WORD} {}", b.name));
        }
        assert_eq!(consumable("Edurus_Exceptional").map(|d| d.effect), Some(ConsumeEffect::BuffDefence { secs: 25.0 }));
        assert_eq!(consumable("FelixFelicis_Exceptional").map(|d| d.effect), Some(ConsumeEffect::Felix { secs: 60.0 * 60.0 }));
        assert_eq!(exceptional_base("Edurus"), None);
        assert_eq!(exceptional_base("Mandrake_Byproduct_Exceptional"), None, "plants have no Exceptional variant");
        assert_eq!(exceptional_of("Mandrake_Byproduct"), None);
        assert_eq!(base_item("Moonstone"), "Moonstone");
    }

    /// rc167: a roll rides on the id and maps back to its HL `GearID`; a plain id wears its rarity's fixed roll.
    #[test]
    fn gear_rolls_ride_on_the_id() {
        assert_eq!(split_roll("Back_002_Rare~3.1"), ("Back_002_Rare", Some((3, 1))));
        assert_eq!(split_roll("Back_002_Rare"), ("Back_002_Rare", None));
        assert_eq!(split_roll("Back_002_Rare~x.1"), ("Back_002_Rare", None), "a malformed roll is no roll");
        assert_eq!(split_roll("Back_002_Rare~99.300"), ("Back_002_Rare", None), "past u8: no roll");
        assert_eq!(split_roll("Back_002_Rare~99.2"), ("Back_002_Rare", Some((ROLL_MAX, 2))), "clamped");
        assert_eq!(rolled_id("Hand_001_Rare", 4, 2), "Hand_001_Rare~4.2");
        assert_eq!(rolled_id("Hand_001_Rare~1.1", 4, 2), "Hand_001_Rare~4.2", "re-rolling replaces the roll");
        assert_eq!(base_item("Hand_001_Rare~4.2"), "Hand_001_Rare");
        assert_eq!(gear_roll("Hand_001_Rare~4.2", Rarity::Rare), (4, 2));
        assert_eq!(gear_roll("Hand_001_Legendary", Rarity::Legendary), (6, 6), "legacy pieces: the modest fixed roll");
        let plain: Vec<_> = [Rarity::Basic, Rarity::Common, Rarity::Rare, Rarity::Epic, Rarity::Legendary].map(|r| r.plain_roll().0).to_vec();
        assert_eq!(plain, vec![0, 1, 2, 4, 6]);
        assert!(Rarity::Legendary > Rarity::Epic && Rarity::Rare > Rarity::Common && Rarity::Common > Rarity::Basic);
        let mut gp = GearPower::default();
        gp.add((4, 2));
        gp.add(Rarity::Legendary.plain_roll());
        assert_eq!((gp.defence_pct, gp.offence_pct), (10.0, 8.0));
        use crate::appearance::GearSlot;
        assert_eq!(gear_slot_of_id("Back_013_Legendary~4.4"), Some(GearSlot::Back));
        assert_eq!(gear_slot_of_id("Moonstone"), None);
        assert_eq!((slot_title_key(GearSlot::Hand), slot_word(GearSlot::Back)), ("GearSlot_Hand", "Cloaks and Robes"));
    }
}
