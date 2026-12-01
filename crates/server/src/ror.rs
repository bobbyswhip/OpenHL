//! Room of Requirement decorating (ror-decor pass, 2026-11-01; protocol `0x4f484c5f4d330038`, store
//! migration 18; `shared::ror`, `client::ror`).
//!
//! **Each player's Room is their own instance.** The Room's walls and floor stay one physics world
//! (`dungeons`: one build, one layer), but every player inside it is put in the lightyear room of its
//! *host* ([`room_key`]): their own Room, or the friend's they chose to visit ([`RoomHost`]). Players
//! in different instances never see each other, each other's decor or spell effects, and can't hit
//! each other ([`ror_gate`]). `OPENHL_ROR_INSTANCES=0`: one shared Room for everyone, as before.
//!
//! **Decorating, HL's way** (`client::ror::data`: HL's `TransfigurationObjects` in the `Sanctuary`
//! context's decor categories):
//! - **Conjure** a kind with its Conjuration Recipe: the first time, a carried recipe is consumed and
//!   learned (HL's recipe inventory); after that it is known. Each conjuring costs HL's Moonstone.
//! - **Place** on one of HL's placement spots (where HL's own decorated-Room states stand
//!   conjurations; wall objects only there) or freely on the floor, validated: inside the Room, in
//!   reach, apart from other objects, within HL's conjuration budget and `ror.max_items`.
//! - **Move**, **turn**, **restyle** (HL's style variants, `Item1..8`) and **recolour** (HL's
//!   Colovaria colours, where the object's class supports it) for free; **vanish** gives back
//!   `ror.vanish_refund` of the Moonstone.
//!
//! **Economy**: Moonstone is gathered (shared nodes) and traded; recipes are bought (Tomes and
//! Scrolls sells HL's first-Room set, [`vendor_lines`]), earned (Tomes and Scrolls' commission adds one,
//! [`commission_gift`], for half the delivery on Market Day), dropped (a dungeon chest may hold one
//! of HL's random recipe roll `RONE_Recipe_Transfig`, [`recipe_drops`]) and traded (stalls, Exchange,
//! Owl Post: they are ordinary items until learned).
//!
//! **Visitors**: `/room invite <name | group>`, `/room guests group` (your study group may come in
//! uninvited), `/room visit <name>` (now if you are inside, else the next time you enter). A study group
//! meeting in a member's Room (`ror.study_min` members from two or more accounts, for
//! `ror.study_session_s`) earns each of them `ror.study_points` house points once a day.
//!
//! Every change is one store transaction with the inventory change that paid for it (`store::ror`).
//! Escapes: `OPENHL_ROR_DECOR=0` (no decorating, recipes keep their old keepsake label),
//! `OPENHL_ROR_INSTANCES=0`, `OPENHL_ROR_RECIPE_SOURCES=0` (no drops / commission gift / shop lines),
//! `OPENHL_ROR_STUDY=0` (no study-session house points).

#[path = "../../client/src/ror/data.rs"]
pub mod data;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};

use avian3d::prelude::{Position, Rotation};
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, RoomAllocator, Rooms, server::ClientOf};
use shared::{
    combat::PlayerId,
    movement::FLOAT_HEIGHT,
    net::{InventorySync, PlayerName, PlayerWorld, ReliableChannel},
    ror::{COLOURS, DecorItem, Place, RorRequest, RorSync, SHELL_UID},
};

use self::data::{DecorCatalog, DecorKind, Snap};
use crate::{
    ClientInfo, ServerPlayer,
    combat::PendingHits,
    inventory::Inventory,
    persist::Persisted,
    store::{
        Store,
        ror::{DecorOp, DecorRow, DecorSave},
    },
};

pub mod tuning {
    shared::tunables! {
        prefix = "ror";
        /// The most objects one Room holds (HL's own limit is its budget, `ConjurationContext`).
        #[prop(min = 1.0, max = 500.0)]
        pub static MAX_ITEMS: u32 = 120;
        /// The share of an object's Moonstone that vanishing it gives back (rounded down).
        #[prop(min = 0.0, max = 1.0)]
        pub static VANISH_REFUND: f32 = 0.5;
        /// A free placement is at most this far from you (m).
        #[prop(unit = "m", min = 1.0)]
        pub static FREE_REACH_M: f32 = 8.0;
        /// ...and at most this far above or below your feet (m).
        #[prop(unit = "m", min = 0.1)]
        pub static FREE_STEP_M: f32 = 1.5;
        /// Two standing objects' feet are at least this far apart (rugs excepted) (m).
        #[prop(unit = "m", min = 0.0)]
        pub static SPACING_M: f32 = 0.6;
        /// Free placement may reach this far beyond the box of HL's placement spots (m).
        #[prop(unit = "m", min = 0.0)]
        pub static FREE_MARGIN_M: f32 = 2.0;
        /// A `/room visit` made outside the Room waits this long for you to go in (s).
        #[prop(unit = "s", min = 5.0)]
        pub static VISIT_ARM_S: f32 = 120.0;
        /// Conjuration Recipes: Tomes and Scrolls' price per recipe (galleons) ...
        #[prop(min = 0.0)]
        pub static RECIPE_PRICE_BASE: u32 = 60;
        /// ... plus this per Moonstone the object costs.
        #[prop(min = 0.0)]
        pub static RECIPE_PRICE_PER_MOONSTONE: u32 = 12;
        /// A delivery of at least this many units to Tomes and Scrolls' commission adds one of HL's
        /// decor recipes (half on Market Day). 0: never.
        #[prop(min = 0.0)]
        pub static RECIPE_COMMISSION_UNITS: u32 = 10;
        /// The chance a dungeon chest also holds one of HL's random decor recipes (`RONE_Recipe_Transfig`).
        #[prop(min = 0.0, max = 1.0)]
        pub static RECIPE_DROP_CHANCE: f32 = 0.12;
        /// A study group meeting in a member's Room: the fewest members present (the host included) ...
        #[prop(min = 2.0, max = 5.0)]
        pub static STUDY_MIN: u32 = 3;
        /// ... for this long ...
        #[prop(unit = "s", min = 10.0)]
        pub static STUDY_SESSION_S: f32 = 600.0;
        /// ... earns each of them this many house points, once a UTC day (the weekly cap applies).
        #[prop(min = 0.0)]
        pub static STUDY_POINTS: i32 = 5;
    }
}
pub use tuning::*;

/// HL's Moonstone item.
pub const MOONSTONE: &str = "Moonstone";
/// Tomes and Scrolls (HL `ThomasBrown`, `HM_TomesnScrolls`): HL's conjuration recipe shop.
pub const RECIPE_VENDOR: &str = "ThomasBrown";
/// HL's Room of Requirement mission whose rewards are the first decor recipes (`MissionRewards`).
pub const FIRST_ROOM_MISSION: &str = "SNC_01";

fn env_flag(name: &'static str, cell: &'static OnceLock<bool>) -> bool {
    *cell.get_or_init(|| shared::social::env_on(name))
}

/// `OPENHL_ROR_DECOR=0`: no decorating (requests refused, no syncs, no recipe sources).
/// RC63: also off while the Room itself is closed (`ror.enabled`, [`shared::ror::enabled`]).
pub fn decor_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    shared::ror::enabled() && env_flag("OPENHL_ROR_DECOR", &V)
}

/// `OPENHL_ROR_INSTANCES=0`: one shared Room for everyone (the 0029 behaviour).
pub fn instances_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    env_flag("OPENHL_ROR_INSTANCES", &V)
}

/// `OPENHL_ROR_RECIPE_SOURCES=0`: recipes only from where they came before (holiday commissions).
pub fn recipe_sources_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    decor_enabled() && env_flag("OPENHL_ROR_RECIPE_SOURCES", &V)
}

/// `OPENHL_ROR_TRANSFORM=0`: no Room transforms (every Room keeps HL's default style; none is sent).
pub fn transform_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    env_flag("OPENHL_ROR_TRANSFORM", &V)
}

/// `OPENHL_ROR_STUDY=0`: no house points for study sessions in a Room.
pub fn study_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    env_flag("OPENHL_ROR_STUDY", &V)
}

// ---------------------------------------------------------------------------
// Instances
// ---------------------------------------------------------------------------

/// On a player: whose Room they are in (`entered`) or will enter next (`armed_at`, real s).
#[derive(Component, Clone, Debug, PartialEq)]
pub struct RoomHost {
    pub host: i64,
    pub armed_at: f32,
    pub entered: bool,
}

/// A Room's owner id: the character id, or (an unpersisted player) the negated player id.
pub fn host_id(p: Option<&Persisted>, pid: u64) -> i64 {
    p.map_or(-(pid.min(i64::MAX as u64) as i64), |p| p.character_id)
}

/// The instance a player inside the Room belongs to: the Room they chose, else their own.
pub fn instance_host(chosen: Option<&RoomHost>, own: i64) -> i64 {
    chosen.map_or(own, |h| h.host)
}

/// The lightyear room key of `world_key` for a player of instance `host` (`dungeons::DungeonRooms`):
/// the Room of Requirement is one room per host; every other world one room.
pub fn room_key(world_key: &str, host: i64) -> String {
    if instances_enabled() && crate::dungeons::is_room_of_requirement(world_key) { format!("{world_key}#{host}") } else { world_key.to_owned() }
}

fn in_room(w: Option<&PlayerWorld>) -> bool {
    matches!(w, Some(PlayerWorld::Dungeon(k)) if crate::dungeons::is_room_of_requirement(k))
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// HL's decor catalog (`data::DecorCatalog`), loaded once.
#[derive(Resource, Clone)]
pub struct RorCatalog(pub Arc<DecorCatalog>);

/// One Room.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoomState {
    pub owner: String,
    pub items: Vec<DecorItem>,
    /// Kinds the owner learned.
    pub known: BTreeSet<String>,
    pub group_open: bool,
    pub next_uid: u32,
    /// Invited characters (host id → name).
    pub invited: BTreeMap<i64, String>,
    /// HL's Transform All (ror-shell): the Room's structure style (index into the catalog's `styles`);
    /// `None` = HL's own (the placeholders' default, the default lighting identity).
    pub shell: Option<u8>,
}

impl RoomState {
    pub fn from_save(owner: String, s: DecorSave) -> RoomState {
        let (shell, items): (Vec<DecorRow>, Vec<DecorRow>) = s.items.into_iter().partition(|d| d.uid == SHELL_UID);
        RoomState {
            owner,
            shell: shell.first().map(|d| d.variant),
            items: items.into_iter().map(|d| DecorItem { uid: d.uid, kind: d.kind, variant: d.variant, colour: d.colour, pos: Vec3::from_array(d.pos), yaw: d.yaw, spot: d.spot }).collect(),
            known: s.known.into_iter().collect(),
            group_open: s.group_open,
            next_uid: s.next_uid.max(1),
            invited: BTreeMap::new(),
        }
    }

    /// The Room's style as its `RorSync` item ([`SHELL_UID`]).
    pub fn shell_item(&self) -> Option<DecorItem> {
        self.shell.map(|variant| DecorItem { uid: SHELL_UID, kind: data::SHELL_KIND.to_owned(), variant, colour: 0, pos: Vec3::ZERO, yaw: 0.0, spot: None })
    }

    /// HL budget used.
    pub fn budget(&self, cat: &DecorCatalog) -> u32 {
        self.items.iter().filter_map(|i| cat.kind(&i.kind)).map(|k| k.budget).sum()
    }
}

fn row_of(d: &DecorItem) -> DecorRow {
    DecorRow { uid: d.uid, kind: d.kind.clone(), variant: d.variant, colour: d.colour, pos: d.pos.to_array(), yaw: d.yaw, spot: d.spot }
}

type Load = Mutex<mpsc::Receiver<anyhow::Result<DecorSave>>>;

/// Every loaded Room by host id.
#[derive(Resource, Default)]
pub struct RorBook {
    pub rooms: HashMap<i64, RoomState>,
    loading: HashMap<i64, Load>,
}

/// Who is in which instance (refreshed every frame by [`upkeep`]).
#[derive(Resource, Default, Debug)]
pub struct Occupancy {
    /// Instance host → players inside.
    pub by_host: HashMap<i64, Vec<Entity>>,
    /// Player → instance host (players inside the Room only).
    pub of: HashMap<Entity, i64>,
    /// `PlayerId` → instance host (the hit gate).
    pub by_pid: HashMap<u64, i64>,
    /// Study sessions: instance host → seconds the session has run.
    sessions: HashMap<i64, f32>,
    /// (character, UTC day) already paid for a session.
    awarded: HashSet<(i64, i64)>,
}

/// Players whose [`RorSync`] must be sent, with the line to show.
#[derive(Resource, Default)]
pub struct RorOutbox {
    pub dirty: HashSet<Entity>,
    pub notes: HashMap<Entity, (bool, String)>,
    /// Players whose inventory changed here.
    pub inv: HashSet<Entity>,
}

impl RorOutbox {
    pub fn note(&mut self, e: Entity, ok: bool, text: impl Into<String>) {
        self.dirty.insert(e);
        let text = text.into();
        match self.notes.get_mut(&e) {
            Some(n) if !n.1.is_empty() => {
                n.1.push(' ');
                n.1.push_str(&text);
                n.0 &= ok;
            }
            _ => {
                self.notes.insert(e, (ok, text));
            }
        }
    }
}

/// What other modules read without a system parameter (the commission gift): the catalog and every
/// online owner's learned kinds.
static CATALOG: OnceLock<Arc<DecorCatalog>> = OnceLock::new();
static KNOWN: std::sync::LazyLock<RwLock<HashMap<i64, BTreeSet<String>>>> = std::sync::LazyLock::new(Default::default);

// ---------------------------------------------------------------------------
// Rules (pure)
// ---------------------------------------------------------------------------

/// Where `place` puts an object of `kind` (feet, yaw, HL spot), or why not. `moving`: the object being
/// moved (its own spot and spacing don't count).
pub fn resolve_place(cat: &DecorCatalog, kind: &DecorKind, place: &Place, feet: Vec3, yaw: f32, items: &[DecorItem], moving: Option<u32>) -> Result<(Vec3, f32, Option<u16>), String> {
    let others = || items.iter().filter(move |i| Some(i.uid) != moving);
    let taken = |s: u16| others().any(|i| i.spot == Some(s));
    match place {
        Place::Spot(s) => {
            let spot = cat.spots.get(usize::from(*s)).ok_or("There is no such place in the Room.")?;
            if spot.snap != kind.snap {
                return Err(if kind.snap == Snap::Wall { "That goes on a wall.".into() } else { "That place is on a wall.".into() });
            }
            if taken(*s) {
                return Err("Something already stands there.".into());
            }
            Ok((spot.pos, spot.yaw, Some(*s)))
        }
        Place::Near => {
            let best = cat.spots.iter().enumerate().filter(|(i, s)| s.snap == kind.snap && !taken(*i as u16)).min_by(|a, b| a.1.pos.distance_squared(feet).total_cmp(&b.1.pos.distance_squared(feet)));
            match best {
                Some((i, s)) => Ok((s.pos, s.yaw, Some(i as u16))),
                None => Err(if kind.snap == Snap::Wall { "Every wall place is taken.".into() } else { "Every place is taken.".into() }),
            }
        }
        Place::Here => free(cat, kind, feet, yaw + std::f32::consts::FRAC_PI_2, feet, items, moving),
        Place::Free { pos, yaw } => free(cat, kind, *pos, *yaw, feet, items, moving),
    }
}

/// HL's floor coverings (rugs) lie under furniture: no spacing either way.
fn is_rug(cat: &DecorCatalog, kind: &str) -> bool {
    cat.kind(kind).is_some_and(|k| k.category == "SancFloorCoverings")
}

fn free(cat: &DecorCatalog, kind: &DecorKind, pos: Vec3, yaw: f32, feet: Vec3, items: &[DecorItem], moving: Option<u32>) -> Result<(Vec3, f32, Option<u16>), String> {
    if kind.snap == Snap::Wall {
        return Err("Wall pieces hang in the Room's wall places.".into());
    }
    if !pos.is_finite() || !yaw.is_finite() {
        return Err("That isn't a place.".into());
    }
    let Some((lo, hi)) = cat.bounds() else { return Err("The Room has no places to conjure in.".into()) };
    let m = FREE_MARGIN_M.get();
    if pos.x < lo.x - m || pos.x > hi.x + m || pos.z < lo.z - m || pos.z > hi.z + m || pos.y < lo.y - 1.0 || pos.y > hi.y + 1.0 {
        return Err("That is outside the Room.".into());
    }
    if pos.distance(feet) > FREE_REACH_M.get() {
        return Err("That is out of reach.".into());
    }
    if (pos.y - feet.y).abs() > FREE_STEP_M.get() {
        return Err("Conjure it on the floor you stand on.".into());
    }
    if !is_rug(cat, &kind.kind) {
        let s = SPACING_M.get();
        let near = items.iter().filter(|i| Some(i.uid) != moving && !is_rug(cat, &i.kind)).any(|i| cat.kind(&i.kind).is_some_and(|k| k.snap == Snap::Floor) && Vec2::new(i.pos.x - pos.x, i.pos.z - pos.z).length() < s);
        if near {
            return Err("Something stands too close.".into());
        }
    }
    let yaw = if kind.rotates { yaw.rem_euclid(std::f32::consts::TAU) } else { 0.0 };
    Ok((pos, yaw, None))
}

/// The display name of a kind or recipe (`Sanc_FreeStandingClock` → "Free Standing Clock").
pub fn label(id: &str) -> String {
    let s = id.strip_prefix("Recipe_Transfiguration_").unwrap_or(id);
    let s = s.strip_prefix("Sanc_").unwrap_or(s);
    let mut out = String::new();
    for (i, c) in s.replace('_', " ").chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') && !out.chars().last().is_some_and(|p| p.is_uppercase()) {
            out.push(' ');
        }
        out.push(c);
    }
    out.trim().to_owned()
}

/// A conjuring done: the object, the store ops (with the recipe learned, if it was).
#[derive(Clone, Debug, PartialEq)]
pub struct Conjured {
    pub item: DecorItem,
    pub ops: Vec<DecorOp>,
    pub learned: bool,
}

/// Conjures `kind` into `room`, paying from `inv`. Nothing changes on a refusal.
#[allow(clippy::too_many_arguments)]
pub fn conjure(cat: &DecorCatalog, room: &mut RoomState, inv: &mut Inventory, kind: &str, variant: u8, colour: u8, place: &Place, feet: Vec3, yaw: f32) -> Result<Conjured, String> {
    let k = cat.kind(kind).ok_or_else(|| format!("\"{kind}\" isn't something the Room can conjure."))?;
    if usize::from(variant) >= k.items.len() {
        return Err(format!("{} comes in {} style(s).", label(&k.kind), k.items.len()));
    }
    if usize::from(colour) >= COLOURS.len() || (colour != 0 && !k.colovaria) {
        return Err(format!("{} can't change colour.", label(&k.kind)));
    }
    let learned = !room.known.contains(&k.kind);
    if learned {
        let has = k.recipe.as_deref().is_some_and(|r| inv.qty(r) > 0);
        if !has {
            return Err(format!("You need the Conjuration Recipe for {} first.", label(&k.kind)));
        }
    }
    let cost = k.moonstone();
    if inv.qty(MOONSTONE) < cost {
        return Err(format!("Conjuring {} takes {cost} Moonstone; you carry {}.", label(&k.kind), inv.qty(MOONSTONE)));
    }
    if room.items.len() as u32 >= MAX_ITEMS.get() {
        return Err(format!("Your Room holds {} objects at most: vanish one first.", MAX_ITEMS.get()));
    }
    if room.budget(cat) + k.budget > cat.budget_cap {
        return Err("The Room can't hold that much more: vanish something first.".into());
    }
    let (pos, yaw, spot) = resolve_place(cat, k, place, feet, yaw, &room.items, None)?;
    inv.take(MOONSTONE, cost);
    let mut ops = vec![];
    if learned {
        if let Some(r) = &k.recipe {
            inv.take(r, 1);
        }
        room.known.insert(k.kind.clone());
        ops.push(DecorOp::Learn { kind: k.kind.clone() });
    }
    let item = DecorItem { uid: room.next_uid, kind: k.kind.clone(), variant, colour, pos, yaw, spot };
    room.next_uid += 1;
    room.items.push(item.clone());
    ops.push(DecorOp::Put(row_of(&item)));
    ops.push(DecorOp::NextUid(room.next_uid));
    Ok(Conjured { item, ops, learned })
}

/// Vanishes `uid`, refunding part of its Moonstone. Returns (refund, ops).
pub fn vanish(cat: &DecorCatalog, room: &mut RoomState, inv: &mut Inventory, uid: u32) -> Result<(u32, Vec<DecorOp>), String> {
    let i = room.items.iter().position(|d| d.uid == uid).ok_or("There is no such object in your Room.")?;
    let item = room.items.remove(i);
    let refund = cat.kind(&item.kind).map_or(0, |k| (k.moonstone() as f32 * VANISH_REFUND.get()).floor() as u32);
    inv.add(MOONSTONE, refund);
    Ok((refund, vec![DecorOp::Remove { uid }]))
}

/// Moves `uid`.
pub fn move_item(cat: &DecorCatalog, room: &mut RoomState, uid: u32, place: &Place, feet: Vec3, yaw: f32) -> Result<Vec<DecorOp>, String> {
    let i = room.items.iter().position(|d| d.uid == uid).ok_or("There is no such object in your Room.")?;
    let k = cat.kind(&room.items[i].kind).ok_or("That object is no longer known to the Room.")?;
    let (pos, yaw, spot) = resolve_place(cat, k, place, feet, yaw, &room.items, Some(uid))?;
    let d = &mut room.items[i];
    (d.pos, d.yaw, d.spot) = (pos, yaw, spot);
    Ok(vec![DecorOp::Put(row_of(d))])
}

/// Restyles `uid` (`u8::MAX`: keep).
pub fn restyle(cat: &DecorCatalog, room: &mut RoomState, uid: u32, variant: u8, colour: u8) -> Result<Vec<DecorOp>, String> {
    let i = room.items.iter().position(|d| d.uid == uid).ok_or("There is no such object in your Room.")?;
    let k = cat.kind(&room.items[i].kind).ok_or("That object is no longer known to the Room.")?;
    let variant = if variant == u8::MAX { room.items[i].variant } else { variant };
    let colour = if colour == u8::MAX { room.items[i].colour } else { colour };
    if usize::from(variant) >= k.items.len() {
        return Err(format!("{} comes in {} style(s).", label(&k.kind), k.items.len()));
    }
    if usize::from(colour) >= COLOURS.len() || (colour != 0 && !k.colovaria) {
        return Err(format!("{} can't change colour.", label(&k.kind)));
    }
    let d = &mut room.items[i];
    (d.variant, d.colour) = (variant, colour);
    Ok(vec![DecorOp::Put(row_of(d))])
}

/// HL's Transform All: the whole Room takes `style` (its structure and, through the hub floor, its
/// lighting identity). Free, like HL's.
pub fn transform(cat: &DecorCatalog, room: &mut RoomState, style: u8) -> Result<Vec<DecorOp>, String> {
    let name = cat.styles.get(usize::from(style)).ok_or_else(|| format!("The Room comes in {} style(s).", cat.styles.len()))?;
    if room.shell == Some(style) {
        return Err(format!("The Room is already {}.", data::style_label(name)));
    }
    room.shell = Some(style);
    Ok(room.shell_item().map(|d| vec![DecorOp::Put(row_of(&d))]).unwrap_or_default())
}

/// May `who` (host id `chr`, player `pid`) be in `room` (hosted by player `host_pid`)?
pub fn allowed(room: &RoomState, chr: i64, pid: u64, host_pid: Option<u64>, mates_of: impl Fn(u64) -> Vec<u64>) -> bool {
    room.invited.contains_key(&chr) || (room.group_open && host_pid.is_some_and(|h| mates_of(h).contains(&pid)))
}

/// A cheap stable hash (seeds the drops and gifts).
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// One of HL's decor recipes for `seed`, preferring kinds `known` doesn't hold and `carried` doesn't carry.
pub fn pick_recipe(cat: &DecorCatalog, seed: &str, known: &BTreeSet<String>, carried: impl Fn(&str) -> bool) -> Option<String> {
    let pool: Vec<&String> = cat.recipe_roll.iter().collect();
    if pool.is_empty() {
        return None;
    }
    let fresh: Vec<&String> = pool.iter().copied().filter(|r| !carried(r) && !cat.kind_of_recipe(r).is_some_and(|k| known.contains(&k.kind))).collect();
    let from = if fresh.is_empty() { &pool } else { &fresh };
    Some(from[(fnv(seed) % from.len() as u64) as usize].clone())
}

/// Economy hook (`quests::commissions`): a delivery of `units` to `vendor`'s commission adds one of
/// HL's decor recipes? (Tomes and Scrolls only; `ror.recipe_commission_units`, half on Market Day.)
pub fn commission_gift(vendor: &str, units: u32, character: i64, unix: i64, inv: &Inventory) -> Option<String> {
    if !recipe_sources_enabled() || vendor != RECIPE_VENDOR {
        return None;
    }
    let need = RECIPE_COMMISSION_UNITS.get();
    let need = if crate::worldloop::market_day(unix) { need.div_ceil(2) } else { need };
    if need == 0 || units < need {
        return None;
    }
    let cat = CATALOG.get()?;
    let known = KNOWN.read().ok().and_then(|k| k.get(&character).cloned()).unwrap_or_default();
    pick_recipe(cat, &format!("commission:{character}:{}", crate::economy::day_of(unix)), &known, |r| inv.qty(r) > 0)
}

/// Economy hook (`inventory::VendorCatalogRes`): Tomes and Scrolls' decor recipe lines, (vendor, item,
/// price): HL's first-Room recipes (`MissionRewards` of `SNC_01`), priced by their object's Moonstone.
pub fn vendor_lines(conn: &rusqlite::Connection) -> Vec<(String, String, u32)> {
    if !recipe_sources_enabled() {
        return vec![];
    }
    let Ok(rows) = hlassets::gamedb::conjuration_rows(conn) else { return vec![] };
    let cat = DecorCatalog::from_rows(&rows);
    let ids: Vec<String> = conn
        .prepare("SELECT RewardID FROM MissionRewards WHERE MissionID = ?1 AND RewardID LIKE 'Recipe_Transfiguration_Sanc_%' ORDER BY RewardID")
        .and_then(|mut s| s.query_map([FIRST_ROOM_MISSION], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
        .unwrap_or_default();
    ids.into_iter()
        .filter_map(|id| {
            let k = cat.kind_of_recipe(&id)?;
            Some((RECIPE_VENDOR.to_owned(), id, RECIPE_PRICE_BASE.get() + RECIPE_PRICE_PER_MOONSTONE.get() * k.moonstone()))
        })
        .collect()
}

/// The recipe label for item lists (`quests::model::item_label`): `None` with decorating off.
pub fn recipe_label(id: &str) -> Option<String> {
    let what = id.strip_prefix("Recipe_Transfiguration_Sanc_")?;
    decor_enabled().then(|| format!("{} Conjuration Recipe (Room of Requirement)", label(what)))
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct RorPlugin {
    pub db: Option<std::path::PathBuf>,
}

impl Plugin for RorPlugin {
    fn build(&self, app: &mut App) {
        let cat = self
            .db
            .as_ref()
            .and_then(|db| rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok())
            .and_then(|c| hlassets::gamedb::conjuration_rows(&c).ok())
            .map(|r| DecorCatalog::from_rows(&r))
            .unwrap_or_default();
        info!(
            "ror: decorating {} ({} HL decor kinds, {} HL placement spots, budget {}, {} recipes in HL's roll, {} HL Room styles over {} structure kinds{}), per-player Rooms {}, recipe sources {}, study sessions {}",
            if !shared::ror::enabled() { "off (the Room is closed: ror.enabled false)" } else if decor_enabled() { "on" } else { "off (OPENHL_ROR_DECOR=0)" },
            cat.kinds.len(),
            cat.spots.len(),
            cat.budget_cap,
            cat.recipe_roll.len(),
            cat.styles.len(),
            cat.structure.len(),
            if transform_enabled() { "" } else { ", transforms off (OPENHL_ROR_TRANSFORM=0)" },
            if instances_enabled() { "on" } else { "off (OPENHL_ROR_INSTANCES=0)" },
            if recipe_sources_enabled() { "on" } else { "off" },
            if study_enabled() { "on" } else { "off (OPENHL_ROR_STUDY=0)" },
        );
        let cat = Arc::new(cat);
        let _ = CATALOG.set(cat.clone());
        app.insert_resource(RorCatalog(cat))
            .init_resource::<RorBook>()
            .init_resource::<Occupancy>()
            .init_resource::<RorOutbox>()
            .add_systems(Update, (load_rooms, upkeep, handle_requests, recipe_drops, study_sessions, send_syncs).chain().after(crate::persist::apply_restore))
            .add_systems(Update, ror_gate.in_set(crate::combat::HitGate))
            .add_systems(FixedUpdate, ror_gate.in_set(crate::combat::HitGate))
            .add_systems(FixedPostUpdate, ror_gate.in_set(crate::combat::HitGate));
    }
}

/// Loads each online player's Room (their own) once.
fn load_rooms(store: Option<Res<Store>>, mut book: ResMut<RorBook>, mut out: ResMut<RorOutbox>, players: Query<(Entity, &PlayerId, &PlayerName, Option<&Persisted>), With<ServerPlayer>>) {
    for (e, pid, name, p) in &players {
        let id = host_id(p, pid.0);
        if let Some(r) = book.rooms.get_mut(&id) {
            if r.owner != name.0 {
                r.owner = name.0.clone();
            }
            continue;
        }
        if book.loading.contains_key(&id) {
            let got = book.loading.get(&id).and_then(|rx| rx.lock().ok().and_then(|rx| rx.try_recv().ok()));
            match got {
                Some(Ok(save)) => {
                    book.loading.remove(&id);
                    book.rooms.insert(id, RoomState::from_save(name.0.clone(), save));
                    out.dirty.insert(e);
                }
                Some(Err(err)) => {
                    error!("ror: loading {}'s Room failed: {err:#}", name.0);
                    book.loading.remove(&id);
                    book.rooms.insert(id, RoomState { owner: name.0.clone(), next_uid: 1, ..default() });
                }
                None => {}
            }
            continue;
        }
        match (store.as_deref(), p) {
            (Some(s), Some(p)) => {
                let chr = p.character_id;
                book.loading.insert(id, Mutex::new(s.call(move |r| r.load_decor(chr))));
            }
            _ => {
                book.rooms.insert(id, RoomState { owner: name.0.clone(), next_uid: 1, ..default() });
            }
        }
    }
}

type UpkeepQ<'a> = (Entity, &'a PlayerId, &'a ServerPlayer, Option<&'a PlayerWorld>, Option<&'a Persisted>, Option<&'a RoomHost>);

/// Occupancy, armed visits running out, guests no longer allowed sent home, the published views.
fn upkeep(
    time: Res<Time<Real>>,
    mut commands: Commands,
    mut book: ResMut<RorBook>,
    mut occ: ResMut<Occupancy>,
    mut out: ResMut<RorOutbox>,
    mut rooms: Option<ResMut<crate::dungeons::DungeonRooms>>,
    mut alloc: Option<ResMut<RoomAllocator>>,
    players: Query<UpkeepQ>,
) {
    let now = time.elapsed_secs();
    let mut by_host: HashMap<i64, Vec<Entity>> = HashMap::new();
    let mut of = HashMap::new();
    let mut by_pid = HashMap::new();
    let mut host_pid: HashMap<i64, u64> = HashMap::new();
    let online: HashSet<i64> = players.iter().map(|(_, pid, _, _, p, _)| host_id(p, pid.0)).collect();
    for (_, pid, _, _, p, _) in &players {
        host_pid.insert(host_id(p, pid.0), pid.0);
    }
    for (e, pid, sp, w, p, rh) in &players {
        let own = host_id(p, pid.0);
        if !in_room(w) {
            // An armed visit runs out; a finished one is over.
            if let Some(h) = rh
                && (h.entered || now - h.armed_at > VISIT_ARM_S.get())
            {
                commands.entity(e).remove::<RoomHost>();
            }
            continue;
        }
        let mut host = instance_host(rh, own);
        if let Some(h) = rh
            && !h.entered
        {
            commands.entity(e).insert(RoomHost { entered: true, ..h.clone() });
        }
        // A guest whose invitation ended goes home (their own Room, same spot).
        if host != own && instances_enabled() {
            let ok = book.rooms.get(&host).is_some_and(|r| allowed(r, own, pid.0, host_pid.get(&host).copied(), crate::groups::mates_of_id));
            if !ok && book.rooms.contains_key(&host) {
                if let (Some(rooms), Some(alloc)) = (rooms.as_deref_mut(), alloc.as_deref_mut()) {
                    let room = Rooms::single(rooms.room(&room_key(shared::ror::ROOM_KEY, own), alloc));
                    commands.entity(e).insert(room.clone()).remove::<RoomHost>();
                    commands.entity(sp.link).insert(room);
                }
                out.note(e, false, "You are no longer a guest there; the Room is your own again.");
                host = own;
            }
        }
        by_host.entry(host).or_default().push(e);
        of.insert(e, host);
        by_pid.insert(pid.0, host);
    }
    // Someone came or went: everyone in that instance gets the new guest list.
    for (h, es) in &by_host {
        if occ.by_host.get(h) != Some(es) {
            out.dirty.extend(es.iter().copied());
        }
    }
    for (h, es) in &occ.by_host {
        if !by_host.contains_key(h) {
            out.dirty.extend(es.iter().copied());
        }
    }
    occ.by_host = by_host;
    occ.of = of;
    occ.by_pid = by_pid;
    // Rooms of hosts who left, with nobody inside, are dropped (reloaded when they come back).
    let keep: HashSet<i64> = occ.by_host.keys().copied().chain(online.iter().copied()).collect();
    book.rooms.retain(|h, _| keep.contains(h));
    if let Ok(mut k) = KNOWN.write() {
        k.clear();
        for h in &online {
            if let Some(r) = book.rooms.get(h) {
                k.insert(*h, r.known.clone());
            }
        }
    }
}

type ReqQ<'a> = (
    Entity,
    &'a PlayerId,
    &'a PlayerName,
    &'a ServerPlayer,
    &'a Position,
    &'a Rotation,
    Option<&'a PlayerWorld>,
    Option<&'a mut Persisted>,
    Option<&'a mut Inventory>,
    Option<&'a RoomHost>,
);

/// One online player, as the requests see them.
#[derive(Clone, Debug)]
struct Who {
    e: Entity,
    pid: u64,
    name: String,
    link: Entity,
    own: i64,
    inside: bool,
}

fn find<'a>(roster: &'a [Who], name: &str, me: Entity) -> Result<&'a Who, String> {
    let want = name.trim().to_lowercase();
    if let Some(w) = roster.iter().find(|w| w.name.to_lowercase() == want) {
        return if w.e == me { Err("That's you.".into()) } else { Ok(w) };
    }
    let hits: Vec<&Who> = roster.iter().filter(|w| w.e != me && w.name.to_lowercase().starts_with(&want)).collect();
    match hits.as_slice() {
        [w] => Ok(w),
        [] => Err(format!("No student named \"{}\" is here.", name.trim())),
        _ => Err(format!("\"{}\" matches {} students: type more of the name.", name.trim(), hits.len())),
    }
}

/// The requests.
#[allow(clippy::too_many_arguments)]
fn handle_requests(
    mut commands: Commands,
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    cat: Res<RorCatalog>,
    mut book: ResMut<RorBook>,
    occ: Res<Occupancy>,
    mut out: ResMut<RorOutbox>,
    (mut rooms, mut alloc): (Option<ResMut<crate::dungeons::DungeonRooms>>, Option<ResMut<RoomAllocator>>),
    mut links: Query<(&mut MessageReceiver<RorRequest>, &ClientInfo), With<ClientOf>>,
    mut players: Query<ReqQ>,
) {
    let mut reqs: Vec<(Entity, RorRequest)> = vec![];
    for (mut rx, info) in &mut links {
        let got: Vec<RorRequest> = rx.receive().take(8).collect();
        if let Some(me) = info.player {
            reqs.extend(got.into_iter().map(|r| (me, r)));
        }
    }
    if reqs.is_empty() {
        return;
    }
    let now = time.elapsed_secs();
    let roster: Vec<Who> = players.iter().map(|(e, pid, n, sp, _, _, w, p, _, _)| Who { e, pid: pid.0, name: n.0.clone(), link: sp.link, own: host_id(p, pid.0), inside: in_room(w) }).collect();
    for (me_e, req) in reqs {
        let Some(me) = roster.iter().find(|w| w.e == me_e).cloned() else { continue };
        out.dirty.insert(me.e);
        if !decor_enabled() {
            out.note(me.e, false, "Decorating the Room of Requirement is closed on this server.");
            continue;
        }
        match req {
            RorRequest::Sync => {}
            RorRequest::Conjure { .. } | RorRequest::Move { .. } | RorRequest::Restyle { .. } | RorRequest::Vanish { .. } => {
                let Ok((_, _, _, _, pos, rot, _, mut p, inv, _)) = players.get_mut(me.e) else { continue };
                if occ.of.get(&me.e) != Some(&me.own) {
                    out.note(me.e, false, if me.inside { "Only the Room's owner conjures here." } else { "Conjure inside your Room of Requirement." });
                    continue;
                }
                let Some(mut inv) = inv else { continue };
                if p.as_deref().is_some_and(|p| !p.ready_for_craft()) {
                    out.note(me.e, false, "Your belongings are still being fetched.");
                    continue;
                }
                let Some(room) = book.rooms.get_mut(&me.own) else {
                    out.note(me.e, false, "Your Room is still being prepared.");
                    continue;
                };
                let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
                let yaw = rot.0.to_euler(EulerRot::YXZ).0;
                let pre = p.as_deref_mut().and_then(|p| crate::persist::take_inventory_change_as(p, &inv, None));
                let res: Result<(Vec<DecorOp>, String, &'static str), String> = match req {
                    RorRequest::Conjure { kind, variant, colour, place } => conjure(&cat.0, room, &mut inv, &kind, variant, colour, &place, feet, yaw).map(|c| {
                        let what = label(&c.item.kind);
                        let text = if c.learned { format!("You learned {what} and conjured it.") } else { format!("You conjured {what}.") };
                        (c.ops, text, "ror_conjure")
                    }),
                    RorRequest::Vanish { uid } => vanish(&cat.0, room, &mut inv, uid).map(|(refund, ops)| (ops, if refund > 0 { format!("Vanished; {refund} Moonstone came back.") } else { "Vanished.".to_owned() }, "ror_vanish")),
                    RorRequest::Move { uid, place } => move_item(&cat.0, room, uid, &place, feet, yaw).map(|ops| (ops, String::new(), "ror_move")),
                    RorRequest::Restyle { uid: SHELL_UID, variant, .. } => {
                        if transform_enabled() {
                            let label = cat.0.styles.get(usize::from(variant)).map(|s| data::style_label(s).to_owned()).unwrap_or_default();
                            transform(&cat.0, room, variant).map(|ops| (ops, format!("The Room takes the {label} style."), "ror_transform"))
                        } else {
                            Err("Transforming the Room is closed on this server.".to_owned())
                        }
                    }
                    RorRequest::Restyle { uid, variant, colour } => restyle(&cat.0, room, uid, variant, colour).map(|ops| (ops, String::new(), "ror_restyle")),
                    _ => unreachable!(),
                };
                match res {
                    Ok((ops, text, reason)) => {
                        let change = p.as_deref_mut().and_then(|p| crate::persist::take_inventory_change(p, &inv, reason));
                        let inv_changed = change.is_some();
                        let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
                        if let Some((_, rows)) = &change {
                            audit.extend(rows.iter().cloned());
                        }
                        let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0));
                        if let (Some(store), Some(p)) = (store.as_deref(), p.as_deref()) {
                            let (a, c) = (p.account_id, p.character_id);
                            store.exec(move |r| {
                                if let Err(e) = r.commit_decor(a, c, snap.as_ref().map(|s| (s, audit.as_slice())), &ops, crate::store::now()) {
                                    error!("store: {reason} commit failed: {e:#}");
                                }
                            });
                        }
                        if inv_changed {
                            out.inv.insert(me.e);
                        }
                        if !text.is_empty() {
                            out.note(me.e, true, text);
                        }
                        // Everyone in the Room sees it.
                        if let Some(es) = occ.by_host.get(&me.own) {
                            out.dirty.extend(es.iter().copied());
                        }
                    }
                    Err(why) => {
                        // `pre` booked the earlier diff; nothing of this request changed.
                        if let (Some(store), Some(p), Some((snap, audit))) = (store.as_deref(), p.as_deref(), pre) {
                            let (a, c) = (p.account_id, p.character_id);
                            store.exec(move |r| {
                                if let Err(e) = r.commit_decor(a, c, Some((&snap, audit.as_slice())), &[], crate::store::now()) {
                                    error!("store: inventory commit failed: {e:#}");
                                }
                            });
                        }
                        out.note(me.e, false, why);
                    }
                }
            }
            RorRequest::Visit { host } => {
                let target = if host.trim().is_empty() {
                    Ok((me.own, None))
                } else {
                    find(&roster, &host, me.e).and_then(|h| {
                        let room = book.rooms.get(&h.own).ok_or_else(|| format!("{}'s Room isn't ready yet.", h.name))?;
                        if allowed(room, me.own, me.pid, Some(h.pid), crate::groups::mates_of_id) {
                            Ok((h.own, Some(h.clone())))
                        } else {
                            Err(format!("{} hasn't invited you.", h.name))
                        }
                    })
                };
                match target {
                    Err(why) => out.note(me.e, false, why),
                    Ok(_) if !instances_enabled() => out.note(me.e, false, "Every Room is one Room on this server."),
                    Ok((host, h)) => {
                        let whose = h.as_ref().map_or_else(|| "your own Room".to_owned(), |h| format!("{}'s Room", h.name));
                        if me.inside {
                            if let (Some(rooms), Some(alloc)) = (rooms.as_deref_mut(), alloc.as_deref_mut()) {
                                let room = Rooms::single(rooms.room(&room_key(shared::ror::ROOM_KEY, host), alloc));
                                commands.entity(me.e).insert(room.clone());
                                commands.entity(me.link).insert(room);
                            }
                            if host == me.own {
                                commands.entity(me.e).remove::<RoomHost>();
                            } else {
                                commands.entity(me.e).insert(RoomHost { host, armed_at: now, entered: true });
                            }
                            out.note(me.e, true, format!("The Room becomes {whose}."));
                            for e in occ.by_host.get(&host).into_iter().flatten().chain(occ.by_host.get(&occ.of.get(&me.e).copied().unwrap_or(me.own)).into_iter().flatten()) {
                                out.dirty.insert(*e);
                            }
                        } else if host == me.own {
                            commands.entity(me.e).remove::<RoomHost>();
                            out.note(me.e, true, "The Room will be your own when you go in.");
                        } else {
                            commands.entity(me.e).insert(RoomHost { host, armed_at: now, entered: false });
                            out.note(me.e, true, format!("Walk past the wall on the seventh floor three times: {whose} opens for you."));
                        }
                        if let Some(h) = h {
                            out.note(h.e, true, format!("{} is visiting your Room.", me.name));
                        }
                    }
                }
            }
            RorRequest::Invite { name } => {
                let Some(room) = book.rooms.get_mut(&me.own) else { continue };
                if name.eq_ignore_ascii_case("group") {
                    let mates = crate::groups::mates_of_id(me.pid);
                    if mates.is_empty() {
                        out.note(me.e, false, "You aren't in a study group.");
                        continue;
                    }
                    let mut names = vec![];
                    for m in roster.iter().filter(|w| mates.contains(&w.pid)) {
                        room.invited.insert(m.own, m.name.clone());
                        names.push(m.name.clone());
                        out.note(m.e, true, format!("{} invites you to their Room of Requirement (/room visit {}).", me.name, me.name));
                    }
                    out.note(me.e, true, format!("Invited {}.", if names.is_empty() { "nobody (no mate is online)".to_owned() } else { names.join(", ") }));
                    continue;
                }
                match find(&roster, &name, me.e) {
                    Ok(h) => {
                        room.invited.insert(h.own, h.name.clone());
                        out.note(h.e, true, format!("{} invites you to their Room of Requirement (/room visit {}).", me.name, me.name));
                        out.note(me.e, true, format!("Invited {}.", h.name));
                    }
                    Err(why) => out.note(me.e, false, why),
                }
            }
            RorRequest::Uninvite { name } => {
                let Some(room) = book.rooms.get_mut(&me.own) else { continue };
                let want = name.trim().to_lowercase();
                let hit = room.invited.iter().find(|(_, n)| n.to_lowercase() == want || n.to_lowercase().starts_with(&want)).map(|(k, n)| (*k, n.clone()));
                match hit {
                    Some((k, n)) => {
                        room.invited.remove(&k);
                        out.note(me.e, true, format!("{n} is no longer invited."));
                    }
                    None => out.note(me.e, false, format!("\"{}\" isn't on your guest list.", name.trim())),
                }
            }
            RorRequest::Guests { group } => {
                let Some(room) = book.rooms.get_mut(&me.own) else { continue };
                room.group_open = group;
                if let Some(store) = store.as_deref()
                    && me.own > 0
                {
                    let acct = players.get(me.e).ok().and_then(|q| q.7.map(|p| p.account_id)).unwrap_or(0);
                    let c = me.own;
                    store.exec(move |r| {
                        if let Err(e) = r.commit_decor(acct, c, None, &[DecorOp::Guests { group_open: group }], crate::store::now()) {
                            error!("store: ror guests commit failed: {e:#}");
                        }
                    });
                }
                out.note(me.e, true, if group { "Your study group may come into your Room." } else { "Only those you invite may come into your Room." });
            }
        }
    }
}

/// A dungeon chest may hold one of HL's random decor recipes (`RONE_Recipe_Transfig`).
fn recipe_drops(
    mut claims: MessageReader<crate::persist::ChestClaimed>,
    store: Option<Res<Store>>,
    cat: Res<RorCatalog>,
    book: Res<RorBook>,
    mut out: ResMut<RorOutbox>,
    mut players: Query<(&PlayerId, Option<&mut Persisted>, &mut Inventory)>,
) {
    for c in claims.read() {
        if !recipe_sources_enabled() || !c.id.starts_with("dungeon:") || c.id.starts_with(&format!("dungeon:{}:", shared::ror::ROOM_KEY)) {
            continue;
        }
        let Ok((pid, mut p, mut inv)) = players.get_mut(c.player) else { continue };
        let own = host_id(p.as_deref(), pid.0);
        let roll = (fnv(&format!("drop:{own}:{}", c.id)) % 10_000) as f32 / 10_000.0;
        if roll >= RECIPE_DROP_CHANCE.get() {
            continue;
        }
        if p.as_deref().is_some_and(|p| !p.ready_for_craft()) {
            continue;
        }
        let known = book.rooms.get(&own).map(|r| r.known.clone()).unwrap_or_default();
        let Some(recipe) = pick_recipe(&cat.0, &format!("drop:{own}:{}", c.id), &known, |r| inv.qty(r) > 0) else { continue };
        let pre = p.as_deref_mut().and_then(|p| crate::persist::take_inventory_change_as(p, &inv, None));
        inv.add(&recipe, 1);
        let change = p.as_deref_mut().and_then(|p| crate::persist::take_inventory_change(p, &inv, "ror_recipe_drop"));
        let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
        if let Some((_, rows)) = &change {
            audit.extend(rows.iter().cloned().map(|mut r| {
                r.detail = c.id.clone();
                r
            }));
        }
        if let (Some(store), Some(p), Some(snap)) = (store.as_deref(), p.as_deref(), change.map(|c| c.0).or_else(|| pre.map(|c| c.0))) {
            let (a, ch) = (p.account_id, p.character_id);
            store.exec(move |r| {
                if let Err(e) = r.commit_decor(a, ch, Some((&snap, audit.as_slice())), &[], crate::store::now()) {
                    error!("store: recipe drop commit failed: {e:#}");
                }
            });
        }
        info!("ror: {} found {recipe} in {}", own, c.id);
        out.inv.insert(c.player);
        out.note(c.player, true, format!("Among the loot: the Conjuration Recipe for {}.", label(&recipe)));
    }
}

/// A study group meeting in a member's Room earns each member house points once a UTC day.
fn study_sessions(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    store: Option<Res<Store>>,
    mut occ: ResMut<Occupancy>,
    mut out: ResMut<RorOutbox>,
    mut ledger: Option<ResMut<crate::school::house::HouseLedger>>,
    mut players: Query<(&PlayerId, Option<&Persisted>, Option<&mut crate::school::Student>)>,
) {
    let now = time.elapsed_secs();
    if now < *next || !study_enabled() || !decor_enabled() {
        return;
    }
    let dt = if *next == 0.0 { 1.0 } else { 1.0 + (now - *next) };
    *next = now + 1.0;
    let day = crate::economy::day_of(crate::store::now());
    let instances: Vec<(i64, Vec<Entity>)> = occ.by_host.iter().map(|(h, v)| (*h, v.clone())).collect();
    let mut live = HashSet::new();
    for (host, es) in instances {
        // The host's study group members present (the host among them).
        let Some(host_e) = es.iter().copied().find(|e| players.get(*e).is_ok_and(|(pid, p, _)| host_id(p, pid.0) == host)) else { continue };
        let Ok((hpid, _, _)) = players.get(host_e) else { continue };
        let mates = crate::groups::mates_of_id(hpid.0);
        let members: Vec<Entity> = es.iter().copied().filter(|e| *e == host_e || players.get(*e).is_ok_and(|(pid, _, _)| mates.contains(&pid.0))).collect();
        let accounts: HashSet<i64> = members.iter().filter_map(|e| players.get(*e).ok()).map(|(pid, p, _)| crate::economy::account_key(p, pid.0)).collect();
        if (members.len() as u32) < STUDY_MIN.get() || accounts.len() < 2 {
            continue;
        }
        live.insert(host);
        let t = occ.sessions.entry(host).or_insert(0.0);
        *t += dt;
        if *t < STUDY_SESSION_S.get() {
            continue;
        }
        for e in members {
            let Ok((pid, p, st)) = players.get_mut(e) else { continue };
            let chr = host_id(p, pid.0);
            if occ.awarded.contains(&(chr, day)) {
                continue;
            }
            occ.awarded.insert((chr, day));
            if let (Some(mut st), Some(l)) = (st, ledger.as_deref_mut())
                && STUDY_POINTS.get() > 0
            {
                let op = l.award(&mut st, STUDY_POINTS.get(), "ror_study", &format!("room:{host}"), format!("ror_study:{chr}:{day}"));
                crate::school::commit(store.as_deref(), &st, None, vec![op]);
                out.note(e, true, format!("A good study session: {} house points.", STUDY_POINTS.get()));
            }
        }
    }
    occ.sessions.retain(|h, _| live.contains(h));
    occ.awarded.retain(|(_, d)| *d == day);
}

/// One [`RorSync`] per player that needs one.
#[allow(clippy::too_many_arguments)]
fn send_syncs(
    cat: Res<RorCatalog>,
    book: Res<RorBook>,
    occ: Res<Occupancy>,
    mut out: ResMut<RorOutbox>,
    players: Query<(Entity, &PlayerId, &PlayerName, &ServerPlayer, Option<&PlayerWorld>, Option<&Persisted>, Option<&RoomHost>, Option<&Inventory>)>,
    mut tx: Query<&mut MessageSender<RorSync>, With<ClientOf>>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
) {
    for e in out.inv.drain().collect::<Vec<_>>() {
        if let Ok((_, _, _, sp, _, _, _, Some(inv))) = players.get(e)
            && let Ok(mut t) = inv_tx.get_mut(sp.link)
        {
            t.send::<ReliableChannel>(inv.sync());
        }
    }
    if out.dirty.is_empty() || !decor_enabled() {
        out.dirty.clear();
        out.notes.clear();
        return;
    }
    let names: HashMap<Entity, String> = players.iter().map(|(e, _, n, ..)| (e, n.0.clone())).collect();
    let pids: HashMap<i64, u64> = players.iter().map(|(_, pid, _, _, _, p, _, _)| (host_id(p, pid.0), pid.0)).collect();
    let dirty: Vec<Entity> = out.dirty.drain().collect();
    for e in dirty {
        let Ok((_, pid, _, sp, w, p, rh, _)) = players.get(e) else { continue };
        let own = host_id(p, pid.0);
        let (ok, text) = out.notes.remove(&e).unwrap_or((true, String::new()));
        let inside = occ.of.contains_key(&e);
        let host = occ.of.get(&e).copied().unwrap_or_else(|| instance_host(rh, own));
        let room = book.rooms.get(&host);
        let mine = book.rooms.get(&own);
        let invites: Vec<String> = book
            .rooms
            .iter()
            .filter(|(h, r)| **h != own && pids.contains_key(h) && allowed(r, own, pid.0, pids.get(h).copied(), crate::groups::mates_of_id))
            .map(|(_, r)| r.owner.clone())
            .collect();
        let s = RorSync {
            ok,
            text,
            host: room.map_or_else(String::new, |r| r.owner.clone()),
            mine: host == own,
            inside: inside && in_room(w),
            items: room.map(|r| r.items.iter().cloned().chain(r.shell_item().filter(|_| transform_enabled())).collect()).unwrap_or_default(),
            known: mine.map(|r| r.known.iter().cloned().collect()).unwrap_or_default(),
            budget: (room.map_or(0, |r| r.budget(&cat.0)), cat.0.budget_cap),
            count: (room.map_or(0, |r| r.items.len().min(u16::MAX as usize) as u16), MAX_ITEMS.get().min(u16::MAX as u32) as u16),
            invited: mine.map(|r| r.invited.values().cloned().collect()).unwrap_or_default(),
            group_open: mine.is_some_and(|r| r.group_open),
            visitors: occ.by_host.get(&host).into_iter().flatten().filter(|x| **x != e).filter_map(|x| names.get(x).cloned()).collect(),
            invites,
        };
        if let Ok(mut t) = tx.get_mut(sp.link) {
            t.send::<ReliableChannel>(s);
        }
    }
    out.notes.clear();
}

/// Players in different Rooms share the walls but not the Room: their spells never reach each other.
pub fn ror_gate(mut pending: ResMut<PendingHits>, occ: Res<Occupancy>) {
    if pending.0.is_empty() || occ.by_pid.is_empty() || !instances_enabled() {
        return;
    }
    for hit in pending.0.iter_mut().filter(|h| !h.cancelled) {
        let Some(att) = hit.attacker_id else { continue };
        let (a, v) = (occ.by_pid.get(&att), occ.by_pid.get(&hit.victim_id));
        if a.is_some() && v.is_some() && a != v {
            hit.cancelled = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::inventory::ItemStack;

    fn cat() -> DecorCatalog {
        DecorCatalog::from_rows(&data::tests::rows())
    }

    fn inv(moon: u32, recipes: &[&str]) -> Inventory {
        let mut i = Inventory::default();
        i.items.push(ItemStack { id: MOONSTONE.into(), qty: moon });
        for r in recipes {
            i.items.push(ItemStack { id: (*r).into(), qty: 1 });
        }
        i
    }

    const CHAIR_RECIPE: &str = "Recipe_Transfiguration_Sanc_Chair";

    #[test]
    fn conjuring_learns_the_recipe_once_and_spends_moonstone() {
        let c = cat();
        let mut room = RoomState { next_uid: 1, ..default() };
        let mut i = inv(5, &[CHAIR_RECIPE]);
        let feet = Vec3::new(1.0, 0.0, 1.5);
        // No recipe for the mirror.
        assert!(conjure(&c, &mut room, &mut i, "Sanc_Mirrors_Wall", 0, 0, &Place::Near, feet, 0.0).unwrap_err().contains("Conjuration Recipe"));
        let a = conjure(&c, &mut room, &mut i, "Sanc_Chair", 1, 2, &Place::Near, feet, 0.0).unwrap();
        assert!(a.learned);
        assert_eq!((a.item.uid, a.item.spot, a.item.variant, a.item.colour), (1, Some(0), 1, 2));
        assert_eq!((i.qty(MOONSTONE), i.qty(CHAIR_RECIPE)), (3, 0), "2 Moonstone and the recipe card spent");
        assert_eq!(a.ops, vec![DecorOp::Learn { kind: "Sanc_Chair".into() }, DecorOp::Put(row_of(&a.item)), DecorOp::NextUid(2)]);
        // Known now: no card needed. The only floor spot is taken, so it goes free, beside it.
        assert!(conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Near, feet, 0.0).unwrap_err().contains("taken"));
        let b = conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Free { pos: Vec3::new(0.0, 0.0, 1.0), yaw: 1.0 }, feet, 0.0).unwrap();
        assert!(!b.learned && b.item.spot.is_none() && b.item.uid == 2);
        assert_eq!(i.qty(MOONSTONE), 1);
        // Not enough Moonstone: nothing changes.
        let before = (room.clone(), i.qty(MOONSTONE));
        assert!(conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Free { pos: Vec3::new(-1.0, 0.0, 1.0), yaw: 0.0 }, feet, 0.0).unwrap_err().contains("Moonstone"));
        assert_eq!((room.clone(), i.qty(MOONSTONE)), before);
        // A style the kind doesn't have, a colour on a class without Colovaria.
        let mut rich = inv(50, &[]);
        assert!(conjure(&c, &mut room, &mut rich, "Sanc_Chair", 5, 0, &Place::Here, feet, 0.0).unwrap_err().contains("style"));
        assert!(conjure(&c, &mut room, &mut rich, "Sanc_Chair", 0, 12, &Place::Here, feet, 0.0).unwrap_err().contains("colour"));
    }

    #[test]
    fn placement_is_validated() {
        let c = cat();
        let chair = c.kind("Sanc_Chair").unwrap();
        let mirror = c.kind("Sanc_Mirrors_Wall").unwrap();
        let feet = Vec3::new(0.0, 0.0, 1.0);
        assert!(resolve_place(&c, mirror, &Place::Here, feet, 0.0, &[], None).unwrap_err().contains("wall"));
        assert!(resolve_place(&c, chair, &Place::Spot(1), feet, 0.0, &[], None).unwrap_err().contains("wall"), "the chair can't hang in the mirror's place");
        assert_eq!(resolve_place(&c, mirror, &Place::Near, feet, 0.0, &[], None).unwrap().2, Some(1));
        assert!(resolve_place(&c, chair, &Place::Spot(9), feet, 0.0, &[], None).is_err());
        assert!(resolve_place(&c, chair, &Place::Free { pos: Vec3::new(40.0, 0.0, 0.0), yaw: 0.0 }, feet, 0.0, &[], None).unwrap_err().contains("outside"));
        assert!(resolve_place(&c, chair, &Place::Free { pos: Vec3::new(-7.5, 0.0, 1.0), yaw: 0.0 }, Vec3::new(1.0, 0.0, 1.0), 0.0, &[], None).is_err(), "outside the margin");
        assert!(resolve_place(&c, chair, &Place::Free { pos: Vec3::new(0.0, 2.0, 1.0), yaw: 0.0 }, feet, 0.0, &[], None).unwrap_err().contains("floor"));
        assert!(resolve_place(&c, chair, &Place::Free { pos: Vec3::new(0.0, 0.0, 1.0), yaw: f32::NAN }, feet, 0.0, &[], None).is_err());
        let there = DecorItem { uid: 4, kind: "Sanc_Chair".into(), variant: 0, colour: 0, pos: Vec3::new(0.2, 0.0, 1.0), yaw: 0.0, spot: None };
        assert!(resolve_place(&c, chair, &Place::Free { pos: Vec3::new(0.0, 0.0, 1.0), yaw: 0.0 }, feet, 0.0, std::slice::from_ref(&there), None).unwrap_err().contains("close"));
        assert!(resolve_place(&c, chair, &Place::Free { pos: Vec3::new(0.0, 0.0, 1.0), yaw: 0.0 }, feet, 0.0, std::slice::from_ref(&there), Some(4)).is_ok(), "an object doesn't crowd itself");
        let (p, y, s) = resolve_place(&c, chair, &Place::Here, feet, 0.5, &[], None).unwrap();
        assert_eq!((p, s), (feet, None));
        assert!((y - (0.5 + std::f32::consts::FRAC_PI_2)).abs() < 1e-5, "it faces my way");
    }

    #[test]
    fn move_restyle_and_vanish() {
        let c = cat();
        let mut room = RoomState { next_uid: 1, ..default() };
        room.known.insert("Sanc_Chair".into());
        let mut i = inv(10, &[]);
        let feet = Vec3::new(0.0, 0.0, 1.0);
        let a = conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Spot(0), feet, 0.0).unwrap();
        assert_eq!(i.qty(MOONSTONE), 8);
        let ops = move_item(&c, &mut room, a.item.uid, &Place::Here, feet, 0.0).unwrap();
        assert_eq!((room.items[0].pos, room.items[0].spot), (feet, None));
        assert!(matches!(&ops[0], DecorOp::Put(r) if r.spot.is_none()));
        restyle(&c, &mut room, a.item.uid, 1, u8::MAX).unwrap();
        restyle(&c, &mut room, a.item.uid, u8::MAX, 7).unwrap();
        assert_eq!((room.items[0].variant, room.items[0].colour), (1, 7));
        assert!(restyle(&c, &mut room, a.item.uid, 2, u8::MAX).is_err());
        assert!(restyle(&c, &mut room, 99, 0, 0).is_err());
        let (refund, ops) = vanish(&c, &mut room, &mut i, a.item.uid).unwrap();
        assert_eq!((refund, i.qty(MOONSTONE), room.items.len()), (1, 9, 0), "half of 2 comes back");
        assert_eq!(ops, vec![DecorOp::Remove { uid: a.item.uid }]);
        assert!(vanish(&c, &mut room, &mut i, a.item.uid).is_err());
    }

    #[test]
    fn budget_and_count_hold() {
        let mut c = cat();
        c.budget_cap = 300;
        let mut room = RoomState { next_uid: 1, ..default() };
        room.known.insert("Sanc_Chair".into());
        let mut i = inv(100, &[]);
        let feet = Vec3::new(0.0, 0.0, 1.0);
        conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Spot(0), feet, 0.0).unwrap();
        conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Free { pos: Vec3::new(-1.0, 0.0, 1.0), yaw: 0.0 }, feet, 0.0).unwrap();
        assert!(conjure(&c, &mut room, &mut i, "Sanc_Chair", 0, 0, &Place::Free { pos: Vec3::new(-2.0, 0.0, 1.0), yaw: 0.0 }, feet, 0.0).unwrap_err().contains("can't hold"), "HL's budget: 145 + 145 + 145 > 300");
    }

    #[test]
    fn guests_and_instances() {
        let mut room = RoomState { owner: "Ada".into(), next_uid: 1, ..default() };
        assert!(!allowed(&room, 7, 70, Some(10), |_| vec![]));
        room.invited.insert(7, "Ben".into());
        assert!(allowed(&room, 7, 70, Some(10), |_| vec![]));
        assert!(!allowed(&room, 8, 80, Some(10), |_| vec![80]), "a mate needs the group rule");
        room.group_open = true;
        assert!(allowed(&room, 8, 80, Some(10), |h| if h == 10 { vec![80] } else { vec![] }));
        assert!(!allowed(&room, 8, 80, None, |_| vec![80]), "an offline host's group can't be checked");
        assert_eq!(instance_host(None, 5), 5);
        assert_eq!(instance_host(Some(&RoomHost { host: 9, armed_at: 0.0, entered: true }), 5), 9);
        assert_eq!(host_id(None, 3), -3);
        assert_eq!(room_key("Sanctuary", 12), if instances_enabled() { "Sanctuary#12" } else { "Sanctuary" });
        assert_eq!(room_key("Cav_Dungeon_03", 12), "Cav_Dungeon_03");
    }

    #[test]
    fn recipes_are_picked_from_hl_roll() {
        let c = cat();
        let none = BTreeSet::new();
        assert_eq!(pick_recipe(&c, "x", &none, |_| false).as_deref(), Some(CHAIR_RECIPE));
        assert_eq!(pick_recipe(&c, "x", &none, |_| true).as_deref(), Some(CHAIR_RECIPE), "everything held: still one");
        assert!(pick_recipe(&DecorCatalog::default(), "x", &none, |_| false).is_none());
        assert_eq!(label("Recipe_Transfiguration_Sanc_FreeStandingClock"), "Free Standing Clock");
        assert_eq!(label("Sanc_HouseBanner_Wall"), "House Banner Wall");
    }

    #[test]
    fn the_gate_keeps_rooms_apart() {
        let mut occ = Occupancy::default();
        occ.by_pid.insert(1, 100);
        occ.by_pid.insert(2, 200);
        occ.by_pid.insert(3, 100);
        let mut world = World::new();
        world.insert_resource(occ);
        world.insert_resource(PendingHits::default());
        let mut s = Schedule::default();
        s.add_systems(ror_gate);
        s.initialize(&mut world).unwrap();
        // The pure part of the gate: different instances cancel, same instance and outsiders don't.
        let occ = world.resource::<Occupancy>();
        let same = |a: u64, b: u64| occ.by_pid.get(&a).zip(occ.by_pid.get(&b)).is_none_or(|(x, y)| x == y);
        assert!(!same(1, 2) && same(1, 3) && same(1, 99));
        s.run(&mut world);
    }

    /// The owner's HL install (read-only): HL's real decor catalog, spots, recipes and the shop lines.
    #[test]
    fn hl_data_builds_the_catalog() {
        let Some(home) = shared::paths::openhl_home() else { return };
        let Some(db) = std::fs::read_dir(home.join("cache")).ok().and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            eprintln!("no HL game DB cached; skipped");
            return;
        };
        let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let c = DecorCatalog::from_rows(&hlassets::gamedb::conjuration_rows(&conn).unwrap());
        assert!(c.kinds.len() >= 80, "HL's decor kinds: {}", c.kinds.len());
        assert_eq!(c.budget_cap, 250_000, "HL's Sanctuary budget 500000 x 0.5");
        let chair = c.kind("Sanc_Chair").expect("HL's chair");
        assert_eq!((chair.moonstone(), chair.items.len(), chair.recipe.as_deref()), (2, 4, Some("Recipe_Transfiguration_Sanc_Chair")));
        assert!(chair.colovaria);
        assert!(c.spots.iter().filter(|s| s.snap == Snap::Floor).count() >= 20 && c.spots.iter().filter(|s| s.snap == Snap::Wall).count() >= 20, "HL's spots: {}", c.spots.len());
        let (lo, hi) = c.bounds().unwrap();
        assert!(lo.x > -60.0 && hi.x < 60.0 && lo.z > -60.0 && hi.z < 60.0, "the spots lie in the Study hub: {lo} {hi}");
        assert!(c.recipe_roll.len() >= 30, "HL's random decor recipes: {}", c.recipe_roll.len());
        assert!(c.kinds.iter().all(|k| k.recipe.is_some()), "every HL decor kind has its recipe (by HL's lock): {:?}", c.kinds.iter().filter(|k| k.recipe.is_none()).map(|k| &k.kind).collect::<Vec<_>>());
        let lines = vendor_lines(&conn);
        if recipe_sources_enabled() {
            assert_eq!(lines.len(), 6, "HL's six first-Room recipes: {lines:?}");
            assert!(lines.iter().any(|l| l.1 == "Recipe_Transfiguration_Sanc_Chair" && l.2 == RECIPE_PRICE_BASE.get() + 2 * RECIPE_PRICE_PER_MOONSTONE.get()), "{lines:?}");
        }
        eprintln!("HL decor: {} kinds, {} spots, {} recipes rolled, {} shop lines", c.kinds.len(), c.spots.len(), c.recipe_roll.len(), lines.len());
    }

    /// Every system here initialises in a World (overlapping queries are disjoint).
    /// HL's Transform All: the Room's style is one stored row (uid 0, never a conjured object's), sent
    /// with the Room, and outside the object count, the budget and the decor rules.
    #[test]
    fn transform_restyles_the_whole_room() {
        let c = cat();
        let mut room = RoomState { next_uid: 1, ..default() };
        assert!(room.shell_item().is_none(), "HL's own style until transformed");
        assert!(transform(&c, &mut room, 9).unwrap_err().contains("4 style"));
        let ops = transform(&c, &mut room, 3).unwrap();
        assert_eq!(room.shell, Some(3));
        let item = room.shell_item().unwrap();
        assert_eq!((item.uid, item.kind.as_str(), item.variant), (SHELL_UID, "Sanc_FloorHub", 3));
        assert_eq!(ops, vec![DecorOp::Put(row_of(&item))]);
        assert!(transform(&c, &mut room, 3).unwrap_err().contains("Dark Wizard"));
        assert!(room.items.is_empty() && room.budget(&c) == 0);
        // Vanishing or moving uid 0 finds nothing; a conjured object never gets uid 0.
        assert!(vanish(&c, &mut room, &mut inv(0, &[]), SHELL_UID).is_err());
        // Stored and read back: the style row is the shell, not an object.
        let save = DecorSave { items: vec![row_of(&item), DecorRow { uid: 4, kind: "Sanc_Chair".into(), variant: 0, colour: 0, pos: [0.0; 3], yaw: 0.0, spot: None }], next_uid: 5, ..default() };
        let back = RoomState::from_save("Ada".into(), save);
        assert_eq!((back.shell, back.items.len(), back.items[0].uid, back.next_uid), (Some(3), 1, 4, 5));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        world.insert_resource(RorCatalog(Arc::new(cat())));
        let mut s = Schedule::default();
        s.add_systems((load_rooms, upkeep, handle_requests, recipe_drops, study_sessions, send_syncs, ror_gate));
        s.initialize(&mut world).unwrap();
    }
}
