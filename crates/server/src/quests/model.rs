//! The quest engine's pure core (docs/design/rp-loop.md §3): definitions, the game events that
//! drive them, one character's [`Book`] and the rules that move it. No Bevy, no store: the
//! module's systems feed events in and turn [`Outcome`]s into rewards, notices and store rows,
//! so everything here is unit-tested directly.
//!
//! - **Definitions** ([`QuestDef`]): objectives ([`ObjDef`] = a [`Matcher`] + a count),
//!   prerequisites, a minimum Year, rewards, and a repeat rule (once / daily / weekly). A
//!   repeatable's *instance* is `<id>@<period>` (`d<utc day>` / `w<utc week>`).
//! - **Challenges** ([`ChallengeDef`]): HL's tiered challenges as counters with HL's thresholds.
//! - **Collections** ([`CollectionDef`]): counters against a known total, milestones at 25 / 50 /
//!   75 / 100 %.
//! - **Events** ([`Ev`]): what the server observed (a kill, a page found, a class attended, ...).
//!
//! The two-track rule (docs/design/progression.md §2.4) is structural: [`Reward`] has no combat
//! XP and no Knowledge points. The only Knowledge hook is a study note, which pays out at the
//! player's next lesson of that subject (classes stay the source of Knowledge).

use std::collections::{BTreeMap, BTreeSet};

use shared::quests::{QuestKind, QuestState, Txt};

/// Where an event happened (from the world cell / the player's world).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Area {
    Hogwarts,
    Hogsmeade,
    Overland,
    Dungeon,
}

impl Area {
    #[allow(dead_code)] // plugin-facing (QuestService)
    pub fn label(self) -> &'static str {
        match self {
            Area::Hogwarts => "Hogwarts",
            Area::Hogsmeade => "Hogsmeade",
            Area::Overland => "the Highlands",
            Area::Dungeon => "a dungeon",
        }
    }
    /// From a world cell key (`hw_*` castle and grounds, `hm_*` the village, `ol_*` Overland).
    pub fn of_region(key: Option<&str>, in_dungeon: bool) -> Area {
        if in_dungeon {
            return Area::Dungeon;
        }
        match key {
            Some(k) if k.starts_with("hw_") => Area::Hogwarts,
            // rc80 (new-player walk w1): the castle's interiors are `hwi_*` regions; a Field Guide page in the Great
            // Hall counted as the Highlands, so "pages in the castle" never moved. `OPENHL_CASTLE_INTERIOR_AREA=0`: rc79.
            Some(k) if k.starts_with("hwi_") && shared::social::env_on("OPENHL_CASTLE_INTERIOR_AREA") => Area::Hogwarts,
            Some(k) if k.starts_with("hm_") => Area::Hogsmeade,
            _ => Area::Overland,
        }
    }
}

/// What a spell hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Enemy,
    Player,
    /// A world object (plugin-facing; no core objective uses it yet).
    #[allow(dead_code)]
    World,
}

/// A game event the server observed for one player.
#[derive(Clone, Debug, PartialEq)]
pub enum Ev {
    /// Entered an HL location volume (`Locations.LocationID`).
    Place(String),
    /// Entered a world cell (region key).
    Region { key: String, area: Area },
    /// A collectible (`field_guide_page`, `demiguise_statue`, `astronomy_table`, `balloon`,
    /// `moth_painting`).
    Collect { kind: String, area: Area },
    /// A creature defeated with this player's credit. `family`: `goblin`, `spider`, `troll`,
    /// `wolf`, `inferius`, `dugbog`, `darkwizard`, `ashwinder`, `poacher`, `beast`, `guardian`.
    Defeat { family: String, enemy: String, named: bool, area: Area },
    Spell { spell: String, target: Target },
    /// A full class attended (subject key, `Charms`...).
    Attend { subject: String },
    FlooTravel { to: String },
    FlooDiscover { name: String },
    EnterDungeon { key: String },
    /// A chest looted (`dungeon`: inside an open-world dungeon).
    Chest { dungeon: bool },
    /// A Daedalian Key caught.
    KeyCaught,
    /// House Tokens deposited in your house chest.
    TokenDeposit(u32),
    /// A knock-out of another student.
    DuelWin,
    /// A Merlin Trial solved near this player.
    TrialSolved,
    Capture { species: String },
    Brew { item: String },
    Harvest { item: String },
    /// A potion or plant used (HL item id).
    Consume { item: String },
    Buy { item: String, area: Area },
    ExamPassed { year: u8 },
    /// A quest of this kind completed (feeds HL's mission challenges).
    QuestDone(QuestKind),
    /// A curfew detention served.
    Detention,
    /// Economy Stage E: goods delivered to a shopkeeper's commission (HL item id, units). rc155: `commission`, the
    /// order's definition id (`commission_11`; empty: none named).
    Deliver { item: String, qty: u32, commission: String },
    /// Economy Stage F: a Loom upgrade or trait on one of this player's pieces (HL's
    /// `FGC_Increase_Gear_Stats`).
    GearUpgrade,
    /// Lore-loop §10: one of HL's Ancient Magic hotspots found (`AncientMagicLocations.Name`; `super::hotspots`).
    Hotspot { name: String },
    /// rc149: an order placed on the Gringotts Exchange (the guide's first steps: the Exchange tried).
    Trade,
    /// Goods handed to a castle request (`super::requests`): HL item, units, the HL location handed in at.
    HandIn { item: String, qty: u32, place: String },
    /// First-hour pass: a seed of the player's own planted in a pot (HL seed id; a lesson's class seed doesn't count).
    Plant { item: String },
}

/// What an objective counts.
#[derive(Clone, Debug, PartialEq)]
pub enum Matcher {
    Place(Vec<String>),
    /// Your own house's common room (resolved by the module).
    OwnCommonRoom,
    Area(Area),
    Collect { kind: Option<String>, area: Option<Area> },
    Defeat { family: Option<String>, area: Option<Area>, named: bool },
    Spell { spell: Option<String>, target: Option<Target> },
    Attend { subject: Option<String> },
    FlooTravel,
    FlooDiscover,
    /// rc144: `key`: only that dungeon world (`None`: any).
    EnterDungeon { key: Option<String> },
    Chest { dungeon: Option<bool> },
    KeyCaught,
    TokenDeposit,
    DuelWin,
    TrialSolved,
    Capture { species: Option<String> },
    Brew,
    Harvest,
    Consume { items: Vec<String> },
    Buy { area: Option<Area> },
    ExamPassed,
    QuestDone(Option<QuestKind>),
    #[allow(dead_code)] // plugin / owner content (serving a detention)
    Detention,
    /// Economy Stage E: units of this HL item delivered to a commission (`crate::quests::commissions`). rc155:
    /// `commission` `Some`: only deliveries to that order count (`None`: any order for the item, rc154).
    Deliver { item: String, commission: Option<String> },
    /// Units of any of these HL items handed in at this HL location for a castle request (`super::requests`).
    HandIn { items: Vec<String>, place: String },
    /// First-hour pass: a seed planted ([`Ev::Plant`]).
    Plant,
    /// First-hour pass: an order placed on the Gringotts Exchange ([`Ev::Trade`]).
    Trade,
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl Matcher {
    /// How much `ev` advances this objective (0: not at all). `own_room`: the player's common
    /// room location id.
    pub fn hits(&self, ev: &Ev, own_room: Option<&str>) -> u32 {
        let yes = |b: bool| u32::from(b);
        match (self, ev) {
            (Matcher::Place(ids), Ev::Place(p)) => yes(ids.iter().any(|i| eq_ci(i, p))),
            (Matcher::OwnCommonRoom, Ev::Place(p)) => yes(own_room.is_some_and(|r| eq_ci(r, p))),
            (Matcher::Area(a), Ev::Region { area, .. }) => yes(a == area),
            (Matcher::Collect { kind, area: wa }, Ev::Collect { kind: k, area }) => yes(kind.as_deref().is_none_or(|w| eq_ci(w, k)) && wa.is_none_or(|w| w == *area)),
            (Matcher::Defeat { family, area: wa, named }, Ev::Defeat { family: f, area, named: n, .. }) => {
                yes(family.as_deref().is_none_or(|w| eq_ci(w, f) || (w == "darkwizard" && matches!(f.as_str(), "ashwinder" | "poacher"))) && wa.is_none_or(|w| w == *area) && (!*named || *n))
            }
            (Matcher::Spell { spell, target }, Ev::Spell { spell: s, target: t }) => yes(spell.as_deref().is_none_or(|w| eq_ci(w, s)) && target.as_ref().is_none_or(|w| w == t)),
            (Matcher::Attend { subject }, Ev::Attend { subject: s }) => yes(subject.as_deref().is_none_or(|w| eq_ci(w, s))),
            (Matcher::FlooTravel, Ev::FlooTravel { .. }) => 1,
            (Matcher::FlooDiscover, Ev::FlooDiscover { .. }) => 1,
            (Matcher::EnterDungeon { key }, Ev::EnterDungeon { key: k }) => yes(key.as_deref().is_none_or(|w| eq_ci(w, k))),
            (Matcher::Chest { dungeon }, Ev::Chest { dungeon: d }) => yes(dungeon.is_none_or(|w| w == *d)),
            (Matcher::KeyCaught, Ev::KeyCaught) => 1,
            (Matcher::TokenDeposit, Ev::TokenDeposit(n)) => *n,
            (Matcher::DuelWin, Ev::DuelWin) => 1,
            (Matcher::TrialSolved, Ev::TrialSolved) => 1,
            (Matcher::Capture { species }, Ev::Capture { species: s }) => yes(species.as_deref().is_none_or(|w| eq_ci(w, s))),
            (Matcher::Brew, Ev::Brew { .. }) => 1,
            (Matcher::Harvest, Ev::Harvest { .. }) => 1,
            (Matcher::Consume { items }, Ev::Consume { item }) => yes(items.is_empty() || items.iter().any(|i| eq_ci(i, item))),
            (Matcher::Buy { area: wa }, Ev::Buy { area, .. }) => yes(wa.is_none_or(|w| w == *area)),
            (Matcher::ExamPassed, Ev::ExamPassed { .. }) => 1,
            (Matcher::QuestDone(k), Ev::QuestDone(d)) => yes(k.is_none_or(|w| w == *d)),
            (Matcher::Detention, Ev::Detention) => 1,
            (Matcher::Deliver { item, commission }, Ev::Deliver { item: i, qty, commission: c }) if eq_ci(item, i) && commission.as_deref().is_none_or(|w| w == c) => *qty,
            (Matcher::HandIn { items, place }, Ev::HandIn { item: i, qty, place: p }) if items.iter().any(|w| eq_ci(w, i)) && eq_ci(place, p) => *qty,
            (Matcher::Plant, Ev::Plant { .. }) => 1,
            (Matcher::Trade, Ev::Trade) => 1,
            _ => 0,
        }
    }
}

/// A reward. No combat XP, no Knowledge points (the two-track rule).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reward {
    /// Galleons (HL's `Knuts` loot item goes to the purse).
    Gold(u32),
    /// An HL item or gear id (cosmetics are HL's own `*_Legendary` gear).
    Item(String, u32),
    HousePoints(i32),
    Title(String),
    /// A study note in a subject (+Knowledge at the player's next lesson of it, the school's
    /// existing rule: knowledge still comes from class).
    StudyNote(String),
}

impl Reward {
    pub fn label(&self) -> String {
        match self {
            Reward::Gold(n) => format!("{n} Galleons"),
            Reward::Item(id, n) if *n > 1 => format!("{} x{n}", item_label(id)),
            Reward::Item(id, _) => item_label(id),
            Reward::HousePoints(n) => format!("{n:+} house points"),
            Reward::Title(t) => format!("Title: {t}"),
            Reward::StudyNote(s) => format!("Study note ({s})"),
        }
    }
}

/// rc167: gear by HL's own name (`gear::label`; HL's slot title when HL has none). `OPENHL_GEAR_HL_NAMES=0`: the split
/// id, as rc166.
fn gear_hl_names() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_GEAR_HL_NAMES"))
}

/// `FlooPowder` → "Floo Powder", a gear id → HL's name of the piece.
fn potion_labels() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_POTION_LABELS"))
}

/// HL's display names of non-gear items (its English string table, read at runtime from the install), once the
/// quests plugin has read it: the names the client shows in the bag.
static ITEM_NAMES: std::sync::OnceLock<std::collections::HashMap<String, String>> = std::sync::OnceLock::new();

/// HL's names of the non-gear items among `ids` (the game DB's items) in `dict` (HL's string table).
fn item_names<'a>(ids: impl Iterator<Item = &'a str>, dict: &std::collections::HashMap<String, String>) -> std::collections::HashMap<String, String> {
    ids.filter(|id| shared::inventory::gear_slot_of_id(id).is_none()).filter_map(|id| Some((id.to_owned(), dict.get(id)?.trim().to_owned()))).filter(|(_, n)| !n.is_empty() && !n.contains('<')).collect()
}

/// Keeps HL's item names for the process (`ids`: the game DB's items; `dict`: HL's string table). Returns how many.
pub fn set_item_names<'a>(ids: impl Iterator<Item = &'a str>, dict: &std::collections::HashMap<String, String>) -> usize {
    let names = item_names(ids, dict);
    let n = names.len();
    let _ = ITEM_NAMES.set(names);
    n
}

/// What players call item `id`, everywhere the server names one (the board, the guide's hints, requests, letters):
/// HL's own name where the install gives one (as the bag shows it), else the rules below.
pub fn item_label(id: &str) -> String {
    item_label_in(ITEM_NAMES.get(), id)
}

fn item_label_in(names: Option<&std::collections::HashMap<String, String>>, id: &str) -> String {
    if id == shared::inventory::FLOO_POWDER_ID {
        return "Floo Powder".into();
    }
    if gear_hl_names()
        && let Some(l) = crate::gear::label(id)
    {
        return l;
    }
    if let Some(n) = names.and_then(|m| m.get(id)) {
        return n.clone();
    }
    // Lore-loop §3: HL's id for the Wiggenweld Potion (`school::lessons` maps the name the same way).
    if id == "WoundCleaning" {
        return "Wiggenweld Potion".into();
    }
    // rc150: the other brewed potions by their own names too: HL's ids split read "A M Fill Potion" and
    // "Auto Damage Potion" on the commission board and in Gringotts' letters. `OPENHL_POTION_LABELS=0`: split ids.
    if let Some(c) = shared::inventory::consumable(id).filter(|_| !id.ends_with("_Byproduct") && potion_labels()) {
        return c.name.into();
    }
    // Guidance pass (fun-review "looks broken" 8): HL's seasonal Room of Requirement decoration
    // recipes can't be conjured yet (Room decorating isn't built), so their gift line says so.
    // ror-decor pass: decorating is open, so the recipe is a Conjuration Recipe like any other
    // (`OPENHL_ROR_DECOR=0`: the keepsake line below).
    if let Some(l) = crate::ror::recipe_label(id) {
        return l;
    }
    if let Some(what) = id.strip_prefix("Recipe_Transfiguration_Sanc_") {
        let what = match what {
            "HalloweenPumpkins" => "Halloween Pumpkins",
            "ChristmasTree" => "Christmas Tree",
            w => w,
        };
        return format!("{what} conjuring recipe (a keepsake until Room of Requirement decorating opens)");
    }
    let mut out = String::new();
    for (i, c) in id.replace('_', " ").chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Once,
    Daily,
    Weekly,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjDef {
    pub matcher: Matcher,
    pub need: u32,
    pub text: Txt,
    /// A fixed waypoint (world metres), when the definition knows one; the module resolves
    /// dynamic ones (nearest page, own common room, ...) itself.
    pub at: Option<bevy::math::Vec3>,
}

impl ObjDef {
    pub fn new(matcher: Matcher, need: u32, text: impl Into<String>) -> Self {
        ObjDef { matcher, need: need.max(1), text: Txt::en(text), at: None }
    }
    #[allow(dead_code)] // plugin-facing
    pub fn txt(mut self, t: Txt) -> Self {
        self.text = t;
        self
    }
    pub fn at(mut self, p: Option<bevy::math::Vec3>) -> Self {
        self.at = p;
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestDef {
    pub id: String,
    pub kind: QuestKind,
    pub title: Txt,
    pub desc: Txt,
    pub giver: Option<String>,
    pub min_year: u8,
    pub prereq: Vec<String>,
    pub objectives: Vec<ObjDef>,
    /// Objectives must be done in order (the starter chain's steps); otherwise any order.
    pub ordered: bool,
    pub rewards: Vec<Reward>,
    pub repeat: Repeat,
    /// Starts by itself once available (starter chain, dailies, weeklies, the house board).
    pub auto: bool,
}

impl QuestDef {
    pub fn new(id: &str, kind: QuestKind, title: Txt, desc: Txt) -> Self {
        QuestDef { id: id.into(), kind, title, desc, giver: None, min_year: 1, prereq: vec![], objectives: vec![], ordered: false, rewards: vec![], repeat: Repeat::Once, auto: false }
    }
    /// rc146: the dungeon this quest sends you into (its `EnterDungeon { key: Some(..) }` step).
    pub fn named_dungeon(&self) -> Option<&str> {
        self.objectives.iter().find_map(|o| if let Matcher::EnterDungeon { key: Some(k) } = &o.matcher { Some(k.as_str()) } else { None })
    }
    /// A castle request (`super::requests`): goods handed in to a named member of staff.
    pub fn is_request(&self) -> bool {
        self.objectives.iter().any(|o| matches!(o.matcher, Matcher::HandIn { .. }))
    }
}

/// rc146 (`scratch/notes/rc146-quests-protocol.md`): a quest that names a dungeon counts its in-dungeon kills and
/// chest there only, as its text says (`OPENHL_NAMED_DUNGEON_STEPS=0`: in any dungeon once it was entered, rc145).
pub fn named_dungeon_steps() -> bool {
    shared::social::env_on("OPENHL_NAMED_DUNGEON_STEPS")
}

/// HL's tiered challenge (`AchievementChallenges` + the `FGC_<id>_00N` tiers).
#[derive(Clone, Debug, PartialEq)]
pub struct ChallengeDef {
    pub id: String,
    pub title: Txt,
    pub desc: Txt,
    /// The counter it reads ([`counter_keys`]).
    pub counter: String,
    /// (threshold, HL tier text key, rewards) per tier.
    pub tiers: Vec<(u32, Txt, Vec<Reward>)>,
    /// `Some(why)`: listed with HL's name but not trackable in this world yet.
    pub unavailable: Option<String>,
    /// HL's category (`Combat`, `WorldExploration`, `LostPages`, `Missions`, `Sanctuary`).
    pub category: String,
}

/// A collection (HL's collection categories and collectible kinds).
#[derive(Clone, Debug, PartialEq)]
pub struct CollectionDef {
    pub id: String,
    pub title: Txt,
    pub desc: Txt,
    pub counter: String,
    pub total: u32,
    /// Titles at 25 / 50 / 75 / 100 % (`None`: no title at that step).
    pub titles: [Option<String>; 4],
}

/// Every definition the server runs.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub quests: Vec<QuestDef>,
    pub challenges: Vec<ChallengeDef>,
    pub collections: Vec<CollectionDef>,
    /// Pools the day's / week's tasks are drawn from (quest ids).
    pub daily_pool: Vec<String>,
    pub weekly_pool: Vec<String>,
    pub house_pool: Vec<String>,
    /// Repeatables every student who fits gets each period, outside the pools (the castle's standing order).
    pub standing: Vec<String>,
}

impl Catalog {
    pub fn quest(&self, id: &str) -> Option<&QuestDef> {
        self.quests.iter().find(|q| q.id == id)
    }
}

/// The counters an event raises (challenges and collections read them).
pub fn counter_keys(ev: &Ev) -> Vec<String> {
    match ev {
        Ev::Defeat { family, named, enemy, .. } => {
            let mut v = vec![format!("kill:{family}"), "kill:any".into()];
            if matches!(family.as_str(), "ashwinder" | "poacher") {
                v.push("kill:darkwizard".into());
            }
            if *named {
                v.push("kill:named".into());
            }
            v.push(format!("seen:enemy:{enemy}"));
            v
        }
        Ev::Collect { kind, area } => {
            let mut v = vec![format!("col:{kind}")];
            if kind == "field_guide_page" {
                v.push(format!("page:{area:?}").to_ascii_lowercase());
            }
            v
        }
        Ev::TrialSolved => vec!["trial".into()],
        Ev::Capture { species } => vec!["capture".into(), format!("seen:beast:{species}")],
        Ev::KeyCaught => vec!["keys".into()],
        Ev::TokenDeposit(_) => vec![],
        Ev::FlooDiscover { name } => vec![format!("seen:floo:{name}")],
        Ev::EnterDungeon { key } => vec![format!("seen:dungeon:{key}")],
        Ev::DuelWin => vec!["duel".into()],
        Ev::Attend { .. } => vec!["class".into()],
        Ev::Chest { dungeon: true } => vec!["chest:dungeon".into()],
        Ev::Brew { .. } => vec!["brew".into()],
        Ev::Plant { .. } => vec!["plant".into()],
        Ev::GearUpgrade => vec!["gear_upgrade".into()],
        Ev::Hotspot { name } => vec![super::hotspots::key(name)],
        Ev::Trade => vec![TRADE_KEY.into()],
        Ev::QuestDone(k) => vec![format!("quest:{k:?}").to_ascii_lowercase()],
        _ => vec![],
    }
}

/// rc149: the counter of orders placed on the Gringotts Exchange ([`Ev::Trade`]).
pub const TRADE_KEY: &str = "trade";

/// `seen:` counters count distinct things: the key's own value is 0/1, and the total of a
/// prefix is the derived counter `uniq:<prefix>` ([`Book::counter`]).
pub fn is_unique_key(k: &str) -> bool {
    k.starts_with("seen:")
}

/// One quest instance in a book.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    pub def: String,
    pub period: String,
    pub state: QuestState,
    pub counts: Vec<u32>,
    pub completed_at: Option<i64>,
}

/// What the player wants and the server knows about them that the rules need.
#[derive(Clone, Copy, Debug)]
pub struct Ctx<'a> {
    pub year: u8,
    pub now: i64,
    pub character: i64,
    pub own_room: Option<&'a str>,
    /// rc146: the dungeon world the player is in now (`None`: the Overland).
    pub dungeon: Option<&'a str>,
}

/// One character's quest state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Book {
    /// By instance id (`<def>` or `<def>@<period>`).
    pub entries: BTreeMap<String, Entry>,
    pub counters: BTreeMap<String, u64>,
    /// Challenge tiers claimed (`<challenge>#<tier>`) and collection milestones (`<col>#<step>`).
    pub claimed: BTreeSet<String>,
    pub tracked: Option<String>,
    pub title: Option<String>,
    /// Instance ids changed since the last save / sync.
    pub dirty: BTreeSet<String>,
    pub counters_dirty: BTreeSet<String>,
}

/// What a change means (the module turns these into rewards, notices and store rows).
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Available { inst: String },
    Started { inst: String },
    Progress { inst: String, obj: usize, have: u32, need: u32 },
    Completed { inst: String, def: String },
    Tier { challenge: String, tier: usize },
    Milestone { collection: String, step: usize, have: u32, total: u32 },
    /// A repeatable's period ended unfinished.
    Expired { inst: String },
}

/// rc122: `OPENHL_STARTER_CREDIT=0`: "Your First Lesson" counts only a class attended after the tour (rc121).
pub fn starter_credit() -> bool {
    shared::social::env_on("OPENHL_STARTER_CREDIT")
}

pub fn day_period(now: i64) -> String {
    format!("d{}", shared::school::utc_day(now))
}

pub fn week_period(now: i64) -> String {
    format!("w{}", shared::school::utc_week(now))
}

pub fn period_of(repeat: Repeat, now: i64) -> String {
    match repeat {
        Repeat::Once => String::new(),
        Repeat::Daily => day_period(now),
        Repeat::Weekly => week_period(now),
    }
}

pub fn inst_id(def: &str, period: &str) -> String {
    if period.is_empty() { def.to_owned() } else { format!("{def}@{period}") }
}

/// Seconds until a repeatable resets.
pub fn resets_in(repeat: Repeat, now: i64) -> Option<u32> {
    match repeat {
        Repeat::Once => None,
        Repeat::Daily => Some((86_400 - now.rem_euclid(86_400)) as u32),
        Repeat::Weekly => {
            // UTC weeks start on Monday (1970-01-01 was a Thursday: +3 days).
            let t = (now + 3 * 86_400).rem_euclid(7 * 86_400);
            Some((7 * 86_400 - t) as u32)
        }
    }
}

/// A small stable hash (FNV-1a) for picks that must be the same on every restart.
pub fn stable_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// `n` distinct picks from `pool` (ids), seeded: the same seed gives the same picks.
pub fn pick(pool: &[String], n: usize, seed: &str) -> Vec<String> {
    let mut scored: Vec<(u64, &String)> = pool.iter().map(|id| (stable_hash(&format!("{seed}/{id}")), id)).collect();
    scored.sort();
    scored.into_iter().take(n).map(|(_, id)| id.clone()).collect()
}

impl Book {
    pub fn counter(&self, key: &str) -> u64 {
        if let Some(prefix) = key.strip_prefix("uniq:") {
            return self.counters.range(prefix.to_owned()..).take_while(|(k, _)| k.starts_with(prefix)).filter(|(_, v)| **v > 0).count() as u64;
        }
        self.counters.get(key).copied().unwrap_or(0)
    }

    fn bump(&mut self, key: &str, by: u64) {
        let v = self.counters.entry(key.to_owned()).or_insert(0);
        if is_unique_key(key) {
            if *v == 0 {
                *v = 1;
                self.counters_dirty.insert(key.to_owned());
            }
        } else {
            *v += by;
            self.counters_dirty.insert(key.to_owned());
        }
    }

    /// Is this definition's instance for `now` done (or a once-quest done ever)?
    pub fn done(&self, def: &QuestDef, now: i64) -> bool {
        self.entries.get(&inst_id(&def.id, &period_of(def.repeat, now))).is_some_and(|e| e.state == QuestState::Completed)
    }

    fn prereqs_met(&self, cat: &Catalog, def: &QuestDef, now: i64) -> bool {
        def.prereq.iter().all(|p| cat.quest(p).is_some_and(|d| self.done(d, now)))
    }

    /// Why `def` isn't open to this player now (`None`: it is).
    pub fn lock_reason(&self, cat: &Catalog, def: &QuestDef, ctx: &Ctx) -> Option<String> {
        if ctx.year < def.min_year {
            return Some(format!("Year {} and above", def.min_year));
        }
        if !self.prereqs_met(cat, def, ctx.now) {
            let names: Vec<String> = def.prereq.iter().filter_map(|p| cat.quest(p)).filter(|d| !self.done(d, ctx.now)).map(|d| d.title.text()).collect();
            return Some(format!("Complete first: {}", names.join(", ")));
        }
        None
    }

    /// The repeatables offered this period: (daily ids, weekly ids, house ids).
    pub fn offered(cat: &Catalog, ctx: &Ctx, house: &str, dailies: usize, weeklies: usize, board: usize) -> Vec<String> {
        // rc138: a graduate (past Year 7) has no timetable, so no class-attendance task (`OPENHL_GRADUATE_CLASS_TASKS=0`
        // offers them as before).
        let graduate = ctx.year >= shared::school::MAX_YEAR && shared::social::env_on("OPENHL_GRADUATE_CLASS_TASKS");
        let fits = |id: &String| cat.quest(id).is_some_and(|d| ctx.year >= d.min_year && !(graduate && d.objectives.iter().any(|o| matches!(o.matcher, Matcher::Attend { .. }))));
        let pool = |p: &[String]| p.iter().filter(|i| fits(i)).cloned().collect::<Vec<_>>();
        // At most `quests.daily_requests` of the day's tasks are castle requests; the rest need nothing in the bag.
        let seed = format!("{}:{}", ctx.character, day_period(ctx.now));
        let (requests, plain): (Vec<String>, Vec<String>) = pool(&cat.daily_pool).into_iter().partition(|i| cat.quest(i).is_some_and(QuestDef::is_request));
        let n = (super::DAILY_REQUESTS.get() as usize).min(dailies).min(requests.len());
        let mut out = pick(&plain, dailies - n, &seed);
        out.extend(pick(&requests, n, &format!("{seed}/requests")));
        out.extend(pick(&pool(&cat.weekly_pool), weeklies, &format!("{}:{}", ctx.character, week_period(ctx.now))));
        // The house board is the same for the whole house (and differs between houses).
        out.extend(pick(&pool(&cat.house_pool), board, &format!("{house}:{}", week_period(ctx.now))));
        out
    }

    /// Opens what became available, auto-starts what starts itself, expires last period's
    /// repeatables. `offered`: the repeatables on offer now ([`Book::offered`]).
    pub fn refresh(&mut self, cat: &Catalog, ctx: &Ctx, offered: &[String]) -> Vec<Outcome> {
        let mut out = vec![];
        // Expire repeatables from an earlier period.
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| !e.period.is_empty() && e.state == QuestState::Active)
            .filter(|(_, e)| cat.quest(&e.def).is_none_or(|d| period_of(d.repeat, ctx.now) != e.period))
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            self.entries.remove(&k);
            self.dirty.insert(k.clone());
            out.push(Outcome::Expired { inst: k });
        }
        // A pool's picks change when the student goes up a Year mid-period (the pool grows). The tasks already in
        // the book for this period count against the pool's quota, so a promotion adds none on top.
        let pools = [&cat.daily_pool, &cat.weekly_pool, &cat.house_pool];
        let pool_of = |id: &String| pools.iter().position(|p| p.contains(id));
        let mut room = pools.map(|p| offered.iter().filter(|i| p.contains(i)).count());
        for e in self.entries.values() {
            if let (Some(k), Some(d)) = (pool_of(&e.def), cat.quest(&e.def)) {
                if period_of(d.repeat, ctx.now) == e.period {
                    room[k] = room[k].saturating_sub(1);
                }
            }
        }
        for def in &cat.quests {
            if def.repeat != Repeat::Once && !offered.contains(&def.id) && !cat.standing.contains(&def.id) {
                continue;
            }
            let period = period_of(def.repeat, ctx.now);
            let inst = inst_id(&def.id, &period);
            if self.entries.contains_key(&inst) || self.lock_reason(cat, def, ctx).is_some() {
                continue;
            }
            if let Some(k) = pool_of(&def.id) {
                if room[k] == 0 {
                    continue;
                }
                room[k] -= 1;
            }
            let state = if def.auto { QuestState::Active } else { QuestState::Available };
            self.entries.insert(inst.clone(), Entry { def: def.id.clone(), period, state, counts: vec![0; def.objectives.len()], completed_at: None });
            self.dirty.insert(inst.clone());
            out.push(if def.auto { Outcome::Started { inst: inst.clone() } } else { Outcome::Available { inst: inst.clone() } });
            if def.auto && def.kind == QuestKind::Starter && starter_credit() {
                out.extend(self.credit_attended(cat, ctx, def, &inst));
            }
        }
        out
    }

    /// rc124: an open commission whose order another player filled (`filled`: definition ids) leaves the book, as an
    /// expired one does; the deliverer's own completed entry stays.
    pub fn close_filled(&mut self, cat: &Catalog, filled: &std::collections::HashSet<String>) -> Vec<Outcome> {
        if filled.is_empty() {
            return vec![];
        }
        let open: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| e.state != QuestState::Completed && filled.contains(&e.def) && cat.quest(&e.def).is_some_and(|d| d.kind == QuestKind::Commission))
            .map(|(k, _)| k.clone())
            .collect();
        open.into_iter()
            .map(|k| {
                self.entries.remove(&k);
                self.dirty.insert(k.clone());
                if self.tracked.as_deref() == Some(k.as_str()) {
                    self.tracked = None;
                }
                Outcome::Expired { inst: k }
            })
            .collect()
    }

    /// rc122: a starter step's "Attend a class" counts a class attended before the step opened (the `class` counter):
    /// the guide's first suggestion at login is the bell, and "Your First Lesson" opens only after the tour.
    fn credit_attended(&mut self, cat: &Catalog, ctx: &Ctx, def: &QuestDef, inst: &str) -> Vec<Outcome> {
        let mut out = vec![];
        let have = self.counter("class").min(u32::MAX as u64) as u32;
        let Some(e) = self.entries.get_mut(inst) else { return out };
        for (i, o) in def.objectives.iter().enumerate() {
            if def.ordered && i > 0 {
                break;
            }
            if matches!(o.matcher, Matcher::Attend { subject: None }) && have > e.counts[i] {
                e.counts[i] = have.min(o.need);
                out.push(Outcome::Progress { inst: inst.to_owned(), obj: i, have: e.counts[i], need: o.need });
            }
        }
        if out.is_empty() || e.counts.iter().zip(&def.objectives).any(|(c, d)| *c < d.need) {
            return out;
        }
        e.state = QuestState::Completed;
        e.completed_at = Some(ctx.now);
        out.push(Outcome::Completed { inst: inst.to_owned(), def: def.id.clone() });
        if self.tracked.as_deref() == Some(inst) {
            self.tracked = None;
        }
        out.extend(self.apply(cat, ctx, &Ev::QuestDone(def.kind)));
        out
    }

    /// Accepts an available quest.
    pub fn accept(&mut self, inst: &str) -> Option<Outcome> {
        let e = self.entries.get_mut(inst)?;
        if e.state != QuestState::Available {
            return None;
        }
        e.state = QuestState::Active;
        self.dirty.insert(inst.to_owned());
        Some(Outcome::Started { inst: inst.to_owned() })
    }

    /// Drops an active, non-auto quest back to available (progress kept: it's the same task).
    pub fn abandon(&mut self, cat: &Catalog, inst: &str) -> bool {
        let Some(e) = self.entries.get_mut(inst) else { return false };
        if e.state != QuestState::Active || cat.quest(&e.def).is_none_or(|d| d.auto) {
            return false;
        }
        e.state = QuestState::Available;
        self.dirty.insert(inst.to_owned());
        if self.tracked.as_deref() == Some(inst) {
            self.tracked = None;
        }
        true
    }

    /// Applies one event: active quests' objectives, then the counters, challenge tiers and
    /// collection milestones it moves.
    pub fn apply(&mut self, cat: &Catalog, ctx: &Ctx, ev: &Ev) -> Vec<Outcome> {
        self.apply_to(cat, ctx, ev, None)
    }

    /// [`Book::apply`] with only the instance `only` moved (`None`: every active one): goods handed to one request
    /// count for it alone.
    pub fn apply_to(&mut self, cat: &Catalog, ctx: &Ctx, ev: &Ev, only: Option<&str>) -> Vec<Outcome> {
        let mut out = vec![];
        let insts: Vec<String> = self.entries.iter().filter(|(k, e)| e.state == QuestState::Active && only.is_none_or(|o| o == k.as_str())).map(|(k, _)| k.clone()).collect();
        for inst in insts {
            let Some(e) = self.entries.get(&inst) else { continue };
            let Some(def) = cat.quest(&e.def) else { continue };
            let mut counts = e.counts.clone();
            counts.resize(def.objectives.len(), 0);
            let mut moved = false;
            for (i, o) in def.objectives.iter().enumerate() {
                if def.ordered && counts[..i].iter().zip(&def.objectives).any(|(c, d)| *c < d.need) {
                    break;
                }
                if counts[i] >= o.need {
                    continue;
                }
                let in_dungeon = matches!(o.matcher, Matcher::Defeat { area: Some(Area::Dungeon), .. } | Matcher::Chest { dungeon: Some(true) });
                if in_dungeon
                    && let Some(k) = def.named_dungeon()
                    && !ctx.dungeon.is_some_and(|d| eq_ci(d, k))
                    && named_dungeon_steps()
                {
                    continue;
                }
                let n = o.matcher.hits(ev, ctx.own_room);
                if n == 0 {
                    continue;
                }
                counts[i] = (counts[i] + n).min(o.need);
                moved = true;
                out.push(Outcome::Progress { inst: inst.clone(), obj: i, have: counts[i], need: o.need });
            }
            if !moved {
                continue;
            }
            let all = counts.iter().zip(&def.objectives).all(|(c, d)| *c >= d.need);
            let e = self.entries.get_mut(&inst).expect("present");
            e.counts = counts;
            if all {
                e.state = QuestState::Completed;
                e.completed_at = Some(ctx.now);
                out.push(Outcome::Completed { inst: inst.clone(), def: def.id.clone() });
                if self.tracked.as_deref() == Some(inst.as_str()) {
                    self.tracked = None;
                }
            }
            self.dirty.insert(inst);
        }
        // Counters, then what they unlock.
        for k in counter_keys(ev) {
            self.bump(&k, 1);
        }
        if let Ev::TokenDeposit(n) = ev {
            self.bump("tokens", *n as u64);
        }
        out.extend(self.check_ledgers(cat));
        // A completed quest feeds HL's mission challenges (and may complete others).
        let done: Vec<QuestKind> = out.iter().filter_map(|o| if let Outcome::Completed { def, .. } = o { cat.quest(def).map(|d| d.kind) } else { None }).collect();
        for k in done {
            out.extend(self.apply(cat, ctx, &Ev::QuestDone(k)));
        }
        out
    }

    /// Challenge tiers and collection milestones reached and not yet claimed (claims them).
    pub fn check_ledgers(&mut self, cat: &Catalog) -> Vec<Outcome> {
        let mut out = vec![];
        for c in &cat.challenges {
            if c.unavailable.is_some() {
                continue;
            }
            let have = self.counter(&c.counter);
            for (t, (need, _, _)) in c.tiers.iter().enumerate() {
                let key = format!("{}#{t}", c.id);
                if have >= *need as u64 && !self.claimed.contains(&key) {
                    self.claimed.insert(key);
                    self.counters_dirty.insert(format!("claim:{}#{t}", c.id));
                    out.push(Outcome::Tier { challenge: c.id.clone(), tier: t });
                }
            }
        }
        for c in &cat.collections {
            if c.total == 0 {
                continue;
            }
            let have = self.counter(&c.counter).min(c.total as u64) as u32;
            for step in 0..4 {
                let need = (c.total * (step as u32 + 1)).div_ceil(4);
                let key = format!("{}#{step}", c.id);
                if have >= need && !self.claimed.contains(&key) {
                    self.claimed.insert(key);
                    self.counters_dirty.insert(format!("claim:{}#{step}", c.id));
                    out.push(Outcome::Milestone { collection: c.id.clone(), step, have, total: c.total });
                }
            }
        }
        out
    }

    /// A challenge's (tier reached, tiers).
    pub fn tier_of(&self, c: &ChallengeDef) -> (u8, u8) {
        let have = self.counter(&c.counter);
        (c.tiers.iter().filter(|(n, _, _)| have >= *n as u64).count() as u8, c.tiers.len() as u8)
    }

    /// The quest to track: the chosen one while active, else the first active starter /
    /// assignment / side quest, else a daily, else anything active.
    pub fn auto_track(&self, cat: &Catalog) -> Option<String> {
        if let Some(t) = &self.tracked
            && self.entries.get(t).is_some_and(|e| e.state == QuestState::Active)
        {
            return Some(t.clone());
        }
        self.auto_track_where(cat, |_| true)
    }

    /// rc169-accept: [`Book::auto_track`]'s order (by kind, then id) among the active quests `keep` accepts, ignoring
    /// the chosen one.
    pub fn auto_track_where(&self, cat: &Catalog, keep: impl Fn(&str) -> bool) -> Option<String> {
        let rank = |k: QuestKind| match k {
            QuestKind::Starter => 0,
            QuestKind::Event => 1,
            QuestKind::Assignment => 2,
            QuestKind::Side => 3,
            QuestKind::Daily => 4,
            QuestKind::House => 5,
            QuestKind::Weekly => 6,
            _ => 9,
        };
        self.entries
            .iter()
            .filter(|(k, e)| e.state == QuestState::Active && keep(k))
            .filter_map(|(k, e)| cat.quest(&e.def).map(|d| (rank(d.kind), k)))
            .min_by_key(|(r, k)| (*r, (*k).clone()))
            .map(|(_, k)| k.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> Catalog {
        let mut a = QuestDef::new("tour", QuestKind::Starter, Txt::en("Tour"), Txt::en(""));
        a.auto = true;
        a.ordered = true;
        a.objectives = vec![ObjDef::new(Matcher::Place(vec!["HOG_GreatHall".into()]), 1, "Great Hall"), ObjDef::new(Matcher::OwnCommonRoom, 1, "Common room")];
        a.rewards = vec![Reward::Gold(10)];
        let mut b = QuestDef::new("class", QuestKind::Starter, Txt::en("Class"), Txt::en(""));
        b.auto = true;
        b.prereq = vec!["tour".into()];
        b.objectives = vec![ObjDef::new(Matcher::Attend { subject: None }, 1, "Attend a class")];
        let mut d = QuestDef::new("d_gob", QuestKind::Daily, Txt::en("Goblins"), Txt::en(""));
        d.auto = true;
        d.repeat = Repeat::Daily;
        d.objectives = vec![ObjDef::new(Matcher::Defeat { family: Some("goblin".into()), area: Some(Area::Overland), named: false }, 3, "Defeat 3 goblins")];
        let mut y3 = QuestDef::new("onai", QuestKind::Assignment, Txt::en("Onai"), Txt::en(""));
        y3.min_year = 3;
        y3.objectives = vec![ObjDef::new(Matcher::Spell { spell: Some("Depulso".into()), target: Some(Target::Enemy) }, 2, "Depulso")];
        Catalog {
            quests: vec![a, b, d, y3],
            challenges: vec![ChallengeDef {
                id: "FGC_Defeat_Goblins".into(),
                title: Txt::en("Defeat Goblins"),
                desc: Txt::en(""),
                counter: "kill:goblin".into(),
                tiers: vec![(2, Txt::en("t0"), vec![Reward::Item("Back_126_Legendary".into(), 1)]), (4, Txt::en("t1"), vec![])],
                unavailable: None,
                category: "Combat".into(),
            }],
            collections: vec![CollectionDef { id: "pages".into(), title: Txt::en("Pages"), desc: Txt::en(""), counter: "col:field_guide_page".into(), total: 4, titles: [None, Some("Archivist".into()), None, None] }],
            daily_pool: vec!["d_gob".into()],
            weekly_pool: vec![],
            house_pool: vec![],
            standing: vec![],
        }
    }

    fn ctx(year: u8) -> Ctx<'static> {
        Ctx { year, now: 1_760_000_000, character: 7, own_room: Some("HOG_RavenclawCommonRoom"), dungeon: None }
    }

    fn goblin() -> Ev {
        Ev::Defeat { family: "goblin".into(), enemy: "GoblinMelee".into(), named: false, area: Area::Overland }
    }

    /// rc150: brewed potions are named on the board and in letters by their own names, not their split HL ids.
    #[test]
    fn potions_are_labelled_by_name() {
        assert_eq!(item_label("AMFillPotion"), "Focus Potion");
        assert_eq!(item_label("AutoDamagePotion"), "Thunderbrew");
        assert_eq!(item_label("WoundCleaning"), "Wiggenweld Potion");
        assert_eq!(item_label("Maxima_Exceptional"), "Exceptional Maxima Potion");
        assert_eq!(item_label("Mandrake_Byproduct"), "Mandrake Byproduct", "a plant keeps its by-product label");
        assert_eq!(item_label("Dittany_Byproduct"), "Dittany Byproduct");
    }

    /// Loopcheck: the board read "Puffskein Byproduct" and the guide "Brew it from Horklump Juice, Dittany Byproduct"
    /// while the bag showed HL's own names. With the install's string table in, every server label is HL's name of the
    /// item (the bag's); gear keeps its own names, and an item HL doesn't name keeps the rules.
    #[test]
    fn items_take_hl_names_from_the_install() {
        let dict: std::collections::HashMap<String, String> =
            [("Puffskein_Byproduct", " Fluff Name "), ("Dittany_Byproduct", "Leaf Name"), ("Back_001_Common", "A Robe"), ("Odd_Item", "<b>tagged</b>"), ("Not_In_Db", "Nope")].map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        let ids = ["Puffskein_Byproduct", "Dittany_Byproduct", "Back_001_Common", "Odd_Item", "HorklumpJuice"];
        let names = item_names(ids.into_iter(), &dict);
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(item_label_in(Some(&names), "Puffskein_Byproduct"), "Fluff Name");
        assert_eq!(item_label_in(Some(&names), "Dittany_Byproduct"), "Leaf Name");
        assert_eq!(item_label_in(Some(&names), "HorklumpJuice"), "Horklump Juice", "not in HL's table: the rules");
        assert_eq!(item_label_in(Some(&names), "WoundCleaning"), "Wiggenweld Potion");
        assert_eq!(item_label_in(None, "Puffskein_Byproduct"), "Puffskein Byproduct", "no install: the split id");
    }

    #[test]
    fn starter_chain_runs_in_order_and_unlocks_the_next() {
        let c = cat();
        let mut b = Book::default();
        let x = ctx(1);
        let offered = Book::offered(&c, &x, "Ravenclaw", 3, 0, 0);
        let out = b.refresh(&c, &x, &offered);
        assert!(out.contains(&Outcome::Started { inst: "tour".into() }));
        assert!(!b.entries.contains_key("class"), "locked behind the tour");
        // Ordered: the common room before the Great Hall doesn't count.
        assert!(b.apply(&c, &x, &Ev::Place("HOG_RavenclawCommonRoom".into())).is_empty());
        let out = b.apply(&c, &x, &Ev::Place("hog_greathall".into()));
        assert_eq!(out, vec![Outcome::Progress { inst: "tour".into(), obj: 0, have: 1, need: 1 }]);
        // Another house's common room isn't yours.
        assert!(b.apply(&c, &x, &Ev::Place("HOG_SlytherinCommonRoom".into())).is_empty());
        let out = b.apply(&c, &x, &Ev::Place("HOG_RavenclawCommonRoom".into()));
        assert!(out.contains(&Outcome::Completed { inst: "tour".into(), def: "tour".into() }));
        assert_eq!(b.counter("quest:starter"), 1);
        let out = b.refresh(&c, &x, &offered);
        assert!(out.contains(&Outcome::Started { inst: "class".into() }));
        let out = b.apply(&c, &x, &Ev::Attend { subject: "Charms".into() });
        assert!(out.iter().any(|o| matches!(o, Outcome::Completed { def, .. } if def == "class")));
    }

    /// rc122 (first-hour run rc121: the guide's first suggestion is the bell, and a class attended before the tour
    /// left "Your First Lesson" waiting a game day): the class counts when the step opens, and completes it once.
    #[test]
    fn a_class_before_the_tour_counts_for_the_first_lesson() {
        let c = cat();
        let mut b = Book::default();
        let x = ctx(1);
        let offered = Book::offered(&c, &x, "Ravenclaw", 3, 0, 0);
        b.refresh(&c, &x, &offered);
        b.apply(&c, &x, &Ev::Attend { subject: "Transfiguration".into() });
        assert!(!b.entries.contains_key("class"), "locked behind the tour");
        b.apply(&c, &x, &Ev::Place("hog_greathall".into()));
        b.apply(&c, &x, &Ev::Place("HOG_RavenclawCommonRoom".into()));
        let out = b.refresh(&c, &x, &offered);
        assert!(out.contains(&Outcome::Started { inst: "class".into() }));
        assert_eq!(out.iter().filter(|o| matches!(o, Outcome::Completed { def, .. } if def == "class")).count(), 1, "{out:?}");
        assert_eq!(b.entries["class"].state, QuestState::Completed);
        assert_eq!(b.counter("class"), 1, "the earlier class is not counted again");
        assert_eq!(b.counter("quest:starter"), 2, "the tour and the lesson");
        assert!(!b.refresh(&c, &x, &offered).iter().any(|o| matches!(o, Outcome::Completed { .. })), "not paid twice");
        assert!(b.apply(&c, &x, &Ev::Attend { subject: "Charms".into() }).iter().all(|o| !matches!(o, Outcome::Completed { def, .. } if def == "class")));
        // No class yet: the step opens and waits.
        let mut b = Book::default();
        b.refresh(&c, &x, &offered);
        b.apply(&c, &x, &Ev::Place("hog_greathall".into()));
        b.apply(&c, &x, &Ev::Place("HOG_RavenclawCommonRoom".into()));
        let out = b.refresh(&c, &x, &offered);
        assert!(out.contains(&Outcome::Started { inst: "class".into() }) && !out.iter().any(|o| matches!(o, Outcome::Completed { .. })));
    }

    /// rc124 (rc123 four-player run: Ivy filled The Magic Neep's 1-unit order and Hex's journal still listed it "Active
    /// 0/1" 100 s later): a filled order leaves the other players' books and isn't offered again; the deliverer keeps it.
    #[test]
    fn a_filled_commission_leaves_the_other_books() {
        let row = crate::store::exchange::CommissionRow { id: "commission_3@d20778".into(), day: 20778, vendor: "TimothyTeasdale".into(), item: "Mallowsweet_Byproduct".into(), qty: 1, unit_pay: 13, ..Default::default() };
        let def = crate::quests::commissions::def_of(&row, None);
        let id = def.id.clone();
        let c = Catalog { quests: vec![def], ..Default::default() };
        let x = ctx(1);
        let offered = vec![id.clone()];
        let (mut ivy, mut hex) = (Book::default(), Book::default());
        ivy.refresh(&c, &x, &offered);
        hex.refresh(&c, &x, &offered);
        hex.tracked = hex.entries.keys().next().cloned();
        assert!(ivy.apply(&c, &x, &Ev::Deliver { item: "Mallowsweet_Byproduct".into(), qty: 1, commission: "commission_3".into() }).iter().any(|o| matches!(o, Outcome::Completed { .. })));
        let filled: std::collections::HashSet<String> = [id.clone()].into();
        assert!(ivy.close_filled(&c, &filled).is_empty(), "the deliverer's completed entry stays");
        let inst = hex.entries.keys().next().cloned().unwrap();
        hex.dirty.clear();
        assert_eq!(hex.close_filled(&c, &filled), vec![Outcome::Expired { inst: inst.clone() }]);
        assert!(hex.entries.is_empty() && hex.dirty.contains(&inst) && hex.tracked.is_none());
        assert!(hex.refresh(&c, &x, &[]).is_empty() && hex.entries.is_empty(), "not offered again");
        assert!(hex.close_filled(&c, &Default::default()).is_empty());
    }

    /// rc155 (live, day 20781): Tomes and Scrolls and Lodgok both asked for 1 Moonstone; the delivery to Tomes and
    /// Scrolls also completed Lodgok's entry. Now only the order delivered to moves.
    #[test]
    fn a_delivery_moves_only_its_own_order() {
        let row = |id: &str, vendor: &str| crate::store::exchange::CommissionRow { id: id.into(), day: 20781, vendor: vendor.into(), item: "Moonstone".into(), qty: 1, unit_pay: 2, ..Default::default() };
        let (tomes, lodgok) = (crate::quests::commissions::def_of(&row("commission_11@d20781", "ThomasBrown"), None), crate::quests::commissions::def_of(&row("commission_goblin_unrest_1@d20781", "Lodgok"), None));
        let ids = vec![tomes.id.clone(), lodgok.id.clone()];
        let c = Catalog { quests: vec![tomes, lodgok], ..Default::default() };
        let x = ctx(1);
        let mut b = Book::default();
        b.refresh(&c, &x, &ids);
        let done = |out: &[Outcome]| out.iter().filter(|o| matches!(o, Outcome::Completed { .. })).count();
        let out = b.apply(&c, &x, &Ev::Deliver { item: "Moonstone".into(), qty: 1, commission: "commission_11".into() });
        if crate::quests::commissions::deliver_to_order() {
            assert_eq!(done(&out), 1, "{out:?}");
            let out = b.apply(&c, &x, &Ev::Deliver { item: "Moonstone".into(), qty: 1, commission: "commission_goblin_unrest_1".into() });
            assert_eq!(done(&out), 1, "Lodgok's own delivery completes Lodgok's entry: {out:?}");
        } else {
            assert_eq!(done(&out), 2, "rc154: both");
        }
    }

    #[test]
    fn daily_counts_only_matching_kills_and_expires_next_day() {
        let c = cat();
        let mut b = Book::default();
        let x = ctx(1);
        let offered = Book::offered(&c, &x, "Gryffindor", 3, 0, 0);
        b.refresh(&c, &x, &offered);
        let inst = inst_id("d_gob", &day_period(x.now));
        assert_eq!(b.entries[&inst].state, QuestState::Active);
        // A goblin in Hogwarts or a spider doesn't count.
        b.apply(&c, &x, &Ev::Defeat { family: "goblin".into(), enemy: "g".into(), named: false, area: Area::Hogwarts });
        b.apply(&c, &x, &Ev::Defeat { family: "spider".into(), enemy: "s".into(), named: false, area: Area::Overland });
        assert_eq!(b.entries[&inst].counts, vec![0]);
        b.apply(&c, &x, &goblin());
        b.apply(&c, &x, &goblin());
        assert_eq!(b.entries[&inst].counts, vec![2]);
        let tomorrow = Ctx { now: x.now + 86_400, ..x };
        let out = b.refresh(&c, &tomorrow, &Book::offered(&c, &tomorrow, "Gryffindor", 3, 0, 0));
        assert!(out.contains(&Outcome::Expired { inst: inst.clone() }));
        assert!(out.contains(&Outcome::Started { inst: inst_id("d_gob", &day_period(tomorrow.now)) }));
    }

    #[test]
    fn challenge_tiers_and_collection_milestones_claim_once() {
        let c = cat();
        let mut b = Book::default();
        let x = ctx(1);
        b.apply(&c, &x, &goblin());
        let out = b.apply(&c, &x, &goblin());
        assert!(out.contains(&Outcome::Tier { challenge: "FGC_Defeat_Goblins".into(), tier: 0 }));
        assert_eq!(b.tier_of(&c.challenges[0]), (1, 2));
        assert!(!b.apply(&c, &x, &goblin()).iter().any(|o| matches!(o, Outcome::Tier { .. })));
        for _ in 0..2 {
            b.apply(&c, &x, &Ev::Collect { kind: "field_guide_page".into(), area: Area::Hogsmeade });
        }
        assert!(b.claimed.contains("pages#1"));
        assert_eq!(b.counter("page:hogsmeade"), 2);
        // Distinct enemies, not kills.
        assert_eq!(b.counter("uniq:seen:enemy:"), 1);
    }

    #[test]
    fn year_and_accept_rules() {
        let c = cat();
        let mut b = Book::default();
        let offered = Book::offered(&c, &ctx(1), "Hufflepuff", 3, 0, 0);
        b.refresh(&c, &ctx(1), &offered);
        assert!(!b.entries.contains_key("onai"));
        assert_eq!(b.lock_reason(&c, c.quest("onai").unwrap(), &ctx(1)).as_deref(), Some("Year 3 and above"));
        b.refresh(&c, &ctx(3), &offered);
        assert_eq!(b.entries["onai"].state, QuestState::Available);
        // Not active yet: a Depulso hit doesn't count.
        let hit = Ev::Spell { spell: "Depulso".into(), target: Target::Enemy };
        b.apply(&c, &ctx(3), &hit);
        assert_eq!(b.entries["onai"].counts, vec![0]);
        assert!(b.accept("onai").is_some());
        b.apply(&c, &ctx(3), &hit);
        assert!(b.abandon(&c, "onai"));
        assert_eq!(b.entries["onai"].counts, vec![1], "abandoning keeps progress");
        assert!(!b.abandon(&c, "tour"), "auto quests can't be abandoned");
    }

    /// rc80: castle interiors (`hwi_*`) are the castle for "in the castle" goals.
    #[test]
    fn castle_interiors_are_hogwarts() {
        if std::env::var_os("OPENHL_CASTLE_INTERIOR_AREA").is_some() {
            return;
        }
        assert_eq!(Area::of_region(Some("hwi_greathall_int"), false), Area::Hogwarts);
        assert_eq!(Area::of_region(Some("hw_grounds"), false), Area::Hogwarts);
        assert_eq!(Area::of_region(Some("hm_village"), false), Area::Hogsmeade);
        assert_eq!(Area::of_region(Some("olf_hn_bc"), false), Area::Overland);
        assert_eq!(Area::of_region(Some("hwi_greathall_int"), true), Area::Dungeon);
    }

    #[test]
    fn picks_are_stable_and_distinct() {
        let pool: Vec<String> = (0..10).map(|i| format!("q{i}")).collect();
        let a = pick(&pool, 3, "7:d100");
        assert_eq!(a, pick(&pool, 3, "7:d100"));
        assert_eq!(a.iter().collect::<BTreeSet<_>>().len(), 3);
        assert_ne!(a, pick(&pool, 3, "7:d101"));
        assert_eq!(resets_in(Repeat::Daily, 86_400 * 5 + 100), Some(86_300));
        // 1970-01-05 was a Monday.
        assert_eq!(resets_in(Repeat::Weekly, 4 * 86_400), Some(7 * 86_400));
    }

    #[test]
    fn rewards_never_carry_xp_or_knowledge() {
        // The two-track rule is structural: a reward's label is all there is to it.
        for r in [Reward::Gold(5), Reward::HousePoints(10), Reward::Title("Archivist".into()), Reward::StudyNote("Charms".into()), Reward::Item("FlooPowder".into(), 2)] {
            let l = r.label().to_ascii_lowercase();
            assert!(!l.contains("xp") && !l.contains("knowledge"), "{l}");
        }
        assert_eq!(Reward::Item("FlooPowder".into(), 2).label(), "Floo Powder x2");
    }
}
