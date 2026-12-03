//! Moonlit contraband and the night smuggler (docs/design/fun-review.md #12 and #7,
//! progression.md §1A.4; economy.md "Contraband pass"). Server only; no wire change. The school
//! store's `contraband` table and `world_state` rows, and (RC61 follow-ups, store migration 19)
//! `contraband_night`: rule B's tracking survives a restart. His night is a [`NightTrack`] serial
//! kept with the heat in `world_state`, so `/time` jumps and restarts roll it properly.
//!
//! - **Contraband** ([`ITEMS`]): HL's own `TabooItemList` rows a student can carry — Unicorn hair
//!   (`Unicorn_Byproduct`), Thestral hair (`Thestral_Byproduct`) and Stench of the Dead
//!   (`StenchOfTheDead`). HL's list also names Polyjuice and the Invisibility Potion; those are class
//!   brews here, so they stay legal.
//! - **Moonlit harvest**: a pick from an allowance-ring node in the castle grounds while you are out
//!   after curfew (a curfew outing, `school::curfew`) yields [`MOONLIT_MUL`] × and the whole pick is
//!   that outing's contraband (the grounds' plants are the school's) until you reach your common
//!   room or the curfew ends.
//! - **Seizure** (rule B, the coordinator's decision 2026-11-01): a curfew catch takes tonight's
//!   moonlit haul and the goods bought from the smuggler that are still on the student (tracked as
//!   such until they reach their common room or the curfew ends), never Vivarium-bred, dungeon or
//!   otherwise legally acquired [`ITEMS`]. `OPENHL_CONTRABAND_RULE_B=0` restores rule A: every unit
//!   of [`ITEMS`] carried and tonight's haul. `apply_catch` calls [`seize_on_catch`]; the inventory
//!   change, the `seized` contraband rows and the fine are one school transaction. Seized goods are
//!   destroyed: audit kind `contraband_seized`, never handed to anyone, never returned by a
//!   detention. Each seizure raises the night's **heat**.
//! - **The smuggler** ([`SMUGGLER_ID`]): HL's night dark wizard of the Hog's Head alley
//!   (`SeatFillerSchedule` `HM_HogsheadAlleyNightT4DW`: a `T3DarkWizard` at `HM_HogsheadAlley`,
//!   20:00-05:59) stands there as a vendor body at night only. He is the only NPC who buys
//!   contraband (the poacher fence and Market stalls refuse it), at [`SmugglerTable::buy_mul`] × its
//!   living value, from a daily budget spread over the day and the accounts like the fence's. He
//!   sells a small stock of poached goods that rotates every game night; its size and price follow
//!   the Exchange's book (scarce or glutted), a poacher raid (more stock) and the heat (less stock,
//!   worse prices, more Aurors; at [`SmugglerTable::lie_low_at`] he stays away). Every sale to him
//!   risks an Auror raid: the goods are seized, a fine, house points and the Dark flag. He won't deal
//!   with a player already marked Dark. HL's vendor screen works as with any shopkeeper
//!   (`inventory`'s open / buy / sell hand his id here).
//!
//! Ledger kinds: `smuggler` (his payouts, a capped faucet), `smuggler_buy` (a sink),
//! `contraband_seized` (items destroyed), `fine` (a raid's fine).
//!
//! Escapes (`=0`): `OPENHL_CONTRABAND` (all of it), `OPENHL_MOONLIT_HARVEST`,
//! `OPENHL_CONTRABAND_SEIZE`, `OPENHL_NIGHT_SMUGGLER`, `OPENHL_SMUGGLER_ONLY` (the fence and stalls
//! take contraband again), `OPENHL_SMUGGLER_DARK` (he deals with Dark players too),
//! `OPENHL_CONTRABAND_RULE_B` (rule A: a catch seizes every taboo unit carried).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::HashMap,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::{LinearVelocity, Position, Rotation};
use bevy::{ecs::system::SystemParam, prelude::*};
use lightyear::prelude::{LocalTimeline, MessageSender, NetworkTarget, Replicate, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    ambient::{NpcKind, NpcTask},
    appearance::House,
    combat::PlayerId,
    inventory::{InventorySync, TradeResult, VendorCatalog, VendorLine},
    net::{NetLoco, Npc, PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use crate::{
    ServerPlayer,
    economy::Reason,
    inventory::Inventory,
    persist::Persisted,
    school::Student,
    store::{Store, now, school::SchoolOp},
};

pub mod tuning {
    shared::tunables! {
        prefix = "contraband";
        /// Contraband under the school rules: HL's own `TabooItemList` rows a student can carry
        /// (Unicorn hair, Thestral hair, Stench of the Dead). Only the night smuggler buys them; a curfew
        /// catch seizes the units bought from him (rule B; `OPENHL_CONTRABAND_RULE_B=0`: every unit carried).
        #[prop()]
        pub static ITEMS: Vec<String> = vec!["Unicorn_Byproduct".to_owned(), "Thestral_Byproduct".to_owned(), "StenchOfTheDead".to_owned()];
        /// A castle-grounds allowance-ring pick while out after curfew yields this many times as much
        /// (and the pick is contraband until you are home).
        #[prop(min = 1.0, max = 5.0)]
        pub static MOONLIT_MUL: f32 = 2.0;
        /// Contraband is seized from this catch of the week on (1 = every catch).
        #[prop(min = 1.0, max = 10.0)]
        pub static SEIZE_FROM_CATCH: u32 = 1;
        /// The night smuggler: where and when (HL's night dark-wizard row), what he buys and sells, his
        /// budget, the heat, and the Aurors.
        #[prop()]
        pub static SMUGGLER: shared::props::Table<super::SmugglerTable> = shared::props::Table(super::SmugglerTable::default());
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// His vendor id (`Npc::character`, `VendorOpen`); HL's vendor screen shows it as the shop name.
pub const SMUGGLER_ID: &str = "Smuggler";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SmugglerTable {
    /// HL `Locations` row he stands at.
    pub location: String,
    /// Game hours (HHMM start, end) he is there: HL's `HM_HogsheadAlleyNightT4DW` row.
    pub hours: (u16, u16),
    /// He pays `buy_mul` × an item's living value (its Exchange median with `min_trades` trades this
    /// week, else `no_history_frac` × the shop price) ...
    pub buy_mul: f32,
    pub min_trades: u32,
    pub no_history_frac: f32,
    /// ... at most `cap_mul` × the shop price, or `shop_sold_cap` × it for goods a shop sells
    /// (Stench of the Dead at J. Pippin's: no buy-and-sell loop).
    pub cap_mul: f32,
    pub shop_sold_cap: f32,
    /// ... and never more than `now_cap` (at most 1) × what the cheapest shop asks for it right now
    /// (`economy::stock::resale_cap`): an overstocked shop's cut price can't be sold to him at a profit.
    pub now_cap: f32,
    /// Galleons he pays out a UTC day, server-wide, opened in `tranches` slices (fun pass 2: 24, hourly;
    /// one account's share is paced through the day too, `economy.account_pace_floor`); one account takes at
    /// most `account_share` of `budget_daily`.
    pub budget_daily: u32,
    pub tranches: u32,
    pub account_share: f32,
    /// RC61 follow-ups: the day's budget grows with yesterday's active player-hours (the commission
    /// board's book, as `economy.commission_board_hours` sizes its orders): `budget_daily` ×
    /// hours ÷ `budget_hours`, never below `budget_daily` (a small server keeps the RC61 budget) and
    /// at most `budget_max_mul` × it. 0 = the fixed `budget_daily` (RC61). One account's share stays
    /// `account_share` × `budget_daily`.
    pub budget_hours: f32,
    pub budget_max_mul: f32,
    /// What he may sell (a rotating `lines` of them each game night, `stock` units each) at `sell_mul` ×
    /// the item's living value (never below what he would pay for it).
    pub sells: Vec<String>,
    pub lines: u32,
    pub stock: u32,
    pub sell_mul: f32,
    /// The Exchange's book: no asks = scarce (one unit fewer, `scarce_mul` × the price); at least
    /// `glut_asks` units asked = a glut (two more, `glut_mul` × the price).
    pub scarce_mul: f32,
    pub glut_asks: u32,
    pub glut_mul: f32,
    /// Extra units a line carries while a poacher raid is on.
    pub raid_stock: u32,
    /// The chance an Auror raid breaks up a sale to him, + `heat_raid` per point of heat (≤ 0.9).
    pub raid_chance: f32,
    pub heat_raid: f32,
    /// Each point of heat: his payouts −`heat_price`, his prices +`heat_price` (shares), one unit fewer
    /// per line; at `lie_low_at` he doesn't come out. Heat halves every game night.
    pub heat_price: f32,
    pub lie_low_at: u32,
    /// Heat a curfew seizure adds when it takes `contraband.items` (`catch_heat`) or only a moonlit
    /// haul of the school's plants (`haul_heat`), and heat an Auror raid adds (`raid_heat`). The heat is
    /// server-wide, so these stay small: the econ-smuggler sim (scratch notes `econ-smuggler-sim.md`)
    /// found 1 / 1 / 2 left him lying low most nights with ~50 % raid odds at 60+ players.
    pub catch_heat: u32,
    pub haul_heat: u32,
    pub raid_heat: u32,
    /// A raid: the fine per Year (g), house points lost, the Dark flag (s).
    pub fine_per_year: u32,
    pub house_points: i32,
    pub dark_s: i64,
}

impl Default for SmugglerTable {
    fn default() -> Self {
        SmugglerTable {
            location: "HM_HogsheadAlley".into(),
            hours: (2000, 600),
            buy_mul: 1.4,
            min_trades: 5,
            no_history_frac: 0.5,
            cap_mul: 1.2,
            shop_sold_cap: 0.8,
            now_cap: 0.95,
            budget_daily: 400,
            tranches: 24,
            account_share: 0.3,
            budget_hours: 200.0,
            budget_max_mul: 6.0,
            sells: vec!["Unicorn_Byproduct".into(), "Thestral_Byproduct".into(), "Graphorn_Byproduct".into(), "Hippogriff_Byproduct".into()],
            lines: 3,
            stock: 3,
            sell_mul: 1.6,
            scarce_mul: 1.15,
            glut_asks: 10,
            glut_mul: 0.9,
            raid_stock: 3,
            raid_chance: 0.08,
            heat_raid: 0.05,
            heat_price: 0.1,
            lie_low_at: 4,
            catch_heat: 1,
            haul_heat: 0,
            raid_heat: 1,
            fine_per_year: 20,
            house_points: 10,
            dark_s: 1_800,
        }
    }
}

// ---------------------------------------------------------------------------
// Switches
// ---------------------------------------------------------------------------

/// The escapes (read once; `=0` turns a rule off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    pub on: bool,
    pub moonlit: bool,
    pub seize: bool,
    pub smuggler: bool,
    pub smuggler_only: bool,
    pub refuse_dark: bool,
    /// Rule B: a catch seizes only night-acquired goods (tonight's haul, his goods).
    pub rule_b: bool,
    /// RC61 follow-ups (`OPENHL_SMUGGLER_NIGHT_TRACK`): his night is a serial that follows the game
    /// clock through `/time` jumps and restarts (persisted with the heat); `=0`: the RC61 key (the
    /// clock's day count, which `/time` never moves and a restart resets).
    pub night_track: bool,
    /// RC61 follow-ups (`OPENHL_NIGHT_PERSIST`): rule B's tracking (tonight's haul, his goods) is
    /// written to the store (migration 19) with the change that made it; `=0`: in memory only.
    pub persist: bool,
    /// RC62 fixes (`OPENHL_HAUL_CURFEW_CLOCK`): hauls expire by the game clock's curfew window as well
    /// as the curfew's own state, so a restart into the curfew keeps the restored haul until the
    /// curfew's first tick; `=0`: the curfew state alone (RC62: the restored haul was dropped).
    pub haul_clock: bool,
}

pub fn switches() -> Switches {
    static S: std::sync::OnceLock<Switches> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        let e = shared::social::env_on;
        let on = e("OPENHL_CONTRABAND");
        let s = Switches {
            on,
            moonlit: on && e("OPENHL_MOONLIT_HARVEST"),
            seize: on && e("OPENHL_CONTRABAND_SEIZE"),
            smuggler: on && e("OPENHL_NIGHT_SMUGGLER"),
            smuggler_only: on && e("OPENHL_SMUGGLER_ONLY"),
            refuse_dark: e("OPENHL_SMUGGLER_DARK"),
            rule_b: e("OPENHL_CONTRABAND_RULE_B"),
            night_track: e("OPENHL_SMUGGLER_NIGHT_TRACK"),
            persist: e("OPENHL_NIGHT_PERSIST"),
            haul_clock: e("OPENHL_HAUL_CURFEW_CLOCK"),
        };
        if s != (Switches { on: true, moonlit: true, seize: true, smuggler: true, smuggler_only: true, refuse_dark: true, rule_b: true, night_track: true, persist: true, haul_clock: true }) {
            warn!("contraband: escapes set: {s:?}");
        }
        s
    })
}

/// Is `item` contraband under the school rules?
pub fn is_contraband(item: &str) -> bool {
    switches().on && ITEMS.get().iter().any(|i| i == item)
}

/// Only the smuggler buys this (the poacher fence and Market stalls refuse it).
pub fn smuggler_only(item: &str) -> bool {
    let s = switches();
    s.smuggler && s.smuggler_only && is_contraband(item)
}

// ---------------------------------------------------------------------------
// Moonlit hauls (a character's contraband picks this outing)
// ---------------------------------------------------------------------------

type Hauls = Mutex<Option<HashMap<i64, Vec<(String, u32)>>>>;

static HAULS: Hauls = Mutex::new(None);

/// Rule B: goods bought from the smuggler still on a character (item, units), by [`char_key`]. They
/// stop being "his goods" in the student's common room (stashed) or when the curfew ends.
static SMUGGLED: Hauls = Mutex::new(None);

/// The key a haul is kept under: the character id, else (an unsaved body) its entity.
pub fn char_key(ids: Option<(i64, i64)>, e: Entity) -> i64 {
    ids.map_or(-((e.to_bits() & (i64::MAX as u64)) as i64), |i| i.1)
}

fn note_haul(key: i64, item: &str, qty: u32) {
    note_in(&HAULS, key, item, qty);
}

fn note_in(map: &Hauls, key: i64, item: &str, qty: u32) {
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    let v = g.get_or_insert_with(HashMap::new).entry(key).or_default();
    match v.iter_mut().find(|(i, _)| i == item) {
        Some(e) => e.1 = e.1.saturating_add(qty),
        None => v.push((item.to_owned(), qty)),
    }
}

/// Tonight's moonlit picks still on a character (item, units).
pub fn haul_of(key: i64) -> Vec<(String, u32)> {
    HAULS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).cloned()).unwrap_or_default()
}

fn take_haul(key: i64) -> Vec<(String, u32)> {
    take_in(&HAULS, key)
}

fn take_in(map: &Hauls, key: i64) -> Vec<(String, u32)> {
    map.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&key)).unwrap_or_default()
}

fn clear_hauls() -> usize {
    clear_in(&HAULS)
}

/// Empties a tracking map; how many characters it held.
fn clear_in(map: &Hauls) -> usize {
    map.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map_or(0, |m| std::mem::take(m).len())
}

/// The store's tracking rows (`store::night`, migration 19) back into the maps after a restart.
fn restore_night_goods(rows: &[crate::store::night::NightRow]) {
    for (character, kind, item, qty) in rows {
        match kind.as_str() {
            "haul" => note_in(&HAULS, *character, item, *qty),
            "smuggled" => note_in(&SMUGGLED, *character, item, *qty),
            _ => {}
        }
    }
    if !rows.is_empty() {
        info!("contraband: {} night-goods row(s) restored from the store (tonight's hauls and his goods)", rows.len());
    }
}

/// Rule B: `qty` of `item` bought from the smuggler by the character under `key`.
pub(crate) fn note_smuggled(key: i64, item: &str, qty: u32) {
    note_in(&SMUGGLED, key, item, qty);
}

/// His goods still tracked on a character (item, units).
pub fn smuggled_of(key: i64) -> Vec<(String, u32)> {
    SMUGGLED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).cloned()).unwrap_or_default()
}

/// The extra units a moonlit pick of `qty` gives.
pub fn moonlit_bonus(qty: u32, mul: f32) -> u32 {
    ((qty as f32 * (mul.max(1.0) - 1.0)).round() as u32).min(qty.saturating_mul(4))
}

/// `gathering::handle_requests`, after a harvest: a castle-grounds allowance-ring pick by a student
/// out after curfew yields [`MOONLIT_MUL`] × and becomes this outing's contraband. `ring` = the node
/// is an Overland allowance-ring node; `in_grounds` = the picker stands in the castle and grounds.
pub(crate) fn moonlit_pick(done: &mut crate::gathering::Done, inv: &mut Inventory, item: &str, ring: bool, in_grounds: bool, student: Option<&Student>, e: Entity) {
    let Some(st) = student else { return };
    if !switches().moonlit || !ring || !in_grounds || st.outing.is_none() {
        return;
    }
    let Some(stack) = done.gained.iter_mut().find(|s| s.id == item) else { return };
    let bonus = moonlit_bonus(stack.qty, MOONLIT_MUL.get());
    if bonus > 0 {
        inv.add(item, bonus);
        stack.qty += bonus;
    }
    let total = stack.qty;
    note_haul(char_key(st.ids, e), item, total);
    if switches().persist && st.ids.is_some() {
        // RC61 follow-ups: written with the pick (`commit_craft`), so a restart doesn't launder it.
        done.ops.push(crate::store::CraftOp::NightGoods { kind: "haul".into(), item: item.to_owned(), qty: total });
    }
    done.reason = "moonlit_harvest";
    done.text.push_str(&format!(" by moonlight (+{bonus}); contraband until you're back in your common room"));
}

// ---------------------------------------------------------------------------
// Seizure (a curfew catch)
// ---------------------------------------------------------------------------

/// What a catch took (item, units), the haul part included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seizure {
    pub items: Vec<(String, u32)>,
    /// The catch spent tracked night goods: the store forgets them in the catch's transaction.
    pub forget: bool,
}

impl Seizure {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn units(&self) -> u32 {
        self.items.iter().map(|i| i.1).sum()
    }

    /// Rows for the catch's transaction (school ops, or the store's night goods to forget).
    pub fn has_ops(&self) -> bool {
        !self.is_empty() || (self.forget && switches().persist)
    }

    /// The school rows: one `seized` contraband row per item (never returned by a detention) and a
    /// `contraband_seized` ledger row; and the tracked night goods forgotten (RC61 follow-ups).
    pub fn ops(&self, outing: &str, by: &str, idem: String) -> Vec<SchoolOp> {
        let mut ops: Vec<SchoolOp> = vec![];
        if self.forget && switches().persist {
            ops.push(SchoolOp::ForgetNightGoods);
        }
        if self.is_empty() {
            return ops;
        }
        ops.extend(self.items.iter().map(|(i, q)| SchoolOp::Contraband { item: i.clone(), outing: outing.to_owned(), qty: *q, state: "seized".into(), discipline: None }));
        ops.push(SchoolOp::Ledger { track: "contraband_seized".into(), delta: self.units() as i64, source_kind: "curfew".into(), source_ref: by.to_owned(), idem });
        ops
    }

    pub fn text(&self) -> String {
        let v: Vec<String> = self.items.iter().map(|(i, q)| format!("{q} {}", crate::quests::model::item_label(i))).collect();
        format!("contraband seized: {}", v.join(", "))
    }
}

/// Rule A: takes every unit of [`ITEMS`] carried and up to `haul`'s units of each moonlit pick (pure).
pub fn seize(inv: &mut Inventory, haul: &[(String, u32)]) -> Seizure {
    let mut out: Vec<(String, u32)> = vec![];
    for item in ITEMS.get().iter() {
        let n = inv.take(item, u32::MAX);
        if n > 0 {
            out.push((item.clone(), n));
        }
    }
    take_listed(inv, haul, &mut out);
    Seizure { items: out, forget: false }
}

/// Rule B: takes only night-acquired goods, up to `haul`'s units of each moonlit pick and up to
/// `smuggled`'s units of each of his goods; whatever else is carried (Vivarium-bred hair, dungeon
/// loot, Exchange buys) stays (pure).
pub fn seize_night(inv: &mut Inventory, haul: &[(String, u32)], smuggled: &[(String, u32)]) -> Seizure {
    let mut out: Vec<(String, u32)> = vec![];
    take_listed(inv, smuggled, &mut out);
    take_listed(inv, haul, &mut out);
    Seizure { items: out, forget: false }
}

fn take_listed(inv: &mut Inventory, list: &[(String, u32)], out: &mut Vec<(String, u32)>) {
    for (item, q) in list {
        let n = inv.take(item, *q);
        if n > 0 {
            match out.iter_mut().find(|(i, _)| i == item) {
                Some(e) => e.1 += n,
                None => out.push((item.clone(), n)),
            }
        }
    }
}

/// `school::curfew::apply_catch`: the catch's seizure (nothing before [`SEIZE_FROM_CATCH`] or with
/// the escape) under rule B (`OPENHL_CONTRABAND_RULE_B=0`: rule A). The haul and his goods' tracking
/// are spent either way: the outing is over.
pub(crate) fn seize_on_catch(inv: &mut Inventory, key: i64, catch: u32) -> Seizure {
    seize_on_catch_with(inv, key, catch, switches().rule_b)
}

/// [`seize_on_catch`] under rule B (`rule_b`) or rule A. Heat: `catch_heat` when it took
/// [`ITEMS`] or his goods, `haul_heat` when only the school's plants.
pub(crate) fn seize_on_catch_with(inv: &mut Inventory, key: i64, catch: u32, rule_b: bool) -> Seizure {
    let haul = take_haul(key);
    let smuggled = take_in(&SMUGGLED, key);
    let forget = !haul.is_empty() || !smuggled.is_empty();
    if !switches().seize || catch < SEIZE_FROM_CATCH.get() {
        return Seizure { forget, ..default() };
    }
    let mut s = if rule_b { seize_night(inv, &haul, &smuggled) } else { seize(inv, &haul) };
    s.forget = forget;
    if !s.is_empty() {
        let t = SMUGGLER.get().0;
        let taboo = s.items.iter().any(|(i, _)| ITEMS.get().contains(i) || smuggled.iter().any(|(m, _)| m == i));
        bump_heat(if taboo { t.catch_heat } else { t.haul_heat });
    }
    s
}

// ---------------------------------------------------------------------------
// Heat (curfew crackdowns and raids make the smuggler careful)
// ---------------------------------------------------------------------------

static HEAT: Mutex<(Option<i64>, u32)> = Mutex::new((None, 0));
/// Lore-loop §8: the term's tale's crackdown (act 3) keeps the heat at least this high (`crate::tale`).
static HEAT_FLOOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The heat in force: the night's own, or the crackdown's floor if higher.
pub fn heat() -> u32 {
    raw_heat().max(HEAT_FLOOR.load(std::sync::atomic::Ordering::Relaxed))
}

/// The night's own heat (what is stored and halves each night), without the crackdown's floor.
pub fn raw_heat() -> u32 {
    HEAT.lock().unwrap_or_else(|e| e.into_inner()).1
}

/// A floor of `n`, kept strictly below `lie_low_at` so the smuggler still comes out (`crate::tale`).
pub fn floor_under_lie_low(n: u32, lie_low_at: u32) -> u32 {
    n.min(lie_low_at.saturating_sub(1))
}

/// Lore-loop §8: sets the crackdown's heat floor (0: none), clamped by [`floor_under_lie_low`].
pub fn set_heat_floor(n: u32) {
    HEAT_FLOOR.store(floor_under_lie_low(n, SMUGGLER.get().0.lie_low_at), std::sync::atomic::Ordering::Relaxed);
}

pub fn heat_floor() -> u32 {
    HEAT_FLOOR.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn bump_heat(n: u32) {
    let mut g = HEAT.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = g.1.saturating_add(n);
}

/// A new game night halves the heat (once per night id).
fn roll_heat(night: i64) {
    let mut g = HEAT.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 != Some(night) {
        if g.0.is_some() {
            g.1 /= 2;
        }
        g.0 = Some(night);
    }
}

#[cfg(test)]
pub(crate) fn note_haul_for_test(key: i64, item: &str, qty: u32) {
    note_haul(key, item, qty);
}

#[cfg(test)]
pub(crate) fn note_smuggled_for_test(key: i64, item: &str, qty: u32) {
    note_smuggled(key, item, qty);
}

#[cfg(test)]
pub(crate) fn set_heat_for_test(n: u32) {
    *HEAT.lock().unwrap_or_else(|e| e.into_inner()) = (None, n);
}

// ---------------------------------------------------------------------------
// The smuggler's prices and stock (pure)
// ---------------------------------------------------------------------------

/// The game night `minutes` (after midnight) of day `days` falls in, when it is within `hours`: the
/// day the night began on.
pub fn night_of(days: u32, minutes: f32, hours: (u16, u16)) -> Option<i64> {
    let hhmm = {
        let m = minutes.max(0.0) as u32;
        (m / 60 * 100 + m % 60) as u16
    };
    if !shared::school::in_window(hours.0, hours.1, hhmm) {
        return None;
    }
    let started_today = hours.0 > hours.1 && hhmm >= hours.0 || hours.0 <= hours.1;
    Some(if started_today { days as i64 } else { days as i64 - 1 })
}

/// Minutes since `hours` opened, when `minutes` (after midnight) is inside them.
pub fn window_pos(minutes: f32, hours: (u16, u16)) -> Option<f32> {
    let m = minutes.max(0.0);
    let hhmm = {
        let k = m as u32;
        (k / 60 * 100 + k % 60) as u16
    };
    if !shared::school::in_window(hours.0, hours.1, hhmm) {
        return None;
    }
    let start = (hours.0 / 100 * 60 + hours.0 % 100) as f32;
    Some((m - start).rem_euclid(1440.0))
}

/// RC61 follow-ups: his game night as a serial that follows the clock, not the clock's day count
/// (which `/time` never moves and a restart resets: RC61's "/time to the next evening kept night
/// Some(0)"). A new night begins when the clock enters his hours, when it is set back within them
/// (`/time` to the next evening), or when a whole game day went by between two looks. Kept in the
/// store with the heat (`world_state` [`NIGHT_KEY`]), so a restart neither replays a night's table
/// nor forgets the heat.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NightTrack {
    pub serial: i64,
    pub in_night: bool,
    /// Minutes into his hours at the last look.
    pub pos: f32,
    /// The clock's running minute (days × 1440 + minutes) at the last look (not kept over a restart).
    abs: Option<f64>,
}

impl NightTrack {
    /// Looks at the clock: tonight's serial while he keeps his hours.
    pub fn observe(&mut self, days: u32, minutes: f32, hours: (u16, u16)) -> Option<i64> {
        let abs = days as f64 * 1440.0 + minutes as f64;
        let prev = self.abs.replace(abs);
        let Some(p) = window_pos(minutes, hours) else {
            self.in_night = false;
            return None;
        };
        let new = !self.in_night || p + 1.0 < self.pos || prev.is_some_and(|a| abs - a >= 1440.0);
        if new {
            self.serial += 1;
        }
        self.in_night = true;
        self.pos = p;
        Some(self.serial)
    }

    fn row(&self, heat: u32, unix: i64) -> String {
        format!("{}:{heat}:{}:{:.1}:{unix}", self.serial, self.in_night as u8, self.pos)
    }

    /// A stored row back (and the heat): whole game days of real time that passed while the server
    /// was down (`scale` game minutes per real second) are nights gone by, each halving the heat.
    fn from_row(v: &str, now: i64, scale: f32) -> Option<(NightTrack, u32)> {
        let p: Vec<&str> = v.split(':').collect();
        let (serial, mut heat, in_night, pos, unix) = (p.first()?.parse::<i64>().ok()?, p.get(1)?.parse::<u32>().ok()?, *p.get(2)? == "1", p.get(3)?.parse::<f32>().ok()?, p.get(4)?.parse::<i64>().ok()?);
        let mut t = NightTrack { serial, in_night, pos, abs: None };
        let gone = if scale > 0.0 { ((now - unix).max(0) as f64 * scale as f64 / 1440.0).floor() as i64 } else { 0 };
        if gone > 0 {
            t.serial += gone;
            t.in_night = false;
            heat = heat.checked_shr(gone.min(31) as u32).unwrap_or(0);
        }
        Some((t, heat))
    }
}

/// His day's budget: `budget_daily`, grown with yesterday's active player-hours (`budget_hours`).
pub fn scaled_budget(t: &SmugglerTable, yesterday_active_s: i64) -> u32 {
    if t.budget_hours <= 0.0 {
        return t.budget_daily;
    }
    let f = (yesterday_active_s.max(0) as f32 / 3600.0 / t.budget_hours).clamp(1.0, t.budget_max_mul.max(1.0));
    (t.budget_daily as f32 * f).round() as u32
}

/// What he pays for one unit: `base` = the scaled shop price, `living` = its living value.
pub fn buy_unit(t: &SmugglerTable, base: u32, living: u32, shop_sells: bool, heat: u32) -> u32 {
    let mood = (1.0 - heat as f32 * t.heat_price).max(0.25);
    let cap = base as f32 * if shop_sells { t.shop_sold_cap } else { t.cap_mul };
    (living as f32 * t.buy_mul * mood).min(cap).round().max(1.0) as u32
}

/// What he asks for one unit: `living` = the living value (no-history = the shop price), `asks` =
/// units on the Exchange's sell side.
pub fn sell_unit(t: &SmugglerTable, living: u32, asks: u32, heat: u32) -> u32 {
    let market = if asks == 0 {
        t.scarce_mul
    } else if asks >= t.glut_asks {
        t.glut_mul
    } else {
        1.0
    };
    (living as f32 * t.sell_mul * market * (1.0 + heat as f32 * t.heat_price)).round().max(2.0) as u32
}

/// One line on his table tonight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub item: String,
    pub left: u32,
}

fn mix(a: u64, b: u64) -> u64 {
    let mut h = a ^ b.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 31;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^ (h >> 29)
}

/// Tonight's table: `lines` of `sells` chosen by the night id, each `stock` units, ±1/+2 by the
/// Exchange's book, + `raid_stock` in a poacher raid, −1 per point of heat (at least 1).
pub fn tonight_lines(t: &SmugglerTable, night: i64, asks: impl Fn(&str) -> u32, poacher_raid: bool, heat: u32) -> Vec<Line> {
    let mut pool: Vec<(u64, &String)> = t.sells.iter().map(|i| (mix(night as u64, shared::gathering::stable_id(i)), i)).collect();
    pool.sort();
    pool.into_iter()
        .take(t.lines as usize)
        .map(|(_, item)| {
            let a = asks(item);
            let mut n = t.stock as i64;
            if a == 0 {
                n -= 1;
            } else if a >= t.glut_asks {
                n += 2;
            }
            if poacher_raid {
                n += t.raid_stock as i64;
            }
            n -= heat as i64;
            Line { item: item.clone(), left: n.max(1) as u32 }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// His day's budget (like the fence's: `world_state`, spread over the day and the accounts)
// ---------------------------------------------------------------------------

const BOOK_ACCOUNTS_KEY: &str = "contraband.smuggler_accounts";
/// RC61 follow-ups: his night serial and the heat (`serial:heat:in_night:pos:unix`).
pub const NIGHT_KEY: &str = "contraband.smuggler_night";

#[derive(Default, Debug)]
pub struct Book {
    pub day: i64,
    pub paid: u32,
    pub by_account: HashMap<i64, u32>,
    pub loaded: bool,
    /// Yesterday's active player-seconds (the commission board's book), which size today's budget
    /// ([`scaled_budget`]).
    pub yesterday_s: i64,
}

impl Book {
    fn roll(&mut self, now: i64) {
        let d = crate::economy::day_of(now);
        if d != self.day {
            self.day = d;
            self.paid = 0;
            self.by_account.clear();
        }
    }

    /// What he may still pay `account` now.
    pub fn left_for(&mut self, t: &SmugglerTable, account: i64, now: i64) -> u32 {
        self.left_for_paced(t, account, now, crate::economy::ACCOUNT_PACE_FLOOR.get())
    }

    /// [`Book::left_for`] with the account's pace floor given (the econ sims compare them; 1 = none).
    pub fn left_for_paced(&mut self, t: &SmugglerTable, account: i64, now: i64, pace_floor: f32) -> u32 {
        self.roll(now);
        let open = crate::economy::released(scaled_budget(t, self.yesterday_s), now, t.tranches).saturating_sub(self.paid);
        let cap = (t.budget_daily as f32 * t.account_share.clamp(0.0, 1.0) - 1e-3).ceil().max(0.0) as u32;
        // Fun pass 2: the account's share follows the day (`economy::paced`).
        let share = crate::economy::paced(cap, now, t.tranches, pace_floor).saturating_sub(self.by_account.get(&account).copied().unwrap_or(0));
        open.min(share)
    }

    pub fn note(&mut self, account: i64, paid: u32) {
        self.paid += paid;
        *self.by_account.entry(account).or_default() += paid;
    }

    /// Shared store phase 3: the caps a draw on the day's pot is held to now: (the budget opened so far, the
    /// account's paced share), as [`Book::left_for`] reckons them.
    pub fn caps(&self, t: &SmugglerTable, now: i64) -> (i64, i64) {
        let open = crate::economy::released(scaled_budget(t, self.yesterday_s), now, t.tranches);
        let cap = (t.budget_daily as f32 * t.account_share.clamp(0.0, 1.0) - 1e-3).ceil().max(0.0) as u32;
        (open as i64, crate::economy::paced(cap, now, t.tranches, crate::economy::ACCOUNT_PACE_FLOOR.get()) as i64)
    }

    /// The day's pot as stored: (account, paid), the total under account 0.
    fn set_pot(&mut self, day: i64, rows: &[(i64, i64)]) {
        let g = |v: i64| v.clamp(0, u32::MAX as i64) as u32;
        self.day = day;
        self.paid = rows.iter().find(|r| r.0 == 0).map_or(0, |r| g(r.1));
        self.by_account = rows.iter().filter(|r| r.0 != 0).map(|r| (r.0, g(r.1))).collect();
    }

    /// RC61's book (`world_state`, before the shared pots): today's (account, paid) to seed the pot with once.
    fn legacy(rows: &[(String, String)], day: i64) -> Vec<(i64, i64)> {
        let Some((d, rest)) = rows.iter().find(|(k, _)| k == BOOK_ACCOUNTS_KEY).and_then(|(_, v)| v.split_once(';')) else { return vec![] };
        if d.parse::<i64>().ok() != Some(day) {
            return vec![];
        }
        rest.split(',').filter_map(|e| e.split_once(':')).filter_map(|(a, g)| Some((a.parse().ok()?, g.parse().ok()?))).collect()
    }
}

/// Shared store phase 3: the smuggler's day budget, shared by every realm (`pots`).
pub fn pot_key(day: i64) -> String {
    format!("smuggler:{day}")
}

/// A sale whose galleons the day's pot was asked for.
#[derive(Debug)]
pub struct Asked {
    player: Entity,
    item: String,
    sold: u32,
    unit: u32,
    account: i64,
    rx: Mutex<mpsc::Receiver<anyhow::Result<Option<(i64, i64)>>>>,
}

// ---------------------------------------------------------------------------
// The smuggler's night
// ---------------------------------------------------------------------------

#[derive(Resource, Default, Debug)]
pub struct Smuggler {
    /// The game night his table was laid for.
    pub night: Option<i64>,
    /// His night serial ([`NightTrack`]; `OPENHL_SMUGGLER_NIGHT_TRACK=0`: unused).
    pub track: NightTrack,
    /// The last (serial, heat, in night) written to the store, and when it is next rewritten anyway.
    night_saved: Option<(i64, u32, bool)>,
    night_save_at: f32,
    pub lines: Vec<Line>,
    pub body: Option<Entity>,
    /// His feet (HL's location point) while he is out.
    pub at: Option<Vec3>,
    pub book: Book,
    pub sales: u32,
    pub sold_gold: u64,
    pub bought_gold: u64,
    pub raids: u32,
    seq: u64,
    /// Shared store phase 3: sales waiting for the day's pot, and a reload of the book after a refused draw.
    asked: Vec<Asked>,
    pot_reload: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(i64, i64)>>>>>,
    /// Tests: decide the Auror roll.
    #[cfg(test)]
    pub force_raid: Option<bool>,
}

type Loaded = (Vec<(String, String)>, Vec<crate::store::night::NightRow>, Vec<(i64, i64)>);

#[derive(Resource)]
struct BookLoad(Mutex<mpsc::Receiver<Result<Loaded, String>>>);

fn start_book_load(mut commands: Commands, store: Option<Res<Store>>, mut sm: ResMut<Smuggler>) {
    let persist = switches().persist;
    match store.as_deref() {
        Some(s) => commands.insert_resource(BookLoad(Mutex::new(s.call(move |r| {
            let rows = r.world_state().map_err(|e| format!("{e:#}"))?;
            let goods = if persist { r.load_night_goods().map_err(|e| format!("{e:#}"))? } else { vec![] };
            // Shared store phase 3: the day's book is the shared pot (seeded once from RC61's `world_state` book).
            let key = pot_key(crate::economy::day_of(now()));
            let mut pot = r.load_pot(&key).map_err(|e| format!("{e:#}"))?;
            if pot.is_empty() {
                for (a, g) in Book::legacy(&rows, crate::economy::day_of(now())) {
                    r.draw_pot(&key, a, g, i64::MAX, i64::MAX).map_err(|e| format!("{e:#}"))?;
                }
                pot = r.load_pot(&key).map_err(|e| format!("{e:#}"))?;
            }
            Ok((rows, goods, pot))
        })))),
        None => sm.book.loaded = true,
    }
}

fn poll_book_load(mut commands: Commands, load: Option<Res<BookLoad>>, mut sm: ResMut<Smuggler>) {
    let Some(load) = load else { return };
    let got = load.0.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
    match got {
        Ok(Ok((rows, goods, pot))) => {
            sm.book.set_pot(crate::economy::day_of(now()), &pot);
            sm.book.loaded = true;
            restore_night_goods(&goods);
            if switches().night_track
                && let Some((track, heat)) = rows.iter().find(|(k, _)| k == NIGHT_KEY).and_then(|(_, v)| NightTrack::from_row(v, now(), crate::clock::SCALE.get()))
            {
                sm.track = track;
                *HEAT.lock().unwrap_or_else(|e| e.into_inner()) = (Some(track.serial), heat);
                sm.night_saved = Some((track.serial, heat, track.in_night));
                info!("contraband: the smuggler's night {} and heat {heat} restored from the store", track.serial);
            }
        }
        Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => sm.book.loaded = true,
        Err(mpsc::TryRecvError::Empty) => return,
    }
    commands.remove_resource::<BookLoad>();
}

/// Units on the Exchange's sell side.
fn asks_of(market: Option<&crate::economy::exchange::Market>, item: &str) -> u32 {
    market.map_or(0, |m| m.book(item).0.iter().map(|l| l.qty).sum())
}

/// Puts the smuggler out at night (and lays tonight's table) and takes him in by day or when the
/// heat is too high. Once a second.
pub fn smuggler_night(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut sm: ResMut<Smuggler>,
    clock: Option<Res<crate::clock::GameClock>>,
    school: Option<Res<crate::school::SchoolData>>,
    market: Option<Res<crate::economy::exchange::Market>>,
    events: Option<Res<crate::quests::happenings::MarketEvents>>,
    rooms: Option<Res<crate::CellRooms>>,
    settings: Option<Res<crate::ServerSettings>>,
    timeline: Option<Res<LocalTimeline>>,
    store: Option<Res<Store>>,
) {
    let t_now = time.elapsed_secs();
    // The stored night and heat first (a store's load takes a frame or two).
    if t_now < *next || !sm.book.loaded {
        return;
    }
    *next = t_now + 1.0;
    let t = SMUGGLER.get().0;
    let s = switches();
    let night = match clock.as_deref() {
        Some(c) if s.night_track => sm.track.observe(c.days, c.minutes, t.hours),
        Some(c) => night_of(c.days, c.minutes, t.hours),
        None => None,
    };
    if let Some(n) = night {
        roll_heat(n);
    }
    // Lore-loop §8: the night's own heat is what is stored; the crackdown's floor only applies.
    let (heat, stored_heat) = (heat(), raw_heat());
    if s.night_track
        && let Some(store) = store.as_deref()
    {
        let key = (sm.track.serial, stored_heat, sm.track.in_night);
        if sm.night_saved != Some(key) || t_now >= sm.night_save_at {
            sm.night_saved = Some(key);
            sm.night_save_at = t_now + 60.0;
            let unix = now();
            let row = sm.track.row(stored_heat, unix);
            store.save("smuggler night", move |r| r.set_world_state(NIGHT_KEY, Some(&row), unix));
        }
    }
    let place = school.as_deref().and_then(|s| s.ix.get(t.location.as_str()).and_then(|&i| s.places.get(i))).map(|p| p.feet);
    let out = switches().smuggler && night.is_some() && heat < t.lie_low_at && place.is_some();
    if !out {
        if let Some(e) = sm.body.take() {
            commands.entity(e).try_despawn();
            info!("contraband: the smuggler leaves the Hog's Head alley ({})", if night.is_none() { "dawn" } else { "too much heat" });
        }
        sm.at = None;
        return;
    }
    let (Some(n), Some(feet)) = (night, place) else { return };
    if sm.night != Some(n) {
        let raid = events.as_deref().is_some_and(|ev| ev.has(crate::quests::happenings::MarketEvent::PoacherRaid));
        sm.lines = tonight_lines(&t, n, |i| asks_of(market.as_deref(), i), raid, heat);
        sm.night = Some(n);
        info!("contraband: the smuggler's table tonight (night {n}, heat {heat}): {:?}", sm.lines);
    }
    if sm.body.is_none() {
        let body = feet + Vec3::Y * (shared::movement::FLOAT_HEIGHT + 0.05);
        let rot = Quat::IDENTITY;
        // HL's night dark wizard of the alley (a `T3DarkWizard` seat filler): a townsperson body, as the
        // population draws that row, standing as a shopkeeper.
        let female = false;
        let tick = timeline.as_deref().map_or(0, |tl| tl.tick().0);
        let cell = settings.as_deref().and_then(|s| s.world.as_ref()).and_then(|w| w.cell_at(feet));
        let mut ec = commands.spawn((
            Name::new("NPC Smuggler"),
            PlayerName(SMUGGLER_ID.into()),
            Npc { character: SMUGGLER_ID.into(), activity: "FreeTime".into(), kind: NpcKind::Vendor, task: NpcTask::Idle, look: None },
            crate::population::appearance_for("T3DarkWizard:HM_HogsheadAlley", female, House::Slytherin, NpcKind::Vendor),
            Transform::from_translation(body).with_rotation(rot),
            Position(body),
            Rotation(rot),
            LinearVelocity::ZERO,
            NetLoco { tick, grounded: true, ..default() },
        ));
        // Replicated in his region's room (every running server has the rooms).
        if let Some(r) = rooms.as_deref() {
            ec.insert((r.player_rooms(cell), Replicate::to_clients(NetworkTarget::All)));
        }
        sm.body = Some(ec.id());
        sm.at = Some(feet);
        info!("contraband: the smuggler is out in the Hog's Head alley at {feet:?}");
    }
}

/// Moonlit hauls end with the curfew, or for a student who is home (their outing ends there too).
/// Rule B: his goods stop being tracked in the student's common room (stashed) or when a curfew ends
/// (bought before the curfew, they stay his goods through it).
/// RC61 follow-ups: the store forgets with the maps (`OPENHL_NIGHT_PERSIST`).
#[allow(clippy::too_many_arguments)]
pub fn expire_hauls(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut was_active: Local<bool>,
    curfew: Option<Res<crate::school::curfew::Curfew>>,
    (clock, settings): (Option<Res<crate::clock::GameClock>>, Option<Res<crate::school::SchoolSettings>>),
    store: Option<Res<Store>>,
    q: Query<(Entity, &Student)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let store = store.as_deref().filter(|_| switches().persist);
    let active = curfew.as_deref().is_some_and(|c| c.active || (switches().haul_clock && in_curfew_by_clock(clock.as_deref(), settings.as_deref())));
    let mut cleared = 0;
    if std::mem::replace(&mut *was_active, active) && !active {
        cleared += clear_in(&SMUGGLED);
    }
    for (e, st) in &q {
        if st.safe_since.is_some_and(|s| now - s > 2.0) {
            let key = char_key(st.ids, e);
            let mut took = !take_in(&SMUGGLED, key).is_empty();
            if active {
                took |= !take_haul(key).is_empty();
            }
            if took
                && let (Some(store), Some((a, c))) = (store, st.ids)
            {
                store.save("night goods stashed", move |r| r.commit_school(a, c, None, &[SchoolOp::ForgetNightGoods], crate::store::now()).map(|_| ()));
            }
        }
    }
    if !active {
        cleared += clear_hauls();
    }
    if cleared > 0
        && let Some(store) = store
    {
        store.save("night goods ended", |r| r.clear_night_goods());
    }
}

/// The game clock is inside the curfew window (the school's settings, else the shared defaults).
/// The curfew's own `active` flag only flips on its tick, which can come a frame after a restart's
/// restored hauls are first looked at.
fn in_curfew_by_clock(clock: Option<&crate::clock::GameClock>, settings: Option<&crate::school::SchoolSettings>) -> bool {
    let Some(clock) = clock else { return false };
    let (start, end) = settings.map_or((shared::school::CURFEW_START.get(), shared::school::CURFEW_END.get()), |s| s.curfew);
    shared::school::in_window(start, end, clock.hhmm())
}

// ---------------------------------------------------------------------------
// Requests (HL's vendor screen through `inventory`)
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Req {
    Open { player: Entity },
    Buy { player: Entity, item: String, qty: u32 },
    Sell { player: Entity, item: String, qty: u32 },
    /// Shared store phase 3: the day's pot answered a sale's draw (`got`: its total and the account's share
    /// after it; `None`: no room).
    Drawn { player: Entity, item: String, sold: u32, unit: u32, account: i64, got: Option<(i64, i64)> },
}

static QUEUE: Mutex<Vec<Req>> = Mutex::new(Vec::new());

fn push(r: Req) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(r);
}

fn his(vendor: &str) -> bool {
    switches().smuggler && vendor == SMUGGLER_ID
}

/// `inventory::handle_vendor_open`: his screen is answered here; `true` = taken.
pub fn claim_open(player: Entity, vendor: &str) -> bool {
    his(vendor).then(|| push(Req::Open { player })).is_some()
}

/// `inventory::handle_buy`: a buy from him; `true` = taken.
pub fn claim_buy(player: Entity, vendor: &str, item: &str, qty: u32) -> bool {
    his(vendor).then(|| push(Req::Buy { player, item: item.to_owned(), qty })).is_some()
}

/// `inventory::handle_sell` (with his vendor session): a sale to him; `true` = taken.
pub fn claim_sell(player: Entity, vendor: &str, item: &str, qty: u32) -> bool {
    his(vendor).then(|| push(Req::Sell { player, item: item.to_owned(), qty })).is_some()
}

/// The world a request reads.
#[derive(SystemParam)]
pub struct DealWorld<'w> {
    store: Option<Res<'w, Store>>,
    items: Option<Res<'w, crate::inventory::ItemCatalog>>,
    vendors: Option<Res<'w, crate::inventory::VendorCatalogRes>>,
    market: Option<Res<'w, crate::economy::exchange::Market>>,
    ledger: Option<ResMut<'w, crate::school::house::HouseLedger>>,
    board: Option<Res<'w, crate::quests::commissions::Board>>,
    shops: Option<Res<'w, crate::economy::stock::ShopStock>>,
}

/// A player as a request reads them.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct DealBody {
    name: &'static PlayerName,
    sp: &'static ServerPlayer,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    pid: Option<&'static PlayerId>,
    persisted: Option<&'static mut Persisted>,
    student: Option<&'static mut Student>,
    dark: Option<&'static crate::conduct::DarkFlag>,
}

type Links<'w, 's> = Query<'w, 's, (&'static mut MessageSender<QuestNotice>, &'static mut MessageSender<VendorCatalog>, &'static mut MessageSender<TradeResult>, &'static mut MessageSender<InventorySync>), With<ClientOf>>;

fn tell(links: &mut Links, link: Entity, text: impl Into<String>) {
    if let Ok((mut tx, ..)) = links.get_mut(link) {
        tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en(SMUGGLER_ID), text: Txt::en(text.into()), have: 0, need: 0, quest: None });
    }
}

fn reply_trade(links: &mut Links, link: Entity, r: &Result<(), String>, inv: &Inventory) {
    if let Ok((_, _, mut t, mut s)) = links.get_mut(link) {
        t.send::<ReliableChannel>(TradeResult { ok: r.is_ok(), reason: r.as_ref().err().cloned().unwrap_or_default() });
        s.send::<ReliableChannel>(inv.sync());
    }
}

fn reply_catalog(links: &mut Links, link: Entity, c: VendorCatalog) {
    if let Ok((_, mut tx, ..)) = links.get_mut(link) {
        tx.send::<ReliableChannel>(c);
    }
}

/// The scaled shop price and the living values (buy side, sell side) of `item` now.
fn values(w: &DealWorld, t: &SmugglerTable, item: &str, now: i64) -> (u32, u32, u32) {
    let base = w.items.as_deref().map_or(2, |c| c.buy_price(item)).max(1);
    let m = w.market.as_deref();
    (base, crate::economy::living_value(m, item, base, now, t.min_trades, t.no_history_frac), crate::economy::living_value(m, item, base, now, t.min_trades, 1.0))
}

/// Tonight's prices: (buy-side unit, sell-side unit) for `item`.
fn prices(w: &DealWorld, t: &SmugglerTable, item: &str, now: i64) -> (u32, u32) {
    let (base, living_buy, living_sell) = values(w, t, item, now);
    let heat = heat();
    let sell = sell_unit(t, living_sell, asks_of(w.market.as_deref(), item), heat);
    let shop = w.vendors.as_deref().is_some_and(|v| v.sold_by_any(item));
    let cheapest = w.vendors.as_deref().and_then(|v| v.cheapest_now(item, w.shops.as_deref()));
    (crate::economy::stock::resale_cap(buy_unit(t, base, living_buy, shop, heat), cheapest, t.now_cap).min(sell.saturating_sub(1)).max(1), sell)
}

fn catalog(sm: &Smuggler, w: &DealWorld, t: &SmugglerTable, now: i64) -> Vec<VendorLine> {
    sm.lines.iter().filter(|l| l.left > 0).map(|l| VendorLine { item_id: l.item.clone(), price: prices(w, t, &l.item, now).1, stock: l.left }).collect()
}

/// The checks every request shares: he is out, you are at his table in the Overland, not Dark.
fn at_table(sm: &Smuggler, b: &DealBodyItem) -> Result<(), String> {
    let at = sm.at.filter(|_| sm.body.is_some()).ok_or("There's nobody in the alley.")?;
    let near = crate::wardrobe::overland_feet(Some(b.pos), b.world).is_some_and(|f| f.distance(at) <= crate::inventory::VENDOR_INTERACT_M.get());
    if !near {
        return Err("too far away".into());
    }
    if switches().refuse_dark && b.dark.is_some_and(|d| d.until > now()) {
        return Err("\"You're being watched. Come back when the Ministry's lost interest.\"".into());
    }
    Ok(())
}

/// Writes one character's changed inventory (and `ops`, in the school's transaction when it has one).
fn commit(store: Option<&Store>, p: Option<&mut Persisted>, st: Option<&Student>, inv: &Inventory, kind: &'static str, ops: Vec<SchoolOp>) {
    let Some(p) = p else { return };
    let change = crate::persist::take_inventory_change(p, inv, kind);
    match st {
        Some(st) if st.ids.is_some() => crate::school::commit(store, st, change, ops),
        _ => {
            if let (Some(s), Some((snap, audit))) = (store, change) {
                let side = crate::store::nodes::InvCommit { account: p.account_id, character: p.character_id, snap, audit };
                s.save("smuggler", move |r| r.commit_inventories(std::slice::from_ref(&side), now()));
            }
        }
    }
}

/// The outcome of one sale to him (pure on the inventory): `Ok(paid)` or, in a raid, the fine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaleOutcome {
    Paid { sold: u32, gold: u32 },
    Raided { seized: u32, fined: u32 },
}

/// Applies a sale of `sold` units at `unit` (raided: seized, fined up to `fine`).
pub fn settle_sale(inv: &mut Inventory, item: &str, sold: u32, unit: u32, raided: bool, fine: u32) -> SaleOutcome {
    let n = inv.take(item, sold);
    if raided {
        let fined = crate::economy::debit_upto(inv, fine, Reason::Fine);
        return SaleOutcome::Raided { seized: n, fined };
    }
    let gold = n * unit;
    crate::economy::credit(inv, gold, Reason::Kind("smuggler"));
    SaleOutcome::Paid { sold: n, gold }
}

/// A buy from his table (pure on the inventory and the line): the cost.
pub fn settle_buy(inv: &mut Inventory, line: &mut Line, qty: u32, unit: u32) -> Result<u32, String> {
    if qty == 0 || qty > line.left {
        return Err(if line.left == 0 { "sold out".into() } else { "not that many in stock".into() });
    }
    let cost = unit.saturating_mul(qty);
    if !crate::economy::debit(inv, cost, Reason::Kind("smuggler_buy")) {
        return Err("not enough money".into());
    }
    inv.add(&line.item, qty);
    line.left -= qty;
    Ok(cost)
}

/// Handles every queued request.
pub fn handle(mut commands: Commands, mut sm: ResMut<Smuggler>, mut w: DealWorld, mut players: Query<DealBody>, mut links: Links) {
    let mut reqs: Vec<Req> = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    // Shared store phase 3: the day's pot answered these sales.
    for a in std::mem::take(&mut sm.asked) {
        match a.rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => sm.asked.push(a),
            got => {
                let got = got.ok().and_then(|r| r.map_err(|e| error!("store: the smuggler's draw failed: {e:#}")).ok()).flatten();
                reqs.push(Req::Drawn { player: a.player, item: a.item, sold: a.sold, unit: a.unit, account: a.account, got });
            }
        }
    }
    if let Some(rx) = sm.pot_reload.take() {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => sm.pot_reload = Some(rx),
            Ok(Ok(rows)) => sm.book.set_pot(crate::economy::day_of(now()), &rows),
            other => warn!("contraband: reloading the smuggler's book failed ({:?})", other.err()),
        }
    }
    if reqs.is_empty() {
        return;
    }
    let t = SMUGGLER.get().0;
    let unix = now();
    // RC61 follow-ups: today's budget follows yesterday's active player-hours (the commission book).
    if let Some(b) = w.board.as_deref().filter(|b| b.loaded) {
        sm.book.yesterday_s = b.yesterday_s;
    }
    for r in reqs {
        match r {
            Req::Open { player } => {
                let Ok(b) = players.get_mut(player) else { continue };
                let link = b.sp.link;
                let res = at_table(&sm, &b);
                match res {
                    Ok(()) => {
                        commands.entity(player).try_insert(crate::inventory::VendorSession(SMUGGLER_ID.into()));
                        let lines = catalog(&sm, &w, &t, unix);
                        reply_catalog(&mut links, link, VendorCatalog { vendor_id: SMUGGLER_ID.into(), lines, ok: true, reason: String::new() });
                    }
                    Err(why) => {
                        commands.entity(player).try_remove::<crate::inventory::VendorSession>();
                        reply_catalog(&mut links, link, VendorCatalog { vendor_id: SMUGGLER_ID.into(), lines: vec![], ok: false, reason: why });
                    }
                }
            }
            Req::Buy { player, item, qty } => {
                let Ok(mut b) = players.get_mut(player) else { continue };
                let link = b.sp.link;
                let res = (|| -> Result<(u32, u32), String> {
                    at_table(&sm, &b)?;
                    if b.persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
                        return Err("your belongings are still being fetched".into());
                    }
                    let unit = prices(&w, &t, &item, unix).1;
                    let li = sm.lines.iter().position(|l| l.item == item).ok_or("he doesn't have that tonight")?;
                    let mut line = sm.lines[li].clone();
                    let cost = settle_buy(&mut b.inv, &mut line, qty.max(1), unit)?;
                    sm.lines[li] = line;
                    Ok((qty.max(1), cost))
                })();
                if let Ok((n, cost)) = &res {
                    sm.bought_gold += *cost as u64;
                    // Rule B: his goods, seizable on a curfew catch until stashed in a common room
                    // (RC61 follow-ups: written with the buy, so a restart doesn't launder them).
                    let ids = b.student.as_deref().and_then(|s| s.ids);
                    note_smuggled(char_key(ids, player), &item, *n);
                    let ops = if switches().persist && ids.is_some() { vec![SchoolOp::NightGoods { kind: "smuggled".into(), item: item.clone(), qty: *n }] } else { vec![] };
                    let st = b.student.as_deref();
                    commit(w.store.as_deref(), b.persisted.as_deref_mut(), st, &b.inv, "smuggler_buy", ops);
                    info!("contraband: {} bought {n} x {item} from the smuggler for {cost} g", b.name.0);
                    tell(&mut links, link, format!("You bought {n} {} for {cost} Galleons. Keep it out of sight in the castle.", crate::quests::model::item_label(&item)));
                    let lines = catalog(&sm, &w, &t, unix);
                    reply_catalog(&mut links, link, VendorCatalog { vendor_id: SMUGGLER_ID.into(), lines, ok: true, reason: String::new() });
                }
                reply_trade(&mut links, link, &res.map(|_| ()), &b.inv);
            }
            Req::Sell { player, item, qty } => {
                let Ok(mut b) = players.get_mut(player) else { continue };
                let link = b.sp.link;
                let account = crate::economy::account_key(b.persisted.as_deref(), b.pid.map_or(0, |p| p.0));
                let res = (|| -> Result<(u32, u32, bool), String> {
                    at_table(&sm, &b)?;
                    if !sm.book.loaded {
                        return Err("\"Not yet. Come back in a moment.\"".into());
                    }
                    if !is_contraband(&item) {
                        return Err("\"I don't deal in that.\"".into());
                    }
                    if b.persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
                        return Err("your belongings are still being fetched".into());
                    }
                    let carried = b.inv.qty(&item);
                    let want = qty.max(1).min(carried);
                    if want == 0 {
                        return Err("you carry none of that".into());
                    }
                    let unit = prices(&w, &t, &item, unix).0;
                    let left = sm.book.left_for(&t, account, unix);
                    let sold = want.min(left / unit.max(1));
                    if sold == 0 {
                        return Err(format!("\"I'm short of gold. Try after {}.\"", crate::economy::next_release(unix, t.tranches)));
                    }
                    sm.seq = sm.seq.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let roll = (mix(b.pid.map_or(0, |p| p.0) ^ unix as u64, sm.seq) >> 11) as f64 / (1u64 << 53) as f64;
                    #[allow(unused_mut)]
                    let mut raided = roll < (t.raid_chance + heat() as f32 * t.heat_raid).min(0.9) as f64;
                    #[cfg(test)]
                    if let Some(f) = sm.force_raid {
                        raided = f;
                    }
                    Ok((sold, unit, raided))
                })();
                match res {
                    Err(why) => reply_trade(&mut links, link, &Err(why), &b.inv),
                    Ok((sold, unit, false)) if w.store.is_some() => {
                        // Shared store phase 3: the galleons come out of the day's pot first (every realm draws on it).
                        let (cap_total, cap_account) = sm.book.caps(&t, unix);
                        let (key, g) = (pot_key(crate::economy::day_of(unix)), (sold * unit) as i64);
                        let rx = w.store.as_deref().map(|s| s.call(move |r| r.draw_pot(&key, account, g, cap_total, cap_account)));
                        if let Some(rx) = rx {
                            sm.asked.push(Asked { player, item, sold, unit, account, rx: Mutex::new(rx) });
                        }
                    }
                    Ok((sold, unit, raided)) => {
                        let year = b.student.as_deref().filter(|s| s.loaded).map_or(1, |s| s.year.max(1));
                        let outcome = settle_sale(&mut b.inv, &item, sold, unit, raided, t.fine_per_year * year as u32);
                        let label = crate::quests::model::item_label(&item);
                        match outcome {
                            SaleOutcome::Paid { sold, gold } => {
                                sm.book.note(account, gold);
                                sm.sales += 1;
                                sm.sold_gold += gold as u64;
                                let st = b.student.as_deref();
                                commit(w.store.as_deref(), b.persisted.as_deref_mut(), st, &b.inv, "smuggler", vec![]);
                                info!("contraband: {} sold {sold} x {item} to the smuggler for {gold} g", b.name.0);
                                tell(&mut links, link, format!("The smuggler paid {gold} Galleons for {sold} {label}."));
                                reply_trade(&mut links, link, &Ok(()), &b.inv);
                            }
                            SaleOutcome::Raided { seized, fined } => {
                                sm.raids += 1;
                                bump_heat(t.raid_heat);
                                let cid = b.persisted.as_deref().map(|p| p.character_id);
                                crate::conduct::mark_dark(&mut commands, player, unix + t.dark_s, cid, w.store.as_deref());
                                let mut ops = vec![SchoolOp::Contraband { item: item.clone(), outing: format!("raid:{unix}"), qty: seized, state: "seized".into(), discipline: None }];
                                if let (Some(st), Some(l)) = (b.student.as_deref_mut(), w.ledger.as_deref_mut()) {
                                    let c = st.ids.map_or(0, |i| i.1);
                                    ops.push(l.award(st, -t.house_points, "caught dealing with a smuggler", "Aurors", format!("smuggle:{c}:{unix}:{}", sm.seq & 0xFFFF)));
                                    ops.push(SchoolOp::Ledger { track: "contraband_seized".into(), delta: seized as i64, source_kind: "raid".into(), source_ref: SMUGGLER_ID.into(), idem: format!("raid:{c}:{unix}:{}", sm.seq & 0xFFFF) });
                                }
                                let st = b.student.as_deref();
                                commit(w.store.as_deref(), b.persisted.as_deref_mut(), st, &b.inv, "contraband_seized", ops);
                                info!("contraband: Aurors raid {}'s sale of {seized} x {item} to the smuggler: seized, fined {fined} g, marked Dark", b.name.0);
                                tell(&mut links, link, format!("Aurors! Your {seized} {label} seized, fined {fined} Galleons, -{} points, and marked Dark for {} min.", t.house_points, t.dark_s / 60));
                                reply_trade(&mut links, link, &Err("Aurors!".into()), &b.inv);
                            }
                        }
                    }
                }
            }
            Req::Drawn { player, item, sold, unit, account, got } => {
                let give_back = |s: Option<&Store>, g: u32| {
                    if let Some(s) = s.filter(|_| g > 0) {
                        let key = pot_key(crate::economy::day_of(unix));
                        s.save("smuggler draw given back", move |r| r.draw_pot(&key, account, -(g as i64), 0, 0).map(|_| ()));
                    }
                };
                let Ok(mut b) = players.get_mut(player) else {
                    if got.is_some() {
                        give_back(w.store.as_deref(), sold * unit);
                    }
                    continue;
                };
                let link = b.sp.link;
                let Some((total, mine)) = got else {
                    // Another realm drew today's gold first: his book is reloaded from the pot.
                    if let Some(s) = w.store.as_deref() {
                        let key = pot_key(crate::economy::day_of(unix));
                        sm.pot_reload = Some(Mutex::new(s.call(move |r| r.load_pot(&key))));
                    }
                    reply_trade(&mut links, link, &Err(format!("\"I'm short of gold. Try after {}.\"", crate::economy::next_release(unix, t.tranches))), &b.inv);
                    continue;
                };
                sm.book.paid = total.clamp(0, u32::MAX as i64) as u32;
                sm.book.by_account.insert(account, mine.clamp(0, u32::MAX as i64) as u32);
                let n = sold.min(b.inv.qty(&item));
                give_back(w.store.as_deref(), (sold - n) * unit);
                if n == 0 {
                    reply_trade(&mut links, link, &Err("you carry none of that".into()), &b.inv);
                    continue;
                }
                if let SaleOutcome::Paid { sold, gold } = settle_sale(&mut b.inv, &item, n, unit, false, 0) {
                    sm.sales += 1;
                    sm.sold_gold += gold as u64;
                    let st = b.student.as_deref();
                    commit(w.store.as_deref(), b.persisted.as_deref_mut(), st, &b.inv, "smuggler", vec![]);
                    info!("contraband: {} sold {sold} x {item} to the smuggler for {gold} g", b.name.0);
                    tell(&mut links, link, format!("The smuggler paid {gold} Galleons for {sold} {}.", crate::quests::model::item_label(&item)));
                    reply_trade(&mut links, link, &Ok(()), &b.inv);
                }
            }
        }
    }
}

static CMDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console lines for this module (`/smuggler`, forwarded by main's console).
pub fn push_command(line: String) {
    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// `/smuggler`: where he is, tonight's table, the heat and the day's budget; `/smuggler heat <n>` sets the heat.
fn console(sm: Res<Smuggler>) {
    let lines = std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner()));
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        if let (Some(&"heat"), Some(n)) = (w.get(1), w.get(2).and_then(|n| n.parse::<u32>().ok())) {
            HEAT.lock().unwrap_or_else(|e| e.into_inner()).1 = n;
        }
        println!(
            "/smuggler: {} night {:?}, heat {} (floor {}), table {:?}; paid {} of {} g today (day {}), {} sales, {} raids, {} g sold to players",
            sm.at.map_or("in hiding;".to_owned(), |a| format!("out at {a:?};")),
            sm.night,
            heat(),
            heat_floor(),
            sm.lines,
            sm.book.paid,
            scaled_budget(&SMUGGLER.get().0, sm.book.yesterday_s),
            sm.book.day,
            sm.sales,
            sm.raids,
            sm.bought_gold
        );
    }
}

pub struct ContrabandPlugin;

impl Plugin for ContrabandPlugin {
    fn build(&self, app: &mut App) {
        let s = switches();
        info!("contraband: moonlit harvest {}, seizure {}, night smuggler {} (smuggler only {}, refuses Dark {})", s.moonlit, s.seize, s.smuggler, s.smuggler_only, s.refuse_dark);
        app.init_resource::<Smuggler>().add_systems(Startup, start_book_load).add_systems(Update, (poll_book_load, smuggler_night, expire_hauls, handle, console).chain());
    }
}

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn night_gating() {
        let h = (2000, 600);
        assert_eq!(night_of(10, 12.0 * 60.0, h), None, "noon: no smuggler");
        assert_eq!(night_of(10, 19.0 * 60.0 + 59.0, h), None);
        assert_eq!(night_of(10, 20.0 * 60.0, h), Some(10), "20:00 the night of day 10 begins");
        assert_eq!(night_of(10, 23.5 * 60.0, h), Some(10));
        assert_eq!(night_of(11, 2.0 * 60.0, h), Some(10), "02:00 next day: still night 10");
        assert_eq!(night_of(11, 5.0 * 60.0 + 59.0, h), Some(10));
        assert_eq!(night_of(11, 6.0 * 60.0, h), None, "dawn");
        // A window that doesn't wrap midnight.
        assert_eq!(night_of(3, 1.0 * 60.0, (0, 400)), Some(3));
    }

    #[test]
    fn moonlit_bonus_and_contraband_items() {
        assert_eq!(moonlit_bonus(1, 2.0), 1);
        assert_eq!(moonlit_bonus(2, 2.0), 2);
        assert_eq!(moonlit_bonus(3, 1.0), 0);
        assert_eq!(moonlit_bonus(2, 1.5), 1);
        assert!(is_contraband("Unicorn_Byproduct") && is_contraband("Thestral_Byproduct") && is_contraband("StenchOfTheDead"));
        assert!(!is_contraband("Fluxweed_Byproduct") && !is_contraband("InvisibilityPotion"));
        assert!(smuggler_only("Unicorn_Byproduct") && !smuggler_only("Mooncalf_Byproduct"));
    }

    #[test]
    fn seizure_takes_contraband_and_the_haul_only() {
        let _g = lock();
        let mut inv = Inventory { money: 50, items: crate::trade::stacks(&[("Unicorn_Byproduct", 2), ("Fluxweed_Byproduct", 5), ("Mallowsweet_Byproduct", 3), ("StenchOfTheDead", 1)]), ..default() };
        let key = -987_001;
        note_haul(key, "Fluxweed_Byproduct", 4);
        note_haul(key, "Mallowsweet_Byproduct", 9);
        assert_eq!(haul_of(key).len(), 2);
        set_heat_for_test(0);
        // Rule A (`OPENHL_CONTRABAND_RULE_B=0`): every taboo unit carried + the haul.
        let s = seize_on_catch_with(&mut inv, key, 1, false);
        assert_eq!(s.items, vec![("Unicorn_Byproduct".into(), 2), ("StenchOfTheDead".into(), 1), ("Fluxweed_Byproduct".into(), 4), ("Mallowsweet_Byproduct".into(), 3)]);
        assert_eq!((inv.qty("Unicorn_Byproduct"), inv.qty("StenchOfTheDead"), inv.qty("Fluxweed_Byproduct"), inv.qty("Mallowsweet_Byproduct")), (0, 0, 1, 0), "the day's own Fluxweed stays");
        assert_eq!(inv.money, 50, "a seizure takes no gold");
        assert!(haul_of(key).is_empty(), "the haul is spent");
        assert_eq!(heat(), 1, "a seizure raises the heat");
        let ops = s.ops("o1", "GladwinMoon", "seize:1".into());
        // (RC61 follow-ups: the store forgets the spent haul in the same transaction.)
        assert_eq!(ops.iter().filter(|o| **o == SchoolOp::ForgetNightGoods).count(), switches().persist as usize);
        let ops: Vec<_> = ops.into_iter().filter(|o| *o != SchoolOp::ForgetNightGoods).collect();
        assert_eq!(ops.len(), 5);
        assert!(ops.iter().all(|o| match o {
            SchoolOp::Contraband { state, .. } => state == "seized",
            SchoolOp::Ledger { track, delta, .. } => track == "contraband_seized" && *delta == 10,
            _ => false,
        }));
        assert!(s.text().contains("2 ") && s.text().starts_with("contraband seized"));
        // Nothing to take: no heat.
        let s = seize_on_catch_with(&mut inv, key, 2, false);
        assert!(s.is_empty());
        assert_eq!(heat(), 1);
        // A moonlit haul alone (the school's plants, no taboo goods): `haul_heat` (0), not `catch_heat`.
        note_haul(key, "Fluxweed_Byproduct", 1);
        let s = seize_on_catch_with(&mut inv, key, 3, false);
        assert_eq!(s.items, vec![("Fluxweed_Byproduct".into(), 1)]);
        assert_eq!(heat(), 1 + SMUGGLER.get().0.haul_heat);
        set_heat_for_test(0);
    }

    /// Rule B (the default): only tonight's haul and the goods bought from him are seized; the
    /// student's own Vivarium hair and dungeon Stench of the Dead stay.
    #[test]
    fn rule_b_seizes_only_night_goods() {
        let _g = lock();
        assert!(switches().rule_b, "rule B is the default");
        let mut inv = Inventory { money: 50, items: crate::trade::stacks(&[("Unicorn_Byproduct", 5), ("Graphorn_Byproduct", 1), ("Fluxweed_Byproduct", 5), ("StenchOfTheDead", 1)]), ..default() };
        let key = -987_002;
        note_haul(key, "Fluxweed_Byproduct", 4);
        // Bought from him tonight: 2 Unicorn hair (3 more are his own Vivarium's) and a Graphorn horn.
        note_smuggled(key, "Unicorn_Byproduct", 2);
        note_smuggled(key, "Graphorn_Byproduct", 1);
        assert_eq!(smuggled_of(key).len(), 2);
        set_heat_for_test(0);
        let s = seize_on_catch(&mut inv, key, 1);
        assert_eq!(s.items, vec![("Unicorn_Byproduct".into(), 2), ("Graphorn_Byproduct".into(), 1), ("Fluxweed_Byproduct".into(), 4)]);
        assert_eq!((inv.qty("Unicorn_Byproduct"), inv.qty("Graphorn_Byproduct"), inv.qty("Fluxweed_Byproduct"), inv.qty("StenchOfTheDead")), (3, 0, 1, 1), "own hair, dungeon loot and the day's picks stay");
        assert!(haul_of(key).is_empty() && smuggled_of(key).is_empty(), "both spent");
        assert_eq!(heat(), SMUGGLER.get().0.catch_heat, "his goods: catch heat");
        // His goods already sold or used: only what is still carried goes.
        note_smuggled(key, "Thestral_Byproduct", 3);
        inv.add("Thestral_Byproduct", 1);
        let s = seize_on_catch(&mut inv, key, 2);
        assert_eq!(s.items, vec![("Thestral_Byproduct".into(), 1)]);
        // Nothing night-acquired: a catch takes nothing, and his own hair is safe.
        set_heat_for_test(0);
        assert!(seize_on_catch(&mut inv, key, 3).is_empty());
        assert_eq!((inv.qty("Unicorn_Byproduct"), heat()), (3, 0));
        // The same pockets under rule A lose every taboo unit.
        let s = seize_on_catch_with(&mut inv, key, 4, false);
        assert_eq!(s.items, vec![("Unicorn_Byproduct".into(), 3), ("StenchOfTheDead".into(), 1)]);
        set_heat_for_test(0);
    }

    #[test]
    fn prices_follow_the_market_and_the_heat() {
        let t = SmugglerTable::default();
        // Unicorn hair: HL 700 → 140 g. No history: living 70 (buy side), 140 (sell side).
        let buy = buy_unit(&t, 140, 70, false, 0);
        assert_eq!(buy, 98, "1.4 × 70");
        let sell = sell_unit(&t, 140, 3, 0);
        assert_eq!(sell, 224, "1.6 × 140");
        assert!(buy < sell);
        // The fence pays 1.5 × 0.35 × 140 = 73 for the same hair: the smuggler is the better deal.
        assert!(buy > crate::vivarium::fence_unit(140, Some(49)));
        // Capped: never above 1.2 × the shop price, and 0.8 × for goods a shop sells.
        assert_eq!(buy_unit(&t, 140, 140, false, 0), 168);
        assert_eq!(buy_unit(&t, 20, 10, true, 0), 14);
        assert_eq!(buy_unit(&t, 20, 20, true, 0), 16, "Stench of the Dead: below Pippin's 20 g");
        // Scarce / glut.
        assert_eq!(sell_unit(&t, 100, 0, 0), 184);
        assert_eq!(sell_unit(&t, 100, 10, 0), 144);
        // Heat: he pays less and asks more.
        assert!(buy_unit(&t, 140, 70, false, 2) < buy);
        assert!(sell_unit(&t, 140, 3, 2) > sell);
    }

    #[test]
    fn stock_rotates_and_reacts() {
        let t = SmugglerTable::default();
        let a = tonight_lines(&t, 100, |_| 3, false, 0);
        assert_eq!(a.len(), 3);
        assert_eq!(a, tonight_lines(&t, 100, |_| 3, false, 0), "the same night, the same table");
        assert!(a.iter().all(|l| l.left == 3 && t.sells.contains(&l.item)));
        let nights: std::collections::HashSet<Vec<String>> = (0..12).map(|n| tonight_lines(&t, n, |_| 3, false, 0).into_iter().map(|l| l.item).collect()).collect();
        assert!(nights.len() > 1, "the table rotates between nights");
        assert!(tonight_lines(&t, 100, |_| 0, false, 0).iter().all(|l| l.left == 2), "scarce: one fewer");
        assert!(tonight_lines(&t, 100, |_| 40, false, 0).iter().all(|l| l.left == 5), "glut: two more");
        assert!(tonight_lines(&t, 100, |_| 3, true, 0).iter().all(|l| l.left == 6), "a poacher raid floods the alley");
        assert!(tonight_lines(&t, 100, |_| 3, false, 2).iter().all(|l| l.left == 1), "heat thins it");
        assert!(tonight_lines(&t, 100, |_| 3, false, 9).iter().all(|l| l.left == 1), "never below one");
    }

    #[test]
    fn heat_halves_each_night() {
        let _g = lock();
        set_heat_for_test(5);
        roll_heat(1);
        assert_eq!(heat(), 5, "first night seen: kept");
        roll_heat(1);
        assert_eq!(heat(), 5);
        roll_heat(2);
        assert_eq!(heat(), 2);
        roll_heat(3);
        assert_eq!(heat(), 1);
        set_heat_for_test(0);
    }

    #[test]
    fn budget_spreads_over_the_day_and_accounts() {
        let t = SmugglerTable::default();
        let mut b = Book::default();
        let day0 = 20_000 * 86_400;
        // Fun pass 2: the day opens hourly (`tranches` 24) and an account's 120 g share (30 %) follows
        // the day (`economy.account_pace_floor` 0.25): 70 g of it by 13:00, all of it by 23:00.
        assert_eq!(b.left_for(&t, 1, day0 + 60), 17, "an hour's slice of 400 g opens at midnight");
        assert_eq!(b.left_for(&t, 1, day0 + 13 * 3600), 70, "an account's share so far");
        b.note(1, 98);
        assert_eq!(b.left_for(&t, 1, day0 + 13 * 3600), 0);
        assert_eq!(b.left_for(&t, 1, day0 + 23 * 3600), 22, "the rest of its 30 % by night");
        assert_eq!(b.left_for(&t, 2, day0 + 13 * 3600), 70);
        // Shared store phase 3: the book is the day's pot (and RC61's `world_state` book seeds it once).
        let mut c = Book::default();
        c.set_pot(b.day, &[(0, 98), (1, 98)]);
        assert_eq!((c.day, c.paid, c.by_account.get(&1).copied()), (b.day, 98, Some(98)), "kept across a restart");
        assert_eq!(Book::legacy(&[(BOOK_ACCOUNTS_KEY.into(), format!("{};1:98", b.day))], b.day), vec![(1, 98)]);
        assert!(Book::legacy(&[(BOOK_ACCOUNTS_KEY.into(), format!("{};1:98", b.day - 1))], b.day).is_empty(), "yesterday's book is gone");
        assert_eq!(b.left_for(&t, 1, day0 + 86_400 + 60), 17, "a new UTC day");
        // RC61 follow-ups: the day's budget grows with yesterday's active player-hours; a small
        // server keeps 400 g, and one account's share stays 30 % of 400 g.
        assert_eq!(scaled_budget(&t, 0), 400);
        assert_eq!(scaled_budget(&t, 80 * 3600), 400, "20 players x 4 h");
        assert_eq!(scaled_budget(&t, 240 * 3600), 480, "60 players x 4 h: 400 x 240 / 200");
        assert_eq!(scaled_budget(&t, 600 * 3600), 1200, "150 players x 4 h: 400 x 600 / 200");
        assert_eq!(scaled_budget(&t, 10_000 * 3600), 400 * t.budget_max_mul as u32, "capped");
        assert_eq!(scaled_budget(&SmugglerTable { budget_hours: 0.0, ..t.clone() }, 600 * 3600), 400, "0 = the RC61 fixed budget");
        let mut big = Book { yesterday_s: 600 * 3600, ..default() };
        let late = day0 + 2 * 86_400 + 23 * 3600;
        assert_eq!(big.left_for(&t, 1, late), 120, "an account still takes at most 30 % of 400 g");
        big.note(1, 120);
        assert_eq!(big.left_for(&t, 2, late), 120);
        for a in 2..20 {
            let l = big.left_for(&t, a, late);
            big.note(a, l);
        }
        assert_eq!(big.paid, 1200, "the whole scaled day, shared out");
    }

    /// RC61 follow-ups: his night follows the game clock. `/time` to the next evening (the clock set
    /// back within his hours, its day count unchanged) is a new night; a jump forward inside the night
    /// is the same night; dawn ends it; a whole day between two looks is a new one.
    #[test]
    fn night_track_follows_clock_jumps() {
        let h = (2000, 600);
        assert_eq!((window_pos(21.0 * 60.0, h), window_pos(2.0 * 60.0, h), window_pos(12.0 * 60.0, h)), (Some(60.0), Some(360.0), None));
        let mut t = NightTrack::default();
        assert_eq!(t.observe(0, 12.0 * 60.0, h), None, "day");
        let a = t.observe(0, 21.0 * 60.0, h).expect("night");
        assert_eq!(t.observe(0, 23.5 * 60.0, h), Some(a), "the same night as it ticks on");
        assert_eq!(t.observe(0, 21.0 * 60.0, h), Some(a + 1), "/time 21:00 from 23:30: the next evening");
        assert_eq!(t.observe(0, 2.0 * 60.0, h), Some(a + 1), "/time 02:00: later the same night");
        assert_eq!(t.observe(0, 20.5 * 60.0, h), Some(a + 2), "/time 20:30 from 02:00: the next evening");
        assert_eq!(t.observe(1, 6.0 * 60.0, h), None, "dawn");
        assert_eq!(t.observe(1, 20.0 * 60.0, h), Some(a + 3), "dusk: a new night");
        assert_eq!(t.observe(3, 20.0 * 60.0, h), Some(a + 4), "two whole days between two looks (a fast /timescale)");
        // The stored row: kept as is after a short restart; real time while down counts in game days.
        let row = t.row(4, 1_000);
        let (back, heat) = NightTrack::from_row(&row, 1_030, 0.5).expect("parses");
        assert_eq!((back.serial, back.in_night, back.pos, heat), (a + 4, true, 0.0, 4));
        let (gone, heat) = NightTrack::from_row(&row, 1_000 + 2 * 2_880, 0.5).expect("parses");
        assert_eq!((gone.serial, gone.in_night, heat), (a + 6, false, 1), "two game days down: two nights, the heat halved twice");
        assert!(NightTrack::from_row("junk", 0, 0.5).is_none());
    }

    fn alley_app(store: Option<Store>, minutes: f32) -> App {
        alley_app_with(store, minutes, false)
    }

    /// `curfew`: the school's `Curfew` resource is there but its tick hasn't run yet (a server's
    /// first frames after a restart: `active` still false at 23:40).
    fn alley_app_with(store: Option<Store>, minutes: f32, curfew: bool) -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        if curfew {
            app.init_resource::<crate::school::curfew::Curfew>();
        }
        let mut data = crate::school::SchoolData::default();
        data.ix.insert("HM_HogsheadAlley".into(), 0);
        data.places.push(crate::school::data::Place { id: "HM_HogsheadAlley".into(), feet: Vec3::new(10.0, 0.0, 5.0), vol: None });
        app.insert_resource(data).insert_resource(crate::clock::GameClock { day: 1, minutes, scale: 0.0, days: 0 });
        if let Some(s) = store {
            app.insert_resource(s);
        }
        app.add_plugins(ContrabandPlugin);
        // Until the store's load is in and he has looked at the clock.
        for _ in 0..200 {
            app.update();
            let sm = app.world().resource::<Smuggler>();
            if sm.book.loaded && sm.night.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app
    }

    fn look_again(app: &mut App, minutes: f32) {
        app.world_mut().resource_mut::<crate::clock::GameClock>().minutes = minutes;
        std::thread::sleep(std::time::Duration::from_millis(1_050));
        app.update();
    }

    /// RC61 follow-ups (gate item 3's note): `/time` to the next evening rolls his table and halves
    /// the heat; a restart (a fresh World on the same store) keeps tonight's night and heat, and
    /// brings back the goods tracked under rule B. Initialise-in-World via the plugin.
    #[test]
    fn night_rolls_on_time_jumps_and_survives_a_restart() {
        let _g = lock();
        if !switches().night_track || !switches().smuggler {
            return;
        }
        let (store, mut thread) = Store::spawn(Box::new(crate::store::sqlite::SqliteRepo::memory().unwrap()));
        let (acct, cid) = store
            .call_blocking(|r| {
                let a = r.create_account("nox", "h", 1).unwrap().unwrap();
                (a.id, r.save_character(a.id, "Nox", &shared::appearance::Appearance::default(), 1).unwrap().unwrap())
            })
            .unwrap();
        set_heat_for_test(2);
        let mut app = alley_app(Some(store.clone()), 23.0 * 60.0);
        let n0 = app.world().resource::<Smuggler>().night.expect("out at 23:00");
        assert!(app.world().resource::<Smuggler>().body.is_some());
        assert_eq!(heat(), 2);
        // `/time 21:00`: the next evening.
        look_again(&mut app, 21.0 * 60.0);
        let sm = app.world().resource::<Smuggler>();
        assert_eq!(sm.night, Some(n0 + 1), "a new night: his table is laid again");
        assert_eq!(heat(), 1, "the heat halved");
        let lines = sm.lines.clone();
        // A buy from him tonight, as `handle` writes it (with the inventory, one transaction).
        store.save("buy", move |r| r.commit_school(acct, cid, None, &[SchoolOp::NightGoods { kind: "smuggled".into(), item: "Unicorn_Byproduct".into(), qty: 2 }], 5).map(|_| ()));
        drop(app);
        // The restart: process memory gone (heat, rule B's maps), the store kept.
        set_heat_for_test(0);
        clear_in(&SMUGGLED);
        clear_hauls();
        let app = alley_app(Some(store.clone()), 21.5 * 60.0);
        let sm = app.world().resource::<Smuggler>();
        assert_eq!(sm.night, Some(n0 + 1), "the same night after the restart");
        assert_eq!(sm.lines, lines, "the same table");
        assert_eq!(heat(), 1, "the heat kept");
        assert_eq!(smuggled_of(cid), vec![("Unicorn_Byproduct".to_owned(), 2)], "his goods still tracked");
        // A catch spends them and the store forgets them with it.
        let mut inv = Inventory { items: crate::trade::stacks(&[("Unicorn_Byproduct", 3)]), ..default() };
        let s = seize_on_catch(&mut inv, cid, 1);
        assert_eq!((s.items.clone(), s.forget), (vec![("Unicorn_Byproduct".to_owned(), 2)], true));
        if switches().persist {
            let ops = s.ops("o", "Ronen", "i".into());
            assert!(ops.contains(&SchoolOp::ForgetNightGoods));
            store.save("catch", move |r| r.commit_school(acct, cid, None, &ops, 6).map(|_| ()));
            assert!(store.call_blocking(|r| r.load_night_goods().unwrap()).unwrap().is_empty());
        }
        drop(app);
        set_heat_for_test(0);
        thread.shutdown();
    }

    /// RC62 gate (rule B across a restart): the moonlit haul's row is restored at start-up, but
    /// `expire_hauls` ran in the same frame, before the curfew's own tick had marked the curfew
    /// active, so it took the night for over: the haul was dropped and its row deleted, and the
    /// catch at 23:40 seized nothing. Initialise-in-World via the plugin, store reopened.
    #[test]
    fn moonlit_haul_survives_a_restart_into_the_curfew() {
        let _g = lock();
        if !switches().persist || !switches().seize || !switches().rule_b {
            return;
        }
        let (store, mut thread) = Store::spawn(Box::new(crate::store::sqlite::SqliteRepo::memory().unwrap()));
        let (acct, cid) = store
            .call_blocking(|r| {
                let a = r.create_account("lune", "h", 1).unwrap().unwrap();
                (a.id, r.save_character(a.id, "Lune", &shared::appearance::Appearance::default(), 1).unwrap().unwrap())
            })
            .unwrap();
        // Tonight's pick, as `moonlit_pick` writes it (the pick's transaction).
        store.save("pick", move |r| r.commit_school(acct, cid, None, &[SchoolOp::NightGoods { kind: "haul".into(), item: "VenomousTentacula".into(), qty: 2 }], 5).map(|_| ()));
        // The restart: process memory gone, the store kept; the clock is inside the curfew.
        clear_in(&SMUGGLED);
        clear_hauls();
        let mut app = alley_app_with(Some(store.clone()), 23.0 * 60.0 + 40.0, true);
        std::thread::sleep(std::time::Duration::from_millis(1_050));
        app.update();
        assert_eq!(haul_of(cid), vec![("VenomousTentacula".to_owned(), 2)], "tonight's haul still tracked after the restart");
        assert_eq!(store.call_blocking(|r| r.load_night_goods().unwrap()).unwrap().len(), 1, "and its row kept");
        // The catch seizes the haul and keeps the student's own hair.
        let mut inv = Inventory { items: crate::trade::stacks(&[("VenomousTentacula", 2), ("Unicorn_Byproduct", 2)]), ..default() };
        let s = seize_on_catch(&mut inv, cid, 1);
        assert_eq!((s.items.clone(), s.forget), (vec![("VenomousTentacula".to_owned(), 2)], true));
        assert_eq!((inv.qty("VenomousTentacula"), inv.qty("Unicorn_Byproduct")), (0, 2));
        // By day (a restart after the curfew ended) the stale row is still dropped.
        store.save("pick2", move |r| r.commit_school(acct, cid, None, &[SchoolOp::NightGoods { kind: "haul".into(), item: "VenomousTentacula".into(), qty: 1 }], 6).map(|_| ()));
        drop(app);
        clear_hauls();
        let mut app = alley_app_with(Some(store.clone()), 9.0 * 60.0, true);
        std::thread::sleep(std::time::Duration::from_millis(1_050));
        app.update();
        assert!(haul_of(cid).is_empty(), "a haul from a night that is over is not kept");
        assert!(store.call_blocking(|r| r.load_night_goods().unwrap()).unwrap().is_empty());
        drop(app);
        set_heat_for_test(0);
        thread.shutdown();
    }

    #[test]
    fn ledger_reasons() {
        let mut inv = Inventory { money: 300, items: crate::trade::stacks(&[("Thestral_Byproduct", 3)]), ..default() };
        assert_eq!(settle_sale(&mut inv, "Thestral_Byproduct", 2, 56, false, 0), SaleOutcome::Paid { sold: 2, gold: 112 });
        assert!(inv.ledger.peek().contains(&("smuggler".into(), 112)));
        assert_eq!(settle_sale(&mut inv, "Thestral_Byproduct", 1, 56, true, 60), SaleOutcome::Raided { seized: 1, fined: 60 });
        assert!(inv.ledger.peek().contains(&("fine".into(), -60)));
        assert_eq!(inv.qty("Thestral_Byproduct"), 0);
        let mut line = Line { item: "Graphorn_Byproduct".into(), left: 2 };
        assert_eq!(settle_buy(&mut inv, &mut line, 1, 224), Ok(224));
        assert!(inv.ledger.peek().contains(&("smuggler_buy".into(), -224)));
        assert_eq!((inv.qty("Graphorn_Byproduct"), line.left, inv.money), (1, 1, 300 + 112 - 60 - 224));
        assert!(settle_buy(&mut inv, &mut line, 2, 1).is_err(), "only one left");
        assert!(settle_buy(&mut inv, &mut line, 1, 10_000).is_err(), "too dear");
        assert!(!crate::economy::ledger::is_transfer("smuggler") && !crate::economy::ledger::is_transfer("smuggler_buy"));
    }

    /// The smuggler's systems initialise and run in a World (B0001), and he keeps his hours.
    #[test]
    fn smuggler_systems_initialise_and_keep_hours() {
        let _g = lock();
        set_heat_for_test(0);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        let mut data = crate::school::SchoolData::default();
        data.ix.insert("HM_HogsheadAlley".into(), 0);
        data.places.push(crate::school::data::Place { id: "HM_HogsheadAlley".into(), feet: Vec3::new(10.0, 0.0, 5.0), vol: None });
        app.insert_resource(data).insert_resource(crate::clock::GameClock { day: 1, minutes: 23.0 * 60.0, scale: 0.0, days: 4 }).add_plugins(ContrabandPlugin);
        app.update();
        app.update();
        let sm = app.world().resource::<Smuggler>();
        let body = sm.body.expect("out at 23:00");
        // (RC61 follow-ups: a night serial; `OPENHL_SMUGGLER_NIGHT_TRACK=0`: the clock's day count.)
        assert_eq!(sm.night, if switches().night_track { Some(sm.track.serial) } else { Some(4) });
        assert_eq!(sm.lines.len(), 3);
        let npc = app.world().get::<Npc>(body).expect("an NPC body");
        assert_eq!((npc.kind, npc.character.as_str()), (NpcKind::Vendor, SMUGGLER_ID));
        // Dawn: gone.
        app.world_mut().resource_mut::<crate::clock::GameClock>().minutes = 8.0 * 60.0;
        app.world_mut().resource_mut::<crate::clock::GameClock>().days = 5;
        std::thread::sleep(std::time::Duration::from_millis(1_050));
        app.update();
        app.update();
        assert!(app.world().resource::<Smuggler>().body.is_none(), "gone at dawn");
        assert!(app.world().get_entity(body).is_err(), "despawned");
        // Next night but too much heat: he lies low.
        set_heat_for_test(SMUGGLER.get().0.lie_low_at + 4);
        app.world_mut().resource_mut::<crate::clock::GameClock>().minutes = 21.0 * 60.0;
        std::thread::sleep(std::time::Duration::from_millis(1_050));
        app.update();
        assert!(app.world().resource::<Smuggler>().body.is_none(), "lying low");
        set_heat_for_test(0);
    }

    /// A sale and a buy through the request queue, at his table at night, and refusals by day, out of
    /// reach and while Dark.
    #[test]
    fn trades_at_his_table() {
        let _g = lock();
        set_heat_for_test(0);
        QUEUE.lock().unwrap().clear();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        let at = Vec3::new(0.0, 0.0, 0.0);
        app.insert_resource(Smuggler { at: Some(at), body: Some(Entity::PLACEHOLDER), lines: vec![Line { item: "Graphorn_Byproduct".into(), left: 2 }], book: Book { loaded: true, ..default() }, ..default() });
        app.add_systems(Update, handle);
        let body = at + Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let p = app
            .world_mut()
            .spawn((
                PlayerName("Ada".into()),
                ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(7), placed: true, spawned_at: 0.0, cell: None },
                Inventory { money: 500, items: crate::trade::stacks(&[("Unicorn_Byproduct", 3), ("Fluxweed_Byproduct", 2)]), ..default() },
                Position(body + Vec3::X * 2.0),
                PlayerId(42),
            ))
            .id();
        assert!(claim_open(p, SMUGGLER_ID) && !claim_open(p, "PercivalPippin"));
        app.update();
        assert!(app.world().get::<crate::inventory::VendorSession>(p).is_some_and(|s| s.0 == SMUGGLER_ID), "his screen opened: a selling session");
        // He doesn't buy legal goods.
        assert!(claim_sell(p, SMUGGLER_ID, "Fluxweed_Byproduct", 1));
        app.update();
        assert_eq!(app.world().get::<Inventory>(p).unwrap().qty("Fluxweed_Byproduct"), 2);
        // A sale of contraband: paid at his price.
        app.world_mut().resource_mut::<Smuggler>().force_raid = Some(false);
        assert!(claim_sell(p, SMUGGLER_ID, "Unicorn_Byproduct", 1));
        app.update();
        let inv = app.world().get::<Inventory>(p).unwrap();
        assert_eq!(inv.qty("Unicorn_Byproduct"), 2);
        let sm = app.world().resource::<Smuggler>();
        // (No item catalog here: every item is priced at the 2 g floor.)
        let t = SmugglerTable::default();
        assert_eq!((sm.sales, sm.book.paid), (1, buy_unit(&t, 2, 1, false, 0)));
        assert_eq!(inv.money, 500 + sm.book.paid);
        let money = inv.money;
        // A buy from his table (no Exchange: scarce).
        assert!(claim_buy(p, SMUGGLER_ID, "Graphorn_Byproduct", 1));
        app.update();
        let inv = app.world().get::<Inventory>(p).unwrap();
        assert_eq!((inv.qty("Graphorn_Byproduct"), inv.money), (1, money - sell_unit(&t, 2, 0, 0)));
        assert_eq!(app.world().resource::<Smuggler>().lines[0].left, 1);
        let key = char_key(None, p);
        assert_eq!(smuggled_of(key), vec![("Graphorn_Byproduct".to_owned(), 1)], "rule B: tracked as his goods");
        take_in(&SMUGGLED, key);
        // An Auror raid: the goods seized, a fine, the Dark flag, more heat.
        app.world_mut().resource_mut::<Smuggler>().force_raid = Some(true);
        let before = app.world().get::<Inventory>(p).unwrap().money;
        assert!(claim_sell(p, SMUGGLER_ID, "Unicorn_Byproduct", 2));
        app.update();
        let inv = app.world().get::<Inventory>(p).unwrap();
        assert_eq!((inv.qty("Unicorn_Byproduct"), inv.money), (0, before - t.fine_per_year), "seized and fined (Year 1)");
        assert!(app.world().get::<crate::conduct::DarkFlag>(p).is_some(), "marked Dark");
        assert_eq!((app.world().resource::<Smuggler>().raids, heat()), (1, t.raid_heat));
        set_heat_for_test(0);
        app.world_mut().entity_mut(p).remove::<crate::conduct::DarkFlag>();
        // Out of reach.
        app.world_mut().get_mut::<Position>(p).unwrap().0 = body + Vec3::X * 20.0;
        assert!(claim_buy(p, SMUGGLER_ID, "Graphorn_Byproduct", 1));
        app.update();
        assert_eq!(app.world().get::<Inventory>(p).unwrap().qty("Graphorn_Byproduct"), 1, "too far away");
        // Dark: refused.
        app.world_mut().get_mut::<Position>(p).unwrap().0 = body;
        app.world_mut().entity_mut(p).insert(crate::conduct::DarkFlag { until: now() + 600 });
        assert!(claim_buy(p, SMUGGLER_ID, "Graphorn_Byproduct", 1));
        app.update();
        assert_eq!(app.world().get::<Inventory>(p).unwrap().qty("Graphorn_Byproduct"), 1, "he won't deal with a Dark player");
        app.world_mut().entity_mut(p).remove::<crate::conduct::DarkFlag>();
        // By day (he's gone): refused, and an open ends the session.
        app.world_mut().resource_mut::<Smuggler>().body = None;
        assert!(claim_buy(p, SMUGGLER_ID, "Graphorn_Byproduct", 1) && claim_open(p, SMUGGLER_ID));
        app.update();
        assert_eq!(app.world().get::<Inventory>(p).unwrap().qty("Graphorn_Byproduct"), 1);
        assert!(app.world().get::<crate::inventory::VendorSession>(p).is_none());
        QUEUE.lock().unwrap().clear();
    }
}
