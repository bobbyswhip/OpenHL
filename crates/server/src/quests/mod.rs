//! Quests, tasks, achievements and collections: the role-play loop (docs/design/rp-loop.md).
//!
//! Server-authoritative and persisted per character (`store::quests`, migration 8). The pure
//! engine is [`model`]; the content is built from HL's data ([`content`]); events come from what
//! the server already resolves ([`feed`]); "never lost" guidance is [`guide`]; server-wide
//! events are [`happenings`].
//!
//! **Plugin shape.** The WASM plugin API (WIT 0.1, frozen) has no events for kills, chests,
//! lessons or Floo, and no host calls for house points or titles, so this is a core module
//! behind [`QuestService`] (the service a first-party `openhl-quests` plugin would provide once
//! WIT 0.2 lands, docs/design/plugins.md §26). Everything tunable is a `quests.*` property
//! (docs/properties/quests.md); `OPENHL_QUESTS=0` or `quests.enabled = false` turns it off.
//!
//! **Two-track rule.** Rewards are Galleons, HL items (cosmetics), Floo Powder, house points,
//! titles and study notes. Never combat XP, never Knowledge points (a study note pays out at
//! the player's next lesson, so classes stay the source of Knowledge).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

// Economy Stage E: the shopkeepers' commissions (docs/design/economy.md §7.2).
pub mod commissions;
pub mod content;
// Fun pass 2: the professors' store cupboards (Years 1-2's assignment-critical items).
pub mod cupboard;
// Guidance pass (fun-review backlog 1): "What next?" knows the economy.
pub mod econ_hints;
pub mod feed;
pub mod guide;
pub mod happenings;
// Lore-loop §10: Ancient Magic hotspots (owner gate Q1, `hotspots.enabled`, off by default).
pub mod hotspots;
// Lore-loop §6: Isidora's papers and the Keepers' trail.
pub mod isidora;
pub mod model;
// Castle requests: named staff ask for goods among the daily tasks.
pub mod requests;

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, mpsc},
};

use avian3d::prelude::*;
use bevy::{ecs::system::SystemParam, prelude::*};
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    appearance::House,
    enemy::Creature,
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::*,
};

use self::{
    feed::GameBus,
    guide::{GuideWorld, Me},
    model::*,
};
use crate::{
    ClientInfo, ServerPlayer, ServerSettings,
    persist::Persisted,
    school::{Student, house::HouseLedger},
    store::{
        Store,
        quests::{QuestOp, QuestRow, QuestSave},
        school::SchoolOp,
    },
};

pub use feed::emit;

/// This module's tunables as `quests.*` properties (docs/properties/quests.md).
pub mod tuning {
    shared::tunables! {
        prefix = "quests";
        /// Quests, tasks, achievements and collections at all (the server side of `OPENHL_QUESTS=0`; read at startup).
        #[prop(reload = Restart)]
        pub static ENABLED: bool = true;
        /// Daily tasks offered to each player per real (UTC) day.
        #[prop(min = 0.0, max = 8.0)]
        pub static DAILIES: u32 = 3;
        /// Weekly tasks offered to each player per real (UTC, Monday) week.
        #[prop(min = 0.0, max = 6.0)]
        pub static WEEKLIES: u32 = 2;
        /// House board tasks per week (the same for the whole house).
        #[prop(min = 0.0, max = 6.0)]
        pub static HOUSE_BOARD: u32 = 3;
        /// The most of a day's tasks that are castle requests (goods handed to a member of staff); the rest ask for
        /// nothing in the bag. 0: no requests.
        #[prop(min = 0.0, max = 8.0)]
        pub static DAILY_REQUESTS: u32 = 1;
        /// How close to a request's HL location (or inside its volume) a student hands the goods in (m).
        #[prop(unit = "m", min = 1.0, max = 100.0)]
        pub static REQUEST_M: f32 = 15.0;
        /// By-product pass: kept beasts' by-products the Beasts classroom's standing order takes from a Year 3+ student
        /// a week (any mix of `quests.standing_items`). 100: with one keeper of four beasts in ten students, the world
        /// takes what kept beasts grow (`economy::sim_byproducts`). 0: no standing order.
        #[prop(min = 0.0, max = 1000.0, reload = Restart)]
        pub static STANDING_UNITS: u32 = 100;
        /// House points the standing order pays when a week's units are in. Never Galleons.
        #[prop(min = 0.0, max = 100.0, reload = Restart)]
        pub static STANDING_HP: u32 = 15;
        /// The by-products the standing order takes (HL item ids): every kept beast's.
        #[prop(reload = Restart)]
        pub static STANDING_ITEMS: Vec<String> = [
            "Mooncalf_Byproduct",
            "Puffskein_Byproduct",
            "Kneazle_Byproduct",
            "Niffler_Byproduct",
            "Fwooper_Byproduct",
            "Jobberknoll_Byproduct",
            "Diricawl_Byproduct",
            "Hippogriff_Byproduct",
            "Graphorn_Byproduct",
            "Toad_Byproduct",
            "Unicorn_Byproduct",
            "Thestral_Byproduct",
        ]
        .map(str::to_owned)
        .to_vec();
        /// Fight-drop pass: fight drops the Potions classroom's standing order takes from every student a week (any mix of
        /// `quests.stores_items`). Fighters drop far more than brewing and the orders take (`economy::sim_drops`); this
        /// gives every other student a reason to buy them. 0: no such order.
        #[prop(min = 0.0, max = 1000.0, reload = Restart)]
        pub static STORES_UNITS: u32 = 100;
        /// House points the Potions classroom's standing order pays when a week's units are in. Never Galleons.
        #[prop(min = 0.0, max = 100.0, reload = Restart)]
        pub static STORES_HP: u32 = 15;
        /// The fight drops the Potions classroom's standing order takes (HL item ids).
        #[prop(reload = Restart)]
        pub static STORES_ITEMS: Vec<String> = ["Spider_Fang", "Wolf_Byproduct", "TrollMucus", "Dugbog_Pellet", "StenchOfTheDead"].map(str::to_owned).to_vec();
        /// The same two players' knock-outs count as a duel win for quests at most once per this long (s).
        #[prop(unit = "s", min = 0.0)]
        pub static DUEL_REPEAT_S: f32 = 3600.0;
        /// How often the tracked objective and its waypoint are re-sent while they change (s).
        #[prop(unit = "s", min = 0.2)]
        pub static TRACK_EVERY_S: f32 = 1.0;
        /// How often the "What should I do next?" list is rebuilt (s).
        #[prop(unit = "s", min = 1.0)]
        pub static SUGGEST_EVERY_S: f32 = 5.0;
        /// Server-wide happenings (Duelling Club Hour, incursions, the Field Guide Hunt) rotate.
        #[prop()]
        pub static HAPPENINGS: bool = true;
        /// A new happening starts this long after the last one started (real s).
        #[prop(unit = "s", min = 60.0)]
        pub static HAPPENING_EVERY_S: f32 = 1800.0;
        /// A happening lasts this long (real s).
        #[prop(unit = "s", min = 30.0)]
        pub static HAPPENING_LEN_S: f32 = 600.0;
        /// An incursion's shared goal (kills by everyone online); with `quests.incursion_goal_per_player` the most it asks.
        #[prop(min = 1.0)]
        pub static INCURSION_GOAL: u32 = 30;
        /// rc114: kills an incursion's goal asks of each student who joins it (one kill joins): the goal is this x the
        /// students who joined, up to `quests.incursion_goal` (0: the fixed `quests.incursion_goal`, as before rc114).
        /// 4 is what a solo Year 4 killed in an incursion's 10 minutes (rc109).
        #[prop(min = 0.0)]
        pub static INCURSION_GOAL_PER_PLAYER: u32 = 4;
        /// rc114: the share of `quests.happening_goal_gold` a scaled incursion goal pays each student who joined it, the
        /// same at every group size (`quests.incursion_goal_per_player` 0: the whole of it). 0.25 keeps a student who
        /// reaches every goal at the gold the economy gates assume (2 goals' worth a 4-hour day).
        #[prop(min = 0.0, max = 1.0)]
        pub static INCURSION_GOAL_GOLD_SHARE: f32 = 0.25;
        /// Galleons a reached happening goal (an incursion's) pays everyone who joined it (0: house points only).
        #[prop(min = 0.0)]
        pub static HAPPENING_GOAL_GOLD: u32 = 40;
        /// The most happening goals an account is paid galleons for a real (UTC) day, every character together
        /// (`OPENHL_HAPPENING_GOAL_PER_ACCOUNT=0`: each character, as rc107 counted); the house points still pay
        /// (0 = no cap). Counted in the economy's day book, so a relog or a restart does not reset it. rc147: 2 (was 0,
        /// the only gold source with no daily bound; set 0 to restore).
        #[prop(min = 0.0)]
        pub static HAPPENING_GOAL_DAILY_MAX: u32 = 2;
        /// Economy Stage A (docs/design/economy.md §1.3): an HL challenge tier with no gear reward pays
        /// this × (tier + 1) galleons (`OPENHL_ECON_CHALLENGE_GOLD=0`: 50, as before; read at startup).
        #[prop(min = 0.0, reload = Restart)]
        pub static CHALLENGE_GOLD_PER_TIER: u32 = 20;
        /// rc123: scales the Galleons of the one-time quests (the starter chain, side errands, professor assignments;
        /// not dailies, weeklies, happenings, challenges, collections, house points or items), rounded, at least 1 g
        /// where the quest pays any (0: none). 1 = the hand-written amounts; 0.5 = half (owner, rc124). Read at startup.
        #[prop(min = 0.0, max = 4.0, reload = Restart)]
        pub static ONE_TIME_GOLD_SCALE: f32 = 0.5;
        /// Scales the Galleons of the daily, weekly and house tasks (the gold a returning student earns every week),
        /// rounded, at least 1 g where the task pays any (0: none). 1 = the hand-written amounts; rc140: 0.6 (was 1;
        /// set 1 to restore). Read at startup.
        #[prop(min = 0.0, max = 4.0, reload = Restart)]
        pub static REPEAT_GOLD_SCALE: f32 = 0.6;
        /// Players this close hear about a quest or challenge someone completes (m; 0 = off).
        #[prop(unit = "m", min = 0.0)]
        pub static NEARBY_NOTICE_M: f32 = 60.0;
        /// Found collectibles mark the HL points within this of the finder as found (the waypoint skips them) (m).
        #[prop(unit = "m", min = 1.0)]
        pub static FOUND_MARK_M: f32 = 8.0;
        /// The dungeons a Year 1's dungeon waypoints point at (comma-separated world keys): T1 dungeons with a chest a
        /// Year 1 walks to (rc80) whose HL entrance (`DungeonEntrances.ReqSpell*`) asks for no spell beyond Year 1's.
        /// rc82: Castle_Dungeon_1 (HL: Alohomora, Depulso, Revelio, Confringo, Accio; the Goblin Chieftain) and
        /// Castle_Dungeon_10 (HL: Glacius, Incendio, Arresto Momentum, Accio; 4.4 km north) are HL's later dungeons, and a
        /// solo Year 1 was knocked out in both. Empty: every open T1.
        #[prop()]
        pub static FIRST_DUNGEONS: String = "Castle_Dungeon_19,OneEyedWitch_Dungeon".to_owned();
    }
}
pub use tuning::*;

pub fn enabled() -> bool {
    std::env::var("OPENHL_QUESTS").as_deref() != Ok("0") && ENABLED.get()
}

/// The service a plugin would see (docs/design/plugins.md §8.5): what other systems and a future
/// `openhl-quests` plugin may ask of the quest engine.
pub trait QuestService {
    /// Feeds an observed game event for a player.
    fn emit(&self, player: Entity, ev: Ev);
    /// The catalog (definitions, challenges, collections).
    fn catalog(&self) -> &Catalog;
}

/// The running catalog plus engine-wide state.
#[derive(Resource)]
pub struct Quests {
    pub catalog: Catalog,
    pub bus: Arc<GameBus>,
    /// The game DB path (for the catalog rebuild once world facts are in).
    db: Option<std::path::PathBuf>,
    /// Built from the live world (collectible totals...) once its resources exist.
    built_with_facts: bool,
    /// HL's English dictionary (fills `Txt::en` from HL's own text), when the install is open.
    loc: Option<Mutex<mpsc::Receiver<std::collections::HashMap<String, String>>>>,
    /// rc124: today's commissions (definition ids) that are full: off everyone's quest screen (`commissions::tick_board`).
    pub filled: std::collections::HashSet<String>,
}

#[cfg(test)]
impl Quests {
    /// Tests: a running catalog with no game DB.
    pub fn for_test(catalog: Catalog) -> Self {
        Quests { catalog, bus: Arc::new(GameBus::default()), db: None, built_with_facts: true, loc: None, filled: default() }
    }
}

impl QuestService for Quests {
    fn emit(&self, player: Entity, ev: Ev) {
        self.bus.push(player, ev);
    }
    fn catalog(&self) -> &Catalog {
        &self.catalog
    }
}

/// Console lines for this module (`/quest ...`).
static CMDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn push_command(line: String) {
    if let Ok(mut c) = CMDS.lock() {
        c.push(line);
    }
}

/// On a player entity: their quest book.
#[derive(Component)]
pub struct Quester {
    pub book: Book,
    ids: Option<(i64, i64)>,
    pub loaded: bool,
    full_sync: bool,
    changed: BTreeSet<String>,
    last_track: Option<QuestTrack>,
    next_track: f32,
    next_suggest: f32,
    pub suggestions: Vec<Suggestion>,
    meta_dirty: bool,
    /// A pending load of a persisted book.
    deleted: Vec<String>,
    /// rc149: a quest just accepted, tracked at the next sync unless its step must wait ([`accept_waits`]).
    accepted: Option<String>,
    /// rc168-gather: a harvest step just completed; the sell lead takes the tracker until its goods are sold.
    sell_after_harvest: bool,
}

impl Quester {
    pub(crate) fn new(ids: Option<(i64, i64)>) -> Self {
        Quester { book: Book::default(), ids, loaded: ids.is_none(), full_sync: true, changed: BTreeSet::new(), last_track: None, next_track: 0.0, next_suggest: 0.0, suggestions: vec![], meta_dirty: false, deleted: vec![], accepted: None, sell_after_harvest: false }
    }

    /// Lore-loop §7: a role's title (`school::prefects`): `on` wears it, `off` takes it off if worn. The
    /// student's `titles` must hold it for the nameplate to show it.
    pub fn wear_role_title(&mut self, title: &str, on: bool) {
        let worn = self.book.title.as_deref() == Some(title);
        if on == worn {
            return;
        }
        self.book.title = on.then(|| title.to_owned());
        self.meta_dirty = true;
        self.full_sync = true;
    }
}

#[derive(Component)]
struct QuesterLoad(Mutex<mpsc::Receiver<Result<QuestSave, String>>>);

pub struct QuestsPlugin {
    pub db: Option<std::path::PathBuf>,
    pub provider: Option<Arc<hlassets::provider::Provider>>,
}

impl Plugin for QuestsPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("quests: off (OPENHL_QUESTS=0 / quests.enabled = false)");
            return;
        }
        let (catalog, notes) = content::build(self.db.as_deref(), &content::WorldFacts::default());
        for n in notes {
            warn!("quests: {n}");
        }
        let loc = self.provider.clone().map(|p| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                if let Ok(d) = hlassets::decode::loc::load(&p, "enus") {
                    let _ = tx.send(d.map);
                }
            });
            Mutex::new(rx)
        });
        let bus = Arc::new(GameBus::default());
        app.insert_resource(Quests { catalog, bus, db: self.db.clone(), built_with_facts: false, loc, filled: default() })
            .init_resource::<GameBus>()
            .init_resource::<feed::FeedState>()
            .init_resource::<feed::WatchedPlaces>()
            .init_resource::<happenings::Happenings>()
            .init_resource::<econ_hints::OwlCounts>()
            // feed_hooks reads these; gathering/inventory only register them with HL's game data
            // (a `--flat` server has none). add_message is idempotent.
            .add_message::<crate::gathering::CaptureOutcome>()
            .add_message::<crate::inventory::PotionUsed>()
            // Economy Stage E: the commission board and the market events.
            .add_plugins(commissions::CommissionsPlugin)
            .add_plugins(cupboard::CupboardPlugin)
            .add_plugins(isidora::IsidoraPlugin)
            .add_plugins(hotspots::HotspotsPlugin { db: self.db.clone() })
            .add_systems(
                Update,
                (
                    (finish_catalog, begin_load, poll_loads).chain(),
                    (feed::feed_hooks, feed::feed_presence),
                    process,
                    receive_actions,
                    requests::hand_in,
                    tick_happenings,
                    (econ_hints::count_owls, econ_hints::gather),
                    send_syncs,
                    console,
                )
                    .chain()
                    .after(crate::persist::apply_restore),
            );
        app.add_systems(Update, feed::feed_hits.after(crate::combat::HitGate).before(crate::combat::HitApply))
            .add_systems(FixedUpdate, feed::feed_hits.after(crate::combat::HitGate).before(crate::combat::HitApply))
            .add_systems(FixedPostUpdate, feed::feed_hits.after(crate::combat::HitGate).before(crate::combat::HitApply));
    }
}

/// Once the world's resources exist: rebuild the catalog with this world's totals and waypoints,
/// fill HL's English text, and list the HL places the objectives watch.
fn finish_catalog(
    mut q: ResMut<Quests>,
    mut watched: ResMut<feed::WatchedPlaces>,
    school: Option<Res<crate::school::SchoolData>>,
    collectibles: Option<Res<crate::collectibles::CollectibleDb>>,
    floo: Option<Res<crate::floo::FlooPoints>>,
    dungeons: Option<Res<crate::dungeons::DungeonPoints>>,
    objects: Option<Res<crate::collectibles::WorldObjects>>,
    isidora: Option<ResMut<isidora::Texts>>,
    hotspots: Option<Res<hotspots::Hotspots>>,
    gear_cat: Option<Res<crate::inventory::GearCatalog>>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
) {
    if !q.built_with_facts {
        q.built_with_facts = true;
        let mut f = content::WorldFacts::default();
        if let Some(c) = collectibles.as_deref() {
            for p in &c.collectibles {
                *f.collectibles.entry(p.kind.wire().to_owned()).or_insert(0) += 1;
            }
            // Merlin Trials: the server's confirmed trial points plus the shared-state trials.
            f.trials = c.trials.len() as u32;
        }
        let _ = objects;
        f.hotspots = hotspots.as_deref().map_or(0, |h| h.0.len() as u32);
        f.floo = floo.as_deref().map_or(0, |p| p.0.len() as u32);
        f.dungeons = dungeons.as_deref().map_or(0, |d| d.0.iter().filter(|m| !m.is_exit).map(|m| m.world_key.as_str()).collect::<std::collections::HashSet<_>>().len() as u32);
        if let Some(s) = school.as_deref() {
            for p in &s.places {
                f.places.insert(p.id.clone(), p.feet);
            }
            for c in &s.classes {
                if let Some(p) = s.places.get(c.place) {
                    f.classrooms.entry(c.subject.key().to_owned()).or_insert(p.feet);
                }
            }
        }
        let (catalog, _) = content::build(q.db.as_deref(), &f);
        info!(
            "quests: {} quests ({} starter, {} assignments, {} side, {} daily / {} weekly / {} house-board tasks), {} HL challenges ({} trackable), {} collections; {} Field Guide pages, {} Floo Flames, {} dungeons in this world",
            catalog.quests.len(),
            catalog.quests.iter().filter(|d| d.kind == QuestKind::Starter).count(),
            catalog.quests.iter().filter(|d| d.kind == QuestKind::Assignment).count(),
            catalog.quests.iter().filter(|d| d.kind == QuestKind::Side).count(),
            catalog.daily_pool.len(),
            catalog.weekly_pool.len(),
            catalog.house_pool.len(),
            catalog.challenges.len(),
            catalog.challenges.iter().filter(|c| c.unavailable.is_none()).count(),
            catalog.collections.len(),
            f.collectibles.get("field_guide_page").copied().unwrap_or(0),
            f.floo,
            f.dungeons,
        );
        q.catalog = catalog;
        if let Some(s) = school.as_deref() {
            let mut ids: BTreeSet<&str> = BTreeSet::new();
            for d in &q.catalog.quests {
                for o in &d.objectives {
                    if let Matcher::Place(p) = &o.matcher {
                        ids.extend(p.iter().map(String::as_str));
                    }
                }
            }
            watched.0 = ids.iter().filter_map(|i| s.ix.get(*i).copied()).collect();
            watched.0.extend(s.common_rooms.iter().flatten().copied());
        }
    }
    // HL's English text for every keyed string, once the dictionary is in.
    let got = q.loc.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok()));
    if let Some(dict) = got {
        q.loc = None;
        // Lore-loop §6: Isidora's papers and the trail's place titles, kept for the letters.
        if let Some(mut t) = isidora {
            *t = isidora::Texts::capture(&dict);
        }
        let fill = |t: &mut Txt| {
            if let Some(s) = (!t.key.is_empty()).then(|| dict.get(&t.key)).flatten().filter(|s| !s.trim().is_empty()) {
                t.en = clean_hl_text(s);
            }
        };
        let mut n = 0;
        let cat = &mut q.catalog;
        for d in &mut cat.quests {
            fill(&mut d.title);
            fill(&mut d.desc);
            n += 1;
        }
        for c in &mut cat.challenges {
            fill(&mut c.title);
            fill(&mut c.desc);
            for t in &mut c.tiers {
                fill(&mut t.1);
            }
        }
        for c in &mut cat.collections {
            fill(&mut c.title);
        }
        info!("quests: HL's English text applied ({n} quests, {} challenges)", cat.challenges.len());
        // rc167: HL's gear names for every label, and fixed gear rewards held to their tier's ceiling.
        let names = crate::gear::Names::from_dict(&dict);
        if let Some(gc) = gear_cat.as_deref().filter(|_| crate::gear::ROLLS.get()) {
            let swapped = fixed_rewards_within_ceiling(cat, gc, &names, crate::gear::FIXED_TIER.get() as u8);
            info!("quests: {swapped} fixed gear reward(s) swapped to a piece within gear.fixed_tier");
        }
        crate::gear::set_names(names);
        // HL's item names (the bag's) for every label the server writes, and the requests' lines re-read with them.
        if let Some(items) = items.as_deref() {
            let n = model::set_item_names(items.ids(), &dict);
            requests::relabel(&mut q.catalog);
            info!("quests: HL's names for {n} items");
        }
    }
}

/// rc167: every quest and challenge gear reward above tier `t`'s ceiling (or named after a rarity) becomes a same-slot
/// HL piece within it (`gear::within_ceiling`: the same piece every time). Returns how many changed.
pub(crate) fn fixed_rewards_within_ceiling(cat: &mut model::Catalog, gc: &crate::inventory::GearCatalog, names: &crate::gear::Names, t: u8) -> usize {
    let mut n = 0;
    let rewards = cat.quests.iter_mut().flat_map(|d| d.rewards.iter_mut()).chain(cat.challenges.iter_mut().flat_map(|c| c.tiers.iter_mut().flat_map(|t| t.2.iter_mut())));
    for r in rewards {
        if let Reward::Item(id, _) = r
            && gc.slot_of(id).is_some()
        {
            let new = crate::gear::within_ceiling(gc, Some(names), id, t);
            if new != *id {
                info!("quests: fixed reward {id} -> {new}");
                *id = new;
                n += 1;
            }
        }
    }
    n
}

/// HL's dictionary text: drop its rich-text tags and the odd stray encoding byte.
fn clean_hl_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            '\u{fffd}' => out.push('\''),
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_owned()
}

fn begin_load(mut commands: Commands, store: Option<Res<Store>>, new: Query<(Entity, Option<&Persisted>), Added<ServerPlayer>>) {
    for (e, persisted) in &new {
        let ids = persisted.map(|p| (p.account_id, p.character_id));
        commands.entity(e).insert(Quester::new(ids));
        if let (Some(store), Some((_, c))) = (store.as_deref(), ids) {
            let rx = store.call(move |r| r.load_quests(c).map_err(|e| format!("{e:#}")));
            commands.entity(e).insert(QuesterLoad(Mutex::new(rx)));
        }
    }
}

/// A store save → a book (with the backfill from before quests existed).
pub fn book_from_save(s: QuestSave) -> Book {
    let mut b = Book::default();
    for r in s.rows {
        let state = match r.state.as_str() {
            "active" => QuestState::Active,
            "completed" => QuestState::Completed,
            _ => QuestState::Available,
        };
        let counts = r.counts.split(',').filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
        b.entries.insert(r.inst, Entry { def: r.def, period: r.period, state, counts, completed_at: r.completed_at });
    }
    for (k, v) in s.counters {
        if let Some(c) = k.strip_prefix("claim:") {
            b.claimed.insert(c.to_owned());
        } else {
            b.counters.insert(k, v.max(0) as u64);
        }
    }
    let mut backfill = |k: String, v: u64| {
        let cur = b.counters.entry(k.clone()).or_insert(0);
        if v > *cur {
            *cur = v;
            b.counters_dirty.insert(k);
        }
    };
    for (kind, n) in s.collectibles {
        backfill(format!("col:{kind}"), n.max(0) as u64);
    }
    for f in s.floo {
        backfill(format!("seen:floo:{f}"), 1);
    }
    backfill("keys".into(), s.keys.max(0) as u64);
    backfill("tokens".into(), s.tokens.max(0) as u64);
    b.tracked = s.tracked;
    b.title = s.title;
    b
}

fn poll_loads(mut commands: Commands, mut q: Query<(Entity, &PlayerName, &QuesterLoad, &mut Quester)>) {
    for (e, name, load, mut qs) in &mut q {
        let got = load.0.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
        match got {
            Ok(Ok(save)) => {
                qs.book = book_from_save(save);
                qs.loaded = true;
                qs.full_sync = true;
                info!("quests: {} — {} quest row(s), {} counter(s), {} claim(s)", name.0, qs.book.entries.len(), qs.book.counters.len(), qs.book.claimed.len());
                commands.entity(e).remove::<QuesterLoad>();
            }
            Ok(Err(err)) => {
                error!("quests: {}'s book failed to load ({err}); playing unsaved until next login", name.0);
                qs.ids = None;
                qs.loaded = true;
                commands.entity(e).remove::<QuesterLoad>();
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                qs.loaded = true;
                commands.entity(e).remove::<QuesterLoad>();
            }
        }
    }
}

/// The player's common room location id (HL's `HOG_<House>_CommonRoom`).
fn own_room_id<'a>(school: Option<&'a crate::school::SchoolData>, house: House) -> Option<&'a str> {
    let s = school?;
    s.common_rooms[house as usize].and_then(|i| s.places.get(i)).map(|p| p.id.as_str())
}

/// The world facts the guide reads, as one system parameter.
#[derive(SystemParam)]
pub struct GuideRes<'w, 's> {
    school: Option<Res<'w, crate::school::SchoolData>>,
    settings: Option<Res<'w, crate::school::SchoolSettings>>,
    clock: Option<Res<'w, crate::clock::GameClock>>,
    collectibles: Option<Res<'w, crate::collectibles::CollectibleDb>>,
    floo: Option<Res<'w, crate::floo::FlooPoints>>,
    dungeons: Option<Res<'w, crate::dungeons::DungeonPoints>>,
    keys: Option<Res<'w, crate::flykeys::FlyingKeys>>,
    happenings: Res<'w, happenings::Happenings>,
    isidora: Option<Res<'w, isidora::Texts>>,
    hotspots: Option<Res<'w, hotspots::Hotspots>>,
    tale: Option<Res<'w, crate::tale::Tale>>,
    creatures: Query<'w, 's, (&'static Position, &'static Creature, Option<&'static PlayerWorld>, Option<&'static shared::combat::Vitals>, Option<&'static crate::enemies::EnemyBrain>)>,
    enemies: Option<Res<'w, crate::enemies::Enemies>>,
    lessons: Option<Res<'w, crate::school::lessons::Lessons>>,
    dworlds: Option<Res<'w, crate::dungeon_world::DungeonWorlds>>,
    // rc168-gather: harvest nodes and stations for a harvest / brew step's marker.
    places: Option<Res<'w, crate::gathering::Placements>>,
    node_stock: Option<Res<'w, crate::gathering::NodeStock>>,
    node_rules: Option<Res<'w, crate::gathering::NodeRules>>,
}

impl GuideRes<'_, '_> {
    fn world(&self) -> GuideWorld<'_> {
        GuideWorld {
            school: self.school.as_deref(),
            clock: self.clock.as_deref().map(|c| (c.day, c.hhmm())),
            days: self.clock.as_deref().map_or(0, |c| c.days),
            curfew: self.settings.as_deref().map_or((2230, 600), |s| s.curfew),
            collectibles: self.collectibles.as_deref(),
            floo: self.floo.as_deref(),
            dungeons: self.dungeons.as_deref(),
            creatures: self
                .creatures
                .iter()
                .filter(|(p, c, w, v, b)| c.hostile && w.is_none_or(|w| crate::dungeons::in_overland(w)) && v.is_none_or(|v| v.hp > 0.0) && !guide::sunk(p.0, b.map(|b| b.home())))
                .map(|(p, c, ..)| (p.0, feed::family_of(&c.kind, &c.def)))
                .collect(),
            foes: if guide::dormant_foes() { self.enemies.as_deref().map(|e| e.overland_groups().map(|(p, id, kind, health, wake)| (p, feed::family_of(kind, id), health, wake)).collect()).unwrap_or_default() } else { vec![] },
            respawns: if guide::dormant_foes() && guide::near_foes() { self.enemies.as_deref().map(|e| e.overland_respawns().map(|(p, id, kind)| (p, feed::family_of(kind, id))).collect()).unwrap_or_default() } else { vec![] },
            keys: if guide::key_waypoint() { self.keys.as_deref().map(|k| k.waiting().collect()).unwrap_or_default() } else { vec![] },
            chasing: None,
            lessons: self.lessons.as_deref(),
            happening: self.happenings.current.as_ref().map(|r| (r.kind.title(), None)),
            isidora: self.isidora.as_deref(),
            hotspots: self.hotspots.as_deref(),
            tale: self.tale.as_deref().and_then(|t| t.guide_line()),
            students: 0,
            nodes: match (self.places.as_deref(), self.node_stock.as_deref()) {
                (Some(places), Some(stock)) => Some(crate::gathering::NodeGuide { places, stock, rules: self.node_rules.as_deref().copied().unwrap_or_else(crate::gathering::NodeRules::env), now: crate::store::now() }),
                _ => None,
            },
        }
    }
    fn chest(&self, house: House) -> Option<Vec3> {
        self.keys.as_deref().and_then(|k| k.house_chest(house))
    }
    /// rc149: in dungeon `world`, the chests `looters` (account, character) can still open.
    fn dungeon_chests(&self, world: Option<&PlayerWorld>, looters: [u64; 2]) -> Vec<Vec3> {
        match (world, self.dworlds.as_deref()) {
            (Some(PlayerWorld::Dungeon(k)), Some(d)) if guide::dungeon_chests() => d.open_chests(k, &looters),
            _ => vec![],
        }
    }
}

/// Everything rewards and notices write to.
#[derive(SystemParam)]
pub struct Effects<'w, 's> {
    store: Option<Res<'w, Store>>,
    ledger: Option<ResMut<'w, HouseLedger>>,
    chests: MessageWriter<'w, crate::persist::ChestClaimed>,
    notices: Query<'w, 's, &'static mut MessageSender<QuestNotice>, With<ClientOf>>,
    /// Economy integrity: the account's one-time claims (quest gold once per account).
    accounts: Query<'w, 's, &'static mut crate::economy::AccountChests>,
}

fn notice(fx: &mut Effects, link: Entity, n: QuestNotice) {
    if let Ok(mut tx) = fx.notices.get_mut(link) {
        tx.send::<ReliableChannel>(n);
    }
}

/// Pays `rewards` (`claim`: the idempotency id, e.g. `quest:daily_page@d20123`).
fn pay(fx: &mut Effects, player: Entity, student: Option<&mut Student>, rewards: &[Reward], claim: &str, reason: &str) -> Vec<String> {
    pay_as(fx, player, student, rewards, claim, reason, false)
}

/// Economy integrity (fun review 2026-10-31): does this one-time claim still pay its galleons? Once
/// per account: a re-rolled or second character gets the items, house points and titles, not the
/// gold (`OPENHL_ECON_ACCOUNT_ONCE=0`: every character). Marks it paid. Unloaded claims fail open.
pub fn gold_once(accounts: Option<&mut crate::economy::AccountChests>, claim: &str, once: bool) -> bool {
    !once || !crate::economy::Switches::env().account_once || accounts.is_none_or(|a| a.coin_once(claim))
}

/// [`pay`]; `once`: the galleons are paid once per account ([`gold_once`]).
fn pay_as(fx: &mut Effects, player: Entity, student: Option<&mut Student>, rewards: &[Reward], claim: &str, reason: &str, once: bool) -> Vec<String> {
    let gold = rewards.iter().any(|r| matches!(r, Reward::Gold(_) | Reward::StudyNote(_)));
    let pays_gold = !gold || gold_once(fx.accounts.get_mut(player).ok().map(|a| a.into_inner()), claim, once);
    if !pays_gold {
        info!("quests: {claim}: galleons withheld (this account was paid for it already)");
    }
    let mut items = vec![];
    let mut ops: Vec<SchoolOp> = vec![];
    let mut labels = vec![];
    let mut student = student;
    for r in rewards {
        match r {
            Reward::Gold(_) if !pays_gold => continue,
            Reward::Gold(n) => items.push(format!("{} x{n}", crate::inventory::LOOT_MONEY_ITEM)),
            Reward::Item(id, n) => items.push(format!("{id} x{n}")),
            Reward::HousePoints(n) => {
                if let (Some(st), Some(ledger)) = (student.as_deref_mut(), fx.ledger.as_deref_mut()) {
                    ops.push(ledger.award(st, *n, reason, claim, format!("{claim}:hp")));
                }
            }
            Reward::Title(t) => {
                if let Some(st) = student.as_deref_mut()
                    && !st.titles.contains(t)
                {
                    st.titles.push(t.clone());
                    ops.push(SchoolOp::Title { id: t.clone() });
                    ops.push(SchoolOp::Ledger { track: "title".into(), delta: 1, source_kind: "quest".into(), source_ref: claim.into(), idem: format!("{claim}:title:{t}") });
                }
            }
            Reward::StudyNote(subject) => {
                if let Some(st) = student.as_deref_mut()
                    && let Some(s) = shared::school::Subject::from_key(subject)
                {
                    if st.notes.len() < shared::school::tuning::MAX_STUDY_NOTES.get() {
                        st.notes.push(s);
                        st.dirty = true;
                        ops.push(st.tomes_op());
                    } else if pays_gold && content::one_time(25) > 0 {
                        // Notes are full: the professor pays in Galleons instead (an assignment's, so scaled).
                        items.push(format!("{} x{}", crate::inventory::LOOT_MONEY_ITEM, content::one_time(25)));
                    }
                }
            }
        }
        labels.push(r.label());
    }
    if !items.is_empty() {
        fx.chests.write(crate::persist::ChestClaimed { player, id: claim.to_owned(), items, tier: crate::gear::FIXED_TIER.get() as u8 });
    }
    if let Some(st) = student
        && !ops.is_empty()
    {
        crate::school::commit(fx.store.as_deref(), st, None, ops);
    }
    labels
}

/// The quest view the client draws.
fn view_of(cat: &Catalog, book: &Book, inst: &str, e: Option<&Entry>, def: &QuestDef, locked: Option<String>, me: &Me, g: &GuideWorld, now: i64) -> QuestView {
    let counts = e.map(|e| e.counts.clone()).unwrap_or_default();
    let state = match (e, &locked) {
        (Some(e), _) => e.state,
        (None, Some(_)) => QuestState::Locked,
        (None, None) => QuestState::Available,
    };
    let active = state == QuestState::Active;
    let first_open = def.objectives.iter().enumerate().find(|(i, o)| counts.get(*i).copied().unwrap_or(0) < o.need).map(|(i, _)| i);
    let objectives = def
        .objectives
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let have = if state == QuestState::Completed { o.need } else { counts.get(i).copied().unwrap_or(0) };
            let at = (active && Some(i) == first_open).then(|| guide::waypoint(&o.matcher, o.at, me, g)).flatten();
            ObjectiveView { text: o.text.clone(), have, need: o.need, at }
        })
        .collect();
    let _ = cat;
    let _ = book;
    QuestView {
        id: inst.to_owned(),
        kind: def.kind,
        state,
        title: def.title.clone(),
        desc: def.desc.clone(),
        giver: def.giver.clone(),
        objectives,
        rewards: def.rewards.iter().map(Reward::label).collect(),
        reward_items: def.rewards.iter().filter_map(|r| if let Reward::Item(i, _) = r { (i != shared::inventory::FLOO_POWDER_ID).then(|| i.clone()) } else { None }).collect(),
        locked,
        tier: None,
        resets_in: resets_in(def.repeat, now),
    }
}

/// Every journal entry for this player: quests (current, completed, locked), today's tasks,
/// challenges and collections.
pub fn journal(cat: &Catalog, book: &Book, me: &Me, g: &GuideWorld, year: u8, now: i64) -> Vec<QuestView> {
    let ctx = Ctx { year, now, character: 0, own_room: None, dungeon: None };
    let mut out = vec![];
    let mut seen_defs = std::collections::HashSet::new();
    for (inst, e) in &book.entries {
        let Some(def) = cat.quest(&e.def) else { continue };
        // Old periods' completed repeatables stay in the store, not in the journal.
        if def.repeat != Repeat::Once && e.period != period_of(def.repeat, now) {
            continue;
        }
        seen_defs.insert(def.id.as_str());
        out.push(view_of(cat, book, inst, Some(e), def, None, me, g, now));
    }
    // Once-quests not open yet: listed, locked, with the reason (never a dead end).
    for def in cat.quests.iter().filter(|d| d.repeat == Repeat::Once && !seen_defs.contains(d.id.as_str())) {
        if let Some(why) = book.lock_reason(cat, def, &ctx) {
            out.push(view_of(cat, book, &def.id, None, def, Some(why), me, g, now));
        }
    }
    for c in &cat.challenges {
        let have = book.counter(&c.counter);
        let (tier, of) = book.tier_of(c);
        let next = c.tiers.get(tier as usize).or(c.tiers.last());
        let objectives = next.map(|(need, text, _)| vec![ObjectiveView { text: text.clone(), have: have.min(*need as u64) as u32, need: *need, at: None }]).unwrap_or_default();
        out.push(QuestView {
            id: c.id.clone(),
            kind: QuestKind::Challenge,
            state: if c.unavailable.is_some() {
                QuestState::Locked
            } else if tier == of {
                QuestState::Completed
            } else {
                QuestState::Active
            },
            title: c.title.clone(),
            desc: c.desc.clone(),
            giver: Some(c.category.clone()),
            objectives,
            rewards: next.map(|t| t.2.iter().map(Reward::label).collect()).unwrap_or_default(),
            reward_items: next.map(|t| t.2.iter().filter_map(|r| if let Reward::Item(i, _) = r { Some(i.clone()) } else { None }).collect()).unwrap_or_default(),
            locked: c.unavailable.clone(),
            tier: Some((tier, of)),
            resets_in: None,
        });
    }
    for c in &cat.collections {
        let have = book.counter(&c.counter).min(c.total as u64) as u32;
        let titles: Vec<String> = c.titles.iter().enumerate().filter_map(|(i, t)| t.as_ref().map(|t| format!("{}%: Title: {t}", 25 * (i + 1)))).collect();
        out.push(QuestView {
            id: c.id.clone(),
            kind: QuestKind::Collection,
            state: if c.total > 0 && have >= c.total { QuestState::Completed } else { QuestState::Active },
            title: c.title.clone(),
            desc: c.desc.clone(),
            giver: None,
            objectives: vec![ObjectiveView { text: c.title.clone(), have, need: c.total.max(1), at: None }],
            rewards: titles,
            reward_items: vec![],
            locked: (c.total == 0).then(|| "none in this world yet".to_owned()),
            tier: None,
            resets_in: None,
        });
    }
    out
}

/// The collection milestone rewards: 25 / 50 / 75 / 100 % pay Galleons and house points, and the
/// definition's title at that step.
fn milestone_rewards(c: &CollectionDef, step: usize) -> Vec<Reward> {
    let mut r = vec![Reward::Gold(25 * (step as u32 + 1)), Reward::HousePoints(2 + step as i32)];
    if let Some(t) = &c.titles[step] {
        r.push(Reward::Title(t.clone()));
    }
    r
}

/// Applies outcomes for one player: rewards, notices (theirs and nearby players'), log lines.
#[allow(clippy::too_many_arguments)]
fn settle(fx: &mut Effects, cat: &Catalog, player: Entity, link: Entity, name: &str, student: Option<&mut Student>, outcomes: &[Outcome], nearby: &[Entity], touring: bool) {
    let mut student = student;
    // Several quests opening at once (a first login, a promotion): one "available" banner, not one each.
    // rc161: none while the starter tour is under way (a new character's first seconds: it landed on the welcome hint).
    let opened = outcomes.iter().filter(|o| matches!(o, Outcome::Available { .. })).count();
    if opened > 1 && !touring {
        notice(fx, link, QuestNotice { kind: NoticeKind::Available, header: Txt::en("New Quests"), text: Txt::en(format!("{opened} quests are waiting in your journal")), have: 0, need: 0, quest: None });
    }
    for o in outcomes {
        match o {
            Outcome::Started { inst } | Outcome::Available { inst } => {
                let Some(def) = cat.quest(inst.split('@').next().unwrap_or(inst)) else { continue };
                let started = matches!(o, Outcome::Started { .. });
                info!("quests: {name} — {} {} \"{}\"", if started { "started" } else { "may now take" }, inst, def.title.text());
                // Repeatables arrive in a batch every day; only story-ish ones get HL's banner.
                if matches!(def.kind, QuestKind::Starter | QuestKind::Assignment | QuestKind::Side | QuestKind::Event) && (started || opened <= 1) {
                    let kind = if started { NoticeKind::Started } else { NoticeKind::Available };
                    notice(fx, link, QuestNotice { kind, header: Txt::en(if started { "New Quest" } else { "Quest Available" }), text: def.title.clone(), have: 0, need: 0, quest: Some(inst.clone()) });
                }
            }
            Outcome::Progress { inst, obj, have, need } => {
                let Some(def) = cat.quest(inst.split('@').next().unwrap_or(inst)) else { continue };
                let Some(o) = def.objectives.get(*obj) else { continue };
                info!("quests: {name} — {inst} objective {} {have}/{need} ({})", obj + 1, o.text.text());
                notice(fx, link, QuestNotice { kind: NoticeKind::Progress, header: def.title.clone(), text: o.text.clone(), have: *have, need: *need, quest: Some(inst.clone()) });
            }
            Outcome::Completed { inst, def } => {
                let Some(d) = cat.quest(def) else { continue };
                // Economy integrity: one-time quests' gold once per account; daily / weekly gold once per account
                // and period (`economy.repeat_gold_per_account`).
                let once = match d.kind {
                    QuestKind::Starter | QuestKind::Assignment | QuestKind::Side => true,
                    QuestKind::Daily | QuestKind::Weekly => crate::economy::REPEAT_GOLD_PER_ACCOUNT.get(),
                    _ => false,
                };
                let labels = pay_as(fx, player, student.as_deref_mut(), &d.rewards, &format!("quest:{inst}"), &format!("quest {}", d.title.text()), once);
                info!("quests: {name} COMPLETED {inst} \"{}\" → {}", d.title.text(), labels.join(", "));
                notice(fx, link, QuestNotice { kind: NoticeKind::Completed, header: Txt::en("Quest Complete"), text: d.title.clone(), have: 0, need: 0, quest: Some(inst.clone()) });
                if !labels.is_empty() {
                    notice(fx, link, QuestNotice { kind: NoticeKind::Collection, header: Txt::en("Rewards"), text: Txt::en(labels.join(", ")), have: 0, need: 0, quest: Some(inst.clone()) });
                }
                if matches!(d.kind, QuestKind::Starter | QuestKind::Assignment | QuestKind::Side) {
                    for &n in nearby {
                        notice(fx, n, QuestNotice { kind: NoticeKind::Happening, header: Txt::en("Nearby"), text: Txt::en(format!("{name} completed \"{}\"", d.title.text())), have: 0, need: 0, quest: None });
                    }
                }
            }
            Outcome::Tier { challenge, tier } => {
                let Some(c) = cat.challenges.iter().find(|c| &c.id == challenge) else { continue };
                let (need, text, rewards) = &c.tiers[*tier];
                let labels = pay_as(fx, player, student.as_deref_mut(), rewards, &format!("quest:{challenge}#{tier}"), &format!("challenge {}", c.title.text()), true);
                info!("quests: {name} CHALLENGE {challenge} tier {} ({need}) → {}", tier + 1, labels.join(", "));
                notice(fx, link, QuestNotice { kind: NoticeKind::Challenge, header: Txt::hl("CHALLENGES", "Challenge Complete"), text: text.clone(), have: *need, need: *need, quest: Some(challenge.clone()) });
                if !labels.is_empty() {
                    notice(fx, link, QuestNotice { kind: NoticeKind::Collection, header: Txt::en("Rewards"), text: Txt::en(labels.join(", ")), have: 0, need: 0, quest: None });
                }
                for &n in nearby {
                    notice(fx, n, QuestNotice { kind: NoticeKind::Happening, header: Txt::en("Nearby"), text: Txt::en(format!("{name}: {}", text.text())), have: 0, need: 0, quest: None });
                }
            }
            Outcome::Milestone { collection, step, have, total } => {
                let Some(c) = cat.collections.iter().find(|c| &c.id == collection) else { continue };
                let labels = pay_as(fx, player, student.as_deref_mut(), &milestone_rewards(c, *step), &format!("quest:{collection}#{step}"), &format!("collection {}", c.title.text()), true);
                info!("quests: {name} collection {collection} {have}/{total} ({}%) → {}", 25 * (step + 1), labels.join(", "));
                notice(fx, link, QuestNotice { kind: NoticeKind::Challenge, header: Txt::hl("collections_title", "Collections"), text: Txt::en(format!("{} {have}/{total}", c.title.text())), have: *have, need: *total, quest: Some(collection.clone()) });
            }
            Outcome::Expired { inst } => info!("quests: {name} — {inst} expired"),
        }
    }
}

/// Drains the event bus into the books; refreshes what's on offer.
fn process(
    time: Res<Time<Real>>,
    q: Res<Quests>,
    bus: Res<GameBus>,
    mut happen: ResMut<happenings::Happenings>,
    mut fx: Effects,
    mut players: Query<(Entity, &ServerPlayer, &PlayerName, &Position, Option<&PlayerWorld>, &mut Quester, Option<&mut Student>, Option<&Appearance>)>,
    school: Option<Res<crate::school::SchoolData>>,
    collectibles: Option<Res<crate::collectibles::CollectibleDb>>,
    (mut next_refresh, mut seq): (Local<f32>, Local<u64>),
) {
    let now_s = time.elapsed_secs();
    let now = crate::store::now();
    // `echoes`: indices of events that repeat one defeat for another credited student (a shared goal counts it once).
    let (mut events, echoes) = bus.drain_marked();
    events.extend(q.bus.drain());
    // Social pass: a study group shares commission credit; mentees' milestones are noted.
    if !events.is_empty() {
        let bodies: Vec<(Entity, Vec3, PlayerWorld)> = players.iter().map(|p| (p.0, p.3.0, p.4.cloned().unwrap_or_default())).collect();
        crate::groups::on_quest_events(&mut events, &bodies);
    }
    // rc116: a shared defeat counts on its first credited student processed below (a loaded book), not on the first
    // pushed, who may be mid-login or gone.
    let ready: std::collections::HashSet<Entity> =players.iter().filter(|p| p.5.loaded).map(|p| p.0).collect();
    let counts = feed::counted_once(events.len(), &echoes, |i| ready.contains(&events[i].0));
    let refresh = now_s >= *next_refresh;
    if refresh {
        *next_refresh = now_s + 5.0;
    }
    let positions: Vec<(Entity, Entity, Vec3)> = players.iter().map(|p| (p.0, p.1.link, p.3.0)).collect();
    let near = |me: Entity, at: Vec3| -> Vec<Entity> {
        let r = NEARBY_NOTICE_M.get();
        if r <= 0.0 {
            return vec![];
        }
        positions.iter().filter(|(e, _, p)| *e != me && p.distance(at) <= r).map(|(_, l, _)| *l).collect()
    };
    let cat = &q.catalog;
    for (e, sp, name, pos, world, mut qs, mut student, look) in &mut players {
        if !qs.loaded {
            continue;
        }
        let year = student.as_deref().filter(|s| s.loaded).map_or(1, |s| s.year);
        let house = student.as_deref().map(|s| s.house).or(look.map(|a| a.house)).unwrap_or_default();
        let own = own_room_id(school.as_deref(), house).map(str::to_owned);
        let ctx = Ctx { year, now, character: qs.ids.map_or(e.to_bits() as i64, |i| i.1), own_room: own.as_deref(), dungeon: if let Some(PlayerWorld::Dungeon(k)) = world { Some(k.as_str()) } else { None } };
        let mut outcomes = vec![];
        let offer = || {
            let mut offered = Book::offered(cat, &ctx, crate::school::data::house_name(house), DAILIES.get() as usize, WEEKLIES.get() as usize, HOUSE_BOARD.get() as usize);
            // Economy Stage E: today's commissions are on everyone's quest screen.
            // rc124: a full one leaves it (rc123: still "Active 0/1" for others 100 s after it was filled).
            offered.extend(cat.quests.iter().filter(|d| d.kind == QuestKind::Commission && !q.filled.contains(&d.id)).map(|d| d.id.clone()));
            offered
        };
        if refresh || qs.full_sync {
            let offered = offer();
            outcomes.extend(qs.book.close_filled(cat, &q.filled));
            outcomes.extend(qs.book.refresh(cat, &ctx, &offered));
            // Retroactive tiers (backfilled counters after a load).
            outcomes.extend(qs.book.check_ledgers(cat));
        }
        for (i, (_, ev)) in events.iter().enumerate().filter(|(_, (p, _))| *p == e) {
            // Economy Stage E (§9 bots): the `harvest_rate` check counts every pick.
            if matches!(ev, Ev::Harvest { .. }) {
                crate::cheats::note_harvest(&name.0, now);
            }
            let before = outcomes.len();
            outcomes.extend(qs.book.apply(cat, &ctx, ev));
            // rc168-gather: a harvest step done: the sell lead may take the tracker (`guide::sell_lead`).
            if matches!(ev, Ev::Harvest { .. }) && outcomes[before..].iter().any(|o| match o {
                Outcome::Completed { .. } => true,
                Outcome::Progress { have, need, .. } => have >= need,
                _ => false,
            }) {
                qs.sell_after_harvest = true;
            }
            // Found collectibles: the HL points around the finder are found (waypoints skip them).
            if let (Ev::Collect { kind, .. }, Some(db)) = (ev, collectibles.as_deref()) {
                let r = FOUND_MARK_M.get();
                let names: Vec<String> = db.collectibles.iter().filter(|c| c.kind.wire() == kind && c.pos.distance(pos.0) <= r + crate::collectibles::tuning::REACH.get()).map(|c| guide::got_key(&c.name)).collect();
                for k in names {
                    if qs.book.counter(&k) == 0 {
                        qs.book.counters.insert(k.clone(), 1);
                        qs.book.counters_dirty.insert(k);
                    }
                }
            }
            // Server-wide happenings add house points (and may hit their goal).
            let (bonus, reached) = happen.on_event_counted(e, ev, counts[i]);
            if let (Some(_), Some(r)) = (bonus, happen.current.as_ref())
                && let Some((have, need)) = r.goal
            {
                info!("quests: happening {} goal {have}/{need} ({}{})", r.kind.id(), name.0, if counts[i] { "" } else { ", shared" });
            }
            if let Some(hp) = bonus {
                let st = student.as_deref_mut();
                *seq += 1;
                pay(&mut fx, e, st, &[Reward::HousePoints(hp)], &format!("happening:{}:{}:{}:{}", happen.current.as_ref().map_or(String::new(), |r| r.kind.id()), ctx.character, now, *seq), "happening");
            }
            if reached {
                info!("quests: happening goal reached");
            }
        }
        // rc161: a quest completed by an event opens what it unlocks in the same tick (the next starter step), so the
        // tracker goes straight to it; it waited for the 5 s refresh and showed a daily meanwhile.
        if settle_unlocks(&outcomes) {
            outcomes.extend(qs.book.refresh(cat, &ctx, &offer()));
        }
        if !outcomes.is_empty() {
            let nearby = near(e, pos.0);
            let touring = quiet_tour(&qs.book);
            settle(&mut fx, cat, e, sp.link, &name.0, student.as_deref_mut(), &outcomes, &nearby, touring);
            for o in &outcomes {
                let inst = match o {
                    Outcome::Started { inst } | Outcome::Available { inst } | Outcome::Progress { inst, .. } | Outcome::Completed { inst, .. } => inst.clone(),
                    Outcome::Expired { inst } => {
                        qs.deleted.push(inst.clone());
                        inst.clone()
                    }
                    Outcome::Tier { challenge, .. } => challenge.clone(),
                    Outcome::Milestone { collection, .. } => collection.clone(),
                };
                qs.changed.insert(inst);
            }
            qs.next_track = 0.0;
            qs.next_suggest = 0.0;
        }
        save(fx.store.as_deref(), &mut qs);
    }
}

/// rc161: the starter tour is under way, so the batched "N quests are waiting" banner stays quiet (the quests are in the
/// journal all the same). `OPENHL_QUIET_TOUR=0`: the banner shows as before.
pub fn quiet_tour(book: &Book) -> bool {
    book.entries.get("starter_tour").is_some_and(|e| e.state == QuestState::Active) && shared::social::env_on("OPENHL_QUIET_TOUR")
}

/// rc161: run the book's refresh again this tick because a quest completed ([`process`]). `OPENHL_QUEST_SETTLE=0`: wait
/// for the next periodic refresh as before.
pub fn settle_unlocks(outcomes: &[Outcome]) -> bool {
    outcomes.iter().any(|o| matches!(o, Outcome::Completed { .. })) && shared::social::env_on("OPENHL_QUEST_SETTLE")
}

/// Writes what changed in a book (one transaction).
fn save(store: Option<&Store>, qs: &mut Quester) {
    let mut ops = vec![];
    for inst in std::mem::take(&mut qs.book.dirty) {
        match qs.book.entries.get(&inst) {
            Some(e) => ops.push(QuestOp::Put(QuestRow {
                inst,
                def: e.def.clone(),
                period: e.period.clone(),
                state: match e.state {
                    QuestState::Active => "active",
                    QuestState::Completed => "completed",
                    _ => "available",
                }
                .into(),
                counts: e.counts.iter().map(u32::to_string).collect::<Vec<_>>().join(","),
                completed_at: e.completed_at,
            })),
            None => ops.push(QuestOp::Delete(inst)),
        }
    }
    for k in std::mem::take(&mut qs.book.counters_dirty) {
        let value = if k.starts_with("claim:") { 1 } else { qs.book.counters.get(&k).copied().unwrap_or(0) as i64 };
        ops.push(QuestOp::Counter { key: k, value });
    }
    // rc124: `deleted` stays for the next journal sync (`removed`), which takes it: clearing it here, before the sync, meant
    // an expired or filled entry never left the client's journal.
    if std::mem::take(&mut qs.meta_dirty) {
        ops.push(QuestOp::Meta { tracked: qs.book.tracked.clone(), title: qs.book.title.clone() });
    }
    if let (Some(store), Some((_, c)), false) = (store, qs.ids, ops.is_empty()) {
        store.save("quests", move |r| r.commit_quests(c, &ops, crate::store::now()));
    }
}

/// Journal / track / accept / abandon / title requests.
fn receive_actions(
    q: Res<Quests>,
    mut links: Query<(&mut MessageReceiver<QuestAction>, &ClientInfo), With<ClientOf>>,
    mut players: Query<(&PlayerName, &mut Quester, Option<&Student>)>,
    store: Option<Res<Store>>,
) {
    for (mut rx, info) in &mut links {
        let Some(pe) = info.player else { continue };
        for a in rx.receive().take(8).collect::<Vec<_>>() {
            let Ok((name, mut qs, student)) = players.get_mut(pe) else { continue };
            act(&q.catalog, &name.0, &mut qs, student, a);
            save(store.as_deref(), &mut qs);
        }
    }
}

/// rc149 (rc148 audit: accepting Exam Season left the tracker on "Pass your end-of-year exam" with no waypoint): an accepted
/// quest takes the tracker only when its step can be done now (`OPENHL_GUIDE_ACCEPT_WAITS=0`: always, rc148).
pub fn accept_waits() -> bool {
    shared::social::env_on("OPENHL_GUIDE_ACCEPT_WAITS")
}

/// rc149: does the quest `inst`, just accepted, take the tracker? Only while active with a step the student can do now.
pub(crate) fn takes_tracker(cat: &Catalog, book: &Book, inst: &str, me: &Me, g: &GuideWorld) -> bool {
    book.entries.get(inst).is_some_and(|e| e.state == QuestState::Active) && !guide::blocked_quest(cat, book, inst, me, g)
}

/// One player intent (also the console and bot path).
pub fn act(cat: &Catalog, name: &str, qs: &mut Quester, student: Option<&Student>, a: QuestAction) {
    match a {
        QuestAction::Track(id) => {
            let ok = id.as_ref().is_none_or(|i| qs.book.entries.get(i).is_some_and(|e| e.state == QuestState::Active));
            if ok {
                info!("quests: {name} tracks {}", id.as_deref().unwrap_or("(auto)"));
                qs.book.tracked = id;
                qs.meta_dirty = true;
                qs.next_track = 0.0;
            }
        }
        QuestAction::Accept(inst) => {
            if let Some(o) = qs.book.accept(&inst) {
                info!("quests: {name} accepts {inst}");
                qs.changed.insert(inst.clone());
                if accept_waits() {
                    qs.accepted = Some(inst);
                } else {
                    qs.book.tracked = Some(inst);
                    qs.meta_dirty = true;
                }
                qs.next_track = 0.0;
                let _ = o;
            }
        }
        QuestAction::Abandon(inst) => {
            if qs.book.abandon(cat, &inst) {
                info!("quests: {name} sets aside {inst}");
                qs.changed.insert(inst);
                qs.meta_dirty = true;
            }
        }
        QuestAction::Journal => qs.full_sync = true,
        // Economy Stage E: a delivery needs the inventory and the shop (`commissions::deliver_requests`).
        // Castle requests first (`requests::hand_in`, which passes a plain `/deliver` it can't use on to the shops).
        QuestAction::Deliver(inst) if requests::claims(cat, &qs.book, &inst, crate::store::now()) => requests::queue(name, inst),
        QuestAction::Deliver(inst) => commissions::queue_delivery(name, inst),
        QuestAction::Title(t) => {
            let ok = t.is_empty() || student.is_some_and(|s| s.titles.contains(&t));
            if ok {
                qs.book.title = (!t.is_empty()).then_some(t);
                qs.meta_dirty = true;
                qs.full_sync = true;
            }
        }
    }
}

/// The journal (full on join / request, deltas after), the tracked objective and the
/// suggestions.
fn send_syncs(
    time: Res<Time<Real>>,
    q: Res<Quests>,
    g: GuideRes,
    mut players: Query<(
        &ServerPlayer,
        &Position,
        Option<&PlayerWorld>,
        &mut Quester,
        Option<&Student>,
        Option<&Appearance>,
        Option<&crate::floo::Discovered>,
        (Option<&econ_hints::EconHints>, Option<&crate::groups::hints::SocialHints>, Option<&crate::school::prefects::PrefectHints>, Option<&econ_hints::SellLead>),
        (Option<&econ_hints::FirstSteps>, Option<&crate::collectibles::Collected>, Option<&Persisted>, Option<&shared::combat::PlayerId>),
        Option<&crate::gathering::Crafting>,
    )>,
    mut syncs: Query<&mut MessageSender<QuestSync>, With<ClientOf>>,
    mut tracks: Query<&mut MessageSender<QuestTrack>, With<ClientOf>>,
    settings: Res<ServerSettings>,
) {
    let now_s = time.elapsed_secs();
    let now = crate::store::now();
    let mut world = g.world();
    world.students = players.iter().filter(|p| p.4.is_some()).count();
    let cat = &q.catalog;
    for (sp, pos, pw, mut qs, student, look, disc, (econ, social, prefect, sell), (first, collected, persisted, pid), craft) in &mut players {
        if !qs.loaded || !sp.placed {
            continue;
        }
        let year = student.filter(|s| s.loaded).map_or(1, |s| s.year);
        let house = student.map(|s| s.house).or(look.map(|a| a.house)).unwrap_or_default();
        let area = feed::area_at(&settings, pos.0, pw).1;
        let chest = g.chest(house);
        let suggest_due = now_s >= qs.next_suggest;
        let track_due = now_s >= qs.next_track;
        let (full, changed) = (qs.full_sync, !qs.changed.is_empty());
        if !(full || changed || suggest_due || track_due) {
            continue;
        }
        let mut book = std::mem::take(&mut qs.book);
        let take_track: Option<String>;
        {
            // Polish pass: mentoring suggestions (people first), then the economy's chores.
            let econ = econ.map_or(&[][..], |h| h.0.as_slice());
            let mixed: Vec<shared::quests::Suggestion>;
            // Lore-loop §7: the prefect's line (stand, duty, the next patrol spot) with the people's.
            let roles_owned: Vec<shared::quests::Suggestion>;
            let roles = prefect.map_or(&[][..], |h| h.0.as_slice());
            // rc76: the exam window and the Hogsmeade warning, first.
            let school = guide::school_lines(student, area, world.clock, now);
            let roles = if school.is_empty() {
                roles
            } else {
                roles_owned = school.into_iter().chain(roles.iter().cloned()).collect();
                roles_owned.as_slice()
            };
            let econ = match social.filter(|h| !h.0.is_empty()) {
                Some(h) => {
                    mixed = h.0.iter().chain(roles).chain(econ).cloned().collect();
                    mixed.as_slice()
                }
                None if !roles.is_empty() => {
                    mixed = roles.iter().chain(econ).cloned().collect();
                    mixed.as_slice()
                }
                None => econ,
            };
            // rc134: the reason without its subject list (the guide points at the class the exam needs).
            let exam_short = student.filter(|s| s.loaded && s.gated).and_then(|s| crate::school::exams::eligibility(s, now, false).err()).map(|w| w.split(" (").next().unwrap_or_default().to_owned());
            let pid = pid.map_or(0, |p| p.0);
            // rc170: the key this player is chasing (its cabinet), for the key step's marker and patience.
            world.chasing = g.keys.as_deref().and_then(|k| k.chased_by(pid));
            let chests = if area == Area::Dungeon { g.dungeon_chests(pw, [crate::economy::account_key(persisted, pid) as u64, pid]) } else { vec![] };
            let first = first.map_or(&[][..], |f| f.0.as_slice());
            let sell = sell.and_then(|s| s.0);
            if sell.is_none() {
                qs.sell_after_harvest = false;
            }
            let me = Me {
                pos: pos.0,
                year,
                house,
                area,
                discovered: disc.map(|d| &d.0),
                chest,
                book: &book,
                econ,
                exam_short: exam_short.as_deref(),
                student: student.filter(|s| s.loaded && s.gated),
                alone: world.students < 2,
                caught: collected.map(|c| &c.0),
                chests: &chests,
                first,
                craft,
                pw,
                sell,
                after_harvest: qs.sell_after_harvest,
            };
            // rc149: a quest just accepted takes the tracker unless its step must wait (the student may still track it).
            take_track = qs.accepted.take().filter(|a| takes_tracker(cat, &book, a, &me, &world));
            if suggest_due {
                qs.next_suggest = now_s + SUGGEST_EVERY_S.get();
                let s = guide::suggest(cat, &me, &world, now);
                if s != qs.suggestions {
                    qs.suggestions = s;
                    qs.changed.insert(String::new());
                }
            }
            if full || !qs.changed.is_empty() {
                let all = journal(cat, &book, &me, &world, year, now);
                let quests = if full { all } else { all.into_iter().filter(|v| qs.changed.contains(&v.id)).collect() };
                let mut titles = student.map(|s| s.titles.clone()).unwrap_or_default();
                titles.sort();
                let msg = QuestSync { full, quests, removed: std::mem::take(&mut qs.deleted), tracked: book.auto_track(cat), suggestions: qs.suggestions.clone(), titles };
                if let Ok(mut tx) = syncs.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(msg);
                }
                qs.full_sync = false;
                qs.changed.clear();
            }
            if track_due {
                qs.next_track = now_s + TRACK_EVERY_S.get();
                let t = track_of(cat, &book, &me, &world, &qs.suggestions);
                if qs.last_track.as_ref() != Some(&t) && qs.last_track.as_ref().is_none_or(|l| moved(l, &t)) {
                    if let Ok(mut tx) = tracks.get_mut(sp.link) {
                        tx.send::<ReliableChannel>(t.clone());
                    }
                    qs.last_track = Some(t);
                }
            }
        }
        if let Some(a) = take_track {
            book.tracked = Some(a.clone());
            qs.meta_dirty = true;
            qs.changed.insert(a);
            qs.next_track = 0.0;
            qs.next_suggest = 0.0;
        }
        qs.book = book;
    }
}

/// A track update worth sending (text changed, or the waypoint moved more than 2 m).
fn moved(a: &QuestTrack, b: &QuestTrack) -> bool {
    a.quest != b.quest || a.objective != b.objective || a.have != b.have || a.need != b.need || match (a.at, b.at) {
        (Some(x), Some(y)) => x.distance(y) > 2.0,
        (None, None) => false,
        _ => true,
    }
}

/// The tracked quest's current objective, else the top suggestion.
pub fn track_of(cat: &Catalog, book: &Book, me: &Me, g: &GuideWorld, suggestions: &[Suggestion]) -> QuestTrack {
    // rc170: a running lesson first, with no marker (`guide::lesson_track`).
    if let Some(t) = guide::lesson_track(me, g) {
        return t;
    }
    // rc132: an exam the student can't sit yet is tracked only when they chose it; otherwise "What next?".
    // rc148: a starter step that must wait (Hogsmeade without permission) gives way to one they can do now.
    // rc166-walk: during curfew in the castle the guide's own curfew line is tracked instead (`guide::curfew_track`).
    if guide::curfew_track()
        && let Some(s) = suggestions.iter().find(|s| s.text == guide::CURFEW_LINE)
    {
        return QuestTrack { quest: None, title: Txt::en("What next?"), objective: Txt::en(s.text.clone()), have: 0, need: 0, at: s.at, suggestion: true };
    }
    // rc166-walk: the first lesson taught no spell (Flying, History, ...): the guide's catch-up line is tracked next (the
    // client turns it into "Press [ then 3 for Charms"), until a spell is learned (`guide::first_spell_lead`).
    if let Some(s) = guide::first_spell_lead(book, me, suggestions) {
        return QuestTrack { quest: None, title: Txt::en("What next?"), objective: Txt::en(s.text.clone()), have: 0, need: 0, at: s.at, suggestion: true };
    }
    // rc168-gather (coordinator): the sell lead takes the tracker right after a harvest step, else only when no quest
    // step is tracked; an active starter step otherwise keeps it.
    let sell = guide::sell_lead(me);
    if me.after_harvest
        && let Some(s) = &sell
    {
        return QuestTrack { quest: None, title: Txt::en("What next?"), objective: Txt::en(s.text.clone()), have: 0, need: 0, at: s.at, suggestion: true };
    }
    if let Some(inst) = guide::tracked_quest(cat, book, me, g)
        && let Some(e) = book.entries.get(&inst)
        && let Some(def) = cat.quest(&e.def)
        && let Some((i, o)) = def.objectives.iter().enumerate().find(|(i, o)| e.counts.get(*i).copied().unwrap_or(0) < o.need)
    {
        let at = guide::step_at(&o.matcher, o.at, me, g).1;
        return QuestTrack { quest: Some(inst), title: def.title.clone(), objective: o.text.clone(), have: e.counts.get(i).copied().unwrap_or(0), need: o.need, at, suggestion: false };
    }
    if let Some(s) = &sell {
        return QuestTrack { quest: None, title: Txt::en("What next?"), objective: Txt::en(s.text.clone()), have: 0, need: 0, at: s.at, suggestion: true };
    }
    match suggestions.first() {
        Some(s) => QuestTrack { quest: s.quest.clone(), title: Txt::en("What next?"), objective: Txt::en(s.text.clone()), have: 0, need: 0, at: s.at, suggestion: true },
        None => QuestTrack::default(),
    }
}

/// The happening rotation, its broadcast, and settling a reached goal.
fn tick_happenings(
    time: Res<Time<Real>>,
    mut h: ResMut<happenings::Happenings>,
    mut fx: Effects,
    mut players: Query<(Entity, &ServerPlayer, &PlayerName, Option<&mut Student>, Option<&Persisted>, Option<&shared::combat::PlayerId>)>,
    mut links: Query<&mut MessageSender<HappeningSync>, With<ClientOf>>,
    new: Query<&ServerPlayer, Added<Quester>>,
    mut daily: Option<ResMut<crate::economy::EconomyDaily>>,
) {
    let now = time.elapsed_secs();
    let students = players.iter().filter(|p| p.3.is_some()).count();
    let ended = h.tick(now, HAPPENING_EVERY_S.get(), HAPPENING_LEN_S.get(), HAPPENINGS.get(), students);
    if let Some(r) = &ended {
        info!("quests: happening {} ended ({} took part{})", r.kind.title(), r.joined.len(), r.goal.map_or(String::new(), |(a, b)| format!(", goal {a}/{b}")));
    }
    // A goal reached during the happening pays everyone who took part (once).
    if let Some(r) = h.current.as_mut()
        && r.paid
        && !r.settled
    {
        r.settled = true;
        let id = r.kind.id();
        let joined = r.joined.clone();
        let rewards = happenings::goal_rewards_of(r, INCURSION_GOAL_GOLD_SHARE.get());
        let max = HAPPENING_GOAL_DAILY_MAX.get();
        for (e, sp, name, st, persisted, pid) in &mut players {
            if joined.contains(&e) {
                // rc107: `quests.happening_goal_daily_max` goal golds an account a day (0: no cap, nothing counted).
                let key = crate::economy::account_key(persisted, pid.map_or(e.to_bits(), |p| p.0));
                let character = persisted.map_or(0, |p| p.character_id);
                let rewards = happenings::settle_goal_rewards(daily.as_deref_mut(), fx.store.as_deref(), key, character, &rewards, max);
                let labels = pay(&mut fx, e, st.map(|s| s.into_inner()), &rewards, &format!("quest:happening:{id}:{}", now as u64), "happening goal");
                info!("quests: {} shares the {id} goal reward: {}", name.0, labels.join(", "));
                notice(&mut fx, sp.link, QuestNotice { kind: NoticeKind::Happening, header: Txt::en("Goal reached!"), text: Txt::en(labels.join(", ")), have: 0, need: 0, quest: None });
            }
        }
    }
    let broadcast = std::mem::take(&mut h.dirty);
    let msg = h.sync(now);
    if broadcast {
        for (_, sp, ..) in &players {
            if let Ok(mut tx) = links.get_mut(sp.link) {
                tx.send::<ReliableChannel>(msg.clone());
            }
        }
    } else if h.current.is_some() {
        for sp in &new {
            if let Ok(mut tx) = links.get_mut(sp.link) {
                tx.send::<ReliableChannel>(msg.clone());
            }
        }
    }
}

/// `/quest list <name>` | `/quest ev <name> <event...>` | `/quest complete <name> <inst>` |
/// `/quest track <name> <inst>` | `/quest accept <name> <inst>` | `/quest reset <name>` |
/// `/quest happening <start [kind]|stop>` | `/quest catalog`.
fn console(
    q: Res<Quests>,
    time: Res<Time<Real>>,
    mut h: ResMut<happenings::Happenings>,
    bus: Res<GameBus>,
    mut players: Query<(Entity, &PlayerName, &mut Quester, Option<&Student>)>,
) {
    let lines: Vec<String> = CMDS.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        let find = |n: &str| players.iter().find(|p| p.1.0.eq_ignore_ascii_case(n)).map(|p| p.0);
        match w.get(1).copied() {
            // Lore-loop §6: the Keepers' trail's console (`isidora::console`).
            Some("isidora") => isidora::push_command(line.clone()),
            // Lore-loop §10: Ancient Magic hotspots (`hotspots::console`).
            Some("hotspots") => hotspots::push_command(line.clone()),
            Some("catalog") => {
                for d in &q.catalog.quests {
                    println!("{:<34} {:<10?} Y{} {}", d.id, d.kind, d.min_year, d.title.text());
                }
                for c in &q.catalog.challenges {
                    println!("{:<34} challenge {} tiers {:?}{}", c.id, c.title.text(), c.tiers.iter().map(|t| t.0).collect::<Vec<_>>(), c.unavailable.as_ref().map_or(String::new(), |u| format!(" (locked: {u})")));
                }
                for c in &q.catalog.collections {
                    println!("{:<34} collection {} /{}", c.id, c.title.text(), c.total);
                }
            }
            Some("list") => {
                let Some(e) = w.get(2).and_then(|n| find(n)) else { println!("usage: /quest list <player>"); continue };
                let Ok((_, name, qs, _)) = players.get(e) else { continue };
                println!("{}'s quests (tracked: {:?}):", name.0, qs.book.auto_track(&q.catalog));
                for (k, en) in &qs.book.entries {
                    println!("  {k:<40} {:?} {:?}", en.state, en.counts);
                }
                let mut cs: Vec<_> = qs.book.counters.iter().filter(|(k, _)| !k.starts_with("got:")).collect();
                cs.sort();
                println!("  counters: {cs:?}");
                println!("  claimed: {:?}", qs.book.claimed);
                println!("  suggestions: {:?}", qs.suggestions.iter().map(|s| format!("{} ({})", s.text, s.why)).collect::<Vec<_>>());
            }
            Some("ev") => {
                let Some(e) = w.get(2).and_then(|n| find(n)) else { println!("usage: /quest ev <player> <event> [args]"); continue };
                match parse_ev(&w[3..]) {
                    Some(ev) => {
                        println!("quests: injecting {ev:?}");
                        QuestService::emit(&*q, e, ev);
                    }
                    None => println!("events: collect <kind> [hogwarts|hogsmeade|overland], defeat <family> [named], spell <Spell> enemy|player, attend <Subject>, floo, discover <name>, dungeon <key>, chest [dungeon], key, token [n], duel, trial, capture <species>, brew, harvest, plant [seed], trade, consume <item>, buy, place <LocationID>, detention, hotspot <AncientMagicLocations name>"),
                }
            }
            Some(verb @ ("complete" | "track" | "accept" | "abandon")) => {
                let (Some(e), Some(inst)) = (w.get(2).and_then(|n| find(n)), w.get(3)) else { println!("usage: /quest {verb} <player> <inst>"); continue };
                let Ok((_, name, mut qs, st)) = players.get_mut(e) else { continue };
                let name = name.0.clone();
                match verb {
                    "complete" => {
                        // Feed each unfinished objective's own matcher until done (exercises the real path).
                        let Some(def) = qs.book.entries.get(*inst).and_then(|en| q.catalog.quest(&en.def)) else { println!("no such active quest"); continue };
                        for o in def.objectives.clone() {
                            if let Some(ev) = sample_event(&o.matcher) {
                                for _ in 0..o.need {
                                    bus.push(e, ev.clone());
                                }
                            }
                        }
                    }
                    "track" => act(&q.catalog, &name, &mut qs, st, QuestAction::Track(Some(inst.to_string()))),
                    "accept" => act(&q.catalog, &name, &mut qs, st, QuestAction::Accept(inst.to_string())),
                    _ => act(&q.catalog, &name, &mut qs, st, QuestAction::Abandon(inst.to_string())),
                }
            }
            Some("happening") => match w.get(2).copied() {
                Some("stop") => {
                    h.current = None;
                    h.dirty = true;
                }
                _ => {
                    let want = w.get(3).copied().unwrap_or("");
                    let rot = happenings::Kind::rotation();
                    let k = rot.iter().find(|k| k.id().contains(want)).cloned().unwrap_or(rot[0].clone());
                    h.start(k, time.elapsed_secs(), HAPPENING_LEN_S.get());
                }
            },
            _ => println!("usage: /quest catalog | list <player> | ev <player> <event...> | complete|track|accept|abandon <player> <inst> | happening start [kind]|stop | hotspots [player]"),
        }
    }
}

/// `/quest ev` words → an event.
pub fn parse_ev(w: &[&str]) -> Option<Ev> {
    let area = |s: Option<&&str>| match s.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("hogwarts") => Area::Hogwarts,
        Some("hogsmeade") => Area::Hogsmeade,
        Some("dungeon") => Area::Dungeon,
        _ => Area::Overland,
    };
    Some(match *w.first()? {
        "collect" => Ev::Collect { kind: w.get(1)?.to_string(), area: area(w.get(2)) },
        "defeat" => Ev::Defeat { family: w.get(1)?.to_string(), enemy: w.get(1)?.to_string(), named: w.get(2) == Some(&"named"), area: area(w.get(3).or(w.get(2))) },
        "spell" => Ev::Spell { spell: w.get(1)?.to_string(), target: if w.get(2) == Some(&"player") { Target::Player } else { Target::Enemy } },
        "attend" => Ev::Attend { subject: w.get(1)?.to_string() },
        "floo" => Ev::FlooTravel { to: String::new() },
        "discover" => Ev::FlooDiscover { name: w.get(1).unwrap_or(&"FT_Test").to_string() },
        "dungeon" => Ev::EnterDungeon { key: w.get(1).unwrap_or(&"Test").to_string() },
        "chest" => Ev::Chest { dungeon: w.get(1) == Some(&"dungeon") },
        "key" => Ev::KeyCaught,
        "token" => Ev::TokenDeposit(w.get(1).and_then(|n| n.parse().ok()).unwrap_or(1)),
        "duel" => Ev::DuelWin,
        "trial" => Ev::TrialSolved,
        "capture" => Ev::Capture { species: w.get(1).unwrap_or(&"Puffskein").to_string() },
        "brew" => Ev::Brew { item: String::new() },
        "harvest" => Ev::Harvest { item: String::new() },
        "plant" => Ev::Plant { item: w.get(1).unwrap_or(&"Dittany_Seed").to_string() },
        "trade" => Ev::Trade,
        "consume" => Ev::Consume { item: w.get(1)?.to_string() },
        "buy" => Ev::Buy { item: String::new(), area: area(w.get(1)) },
        "place" => Ev::Place(w.get(1)?.to_string()),
        "detention" => Ev::Detention,
        "deliver" => Ev::Deliver { item: w.get(1)?.to_string(), qty: w.get(2).and_then(|n| n.parse().ok()).unwrap_or(1), commission: w.get(3).map(|s| s.to_string()).unwrap_or_default() },
        "gearup" => Ev::GearUpgrade,
        // HL's hotspot names hold spaces (`AMagic_CO_AH_F_X=457891 Y=-223304 Z=-90265`).
        "hotspot" if w.len() > 1 => Ev::Hotspot { name: w[1..].join(" ") },
        _ => return None,
    })
}

/// An event that satisfies `m` (the console's `complete`).
fn sample_event(m: &Matcher) -> Option<Ev> {
    Some(match m {
        Matcher::Place(ids) => Ev::Place(ids.first()?.clone()),
        Matcher::OwnCommonRoom => return None,
        Matcher::Area(a) => Ev::Region { key: String::new(), area: *a },
        Matcher::Collect { kind, area } => Ev::Collect { kind: kind.clone().unwrap_or("field_guide_page".into()), area: area.unwrap_or(Area::Overland) },
        Matcher::Defeat { family, area, named } => Ev::Defeat { family: family.clone().unwrap_or("goblin".into()), enemy: "console".into(), named: *named, area: area.unwrap_or(Area::Overland) },
        Matcher::Spell { spell, target } => Ev::Spell { spell: spell.clone().unwrap_or("Stupefy".into()), target: target.clone().unwrap_or(Target::Enemy) },
        Matcher::Attend { subject } => Ev::Attend { subject: subject.clone().unwrap_or("Charms".into()) },
        Matcher::FlooTravel => Ev::FlooTravel { to: String::new() },
        Matcher::FlooDiscover => Ev::FlooDiscover { name: "console".into() },
        Matcher::EnterDungeon { key } => Ev::EnterDungeon { key: key.clone().unwrap_or("console".into()) },
        Matcher::Chest { dungeon } => Ev::Chest { dungeon: dungeon.unwrap_or(false) },
        Matcher::KeyCaught => Ev::KeyCaught,
        Matcher::TokenDeposit => Ev::TokenDeposit(1),
        Matcher::DuelWin => Ev::DuelWin,
        Matcher::TrialSolved => Ev::TrialSolved,
        Matcher::Capture { species } => Ev::Capture { species: species.clone().unwrap_or("Puffskein".into()) },
        Matcher::Brew => Ev::Brew { item: String::new() },
        Matcher::Harvest => Ev::Harvest { item: String::new() },
        Matcher::Consume { items } => Ev::Consume { item: items.first().cloned().unwrap_or_default() },
        Matcher::Buy { area } => Ev::Buy { item: String::new(), area: area.unwrap_or(Area::Hogsmeade) },
        Matcher::ExamPassed => Ev::ExamPassed { year: 2 },
        Matcher::QuestDone(_) => return None,
        Matcher::Detention => Ev::Detention,
        Matcher::Deliver { item, commission } => Ev::Deliver { item: item.clone(), qty: 1, commission: commission.clone().unwrap_or_default() },
        Matcher::HandIn { items, place } => Ev::HandIn { item: items.first().cloned().unwrap_or_default(), qty: 1, place: place.clone() },
        Matcher::Plant => Ev::Plant { item: "Dittany_Seed".into() },
        Matcher::Trade => Ev::Trade,
    })
}

use shared::appearance::Appearance;

#[cfg(test)]
mod tests;
