//! rc167 (`scratch/notes/rc167-gear-protocol.md`): dropped gear wears HL's own name, carries a rolled defence and
//! damage % on its id, and its quality is gated by how hard its source is.
//!
//! - **The roll** rides on the stack id (`<GearID>~<defence>.<damage>`, [`shared::inventory::split_roll`]), so a
//!   rolled piece is a plain bag item: it trades, posts, lists, banks and sells like any other, and the Loom and
//!   bind-on-equip copy the id with it. A `GearID` with no roll (shop stock, every piece granted before rc167)
//!   wears its rarity's fixed modest roll ([`shared::inventory::Rarity::plain_roll`]); nothing is migrated.
//! - **The source table** is one property, `gear.drops`: per source tier t1..t6 the weights of
//!   [Common, Rare, Epic, Legendary] and `max_roll`, how far into its rarity's `gear.stat_range` a roll can reach.
//!   Dungeon chests are their band's tier, boss caches one up (the T5 boss alone is t6), enemy kills their level's
//!   band, world bosses their level's band + 1, Overland chests `gear.overland_chest_tier`, and fixed rewards
//!   (challenges, quests, house chests) `gear.fixed_tier`.
//! - **The ceiling**: a piece above its tier's best rarity (weight 0) is swapped for a same-slot HL piece of the
//!   best rarity the tier allows ([`settle`]); HL's few pieces named after a rarity ("Legendary ..." in HL's own
//!   string table) only ever come from t6.
//! - **Combat**: a player's worn rolls are summed (plus Loom levels) and capped at `gear.defence_cap` /
//!   `gear.damage_cap` (`inventory::recompute_power`).
//!
//! `gear.rolls = false`: drops are plain ids again (each wears its fixed roll), the dungeon chests and world bosses
//! roll their rc166 rarities from their rc166 tables, and no piece is swapped; rolled ids already granted keep theirs.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use shared::{
    appearance::GearSlot,
    inventory::{Rarity, rolled_id, split_roll},
};

use crate::dungeon_loot::GEAR_RARITIES;
use crate::inventory::GearCatalog;

/// One source tier of `gear.drops`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Tier {
    /// Weights of [Common, Rare, Epic, Legendary].
    pub w: [f32; 4],
    /// How far into its rarity's `gear.stat_range` a roll can reach, 0-100 %.
    pub max_roll: u8,
}

/// The default `gear.drops`: t1..t6.
pub fn default_tiers() -> Vec<Tier> {
    let t = |w: [f32; 4], max_roll: u8| Tier { w, max_roll };
    vec![
        t([85.0, 15.0, 0.0, 0.0], 50),
        t([72.0, 28.0, 0.0, 0.0], 60),
        t([55.0, 37.0, 8.0, 0.0], 70),
        t([45.0, 40.0, 14.0, 1.0], 80),
        t([35.0, 42.0, 21.0, 2.0], 90),
        t([10.0, 45.0, 37.0, 8.0], 100),
    ]
}

/// The default `gear.stat_range`: per rarity Basic..Legendary, the [low, high] % of each stat.
pub const DEFAULT_RANGE: [[u8; 2]; 5] = [[0, 0], [0, 2], [1, 4], [2, 7], [4, 10]];

/// The highest source tier.
pub const TOP_TIER: u8 = 6;

/// A seeded RNG (FNV-1a over the seed, then splitmix64): seeds that differ in one character give unrelated draws.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: &str) -> Rng {
        Rng(seed.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)))
    }

    /// A uniform in [0, 1).
    pub fn f(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub mod tuning {
    shared::tunables! {
        prefix = "gear";
        /// rc167: dropped gear carries a rolled defence and damage % on its id, picked by its source's tier
        /// (`gear.drops`), and a piece above its tier's best rarity is swapped for a same-slot HL piece within it.
        /// false: drops are plain ids (each piece wears its rarity's fixed roll: Common 1/1, Rare 2/2, Epic 4/4,
        /// Legendary 6/6), dungeon chests and world bosses roll their rc166 rarities; granted rolls are kept.
        #[prop()]
        pub static ROLLS: bool = true;
        /// rc167: per source tier t1..t6 (exactly 6 rows): `w` = weights of [Common, Rare, Epic, Legendary] and
        /// `max_roll` = how far into its rarity's `gear.stat_range` a roll can reach (0-100 %). Dungeon chests are
        /// their band's tier, boss caches one up (T5 boss = t6), enemy kills their level's band (T1 1-14 ... T5
        /// 40-50), world bosses their level's band + 1, Overland chests `gear.overland_chest_tier`, fixed rewards
        /// `gear.fixed_tier`. A rarity at weight 0 is the tier's ceiling for every piece from it.
        #[prop()]
        pub static DROPS: shared::props::Table<Vec<super::Tier>> = shared::props::Table(super::default_tiers());
        /// rc167: per rarity Basic, Common, Rare, Epic, Legendary: the [low, high] % of a rolled piece's defence and of
        /// its damage (each rolled on its own: low + (high - low) x a uniform x the tier's `max_roll`).
        #[prop()]
        pub static STAT_RANGE: shared::props::Table<[[u8; 2]; 5]> = shared::props::Table(super::DEFAULT_RANGE);
        /// rc167: the most defence % a player's worn gear adds up to (Loom levels included; a potion still adds on top,
        /// and incoming damage never drops below 25 %).
        #[prop(unit = "%", min = 0.0, max = 75.0)]
        pub static DEFENCE_CAP: f32 = 50.0;
        /// rc167: the most damage % a player's worn gear adds up to (Loom levels included; a potion still adds on top).
        #[prop(unit = "%", min = 0.0, max = 200.0)]
        pub static DAMAGE_CAP: f32 = 50.0;
        /// rc167: the source tier of fixed rewards (challenges, quests, house chests, holiday gifts): their ceiling
        /// and roll reach. 2: never above Rare.
        #[prop(min = 1.0, max = 6.0)]
        pub static FIXED_TIER: u32 = 2;
        /// rc167: the source tier of Overland chests (HL's own categories pick the piece; the tier caps it).
        #[prop(min = 1.0, max = 6.0)]
        pub static OVERLAND_CHEST_TIER: u32 = 3;
    }
}
pub use tuning::{DAMAGE_CAP, DEFENCE_CAP, FIXED_TIER, OVERLAND_CHEST_TIER, ROLLS};

/// Tier `t` (1..=6, clamped) of `gear.drops`.
pub fn tier(t: u8) -> Tier {
    let rows = tuning::DROPS.get().0;
    let rows = if rows.is_empty() { default_tiers() } else { rows };
    rows[(t.clamp(1, TOP_TIER) as usize - 1).min(rows.len() - 1)].clone()
}

impl Tier {
    /// The best rarity this tier gives (Common when every weight is 0).
    pub fn ceiling(&self) -> Rarity {
        GEAR_RARITIES.iter().zip(self.w).rev().find(|(_, w)| *w > 0.0).map_or(Rarity::Common, |(r, _)| *r)
    }

    /// The rarity a uniform `u` in 0..1 picks; `None`: every weight is 0.
    pub fn rarity(&self, u: f32) -> Option<Rarity> {
        let total: f32 = self.w.iter().map(|w| w.max(0.0)).sum();
        if total <= 0.0 {
            return None;
        }
        let mut x = u.clamp(0.0, 0.999_999) * total;
        for (r, w) in GEAR_RARITIES.iter().zip(self.w) {
            x -= w.max(0.0);
            if x < 0.0 {
                return Some(*r);
            }
        }
        Some(self.ceiling())
    }
}

/// The danger band (1..=5) of an enemy `level` (`school::xp::BANDS`: the highest band whose floor it reaches).
pub fn band_of_level(level: u8) -> u8 {
    crate::school::xp::BANDS.iter().rposition(|(lo, _)| level >= *lo).map_or(1, |i| i as u8 + 1)
}

/// The source tier of an enemy kill: a dungeon's band, else the band of the level the Overland gives it (its distance
/// from `castle` and HL's archetype tier `hl_tier`, `school::xp::enemy_level`).
pub fn kill_tier(world: &shared::net::PlayerWorld, feet: bevy::math::Vec3, castle: bevy::math::Vec3, hl_tier: u8) -> u8 {
    match world {
        shared::net::PlayerWorld::Dungeon(key) => crate::dungeon_loot::tuning::LOOT.get().0.band_of(key),
        shared::net::PlayerWorld::Overland => {
            let dist = bevy::math::Vec3::new(feet.x - castle.x, 0.0, feet.z - castle.z).length();
            band_of_level(crate::school::xp::enemy_level(dist, false, hl_tier))
        }
    }
}

/// A rolled (defence, damage) % for `rarity` at a tier's `max_roll`, seeded.
pub fn roll_stats(rarity: Rarity, max_roll: u8, seed: &str) -> (u8, u8) {
    let range = tuning::STAT_RANGE.get().0[rarity as usize];
    let (lo, hi) = (range[0].min(range[1]), range[0].max(range[1]));
    let reach = max_roll.min(100) as f32 / 100.0;
    let mut rng = Rng::new(&format!("{seed}#roll"));
    let mut one = || lo + ((hi - lo) as f32 * rng.f() * reach).round() as u8;
    let d = one();
    (d, one())
}

// ---------------------------------------------------------------------------
// HL's names
// ---------------------------------------------------------------------------

/// HL's display names of gear pieces and slots (its English string table), once the quests plugin has read it.
#[derive(Default, Clone, Debug)]
pub struct Names {
    /// `GearID` -> HL's name.
    pub by_id: HashMap<String, String>,
    /// HL's words for the five rarities (its own `Basic`..`Legendary` strings, and the English ones).
    pub rarity_words: Vec<String>,
    /// Per [`GearSlot::ALL`]: HL's slot title.
    pub slots: [Option<String>; 6],
}

/// Words that mark a school or house piece, preferred for a fixed reward's swap.
const FLAVOUR_WORDS: [&str; 3] = ["house", "school", "hogwarts"];

impl Names {
    /// From HL's string table (`key -> text`): every gear id's name, HL's rarity words and slot titles.
    pub fn from_dict(dict: &HashMap<String, String>) -> Names {
        let mut n = Names::default();
        for (k, v) in dict {
            if shared::inventory::gear_slot_of_id(k).is_some() && !k.to_ascii_lowercase().ends_with("_desc") && !v.trim().is_empty() {
                n.by_id.insert(k.clone(), v.trim().to_owned());
            }
        }
        for r in [Rarity::Basic, Rarity::Common, Rarity::Rare, Rarity::Epic, Rarity::Legendary] {
            n.rarity_words.push(r.name().to_ascii_lowercase());
            if let Some(w) = dict.get(r.name()).map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty() && !n.rarity_words.contains(w)) {
                n.rarity_words.push(w);
            }
        }
        for s in GearSlot::ALL {
            n.slots[s as usize] = dict.get(shared::inventory::slot_title_key(s)).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        }
        n
    }

    /// HL's name of a gear id (rolled or not).
    pub fn name(&self, id: &str) -> Option<&str> {
        self.by_id.get(shared::inventory::base_item(id)).map(String::as_str)
    }

    /// A piece HL names after a rarity ("Legendary ..."): only t6 gives these.
    pub fn rarity_named(&self, id: &str) -> bool {
        self.name(id).and_then(|n| n.split_whitespace().next()).is_some_and(|w| self.rarity_words.iter().any(|r| r.eq_ignore_ascii_case(w)))
    }

    fn flavoured(&self, id: &str) -> bool {
        self.name(id).is_some_and(|n| {
            let n = n.to_ascii_lowercase();
            FLAVOUR_WORDS.iter().any(|w| n.contains(w))
        })
    }

    /// What a gear id is called: HL's name, else its slot's title (never a rarity word). `None`: not gear.
    pub fn label(&self, id: &str) -> Option<String> {
        if let Some(n) = self.name(id) {
            return Some(n.to_owned());
        }
        let slot = shared::inventory::gear_slot_of_id(id)?;
        Some(self.slots[slot as usize].clone().unwrap_or_else(|| shared::inventory::slot_word(slot).to_owned()))
    }
}

static NAMES: OnceLock<Names> = OnceLock::new();

/// Keeps HL's gear names for the process (the quests plugin calls this once its dictionary is in).
pub fn set_names(n: Names) {
    let count = n.by_id.len();
    if NAMES.set(n).is_ok() {
        bevy::log::info!("gear: HL's names for {count} gear pieces");
    }
}

/// HL's gear names, once loaded.
pub fn names() -> Option<&'static Names> {
    NAMES.get()
}

/// What a gear id is called (HL's name, else its slot's title); `None`: not a gear id.
pub fn label(id: &str) -> Option<String> {
    shared::inventory::gear_slot_of_id(id)?;
    match names() {
        Some(n) => n.label(id),
        None => Names::default().label(id),
    }
}

// ---------------------------------------------------------------------------
// The picker and the ceiling
// ---------------------------------------------------------------------------

/// A seeded HL piece of `rarity` (of `slot`, or a slot picked first), among every `GearItems` piece of that rarity:
/// pieces HL names after a rarity only at [`TOP_TIER`]; once names are in, only pieces HL names; `flavour` prefers
/// school and house pieces when the slot has any.
pub fn pick(cat: &GearCatalog, names: Option<&Names>, slot: Option<GearSlot>, rarity: Rarity, tier: u8, seed: &str, flavour: bool) -> Option<String> {
    let ok = |id: &str| names.is_none_or(|n| n.name(id).is_some() && (tier >= TOP_TIER || !n.rarity_named(id)));
    let mut by_slot: Vec<Vec<String>> = vec![];
    for s in GearSlot::ALL.into_iter().filter(|s| slot.is_none_or(|w| w == *s)) {
        let mut ids: Vec<String> = cat.pieces(s, rarity).into_iter().filter(|id| ok(id.as_str())).collect();
        if flavour && let Some(n) = names {
            let fl: Vec<String> = ids.iter().filter(|id| n.flavoured(id.as_str())).cloned().collect();
            if !fl.is_empty() {
                ids = fl;
            }
        }
        if !ids.is_empty() {
            by_slot.push(ids);
        }
    }
    if by_slot.is_empty() {
        return None;
    }
    let mut rng = Rng::new(&format!("{seed}#gearpick"));
    let s = &by_slot[((rng.f() * by_slot.len() as f32) as usize).min(by_slot.len() - 1)];
    Some(s[((rng.f() * s.len() as f32) as usize).min(s.len() - 1)].clone())
}

/// The piece `id` becomes under tier `t`'s ceiling: itself when within it, else a same-slot HL piece of the best
/// rarity the tier allows (seeded by the id itself, so a fixed reward always swaps to the same piece).
pub fn within_ceiling(cat: &GearCatalog, names: Option<&Names>, id: &str, t: u8) -> String {
    let base = split_roll(id).0;
    let Some(slot) = cat.slot_of(base) else { return id.to_owned() };
    let r = cat.rarity_of(base);
    let ceiling = tier(t).ceiling();
    let named = t < TOP_TIER && names.is_some_and(|n| n.rarity_named(base));
    if r <= ceiling && !named {
        return id.to_owned();
    }
    let want = r.min(ceiling);
    // A lower rarity of the same slot when the wanted one has nothing left (a swap never fails to the same piece).
    [want, Rarity::Rare, Rarity::Common]
        .into_iter()
        .filter(|w| *w <= want)
        .find_map(|w| pick(cat, names, Some(slot), w, t, base, true))
        .unwrap_or_else(|| id.to_owned())
}

/// A gear piece granted from a tier-`t` source: within the tier's ceiling, rolled at its `max_roll` (seeded). An id that
/// already carries a roll, anything that is not gear, tier 0 or `gear.rolls = false`: unchanged.
pub fn settle(cat: &GearCatalog, names: Option<&Names>, id: &str, t: u8, seed: &str) -> String {
    if t == 0 || !ROLLS.get() || split_roll(id).1.is_some() || cat.slot_of(id).is_none() {
        return id.to_owned();
    }
    let piece = within_ceiling(cat, names, id, t);
    let (d, o) = roll_stats(cat.rarity_of(&piece), tier(t).max_roll, seed);
    rolled_id(&piece, d, o)
}

/// [`settle`] over loot strings (`"<id> x<n>"`): each gear stack becomes `n` rolled pieces (one roll each).
pub fn settle_loot(cat: &GearCatalog, items: &[String], t: u8, seed: &str) -> Vec<String> {
    let mut out = vec![];
    for (i, s) in items.iter().enumerate() {
        match s.rsplit_once(" x").and_then(|(id, n)| n.parse::<u32>().ok().map(|n| (id, n))) {
            Some((id, n)) if t > 0 && ROLLS.get() && cat.slot_of(id).is_some() && split_roll(id).1.is_none() => {
                for k in 0..n {
                    let got = settle(cat, names(), id, t, &format!("{seed}#{i}#{k}"));
                    bevy::log::info!("gear: {id} from a t{t} source -> {got}");
                    out.push(format!("{got} x1"));
                }
            }
            _ => out.push(s.clone()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::inventory::{gear_roll, split_roll};

    fn cat() -> GearCatalog {
        let mut rows = vec![];
        for (slot, key) in [(GearSlot::Back, "Back"), (GearSlot::Hand, "Hand"), (GearSlot::Face, "Face")] {
            for (r, rn) in [(Rarity::Common, "Common"), (Rarity::Rare, "Rare"), (Rarity::Epic, "Epic"), (Rarity::Legendary, "Legendary")] {
                for n in 1..=4 {
                    rows.push((format!("{key}_{n:03}_{rn}"), slot, r));
                }
            }
        }
        let refs: Vec<(&str, GearSlot, Rarity)> = rows.iter().map(|(i, s, r)| (i.as_str(), *s, *r)).collect();
        GearCatalog::for_test(&refs)
    }

    /// Names for the test catalog: piece 001 of each Legendary is named after its rarity (HL's main-quest set),
    /// piece 002 of each Rare is a house piece; piece 004 has no HL name at all.
    fn names() -> Names {
        let mut d = HashMap::new();
        for key in ["Back", "Hand", "Face"] {
            for rn in ["Common", "Rare", "Epic", "Legendary"] {
                for n in 1..=3 {
                    let name = match (rn, n) {
                        ("Legendary", 1) => format!("Legendary {key} piece"),
                        ("Rare", 2) => format!("House {key} piece"),
                        _ => format!("{key} piece {n} of {rn}"),
                    };
                    d.insert(format!("{key}_{n:03}_{rn}"), name);
                }
            }
        }
        d.insert("GearSlot_Hand".into(), "Gloves (HL)".into());
        Names::from_dict(&d)
    }

    /// The names: HL's own, a rolled id maps back to it; no name -> the slot's title, never a rarity word.
    #[test]
    fn gear_names_fall_back_to_the_slot() {
        let n = names();
        assert_eq!(n.label("Back_002_Epic~3.4").as_deref(), Some("Back piece 2 of Epic"));
        assert_eq!(n.label("Hand_004_Legendary").as_deref(), Some("Gloves (HL)"), "HL's slot title");
        assert_eq!(n.label("Face_004_Legendary").as_deref(), Some("Facewear"), "the slot word when HL has no title");
        assert_eq!(n.label("Moonstone"), None, "not gear");
        assert!(n.rarity_named("Back_001_Legendary~4.4") && !n.rarity_named("Back_002_Legendary"));
        assert!(!n.label("Face_004_Legendary").unwrap().to_ascii_lowercase().contains("legendary"));
        assert_eq!(Names::default().label("Outfit_021_Legendary").as_deref(), Some("Outfit"), "no table at all");
    }

    /// Rolls stay inside their rarity's range, scaled by the tier's reach; two drops of one piece differ.
    #[test]
    fn rolls_stay_in_their_rarity_range() {
        for (r, [lo, hi]) in [Rarity::Basic, Rarity::Common, Rarity::Rare, Rarity::Epic, Rarity::Legendary].into_iter().zip(DEFAULT_RANGE) {
            for reach in [0u8, 50, 100] {
                let cap = lo + ((hi - lo) as f32 * reach as f32 / 100.0).round() as u8;
                let mut seen = std::collections::HashSet::new();
                for i in 0..2000 {
                    let (d, o) = roll_stats(r, reach, &format!("s{i}"));
                    assert!((lo..=cap).contains(&d) && (lo..=cap).contains(&o), "{r:?} at {reach}: {d}/{o} outside {lo}..={cap}");
                    seen.insert((d, o));
                }
                if cap > lo {
                    assert!(seen.len() > 1, "{r:?} at {reach}: every roll the same");
                    assert!(seen.contains(&(lo, lo)), "{r:?}: some rolls are plainly poor");
                }
            }
        }
        assert_eq!(roll_stats(Rarity::Epic, 70, "same"), roll_stats(Rarity::Epic, 70, "same"), "seeded");
    }

    /// Property over 10,000 seeds per tier: no Epic or Legendary from t1-t2, no Legendary below t4, every roll within
    /// its tier's reach, the rarity-named pieces only from t6; a fixed piece above the ceiling swaps within the slot.
    #[test]
    fn tiers_gate_rarity_and_rolls() {
        let (c, n) = (cat(), names());
        for t in 1..=TOP_TIER {
            let row = tier(t);
            for i in 0..10_000 {
                let seed = format!("t{t}#{i}");
                let mut rng = Rng::new(&seed);
                let Some(r) = row.rarity(rng.f()) else { continue };
                assert!(t >= 3 || r <= Rarity::Rare, "t{t} gave {r:?}");
                assert!(t >= 4 || r < Rarity::Legendary, "t{t} gave Legendary");
                let piece = pick(&c, Some(&n), None, r, t, &seed, false).expect("a piece");
                assert!(t == TOP_TIER || !n.rarity_named(&piece), "t{t} gave {piece}");
                assert!(n.name(&piece).is_some(), "an HL-named piece");
                let got = settle(&c, Some(&n), &piece, t, &seed);
                let (base, roll) = split_roll(&got);
                let (d, o) = roll.expect("rolled");
                let [lo, hi] = DEFAULT_RANGE[c.rarity_of(base) as usize];
                let cap = lo + ((hi - lo) as f32 * row.max_roll as f32 / 100.0).round() as u8;
                assert!(d <= cap && o <= cap && d >= lo && o >= lo, "t{t} {got}");
            }
        }
        // A fixed Legendary reward from t2: a Rare piece of the same slot, a house one when the slot has any.
        let fixed = settle(&c, Some(&n), "Hand_001_Legendary", 2, "challenge#ada");
        assert_eq!(split_roll(&fixed).0, "Hand_002_Rare", "the slot's house piece");
        assert_eq!(c.rarity_of(&fixed), Rarity::Rare);
        assert_eq!(within_ceiling(&c, Some(&n), "Hand_001_Legendary", 2), within_ceiling(&c, Some(&n), "Hand_001_Legendary", 2), "always the same piece");
        assert_eq!(within_ceiling(&c, Some(&n), "Back_001_Legendary", 6), "Back_001_Legendary", "t6 keeps HL's named piece");
        assert_ne!(within_ceiling(&c, Some(&n), "Back_001_Legendary", 5), "Back_001_Legendary", "below t6 it never comes");
        assert_eq!(within_ceiling(&c, Some(&n), "Back_002_Epic", 3), "Back_002_Epic", "within the ceiling: unchanged");
        // Not gear, already rolled, tier 0: untouched.
        assert_eq!(settle(&c, Some(&n), "Moonstone", 3, "x"), "Moonstone");
        assert_eq!(settle(&c, Some(&n), "Back_002_Epic~1.1", 3, "x"), "Back_002_Epic~1.1");
        assert_eq!(settle(&c, Some(&n), "Back_002_Epic", 0, "x"), "Back_002_Epic");
        // Loot strings: a stack of two becomes two rolled pieces.
        let out = settle_loot(&c, &["Back_002_Rare x2".into(), "Moonstone x3".into()], 3, "chest");
        assert_eq!(out.len(), 3);
        assert!(out[..2].iter().all(|s| s.starts_with("Back_002_Rare~") && s.ends_with(" x1")));
        assert_eq!(out[2], "Moonstone x3");
        assert_eq!(gear_roll("Back_002_Rare", Rarity::Rare), (2, 2));
    }

    /// Fixed quest and challenge gear rewards above `gear.fixed_tier`'s ceiling become a same-slot piece within it (a
    /// house piece when the slot has one); rewards within it, and anything that is not gear, are kept.
    #[test]
    fn fixed_rewards_are_held_to_their_tier() {
        use crate::quests::model::{Catalog, QuestDef, Reward};
        use shared::quests::{QuestKind, Txt};
        let (c, n) = (cat(), names());
        let mut q = QuestDef::new("q", QuestKind::Side, Txt::en("Q"), Txt::en(""));
        q.rewards = vec![Reward::Item("Hand_001_Legendary".into(), 1), Reward::Item("Back_002_Common".into(), 1), Reward::Gold(5), Reward::Item("Moonstone".into(), 2)];
        let mut book = Catalog { quests: vec![q], ..Default::default() };
        assert_eq!(crate::quests::fixed_rewards_within_ceiling(&mut book, &c, &n, 2), 1);
        let r = &book.quests[0].rewards;
        assert!(matches!(&r[0], Reward::Item(i, 1) if i == "Hand_002_Rare"), "{:?}", r[0]);
        assert!(matches!(&r[1], Reward::Item(i, 1) if i == "Back_002_Common"));
        assert!(matches!(&r[3], Reward::Item(i, 2) if i == "Moonstone"));
        assert_eq!(crate::quests::fixed_rewards_within_ceiling(&mut book, &c, &n, 2), 0, "settled once");
    }

    #[test]
    fn levels_map_to_bands() {
        assert_eq!([1, 11, 12, 19, 20, 30, 39, 40, 50, 60].map(band_of_level), [1, 1, 2, 2, 3, 4, 4, 5, 5, 5]);
    }

    /// The drop odds per tier, and a seeded simulation of 10,000 pieces per tier (`cargo test gear_drop_odds -- --nocapture`
    /// prints the table the protocol note carries).
    #[test]
    fn gear_drop_odds_by_tier() {
        let c = cat();
        println!("tier | Common | Rare | Epic | Legendary | max_roll | sim C/R/E/L | sim best def+dmg | sim a stat >= 9");
        for t in 1..=TOP_TIER {
            let row = tier(t);
            let total: f32 = row.w.iter().sum();
            let mut n = [0u32; 4];
            let (mut best, mut nine) = (0u8, 0u32);
            for i in 0..10_000 {
                let seed = format!("sim{t}#{i}");
                let mut rng = Rng::new(&seed);
                let Some(r) = row.rarity(rng.f()) else { continue };
                n[GEAR_RARITIES.iter().position(|x| *x == r).unwrap()] += 1;
                let piece = pick(&c, None, None, r, t, &seed, false).unwrap();
                let (d, o) = split_roll(&settle(&c, None, &piece, t, &seed)).1.unwrap();
                best = best.max(d + o);
                nine += (d >= 9 || o >= 9) as u32;
            }
            let p = row.w.map(|w| w / total * 100.0);
            println!(
                "t{t} | {:.0} % | {:.0} % | {:.0} % | {:.0} % | {} | {}/{}/{}/{} | {best} | {:.2} %",
                p[0], p[1], p[2], p[3], row.max_roll, n[0], n[1], n[2], n[3], nine as f32 / 100.0
            );
            for (k, share) in p.iter().enumerate() {
                assert!((n[k] as f32 / 100.0 - share).abs() < 1.5, "t{t}: {k} simulated {} vs {share}", n[k]);
            }
        }
    }
}
