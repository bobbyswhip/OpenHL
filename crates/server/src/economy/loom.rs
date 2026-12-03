//! Economy Stage F (docs/design/economy.md §5.3): the **Enchanted Loom**. Gear upgrades and traits
//! on HL's own tables:
//!
//! - `GearStatUpgrade` (38 rows: rarity × stat × level → by-products, × [`BYPRODUCT_MUL`]). Rare, Epic and
//!   Legendary gear only (HL has no rows for Common or Basic). Each level also costs the Loom's fee
//!   ([`FEE_RARE`] / [`FEE_EPIC`] / [`FEE_LEGENDARY`], a gold sink, §1.4) and Moonstone
//!   ([`MOONSTONE`], HL's conjuring material: the Loom stands in the Room of Requirement).
//! - `GearTraitRecipeDefinition` (75 traits): the `Recipe_GearTrait_*` item (dungeon caches and
//!   bosses, tradeable) and its by-product, both consumed, plus [`TRAIT_FEE`] × tier.
//! - Level 3 on Epic and Legendary gear, and every trait, need an **Enchanting master**
//!   (`crate::crafts`): the owner, or a master standing by who offered with `/loom assist <name>`.
//! - Worked gear becomes a **bound instance** (`shared::inventory::GearInst`): it never re-enters a
//!   stack, so no stack-based path (trade, Owl Post, Exchange, bank, shops) can move it.
//!
//! Combat effect (ours, the same flat posture as `shared::inventory::GearPower`): each level adds
//! [`LEVEL_PCT`] × the rarity's step to that stat; a trait adds its tier × [`TRAIT_PCT`] to defence
//! (HL's `Armor_*` traits) or offence (the rest).
//!
//! Where: the Room of Requirement; while the Room is closed, Gladrags Wizardwear in Hogsmeade
//! ([`OUTSIDE_ROOM`], [`place`]).
//!
//! Escapes: `OPENHL_LOOM=0` closes the Loom (no new upgrades or traits; pieces already worked keep
//! their levels); `OPENHL_GEAR_BINDING=0` stops Epic and Legendary gear binding on equip.

use std::collections::HashMap;

use rusqlite::Connection;
use shared::{
    appearance::GearSlot,
    crafts::{Craft, GearRef, GearStat, LoomCost, LoomPiece, LoomTrait},
    inventory::{GearInst, Rarity},
};

use crate::inventory::{GearCatalog, Inventory};

pub mod tuning {
    shared::tunables! {
        prefix = "loom";
        /// Galleons per Loom level on a Rare piece (economy.md §1.4).
        #[prop(unit = "g", min = 0.0)]
        pub static FEE_RARE: u32 = 10;
        /// Galleons per Loom level on an Epic piece.
        #[prop(unit = "g", min = 0.0)]
        pub static FEE_EPIC: u32 = 25;
        /// Galleons per Loom level on a Legendary piece.
        #[prop(unit = "g", min = 0.0)]
        pub static FEE_LEGENDARY: u32 = 50;
        /// Loom-sink pass: HL's by-products per Loom level (`GearStatUpgrade`) × this, for the by-products a kept
        /// beast grows every cycle (hair shed once a day, `vivarium.shed`, stays at HL's count). HL's counts are a
        /// single player's; here one keeper's beasts grow for about ten students, and at × 1 the Loom took 38-43 of
        /// a 4-beast keeper's 105 a day (`economy::sim_loom`). 1: HL's counts.
        #[prop(min = 1.0, max = 10.0)]
        pub static BYPRODUCT_MUL: u32 = 3;
        /// Moonstone per Loom level 1, 2 and 3 (`a,b,c`).
        #[prop()]
        pub static MOONSTONE: String = "2,5,10".to_owned();
        /// Offence or defence % one Loom level adds, × the rarity's step (Rare 1, Epic 1.5, Legendary 2).
        #[prop(unit = "%", min = 0.0, max = 10.0)]
        pub static LEVEL_PCT: f32 = 1.0;
        /// Offence or defence % per trait tier (`_1` .. `_3`).
        #[prop(unit = "%", min = 0.0, max = 10.0)]
        pub static TRAIT_PCT: f32 = 1.0;
        /// Galleons per trait tier to weave a trait in.
        #[prop(unit = "g", min = 0.0)]
        pub static TRAIT_FEE: u32 = 10;
        /// The Loom stands in the Room of Requirement (HL's); off: it works anywhere.
        #[prop()]
        pub static REQUIRE_ROOM: bool = true;
        /// Loom-sink pass: while the Room of Requirement is closed (`ror.enabled` false), the Loom works at
        /// Gladrags Wizardwear in Hogsmeade (by its shopkeeper, or within 25 m of its door), so kept beasts'
        /// by-products have their HL use. false: in the Room only.
        #[prop()]
        pub static OUTSIDE_ROOM: bool = true;
        /// How close an assisting Enchanting master must stand.
        #[prop(unit = "m", min = 0.0)]
        pub static ASSIST_M: f32 = 8.0;
        /// How long a master's `/loom assist` offer lasts.
        #[prop(unit = "s", min = 0.0)]
        pub static ASSIST_S: f32 = 120.0;
    }
}
pub use tuning::*;

/// `OPENHL_LOOM=0`: the Loom is closed (no new upgrades or traits).
pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_LOOM")
}

/// Loom-sink pass: the shopkeeper whose shop keeps the Loom while the Room is closed (HL's Gladrags Wizardwear).
pub const SHOP: &str = "AugustusHill";

/// Loom-sink pass: the Loom works at Gladrags ([`OUTSIDE_ROOM`] while the Room is closed).
pub fn outside_room() -> bool {
    !shared::ror::enabled() && OUTSIDE_ROOM.get()
}

/// The Loom can be worked somewhere on this server: it is on, and the Room is open, or it works outside it.
pub fn reachable() -> bool {
    enabled() && (!REQUIRE_ROOM.get() || shared::ror::enabled() || outside_room())
}

/// Where a Loom job may be done: anywhere when the Room isn't required, in the Room, or at Gladrags while the
/// Room is closed (`outside`, [`outside_room`]). The refusal says where the Loom is.
pub fn place(require_room: bool, room_open: bool, outside: bool, in_room: bool, at_shop: bool) -> Result<(), &'static str> {
    if !require_room || in_room || (outside && at_shop) {
        return Ok(());
    }
    Err(if outside {
        "the Enchanted Loom is at Gladrags Wizardwear in Hogsmeade"
    } else if room_open {
        "the Enchanted Loom is in the Room of Requirement"
    } else {
        "the Enchanted Loom is in the Room of Requirement, which is closed on this server"
    })
}

/// `OPENHL_GEAR_BINDING=0`: Epic and Legendary gear doesn't bind on equip (progression.md §6.5).
pub fn binding() -> bool {
    shared::social::env_on("OPENHL_GEAR_BINDING")
}

/// Gear of this rarity binds when worn (progression.md §6.5: Extraordinary = Epic and up).
pub fn binds_on_equip(r: Rarity) -> bool {
    binding() && matches!(r, Rarity::Epic | Rarity::Legendary)
}

/// One HL trait recipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraitRow {
    /// HL `GearAbility` (`Gear_Armor_Troll_2`).
    pub ability: String,
    pub tier: u8,
    pub components: Vec<(String, u32)>,
}

/// HL's Loom tables.
#[derive(bevy::prelude::Resource, Clone, Debug, Default)]
pub struct LoomCatalog {
    upgrades: HashMap<(Rarity, GearStat, u8), Vec<(String, u32)>>,
    /// By `Recipe_GearTrait_*` item id.
    pub traits: HashMap<String, TraitRow>,
}

impl LoomCatalog {
    pub fn load(c: &Connection) -> Self {
        let mut out = LoomCatalog::default();
        if let Ok(mut s) = c.prepare("SELECT Rarity, StatType, Upgrade, ItemID, Cost FROM GearStatUpgrade") {
            let rows = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?)));
            for (rarity, stat, level, item, cost) in rows.into_iter().flatten().flatten() {
                let (Some(stat), Ok(level)) = (GearStat::from_hl(stat), u8::try_from(level)) else { continue };
                out.upgrades.entry((Rarity::from_db(&rarity), stat, level)).or_default().push((item, cost.max(1) as u32));
            }
        }
        let cols: String = (1..=6).map(|i| format!(", Component{i}, Quantity{i}")).collect();
        if let Ok(mut s) = c.prepare(&format!("SELECT GearAbility, RecipeItem{cols} FROM GearTraitRecipeDefinition")) {
            let rows = s.query_map([], |r| {
                let mut comps = vec![];
                for i in 0..6 {
                    if let (Some(item), Some(q)) = (r.get::<_, Option<String>>(2 + 2 * i)?, r.get::<_, Option<i64>>(3 + 2 * i)?) {
                        comps.push((item, q.max(1) as u32));
                    }
                }
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, comps))
            });
            for (ability, recipe, components) in rows.into_iter().flatten().flatten() {
                let Some(recipe) = recipe else { continue };
                let tier = ability.rsplit('_').next().and_then(|t| t.parse().ok()).unwrap_or(1u8).clamp(1, 3);
                out.traits.insert(recipe, TraitRow { ability, tier, components });
            }
        }
        for v in out.upgrades.values_mut() {
            v.sort();
        }
        bevy::log::info!("loom: {} upgrade steps, {} trait recipes (HL GearStatUpgrade / GearTraitRecipeDefinition)", out.upgrades.len(), out.traits.len());
        out
    }

    /// HL's by-products for one level (`None`: HL's Loom doesn't work this rarity).
    pub fn upgrade_items(&self, r: Rarity, stat: GearStat, level: u8) -> Option<&[(String, u32)]> {
        self.upgrades.get(&(r, stat, level)).map(Vec::as_slice)
    }

    /// A rarity the Loom works.
    pub fn works(&self, r: Rarity) -> bool {
        self.upgrades.keys().any(|k| k.0 == r)
    }

    #[cfg(test)]
    pub fn for_test(upgrades: Vec<((Rarity, GearStat, u8), Vec<(&str, u32)>)>, traits: Vec<(&str, &str, Vec<(&str, u32)>)>) -> Self {
        LoomCatalog {
            upgrades: upgrades.into_iter().map(|(k, v)| (k, v.into_iter().map(|(i, q)| (i.to_owned(), q)).collect())).collect(),
            traits: traits
                .into_iter()
                .map(|(recipe, ability, c)| {
                    let tier = ability.rsplit('_').next().and_then(|t| t.parse().ok()).unwrap_or(1u8);
                    (recipe.to_owned(), TraitRow { ability: ability.to_owned(), tier, components: c.into_iter().map(|(i, q)| (i.to_owned(), q)).collect() })
                })
                .collect(),
        }
    }
}

/// The Loom's fee for one level on a piece of this rarity.
pub fn fee(r: Rarity) -> u32 {
    match r {
        Rarity::Rare => FEE_RARE.get(),
        Rarity::Epic => FEE_EPIC.get(),
        Rarity::Legendary => FEE_LEGENDARY.get(),
        _ => 0,
    }
}

/// Moonstone for Loom level 1..=3.
pub fn moonstone(level: u8) -> u32 {
    let v: Vec<u32> = MOONSTONE.get().split(',').filter_map(|s| s.trim().parse().ok()).collect();
    v.get(level.saturating_sub(1) as usize).copied().unwrap_or(0)
}

/// The rarity's step for [`LEVEL_PCT`].
fn rarity_step(r: Rarity) -> f32 {
    match r {
        Rarity::Rare => 1.0,
        Rarity::Epic => 1.5,
        Rarity::Legendary => 2.0,
        _ => 0.0,
    }
}

/// What a worked piece adds on top of its rarity: (offence %, defence %).
pub fn bonus(g: &GearInst, r: Rarity) -> (f32, f32) {
    let step = LEVEL_PCT.get() * rarity_step(r);
    let (mut off, mut def) = (g.off as f32 * step, g.def as f32 * step);
    if let Some(t) = &g.trait_id {
        let tier = t.rsplit('_').next().and_then(|n| n.parse::<f32>().ok()).unwrap_or(1.0);
        if t.starts_with("Gear_Armor_") {
            def += tier * TRAIT_PCT.get();
        } else {
            off += tier * TRAIT_PCT.get();
        }
    }
    (off, def)
}

/// A server-unique instance id (Unix ms × 4096 + a counter: increasing across restarts).
pub fn new_iid() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as u64) << 12;
    let mut cur = NEXT.load(Ordering::Relaxed);
    loop {
        let next = cur.max(base) + 1;
        match NEXT.compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next & ((1 << 62) - 1),
            Err(c) => cur = c,
        }
    }
}

/// A piece as the Loom sees it: (rarity, slot, offence, defence, trait).
fn look(inv: &Inventory, cat: &GearCatalog, r: &GearRef) -> Result<(String, Rarity, GearSlot, u8, u8, Option<String>), String> {
    match r {
        GearRef::Carried(id) => {
            let slot = cat.slot_of(id).ok_or("that isn't gear")?;
            if inv.qty(id) == 0 {
                return Err("you don't carry that".into());
            }
            Ok((id.clone(), cat.rarity_of(id), slot, 0, 0, None))
        }
        GearRef::Inst(iid) => {
            let g = inv.gear.iter().find(|g| g.iid == *iid).ok_or("you don't have that piece")?;
            let slot = cat.slot_of(&g.id).ok_or("that isn't gear")?;
            Ok((g.id.clone(), cat.rarity_of(&g.id), slot, g.off, g.def, g.trait_id.clone()))
        }
        GearRef::Worn(s) => {
            let slot = *GearSlot::ALL.get(*s as usize).ok_or("no such slot")?;
            let id = inv.equipped[slot as usize].clone().ok_or("nothing is worn there")?;
            match worn_inst(inv, cat, slot) {
                Some(i) => {
                    let g = &inv.gear[i];
                    Ok((id, cat.rarity_of(&g.id), slot, g.off, g.def, g.trait_id.clone()))
                }
                None => Ok((id.clone(), cat.rarity_of(&id), slot, 0, 0, None)),
            }
        }
    }
}

/// The index of the instance worn in `slot`, if the worn piece is one.
pub fn worn_inst(inv: &Inventory, cat: &GearCatalog, slot: GearSlot) -> Option<usize> {
    inv.gear.iter().position(|g| g.worn && cat.slot_of(&g.id) == Some(slot))
}

/// Turns the referenced piece into an instance (bound) and returns its index.
fn materialise(inv: &mut Inventory, cat: &GearCatalog, r: &GearRef) -> Result<usize, String> {
    match r {
        GearRef::Carried(id) => {
            if inv.take(id, 1) != 1 {
                return Err("you don't carry that".into());
            }
            inv.gear.push(GearInst { iid: new_iid(), id: id.clone(), bound: true, ..Default::default() });
            Ok(inv.gear.len() - 1)
        }
        GearRef::Inst(iid) => inv.gear.iter().position(|g| g.iid == *iid).ok_or_else(|| "you don't have that piece".into()),
        GearRef::Worn(s) => {
            let slot = *GearSlot::ALL.get(*s as usize).ok_or("no such slot")?;
            if let Some(i) = worn_inst(inv, cat, slot) {
                return Ok(i);
            }
            let id = inv.equipped[slot as usize].clone().ok_or("nothing is worn there")?;
            inv.gear.push(GearInst { iid: new_iid(), id, bound: true, worn: true, ..Default::default() });
            Ok(inv.gear.len() - 1)
        }
    }
}

/// Who the Loom job is for.
#[derive(Clone, Copy, Debug, Default)]
pub struct Worker {
    /// The owner is an Enchanting master (or mastery is off).
    pub master: bool,
    /// An Enchanting master stands by and offered.
    pub assisted: bool,
    /// rc98 (progression §7.1, Enchanting 50): the worker re-weaves a trait for `crafts.tier_reweave_cut` less gold.
    pub reweave_cut: bool,
}

/// A done Loom job.
#[derive(Clone, Debug, PartialEq)]
pub struct Worked {
    pub iid: u64,
    pub text: String,
    /// Enchanting difficulty (for skill gain).
    pub difficulty: u32,
}

fn missing(inv: &Inventory, items: &[(String, u32)], gold: u32) -> Option<String> {
    let mut miss: Vec<String> = items.iter().filter(|(i, q)| inv.qty(i) < *q).map(|(i, q)| format!("{} x {i}", q - inv.qty(i))).collect();
    if inv.money < gold {
        miss.push(format!("{} Galleons", gold - inv.money));
    }
    (!miss.is_empty()).then(|| format!("missing {}", miss.join(", ")))
}

/// Loom-sink pass: the multiplier on HL's count of `item` ([`BYPRODUCT_MUL`]; 1 for hair a beast sheds once a day).
pub fn byproduct_mul(item: &str) -> u32 {
    if crate::vivarium::SHED.get().0.sheds(item) { 1 } else { BYPRODUCT_MUL.get().max(1) }
}

/// The full cost of one more level of `stat` on a piece of rarity `r` now at `level`.
pub fn upgrade_cost(loom: &LoomCatalog, r: Rarity, stat: GearStat, level: u8) -> Option<(Vec<(String, u32)>, u32, bool)> {
    let next = level.checked_add(1).filter(|n| *n <= 3)?;
    let mut items: Vec<(String, u32)> = loom.upgrade_items(r, stat, next)?.iter().map(|(i, q)| (i.clone(), q * byproduct_mul(i))).collect();
    let m = moonstone(next);
    if m > 0 {
        items.push(("Moonstone".into(), m));
    }
    let needs_master = next == 3 && matches!(r, Rarity::Epic | Rarity::Legendary);
    Some((items, fee(r), needs_master))
}

/// Gear pass: [`upgrade_cost`] with a spare piece unpicked into thread: one unit off the by-product the level takes most
/// of among those a beast grows every cycle. Shed hair, Moonstone and the fee are unchanged.
pub fn unpick_cost(loom: &LoomCatalog, r: Rarity, stat: GearStat, level: u8) -> Option<(Vec<(String, u32)>, u32, bool)> {
    let (mut items, gold, needs_master) = upgrade_cost(loom, r, stat, level)?;
    let most = items.iter().enumerate().filter(|(_, (i, _))| i != "Moonstone" && byproduct_mul(i) > 1).max_by_key(|(k, (_, q))| (*q, std::cmp::Reverse(*k))).map(|(k, _)| k);
    if let Some(k) = most {
        items[k].1 -= 1;
        items.retain(|(_, q)| *q > 0);
    }
    Some((items, gold, needs_master))
}

/// Gear pass: a carried piece the Loom may unpick for work on a piece of rarity `r`: plain gear (not worked or worn) of
/// that rarity or finer.
pub fn unpicks(cat: &GearCatalog, piece: &str, r: Rarity) -> Result<(), String> {
    if cat.slot_of(piece).is_none() {
        return Err(format!("{piece} isn't gear"));
    }
    if cat.rarity_of(piece) < r {
        return Err(format!("unpick a {} piece or finer for that", r.name()));
    }
    Ok(())
}

/// Gear pass: `/loom unpick <piece> <gear> off|def` as (piece, gear, stat); `Some(Err)` the usage. The client parses no
/// `unpick`, so the line reaches the server as chat ([`intercept`]).
pub fn parse_unpick(line: &str) -> Option<Result<(String, GearRef, GearStat), String>> {
    let w: Vec<&str> = line.split_whitespace().collect();
    if w.len() < 2 || !w[0].eq_ignore_ascii_case("/loom") || !w[1].eq_ignore_ascii_case("unpick") {
        return None;
    }
    let stat = match w.get(4).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("off" | "offence" | "offense" | "o") => Some(GearStat::Offence),
        Some("def" | "defence" | "defense" | "d") => Some(GearStat::Defence),
        _ => None,
    };
    Some(match (w.get(2), w.get(3).and_then(|g| GearRef::parse(g)), stat) {
        (Some(p), Some(g), Some(s)) if w.len() == 5 => Ok(((*p).to_owned(), g, s)),
        _ => Err("Usage: /loom unpick <piece> <gear> off|def".to_owned()),
    })
}

static UNPICKS: std::sync::Mutex<Vec<(bevy::prelude::Entity, String)>> = std::sync::Mutex::new(Vec::new());

/// Gear pass: a chat line from `link` (`plugins`' chat route): `/loom unpick ...` is taken (`true`).
pub fn intercept(link: bevy::prelude::Entity, line: &str) -> bool {
    if parse_unpick(line).is_none() {
        return false;
    }
    UNPICKS.lock().unwrap_or_else(|e| e.into_inner()).push((link, line.to_owned()));
    true
}

/// The `/loom unpick` lines taken since the last call.
pub fn take_unpicks() -> Vec<(bevy::prelude::Entity, String)> {
    std::mem::take(&mut *UNPICKS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// One more Loom level on one stat: checked, paid (by-products, Moonstone, fee through the ledger),
/// and the piece made a bound instance.
pub fn upgrade(loom: &LoomCatalog, cat: &GearCatalog, inv: &mut Inventory, r: &GearRef, stat: GearStat, who: Worker) -> Result<Worked, String> {
    upgrade_with(loom, cat, inv, r, stat, who, None)
}

/// Gear pass (`/loom unpick <piece> <gear> off|def`): [`upgrade`] with the carried `piece` unpicked into thread
/// ([`unpick_cost`]).
pub fn unpick(loom: &LoomCatalog, cat: &GearCatalog, inv: &mut Inventory, piece: &str, r: &GearRef, stat: GearStat, who: Worker) -> Result<Worked, String> {
    upgrade_with(loom, cat, inv, r, stat, who, Some(piece))
}

fn upgrade_with(loom: &LoomCatalog, cat: &GearCatalog, inv: &mut Inventory, r: &GearRef, stat: GearStat, who: Worker, piece: Option<&str>) -> Result<Worked, String> {
    if !enabled() {
        return Err("the Loom is closed".into());
    }
    let (id, rarity, _, off, def, _) = look(inv, cat, r)?;
    if !loom.works(rarity) {
        return Err(format!("the Loom works Rare, Epic and Legendary gear, not {}", rarity.name()));
    }
    let level = if stat == GearStat::Offence { off } else { def };
    let cost = if piece.is_some() { unpick_cost(loom, rarity, stat, level) } else { upgrade_cost(loom, rarity, stat, level) };
    let (items, gold, needs_master) = cost.ok_or("that is already at level 3")?;
    if needs_master && crate::crafts::mastery_on() && !who.master && !who.assisted {
        return Err("level 3 on Epic and Legendary gear needs an Enchanting master (yours, or one who offers: /loom assist <your name>)".into());
    }
    if let Some(p) = piece {
        if upgrade_cost(loom, rarity, stat, level).is_some_and(|full| full.0 == items) {
            return Err("that level takes no thread".into());
        }
        unpicks(cat, p, rarity)?;
        // The piece being worked, when it is a carried one of the same kind, is not the one unpicked.
        let keep = u32::from(matches!(r, GearRef::Carried(c) if c == p));
        if inv.qty(p) <= keep {
            return Err(format!("you don't carry a spare {p}"));
        }
    }
    if let Some(m) = missing(inv, &items, gold) {
        return Err(m);
    }
    for (i, q) in &items {
        inv.take(i, *q);
    }
    if let Some(p) = piece {
        inv.take(p, 1);
    }
    if gold > 0 && !crate::economy::debit(inv, gold, crate::economy::Reason::Kind("loom")) {
        return Err("not enough Galleons".into());
    }
    let ix = materialise(inv, cat, r)?;
    let g = &mut inv.gear[ix];
    g.bound = true;
    let next = level + 1;
    match stat {
        GearStat::Offence => g.off = next,
        GearStat::Defence => g.def = next,
    }
    let what = if stat == GearStat::Offence { "offence" } else { "defence" };
    let text = match piece {
        Some(p) => format!("{id}: {what} level {next}, {p} unpicked"),
        None => format!("{id}: {what} level {next}"),
    };
    Ok(Worked { iid: g.iid, text, difficulty: difficulty(rarity, next) })
}

/// Weaves a trait in (replacing any other), consuming its recipe and by-products.
pub fn weave(loom: &LoomCatalog, cat: &GearCatalog, inv: &mut Inventory, r: &GearRef, recipe: &str, who: Worker) -> Result<Worked, String> {
    if !enabled() {
        return Err("the Loom is closed".into());
    }
    let t = loom.traits.get(recipe).ok_or("that isn't a gear trait recipe")?.clone();
    let (id, rarity, _, _, _, old_trait) = look(inv, cat, r)?;
    if !loom.works(rarity) {
        return Err(format!("the Loom works Rare, Epic and Legendary gear, not {}", rarity.name()));
    }
    if crate::crafts::mastery_on() && !who.master && !who.assisted {
        return Err("weaving a trait needs an Enchanting master (yours, or one who offers: /loom assist <your name>)".into());
    }
    let (items, mut gold) = trait_cost(&t, recipe);
    // rc98: a re-weave (the piece already has a trait) by a skilled weaver costs less gold (a smaller sink, no faucet).
    if who.reweave_cut && old_trait.is_some() {
        gold = reweave_gold(gold);
    }
    if let Some(m) = missing(inv, &items, gold) {
        return Err(m);
    }
    for (i, q) in &items {
        inv.take(i, *q);
    }
    if gold > 0 && !crate::economy::debit(inv, gold, crate::economy::Reason::Kind("loom")) {
        return Err("not enough Galleons".into());
    }
    let ix = materialise(inv, cat, r)?;
    let g = &mut inv.gear[ix];
    g.bound = true;
    g.trait_id = Some(t.ability.clone());
    Ok(Worked { iid: g.iid, text: format!("{id}: {} woven in", t.ability), difficulty: 10 + 20 * t.tier as u32 })
}

/// rc98: a re-weave's fee at Enchanting 50 (`crafts.tier_reweave_cut` off, rounded up).
pub fn reweave_gold(gold: u32) -> u32 {
    (gold as f32 * (1.0 - crate::crafts::TIER_REWEAVE_CUT.get().clamp(0.0, 1.0))).ceil() as u32
}

/// A trait's items (the recipe itself + HL's components) and fee.
pub fn trait_cost(t: &TraitRow, recipe: &str) -> (Vec<(String, u32)>, u32) {
    let mut items = vec![(recipe.to_owned(), 1)];
    items.extend(t.components.iter().cloned());
    (items, TRAIT_FEE.get() * t.tier as u32)
}

/// Enchanting difficulty of a level (progression.md §7.1's orange / yellow / grey bands).
pub fn difficulty(r: Rarity, level: u8) -> u32 {
    let base = match r {
        Rarity::Rare => 0,
        Rarity::Epic => 25,
        Rarity::Legendary => 50,
        _ => 0,
    };
    base + 12 * level.saturating_sub(1) as u32
}

/// The Loom screen: every Rare-or-finer piece carried, worn or instanced, with its next costs.
pub fn pieces(loom: &LoomCatalog, cat: &GearCatalog, inv: &Inventory) -> Vec<LoomPiece> {
    let cost = |r: Rarity, stat: GearStat, level: u8| {
        upgrade_cost(loom, r, stat, level).map(|(items, gold, needs_master)| LoomCost { items: items.into_iter().map(|(i, q)| (i.clone(), q, inv.qty(&i))).collect(), gold, needs_master })
    };
    let mut out = vec![];
    for (s, id) in inv.equipped.iter().enumerate() {
        let Some(id) = id else { continue };
        let slot = GearSlot::ALL[s];
        let (off, def, trait_id, bound) = worn_inst(inv, cat, slot).map_or((0, 0, None, false), |i| {
            let g = &inv.gear[i];
            (g.off, g.def, g.trait_id.clone(), g.bound)
        });
        let r = cat.rarity_of(id);
        if loom.works(r) {
            out.push(LoomPiece { gear: GearRef::Worn(s as u8), id: id.clone(), rarity: r, off, def, trait_id, bound, next_off: cost(r, GearStat::Offence, off), next_def: cost(r, GearStat::Defence, def) });
        }
    }
    for g in inv.gear.iter().filter(|g| !g.worn) {
        let r = cat.rarity_of(&g.id);
        if loom.works(r) {
            out.push(LoomPiece { gear: GearRef::Inst(g.iid), id: g.id.clone(), rarity: r, off: g.off, def: g.def, trait_id: g.trait_id.clone(), bound: g.bound, next_off: cost(r, GearStat::Offence, g.off), next_def: cost(r, GearStat::Defence, g.def) });
        }
    }
    for s in &inv.items {
        let r = cat.rarity_of(&s.id);
        if cat.slot_of(&s.id).is_some() && loom.works(r) {
            out.push(LoomPiece { gear: GearRef::Carried(s.id.clone()), id: s.id.clone(), rarity: r, off: 0, def: 0, trait_id: None, bound: false, next_off: cost(r, GearStat::Offence, 0), next_def: cost(r, GearStat::Defence, 0) });
        }
    }
    out
}

/// The trait recipes carried, with what weaving each costs.
pub fn traits(loom: &LoomCatalog, inv: &Inventory) -> Vec<LoomTrait> {
    let mut out: Vec<LoomTrait> = inv
        .items
        .iter()
        .filter_map(|s| {
            let t = loom.traits.get(&s.id)?;
            let (items, gold) = trait_cost(t, &s.id);
            Some(LoomTrait { recipe: s.id.clone(), ability: t.ability.clone(), cost: LoomCost { items: items.into_iter().map(|(i, q)| (i.clone(), q, inv.qty(&i))).collect(), gold, needs_master: true } })
        })
        .collect();
    out.sort_by(|a, b| a.recipe.cmp(&b.recipe));
    out
}

/// The skill a Loom job trains.
pub const CRAFT: Craft = Craft::Enchanting;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn hl_rare() -> LoomCatalog {
        // HL's rows for Rare and Epic offence/defence (`GearStatUpgrade`, owner's data 2026-10-31).
        LoomCatalog::for_test(
            vec![
                ((Rarity::Rare, GearStat::Offence, 1), vec![("Jobberknoll_Byproduct", 1)]),
                ((Rarity::Rare, GearStat::Offence, 2), vec![("Jobberknoll_Byproduct", 2)]),
                ((Rarity::Rare, GearStat::Offence, 3), vec![("Diricawl_Byproduct", 1), ("Jobberknoll_Byproduct", 2)]),
                ((Rarity::Rare, GearStat::Defence, 1), vec![("Mooncalf_Byproduct", 1)]),
                ((Rarity::Epic, GearStat::Offence, 1), vec![("Jobberknoll_Byproduct", 2)]),
                ((Rarity::Epic, GearStat::Offence, 2), vec![("Jobberknoll_Byproduct", 2), ("Niffler_Byproduct", 1)]),
                ((Rarity::Epic, GearStat::Offence, 3), vec![("Jobberknoll_Byproduct", 2), ("Niffler_Byproduct", 1), ("Toad_Byproduct", 1)]),
            ],
            vec![("Recipe_GearTrait_Armor_Troll_1", "Gear_Armor_Troll_1", vec![("Puffskein_Byproduct", 1)])],
        )
    }

    #[test]
    fn costs_and_bonus() {
        let l = hl_rare();
        let (items, gold, master) = upgrade_cost(&l, Rarity::Rare, GearStat::Offence, 2).unwrap();
        let m = BYPRODUCT_MUL.get();
        // Shed hair stays at HL's count; what a beast grows every cycle takes the multiplier.
        assert_eq!((byproduct_mul("Unicorn_Byproduct"), byproduct_mul("Thestral_Byproduct"), byproduct_mul("Mooncalf_Byproduct")), (1, 1, m));
        assert_eq!(items, vec![("Diricawl_Byproduct".to_owned(), m), ("Jobberknoll_Byproduct".to_owned(), 2 * m), ("Moonstone".to_owned(), 10)]);
        assert_eq!((gold, master), (10, false));
        assert!(upgrade_cost(&l, Rarity::Epic, GearStat::Offence, 2).unwrap().2, "Epic level 3 needs a master");
        assert!(upgrade_cost(&l, Rarity::Rare, GearStat::Offence, 3).is_none());
        assert!(upgrade_cost(&l, Rarity::Common, GearStat::Offence, 0).is_none());
        let g = GearInst { off: 3, def: 1, trait_id: Some("Gear_Armor_Troll_2".into()), ..Default::default() };
        assert_eq!(bonus(&g, Rarity::Rare), (3.0, 3.0));
        let ids: Vec<u64> = (0..100).map(|_| new_iid()).collect();
        assert!(ids.windows(2).all(|w| w[1] > w[0]), "instance ids increase");
    }

    /// Gear pass: a spare piece unpicked pays one unit of the by-product the level takes most of; shed hair, Moonstone
    /// and the fee stay, so no upgrade costs less gold.
    #[test]
    fn unpicked_thread_pays_one_unit() {
        let mut l = hl_rare();
        l.upgrades.insert((Rarity::Epic, GearStat::Defence, 3), vec![("Fwooper_Byproduct".into(), 1), ("Mooncalf_Byproduct".into(), 2), ("Thestral_Byproduct".into(), 1)]);
        l.upgrades.insert((Rarity::Legendary, GearStat::Defence, 1), vec![("Unicorn_Byproduct".into(), 1)]);
        let m = BYPRODUCT_MUL.get();
        let (full, fee, _) = upgrade_cost(&l, Rarity::Rare, GearStat::Offence, 0).unwrap();
        let (thread, fee2, _) = unpick_cost(&l, Rarity::Rare, GearStat::Offence, 0).unwrap();
        assert_eq!(full, vec![("Jobberknoll_Byproduct".to_owned(), m), ("Moonstone".to_owned(), 2)]);
        assert_eq!(thread, vec![("Jobberknoll_Byproduct".to_owned(), m - 1), ("Moonstone".to_owned(), 2)].into_iter().filter(|(_, q)| *q > 0).collect::<Vec<_>>());
        assert_eq!(fee2, fee, "the same fee");
        let (thread, _, master) = unpick_cost(&l, Rarity::Epic, GearStat::Defence, 2).unwrap();
        assert!(master);
        let get = |i: &str| thread.iter().find(|t| t.0 == i).map_or(0, |t| t.1);
        assert_eq!((get("Fwooper_Byproduct"), get("Mooncalf_Byproduct"), get("Thestral_Byproduct"), get("Moonstone")), (m, 2 * m - 1, 1, 10), "the most-taken by-product; shed hair stays");
        // A level of hair alone takes no thread.
        assert_eq!(unpick_cost(&l, Rarity::Legendary, GearStat::Defence, 0).unwrap().0, upgrade_cost(&l, Rarity::Legendary, GearStat::Defence, 0).unwrap().0);
    }

    /// Gear pass: `/loom unpick <piece> <gear> off|def` takes one spare plain piece of the worked piece's rarity or finer,
    /// with the thinner by-products and the full fee; it refuses a coarser piece, the piece being worked, or none.
    #[test]
    fn unpick_a_spare_piece() {
        use crate::inventory::GearCatalog;
        let l = hl_rare();
        let gc = GearCatalog::for_test(&[("Outfit_1_Rare", GearSlot::Outfit, Rarity::Rare), ("Back_2_Epic", GearSlot::Back, Rarity::Epic), ("Head_3_Common", GearSlot::Head, Rarity::Common)]);
        let m = BYPRODUCT_MUL.get();
        let mut inv = Inventory { money: 100, ..Default::default() };
        for (i, n) in [("Outfit_1_Rare", 1), ("Back_2_Epic", 1), ("Head_3_Common", 1), ("Jobberknoll_Byproduct", m), ("Moonstone", 20)] {
            inv.add(i, n);
        }
        let who = Worker { master: true, ..Default::default() };
        let rare = GearRef::Carried("Outfit_1_Rare".into());
        assert_eq!(unpick(&l, &gc, &mut inv, "Head_3_Common", &rare, GearStat::Offence, who).unwrap_err(), "unpick a Rare piece or finer for that");
        assert_eq!(unpick(&l, &gc, &mut inv, "Outfit_1_Rare", &rare, GearStat::Offence, who).unwrap_err(), "you don't carry a spare Outfit_1_Rare");
        assert_eq!(unpick(&l, &gc, &mut inv, "Moonstone", &rare, GearStat::Offence, who).unwrap_err(), "Moonstone isn't gear");
        let w = unpick(&l, &gc, &mut inv, "Back_2_Epic", &rare, GearStat::Offence, who).unwrap();
        assert_eq!(w.text, "Outfit_1_Rare: offence level 1, Back_2_Epic unpicked");
        assert_eq!((inv.qty("Back_2_Epic"), inv.qty("Jobberknoll_Byproduct"), inv.qty("Moonstone"), inv.money), (0, 1, 18, 100 - FEE_RARE.get()));
        assert_eq!(inv.gear[0].off, 1);
        // Nothing left to unpick.
        let err = unpick(&l, &gc, &mut inv, "Back_2_Epic", &GearRef::Inst(w.iid), GearStat::Offence, who).unwrap_err();
        assert_eq!(err, "you don't carry a spare Back_2_Epic");
    }

    #[test]
    fn unpick_command() {
        assert_eq!(parse_unpick("/loom unpick Back_2_Epic @Outfit off"), Some(Ok(("Back_2_Epic".into(), GearRef::Worn(5), GearStat::Offence))));
        assert_eq!(parse_unpick("/Loom UNPICK Back_2_Epic #42 d"), Some(Ok(("Back_2_Epic".into(), GearRef::Inst(42), GearStat::Defence))));
        assert!(parse_unpick("/loom unpick Back_2_Epic").is_some_and(|r| r.is_err()), "the usage");
        assert_eq!(parse_unpick("/loom up #42 off"), None, "the client's own /loom lines are not taken");
        assert_eq!(parse_unpick("/loomx unpick a b off"), None);
        assert_eq!(shared::crafts::parse_command("/loom unpick Back_2_Epic @Outfit off"), None, "the client sends it as chat");
    }

    /// Loom-sink pass: where a Loom job may be done (require_room, room_open, outside, in_room, at_shop).
    #[test]
    fn where_the_loom_works() {
        // The Room open: in the Room only (Gladrags doesn't keep it then).
        assert!(place(true, true, false, true, false).is_ok());
        assert_eq!(place(true, true, false, false, true), Err("the Enchanted Loom is in the Room of Requirement"));
        // The Room closed, the Loom at Gladrags (the default): at the shop only.
        assert!(place(true, false, true, false, true).is_ok());
        assert_eq!(place(true, false, true, false, false), Err("the Enchanted Loom is at Gladrags Wizardwear in Hogsmeade"));
        // The Room closed and `loom.outside_room` off: nowhere.
        assert!(place(true, false, false, false, true).unwrap_err().contains("closed on this server"));
        // `loom.require_room` off: anywhere.
        assert!(place(false, false, false, false, false).is_ok());
        // The defaults: the Room closed, so the Loom is reachable at Gladrags.
        if !shared::ror::enabled() && OUTSIDE_ROOM.get() && enabled() {
            assert!(outside_room() && reachable());
        }
    }

    /// Loom-sink pass: the Loom destroys what it takes and pays nothing. A Rare piece worked from nothing to level 3
    /// in both stats consumes HL's by-products, the Moonstone and the fee, and the gold only goes down.
    #[test]
    fn a_full_rare_piece_is_a_sink() {
        let mut l = hl_rare();
        // HL's Rare defence 2 and 3 rows (`GearStatUpgrade`), as the server reads them.
        l.upgrades.insert((Rarity::Rare, GearStat::Defence, 2), vec![("Mooncalf_Byproduct".into(), 2)]);
        l.upgrades.insert((Rarity::Rare, GearStat::Defence, 3), vec![("Fwooper_Byproduct".into(), 1), ("Mooncalf_Byproduct".into(), 2)]);
        let mut bp = 0u32;
        let mut moon = 0u32;
        let mut gold = 0u32;
        for stat in [GearStat::Offence, GearStat::Defence] {
            for level in 0..3u8 {
                let (items, fee, master) = upgrade_cost(&l, Rarity::Rare, stat, level).unwrap();
                assert!(!master, "Rare gear never needs a master");
                for (i, q) in items {
                    *(if i == "Moonstone" { &mut moon } else { &mut bp }) += q;
                }
                gold += fee;
            }
        }
        // HL: 1 + 2 + 3 Jobberknoll / Diricawl and 1 + 2 + 3 Mooncalf / Fwooper (× `loom.byproduct_mul`); 2 + 5 + 10
        // Moonstone a stat; 10 g a level.
        assert_eq!((bp, moon, gold), (12 * BYPRODUCT_MUL.get(), 34, 60));
    }
}
