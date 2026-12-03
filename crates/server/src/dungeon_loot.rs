//! Dungeon chest rewards (docs/design/dungeons-open-world.md §5): our own scheme, not HL's
//! single-player loot. A configurable table per **danger band** (progression.md §6.1, T1–T5),
//! rolled server-side when a chest is opened:
//!
//! - **Stashes** (ordinary chests) are per player: everyone who reaches one gets their own roll,
//!   once per dungeon *cycle* (a cycle ends when the dungeon resets after standing empty).
//! - **Caches** (padlocked chests and the chest nearest a boss) are contested, first come first
//!   served: one roll for the first player to open it, then it is looted for everyone until the
//!   reset. Boss caches stay sealed until that boss has fallen this cycle.
//! - Every dungeon is a Contested zone (+25 % gold, progression.md §5.1).
//!
//! The table is the property `dungeon.loot` (a `table` property: docs/properties/dungeon.md;
//! `server.toml` `[properties.dungeon.loot]`, `/prop set`, or a plugin). A legacy
//! `<server state dir>/dungeon_loot.json` that differs from the defaults is imported into the
//! server.toml layer at startup ([`import_legacy_file`]). Items are either a
//! plain `item` id (granted as-is by `inventory`) or an HL loot category `cat` used as a *pool*
//! (`hlassets::gamedb::roll_loot`: e.g. `DUNG_General_Medium` gives one of HL's dungeon-tier gear
//! pieces) — the band decides which pools and how many rolls, not HL's per-chest table.
//!
//! rc76 (launch economy, `OPENHL_DUNGEON_GOODS=0` restores rc75): chests pay goods, not gold.
//! HL's loot coin (`Knuts`) becomes one more roll of the band's materials, and every chest (stash or
//! cache: `stash_gold` stays on, no cache multiplier) pays a small purse, T1 1-3 ... T5 6-12 × the
//! Contested 1.25, only in an account's first cycle of a dungeon each UTC day, in at most
//! [`PURSES_DAILY`] dungeons, and at most [`GOLD_DAILY_MAX`] a day in all (every dungeon, character and
//! realm). Gear comes from the band's [`GearOdds`]: a chance per chest, then a rarity
//! picked along a curve that falls as the piece's power (`Rarity::stat_pct`) rises, from HL's own
//! dungeon gear pools (`RONE_Gear_<Slot>_<Rarity>`, the pools HL's `DUNG_General_*` roll from). Only
//! T3+ boss caches and T4/T5 chests can hold Legendary gear; an account finds at most
//! [`RARE_DAILY`] Epic-or-better pieces a day (the rest come out Rare).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use shared::inventory::Rarity;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    /// Relative weight within the band's pool.
    pub w: f32,
    /// A plain item id (`ItemDefinition.ItemID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// An HL loot category used as a pool (`LootCategories.CategoryID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cat: Option<String>,
    /// Quantity range for `item` entries.
    #[serde(default = "one_one")]
    pub qty: [u32; 2],
}

fn one_one() -> [u32; 2] {
    [1, 1]
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BandLoot {
    pub gold: [u32; 2],
    pub rolls: [u32; 2],
    pub pool: Vec<Entry>,
    /// rc76: the band's gear (a chance per chest and a rarity curve); `None` = gear only from `cat`
    /// pools in `pool` (rc75).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gear: Option<GearOdds>,
}

/// rc76: one band's gear odds. A stash, cache or boss cache holds one piece with its chance; the
/// piece's rarity is picked by weight over [Common, Rare, Epic, Legendary]. rc167: with `gear.rolls` (default) the
/// rarity comes from `gear.drops` (the band's tier, a boss cache one up) and `rarity` / `boss_rarity` are unused.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GearOdds {
    pub stash: f32,
    pub cache: f32,
    pub boss: f32,
    pub rarity: [f32; 4],
    pub boss_rarity: [f32; 4],
}

/// The gear rarities a chest can roll, in [`GearOdds::rarity`]'s order.
pub const GEAR_RARITIES: [Rarity; 4] = [Rarity::Common, Rarity::Rare, Rarity::Epic, Rarity::Legendary];

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LootConfig {
    /// T1..T5 (index 0 = T1).
    pub bands: Vec<BandLoot>,
    /// Contested-zone bonus on gold (progression.md §5.1: +25 % loot). Every dungeon is Contested.
    pub contested_gold_mul: f32,
    /// A cache (first-come) pays this much more gold and this many extra rolls.
    pub cache_gold_mul: f32,
    pub cache_extra_rolls: u32,
    /// Extra pool entries only caches roll from (the rarer gear pool), on top of the band's.
    pub cache_bonus: Vec<Entry>,
    /// A dungeon world key's band (1–5); anything unlisted gets `default_band`.
    pub dungeon_bands: BTreeMap<String, u8>,
    pub default_band: u8,
    /// Puzzles, gates and chests reset after the dungeon has stood empty this long (s).
    pub reset_secs: f32,
    /// Ordinary chests (stashes) pay gold too (rc75). rc76: only caches pay a purse.
    #[serde(default = "yes")]
    pub stash_gold: bool,
    /// rc76: HL's loot coin (`Knuts`) rolled from a `cat` pool always becomes one more roll of the
    /// band's materials (rc75: only once the daily purse is spent).
    #[serde(default)]
    pub knuts_to_goods: bool,
}

fn it(w: f32, id: &str, lo: u32, hi: u32) -> Entry {
    Entry { w, item: Some(id.into()), cat: None, qty: [lo, hi] }
}

fn cat(w: f32, c: &str) -> Entry {
    Entry { w, item: None, cat: Some(c.into()), qty: [1, 1] }
}

fn odds(stash: f32, cache: f32, boss: f32, rarity: [f32; 4], boss_rarity: [f32; 4]) -> Option<GearOdds> {
    Some(GearOdds { stash, cache, boss, rarity, boss_rarity })
}

impl Default for LootConfig {
    /// rc76, the launch economy (`OPENHL_DUNGEON_GOODS=0`: [`LootConfig::stage_a`]): the band pools
    /// keep their materials and potions and lose HL's gear pools (`DUNG_General_*`, whose Small pool is
    /// half loot coin and whose Large pool is all Legendary); gear comes from each band's [`GearOdds`]
    /// instead. Every chest pays T1 1-3 ... T5 6-12 (× the Contested 1.25, no cache multiplier: HL's
    /// dungeons are almost all ordinary chests), under the account's [`GOLD_DAILY_MAX`]. The cache bonus pool is trait recipes,
    /// beast by-products and a little Felix Felicis (no Legendary pool). The table is written with the potions; the
    /// effective table ([`LootConfig::load_with`]) turns them into their inputs by default (`dungeon.loot_buff_potions`,
    /// `dungeon.loot_wiggenweld_max_band`).
    fn default() -> Self {
        let mut c = LootConfig::stage_a();
        let gold = [[1, 3], [2, 5], [3, 7], [4, 9], [6, 12]];
        // (stash, cache, boss) chance of a piece, then [Common, Rare, Epic, Legendary] for a chest and a boss cache.
        let gear = [
            odds(0.08, 0.25, 0.60, [85.0, 15.0, 0.0, 0.0], [60.0, 40.0, 0.0, 0.0]),
            odds(0.08, 0.25, 0.70, [70.0, 27.0, 3.0, 0.0], [45.0, 45.0, 10.0, 0.0]),
            odds(0.08, 0.25, 0.80, [55.0, 37.0, 8.0, 0.0], [30.0, 50.0, 19.0, 1.0]),
            odds(0.08, 0.25, 0.90, [45.0, 40.0, 14.0, 1.0], [20.0, 50.0, 27.0, 3.0]),
            odds(0.08, 0.25, 1.00, [35.0, 42.0, 21.0, 2.0], [10.0, 45.0, 37.0, 8.0]),
        ];
        for ((b, g), o) in c.bands.iter_mut().zip(gold).zip(gear) {
            b.gold = g;
            b.pool.retain(|e| e.cat.is_none());
            b.gear = o;
        }
        // T1 lost its only gear pool (30 of 100): Lacewing Flies and Dugbog Pellets (HL's T2 cave
        // materials) fill the band out.
        c.bands[0].pool.extend([it(8.0, "LacewingFlies", 1, 1), it(6.0, "Dugbog_Pellet", 1, 1)]);
        c.cache_gold_mul = 1.0;
        c.cache_bonus = vec![
            cat(6.0, "RECIPE_GearTrait"),
            it(6.0, "Puffskein_Byproduct", 1, 1),
            it(5.0, "Diricawl_Byproduct", 1, 1),
            it(4.0, "Kneazle_Byproduct", 1, 1),
            it(2.0, "Graphorn_Byproduct", 1, 1),
            it(2.0, "FelixFelicis", 1, 1),
        ];
        c.knuts_to_goods = true;
        c
    }
}

impl LootConfig {
    /// Economy Stage A (docs/design/economy.md §1.3, tuned by the econ sim §1.2): the purse bands on
    /// the one price scale, ÷ 5 (T1 2–4 ... T5 12–28), caches × 1.5 gold and one extra roll, and the cache bonus pool is HL's gear-trait recipes and
    /// beast by-products (the Loom's inputs, §5.3) plus the Legendary pool at weight 5. The items and
    /// pools of each band are unchanged. `OPENHL_DUNGEON_PURSE_DAILY=0` restores [`LootConfig::legacy`].
    /// The rc75 table (`OPENHL_DUNGEON_GOODS=0`).
    pub fn stage_a() -> Self {
        let mut c = LootConfig::legacy();
        for (b, gold) in c.bands.iter_mut().zip([[2, 4], [3, 7], [5, 12], [8, 18], [12, 28]]) {
            b.gold = gold;
        }
        c.cache_gold_mul = 1.5;
        c.cache_extra_rolls = 1;
        c.cache_bonus = vec![
            cat(10.0, "RECIPE_GearTrait"),
            it(6.0, "Puffskein_Byproduct", 1, 1),
            it(5.0, "Diricawl_Byproduct", 1, 1),
            it(4.0, "Kneazle_Byproduct", 1, 1),
            it(2.0, "Graphorn_Byproduct", 1, 1),
            cat(5.0, "DUNG_General_Large"),
            it(2.0, "FelixFelicis", 1, 1),
        ];
        c
    }
}

impl LootConfig {
    /// The table before economy Stage A (every cycle paid T1 8–20 ... T5 60–140, caches × 3 and
    /// +2 rolls from the Legendary pool).
    pub fn legacy() -> Self {
        let bands = vec![
            // T1: castle-adjacent dungeons and starter caves.
            BandLoot {
                gold: [8, 20],
                rolls: [1, 2],
                pool: vec![cat(30.0, "DUNG_General_Small"), it(15.0, "Spider_Fang", 1, 2), it(15.0, "HorklumpJuice", 1, 2), it(15.0, "LeechJuice", 1, 2), it(15.0, "WoundCleaning", 1, 1), it(10.0, "Moonstone", 1, 2)],
                gear: None,
            },
            // T2: goblin / spider caves.
            BandLoot {
                gold: [15, 35],
                rolls: [2, 2],
                pool: vec![
                    cat(25.0, "DUNG_General_Small"),
                    cat(15.0, "DUNG_General_Medium"),
                    it(12.0, "Spider_Fang", 2, 3),
                    it(10.0, "Dugbog_Pellet", 1, 2),
                    it(10.0, "LacewingFlies", 1, 2),
                    it(8.0, "AshwinderEggs", 1, 1),
                    it(10.0, "WoundCleaning", 1, 1),
                    it(5.0, "Edurus", 1, 1),
                    it(5.0, "Moonstone", 2, 3),
                ],
                gear: None,
            },
            // T3: bandit / poacher dungeons.
            BandLoot {
                gold: [25, 60],
                rolls: [2, 3],
                pool: vec![
                    cat(30.0, "DUNG_General_Medium"),
                    cat(5.0, "DUNG_General_Large"),
                    it(12.0, "TrollMucus", 1, 2),
                    it(10.0, "AshwinderEggs", 1, 2),
                    it(10.0, "Maxima", 1, 1),
                    it(10.0, "Edurus", 1, 1),
                    it(10.0, "WoundCleaning", 1, 2),
                    it(8.0, "Moonstone", 3, 5),
                ],
                gear: None,
            },
            // T4: inferi / goblin-mine dungeons.
            BandLoot {
                gold: [40, 90],
                rolls: [2, 3],
                pool: vec![
                    cat(25.0, "DUNG_General_Medium"),
                    cat(12.0, "DUNG_General_Large"),
                    it(14.0, "StenchOfTheDead", 1, 2),
                    it(10.0, "TrollMucus", 1, 2),
                    it(12.0, "Maxima", 1, 1),
                    it(4.0, "FelixFelicis", 1, 1),
                    it(10.0, "WoundCleaning", 1, 2),
                    it(8.0, "Moonstone", 4, 6),
                ],
                gear: None,
            },
            // T5: the deepest crypts and vaults.
            BandLoot {
                gold: [60, 140],
                rolls: [3, 4],
                pool: vec![
                    cat(25.0, "DUNG_General_Large"),
                    cat(15.0, "DUNG_General_Medium"),
                    it(14.0, "StenchOfTheDead", 2, 3),
                    it(6.0, "FelixFelicis", 1, 1),
                    it(10.0, "Maxima", 1, 2),
                    it(6.0, "AMFillPotion", 1, 1),
                    it(8.0, "Moonstone", 5, 8),
                ],
                gear: None,
            },
        ];
        LootConfig {
            bands,
            contested_gold_mul: 1.25,
            cache_gold_mul: 3.0,
            cache_extra_rolls: 2,
            cache_bonus: vec![cat(20.0, "DUNG_General_Large"), it(5.0, "FelixFelicis", 1, 1)],
            dungeon_bands: default_bands(),
            default_band: 2,
            reset_secs: 600.0,
            stash_gold: true,
            knuts_to_goods: false,
        }
    }
}

/// Danger bands per world (docs/design/dungeons-open-world.md §1's table: rosters, bosses and
/// where the entrance sits — progression.md §6.1's proposal).
fn default_bands() -> BTreeMap<String, u8> {
    let t = |b: u8, ks: &[&str]| ks.iter().map(move |k| ((*k).to_owned(), b)).collect::<Vec<_>>();
    let mut m = BTreeMap::new();
    for (k, b) in t(1, &["Castle_Dungeon_1", "Castle_Dungeon_10", "Castle_Dungeon_19", "Cav_Dungeon_03", "Cav_Dungeon_06", "Hogwarts_Dungeon_02", "Hogsmeade_Dungeon_02", "HauntedShop_Dungeon_03", "OneEyedWitch_Dungeon", "Sanctuary"])
        .into_iter()
        // rc138: `Sanctum_Dungeon_Cavern2` is the world (dungeons-open-world.md §1.1: T2, a spider crypt); rc76's
        // `Sanctum_Dungeon_Cavern` (T4) matched nothing and `DeathlyHallows_Dungeon` has no entrance.
        .chain(t(2, &["Cav_Dungeon_05", "Cav_dungeon_12", "Cairn_Dungeon_2", "Cairn_Dungeon_5", "HM_ExtortionistHideout_Dungeon", "Sanctum_Dungeon_Cavern2"]))
        .chain(t(3, &["Cairn_Dungeon_3", "Cairn_Dungeon_8", "Cairn_Dungeon_13", "GobMine_Dungeon_06", "Cavern_Dungeon_21"]))
        .chain(t(4, &["GobMine_Dungeon_07", "PercivalTower_Dungeon"]))
        .chain(t(5, &["Pensieve_Tomb_1", "Pensieve_Tomb_2"]))
    {
        m.insert(k, b);
    }
    m
}

/// The `dungeon.loot` property.
pub mod tuning {
    shared::tunables! {
        prefix = "dungeon";
        /// The dungeon chest reward table: per danger band T1..T5 (`bands`, exactly 5), the gold
        /// range, the number of rolls and a weighted pool of entries (`item` = a plain item id
        /// with a `qty` range, or `cat` = an HL loot category used as a pool); the Contested gold
        /// bonus, cache (first-come chest) multipliers and bonus pool, each dungeon world's band
        /// (`dungeon_bands`, else `default_band`), and the empty-reset timer (`reset_secs`, s).
        #[prop()]
        pub static LOOT: shared::props::Table<super::LootConfig> = shared::props::Table(super::LootConfig::default());
        /// Economy Stage A (docs/design/economy.md §1.3, owner decision §11.1 #9): a dungeon chest pays
        /// gold (purse and Knuts) only in the first cycle an account loots in that dungeon each real
        /// (UTC) day; later cycles pay goods (the Knuts become one more roll of the band's materials).
        #[prop()]
        pub static PURSE_DAILY: bool = true;
        /// Economy Stage A (the econ sim, docs/design/economy.md §1.2): how many dungeons' purses an
        /// account gets per real (UTC) day; later dungeons that day pay goods. Without it a player
        /// hopping through eight T1 dungeons collected eight purses a day. 0 = every dungeon.
        #[prop(min = 0.0)]
        pub static PURSES_DAILY: u32 = 2;
        /// rc76 (launch economy): the most galleons an account takes from dungeon chests in a real (UTC)
        /// day, every dungeon, character and realm together; past it caches pay goods only. rc76 sized it
        /// at 40, about a commission-board hour; rc140: 20 (set 40 to restore). 0 = no allowance (rc75).
        #[prop(min = 0.0)]
        pub static GOLD_DAILY_MAX: u32 = 20;
        /// rc76: how many Epic-or-better pieces an account finds in dungeon chests a real (UTC) day; past
        /// it a chest's Epic or Legendary piece comes out Rare. Re-entering, relogging, an alt or the
        /// other realm can't farm past it. 0 = no allowance.
        #[prop(min = 0.0)]
        pub static RARE_DAILY: u32 = 3;
        /// rc76: a dungeon with more chests than this pays a run's worth, not more: each chest's goods,
        /// gear and purse are kept with chance `run_chests / chests` (HL's DeathlyHallows_Dungeon has 133
        /// chests, Castle_Dungeon_1 13). 0 = every chest pays in full (rc75).
        #[prop(min = 0.0)]
        pub static RUN_CHESTS: u32 = 16;
        /// rc76: a Legendary find is announced to everyone in that dungeon.
        #[prop()]
        pub static ANNOUNCE_LEGENDARY: bool = true;
        /// rc118: a dungeon's enemies deal this share of their HL damage, per danger band T1..T5 (past the
        /// list's end 1.0), on top of group and boss scaling. HL's enemies are its level-1 bodies in every band, so
        /// the same goblin hits as hard in a T1 as in a T5 dungeon; this is the lever to tune a band. All 1.0: a
        /// solo Year 1 clears Castle_Dungeon_1 with ~1 knock-out (rc118); HL's own Easy row is 0.65.
        #[prop()]
        pub static BAND_ENEMY_DAMAGE: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0];
        /// rc160: a dungeon's enemies have this share of their HL health, per danger band T1..T5 (past the list's end
        /// 1.0), on top of group and boss scaling (their damage stays `band_enemy_damage`'s). HL's 45 hp goblins and
        /// Inferi die to a Year 3's opening combo before they act, so damage alone can't make T3+ dangerous: a fought
        /// T3 clear cost a Year 3 in Rare gear 106 hp over 20 rooms (`scratch/notes/rc160-threat-protocol.md`). All
        /// 1.0: as before. Read when a volume wakes.
        #[prop()]
        pub static BAND_ENEMY_HEALTH: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0];
        /// rc160: dungeons of this danger band and above get a champion: one more body of the toughest enemy type of
        /// the dungeon's final spawn volume (the volume farthest from the arrival; none in a dungeon with a boss), named
        /// "Champion <name>", with `champion_health` x its health and `champion_damage` x its damage on top of the
        /// band's scaling. It wakes and respawns with that volume and drops its HL drops `champion_drops` times (no
        /// gold). 0: no champions (as before). Read once per dungeon, when its first player is in.
        #[prop(reload = Restart, min = 0.0, max = 5.0)]
        pub static CHAMPION_FROM_BAND: u32 = 0;
        /// rc160: a champion's health, x its body's scaled health (`champion_from_band`).
        #[prop(unit = "x", min = 1.0, max = 50.0)]
        pub static CHAMPION_HEALTH: f32 = 8.0;
        /// rc160: a champion's damage, x its body's scaled damage (`champion_from_band`).
        #[prop(unit = "x", min = 1.0, max = 10.0)]
        pub static CHAMPION_DAMAGE: f32 = 2.0;
        /// rc160: how many times a champion drops its HL drops (`EnemyDefinition.Drop1..3`: ingredients such as
        /// Spider Fangs or Stench of the Dead; never gold).
        #[prop(min = 0.0, max = 20.0)]
        pub static CHAMPION_DROPS: u32 = 3;
        /// rc138: a dungeon enemy's level (its combat XP) comes from the dungeon's danger band, the middle of the Combat
        /// Level range the entry warning names (T1 6, T2 15, T3 24, T4 34, T5 43, plus HL's archetype offset 0-4).
        /// false: every dungeon enemy is level 4-8 whatever the band (rc137), so from CL 12-16 dungeons give no XP.
        /// Health, damage, drops and chest gold don't change.
        #[prop()]
        pub static ENEMY_LEVEL_BY_TIER: bool = false;
        /// rc158: dungeon chests hold the finished potions players brew (Maxima, Edurus, Focus, Felix Felicis: the
        /// rc75 pools). false (default since the beast-loop pass): each such entry holds a bottle's worth of its dearer
        /// HL ingredients instead ([`buff_ingredients`]; same weight, split), so the chest feeds a brewer and the
        /// fighter buys the potion, and Felix (a N.E.W.T. brew) is in no pool (only `boss_felix_chance`). Read at start.
        #[prop(reload = Restart)]
        pub static LOOT_BUFF_POTIONS: bool = false;
        /// rc159: the highest danger band whose dungeon chests hold Wiggenweld (5: every band, as rc75-rc160). A chest
        /// of a higher band holds its HL ingredients instead (Horklump Juice, Dittany leaves; same weight, split), so a
        /// deep clear feeds a brewer, not the fighter's own healing. HL puts Wiggenweld only in its small dungeon chest.
        /// Fought T1-T3 clears drank 0-3 a clear and found 5-12 (`scratch/notes/rc159-clear-protocol.md`). Default 1
        /// since the beast-loop pass: a new player still finds healing in Tier 1. Read at start.
        #[prop(reload = Restart, min = 0.0, max = 5.0)]
        pub static LOOT_WIGGENWELD_MAX_BAND: u32 = 1;
        /// rc159: inside a dungeon a player's natural health regeneration (`combat.health_regen`, after
        /// `combat.health_regen_delay` without damage) runs at this share; 1 = as on the Overland. Fought T1-T3 clears healed
        /// 30-100 % of their damage this way and drank 0-3 Wiggenweld a clear; at 0 they drank 3-7
        /// (`scratch/notes/rc159-clear-protocol.md`). The Overland is untouched.
        #[prop(unit = "x", min = 0.0, max = 4.0)]
        pub static HEALTH_REGEN: f32 = 1.0;
        /// A dungeon with no boss gets a guardian's cache: the container nearest its final spawn volume (the one farthest
        /// from the arrival, as `champion_from_band` picks it; however far; a few are placed by hand) is a boss cache, sealed until that
        /// volume is cleared this cycle and no group within `boss_cache_m` has a body still fighting. false: only HL's bosses guard
        /// a cache. Read when a dungeon's objects load.
        #[prop()]
        pub static GUARDIAN_CACHE: bool = true;
        /// The chance a boss or guardian cache also holds a Felix Felicis, at most one a day per account (every
        /// dungeon, character and realm). 0: Felix comes only from brewing (the N.E.W.T. Potions O teaches it).
        #[prop(min = 0.0, max = 1.0)]
        pub static BOSS_FELIX_CHANCE: f32 = 0.05;
        /// A chest never opens empty: when the roll, the many-chest share (`run_chests`) and the purse rules leave it
        /// with nothing, it holds one unit of its band's commonest material. false: such a chest opens empty.
        #[prop()]
        pub static NEVER_EMPTY: bool = true;
    }
}
pub use tuning::HEALTH_REGEN as HEALTH_REGEN_IN_DUNGEONS;
pub use tuning::{
    ANNOUNCE_LEGENDARY, BAND_ENEMY_DAMAGE, BAND_ENEMY_HEALTH, BOSS_FELIX_CHANCE, CHAMPION_DAMAGE, CHAMPION_DROPS, CHAMPION_FROM_BAND, CHAMPION_HEALTH, ENEMY_LEVEL_BY_TIER, GOLD_DAILY_MAX, GUARDIAN_CACHE, LOOT_BUFF_POTIONS, LOOT_WIGGENWELD_MAX_BAND, NEVER_EMPTY, PURSE_DAILY, PURSES_DAILY, RARE_DAILY, RUN_CHESTS,
};

/// rc158: the brewable potions HL never puts in a dungeon chest (`LootContainerContents`: Maxima, Edurus and Focus
/// come only from shops, missions and the Sanctuary's Hopping Pot; Wiggenweld is in `DUNG_General_Small`). Beast-loop
/// pass: and Felix Felicis, which only a N.E.W.T. teaches (`gathering::story_recipes_locked`).
pub const BUFF_POTIONS: [&str; 4] = ["Maxima", "Edurus", "AMFillPotion", "FelixFelicis"];

/// rc158: what a chest holds instead of one bottle of each [`BUFF_POTIONS`] entry (and Wiggenweld past
/// `dungeon.loot_wiggenweld_max_band`): HL `PotionDefinition` ingredients, units a bottle. Beast-loop pass: the dearer
/// inputs only (no Spider Fang or Wolf hair, which every fight already drops), sized so an entry is worth about the
/// bottle at the scaled shop prices (Maxima 60 g = 2 Leech Juice; Edurus 60 = 2 Ashwinder Eggs; Focus 100 ~ 3
/// Fluxweed or 5 Dugbog Pellets; Felix 50, its Exchange base, = 2 Fluxweed or 2 Lacewing Flies; Wiggenweld 20 = 2
/// Horklump Juice or 1 Dittany).
pub fn buff_ingredients(potion: &str) -> &'static [(&'static str, u32)] {
    match potion {
        "Maxima" => &[("LeechJuice", 2)],
        "Edurus" => &[("AshwinderEggs", 2)],
        "AMFillPotion" => &[("Fluxweed_Byproduct", 3), ("Dugbog_Pellet", 5)],
        "FelixFelicis" => &[("Fluxweed_Byproduct", 2), ("LacewingFlies", 2)],
        // rc159 (`dungeon.loot_wiggenweld_max_band`).
        "WoundCleaning" => &[("HorklumpJuice", 2), ("Dittany_Byproduct", 1)],
        _ => &[],
    }
}

/// rc158: `c` with every [`BUFF_POTIONS`] entry (and Exceptional bottle) in a band pool or the cache bonus replaced by
/// its ingredients: the entry's weight split evenly, each at the entry's quantity range × its units a bottle.
pub fn without_buff_potions(mut c: LootConfig) -> LootConfig {
    for b in &mut c.bands {
        to_ingredients(&mut b.pool, &BUFF_POTIONS);
    }
    to_ingredients(&mut c.cache_bonus, &BUFF_POTIONS);
    c
}

/// rc158 / rc159: every entry of `pool` holding one of `potions` (or its Exceptional bottle) replaced by the potion's
/// [`buff_ingredients`]: the entry's weight split evenly, each at the entry's quantity range × its units a bottle.
fn to_ingredients(pool: &mut Vec<Entry>, potions: &[&str]) {
    *pool = std::mem::take(pool)
        .into_iter()
        .flat_map(|e| {
            let ins = e.item.as_deref().map(shared::inventory::base_item).filter(|i| potions.contains(i)).map_or(&[][..], buff_ingredients);
            if ins.is_empty() { vec![e] } else { ins.iter().map(|(i, n)| Entry { w: e.w / ins.len() as f32, item: Some((*i).into()), cat: None, qty: e.qty.map(|q| q * n) }).collect() }
        })
        .collect();
}

/// `c` as chests roll it: its finished potions turned into their inputs by `dungeon.loot_buff_potions` (false) and
/// `dungeon.loot_wiggenweld_max_band` (below 5).
pub fn effective(c: LootConfig) -> LootConfig {
    let c = if LOOT_BUFF_POTIONS.get() { c } else { without_buff_potions(c) };
    let w = LOOT_WIGGENWELD_MAX_BAND.get();
    if w >= 5 { c } else { wiggenweld_up_to(c, w) }
}

/// rc159 (`dungeon.loot_wiggenweld_max_band`): `c` with the Wiggenweld entries of every band above `max_band` (1..5)
/// replaced by its ingredients. The cache bonus pool holds none.
pub fn wiggenweld_up_to(mut c: LootConfig, max_band: u32) -> LootConfig {
    for b in c.bands.iter_mut().skip(max_band as usize) {
        to_ingredients(&mut b.pool, &["WoundCleaning"]);
    }
    c
}

/// rc159: the share of natural health regeneration a player in `world` gets (`dungeon.health_regen` inside a dungeon,
/// else 1).
pub fn regen_share(world: Option<&shared::net::PlayerWorld>) -> f32 {
    regen_share_at(world, HEALTH_REGEN_IN_DUNGEONS.get())
}

fn regen_share_at(world: Option<&shared::net::PlayerWorld>, in_dungeons: f32) -> f32 {
    match world {
        Some(shared::net::PlayerWorld::Dungeon(_)) => in_dungeons.max(0.0),
        _ => 1.0,
    }
}

/// rc118: `dungeon.band_enemy_damage` for a dungeon of `band` (1..5): 1.0 past the list's end, never below 0.
pub fn band_enemy_damage(band: u8) -> f32 {
    band_scale(&BAND_ENEMY_DAMAGE.get(), band)
}

/// rc160: `dungeon.band_enemy_health` for a dungeon of `band` (1..5): 1.0 past the list's end, never below 0.
pub fn band_enemy_health(band: u8) -> f32 {
    band_scale(&BAND_ENEMY_HEALTH.get(), band)
}

/// rc160 (`dungeon.champion_from_band`): whether a dungeon of `band` gets a champion.
pub fn has_champion(band: u8) -> bool {
    let from = CHAMPION_FROM_BAND.get();
    from > 0 && u32::from(band) >= from
}

fn band_scale(v: &[f32], band: u8) -> f32 {
    v.get(band.clamp(1, 5) as usize - 1).copied().unwrap_or(1.0).max(0.0)
}

/// rc76: the `economy_daily` tallies (`economy::DayRow`): dungeon gold taken and Epic+ finds today.
pub const GOLD_TALLY: &str = "dgold";
pub const RARE_TALLY: &str = "drare";
/// The `economy_daily` tally of Felix Felicis found in boss and guardian caches today ([`felix_find`]).
pub const FELIX_TALLY: &str = "dfelix";

impl LootConfig {
    /// The effective `dungeon.loot` table (the defaults when it doesn't have 5 bands).
    pub fn load_or_default() -> LootConfig {
        Self::load_with(crate::economy::Switches::env())
    }

    /// [`Self::load_or_default`] under `sw`: with the purse escape and the table at its Stage A
    /// default, the pre-Stage-A table.
    pub fn load_with(sw: crate::economy::Switches) -> LootConfig {
        effective(Self::load_table(sw))
    }

    fn load_table(sw: crate::economy::Switches) -> LootConfig {
        let c = tuning::LOOT.get().0;
        if !sw.purse_daily && c == LootConfig::default() {
            return LootConfig::legacy();
        }
        if !sw.dungeon_goods && c == LootConfig::default() {
            return LootConfig::stage_a();
        }
        if c.bands.len() == 5 {
            c
        } else {
            bevy::log::warn!("dungeon loot: dungeon.loot needs exactly 5 bands (has {}); using the defaults", c.bands.len());
            LootConfig::default()
        }
    }

    pub fn band_of(&self, world_key: &str) -> u8 {
        self.dungeon_bands.get(world_key).copied().unwrap_or(self.default_band).clamp(1, 5)
    }
}

/// progression.md §6.1: the Year a band's dungeons expect, and its Combat Level floor.
pub fn band_requirement(band: u8) -> (u8, u8) {
    match band.clamp(1, 5) {
        1 => (1, 1),
        2 => (2, 12),
        3 => (3, 20),
        4 => (4, 30),
        _ => (6, 40),
    }
}

/// An advisory warning on entering a dungeon of `band` as a Year `year` student at Combat Level
/// `cl` (`None` = fine). Entry is never refused: friends can always go in together, and level sync
/// is progression's to build.
pub fn entry_advice(world: &str, band: u8, year: u8, cl: u8) -> Option<String> {
    let (y, c) = band_requirement(band);
    (year < y || cl < c).then(|| format!("{world} is a T{band} dungeon (Year {y}+, Combat Level {c}+) and you are Year {year}, CL {cl}: expect to be outmatched, and it's Contested."))
}

/// Imports a legacy `dungeon_loot.json` that differs from the defaults into the server.toml layer
/// (unless server.toml already sets `dungeon.loot`). Returns a line for the log.
pub fn import_legacy_file() -> Option<String> {
    let path = config_path()?;
    let bytes = std::fs::read(&path).ok()?;
    let c = match serde_json::from_slice::<LootConfig>(&bytes) {
        Ok(c) => c,
        Err(e) => return Some(format!("dungeon loot: {} ignored ({e}); the table is the dungeon.loot property now", path.display())),
    };
    if c == LootConfig::default() {
        return None;
    }
    let json = serde_json::to_string(&c).ok()?;
    let r = crate::props_cfg::with_layers(|l| {
        if l.effective("dungeon.loot").1 != shared::props::Source::Default {
            return Ok(false);
        }
        l.set_toml("dungeon.loot", &shared::props::PropValue::Str(json)).map(|_| true)
    });
    Some(match r {
        Ok(true) => format!("dungeon loot: imported {} as the dungeon.loot property; move it into server.toml [properties.dungeon.loot]", path.display()),
        Ok(false) => format!("dungeon loot: {} ignored (server.toml sets dungeon.loot)", path.display()),
        Err(e) => format!("dungeon loot: {} ignored ({e})", path.display()),
    })
}

fn config_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_DUNGEON_LOOT") {
        return Some(PathBuf::from(p));
    }
    // Next to the other server state (`OPENHL_SERVER_STATE` = the collectibles file's path).
    if let Some(p) = std::env::var_os("OPENHL_SERVER_STATE") {
        return PathBuf::from(p).parent().map(|d| d.join("dungeon_loot.json"));
    }
    shared::paths::openhl_home().map(|d| d.join("server").join("dungeon_loot.json"))
}

/// What a chest gave: galleons plus "<id> x<n>" stacks (the same strings
/// `hlassets::gamedb::roll_loot` produces and `inventory::grant_chest_loot` parses).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Roll {
    pub gold: u32,
    pub items: Vec<String>,
    /// rc76: the chest's piece of gear (from the band's [`GearOdds`]), kept apart until the rare-find
    /// allowance is applied; [`Roll::join_finds`] moves it into `items`.
    pub finds: Vec<Find>,
}

/// rc76: a piece of gear a chest rolled.
#[derive(Debug, Clone, PartialEq)]
pub struct Find {
    pub id: String,
    pub rarity: Rarity,
}

impl Roll {
    /// Moves the finds into `items` ("<id> x1").
    pub fn join_finds(&mut self) {
        for f in self.finds.drain(..) {
            self.items.push(format!("{} x1", f.id));
        }
    }
}

/// A small deterministic RNG seeded by a string (chest id + player + cycle), so a roll can be
/// reproduced from the audit log.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: &str) -> Rng {
        Rng(seed.bytes().fold(0xA076_1D64_78BD_642Fu64, |h, b| (h ^ b as u64).wrapping_mul(0x1000_0000_01B3)) | 1)
    }

    pub fn f(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    pub fn range(&mut self, r: [u32; 2]) -> u32 {
        let (lo, hi) = (r[0].min(r[1]), r[0].max(r[1]));
        lo + ((self.f() * (hi - lo + 1) as f32) as u32).min(hi - lo)
    }
}

/// The daily purse is spent (economy Stage A): the roll pays no gold, and Knuts a pool rolled
/// become one more roll of the band's plain items (its materials and potions).
pub fn goods_only(cfg: &LootConfig, band: u8, roll: Roll, seed: &str) -> Roll {
    Roll { gold: 0, ..knuts_to_goods(cfg, band, roll, seed) }
}

/// HL loot coin a pool rolled becomes one more roll of the band's plain items (its materials and
/// potions); the purse is kept.
pub fn knuts_to_goods(cfg: &LootConfig, band: u8, roll: Roll, seed: &str) -> Roll {
    let coin = format!("{} x", crate::inventory::LOOT_MONEY_ITEM);
    let had_coin = roll.items.iter().any(|s| s.starts_with(&coin));
    let mut items: Vec<String> = roll.items.into_iter().filter(|s| !s.starts_with(&coin)).collect();
    let b = &cfg.bands[(band.clamp(1, 5) - 1) as usize];
    let goods: Vec<&Entry> = b.pool.iter().filter(|e| e.item.is_some() && e.w > 0.0).collect();
    let total: f32 = goods.iter().map(|e| e.w).sum();
    if had_coin && total > 0.0 {
        let mut rng = Rng::new(&format!("{seed}#goods"));
        let mut x = rng.f() * total;
        if let Some(e) = goods.iter().find(|e| {
            x -= e.w;
            x <= 0.0
        }) {
            items.push(format!("{} x{}", e.item.as_deref().unwrap_or_default(), rng.range(e.qty).max(1)));
        }
    }
    Roll { gold: roll.gold, items, finds: roll.finds }
}

/// What kind of chest is rolled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChestKind {
    /// An ordinary chest: everyone's own roll.
    Stash,
    /// A padlocked, first-come chest.
    Cache,
    /// The cache by a boss (a cache, sealed until the boss falls).
    Boss,
}

impl ChestKind {
    pub fn of(cache: bool, boss: bool) -> ChestKind {
        if boss {
            ChestKind::Boss
        } else if cache {
            ChestKind::Cache
        } else {
            ChestKind::Stash
        }
    }

    pub fn cache(self) -> bool {
        self != ChestKind::Stash
    }
}

/// rc76: the rarity a gear roll of `odds` gives a `kind` of chest for uniforms `u_piece` (is there a
/// piece) and `u_rarity` (which rarity), both in 0..1. `None`: no piece.
pub fn gear_rarity(odds: &GearOdds, kind: ChestKind, u_piece: f32, u_rarity: f32) -> Option<Rarity> {
    let (chance, w) = match kind {
        ChestKind::Stash => (odds.stash, &odds.rarity),
        ChestKind::Cache => (odds.cache, &odds.rarity),
        ChestKind::Boss => (odds.boss, &odds.boss_rarity),
    };
    if u_piece >= chance.clamp(0.0, 1.0) {
        return None;
    }
    let total: f32 = w.iter().map(|x| x.max(0.0)).sum();
    if total <= 0.0 {
        return None;
    }
    let mut x = u_rarity * total;
    for (r, wt) in GEAR_RARITIES.iter().zip(w) {
        x -= wt.max(0.0);
        if x < 0.0 {
            return Some(*r);
        }
    }
    GEAR_RARITIES.iter().zip(w).rev().find(|(_, wt)| **wt > 0.0).map(|(r, _)| *r)
}

/// rc167: [`gear_rarity`] with the rarity from `gear.drops` (the chest's band, a boss cache one band up; the chance of
/// a piece stays `odds`'). `gear.rolls = false`: [`gear_rarity`] (rc166's per-band rarities).
pub fn gear_rarity_in(odds: &GearOdds, kind: ChestKind, band: u8, u_piece: f32, u_rarity: f32) -> Option<Rarity> {
    if !crate::gear::ROLLS.get() {
        return gear_rarity(odds, kind, u_piece, u_rarity);
    }
    let chance = match kind {
        ChestKind::Stash => odds.stash,
        ChestKind::Cache => odds.cache,
        ChestKind::Boss => odds.boss,
    };
    if u_piece >= chance.clamp(0.0, 1.0) {
        return None;
    }
    crate::gear::tier(band.clamp(1, 5) + (kind == ChestKind::Boss) as u8).rarity(u_rarity)
}

/// HL's loot category of the Loom's trait recipes (`Recipe_GearTrait_*`).
pub const TRAIT_RECIPES: &str = "RECIPE_GearTrait";

/// rc147 (`scratch\notes\rc147-econ-protocol.md`): a cache rolls [`TRAIT_RECIPES`] only while a student can weave
/// one: the Loom is on (`OPENHL_LOOM`) and works outside the Room (`loom.require_room` false, or at Gladrags with
/// `loom.outside_room`, the loom-sink pass) or the Room is open (`ror.enabled`). Gold and the number of rolls are
/// unchanged. `OPENHL_TRAIT_RECIPES_LOOM_GATE=0`: always (rc146).
pub fn trait_recipes_roll() -> bool {
    !shared::social::env_on("OPENHL_TRAIT_RECIPES_LOOM_GATE") || crate::economy::loom::reachable()
}

/// Rolls a chest. `pool_roll(category, seed)` resolves a `cat` entry (the server passes
/// `hlassets::gamedb::roll_loot` over the game DB; tests a stub); `gear_pick(rarity, seed)` names a
/// piece of HL dungeon gear of that rarity (the server: [`GearPools::pick`]).
pub fn roll(cfg: &LootConfig, band: u8, kind: ChestKind, seed: &str, mut pool_roll: impl FnMut(&str, &str) -> Vec<String>, mut gear_pick: impl FnMut(Rarity, &str) -> Option<String>) -> Roll {
    let b = &cfg.bands[(band.clamp(1, 5) - 1) as usize];
    let cache = kind.cache();
    let mut rng = Rng::new(seed);
    let mut gold = rng.range(b.gold) as f32 * cfg.contested_gold_mul;
    if !cache && !cfg.stash_gold {
        gold = 0.0;
    }
    let mut rolls = rng.range(b.rolls);
    let mut pool: Vec<&Entry> = b.pool.iter().collect();
    if cache {
        gold *= cfg.cache_gold_mul;
        rolls += cfg.cache_extra_rolls;
        // rc147: no trait recipe while the Loom can't weave one (the roll lands on the pool's other entries).
        let traits = trait_recipes_roll();
        pool.extend(cfg.cache_bonus.iter().filter(|e| traits || e.cat.as_deref() != Some(TRAIT_RECIPES)));
    }
    let total: f32 = pool.iter().map(|e| e.w.max(0.0)).sum();
    let mut items: Vec<String> = vec![];
    for i in 0..rolls {
        if total <= 0.0 {
            break;
        }
        let mut x = rng.f() * total;
        let Some(e) = pool.iter().find(|e| {
            x -= e.w.max(0.0);
            x <= 0.0
        }) else {
            continue;
        };
        if let Some(id) = &e.item {
            items.push(format!("{id} x{}", rng.range(e.qty).max(1)));
        } else if let Some(c) = &e.cat {
            items.extend(pool_roll(c, &format!("{seed}#{i}")));
        }
    }
    let mut finds = vec![];
    if let Some(odds) = &b.gear {
        let mut g = Rng::new(&format!("{seed}#gear"));
        let (u, v) = (g.f(), g.f());
        if let Some(r) = gear_rarity_in(odds, kind, band, u, v)
            && let Some(id) = gear_pick(r, &format!("{seed}#gear"))
        {
            finds.push(Find { id, rarity: r });
        }
    }
    let r = Roll { gold: gold.round() as u32, items, finds };
    if cfg.knuts_to_goods { knuts_to_goods(cfg, band, r, seed) } else { r }
}

/// rc76: HL's dungeon gear by rarity and slot: `VirtualContainerContents` of `RONE_Gear_<Slot>_<Rarity>`
/// (the pools HL's `DUNG_General_*` categories roll from), only ids `GearItems` knows.
#[derive(bevy::prelude::Resource, Default, Clone, Debug)]
pub struct GearPools {
    /// Per [`GEAR_RARITIES`] index: per slot, the pieces.
    pub by: [Vec<Vec<String>>; 4],
}

impl GearPools {
    pub fn load(conn: &rusqlite::Connection) -> GearPools {
        let mut out = GearPools::default();
        for (i, r) in GEAR_RARITIES.iter().enumerate() {
            for slot in ["Back", "Face", "Hand", "Head", "Neck", "Outfit"] {
                let vc = format!("RONE_Gear_{slot}_{}", r.name());
                let ids: Vec<String> = conn
                    .prepare("SELECT v.ItemID FROM VirtualContainerContents v JOIN GearItems g ON g.GearID = v.ItemID WHERE v.VContainerID = ?1 ORDER BY v.ItemID")
                    .and_then(|mut s| s.query_map([&vc], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
                    .unwrap_or_default();
                if !ids.is_empty() {
                    out.by[i].push(ids);
                }
            }
        }
        out
    }

    /// One piece of `rarity`: a slot, then a piece, uniformly (seeded).
    pub fn pick(&self, rarity: Rarity, seed: &str) -> Option<String> {
        let i = GEAR_RARITIES.iter().position(|r| *r == rarity)?;
        let slots = &self.by[i];
        if slots.is_empty() {
            return None;
        }
        let mut rng = Rng::new(&format!("{seed}#pick"));
        let s = &slots[((rng.f() * slots.len() as f32) as usize).min(slots.len() - 1)];
        Some(s[((rng.f() * s.len() as f32) as usize).min(s.len() - 1)].clone())
    }
}

/// rc76: a dungeon of `chests` chests pays a [`RUN_CHESTS`] run: the chance one chest's purse, goods
/// and gear are kept (1 at or under the reference, or with 0).
pub fn run_share(chests: usize, reference: u32) -> f32 {
    if reference == 0 || chests <= reference as usize { 1.0 } else { reference as f32 / chests as f32 }
}

/// rc76: keeps each stack, find and the purse of `roll` with chance `share` (seeded).
pub fn thin(roll: &mut Roll, share: f32, seed: &str) {
    if share >= 1.0 {
        return;
    }
    let mut rng = Rng::new(&format!("{seed}#thin"));
    if rng.f() >= share {
        roll.gold = 0;
    }
    roll.items.retain(|_| rng.f() < share);
    roll.finds.retain(|_| rng.f() < share);
}

/// rc76: the account's rare-find allowance: Epic-or-better finds past `left` are re-picked as Rare.
/// Returns how many Epic+ finds were kept.
pub fn cap_rare(roll: &mut Roll, left: u32, mut gear_pick: impl FnMut(Rarity, &str) -> Option<String>, seed: &str) -> u32 {
    let mut kept = 0;
    for (i, f) in roll.finds.iter_mut().enumerate() {
        if !matches!(f.rarity, Rarity::Epic | Rarity::Legendary) {
            continue;
        }
        if kept < left {
            kept += 1;
        } else if let Some(id) = gear_pick(Rarity::Rare, &format!("{seed}#rare{i}")) {
            *f = Find { id, rarity: Rarity::Rare };
        }
    }
    kept
}

/// The band's commonest material: its pool's heaviest plain item (the first of equals).
pub fn commonest(cfg: &LootConfig, band: u8) -> Option<&str> {
    let b = &cfg.bands[(band.clamp(1, 5) - 1) as usize];
    b.pool.iter().filter(|e| e.w > 0.0).filter_map(|e| Some((e.item.as_deref()?, e.w))).fold(None, |best: Option<(&str, f32)>, (id, w)| if best.is_some_and(|b| b.1 >= w) { best } else { Some((id, w)) }).map(|b| b.0)
}

/// `dungeon.never_empty`: a roll the run share and the purse rules left with nothing holds one unit of the band's
/// [`commonest`] material instead. No gold.
pub fn never_empty(cfg: &LootConfig, band: u8, roll: &mut Roll) {
    if roll.gold == 0
        && roll.items.is_empty()
        && roll.finds.is_empty()
        && let Some(id) = commonest(cfg, band)
    {
        roll.items.push(format!("{id} x1"));
    }
}

/// `dungeon.boss_felix_chance`: does this chest also hold a Felix Felicis? Only a boss or guardian cache, with chance
/// `chance` (seeded), and only for an account that found none today (`found_today`).
pub fn felix_find(kind: ChestKind, seed: &str, chance: f32, found_today: u32) -> bool {
    kind == ChestKind::Boss && found_today == 0 && Rng::new(&format!("{seed}#felix")).f() < chance.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table property round-trips through its JSON value and rejects a wrong shape.
    #[test]
    fn loot_table_property() {
        use shared::props::{PropType, PropValue, Table};
        let v = Table(LootConfig::default()).to_value();
        assert_eq!(Table::<LootConfig>::from_value(&v).map(|t| t.0), Some(LootConfig::default()));
        assert!(Table::<LootConfig>::from_value(&PropValue::Str("{\"bands\": 3}".into())).is_none());
    }

    fn no_gear(_: Rarity, _: &str) -> Option<String> {
        None
    }

    #[test]
    fn rolls_are_banded_and_deterministic() {
        let cfg = LootConfig::legacy();
        let stub = |c: &str, _: &str| vec![format!("{c}_gear x1")];
        let a = roll(&cfg, 1, ChestKind::Stash, "chest|ada|0", stub, no_gear);
        let b = roll(&cfg, 1, ChestKind::Stash, "chest|ada|0", stub, no_gear);
        assert_eq!(a, b, "same seed, same roll");
        assert!((10..=25).contains(&a.gold), "T1 gold with the contested bonus: {}", a.gold);
        assert!(!a.items.is_empty() && a.items.len() <= 2);
        let c = roll(&cfg, 5, ChestKind::Cache, "boss|ada|0", stub, no_gear);
        assert!(c.gold >= 60 * 3, "a T5 cache pays much more: {}", c.gold);
        assert!(c.items.len() >= 5, "3-4 rolls + 2 cache rolls: {:?}", c.items);
        // Every item string parses the way `inventory::grant_chest_loot` expects.
        for s in a.items.iter().chain(&c.items) {
            let (_, n) = s.rsplit_once(" x").expect("id xN");
            assert!(n.parse::<u32>().unwrap() >= 1);
        }
    }

    /// rc158: `dungeon.loot_buff_potions` false turns Maxima, Edurus, Focus and Felix Felicis (and Exceptional bottles)
    /// in every pool into a bottle's worth of their dearer HL ingredients at the same total weight; Wiggenweld (HL's
    /// `DUNG_General_Small`) and every other entry stay as they are.
    #[test]
    fn the_profile_keeps_buff_potions_out_of_the_chests() {
        let mut c = LootConfig::default();
        c.bands[2].pool.push(it(1.0, "Maxima_Exceptional", 1, 1));
        let buffs = |c: &LootConfig| c.bands.iter().flat_map(|b| &b.pool).chain(&c.cache_bonus).filter_map(|e| e.item.clone()).filter(|i| BUFF_POTIONS.contains(&shared::inventory::base_item(i))).count();
        assert!(buffs(&c) >= 5, "the rc76 pools hold Maxima / Edurus / Focus / Felix");
        let s = without_buff_potions(c.clone());
        assert_eq!(buffs(&s), 0);
        let total = |p: &[Entry]| p.iter().map(|e| e.w).sum::<f32>();
        for (a, b) in c.bands.iter().zip(&s.bands) {
            assert!((total(&a.pool) - total(&b.pool)).abs() < 1e-3, "the same total weight");
            assert_eq!((a.gold, a.rolls, &a.gear), (b.gold, b.rolls, &b.gear));
            for e in a.pool.iter().filter(|e| !e.item.as_deref().is_some_and(|i| BUFF_POTIONS.contains(&shared::inventory::base_item(i)))) {
                assert!(b.pool.contains(e), "{e:?} stays");
            }
        }
        // T3's Maxima (weight 10, one bottle) is 2 Leech Juice; T5's (1-2 bottles) 2-4.
        assert!(s.bands[2].pool.contains(&it(10.0, "LeechJuice", 2, 2)), "{:?}", s.bands[2].pool);
        assert!(s.bands[4].pool.contains(&it(10.0, "LeechJuice", 2, 4)), "{:?}", s.bands[4].pool);
        // The cache's Felix (weight 2) is 2 Fluxweed or 2 Lacewing Flies.
        assert!(s.cache_bonus.contains(&it(1.0, "Fluxweed_Byproduct", 2, 2)) && s.cache_bonus.contains(&it(1.0, "LacewingFlies", 2, 2)), "{:?}", s.cache_bonus);
        assert!(BUFF_POTIONS.iter().all(|p| !buff_ingredients(p).is_empty()));
        let has = |c: &LootConfig, id: &str| c.bands.iter().flat_map(|b| &b.pool).chain(&c.cache_bonus).any(|e| e.item.as_deref() == Some(id));
        assert!(has(&s, "WoundCleaning"), "HL's own chest potion stays");
        assert!(!LOOT_BUFF_POTIONS.get(), "default: the inputs");
        assert_eq!(LootConfig::load_with(crate::economy::Switches::ON), effective(LootConfig::default()));
    }

    /// Scaled shop prices (HL `EconomyValue` / 5) of the goods in the default pools; Felix Felicis at its Exchange
    /// base (its ingredients, HL prices it 0). Pools (`cat`) count 0: the same before and after.
    fn loot_price(item: &str) -> f32 {
        match shared::inventory::base_item(item) {
            "Spider_Fang" | "HorklumpJuice" | "Wolf_Byproduct" => 10.0,
            "WoundCleaning" | "LacewingFlies" | "Dugbog_Pellet" | "TrollMucus" | "StenchOfTheDead" | "Dittany_Byproduct" => 20.0,
            "LeechJuice" | "AshwinderEggs" | "Fluxweed_Byproduct" | "Puffskein_Byproduct" => 30.0,
            "Diricawl_Byproduct" => 50.0,
            "FelixFelicis" => 50.0,
            "Maxima" | "Edurus" => 60.0,
            "Kneazle_Byproduct" => 80.0,
            "AMFillPotion" => 100.0,
            "Graphorn_Byproduct" => 140.0,
            "Moonstone" => 4.0,
            _ => 0.0,
        }
    }

    /// One roll's worth of `pool` at [`loot_price`] (the mean quantity of each entry).
    fn roll_value(pool: &[Entry]) -> f32 {
        let w: f32 = pool.iter().map(|e| e.w).sum();
        pool.iter().filter_map(|e| Some(e.w * (e.qty[0] + e.qty[1]) as f32 / 2.0 * loot_price(e.item.as_deref()?))).sum::<f32>() / w.max(1e-9)
    }

    /// Beast-loop pass: by default no chest holds a finished potion but Tier 1's Wiggenweld (Felix nowhere), every new
    /// entry is one of the potion's HL ingredients, and a roll is worth what it was within 10 %.
    #[test]
    fn chests_drop_ingredients_not_potions() {
        assert_eq!((LOOT_BUFF_POTIONS.get(), LOOT_WIGGENWELD_MAX_BAND.get()), (false, 1), "the defaults");
        let (old, new) = (LootConfig::default(), effective(LootConfig::default()));
        let potion = |e: &Entry| e.item.as_deref().map(shared::inventory::base_item).is_some_and(|i| i == "WoundCleaning" || BUFF_POTIONS.contains(&i));
        assert!(new.bands[0].pool.iter().any(|e| e.item.as_deref() == Some("WoundCleaning")), "T1 keeps its Wiggenweld");
        assert!(new.bands[0].pool.iter().filter(|e| potion(e)).all(|e| e.item.as_deref() == Some("WoundCleaning")));
        assert!(new.bands[1..].iter().flat_map(|b| &b.pool).chain(&new.cache_bonus).all(|e| !potion(e)), "no finished potion past T1");
        assert!(!new.bands.iter().flat_map(|b| &b.pool).chain(&new.cache_bonus).any(|e| e.item.as_deref() == Some("FelixFelicis")), "Felix drops nowhere");
        // The replacements are HL recipe inputs of the potion they replace (`PotionDefinition`).
        let recipe = |p: &str| -> &[&str] {
            match p {
                "Maxima" => &["LeechJuice", "Spider_Fang"],
                "Edurus" => &["AshwinderEggs", "Wolf_Byproduct"],
                "AMFillPotion" => &["LacewingFlies", "Fluxweed_Byproduct", "Dugbog_Pellet"],
                "FelixFelicis" => &["LacewingFlies", "Fluxweed_Byproduct"],
                "WoundCleaning" => &["HorklumpJuice", "Dittany_Byproduct"],
                _ => &[],
            }
        };
        for p in BUFF_POTIONS.iter().chain(&["WoundCleaning"]) {
            assert!(buff_ingredients(p).iter().all(|(i, n)| recipe(p).contains(i) && *n >= 1), "{p}");
        }
        for (k, (a, b)) in old.bands.iter().zip(&new.bands).enumerate() {
            let (va, vb) = (roll_value(&a.pool), roll_value(&b.pool));
            assert!((vb / va - 1.0).abs() <= 0.10, "T{}: {va:.1} g a roll -> {vb:.1} g", k + 1);
            assert_eq!((a.gold, a.rolls), (b.gold, b.rolls), "gold untouched");
        }
        let (va, vb) = (roll_value(&old.cache_bonus), roll_value(&new.cache_bonus));
        assert!((vb / va - 1.0).abs() <= 0.10, "cache bonus: {va:.1} -> {vb:.1}");
    }

    /// rc159: `dungeon.health_regen` scales natural regeneration inside a dungeon only; default 1 = the Overland's.
    #[test]
    fn dungeon_regen_share() {
        use shared::net::PlayerWorld;
        let d = PlayerWorld::Dungeon("Castle_Dungeon_1".into());
        assert_eq!(HEALTH_REGEN_IN_DUNGEONS.get(), 1.0, "default: as on the Overland");
        assert_eq!((regen_share(Some(&d)), regen_share(Some(&PlayerWorld::Overland)), regen_share(None)), (1.0, 1.0, 1.0));
        assert_eq!((regen_share_at(Some(&d), 0.0), regen_share_at(Some(&PlayerWorld::Overland), 0.0), regen_share_at(None, 0.0)), (0.0, 1.0, 1.0));
        assert_eq!(regen_share_at(Some(&d), -1.0), 0.0);
    }

    /// rc159: `dungeon.loot_wiggenweld_max_band` 5 changes nothing; 1 (the default since the beast-loop pass) keeps T1's
    /// Wiggenweld and turns every higher band's into Horklump Juice and Dittany at half the weight each, the pool's
    /// total weight unchanged.
    #[test]
    fn wiggenweld_stays_in_the_bands_up_to_the_limit() {
        assert_eq!(LOOT_WIGGENWELD_MAX_BAND.get(), 1, "default: Tier 1 only");
        let c = LootConfig::default();
        assert_eq!(wiggenweld_up_to(c.clone(), 5), c);
        let s = wiggenweld_up_to(c.clone(), 1);
        let has = |b: &BandLoot| b.pool.iter().any(|e| e.item.as_deref() == Some("WoundCleaning"));
        assert!(has(&c.bands[0]) && has(&s.bands[0]), "T1 keeps it");
        for k in 1..5 {
            assert!(!has(&s.bands[k]), "T{} holds none", k + 1);
            let total = |p: &[Entry]| p.iter().map(|e| e.w).sum::<f32>();
            assert!((total(&c.bands[k].pool) - total(&s.bands[k].pool)).abs() < 1e-3);
        }
        // T3's Wiggenweld (weight 10, 1-2 bottles) is Horklump Juice (2 a bottle) and Dittany (1) at 5 each.
        assert!(s.bands[2].pool.contains(&it(5.0, "HorklumpJuice", 2, 4)) && s.bands[2].pool.contains(&it(5.0, "Dittany_Byproduct", 1, 2)), "{:?}", s.bands[2].pool);
        assert_eq!(s.cache_bonus, c.cache_bonus);
        // Both switches together: no finished healing or buff bottle past T1, the cache's Felix included.
        let both = wiggenweld_up_to(without_buff_potions(c), 1);
        assert!(both.bands[1..].iter().flat_map(|b| &b.pool).all(|e| !e.item.as_deref().is_some_and(|i| i == "WoundCleaning" || BUFF_POTIONS.contains(&i))));
    }

    /// Economy Stage A (rc75's table, now `stage_a`): the purse bands ÷ 5, caches × 1.5 and +1 roll;
    /// the legacy table is kept for the purse escape, the Stage A one for the goods escape.
    #[test]
    fn stage_a_table_and_goods_only() {
        let (new, old) = (LootConfig::stage_a(), LootConfig::legacy());
        assert_eq!(new.bands.iter().map(|b| b.gold).collect::<Vec<_>>(), vec![[2, 4], [3, 7], [5, 12], [8, 18], [12, 28]]);
        assert_eq!(old.bands[0].gold, [8, 20]);
        assert_eq!((new.cache_gold_mul, new.cache_extra_rolls), (1.5, 1));
        assert!(new.cache_bonus.iter().any(|e| e.cat.as_deref() == Some("RECIPE_GearTrait")));
        assert_eq!(LootConfig::load_with(crate::economy::Switches::OFF), effective(old.clone()), "escape: the old table");
        assert_eq!(LootConfig::load_with(crate::economy::Switches::RC75), effective(new.clone()), "goods escape: rc75's table");
        assert_eq!(LootConfig::load_with(crate::economy::Switches::ON), effective(LootConfig::default()));
        let stub = |c: &str, _: &str| if c == "DUNG_General_Small" { vec!["Knuts x7".into(), "Knuts x3".into()] } else { vec![format!("{c}_gear x1")] };
        let r = roll(&new, 1, ChestKind::Stash, "chest|ada|0", stub, no_gear);
        assert!((2..=5).contains(&r.gold), "T1 with the contested bonus: {}", r.gold);
        let with_coin = Roll { gold: 9, items: vec!["Knuts x7".into(), "Knuts x3".into(), "Spider_Fang x1".into()], finds: vec![] };
        let g = goods_only(&new, 1, with_coin, "s");
        assert_eq!(g.gold, 0);
        assert!(!g.items.iter().any(|s| s.starts_with("Knuts")), "{:?}", g.items);
        assert_eq!(g.items.len(), 2, "the Knuts became one more material roll: {:?}", g.items);
        let none = goods_only(&new, 1, Roll { gold: 4, items: vec!["Moonstone x1".into()], finds: vec![] }, "s");
        assert_eq!(none, Roll { gold: 0, items: vec!["Moonstone x1".into()], finds: vec![] });
    }

    /// rc147: with the Loom shut (the Room closed and `loom.outside_room` off), a cache rolls no trait recipe; its gold
    /// and number of rolls are those of the same cache with the trait entry gone. Loom-sink pass: by default the Loom
    /// works at Gladrags while the Room is closed, so caches roll them.
    #[test]
    fn caches_hold_no_trait_recipe_while_the_loom_is_shut() {
        assert_eq!(trait_recipes_roll(), crate::economy::loom::reachable(), "the gate follows the Loom");
        let cfg = LootConfig::default();
        assert!(cfg.cache_bonus.iter().any(|e| e.cat.as_deref() == Some(TRAIT_RECIPES)), "the table keeps the entry");
        let mut without = cfg.clone();
        without.cache_bonus.retain(|e| e.cat.as_deref() != Some(TRAIT_RECIPES));
        let pick = |r: Rarity, _: &str| Some(format!("{}_piece", r.name()));
        let stub = |c: &str, _: &str| vec![format!("{c}_roll x1")];
        if trait_recipes_roll() {
            // The Loom works (at Gladrags by default): caches roll trait recipes.
            let rolled = (0..300).any(|i| roll(&cfg, 4, ChestKind::of(true, true), &format!("c{i}"), stub, pick).items.iter().any(|s| s.starts_with(TRAIT_RECIPES)));
            assert!(rolled, "a cache rolls a trait recipe while the Loom works");
            return;
        }
        for i in 0..300 {
            for kind in [ChestKind::of(true, false), ChestKind::of(true, true)] {
                let a = roll(&cfg, 4, kind, &format!("c{i}"), stub, pick);
                assert!(!a.items.iter().any(|s| s.starts_with(TRAIT_RECIPES)), "{:?}", a.items);
                let b = roll(&without, 4, kind, &format!("c{i}"), stub, pick);
                assert_eq!((a.gold, a.items.len()), (b.gold, b.items.len()));
            }
        }
    }

    /// rc76: stashes pay no gold, caches a small purse, no HL loot coin or gear pools in the bands,
    /// gear only through the band's odds; the curve falls as power rises and climbs with the band.
    #[test]
    fn goods_table_and_gear_curve() {
        let cfg = LootConfig::default();
        assert!(cfg.stash_gold && cfg.knuts_to_goods);
        assert!(cfg.bands.iter().all(|b| b.pool.iter().all(|e| e.cat.is_none()) && b.gear.is_some()), "no HL gear pools, gear odds everywhere");
        assert!(!cfg.cache_bonus.iter().any(|e| e.cat.as_deref().is_some_and(|c| c.starts_with("DUNG_"))), "no Legendary pool in caches");
        let pick = |r: Rarity, _: &str| Some(format!("{}_piece", r.name()));
        let stub = |_: &str, _: &str| vec!["Knuts x9".to_string()];
        for i in 0..200 {
            let r = roll(&cfg, 3, ChestKind::Stash, &format!("s{i}"), stub, pick);
            assert!((3..=9).contains(&r.gold), "T3 chest 3-7 x 1.25: {}", r.gold);
            assert!(!r.items.iter().any(|s| s.starts_with("Knuts")), "loot coin became goods");
        }
        // A 133-chest dungeon pays about a 16-chest run.
        let share = run_share(133, 16);
        let (mut kept, mut all) = (0usize, 0usize);
        for i in 0..2000 {
            let mut r = roll(&cfg, 5, ChestKind::Stash, &format!("t{i}"), stub, pick);
            all += r.items.len();
            thin(&mut r, share, &format!("t{i}"));
            kept += r.items.len();
        }
        let got = kept as f32 / all as f32;
        assert!((got - share).abs() < 0.03, "thinned to {got:.3}, wanted {share:.3}");
        assert_eq!(run_share(13, 16), 1.0);
        assert_eq!(run_share(133, 0), 1.0);
        // Per band: the chance a piece is Epic+ / Legendary rises with the band, Legendary only from T3's
        // boss and T4/T5; within a band each rarer step is rarer (power 2 / 5 / 9 / 14).
        let mut prev = (0.0, 0.0);
        for (bi, b) in cfg.bands.iter().enumerate() {
            let o = b.gear.as_ref().unwrap();
            let share = |w: &[f32; 4], from: usize| w[from..].iter().sum::<f32>() / w.iter().sum::<f32>();
            for w in [&o.rarity, &o.boss_rarity] {
                assert!(w[0] + w[1] > w[2] && w[1] >= w[2] && w[2] >= w[3], "T{}: rarer is rarer: {w:?}", bi + 1);
            }
            let now = (share(&o.rarity, 2), share(&o.boss_rarity, 3));
            assert!(now.0 >= prev.0 && now.1 >= prev.1, "T{} pays rarer gear than the band below", bi + 1);
            prev = now;
            if bi < 3 {
                assert_eq!(o.rarity[3], 0.0, "no Legendary from a T1-T3 chest");
            }
            if bi == 0 {
                assert_eq!(o.boss_rarity[2] + o.boss_rarity[3], 0.0, "T1 tops out at Rare");
            }
        }
        // gear_rarity edges.
        let o = cfg.bands[4].gear.clone().unwrap();
        assert_eq!(gear_rarity(&o, ChestKind::Stash, 0.5, 0.0), None, "no piece past the chance");
        assert_eq!(gear_rarity(&o, ChestKind::Boss, 0.99, 0.0), Some(Rarity::Common));
        assert_eq!(gear_rarity(&o, ChestKind::Boss, 0.0, 0.9999), Some(Rarity::Legendary));
    }

    /// rc76: the rare-find allowance turns Epic+ finds past it into Rare ones.
    #[test]
    fn rare_finds_are_capped() {
        let pick = |r: Rarity, _: &str| Some(format!("{}_piece", r.name()));
        let mut r = Roll { gold: 0, items: vec![], finds: vec![Find { id: "a".into(), rarity: Rarity::Legendary }, Find { id: "b".into(), rarity: Rarity::Epic }, Find { id: "c".into(), rarity: Rarity::Common }] };
        assert_eq!(cap_rare(&mut r, 1, pick, "s"), 1);
        assert_eq!(r.finds.iter().map(|f| f.rarity).collect::<Vec<_>>(), vec![Rarity::Legendary, Rarity::Rare, Rarity::Common]);
        r.join_finds();
        assert_eq!(r.items, vec!["a x1".to_string(), "Rare_piece x1".into(), "c x1".into()]);
    }

    /// Loopcheck (Sanctum_Dungeon_Cavern2, 57 chests: 58 of 114 opened empty): the run share thins a many-chest
    /// dungeon's rolls to nothing about half the time. Such a chest holds one unit of its band's commonest material,
    /// never gold; a chest that rolled anything is left as it was.
    #[test]
    fn a_chest_never_opens_empty() {
        assert!(NEVER_EMPTY.get(), "default on");
        let cfg = effective(LootConfig::default());
        let common: Vec<Option<&str>> = (1..=5).map(|b| commonest(&cfg, b)).collect();
        assert_eq!(common, [Some("Spider_Fang"), Some("Spider_Fang"), Some("TrollMucus"), Some("StenchOfTheDead"), Some("StenchOfTheDead")]);
        let share = run_share(57, RUN_CHESTS.get());
        let (mut empty, mut filled) = (0, 0);
        for i in 0..400 {
            let seed = format!("Sanctum|c{i}|1|0");
            let mut r = roll(&cfg, 2, ChestKind::Stash, &seed, |_, _| vec![], no_gear);
            thin(&mut r, share, &seed);
            let r = goods_only(&cfg, 2, r, &seed);
            let before = r.clone();
            let mut after = r;
            never_empty(&cfg, 2, &mut after);
            if before.items.is_empty() && before.finds.is_empty() {
                empty += 1;
                assert_eq!(after, Roll { gold: 0, items: vec!["Spider_Fang x1".into()], finds: vec![] });
            } else {
                filled += 1;
                assert_eq!(after, before, "a chest that rolled something keeps its roll");
            }
        }
        assert!(empty > 100 && filled > 100, "the share empties about half: {empty} empty, {filled} not");
        // A purse alone is not empty.
        let mut purse = Roll { gold: 3, items: vec![], finds: vec![] };
        never_empty(&cfg, 2, &mut purse);
        assert!(purse.items.is_empty());
    }

    /// A boss or guardian cache holds a Felix Felicis with `dungeon.boss_felix_chance`, once a day per account; no
    /// other chest ever does.
    #[test]
    fn felix_comes_only_from_boss_caches_once_a_day() {
        let p = BOSS_FELIX_CHANCE.get();
        assert!(p > 0.0 && p <= 0.1, "rare: {p}");
        let n = 4000;
        let hits = (0..n).filter(|i| felix_find(ChestKind::Boss, &format!("k|boss|{i}|0"), p, 0)).count();
        let got = hits as f32 / n as f32;
        assert!((got - p).abs() < 0.015, "{got} against {p}");
        for i in 0..n {
            let s = format!("k|c|{i}|0");
            assert!(!felix_find(ChestKind::Stash, &s, 1.0, 0) && !felix_find(ChestKind::Cache, &s, 1.0, 0));
            assert!(!felix_find(ChestKind::Boss, &s, 1.0, 1), "one a day");
            assert!(!felix_find(ChestKind::Boss, &s, 0.0, 0), "0: never");
        }
    }

    #[test]
    fn entry_advice_warns_below_the_band() {
        assert!(entry_advice("GobMine_Dungeon_07", 4, 1, 5).is_some());
        assert!(entry_advice("Castle_Dungeon_1", 1, 1, 1).is_none());
        assert!(entry_advice("Cairn_Dungeon_3", 3, 3, 19).is_some(), "the Year is met but not the CL floor");
    }

    #[test]
    fn bands_cover_every_tier() {
        let cfg = LootConfig::default();
        assert_eq!(cfg.bands.len(), 5);
        assert_eq!(cfg.band_of("Castle_Dungeon_1"), 1);
        assert_eq!(cfg.band_of("Unknown_World"), cfg.default_band);
        let json = serde_json::to_string(&cfg).unwrap();
        assert_eq!(serde_json::from_str::<LootConfig>(&json).unwrap(), cfg);
    }

    /// rc118: `dungeon.band_enemy_damage` keeps HL's damage in every band at its default; a short list is 1.0
    /// past its end, a negative entry is 0, and band 0 reads as T1.
    #[test]
    fn band_enemy_damage_defaults_and_bounds() {
        assert!((1..=5).all(|b| band_enemy_damage(b) == 1.0), "every band at HL's damage");
        assert_eq!(band_scale(&[0.5], 3), 1.0, "past the end: 1.0");
        assert_eq!(band_scale(&[0.5, -1.0], 2), 0.0, "never negative");
        assert_eq!(band_scale(&[0.5], 0), 0.5, "band 0 reads as T1");
    }
}
