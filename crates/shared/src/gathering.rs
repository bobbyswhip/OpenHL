//! Potions, gathering & magical beasts (docs/design/potions-gathering.md): the wire types and
//! the small rule tables both sides need. HL's own ids everywhere (`ItemDefinition.ItemID`,
//! `PotionDefinition.PotionID`, `PlantDefinition.PlantID`, `CreatureDefinition.CreatureID`);
//! the numbers that HL keeps in its DB (brew / growth times, yields, recipes, capture times,
//! by-product timers, potion durations) are read from the player's game DB by the server, not
//! copied here.
//!
//! - **Harvest nodes** ([`HarvestNode`], replicated): HL's forageable spots and wild herbs.
//!   Economy Stage B (docs/design/economy.md §2.1): a node in the Wilds or Contested ground is
//!   **shared and finite** — [`HarvestNode::stock`] picks are left for everyone, regrowing one at
//!   a time; at 0 it is gone for everyone. Inside the allowance ring (castle, Hogsmeade, the
//!   valley) respawn stays **per player**: a node someone else picked is still there for you, and
//!   [`CraftSync::cooldowns`] tells each owner which nodes are regrowing for them.
//! - **Stations** ([`CraftStation`], replicated once): brewing stations and potting tables. A
//!   brew or a pot is a per-player timed job ([`CraftJob`]) on that station, persisted by the
//!   server (M8), so it survives logout and restarts.
//! - **Beasts** ([`Beast`] next to the M4b `Creature`, replicated): wild beasts at HL's dens;
//!   HL's Nab-Sack capture ([`GatherAction::Capture`], [`BeingCaptured`]) moves one into the
//!   player's persisted collection ([`OwnedBeast`]), which produces HL's by-products.
//! - **Potion effects** ([`PotionEffects`], replicated on players): the timers the server
//!   applies (Focus, Thunderbrew, Felix) plus a drink counter clients use to play the drink
//!   animation / effects for anyone in view.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::inventory::ItemStack;

/// Reach for harvesting a node / working a station (m), like `collectibles::REACH`.
pub const REACH_M: f32 = 3.2;

/// Default per-player respawn of an Overland forageable (s). HL respawns its forageables when
/// their area streams back in; an MMO world never unloads, so this stands in (`--harvest-respawn`).
pub const FORAGE_RESPAWN_S: f32 = 600.0;

// ---------------------------------------------------------------------------
// What a harvest point gives
// ---------------------------------------------------------------------------

/// The item (and count) a harvest node of HL class `class` gives. Wild herbs (`BP_Plant_*`)
/// are resolved by the server through `PlantDefinition` (their product and regrowth time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForageDef {
    pub item: &'static str,
    pub qty: u32,
}

/// HL's forageable classes → `ItemDefinition.ItemID` (the population foliage types and their
/// placed-actor twins in caves and dungeons). Moonstone deposits: HL's `OVER_Moonstone_{Large,
/// Medium,Small}` loot categories give 3 / 2 / 1 (`LootContainerContents.ItemRollCount`).
pub fn forage_for_class(class: &str) -> Option<ForageDef> {
    let core = class.strip_prefix("BP_").unwrap_or(class).strip_suffix("_C").unwrap_or(class);
    let core = core.strip_suffix("_Population").unwrap_or(core);
    Some(match core {
        "LeechJuice" | "LeechForagable" => ForageDef { item: "LeechJuice", qty: 1 },
        "LacewingFlies" | "LacewingFly" => ForageDef { item: "LacewingFlies", qty: 1 },
        "Horklump" => ForageDef { item: "HorklumpJuice", qty: 1 },
        "AshwinderEgg" => ForageDef { item: "AshwinderEggs", qty: 1 },
        "LeapingToadstools" | "Forageable_Leaping_Toadstool_Mound" => ForageDef { item: "LeapingToadstool_Byproduct", qty: 1 },
        "StoneResourceA" => ForageDef { item: "Moonstone", qty: 3 },
        "StoneResourceB" => ForageDef { item: "Moonstone", qty: 2 },
        "StoneResourceC" => ForageDef { item: "Moonstone", qty: 1 },
        "WoodResourceA" | "WoodResourceB" | "WoodResourceC" => ForageDef { item: "Timber", qty: 1 },
        "Mandrake" => ForageDef { item: "Mandrake_Byproduct", qty: 1 },
        _ => return None,
    })
}

/// `BP_Plant_Dittany_C` → `Dittany` (a `PlantDefinition.PlantID`, or its stem: the DB names
/// the cabbage `ChompingCabbage_Plant`).
pub fn wild_plant_of(class: &str) -> Option<&str> {
    class.strip_prefix("BP_Plant_")?.strip_suffix("_C").filter(|s| !s.contains("NonForagable"))
}

// ---------------------------------------------------------------------------
// Replicated world state
// ---------------------------------------------------------------------------

/// A harvestable spot (replicated to the players near it; only [`Self::stock`] ever changes).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HarvestNode {
    /// Stable id (hash of HL's `<level>:<export>[#<instance>]`).
    pub id: u64,
    /// What it gives (`ItemDefinition.ItemID`).
    pub item: String,
    pub qty: u32,
    /// HL class (`BP_LeechJuice_Population_C`...).
    pub class: String,
    /// World position (Bevy space).
    pub pos: Vec3,
    /// Where the meshes that draw it sit (the client hides those while it regrows for you).
    pub parts: Vec<Vec3>,
    /// Economy Stage B (protocol 0034): picks left for everyone. 0 = picked clean (hidden for
    /// everyone until a unit grows back). Per-player nodes (the allowance ring, or
    /// `OPENHL_SHARED_NODES=0`) never reach 0: their regrowth is in [`CraftSync::cooldowns`].
    pub stock: u8,
}

impl HarvestNode {
    /// Picked clean for everyone (a shared node at stock 0).
    pub fn depleted(&self) -> bool {
        self.stock == 0
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StationKind {
    /// A potion station (HL `BP_StationClassPotion_C`, the Room of Requirement's conjured ones).
    Brewing,
    /// A potting table (HL greenhouse `SM_PottingTable`; pot size `Large`, fits every plant).
    Potting,
}

/// A brewing station or potting table (replicated once).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CraftStation {
    pub id: u64,
    pub kind: StationKind,
    pub pos: Vec3,
    pub yaw: f32,
}

/// A wild magical beast (next to the M4b `Creature`, which carries the art key).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Beast {
    /// Stable per-spawn id ([`GatherAction::Capture`] names it).
    pub id: u64,
    /// `CreatureDefinition.CreatureID` (`Mooncalf`, `Puffskein`...).
    pub species: String,
}

/// A Nab-Sack capture in progress (on the beast; removed when it ends either way).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct BeingCaptured {
    /// The capturing player's `PlayerId`.
    pub by: u64,
    pub start_tick: u32,
    pub end_tick: u32,
}

/// A player's potion timers (server ticks) and drink counter (replicated with the player).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PotionEffects {
    /// Focus Potion (`AMFillPotion`): spell cooldowns shortened until this tick.
    pub focus_until: u32,
    /// Thunderbrew (`AutoDamagePotion`): a storm around the drinker strikes enemies until this tick.
    pub thunder_until: u32,
    /// Felix Felicis: lucky until this tick.
    pub felix_until: u32,
    /// Bumped on every drink / throw (clients play the drink animation + HL's effect).
    pub use_seq: u8,
    /// What was last drunk / thrown (`ItemDefinition.ItemID`).
    pub last_item: String,
}

/// A thrown combat plant at work (Chinese Chomping Cabbage, Venomous Tentacula), replicated once.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PlantTurret {
    /// `ItemDefinition.ItemID` of the plant.
    pub item: String,
    /// Thrower's `PlayerId`.
    pub owner: u64,
    pub pos: Vec3,
    pub until_tick: u32,
    pub radius: f32,
}

// ---------------------------------------------------------------------------
// Messages (all on `ReliableChannel`)
// ---------------------------------------------------------------------------

/// What a player asks for.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum GatherAction {
    /// Pick a harvest node in reach.
    Harvest { node: u64 },
    /// Start brewing `potion` (`PotionDefinition.PotionID`) at a station in reach.
    Brew { station: u64, potion: String },
    /// Take a finished brew from a station in reach.
    Collect { station: u64 },
    /// Plant `seed` (`ItemDefinition` `Recipe_Plant`, e.g. `Mandrake_Seed`) at a potting table in reach.
    Plant { station: u64, seed: String },
    /// Harvest a grown plant from a potting table in reach.
    HarvestPlant { station: u64 },
    /// Start a Nab-Sack capture of a wild beast ([`Beast::id`]).
    Capture { beast: u64 },
    /// Collect the by-products your captured beasts have produced.
    CollectByproducts,
    /// Resend [`CraftSync`].
    Sync,
    // -- economy Stage C (protocol 0035; docs/design/economy.md §3-§4) --
    /// Spread HL's `Fertiliser` on the soonest growing pot at a potting table (or [`ROR_PLOT_STATION`]):
    /// halves what is left of its cycle.
    Fertilise { station: u64 },
    /// Pay a week's rent on your Room of Requirement plot (`tier` 1: 6 pots, 2: 12 pots).
    PayRent { tier: u8 },
    /// Conjure one of HL's Room of Requirement generators (`Sanc_DungComposter`, ...) for Moonstone.
    Conjure { generator: String },
    /// Load a conjured generator with its input (`input`: the potion for the Hopping Pot).
    RunGenerator { generator: String, input: String },
    /// Take a generator's finished output.
    CollectGenerator { generator: String },
    /// Feed a beast ([`OwnedBeast::id`]; 0 = every hungry one) with `CreatureFeed` or Mallowsweet.
    Feed { beast: i64 },
    /// Brush a beast (0 = every one) with HL's `CreaturePettingBrush`.
    Brush { beast: i64 },
    /// Pair two adults of `species` in their biome: one offspring after HL's nurture time.
    Breed { species: String },
    /// Buy the Beast-keeping licence (needed above a few beasts).
    BuyLicence,
    /// Conjure four more pens in an HL Vivarium biome (`Forest_Biome`, ...).
    ExpandPen { biome: String },
    /// Sell beast by-products to the poacher fence (illegal: a Ministry patrol may catch you).
    FenceSell { item: String, qty: u32 },
}

/// Economy Stage C: the station id of your Room of Requirement plot (a virtual potting table worked
/// anywhere inside the Room).
pub const ROR_PLOT_STATION: u64 = 0x524f_525f_504c_4f54; // "ROR_PLOT"

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GatherRequest(pub GatherAction);

/// Server → the asking player: an action's outcome.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct GatherResult {
    pub ok: bool,
    /// `harvest`, `brew`, `collect`, `plant`, `harvestplant`, `capture`, `byproducts`.
    pub action: String,
    /// Short human text (the refusal reason or what happened).
    pub text: String,
    pub gained: Vec<ItemStack>,
    pub lost: Vec<ItemStack>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Brew,
    Grow,
    /// Economy Stage C: a Room of Requirement generator at work ([`CraftJob::item`] is its output).
    Generate,
    /// Economy Stage C: a pair of beasts nurturing an offspring ([`CraftJob::item`]: `<Species>Offspring`).
    Breed,
}

/// One of a player's timed jobs (wall-clock seconds: they run while you are offline).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CraftJob {
    pub station: u64,
    pub kind: JobKind,
    /// Potion / plant product it makes.
    pub item: String,
    pub qty: u32,
    pub started: i64,
    pub ready_at: i64,
    /// Economy Stage C: harvests this pot still gives after the one growing now (-1: no limit).
    pub left: i32,
    /// Economy Stage C: Fertiliser was spread on this cycle.
    pub fertilised: bool,
    /// Economy Stage C: the pot index (pots), or the generator id (`Sanc_DungComposter`) / species.
    pub slot: String,
}

/// One brewable potion (HL `PotionDefinition`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RecipeInfo {
    pub potion: String,
    pub ingredients: Vec<ItemStack>,
    pub brew_s: u32,
    pub yield_qty: u32,
}

/// One plant a seed grows (HL `PlantDefinition`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PlantInfo {
    /// The seed item (`Mandrake_Seed`).
    pub seed: String,
    pub product: String,
    pub grow_s: u32,
    pub yield_qty: u32,
    /// Pot size it needs: 0 small (any pot), 1 medium, 2 large.
    pub size: u8,
}

/// A captured beast in the player's collection.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OwnedBeast {
    pub id: i64,
    pub species: String,
    pub variant: u8,
    pub captured_at: i64,
    /// When its next by-product batch is ready (HL `ByproductProductionTimeSec`).
    pub byproduct_at: i64,
    /// Economy Stage C: fed for the cycle ending at this time (production needs it ≥ `byproduct_at`).
    pub fed_until: i64,
    /// Economy Stage C: brushed recently enough until this time.
    pub brushed_until: i64,
    /// Economy Stage C: the HL Vivarium biome it lives in (`Forest_Biome`, ...).
    pub biome: String,
}

/// Economy Stage C: your Room of Requirement plot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PlotInfo {
    /// 0 none, 1 (6 pots), 2 (12 pots).
    pub tier: u8,
    /// Rent paid up to this Unix time (an unpaid plot stops growing).
    pub paid_until: i64,
    /// Pots of the current tier, by size (small, medium, large).
    pub pots: [u8; 3],
    /// A week's rent per tier: (tier, Moonstone, galleons).
    pub rent: Vec<(u8, u32, u32)>,
    /// Harvests a seed gives, by plant product (`Dittany_Byproduct` → 3).
    pub harvests: Vec<(String, u32)>,
}

/// Economy Stage C: one of HL's Room of Requirement generators.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct GeneratorInfo {
    /// HL id (`Sanc_DungComposter`, `Sanc_ChoppingStation`, `Sanc_MaterialRefiner`, `Sanc_HoppingPot`).
    pub id: String,
    pub conjured: bool,
    /// Moonstone to conjure it.
    pub conjure_moonstone: u32,
    /// What one run takes (`dung` = a Vivarium collection's dung).
    pub input: Vec<ItemStack>,
    pub run_s: u32,
    pub min_year: u32,
}

/// Economy Stage C: your Vivarium (pens per HL biome, licence, dung heap).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct VivariumInfo {
    /// Production needs feed and brushing (`OPENHL_VIVARIUM_NEEDS=0`: off).
    pub needs: bool,
    pub licence: bool,
    /// Dung from collections, waiting for the Composter.
    pub dung: u32,
    /// (biome, pens, beasts in it).
    pub pens: Vec<(String, u32, u32)>,
    /// Beasts you may keep without the licence.
    pub licence_above: u32,
}

/// Server → owner: everything timed the player owns (on join and on every change).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CraftSync {
    /// The server's Unix time when sent (clients show countdowns against it).
    pub server_unix: i64,
    pub jobs: Vec<CraftJob>,
    /// Potions this player can brew, with HL's ingredients and brew time.
    pub recipes: Vec<RecipeInfo>,
    /// Every plant a seed can grow (HL's `PlantDefinition`), for the potting screen.
    pub plants: Vec<PlantInfo>,
    /// Nodes regrowing for this player: (node id, ready Unix time).
    pub cooldowns: Vec<(u64, i64)>,
    pub beasts: Vec<OwnedBeast>,
    /// Economy Stage C (protocol 0035).
    pub plot: PlotInfo,
    pub generators: Vec<GeneratorInfo>,
    pub vivarium: VivariumInfo,
}

/// Registers this module's messages and components (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut App) {
    use lightyear::prelude::*;
    app.register_message::<GatherRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<GatherResult>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<CraftSync>().add_direction(NetworkDirection::ServerToClient);
    // Replicated (not once): a shared node's `stock` changes as it is picked and grows back.
    app.component::<HarvestNode>().replicate();
    app.component::<CraftStation>().replicate_once();
    app.component::<Beast>().replicate_once();
    app.component::<BeingCaptured>().replicate();
    app.component::<PotionEffects>().replicate();
    app.component::<PlantTurret>().replicate_once();
}

/// Stable 64-bit id of an HL key (FNV-1a).
pub fn stable_id(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forage_classes() {
        assert_eq!(forage_for_class("BP_LeechJuice_Population_C").map(|f| f.item), Some("LeechJuice"));
        assert_eq!(forage_for_class("BP_LeechForagable_C").map(|f| f.item), Some("LeechJuice"));
        assert_eq!(forage_for_class("BP_Horklump_C").map(|f| f.item), Some("HorklumpJuice"));
        assert_eq!(forage_for_class("BP_StoneResourceA_Population_C"), Some(ForageDef { item: "Moonstone", qty: 3 }));
        assert_eq!(forage_for_class("BP_ForbiddenForest_Population_C"), None);
        assert_eq!(wild_plant_of("BP_Plant_Dittany_C"), Some("Dittany"));
        assert_eq!(wild_plant_of("BP_Plant_HonkingDaffodils_NonForagable_C"), None);
        assert_ne!(stable_id("a"), stable_id("b"));
    }
}
