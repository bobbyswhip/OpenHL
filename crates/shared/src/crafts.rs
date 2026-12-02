//! Economy Stage F (docs/design/economy.md §5.1, §5.3, §8): craft skills and mastery, the
//! Enchanted Loom (gear upgrades and traits) and house projects. Wire types and the rules both
//! sides share; the server decides everything.
//!
//! - **Craft skills** (progression.md §7.1): Potioneering, Herbology, Beast Husbandry, Enchanting,
//!   0-100 each, capped at 15 × Year. A character masters **two**; the other two stop at 50.
//! - **The Loom** upgrades Rare, Epic and Legendary gear (HL's `GearStatUpgrade`: offence and
//!   defence, levels 1-3) and weaves in traits (HL's `GearTraitRecipeDefinition`). Upgraded gear is
//!   bound to its owner ([`crate::inventory::GearInst`]).
//! - **House projects**: each term every house gets the same HL-flavoured project and fills it with
//!   materials (never galleons); donations pay house points within the weekly caps.

use serde::{Deserialize, Serialize};

use crate::appearance::House;
use crate::inventory::Rarity;

/// The four crafts (progression.md §7.1).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Craft {
    Potioneering,
    Herbology,
    BeastHusbandry,
    Enchanting,
}

impl Craft {
    pub const ALL: [Craft; 4] = [Craft::Potioneering, Craft::Herbology, Craft::BeastHusbandry, Craft::Enchanting];

    /// The store key.
    pub fn key(self) -> &'static str {
        match self {
            Craft::Potioneering => "potioneering",
            Craft::Herbology => "herbology",
            Craft::BeastHusbandry => "husbandry",
            Craft::Enchanting => "enchanting",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Craft::Potioneering => "Potioneering",
            Craft::Herbology => "Herbology",
            Craft::BeastHusbandry => "Beast Husbandry",
            Craft::Enchanting => "Enchanting",
        }
    }

    /// A store key or a typed name (`potions`, `herbology`, `beasts`, `enchanting`...).
    pub fn parse(s: &str) -> Option<Craft> {
        let s = s.to_ascii_lowercase();
        Some(match s.as_str() {
            "potioneering" | "potions" | "potion" | "brewing" => Craft::Potioneering,
            "herbology" | "herbs" | "plants" => Craft::Herbology,
            "husbandry" | "beasthusbandry" | "beast" | "beasts" => Craft::BeastHusbandry,
            "enchanting" | "loom" | "enchant" => Craft::Enchanting,
            _ => return None,
        })
    }

    /// The house whose students get the +5 % yield in this craft (economy.md §5.1, §11.1 #5).
    pub fn house(self) -> House {
        match self {
            Craft::Potioneering => House::Slytherin,
            Craft::Herbology => House::Hufflepuff,
            Craft::BeastHusbandry => House::Gryffindor,
            Craft::Enchanting => House::Ravenclaw,
        }
    }
}

/// HL `GearStatUpgrade.StatType`: 0 offence, 1 defence.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GearStat {
    Offence,
    Defence,
}

impl GearStat {
    pub fn from_hl(t: i64) -> Option<GearStat> {
        match t {
            0 => Some(GearStat::Offence),
            1 => Some(GearStat::Defence),
            _ => None,
        }
    }
}

/// Which piece of gear a Loom request works on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub enum GearRef {
    /// One piece of a carried stack (`GearID`).
    Carried(String),
    /// A gear instance ([`crate::inventory::GearInst::iid`]).
    Inst(u64),
    /// Whatever is worn in this slot (`GearSlot::ALL` index).
    Worn(u8),
}

impl GearRef {
    /// `#<iid>`, `@<slot>` (`@Outfit`, `@5`) or a `GearID`.
    pub fn parse(s: &str) -> Option<GearRef> {
        if let Some(n) = s.strip_prefix('#') {
            return n.parse().ok().map(GearRef::Inst);
        }
        if let Some(slot) = s.strip_prefix('@') {
            if let Ok(i) = slot.parse::<u8>() {
                return (i < 6).then_some(GearRef::Worn(i));
            }
            return crate::appearance::GearSlot::ALL.iter().position(|g| g.key().eq_ignore_ascii_case(slot)).map(|i| GearRef::Worn(i as u8));
        }
        (!s.is_empty()).then(|| GearRef::Carried(s.to_owned()))
    }
}

/// Client → server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum CraftsRequest {
    /// Send my [`CraftsSync`] (skills, house project).
    Sync,
    /// Open the Loom screen (the reply lists the pieces it can work and their next costs).
    OpenLoom,
    /// One more Loom level on one stat.
    Upgrade { gear: GearRef, stat: GearStat },
    /// Weave a trait in, consuming its `Recipe_GearTrait_*` and by-product.
    Trait { gear: GearRef, recipe: String },
    /// An Enchanting master offers to work the named student's next master-only Loom job.
    Assist { name: String },
    /// Master a craft (at most two).
    Master(Craft),
    /// Give a mastery up (the skill falls to the non-master cap).
    Drop(Craft),
    /// Donate materials to my house's project.
    Donate { item: String, qty: u32 },
}

/// One craft skill as its owner sees it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SkillInfo {
    pub craft: Craft,
    pub points: u16,
    /// The current cap (15 × Year, and 50 unless mastered).
    pub cap: u16,
    pub mastered: bool,
    /// Mastered and skilled enough for the master unlocks (economy.md §5.1).
    pub unlocked: bool,
}

/// What one more Loom step costs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct LoomCost {
    /// HL's by-products plus Moonstone: (item, qty needed, qty carried).
    pub items: Vec<(String, u32, u32)>,
    pub gold: u32,
    /// Needs an Enchanting master (this player, or one assisting).
    pub needs_master: bool,
}

/// A piece the Loom can work.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct LoomPiece {
    pub gear: GearRef,
    /// `GearID`.
    pub id: String,
    pub rarity: Rarity,
    pub off: u8,
    pub def: u8,
    pub trait_id: Option<String>,
    pub bound: bool,
    /// `None`: that stat is at level 3.
    pub next_off: Option<LoomCost>,
    pub next_def: Option<LoomCost>,
}

/// A trait recipe the player carries, and what weaving it costs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct LoomTrait {
    pub recipe: String,
    /// HL `GearAbility`.
    pub ability: String,
    pub cost: LoomCost,
}

/// My house's project this term.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ProjectInfo {
    pub term: i64,
    pub house: House,
    pub id: String,
    pub title: String,
    /// (item, needed, donated so far).
    pub needs: Vec<(String, u32, u32)>,
    pub done: bool,
    /// Units I donated this term.
    pub mine: u32,
    /// House points my donations paid this week, and the weekly ceiling for them.
    pub hp_week: u32,
    pub hp_week_cap: u32,
}

/// What a finished house project gives its house until the term ends, by the project's id (the
/// server sets the numbers). The Loom's project gives nothing while the Loom is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectPerk {
    /// The Greenhouses: the house's pots grow faster.
    Grow,
    /// The Hospital Wing: a free Wiggenweld a day in the Hospital Wing, drunk on the spot.
    Nurse,
    /// The Potions Classroom: the house's brews finish sooner.
    Brew,
}

impl ProjectPerk {
    pub fn of(project: &str) -> Option<ProjectPerk> {
        match project {
            "greenhouses" => Some(ProjectPerk::Grow),
            "hospital" => Some(ProjectPerk::Nurse),
            "potions" => Some(ProjectPerk::Brew),
            _ => None,
        }
    }

    /// The project screen's line once the project is finished.
    pub fn line(self) -> &'static str {
        match self {
            ProjectPerk::Grow => "pots grow faster this term",
            ProjectPerk::Nurse => "a free Wiggenweld daily in the Hospital Wing",
            ProjectPerk::Brew => "potions brew faster this term",
        }
    }
}

/// Server → owner: after a request, a change, or the Loom being opened.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CraftsSync {
    pub skills: Vec<SkillInfo>,
    /// The Loom screen's contents (`Some` when it was opened or is open).
    pub loom: Option<Vec<LoomPiece>>,
    pub traits: Vec<LoomTrait>,
    pub project: Option<ProjectInfo>,
    /// The outcome of the last request (`ok` false = refused, `text` says why).
    pub ok: bool,
    pub text: String,
}

/// A chat line or bot step: `/loom [up <gear> off|def | trait <gear> <recipe> | assist <name>]`,
/// `/craft [master|drop <craft>]`, `/project [donate <item> [qty]]`.
pub fn parse_command(line: &str) -> Option<CraftsRequest> {
    let line = line.trim().strip_prefix('/')?;
    let w: Vec<&str> = line.split_whitespace().collect();
    let head = w.first()?.to_ascii_lowercase();
    let sub = w.get(1).map(|s| s.to_ascii_lowercase());
    match head.as_str() {
        "loom" => Some(match sub.as_deref() {
            None | Some("open") => CraftsRequest::OpenLoom,
            Some("up" | "upgrade") => {
                let gear = GearRef::parse(w.get(2)?)?;
                let stat = match w.get(3).map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("off" | "offence" | "offense" | "o") => GearStat::Offence,
                    Some("def" | "defence" | "defense" | "d") => GearStat::Defence,
                    _ => return None,
                };
                CraftsRequest::Upgrade { gear, stat }
            }
            Some("trait") => CraftsRequest::Trait { gear: GearRef::parse(w.get(2)?)?, recipe: (*w.get(3)?).to_owned() },
            Some("assist") => CraftsRequest::Assist { name: w.get(2..)?.join(" ") }.filter_named()?,
            Some(_) => return None,
        }),
        "craft" | "crafts" => Some(match sub.as_deref() {
            None => CraftsRequest::Sync,
            Some("master") => CraftsRequest::Master(Craft::parse(w.get(2)?)?),
            Some("drop") => CraftsRequest::Drop(Craft::parse(w.get(2)?)?),
            Some(_) => return None,
        }),
        "project" => Some(match sub.as_deref() {
            None => CraftsRequest::Sync,
            Some("donate") => CraftsRequest::Donate { item: (*w.get(2)?).to_owned(), qty: w.get(3).and_then(|n| n.parse().ok()).unwrap_or(1).max(1) },
            Some(_) => return None,
        }),
        _ => None,
    }
}

impl CraftsRequest {
    fn filter_named(self) -> Option<CraftsRequest> {
        match &self {
            CraftsRequest::Assist { name } if name.trim().is_empty() => None,
            _ => Some(self),
        }
    }
}

/// Registers this module's messages (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut bevy::prelude::App) {
    use lightyear::prelude::*;
    app.register_message::<CraftsRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<CraftsSync>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<crate::inventory::EquipGear>().add_direction(NetworkDirection::ClientToServer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse_command("/loom"), Some(CraftsRequest::OpenLoom));
        assert_eq!(parse_command("/loom up Outfit_118_Rare off"), Some(CraftsRequest::Upgrade { gear: GearRef::Carried("Outfit_118_Rare".into()), stat: GearStat::Offence }));
        assert_eq!(parse_command("/loom up #42 def"), Some(CraftsRequest::Upgrade { gear: GearRef::Inst(42), stat: GearStat::Defence }));
        assert_eq!(parse_command("/loom up @Outfit d"), Some(CraftsRequest::Upgrade { gear: GearRef::Worn(5), stat: GearStat::Defence }));
        assert_eq!(parse_command("/loom up #42 sideways"), None);
        assert_eq!(parse_command("/loom trait #7 Recipe_GearTrait_Armor_Troll_1"), Some(CraftsRequest::Trait { gear: GearRef::Inst(7), recipe: "Recipe_GearTrait_Armor_Troll_1".into() }));
        assert_eq!(parse_command("/loom assist Ada Lovelace"), Some(CraftsRequest::Assist { name: "Ada Lovelace".into() }));
        assert_eq!(parse_command("/loom assist"), None);
        assert_eq!(parse_command("/craft master potions"), Some(CraftsRequest::Master(Craft::Potioneering)));
        assert_eq!(parse_command("/craft drop beasts"), Some(CraftsRequest::Drop(Craft::BeastHusbandry)));
        assert_eq!(parse_command("/craft"), Some(CraftsRequest::Sync));
        assert_eq!(parse_command("/project donate Dittany_Byproduct 12"), Some(CraftsRequest::Donate { item: "Dittany_Byproduct".into(), qty: 12 }));
        assert_eq!(parse_command("/project donate Moonstone"), Some(CraftsRequest::Donate { item: "Moonstone".into(), qty: 1 }));
        assert_eq!(parse_command("/trade Ada"), None);
    }

    #[test]
    fn house_crafts_are_one_each() {
        let mut houses: Vec<House> = Craft::ALL.iter().map(|c| c.house()).collect();
        houses.sort_by_key(|h| *h as u8);
        houses.dedup();
        assert_eq!(houses.len(), 4);
        for c in Craft::ALL {
            assert_eq!(Craft::parse(c.key()), Some(c));
        }
    }
}
