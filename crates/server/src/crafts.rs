//! Economy Stage F (docs/design/economy.md §5.1, §5.3; progression.md §7.1): **craft skills and
//! mastery**, the requests of the Enchanted Loom (`crate::economy::loom`) and the
//! `crafts::CraftsSync` every Stage F screen reads.
//!
//! - **Skills**: Potioneering (collecting a brew), Herbology (harvesting a planted pot), Beast
//!   Husbandry (by-products, breeding), Enchanting (the Loom). Each job has a difficulty: a skill
//!   below difficulty + [`GAIN_ORANGE`] gains a point, below + [`GAIN_YELLOW`] a point half the time,
//!   above that nothing (progression.md §7.1's orange / yellow / grey), so no trivial loop farms a
//!   skill to 100. Cap: 15 × Year, and [`NON_MASTER_CAP`] unless mastered.
//! - **Mastery** (§5.1, §11.1 #5): at most [`MASTERIES`] crafts. Dropping one sends the skill down to
//!   the non-master cap (the "7 days of lost progress"). A master's unlocks need the skill at
//!   [`MASTER_UNLOCK`] or more: Potioneering brews Thunderbrew and Focus two at a time; Herbology
//!   adds a harvest to every seed; Beast Husbandry breeds and gets a by-product more per collection;
//!   Enchanting works Loom level 3 on Epic and Legendary gear and weaves traits.
//! - **House flavour** (§5.1): a [`HOUSE_BONUS`] chance of one unit more in your house's craft
//!   (Hufflepuff Herbology, Slytherin Potioneering, Ravenclaw Enchanting, Gryffindor Beast Husbandry).
//!
//! Skills live on `gathering::Crafting` (they load with it and commit through `persist::commit_craft`
//! as `CraftOp::Skill`, in the same transaction as the inventory change that earned them).
//! Escape: `OPENHL_CRAFT_MASTERY=0` (no mastery caps, gates, unlocks or house bonus).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    appearance::{Appearance, House},
    crafts::{Craft, CraftsRequest, CraftsSync, ProjectPerk, SkillInfo},
    gathering::GatherAction,
    inventory::{EquipGear, GearPower, InventorySync},
    net::{PlayerName, PlayerWorld, ReliableChannel},
};

use crate::{
    ClientInfo, ServerPlayer,
    economy::loom::{self, LoomCatalog},
    gathering::{Crafting, Done},
    inventory::{GearCatalog, Inventory},
    persist::Persisted,
    store::{CraftOp, Store, crafts::SkillRow},
};

pub mod tuning {
    shared::tunables! {
        prefix = "crafts";
        /// Crafts one character may master (economy.md §5.1, §11.1 #5).
        #[prop(min = 0.0, max = 4.0)]
        pub static MASTERIES: u32 = 2;
        /// A craft not mastered stops here.
        #[prop(min = 0.0, max = 100.0)]
        pub static NON_MASTER_CAP: u32 = 50;
        /// A master's unlocks need the skill at this or more.
        #[prop(min = 0.0, max = 100.0)]
        pub static MASTER_UNLOCK: u32 = 60;
        /// Skill cap per school Year (15 × Year, progression.md §7.1).
        #[prop(min = 0.0, max = 100.0)]
        pub static CAP_PER_YEAR: u32 = 15;
        /// Below a job's difficulty + this, every job gains a point ("orange").
        #[prop(min = 0.0)]
        pub static GAIN_ORANGE: u32 = 10;
        /// Below difficulty + this, half of the jobs gain a point ("yellow"); above, none ("grey").
        #[prop(min = 0.0)]
        pub static GAIN_YELLOW: u32 = 25;
        /// The chance of one unit more in your house's craft (§5.1 house flavour).
        #[prop(min = 0.0, max = 1.0)]
        pub static HOUSE_BONUS: f32 = 0.05;
        /// rc98: progression.md §7.1's skill tiers (25 / 50 / 75 / 100) take effect.
        #[prop()]
        pub static TIERS: bool = true;
        /// rc98, Potioneering and Herbology 25: brew and grow times are cut by this share.
        #[prop(min = 0.0, max = 0.9)]
        pub static TIER_TIME_CUT: f32 = 0.10;
        /// rc98, Potioneering 50: the chance a brew gives one bottle more.
        #[prop(min = 0.0, max = 1.0)]
        pub static TIER_EXTRA_BOTTLE: f32 = 0.15;
        /// rc98, Beast Husbandry 25: Nab-Sack capture time is cut by this share.
        #[prop(min = 0.0, max = 0.9)]
        pub static TIER_CAPTURE_CUT: f32 = 0.15;
        /// rc98 (economy.md §3): a wild herb's seed drop chance rises by this per 25 Herbology.
        #[prop(min = 0.0, max = 0.25)]
        pub static TIER_SEED_BONUS: f32 = 0.05;
        /// rc98, Enchanting 50: weaving a trait over one already on the piece costs this share less gold.
        #[prop(min = 0.0, max = 1.0)]
        pub static TIER_REWEAVE_CUT: f32 = 0.25;
        /// rc101 (progression.md §7.1 Potioneering 75 = economy.md §5.1's Potioneering master): brews can come out
        /// Exceptional (25 % longer; banned in rated duels). Off: no new ones (those made still work).
        #[prop()]
        pub static EXCEPTIONAL: bool = true;
        /// rc101: the Potioneering skill an Exceptional brew needs (past the non-master cap: a master's).
        #[prop(min = 0.0, max = 100.0)]
        pub static EXCEPTIONAL_SKILL: u32 = 75;
        /// rc101: the chance a brew of such a brewer comes out Exceptional.
        #[prop(min = 0.0, max = 1.0)]
        pub static EXCEPTIONAL_CHANCE: f32 = 0.25;
    }
}
pub use tuning::*;

/// `OPENHL_CRAFT_MASTERY=0`: no mastery caps, gates, unlocks or house bonus.
pub fn mastery_on() -> bool {
    shared::social::env_on("OPENHL_CRAFT_MASTERY")
}

fn ix(c: Craft) -> usize {
    Craft::ALL.iter().position(|x| *x == c).unwrap_or(0)
}

/// One character's craft skills.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skills {
    pub points: [u16; 4],
    pub mastered: [bool; 4],
    pub changed_at: [i64; 4],
}

impl Skills {
    pub fn from_rows(rows: &[SkillRow]) -> Self {
        let mut s = Skills::default();
        for r in rows {
            if let Some(c) = Craft::ALL.iter().copied().find(|c| c.key() == r.craft) {
                s.points[ix(c)] = r.points.min(100);
                s.mastered[ix(c)] = r.mastered;
                s.changed_at[ix(c)] = r.changed_at;
            }
        }
        s
    }

    pub fn row(&self, c: Craft) -> SkillRow {
        SkillRow { craft: c.key().into(), points: self.points[ix(c)], mastered: self.mastered[ix(c)], changed_at: self.changed_at[ix(c)] }
    }

    pub fn points(&self, c: Craft) -> u16 {
        self.points[ix(c)]
    }

    pub fn mastered(&self, c: Craft) -> bool {
        self.mastered[ix(c)]
    }

    /// The skill's cap for a student of `year`.
    pub fn cap(&self, c: Craft, year: u8) -> u16 {
        let by_year = (CAP_PER_YEAR.get() * year.max(1) as u32).min(100);
        let by_mastery = if !mastery_on() || self.mastered(c) { 100 } else { NON_MASTER_CAP.get().min(100) };
        by_year.min(by_mastery) as u16
    }

    /// A master of `c` skilled enough for its unlocks.
    pub fn master(&self, c: Craft) -> bool {
        mastery_on() && self.mastered(c) && self.points(c) as u32 >= MASTER_UNLOCK.get()
    }

    /// A master-only job is allowed (mastery is off, or a master).
    pub fn allows(&self, c: Craft) -> bool {
        !mastery_on() || self.master(c)
    }

    /// rc98: progression.md §7.1's tier `at` (25 / 50 / 75 / 100) of `c` is reached (and tiers are on).
    pub fn tier(&self, c: Craft, at: u16) -> bool {
        TIERS.get() && self.points(c) >= at
    }

    /// One job of `difficulty`: a point when "orange", half the time when "yellow" (`roll` in
    /// 0..1), never past the cap. `Some(row)` when the skill changed.
    pub fn gain(&mut self, c: Craft, difficulty: u32, roll: f64, year: u8) -> Option<SkillRow> {
        let p = self.points(c) as u32;
        if p >= self.cap(c, year) as u32 {
            return None;
        }
        let up = if p < difficulty + GAIN_ORANGE.get() { true } else { p < difficulty + GAIN_YELLOW.get() && roll < 0.5 };
        if !up {
            return None;
        }
        self.points[ix(c)] += 1;
        Some(self.row(c))
    }

    /// Masters `c` (a third mastery is refused).
    pub fn master_craft(&mut self, c: Craft, now: i64) -> Result<SkillRow, String> {
        if !mastery_on() {
            return Err("craft mastery is off on this server".into());
        }
        if self.mastered(c) {
            return Err(format!("you have already mastered {}", c.name()));
        }
        // rc76 (launch audit A14): Enchanting is worked only at the Enchanted Loom, in the Room of Requirement;
        // while the Room is closed a mastery of it would be a wasted slot (`OPENHL_HIDE_CLOSED_ROOM=0`: allowed).
        if c == Craft::Enchanting && !shared::ror::enabled() && shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM") {
            return Err("Enchanting is worked at the Enchanted Loom, in the Room of Requirement, which is closed on this server".into());
        }
        let held: Vec<&str> = Craft::ALL.iter().filter(|x| self.mastered(**x)).map(|x| x.name()).collect();
        if held.len() as u32 >= MASTERIES.get() {
            return Err(format!("you have mastered {} already; give one up first (/craft drop <craft>)", held.join(" and ")));
        }
        self.mastered[ix(c)] = true;
        self.changed_at[ix(c)] = now;
        Ok(self.row(c))
    }

    /// Gives up mastery of `c`: the skill falls to the non-master cap.
    pub fn drop_craft(&mut self, c: Craft, now: i64) -> Result<SkillRow, String> {
        if !self.mastered(c) {
            return Err(format!("you haven't mastered {}", c.name()));
        }
        self.mastered[ix(c)] = false;
        self.changed_at[ix(c)] = now;
        let cap = NON_MASTER_CAP.get().min(100) as u16;
        self.points[ix(c)] = self.points[ix(c)].min(cap);
        Ok(self.row(c))
    }

    pub fn infos(&self, year: u8) -> Vec<SkillInfo> {
        Craft::ALL.iter().map(|c| SkillInfo { craft: *c, points: self.points(*c), cap: self.cap(*c, year), mastered: self.mastered(*c), unlocked: self.master(*c) }).collect()
    }
}

/// Potioneering difficulty of a potion (HL ids).
fn potion_difficulty(id: &str) -> u32 {
    match id {
        "WoundCleaning" => 0,
        "Edurus" => 10,
        "Maxima" => 15,
        "InvisibilityPotion" => 30,
        "AMFillPotion" => 40,
        "AutoDamagePotion" => 55,
        "FelixFelicis" => 75,
        _ => 20,
    }
}

/// Herbology difficulty of a plant product.
fn plant_difficulty(id: &str) -> u32 {
    let id = id.to_ascii_lowercase();
    [("mallowsweet", 0), ("dittany", 0), ("knotgrass", 15), ("fluxweed", 15), ("shrivelfig", 25), ("cabbage", 40), ("mandrake", 50), ("tentacula", 60)].iter().find(|(k, _)| id.contains(k)).map_or(20, |x| x.1)
}

/// Beast Husbandry difficulty of a by-product.
fn beast_difficulty(id: &str) -> u32 {
    let id = id.to_ascii_lowercase();
    [("puffskein", 0), ("mooncalf", 5), ("jobberknoll", 10), ("diricawl", 15), ("fwooper", 20), ("niffler", 25), ("kneazle", 30), ("toad", 30), ("thestral", 45), ("graphorn", 55), ("hippogriff", 55), ("unicorn", 65), ("phoenix", 75)]
        .iter()
        .find(|(k, _)| id.contains(k))
        .map_or(20, |x| x.1)
}

/// Before `gathering::act`: master-only actions (`Err` refuses with the text).
pub(crate) fn before_act(action: &GatherAction, c: &Crafting) -> Result<(), String> {
    if let GatherAction::Breed { .. } = action
        && !c.skills.allows(Craft::BeastHusbandry)
    {
        return Err(format!("breeding beasts needs a Beast Husbandry master (skill {}+)", MASTER_UNLOCK.get()));
    }
    Ok(())
}

/// The craft a done gathering action trains, and its difficulty.
/// The attribute whose points give a chance of one more from `c`'s work.
fn craft_attr(c: Craft) -> shared::bloodline::Attr {
    use shared::bloodline::Attr;
    match c {
        Craft::Potioneering => Attr::Potions,
        Craft::Herbology => Attr::Herbology,
        Craft::BeastHusbandry => Attr::Creatures,
        Craft::Enchanting => Attr::Transfiguration,
    }
}

fn trained(done: &Done) -> Option<(Craft, u32)> {
    let first = done.gained.first().map(|s| s.id.as_str()).unwrap_or("");
    Some(match done.action {
        "collect" => (Craft::Potioneering, potion_difficulty(shared::inventory::base_item(first))),
        "harvestplant" => (Craft::Herbology, plant_difficulty(first)),
        "byproducts" if !done.gained.is_empty() => (Craft::BeastHusbandry, beast_difficulty(first)),
        "breed" => (Craft::BeastHusbandry, 40),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// rc98: progression.md §7.1's skill tiers
// ---------------------------------------------------------------------------
//
// | Skill | 25 | 50 | 75 | 100 |
// |---|---|---|---|---|
// | Potioneering | brews 10 % quicker | 15 %: a bottle more | Exceptional (rc101, `crafts.exceptional*`; = §5.1 master) | two brews per station |
// | Herbology | pots 10 % quicker (+5 % wild seeds per 25) | +1 a pot harvest | a fourth greenhouse pot | rare seeds (= §5.1 master) |
// | Beast Husbandry | captures 15 % quicker | +1 by-product (= §5.1 master) | one pen expansion more a biome | breeding (= §5.1 master) |
// | Enchanting | trait success (no failure roll exists) | re-weave 25 % cheaper | | dual traits (needs protocol) |
//
// Where §7.1 and economy.md §5.1 (the newer, owner-approved specialisation) name the same effect, the §5.1
// master unlock owns it and the tier adds nothing (no effect is granted twice). Every tier past 50 needs a
// mastery anyway (`crafts.non_master_cap`), and Years cap skill at 15 × Year, so 25 comes in Year 2.

/// The tiers of §7.1.
pub const TIER_STEPS: [u16; 4] = [25, 50, 75, 100];

/// What tier `at` of `c` does on this server, in play terms (`None`: nothing of its own, see the table).
pub fn tier_effect(c: Craft, at: u16) -> Option<String> {
    let pct = |x: f32| format!("{:.0} %", x * 100.0);
    Some(match (c, at) {
        (Craft::Potioneering, 25) => format!("your brews finish {} sooner", pct(TIER_TIME_CUT.get())),
        (Craft::Potioneering, 50) => format!("a brew gives a bottle more {} of the time", pct(TIER_EXTRA_BOTTLE.get())),
        (Craft::Potioneering, 75) if EXCEPTIONAL.get() && EXCEPTIONAL_SKILL.get() == 75 => {
            format!("{} of your brews come out Exceptional, lasting 25 % longer", pct(EXCEPTIONAL_CHANCE.get()))
        }
        (Craft::Potioneering, 100) => "a potion station brews two of your potions at once".into(),
        (Craft::Herbology, 25) => format!("your pots grow {} faster and wild herbs drop their seeds more often", pct(TIER_TIME_CUT.get())),
        (Craft::Herbology, 50) => "every pot harvest gives one more".into(),
        (Craft::Herbology, 75) => "a fourth pot at the greenhouse potting table".into(),
        (Craft::BeastHusbandry, 25) => format!("you bag beasts {} faster", pct(TIER_CAPTURE_CUT.get())),
        (Craft::BeastHusbandry, 75) => "one pen expansion more in each Vivarium biome".into(),
        (Craft::Enchanting, 50) => format!("weaving a new trait over an old one costs {} less gold", pct(TIER_REWEAVE_CUT.get())),
        _ => return None,
    })
}

/// The next tier of `c` above `points` that does something: (tier, effect).
pub fn next_tier(c: Craft, points: u16) -> Option<(u16, String)> {
    TIER_STEPS.iter().copied().filter(|t| *t > points).find_map(|t| tier_effect(c, t).map(|e| (t, e)))
}

/// rc98 "What next?" line: the craft this character has trained most and what its next tier gives, so a Year 1
/// capped at 15 already knows what 25 brings (text, why). `None`: nothing trained, or no tier left.
pub fn guide_line(s: &Skills, year: u8) -> Option<(String, String)> {
    if !TIERS.get() {
        return None;
    }
    let (c, (t, effect)) = Craft::ALL.iter().copied().filter(|c| s.points(*c) > 0).filter_map(|c| next_tier(c, s.points(c)).map(|n| (c, n))).max_by_key(|(c, _)| s.points(*c))?;
    let p = s.points(c);
    let cap = s.cap(c, year);
    let why = if cap >= t {
        match c {
            Craft::Potioneering => "Brew at a potion station: harder recipes train it once easy ones stop",
            Craft::Herbology => "Harvest pots you planted: harder plants train it once easy ones stop",
            Craft::BeastHusbandry => "Collect your beasts' by-products",
            Craft::Enchanting => "Work gear at the Enchanted Loom",
        }
        .to_owned()
    } else if mastery_on() && !s.mastered(c) && t as u32 > NON_MASTER_CAP.get() {
        format!("Past {} it needs a mastery (/craft master {})", NON_MASTER_CAP.get(), c.key())
    } else {
        let need = (t as u32).div_ceil(CAP_PER_YEAR.get().max(1));
        format!("Year {year} stops at {cap}; Year {need} lets it reach {t}")
    };
    Some((format!("{} {p}: at {t}, {effect}", c.name()), why))
}

/// A job span cut by `crafts.tier_time_cut` (the Potioneering / Herbology 25 tier).
fn cut_span(span: i64) -> i64 {
    cut_by(span, TIER_TIME_CUT.get())
}

/// A job span cut by `cut` (a share, at most 0.9).
fn cut_by(span: i64, cut: f32) -> i64 {
    let keep = 1.0 - cut.clamp(0.0, 0.9) as f64;
    ((span as f64 * keep).ceil() as i64).max(1)
}

/// rc99: the seconds a new `brew` / `grow` job of HL's `base_s` runs for this character, as the job itself
/// will (`gathering::timed`, then [`apply_tiers`]' cut, then the house project's, [`after_act`]), for the station
/// screens' times before a job starts.
pub(crate) fn job_secs(s: &Skills, perk: Option<ProjectPerk>, kind: &str, base_s: i64) -> i64 {
    let span = crate::gathering::timed(base_s);
    let craft = match kind {
        "brew" => Craft::Potioneering,
        "grow" => Craft::Herbology,
        _ => return span,
    };
    let span = if s.tier(craft, 25) { cut_span(span) } else { span };
    match crate::school::house::perk_cut(perk) {
        Some((k, cut)) if k == kind => cut_by(span, cut),
        _ => span,
    }
}

/// Potions a Potioneering master gets two of.
pub(crate) fn master_pair(potion: &str) -> bool {
    matches!(shared::inventory::base_item(potion), "AutoDamagePotion" | "AMFillPotion")
}

/// rc101: does this character brew Exceptional potions (Potioneering at `crafts.exceptional_skill`, a master's)?
pub(crate) fn exceptional_brewer(s: &Skills) -> bool {
    EXCEPTIONAL.get() && s.points(Craft::Potioneering) as u32 >= EXCEPTIONAL_SKILL.get() && s.allows(Craft::Potioneering)
}

/// rc101: a brew just started comes out Exceptional when `roll` (0..1) is under `crafts.exceptional_chance`: the
/// job's potion becomes its Exceptional variant. Decided at the start, like the Potioneering 50 bottle, so the
/// station shows it while it brews and the collection is the job's own item.
fn exceptional_brew(done: &mut Done, c: &mut Crafting, roll: f64) {
    if roll >= EXCEPTIONAL_CHANCE.get() as f64 {
        return;
    }
    for op in done.ops.iter_mut() {
        if let CraftOp::PutJob(j) = op
            && j.kind == "brew"
            && let Some(x) = shared::inventory::exceptional_of(&j.item)
        {
            j.item = x.to_owned();
            if let Some(live) = c.jobs.get_mut(&j.slot) {
                live.item = j.item.clone();
            }
            done.text.push_str(" (Exceptional: it lasts 25 % longer)");
        }
    }
}

/// rc99: the bottles a brew of `potion` (HL's `base` yield) gives this character for sure: a master's
/// second of a pair potion. The Potioneering 50 chance is not a sure bottle, so it is not counted.
pub(crate) fn brew_yield(s: &Skills, potion: &str, base: u32) -> u32 {
    base + u32::from(s.master(Craft::Potioneering) && master_pair(potion) && base < 2)
}

/// The more a pot harvest gives this character (Herbology 50), set on the pot when planted.
fn harvest_bonus(s: &Skills) -> u32 {
    u32::from(s.tier(Craft::Herbology, 50))
}

/// rc99: a pot harvest of HL's `base` for this character (before the pot's own soil and season).
pub(crate) fn plant_yield(s: &Skills, base: u32) -> u32 {
    base + harvest_bonus(s)
}

/// Cuts the time of `done`'s new `kind` jobs (still to run) by `cut` (`crafts.tier_time_cut`, a house project's),
/// in the op and the live job. The new ready time, if any job changed.
fn quicken(done: &mut Done, c: &mut Crafting, kind: &str, now: i64, cut: f32) -> Option<i64> {
    let mut out = None;
    for op in done.ops.iter_mut() {
        if let CraftOp::PutJob(j) = op
            && j.kind == kind
            && j.ready_at > now
            && j.ready_at != i64::MAX
        {
            j.ready_at = j.started + cut_by(j.ready_at - j.started, cut);
            if let Some(live) = c.jobs.get_mut(&j.slot) {
                live.ready_at = j.ready_at;
            }
            out = Some(j.ready_at);
        }
    }
    out
}

/// rc98: the §7.1 tiers a done gathering action earns (`roll` in 0..1 for the chance ones).
pub(crate) fn apply_tiers(done: &mut Done, c: &mut Crafting, roll: f64, now: i64) {
    if !TIERS.get() {
        return;
    }
    let s = c.skills.clone();
    match done.action {
        "brew" => {
            if s.tier(Craft::Potioneering, 25)
                && let Some(at) = quicken(done, c, "brew", now, TIER_TIME_CUT.get())
            {
                done.text.push_str(&format!(" (Potioneering 25: ready in {} s)", at - now));
            }
            // Potioneering 50: the bottle is decided when the brew starts, so the station shows it (the job's qty).
            if s.tier(Craft::Potioneering, 50) && roll < TIER_EXTRA_BOTTLE.get() as f64 {
                for op in done.ops.iter_mut() {
                    if let CraftOp::PutJob(j) = op
                        && j.kind == "brew"
                    {
                        j.qty += 1;
                        if let Some(live) = c.jobs.get_mut(&j.slot) {
                            live.qty = j.qty;
                        }
                        done.text.push_str(&format!(" (Potioneering 50: {} bottles this time)", j.qty));
                    }
                }
            }
        }
        "plant" | "harvestplant" => {
            if s.tier(Craft::Herbology, 25)
                && let Some(at) = quicken(done, c, "grow", now, TIER_TIME_CUT.get())
            {
                done.text.push_str(&format!(" (Herbology 25: grown in {} s)", at - now));
            }
            // Herbology 50: one more a harvest, set on the pot when it is planted (the potting table shows it).
            if done.action == "plant" && harvest_bonus(&s) > 0 {
                for op in done.ops.iter_mut() {
                    if let CraftOp::PutJob(j) = op
                        && j.kind == "grow"
                    {
                        j.qty += harvest_bonus(&s);
                        if let Some(live) = c.jobs.get_mut(&j.slot) {
                            live.qty = j.qty;
                        }
                        done.text.push_str(&format!(" (Herbology 50: {} a harvest)", j.qty));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Wild seed drop chance bonus for this character (economy.md §3: `crafts.tier_seed_bonus` per 25 Herbology).
pub(crate) fn seed_bonus(s: &Skills) -> f32 {
    if !TIERS.get() {
        return 0.0;
    }
    (s.points(Craft::Herbology) / 25).min(4) as f32 * TIER_SEED_BONUS.get()
}

/// Nab-Sack capture seconds for this character (Beast Husbandry 25).
pub fn capture_secs(s: Option<&Skills>, secs: f32) -> f32 {
    if s.is_some_and(|s| s.tier(Craft::BeastHusbandry, 25)) { secs * (1.0 - TIER_CAPTURE_CUT.get().clamp(0.0, 0.9)) } else { secs }
}

/// Extra pen expansions a biome may take (Beast Husbandry 75).
pub fn extra_expansions(s: &Skills) -> u32 {
    u32::from(s.tier(Craft::BeastHusbandry, 75))
}

/// The tier a gained point just reached, said once ("Herbology 25: your pots grow 10 % faster ...").
fn tier_reached(c: Craft, points: u16) -> Option<String> {
    if !TIERS.get() || !TIER_STEPS.contains(&points) {
        return None;
    }
    tier_effect(c, points).map(|e| format!(" {} {points}: {e}.", c.name()))
}

/// After a successful `gathering::act`: a master's unlocks, the house bonus and the skill point,
/// applied to the inventory and to `done` (its ops commit them in the same transaction).
pub(crate) fn after_act(done: &mut Done, inv: &mut Inventory, c: &mut Crafting, house: Option<House>, sheet: Option<shared::bloodline::Sheet>, now: i64) {
    let year = c.year();
    let mastery = mastery_on();
    // rc98: progression.md §7.1's tiers.
    let roll = if done.action == "brew" && c.skills.tier(Craft::Potioneering, 50) { roll01(c, now, 0x71e5) } else { 1.0 };
    apply_tiers(done, c, roll, now);
    // A finished house project (`school::house::Projects::perk`): this term its house's pots grow, or brews
    // finish, sooner. After the tier's cut, as `job_secs` shows it.
    if let Some((kind, cut)) = crate::school::house::perk_cut(c.perk)
        && matches!((done.action, kind), ("brew", "brew") | ("plant" | "harvestplant", "grow"))
        && let Some(at) = quicken(done, c, kind, now, cut)
    {
        done.text.push_str(&format!(" (your house's project: ready in {} s)", at - now));
    }
    // rc101: an Exceptional brew.
    if done.action == "brew" && exceptional_brewer(&c.skills) {
        let roll = roll01(c, now, 0xe8c3);
        exceptional_brew(done, c, roll);
    }
    // Potioneering master: Thunderbrew and Focus come two at a time.
    if mastery && done.action == "collect" && c.skills.master(Craft::Potioneering) {
        let extra: Vec<String> = done.gained.iter().filter(|s| master_pair(&s.id) && s.qty < 2).map(|s| s.id.clone()).collect();
        for id in extra {
            add_gained(done, inv, &id, 1, "a master's second");
        }
    }
    // Herbology master: one harvest more from every seed.
    if mastery && done.action == "plant" && c.skills.master(Craft::Herbology) {
        for op in done.ops.iter_mut() {
            if let CraftOp::PutJob(j) = op
                && j.kind == "grow"
                && j.left >= 0
            {
                j.left += 1;
                if let Some(live) = c.jobs.get_mut(&j.slot) {
                    live.left = j.left;
                }
                done.text.push_str(" (a master's extra harvest)");
            }
        }
    }
    // Beast Husbandry master: one by-product more per collection.
    if mastery && done.action == "byproducts" && c.skills.master(Craft::BeastHusbandry) {
        let ids: Vec<String> = done.gained.iter().filter(|s| s.id.ends_with("_Byproduct")).map(|s| s.id.clone()).collect();
        for id in ids {
            add_gained(done, inv, &id, 1, "a master's touch");
        }
    }
    let Some((craft, difficulty)) = trained(done) else { return };
    // House flavour: one unit more, now and then, in your house's craft.
    let roll = roll01(c, now, 0x5eed);
    if mastery
        && house == Some(craft.house())
        && roll < HOUSE_BONUS.get() as f64
        && let Some(id) = done.gained.first().map(|s| s.id.clone())
    {
        add_gained(done, inv, &id, 1, "house luck");
    }
    // The character's attribute in this craft (docs/design/bloodlines.md): its percentage is the chance of one more.
    let knack = sheet.map_or(0.0, |s| s.pct(craft_attr(craft)));
    if knack > 0.0
        && roll01(c, now, 0xb10d) < knack as f64 / 100.0
        && let Some(id) = done.gained.first().map(|s| s.id.clone())
    {
        add_gained(done, inv, &id, 1, craft_attr(craft).name());
    }
    let roll = roll01(c, now, 0x5ca1e);
    if let Some(row) = c.skills.gain(craft, difficulty, roll, year) {
        done.text.push_str(&format!(" ({} {})", craft.name(), row.points));
        // rc98: a tier reached is said once, with what it does.
        if let Some(t) = tier_reached(craft, row.points) {
            done.text.push_str(&t);
        }
        done.ops.push(CraftOp::Skill(row));
    }
}

fn add_gained(done: &mut Done, inv: &mut Inventory, id: &str, n: u32, why: &str) {
    inv.add(id, n);
    match done.gained.iter_mut().find(|s| s.id == id) {
        Some(s) => s.qty += n,
        None => done.gained.push(shared::inventory::ItemStack { id: id.to_owned(), qty: n }),
    }
    done.text.push_str(&format!(" (+{n} {id}: {why})"));
}

/// A roll in 0..1 from the character's counter (deterministic per character and time).
fn roll01(c: &mut Crafting, now: i64, salt: u64) -> f64 {
    c.roll(salt, now)
}

// ---------------------------------------------------------------------------
// Requests and the sync
// ---------------------------------------------------------------------------

/// One request from a player, fanned out to the system that serves its kind.
#[derive(Message, Clone, Debug)]
pub struct CraftsJob {
    pub player: Entity,
    pub name: String,
    pub req: CraftsRequest,
}

/// What to tell a player in the next [`CraftsSync`].
#[derive(Component, Clone, Debug, Default)]
pub struct CraftsOutbox {
    pub send: bool,
    /// The Loom screen is open: include the pieces.
    pub loom: bool,
    pub ok: bool,
    pub text: String,
}

impl CraftsOutbox {
    pub fn tell(&mut self, ok: bool, text: impl Into<String>) {
        self.send = true;
        self.ok = ok;
        self.text = text.into();
    }
}

/// Masters' `/loom assist <name>` offers: (master, the student's name, until real s).
#[derive(Resource, Default)]
pub struct LoomAssists(pub Vec<(Entity, String, f32)>);

fn receive(mut links: Query<(&mut MessageReceiver<CraftsRequest>, &ClientInfo), With<ClientOf>>, mut jobs: MessageWriter<CraftsJob>) {
    for (mut rx, info) in &mut links {
        let Some(player) = info.player else {
            rx.receive().for_each(drop);
            continue;
        };
        for req in rx.receive().take(8) {
            jobs.write(CraftsJob { player, name: info.name.clone().unwrap_or_default(), req });
        }
    }
}

fn outbox<'a>(commands: &mut Commands, boxes: &'a mut Query<&mut CraftsOutbox>, e: Entity) -> Option<Mut<'a, CraftsOutbox>> {
    if boxes.get(e).is_err() {
        commands.entity(e).try_insert(CraftsOutbox::default());
        return None;
    }
    boxes.get_mut(e).ok()
}

/// Sync / mastery requests.
fn skill_requests(
    mut commands: Commands,
    mut jobs: MessageReader<CraftsJob>,
    store: Option<Res<Store>>,
    mut players: Query<(&Inventory, &mut Crafting, Option<&mut Persisted>)>,
    mut boxes: Query<&mut CraftsOutbox>,
) {
    let now = crate::store::now();
    for job in jobs.read() {
        let res: Result<String, String> = match &job.req {
            // rc99: a station screen opening asks this; resend the `CraftSync` too, so its recipe / seed times and
            // yields (per player, `gathering::Crafting::sync`) match the skills and props it reads now.
            CraftsRequest::Sync => {
                if let Ok((_, mut cr, _)) = players.get_mut(job.player) {
                    cr.mark_dirty();
                }
                Ok(String::new())
            }
            CraftsRequest::Master(c) | CraftsRequest::Drop(c) => {
                let Ok((inv, mut cr, persisted)) = players.get_mut(job.player) else { continue };
                if !cr.is_ready() || persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
                    Err("your character is still loading".into())
                } else {
                    let master = matches!(job.req, CraftsRequest::Master(_));
                    let r = if master { cr.skills.master_craft(*c, now) } else { cr.skills.drop_craft(*c, now) };
                    match r {
                        Ok(row) => {
                            if let (Some(s), Some(mut p)) = (store.as_deref(), persisted) {
                                crate::persist::commit_craft(s, &mut p, inv, "craft_mastery", vec![CraftOp::Skill(row.clone())], |_| {});
                            }
                            // rc99: mastery moves the station screens' yields (and a drop, the skill's tiers).
                            cr.mark_dirty();
                            info!("crafts: {} {} {} (skill {})", job.name, if master { "mastered" } else { "gave up" }, c.name(), row.points);
                            Ok(if master { format!("You are now a {} master.", c.name()) } else { format!("You gave up {} mastery; the skill is {} now.", c.name(), row.points) })
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            _ => continue,
        };
        // A refused mastery is a skill refusal; `Sync` just resends.
        if let Some(mut b) = outbox(&mut commands, &mut boxes, job.player) {
            match res {
                Ok(t) if t.is_empty() => b.send = true,
                Ok(t) => b.tell(true, t),
                Err(e) => b.tell(false, e),
            }
        } else {
            let (ok, text) = match res {
                Ok(t) => (true, t),
                Err(e) => (false, e),
            };
            commands.entity(job.player).try_insert(CraftsOutbox { send: true, ok, text, ..default() });
        }
    }
}

/// Is `world` the Room of Requirement?
fn in_room(world: &PlayerWorld) -> bool {
    matches!(world, PlayerWorld::Dungeon(k) if crate::dungeons::is_room_of_requirement(k))
}

/// Loom-sink pass (`loom.outside_room`): does a player stand at Gladrags Wizardwear? By its shopkeeper, or within
/// `commissions::CLOSED_SHOP_M` of its door (the Loom stays there while the shopkeeper sleeps), as `/deliver` finds a shop.
fn at_gladrags(world: &PlayerWorld, pos: &Position, npcs: &[(&shared::net::Npc, Vec3)], pop: Option<&crate::population::Population>, school: Option<&crate::school::SchoolData>) -> bool {
    use crate::quests::commissions::{CLOSED_SHOP_M, shop};
    let Some(at) = crate::wardrobe::overland_feet(Some(pos), Some(world)).map(|f| f + Vec3::Y * shared::movement::FLOAT_HEIGHT) else { return false };
    let door = school.and_then(|s| s.ix.get(shop(loom::SHOP).1).and_then(|&i| s.places.get(i))).map(|pl| pl.feet);
    crate::inventory::vendor_dev_override() || door.is_some_and(|d| at.distance(d) <= CLOSED_SHOP_M) || crate::inventory::shop_in_reach(loom::SHOP, Some(at), npcs.iter().copied(), pop)
}

/// The Loom: open, upgrade, weave, assist.
fn loom_requests(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut jobs: MessageReader<CraftsJob>,
    loom_cat: Option<Res<LoomCatalog>>,
    gear: Option<Res<GearCatalog>>,
    store: Option<Res<Store>>,
    mut assists: ResMut<LoomAssists>,
    bus: Option<Res<crate::quests::feed::GameBus>>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &Position, &PlayerWorld, &mut Inventory, &mut Crafting, Option<&mut Persisted>, &mut GearPower)>,
    mut boxes: Query<&mut CraftsOutbox>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    // Loom-sink pass: Gladrags keeps the Loom while the Room is closed.
    (npcs, pop, school): (Query<(&shared::net::Npc, &Position), Without<ServerPlayer>>, Option<Res<crate::population::Population>>, Option<Res<crate::school::SchoolData>>),
    infos: Query<&ClientInfo>,
) {
    let t = time.elapsed_secs();
    assists.0.retain(|a| a.2 > t);
    // Gear pass: `/loom unpick ...` chat lines (`loom::intercept`).
    let unpicks: Vec<(Entity, String)> = loom::take_unpicks().into_iter().filter_map(|(link, line)| Some((infos.get(link).ok()?.player?, line))).collect();
    let npc_list: Vec<(&shared::net::Npc, Vec3)> = if jobs.is_empty() && unpicks.is_empty() { vec![] } else { npcs.iter().map(|(n, p)| (n, p.0)).collect() };
    let at_shop = |w: &PlayerWorld, p: &Position| at_gladrags(w, p, &npc_list, pop.as_deref(), school.as_deref());
    for (player, line) in unpicks {
        let res = match loom::parse_unpick(&line) {
            Some(Ok((piece, r, stat))) => work(&mut players, &assists, player, loom_cat.as_deref(), gear.as_deref(), store.as_deref(), bus.as_deref(), &mut inv_tx, &at_shop, |l, g, inv, who| loom::unpick(l, g, inv, &piece, &r, stat, who), t),
            Some(Err(usage)) => Err(usage),
            None => continue,
        };
        let (ok, text) = match res {
            Ok(t) => (true, t),
            Err(e) => (false, e),
        };
        info!("loom: {line}: {}{text}", if ok { "" } else { "refused: " });
        loom_reply(&mut commands, &mut boxes, player, ok, text);
    }
    for job in jobs.read() {
        let res: Result<String, String> = match &job.req {
            CraftsRequest::OpenLoom => Ok(String::new()),
            CraftsRequest::Assist { name } => {
                let Ok((_, me, _, _, _, _, cr, _, _)) = players.get(job.player) else { continue };
                if !cr.skills.master(Craft::Enchanting) {
                    Err(format!("only an Enchanting master (skill {}+) can work the Loom for others", MASTER_UNLOCK.get()))
                } else if players.iter().all(|p| !p.1.0.eq_ignore_ascii_case(name)) {
                    Err(format!("{name} isn't here"))
                } else if me.0.eq_ignore_ascii_case(name) {
                    Err("you can work your own gear".into())
                } else {
                    assists.0.retain(|a| a.0 != job.player);
                    assists.0.push((job.player, name.clone(), t + loom::ASSIST_S.get()));
                    Ok(format!("You offer to work {name}'s next Loom job for {:.0} s.", loom::ASSIST_S.get()))
                }
            }
            CraftsRequest::Upgrade { gear: r, stat } => work(&mut players, &assists, job.player, loom_cat.as_deref(), gear.as_deref(), store.as_deref(), bus.as_deref(), &mut inv_tx, &at_shop, |l, g, inv, who| loom::upgrade(l, g, inv, r, *stat, who), t),
            CraftsRequest::Trait { gear: r, recipe } => work(&mut players, &assists, job.player, loom_cat.as_deref(), gear.as_deref(), store.as_deref(), bus.as_deref(), &mut inv_tx, &at_shop, |l, g, inv, who| loom::weave(l, g, inv, r, recipe, who), t),
            _ => continue,
        };
        let (ok, text) = match res {
            Ok(t) => (true, t),
            Err(e) => (false, e),
        };
        info!("loom: {} {:?}: {}{text}", job.name, job.req, if ok { "" } else { "refused: " });
        loom_reply(&mut commands, &mut boxes, job.player, ok, text);
    }
}

/// A Loom answer in the player's next [`CraftsSync`] (with the Loom's pieces).
fn loom_reply(commands: &mut Commands, boxes: &mut Query<&mut CraftsOutbox>, player: Entity, ok: bool, text: String) {
    match outbox(commands, boxes, player) {
        Some(mut b) => {
            b.loom = true;
            if text.is_empty() {
                b.send = true;
            } else {
                b.tell(ok, text);
            }
        }
        None => {
            commands.entity(player).try_insert(CraftsOutbox { send: true, loom: true, ok, text });
        }
    }
}

/// One Loom job for `job.player`: the place, the worker (own mastery or a master standing by), the
/// work itself, the skill point (the worker's), the commit and the quest counter.
fn work(
    players: &mut Query<(Entity, &PlayerName, &ServerPlayer, &Position, &PlayerWorld, &mut Inventory, &mut Crafting, Option<&mut Persisted>, &mut GearPower)>,
    assists: &LoomAssists,
    player: Entity,
    loom_cat: Option<&LoomCatalog>,
    gear: Option<&GearCatalog>,
    store: Option<&Store>,
    bus: Option<&crate::quests::feed::GameBus>,
    inv_tx: &mut Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    at_shop: &dyn Fn(&PlayerWorld, &Position) -> bool,
    f: impl FnOnce(&LoomCatalog, &GearCatalog, &mut Inventory, loom::Worker) -> Result<loom::Worked, String>,
    t: f32,
) -> Result<String, String> {
    let (Some(lc), Some(gc)) = (loom_cat, gear) else { return Err("the Loom isn't set up on this server".into()) };
    let Ok((_, name, _, pos, world, _, cr, _, _)) = players.get(player) else { return Err("not loaded".into()) };
    let outside = loom::outside_room();
    loom::place(loom::REQUIRE_ROOM.get(), shared::ror::enabled(), outside, in_room(world), outside && at_shop(world, pos))?;
    let own_master = cr.skills.allows(Craft::Enchanting);
    // A master standing by who offered to work this student's gear.
    let at = pos.0;
    let own_cut = cr.skills.tier(Craft::Enchanting, 50);
    let helping = assists.0.iter().filter(|a| a.1.eq_ignore_ascii_case(&name.0) && a.2 > t).find_map(|a| {
        let (_, _, _, p, w, _, c, _, _) = players.get(a.0).ok()?;
        (c.skills.master(Craft::Enchanting) && w == world && p.0.distance(at) <= loom::ASSIST_M.get()).then_some((a.0, c.skills.tier(Craft::Enchanting, 50)))
    });
    let helper = helping.map(|h| h.0);
    // rc98: the worker's Enchanting 50 (the master standing by, when one works the piece).
    let reweave_cut = helping.map_or(own_cut, |h| h.1);
    let Ok((_, _, sp, _, _, mut inv, mut cr, mut persisted, mut gp)) = players.get_mut(player) else { return Err("not loaded".into()) };
    if !cr.is_ready() || persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
        return Err("your character is still loading".into());
    }
    let worked = f(lc, gc, &mut inv, loom::Worker { master: own_master, assisted: helper.is_some(), reweave_cut })?;
    crate::inventory::recompute_power(gc, &inv, &mut gp);
    let now = crate::store::now();
    let mut ops = vec![];
    if helper.is_none() {
        let year = cr.year();
        let roll = cr.roll(worked.iid, now);
        if let Some(row) = cr.skills.gain(loom::CRAFT, worked.difficulty, roll, year) {
            ops.push(CraftOp::Skill(row));
        }
    }
    if let (Some(s), Some(p)) = (store, persisted.as_deref_mut()) {
        crate::persist::commit_craft(s, p, &inv, "loom", ops, |_| {});
    }
    if let Ok(mut tx) = inv_tx.get_mut(sp.link) {
        tx.send::<ReliableChannel>(inv.sync());
    }
    crate::quests::emit(bus, player, crate::quests::model::Ev::GearUpgrade);
    let mut text = worked.text.clone();
    // The assisting master trains Enchanting.
    if let Some(h) = helper
        && let Ok((_, hname, _, _, _, hinv, mut hc, hp, _)) = players.get_mut(h)
    {
        let year = hc.year();
        let roll = hc.roll(worked.iid ^ 0xa55, now);
        if let Some(row) = hc.skills.gain(loom::CRAFT, worked.difficulty, roll, year)
            && let (Some(s), Some(mut p)) = (store, hp)
        {
            crate::persist::commit_craft(s, &mut p, &hinv, "loom_assist", vec![CraftOp::Skill(row)], |_| {});
        }
        text = format!("{text} (worked by {})", hname.0);
    }
    Ok(text)
}

/// Wearing a gear instance.
fn equip_requests(
    gear: Option<Res<GearCatalog>>,
    mut links: Query<(&mut MessageReceiver<EquipGear>, &ClientInfo, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<(&mut Inventory, &mut GearPower, &mut Appearance)>,
) {
    let Some(cat) = gear.as_deref() else { return };
    for (mut rx, info, mut tx) in &mut links {
        let Some(EquipGear(iid)) = rx.receive().last() else { continue };
        let Some(player) = info.player else { continue };
        let Ok((mut inv, mut gp, mut look)) = players.get_mut(player) else { continue };
        if crate::inventory::equip_instance(cat, &mut inv, &mut gp, &mut look, iid) {
            tx.send::<ReliableChannel>(inv.sync());
        }
    }
}

/// Builds and sends each player's [`CraftsSync`] when something asked for it.
fn send_syncs(
    loom_cat: Option<Res<LoomCatalog>>,
    gear: Option<Res<GearCatalog>>,
    projects: Option<Res<crate::school::house::Projects>>,
    mut players: Query<(&ServerPlayer, &mut CraftsOutbox, &Inventory, &Crafting, Option<&crate::school::Student>, Option<&Persisted>)>,
    mut links: Query<&mut MessageSender<CraftsSync>, With<ClientOf>>,
) {
    for (sp, mut b, inv, cr, st, p) in &mut players {
        if !b.send {
            continue;
        }
        b.send = false;
        let mut sync = CraftsSync { skills: cr.skills.infos(cr.year()), ok: b.ok, text: std::mem::take(&mut b.text), ..default() };
        b.ok = true;
        if b.loom
            && let (Some(l), Some(g)) = (loom_cat.as_deref(), gear.as_deref())
        {
            sync.loom = Some(loom::pieces(l, g, inv));
            sync.traits = loom::traits(l, inv);
        }
        if let (Some(pr), Some(st)) = (projects.as_deref(), st) {
            sync.project = pr.info(st.house, p.map(|p| p.character_id), crate::store::now());
        }
        if let Ok(mut tx) = links.get_mut(sp.link) {
            tx.send::<ReliableChannel>(sync);
        }
    }
}

static CMDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Console lines for this module (`/crafts ...`, forwarded by main's console).
pub fn push_command(line: String) {
    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// rc98 operator console: `/crafts <name>` (skills and the tiers each reaches), `/crafts <name> <craft> <points>
/// [master]` (sets a skill, past the Year cap: tests and support; committed and audited as `admin`), `/crafts
/// stations` (every brewing station and potting table, for a test's teleport).
fn console(store: Option<Res<Store>>, places: Option<Res<crate::gathering::Placements>>, mut players: Query<(&PlayerName, &Inventory, &mut Crafting, Option<&mut Persisted>, Option<&mut CraftsOutbox>)>) {
    let lines = std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner()));
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.get(1).copied(), w.get(2).copied(), w.get(3).and_then(|p| p.parse::<u16>().ok())) {
            (Some("stations"), ..) => {
                for (id, kind, p) in places.iter().flat_map(|pl| pl.station_list()) {
                    println!("  station {id} {kind:?} ({:.1}, {:.1}, {:.1})", p.x, p.y, p.z);
                }
            }
            (Some(who), Some(craft), Some(points)) => {
                let Some(c) = Craft::parse(craft) else {
                    println!("/crafts: no craft {craft} (potioneering, herbology, beasts, enchanting)");
                    continue;
                };
                let Some((_, inv, mut cr, persisted, outbox)) = players.iter_mut().find(|p| p.0.0.eq_ignore_ascii_case(who)) else {
                    println!("/crafts: no player {who}");
                    continue;
                };
                let i = ix(c);
                cr.skills.points[i] = points.min(100);
                if w.get(4) == Some(&"master") && !cr.skills.mastered[i] {
                    cr.skills.mastered[i] = true;
                    cr.skills.changed_at[i] = crate::store::now();
                }
                let row = cr.skills.row(c);
                if let (Some(s), Some(mut p)) = (store.as_deref(), persisted) {
                    crate::persist::commit_craft(s, &mut p, inv, "admin", vec![CraftOp::Skill(row.clone())], |_| {});
                }
                if let Some(mut b) = outbox {
                    b.send = true;
                }
                cr.mark_dirty();
                println!("/crafts: {who} {} {} (master {})", c.name(), row.points, row.mastered);
            }
            (Some(who), ..) => match players.iter().find(|p| p.0.0.eq_ignore_ascii_case(who)) {
                Some((_, _, cr, _, _)) => {
                    for c in Craft::ALL {
                        let p = cr.skills.points(c);
                        let got: Vec<String> = TIER_STEPS.iter().filter(|t| cr.skills.tier(c, **t)).filter_map(|t| tier_effect(c, *t).map(|e| format!("{t}: {e}"))).collect();
                        let next = next_tier(c, p).map_or(String::new(), |(t, e)| format!("; next {t}: {e}"));
                        println!("  {} {p}/{} master {} | {}{next}", c.name(), cr.skills.cap(c, cr.year()), cr.skills.mastered(c), if got.is_empty() { "no tier yet".into() } else { got.join("; ") });
                    }
                }
                None => println!("/crafts: no player {who}"),
            },
            _ => println!("usage: /crafts <name> [<craft> <points> [master]] | /crafts stations"),
        }
    }
}

pub struct CraftsPlugin {
    pub db: Option<std::path::PathBuf>,
}

impl Plugin for CraftsPlugin {
    fn build(&self, app: &mut App) {
        let loom_cat = self.db.as_ref().and_then(|p| rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()).map(|c| LoomCatalog::load(&c));
        info!(
            "crafts: mastery {}, Loom {}, binding on equip {}",
            if mastery_on() { "on (two of four)" } else { "off (OPENHL_CRAFT_MASTERY=0)" },
            if loom::enabled() { "open" } else { "closed (OPENHL_LOOM=0)" },
            if loom::binding() { "on (Epic, Legendary)" } else { "off (OPENHL_GEAR_BINDING=0)" }
        );
        if let Some(l) = loom_cat {
            app.insert_resource(l);
        }
        app.add_message::<CraftsJob>()
            // The Hospital Wing perk's daily claim (`school::house::nurse_perk`).
            .add_message::<crate::persist::ChestClaimed>()
            .init_resource::<LoomAssists>()
            .init_resource::<crate::school::house::Projects>()
            .add_systems(Update, (crate::school::house::tick_projects, receive, skill_requests, loom_requests, crate::school::house::donate_requests, equip_requests, console, send_syncs).chain())
            .add_systems(Update, crate::school::house::nurse_perk.after(crate::school::house::tick_projects));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::crafts::GearRef;

    #[test]
    fn two_masteries_and_the_third_is_refused() {
        let mut s = Skills::default();
        s.master_craft(Craft::Potioneering, 1).unwrap();
        s.master_craft(Craft::BeastHusbandry, 2).unwrap();
        let e = s.master_craft(Craft::Herbology, 3).unwrap_err();
        assert!(e.contains("Potioneering and Beast Husbandry"), "{e}");
        assert!(!s.mastered(Craft::Herbology));
        // Drop one: the skill falls to the non-master cap, and a new mastery is allowed.
        s.points[ix(Craft::Potioneering)] = 90;
        let row = s.drop_craft(Craft::Potioneering, 4).unwrap();
        assert_eq!((row.points, row.mastered), (50, false));
        s.master_craft(Craft::Herbology, 5).unwrap();
        assert!(s.master_craft(Craft::Herbology, 6).is_err(), "already mastered");
        // rc76 (A14): no Enchanting mastery while the Loom's Room is closed.
        if mastery_on() {
            assert_eq!(Skills::default().master_craft(Craft::Enchanting, 7).is_ok(), shared::ror::enabled());
        }
    }

    #[test]
    fn gains_follow_the_bands_and_caps() {
        let mut s = Skills::default();
        // Orange: every job gains until difficulty + 10.
        for _ in 0..30 {
            s.gain(Craft::Potioneering, 0, 0.9, 7);
        }
        assert_eq!(s.points(Craft::Potioneering), 10);
        // Yellow: only rolls under 0.5 gain; grey never.
        assert!(s.gain(Craft::Potioneering, 0, 0.9, 7).is_none());
        assert!(s.gain(Craft::Potioneering, 0, 0.1, 7).is_some());
        s.points[ix(Craft::Potioneering)] = 25;
        assert!(s.gain(Craft::Potioneering, 0, 0.0, 7).is_none(), "grey");
        // Caps: 15 × Year, and 50 unless mastered.
        s.points[ix(Craft::Herbology)] = 15;
        assert!(s.gain(Craft::Herbology, 90, 0.0, 1).is_none(), "Year 1 caps at 15");
        s.points[ix(Craft::Herbology)] = 50;
        assert!(s.gain(Craft::Herbology, 90, 0.0, 7).is_none(), "not mastered: 50");
        s.master_craft(Craft::Herbology, 1).unwrap();
        assert!(s.gain(Craft::Herbology, 90, 0.0, 7).is_some());
        // Unlocks need the master and the skill.
        assert!(!s.master(Craft::Herbology), "51 < 60");
        s.points[ix(Craft::Herbology)] = 60;
        assert!(s.master(Craft::Herbology));
        assert_eq!(Skills::from_rows(&[s.row(Craft::Herbology)]).row(Craft::Herbology), s.row(Craft::Herbology));
    }

    fn game_db() -> Option<std::path::PathBuf> {
        let home = shared::paths::openhl_home()?;
        std::fs::read_dir(home.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())
    }

    /// §10's proof: a Rare outfit to level 3 with HL's own costs (the owner's `GearStatUpgrade`), the
    /// piece bound and out of every stack; Epic level 3 needs a master; the levels reach the gear power.
    #[test]
    fn rare_outfit_to_level_three_with_hl_costs() {
        let Some(db) = game_db() else {
            println!("no HL data on this machine; skipped");
            return;
        };
        let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let lc = LoomCatalog::load(&conn);
        let gc = GearCatalog::load(&conn);
        let outfit = "Outfit_001_Rare";
        assert_eq!(gc.rarity_of(outfit), shared::inventory::Rarity::Rare);
        let mut inv = Inventory { money: 30, ..Default::default() };
        inv.add(outfit, 1);
        // HL: Rare offence 1 = 1 Jobberknoll; 2 = 2 Jobberknoll; 3 = 2 Jobberknoll + 1 Diricawl (× `loom.byproduct_mul`).
        // The Loom: 2 + 5 + 10 Moonstone and 10 g a level.
        let m = loom::BYPRODUCT_MUL.get();
        inv.add("Jobberknoll_Byproduct", 5 * m);
        inv.add("Diricawl_Byproduct", m);
        inv.add("Moonstone", 17);
        let who = loom::Worker::default();
        let stat = shared::crafts::GearStat::Offence;
        let w1 = loom::upgrade(&lc, &gc, &mut inv, &GearRef::Carried(outfit.into()), stat, who).unwrap();
        assert_eq!((inv.qty(outfit), inv.gear.len()), (0, 1), "the piece left its stack for a bound instance");
        assert!(inv.gear[0].bound);
        let r = GearRef::Inst(w1.iid);
        let w2 = loom::upgrade(&lc, &gc, &mut inv, &r, stat, who).unwrap();
        let w3 = loom::upgrade(&lc, &gc, &mut inv, &r, stat, who).unwrap();
        println!("rare outfit: {} | {} | {}", w1.text, w2.text, w3.text);
        assert_eq!(inv.gear[0].off, 3);
        assert_eq!((inv.money, inv.qty("Jobberknoll_Byproduct"), inv.qty("Diricawl_Byproduct"), inv.qty("Moonstone")), (0, 0, 0, 0), "exactly HL's costs + the Loom's fee");
        assert!(loom::upgrade(&lc, &gc, &mut inv, &r, stat, who).unwrap_err().contains("level 3"));
        // Wearing it: the levels reach the gear power.
        let mut gp = GearPower::default();
        let mut look = Appearance::default();
        assert!(crate::inventory::equip_instance(&gc, &mut inv, &mut gp, &mut look, w1.iid));
        assert_eq!(gp.offence_pct, 2.0 + 3.0, "rc167: the Rare piece's fixed roll + three Loom levels");
        // Epic level 3 needs an Enchanting master (or one assisting).
        let epic = gc.by_rarity_for_test(shared::inventory::Rarity::Epic).expect("an Epic piece");
        let mut e = Inventory { money: 500, ..Default::default() };
        e.add(&epic, 1);
        for (i, n) in [("Jobberknoll_Byproduct", 6 * m), ("Niffler_Byproduct", 2 * m), ("Toad_Byproduct", m), ("Moonstone", 17)] {
            e.add(i, n);
        }
        let w = loom::upgrade(&lc, &gc, &mut e, &GearRef::Carried(epic.clone()), stat, who).unwrap();
        let r = GearRef::Inst(w.iid);
        loom::upgrade(&lc, &gc, &mut e, &r, stat, who).unwrap();
        let err = loom::upgrade(&lc, &gc, &mut e, &r, stat, who).unwrap_err();
        assert!(err.contains("Enchanting master"), "{err}");
        loom::upgrade(&lc, &gc, &mut e, &r, stat, loom::Worker { master: false, assisted: true, ..Default::default() }).unwrap();
        assert_eq!(e.gear[0].off, 3);
    }

    #[test]
    fn bind_on_equip_and_unequip_keep_instances() {
        use shared::{appearance::GearSlot, inventory::Rarity};
        let gc = GearCatalog::for_test(&[("Outfit_1_Epic", GearSlot::Outfit, Rarity::Epic), ("Outfit_2_Rare", GearSlot::Outfit, Rarity::Rare)]);
        let mut inv = Inventory::default();
        inv.add("Outfit_1_Epic", 1);
        inv.add("Outfit_2_Rare", 1);
        let (mut gp, mut look) = (GearPower::default(), Appearance::default());
        // The same path `handle_equip` uses: an Epic piece binds.
        assert!(crate::inventory::equip_stack(&gc, &mut inv, &mut gp, &mut look, "Outfit_1_Epic"));
        assert_eq!((inv.qty("Outfit_1_Epic"), inv.gear.len(), inv.gear[0].worn, inv.gear[0].bound), (0, 1, true, true));
        // A Rare piece over it: the Epic stays a bound instance, carried; the Rare doesn't bind.
        assert!(crate::inventory::equip_stack(&gc, &mut inv, &mut gp, &mut look, "Outfit_2_Rare"));
        assert_eq!((inv.gear.len(), inv.gear[0].worn, inv.qty("Outfit_1_Epic"), inv.qty("Outfit_2_Rare")), (1, false, 0, 0));
        let iid = inv.gear[0].iid;
        assert!(crate::inventory::equip_instance(&gc, &mut inv, &mut gp, &mut look, iid));
        assert_eq!(inv.qty("Outfit_2_Rare"), 1, "the plain piece went back to its stack");
        // Snapshot totals count the instance once, wherever it is.
        let snap = crate::persist::inv_snapshot(&inv);
        assert_eq!(snap.totals().get("Outfit_1_Epic"), Some(&1));
    }

    #[test]
    fn crafts_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<crate::school::house::HouseLedger>().add_plugins(CraftsPlugin { db: None });
        app.update();
        // rc98: the operator console runs in the chain (no player, no stations: it just answers).
        push_command("/crafts stations".into());
        push_command("/crafts Nobody herbology 30".into());
        app.update();
        assert!(app.world().resource::<crate::school::house::Projects>().loaded, "no store: the term's projects start empty");
    }

    fn skilled(c: Craft, p: u16) -> Skills {
        let mut s = Skills::default();
        s.points[ix(c)] = p;
        s
    }

    /// rc98: what each tier says, the next tier skips the ones folded into a §5.1 master unlock, and a tier
    /// reached is announced once.
    #[test]
    fn tiers_and_their_words() {
        assert!(skilled(Craft::Herbology, 25).tier(Craft::Herbology, 25));
        assert!(!skilled(Craft::Herbology, 24).tier(Craft::Herbology, 25));
        // Beast Husbandry 50 (+1 by-product) and 100 (breeding) are the master's: the next after 30 is 75.
        assert_eq!(next_tier(Craft::BeastHusbandry, 30).map(|t| t.0), Some(75));
        assert_eq!(next_tier(Craft::BeastHusbandry, 80), None);
        // rc101: Potioneering 75 is Exceptional brewing.
        assert_eq!(next_tier(Craft::Potioneering, 50).map(|t| t.0), Some(75));
        assert_eq!(tier_reached(Craft::Potioneering, 75).as_deref(), Some(" Potioneering 75: 25 % of your brews come out Exceptional, lasting 25 % longer."));
        assert_eq!(next_tier(Craft::Enchanting, 0).map(|t| t.0), Some(50), "Enchanting 25's trait success has no failure roll to change");
        assert_eq!(tier_reached(Craft::Herbology, 25).as_deref(), Some(" Herbology 25: your pots grow 10 % faster and wild herbs drop their seeds more often."));
        assert_eq!(tier_reached(Craft::Herbology, 26), None);
        assert_eq!(tier_reached(Craft::BeastHusbandry, 50), None, "the master's unlock says itself");
    }

    /// rc98: the guide tells a Year 1 what 25 brings, and why they can't reach it yet; past 50 it names the
    /// mastery; once reachable, how to train.
    #[test]
    fn the_guide_names_the_next_tier() {
        let (t, why) = guide_line(&skilled(Craft::Herbology, 12), 1).unwrap();
        assert_eq!(t, "Herbology 12: at 25, your pots grow 10 % faster and wild herbs drop their seeds more often");
        assert_eq!(why, "Year 1 stops at 15; Year 2 lets it reach 25");
        let (t, why) = guide_line(&skilled(Craft::Potioneering, 30), 4).unwrap();
        assert!(t.starts_with("Potioneering 30: at 50, a brew gives a bottle more 15 % of the time"), "{t}");
        assert!(why.starts_with("Brew at a potion station"), "{why}");
        if mastery_on() {
            let (t, why) = guide_line(&skilled(Craft::Herbology, 50), 7).unwrap();
            assert!(t.contains("at 75, a fourth pot"), "{t}");
            assert_eq!(why, "Past 50 it needs a mastery (/craft master herbology)");
        }
        assert_eq!(guide_line(&Skills::default(), 1), None, "nothing trained: no line");
        // The craft trained most with a tier left: Enchanting 60 has none, so Herbology 20 speaks.
        let mut s = skilled(Craft::Enchanting, 60);
        s.points[ix(Craft::Herbology)] = 20;
        assert!(guide_line(&s, 7).unwrap().0.starts_with("Herbology 20"));
    }

    /// rc98: Beast Husbandry 25 bags faster; 75 conjures one pen expansion past the cap (still paid for);
    /// Herbology's wild seed bonus; Enchanting 50's re-weave fee.
    #[test]
    fn capture_pens_seeds_and_reweave() {
        assert_eq!(capture_secs(None, 10.0), 10.0);
        assert_eq!(capture_secs(Some(&skilled(Craft::BeastHusbandry, 24)), 10.0), 10.0);
        assert!((capture_secs(Some(&skilled(Craft::BeastHusbandry, 25)), 10.0) - 8.5).abs() < 1e-5);
        // Pens: buy expansions until refused, then a 75 keeper may buy one more.
        let rules = crate::plots::HusbandryRules::default();
        let biome = crate::vivarium::BIOMES.get().0.biomes[0].clone();
        let mut c = Crafting::default();
        let mut inv = Inventory { money: 100_000, ..Default::default() };
        inv.add("Moonstone", 10_000);
        let mut bought = 0;
        while crate::vivarium::expand_pen(&mut c, &mut inv, &biome, &rules).is_ok() {
            bought += 1;
        }
        let max = crate::vivarium::PENS.get().0.max_expansions;
        assert_eq!(bought, max);
        let gold = inv.money;
        c.skills = skilled(Craft::BeastHusbandry, 75);
        let d = crate::vivarium::expand_pen(&mut c, &mut inv, &biome, &rules).unwrap();
        assert!(inv.money < gold, "the extra expansion is paid for (a sink, no faucet)");
        assert_eq!(crate::vivarium::pens_with(&c.viv, &biome, 1), crate::vivarium::pens(&c.viv, &biome) + crate::vivarium::PENS.get().0.per_expansion, "{}", d.text);
        assert!(crate::vivarium::expand_pen(&mut c, &mut inv, &biome, &rules).is_err(), "only one past the cap");
        // Wild seeds: 10 % base, +5 % per 25 Herbology (economy.md §3).
        assert_eq!(seed_bonus(&skilled(Craft::Herbology, 24)), 0.0);
        assert!((seed_bonus(&skilled(Craft::Herbology, 75)) - 0.15).abs() < 1e-6);
        assert_eq!(crate::economy::loom::reweave_gold(30), 23);
        assert_eq!(crate::economy::loom::reweave_gold(0), 0);
    }

    #[test]
    fn difficulties() {
        assert!(potion_difficulty("AutoDamagePotion") > potion_difficulty("Maxima"));
        assert!(plant_difficulty("Mandrake_Byproduct") > plant_difficulty("Dittany_Byproduct"));
        assert!(beast_difficulty("Phoenix_Byproduct") > beast_difficulty("Mooncalf_Byproduct"));
    }
}
