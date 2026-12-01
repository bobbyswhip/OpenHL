//! The social pass (docs/design/social.md; fun review 2026-10-31 §4 "social glue"): what makes
//! players need, meet and remember each other.
//!
//! - **Study groups** ([`party`]): `/group invite <name>`, up to `groups.max_size` 5. Mates within
//!   `groups.share_m` (60 m, same world) share kill credit (quests and combat XP, at the existing
//!   party share `xp × (1 + 0.15 (n − 1)) / n`), commission deliveries within `groups.share_near_m`
//!   count for mates' quests, a dungeon cache a mate opens is split across the accounts present
//!   (never more gold than one roll; an alt adds no share; each share obeys its account's daily
//!   purse), mates never hurt each other, group chat is `/p`, and the client draws mates on the
//!   compass, minimap and map from [`GroupsSync`].
//! - **Nameplates** (`shared::groups::Nameplate`): house, chosen title, the Dark flag, Combat Level
//!   and group, kept current here for every client's HL name plate.
//! - **Mentoring** ([`mentor`]): a Year 5+ mentors a Year 1-2 of another account.
//! - **Formal duels** ([`duels`]): Crossed Wands rules, the ring, wagers in escrow, the standings.
//!
//! Escapes (docs/properties/env-escapes.md, "social pass"): `OPENHL_STUDY_GROUPS`,
//! `OPENHL_GROUP_SHARED_CREDIT`, `OPENHL_GROUP_CACHE_SHARE`, `OPENHL_GROUP_FRIENDLY`,
//! `OPENHL_NAMEPLATES`, `OPENHL_MENTORING`, `OPENHL_FORMAL_DUELS`, `OPENHL_DUEL_WAGERS` (`=0`: off).

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

pub mod club;
pub mod duels;
pub mod hints;
pub mod mentor;
pub mod party;
#[cfg(test)]
mod sim;

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, RwLock, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    appearance::{Appearance, House},
    combat::{CombatState, PlayerId, Vitals},
    groups::*,
    movement::FLOAT_HEIGHT,
    net::{InventorySync, PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use self::{
    duels::{Challenge, Duel, Duels, LadderEntry},
    mentor::{MentorBook, MentorRules, Milestone, Pact},
    party::Groups,
};
use crate::{
    ClientInfo, ServerPlayer,
    combat::{KnockedOut, MaxHealth, PendingHits},
    inventory::Inventory,
    persist::Persisted,
    quests::{Quester, model::Ev},
    school::{Student, house::HouseLedger},
    store::{
        Store,
        school::SchoolOp,
        social::{SocialOp, SocialSave},
    },
};

pub mod tuning {
    shared::tunables! {
        prefix = "groups";
        /// The most players in one study group.
        #[prop(min = 2.0, max = 5.0)]
        pub static MAX_SIZE: u32 = 5;
        /// Mates this close to a kill (same world) share its credit: quests and combat XP (m).
        #[prop(unit = "m", min = 0.0)]
        pub static SHARE_M: f32 = 60.0;
        /// Mates this close share a commission delivery's quest credit and a dungeon cache (m).
        #[prop(unit = "m", min = 0.0)]
        pub static SHARE_NEAR_M: f32 = 30.0;
        /// Fun pass 2: a dungeon cache a mate opens is shared with the mates within this distance of it
        /// in the same dungeon (m); 0 = every mate in that dungeon (a mate holding the corridor or
        /// fighting the guardian's adds isn't left out). 30 = the social pass (`share_near_m`).
        #[prop(unit = "m", min = 0.0)]
        pub static CACHE_SHARE_M: f32 = 0.0;
        /// How often a group's members get each other's positions (s).
        #[prop(unit = "s", min = 0.2)]
        pub static SYNC_EVERY_S: f32 = 1.0;
        /// Mentors are at least this Year.
        #[prop(min = 1.0, max = 7.0)]
        pub static MENTOR_MIN_YEAR: u8 = 5;
        /// Mentees are at most this Year (the pact ends when they pass it).
        #[prop(min = 1.0, max = 7.0)]
        pub static MENTEE_MAX_YEAR: u8 = 2;
        /// Mentees one mentor may take.
        #[prop(min = 1.0, max = 10.0)]
        pub static MENTOR_MAX: u32 = 2;
        /// House points a mentee's milestone pays the mentor.
        #[prop(min = 0.0)]
        pub static MENTOR_POINTS: i32 = 3;
        /// House points mentoring may pay one mentor a week.
        #[prop(min = 0.0)]
        pub static MENTOR_WEEK_CAP: i32 = 30;
        /// Paid milestones that earn the "Mentor" title.
        #[prop(min = 1.0)]
        pub static MENTOR_TITLE_AT: u32 = 5;
        /// A challenge reaches this far (m).
        #[prop(unit = "m", min = 2.0)]
        pub static DUEL_REACH_M: f32 = 20.0;
        /// The ring's radius around the duellists' midpoint (m).
        #[prop(unit = "m", min = 4.0)]
        pub static DUEL_RING_M: f32 = 12.0;
        /// A round ends when a duellist's health reaches this share of their maximum (nobody is knocked out).
        #[prop(min = 0.01, max = 0.9)]
        pub static DUEL_YIELD_FRAC: f32 = 0.1;
        /// The largest wager (galleons each).
        #[prop(min = 0.0)]
        pub static DUEL_MAX_STAKE: u32 = 50;
        /// A duel with no winner after this long is a draw (stakes back) (s).
        #[prop(unit = "s", min = 30.0)]
        pub static DUEL_MAX_S: f32 = 300.0;
        /// The Elo step of a rated duel.
        #[prop(min = 1.0, max = 64.0)]
        pub static DUEL_K: f32 = 24.0;
        /// Rated wins that earn the "Crossed Wands Duellist" title.
        #[prop(min = 1.0)]
        pub static DUEL_TITLE_WINS: u32 = 5;
        /// How far around HL's Viaduct Courtyard volume still counts as Lucan's club (m).
        #[prop(unit = "m", min = 0.0)]
        pub static VENUE_MARGIN_M: f32 = 8.0;
        /// Players this close hear how a duel ended (m).
        #[prop(unit = "m", min = 0.0)]
        pub static DUEL_NEWS_M: f32 = 40.0;
        /// The Duelling Club bracket's game weekday (0 = Sunday; HL's club night is Tuesday).
        #[prop(min = 0.0, max = 6.0)]
        pub static CLUB_DAY: u8 = 2;
        /// The club opens (a server-wide call to enter) at this game time (HHMM; HL `DuelingClub` 19:00).
        #[prop(min = 0.0, max = 2359.0)]
        pub static CLUB_OPEN_HHMM: u16 = 1900;
        /// The draw, among the entrants at the venue, at this game time (HHMM; the end of HL's club hour).
        #[prop(min = 0.0, max = 2359.0)]
        pub static CLUB_DRAW_HHMM: u16 = 1930;
        /// A called duellist not at the venue this long after the call loses by walkover (real s).
        #[prop(unit = "s", min = 10.0)]
        pub static CLUB_SHOW_S: f32 = 60.0;
        /// The fewest entrants at the draw for a bracket.
        #[prop(min = 2.0)]
        pub static CLUB_MIN: u32 = 3;
        /// The most entrants in one night's bracket.
        #[prop(min = 2.0, max = 64.0)]
        pub static CLUB_MAX: u32 = 16;
        /// House points for the night's champion.
        #[prop(min = 0.0)]
        pub static CLUB_CHAMPION_POINTS: i32 = 10;
        /// House points for the runner-up.
        #[prop(min = 0.0)]
        pub static CLUB_FINALIST_POINTS: i32 = 5;
    }
}
pub use tuning::*;

pub const MENTOR_TITLE: &str = "Mentor";
pub const DUEL_TITLE: &str = "Crossed Wands Duellist";

/// The escapes, read once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    pub groups: bool,
    pub shared_credit: bool,
    pub cache_share: bool,
    pub friendly: bool,
    pub nameplates: bool,
    pub mentoring: bool,
    pub duels: bool,
    pub wagers: bool,
    /// Fun pass 2: `OPENHL_GROUP_LOOT_TURNS=0`: an enemy's drop goes to whoever landed the last hit.
    pub loot_turns: bool,
}

impl Switches {
    pub const ON: Switches = Switches { groups: true, shared_credit: true, cache_share: true, friendly: true, nameplates: true, mentoring: true, duels: true, wagers: true, loot_turns: true };
}

pub fn switches() -> Switches {
    static S: std::sync::OnceLock<Switches> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        let on = shared::social::env_on;
        let groups = on("OPENHL_STUDY_GROUPS");
        let s = Switches {
            groups,
            shared_credit: groups && on("OPENHL_GROUP_SHARED_CREDIT"),
            cache_share: groups && on("OPENHL_GROUP_CACHE_SHARE"),
            friendly: groups && on("OPENHL_GROUP_FRIENDLY"),
            nameplates: on("OPENHL_NAMEPLATES"),
            mentoring: on("OPENHL_MENTORING"),
            duels: on("OPENHL_FORMAL_DUELS"),
            wagers: on("OPENHL_DUEL_WAGERS"),
            loot_turns: groups && on("OPENHL_GROUP_LOOT_TURNS"),
        };
        if s != Switches::ON {
            warn!("groups: escapes set: {s:?}");
        }
        s
    })
}

/// Polish pass (fun review backlog 11): mentoring pacts as (mentor character, mentee character),
/// published by [`upkeep`] for Owl Post.
static PACTS: RwLock<Vec<(i64, i64)>> = RwLock::new(Vec::new());

fn publish_pacts(book: &MentorBook) {
    let want: Vec<(i64, i64)> = book.pacts.iter().map(|p| (p.mentor_char, p.mentee_char)).collect();
    if let Ok(mut w) = PACTS.write()
        && *w != want
    {
        *w = want;
    }
}

fn post_free_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    switches().mentoring && *ON.get_or_init(|| shared::social::env_on("OPENHL_MENTOR_FREE_POST"))
}

/// A letter between a mentor and their mentee (either way) travels postage-free
/// (`OPENHL_MENTOR_FREE_POST=0`: postage as for anyone).
pub fn post_free(from_chr: i64, to_chr: i64) -> bool {
    post_free_on() && PACTS.read().is_ok_and(|p| p.iter().any(|&(m, e)| (m, e) == (from_chr, to_chr) || (e, m) == (from_chr, to_chr)))
}

/// This character is in a mentoring pact (either side) and so may write postage-free to someone.
pub fn has_pact(chr: i64) -> bool {
    post_free_on() && PACTS.read().is_ok_and(|p| p.iter().any(|&(m, e)| m == chr || e == chr))
}

/// Polish pass: turret plants and Thunderbrew skip the thrower's mates when mates can't hurt each
/// other (`OPENHL_PLANTS_SPARE_MATES=0`: they aim at the nearest player, mates included, as before).
pub fn plants_spare_mates() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    switches().friendly && *ON.get_or_init(|| shared::social::env_on("OPENHL_PLANTS_SPARE_MATES"))
}

fn rules() -> MentorRules {
    MentorRules {
        mentor_min_year: MENTOR_MIN_YEAR.get(),
        mentee_max_year: MENTEE_MAX_YEAR.get(),
        max_mentees: MENTOR_MAX.get() as usize,
        points: MENTOR_POINTS.get(),
        week_cap: MENTOR_WEEK_CAP.get(),
        title_at: MENTOR_TITLE_AT.get(),
    }
}

// ---------------------------------------------------------------------------
// What other modules read (published each frame groups change; like `conduct::DARK_IDS`)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Published {
    /// Player id → group id.
    group_of: HashMap<u64, u32>,
    /// Player id → mates' ids.
    mates: HashMap<u64, Vec<u64>>,
    /// Player body → mates' bodies.
    mates_e: HashMap<Entity, Vec<Entity>>,
}

static PUBLISHED: RwLock<Option<Published>> = RwLock::new(None);
/// Quest events that may be a mentee's milestone (filled by [`on_quest_events`]).
static MILESTONES: Mutex<Vec<(Entity, Milestone)>> = Mutex::new(Vec::new());

/// RC63 tests elsewhere (`inventory`): publish study groups as (player id, group id, mates); `&[]` clears.
#[cfg(test)]
pub(crate) fn publish_for_test(groups: &[(u64, u32, Vec<u64>)]) {
    let mut p = Published::default();
    for (id, g, mates) in groups {
        p.group_of.insert(*id, *g);
        p.mates.insert(*id, mates.clone());
    }
    *PUBLISHED.write().unwrap() = (!groups.is_empty()).then_some(p);
    LOOT_TURNS.lock().unwrap().take();
}

/// Tests that write [`PUBLISHED`] run one at a time.
#[cfg(test)]
pub(crate) fn lock_published() -> std::sync::MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

/// Publishes the groups for other modules (`bodies`: online player id → body).
pub(crate) fn publish(groups: &Groups, bodies: &HashMap<u64, Entity>) {
    let mut p = Published::default();
    for g in groups.groups.values() {
        for &m in &g.members {
            p.group_of.insert(m, g.id);
            let mates: Vec<u64> = g.members.iter().copied().filter(|x| *x != m).collect();
            if let Some(&me) = bodies.get(&m) {
                p.mates_e.insert(me, mates.iter().filter_map(|x| bodies.get(x).copied()).collect());
            }
            p.mates.insert(m, mates);
        }
    }
    *PUBLISHED.write().unwrap_or_else(|e| e.into_inner()) = Some(p);
}

/// A player's study group id (0 = none): the chat path's `/p` and the nameplate.
pub fn group_of_id(id: u64) -> u32 {
    PUBLISHED.read().ok().and_then(|p| p.as_ref().and_then(|p| p.group_of.get(&id).copied())).unwrap_or(0)
}

/// A player's mates' ids (empty without a group).
pub fn mates_of_id(id: u64) -> Vec<u64> {
    PUBLISHED.read().ok().and_then(|p| p.as_ref().and_then(|p| p.mates.get(&id).cloned())).unwrap_or_default()
}

/// Fun pass 2: each study group's next loot turn (group id -> drops dealt so far).
static LOOT_TURNS: Mutex<Option<HashMap<u32, u64>>> = Mutex::new(None);

/// Fun pass 2 (fun-review §2 "groups have no structure"): who gets an enemy's drop. In a study group
/// the drops go round the mates within `groups.share_m` of the kill in its world, in turn (the
/// killer is one of them), instead of all to whoever landed the last hit. Solo: the killer.
/// `bodies`: every player's (id, feet, world). The drop itself is unchanged: items only, never more.
pub fn loot_taker(killer: u64, at: Vec3, world: &PlayerWorld, bodies: &[(u64, Vec3, PlayerWorld)]) -> u64 {
    if !switches().loot_turns || killer == 0 {
        return killer;
    }
    let group = group_of_id(killer);
    if group == 0 {
        return killer;
    }
    let b: Vec<party::Body> = bodies.iter().map(|(i, p, w)| (*i, *p, w)).collect();
    let near = party::mates_near(mates_of_id, &HashSet::from([killer]), at, world, SHARE_M.get(), &b);
    if near.is_empty() {
        return killer;
    }
    let mut turns = LOOT_TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let n = turns.get_or_insert_with(HashMap::new).entry(group).or_default();
    let who = party::loot_turn(killer, &near, *n);
    // RC62 fixes: every turn is logged (the killer's own turns too), so a gate can see them alternate.
    info!("groups: loot turn {} in study group {group}: {who} (killer {killer}, {} mate(s) near)", *n, near.len());
    *n += 1;
    who
}

/// Kill credit (`quests::feed`, `school::xp`): the mates of anyone credited in `who` who stand within
/// `groups.share_m` of the kill `at` in its `world` (`bodies`: id, position, world).
pub fn credit_mates(who: &HashSet<u64>, at: Vec3, world: &PlayerWorld, bodies: &[(u64, Vec3, PlayerWorld)]) -> Vec<u64> {
    if !switches().shared_credit || who.is_empty() {
        return vec![];
    }
    let b: Vec<party::Body> = bodies.iter().map(|(i, p, w)| (*i, *p, w)).collect();
    party::mates_near(mates_of_id, who, at, world, SHARE_M.get(), &b)
}

/// The quest feed (`quests::process`, once per frame, before the events are applied):
/// - a commission delivery counts for mates within `groups.share_near_m` (same world): shared
///   commission credit (the delivery's pay stays the deliverer's);
/// - events that are a mentee's milestone are noted for [`milestones`].
///
/// `bodies`: every player's (body, position, world).
pub fn on_quest_events(events: &mut Vec<(Entity, Ev)>, bodies: &[(Entity, Vec3, PlayerWorld)]) {
    if events.is_empty() {
        return;
    }
    let sw = switches();
    if sw.mentoring
        && let Ok(mut m) = MILESTONES.lock()
    {
        m.extend(events.iter().filter_map(|(e, ev)| Milestone::of(ev).map(|ms| (*e, ms))));
    }
    if !sw.shared_credit {
        return;
    }
    let Ok(p) = PUBLISHED.read() else { return };
    let Some(p) = p.as_ref() else { return };
    let r = SHARE_NEAR_M.get();
    let mut extra = vec![];
    for (e, ev) in events.iter() {
        if !matches!(ev, Ev::Deliver { .. }) {
            continue;
        }
        let Some(mates) = p.mates_e.get(e) else { continue };
        let Some((_, at, w)) = bodies.iter().find(|b| b.0 == *e) else { continue };
        for m in mates {
            if bodies.iter().any(|(b, pos, bw)| b == m && bw == w && pos.distance(*at) <= r) {
                extra.push((*m, ev.clone()));
            }
        }
    }
    events.extend(extra);
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Players whose [`GroupsSync`] must be sent, with the line to show.
#[derive(Resource, Default)]
pub struct Outbox {
    pub dirty: HashSet<Entity>,
    pub notes: HashMap<Entity, (bool, String)>,
    pub ladder: HashSet<Entity>,
}

impl Outbox {
    fn note(&mut self, e: Entity, ok: bool, text: impl Into<String>) {
        self.dirty.insert(e);
        let text = text.into();
        // Two lines in one frame: keep both.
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

/// One online player as the systems here see them.
#[derive(Clone, Debug)]
pub struct Who {
    pub e: Entity,
    pub id: u64,
    pub name: String,
    pub link: Entity,
    pub feet: Vec3,
    pub world: PlayerWorld,
    pub year: u8,
    pub house: Option<House>,
    pub acct: i64,
    pub chr: i64,
    pub hp: f32,
    pub max: f32,
    /// Belongings restored (stakes may move).
    pub ready: bool,
}

/// The online player `name` names: an exact name first, else a unique prefix.
fn find<'a>(roster: &'a [Who], name: &str, me: u64) -> Result<&'a Who, String> {
    let want = name.trim().to_lowercase();
    if let Some(w) = roster.iter().find(|w| w.name.to_lowercase() == want) {
        return if w.id == me { Err("That's you.".into()) } else { Ok(w) };
    }
    let hits: Vec<&Who> = roster.iter().filter(|w| w.id != me && w.name.to_lowercase().starts_with(&want)).collect();
    match hits.as_slice() {
        [w] => Ok(w),
        [] => Err(format!("No student named \"{}\" is here.", name.trim())),
        _ => Err(format!("\"{}\" matches {} students: type more of the name.", name.trim(), hits.len())),
    }
}

type Load = Mutex<mpsc::Receiver<anyhow::Result<SocialSave>>>;

#[derive(Resource, Default)]
struct Loading(Option<Load>);

/// Lucan's Crossed Wands club (HL's `DuelingClub` activity at `HOG_ViaductCourtyard`): is `feet`
/// there? `None`: this world has no such place.
fn at_venue(school: Option<&crate::school::SchoolData>, feet: Vec3) -> Option<bool> {
    let s = school?;
    let i = *s.ix.get(duels::VENUE)?;
    Some(s.places.get(i)?.contains(feet, VENUE_MARGIN_M.get()))
}

fn toast(tx: &mut Query<&mut MessageSender<QuestNotice>, With<ClientOf>>, link: Entity, header: &str, text: String) {
    if let Ok(mut t) = tx.get_mut(link) {
        t.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(header), text: Txt::en(text), have: 0, need: 0, quest: None });
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct GroupsPlugin;

impl Plugin for GroupsPlugin {
    fn build(&self, app: &mut App) {
        let sw = switches();
        info!(
            "groups: study groups {} (credit {}, cache share {}, friendly {}), nameplates {}, mentoring {}, formal duels {} (wagers {})",
            sw.groups, sw.shared_credit, sw.cache_share, sw.friendly, sw.nameplates, sw.mentoring, sw.duels, sw.wagers
        );
        app.init_resource::<Groups>()
            .init_resource::<club::Club>()
            .init_resource::<MentorBook>()
            .init_resource::<Duels>()
            .init_resource::<Outbox>()
            .init_resource::<Loading>()
            .add_observer(on_player_spawned)
            .add_systems(Startup, start_load)
            .add_systems(Update, (reload_on_change, poll_load, upkeep, handle_requests, club_night, club_awards, milestones, nameplates, social_hints).chain().after(crate::persist::apply_restore))
            .add_systems(Update, (duel_watch, duel_floors, send_syncs).chain().after(crate::combat::HitApply).after(handle_requests).after(milestones))
            .add_systems(Update, social_gate.in_set(crate::combat::HitGate))
            .add_systems(FixedUpdate, social_gate.in_set(crate::combat::HitGate))
            .add_systems(FixedPostUpdate, social_gate.in_set(crate::combat::HitGate));
    }
}

fn on_player_spawned(add: On<Add, ServerPlayer>, mut commands: Commands) {
    if switches().nameplates {
        commands.entity(add.entity).try_insert(Nameplate::default());
    }
    commands.entity(add.entity).try_insert(hints::SocialHints::default());
}

fn start_load(store: Option<Res<Store>>, mut loading: ResMut<Loading>, mut book: ResMut<MentorBook>, mut duels: ResMut<Duels>) {
    match store.as_deref() {
        Some(s) => loading.0 = Some(Mutex::new(s.call(|r| r.load_social()))),
        None => {
            book.loaded = true;
            duels.loaded = true;
        }
    }
}

/// Shared store phase 3: another realm changed the pacts, credit or standings: they are loaded again.
fn reload_on_change(store: Option<Res<Store>>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>, mut loading: ResMut<Loading>) {
    let Some(g) = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::SOCIAL)) else { return };
    if g == *seen || loading.0.is_some() {
        return;
    }
    *seen = g;
    if let Some(s) = store.as_deref() {
        loading.0 = Some(Mutex::new(s.call(|r| r.load_social())));
    }
}

fn poll_load(mut loading: ResMut<Loading>, mut book: ResMut<MentorBook>, mut duels: ResMut<Duels>) {
    let Some(rx) = loading.0.take() else { return };
    let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
    match got {
        Err(mpsc::TryRecvError::Empty) => loading.0 = Some(rx),
        Ok(Ok(s)) => {
            book.pacts = s.pacts.into_iter().map(|p| Pact { mentee_char: p.mentee_char, mentee_acct: p.mentee_acct, mentor_char: p.mentor_char, mentor_acct: p.mentor_acct, since: p.since }).collect();
            book.credit = s.credit.into_iter().map(|(c, week, week_points, paid)| (c, mentor::Credit { week, week_points, paid })).collect();
            book.claimed = s.claims.into_iter().collect();
            duels.ladder = s.ladder.into_iter().map(|r| (r.character, LadderEntry { name: r.name, rating: r.rating, wins: r.wins, losses: r.losses })).collect();
            book.loaded = true;
            duels.loaded = true;
            info!("groups: {} mentoring pact(s), {} paid milestone(s), {} duellist(s) on the Crossed Wands standings", book.pacts.len(), book.claimed.len(), duels.ladder.len());
        }
        Ok(Err(e)) => {
            error!("groups: the social tables failed to load ({e:#}); mentoring and the standings start empty");
            book.loaded = true;
            duels.loaded = true;
        }
        Err(_) => {
            book.loaded = true;
            duels.loaded = true;
        }
    }
}

type RosterQ<'a> = (
    Entity,
    &'a PlayerId,
    &'a PlayerName,
    &'a ServerPlayer,
    &'a Position,
    Option<&'a PlayerWorld>,
    Option<&'a Student>,
    Option<&'a Persisted>,
    Option<&'a Vitals>,
    Option<&'a MaxHealth>,
    Option<&'a Appearance>,
);

fn who_of(r: (Entity, &PlayerId, &PlayerName, &ServerPlayer, &Position, Option<&PlayerWorld>, Option<&Student>, Option<&Persisted>, Option<&Vitals>, Option<&MaxHealth>, Option<&Appearance>)) -> Who {
    let (e, pid, name, sp, pos, world, st, p, v, m, look) = r;
    Who {
        e,
        id: pid.0,
        name: name.0.clone(),
        link: sp.link,
        feet: pos.0 - Vec3::Y * FLOAT_HEIGHT,
        world: world.cloned().unwrap_or_default(),
        year: st.filter(|s| s.loaded).map_or(1, |s| s.year),
        house: st.map(|s| s.house).or(look.map(|a| a.house)),
        acct: crate::economy::account_key(p, pid.0),
        chr: p.map_or(0, |p| p.character_id),
        hp: v.map_or(0.0, |v| v.hp),
        max: crate::combat::max_hp(m),
        ready: p.is_some_and(|p| p.ready_for_craft()),
    }
}

/// Departed players leave their group, challenges and invitations; invitations time out; the
/// statics other modules read are published; grouped players get positions every
/// `groups.sync_every_s`.
fn upkeep(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    (mut groups, mut duels, mut book, mut out): (ResMut<Groups>, ResMut<Duels>, ResMut<MentorBook>, ResMut<Outbox>),
    players: Query<RosterQ>,
    (mut next, mut graduation, mut by_id): (Local<f32>, Local<f32>, Local<HashMap<u64, Entity>>),
) {
    let now = time.elapsed_secs();
    let roster: Vec<Who> = players.iter().map(who_of).collect();
    let online: HashMap<u64, Entity> = roster.iter().map(|w| (w.id, w.e)).collect();
    let gone: Vec<u64> = groups.of.keys().copied().filter(|id| !online.contains_key(id)).collect();
    for id in gone {
        if let Some((_, left)) = groups.leave(id) {
            for m in left {
                if let Some(e) = online.get(&m) {
                    out.note(*e, true, "A student left your study group.");
                }
            }
        }
    }
    groups.invites.retain(|to, i| online.contains_key(to) && online.contains_key(&i.from));
    for (to, from) in groups.expire(now) {
        if let Some(e) = online.get(&from) {
            out.note(*e, false, "Your study group invitation went unanswered.");
        }
        if let Some(e) = online.get(&to) {
            out.dirty.insert(*e);
        }
    }
    duels.challenges.retain(|to, c| online.contains_key(to) && online.contains_key(&c.from) && now - c.at <= duels::CHALLENGE_S);
    book.offers.retain(|_, (_, at)| now - *at <= duels::CHALLENGE_S);
    publish_pacts(&book);
    // Publish (only when something moved).
    if groups.is_changed() || *by_id != online {
        publish(&groups, &online);
        *by_id = online.clone();
    }
    // A mentee past `groups.mentee_max_year` has outgrown the pact (checked now and then, so the
    // exam that promoted them pays their mentor first).
    if now >= *graduation && book.loaded {
        *graduation = now + 30.0;
        let max = MENTEE_MAX_YEAR.get();
        let done: Vec<i64> = book.pacts.iter().filter(|p| roster.iter().any(|w| w.chr == p.mentee_char && w.year > max)).map(|p| p.mentee_char).collect();
        for c in done {
            let Some(p) = book.end(c) else { continue };
            save(store.as_deref(), vec![SocialOp::EndPact { mentee_char: c }]);
            for (who, line) in [(p.mentee_char, "You have outgrown your mentoring pact: well done."), (p.mentor_char, "A mentee of yours has outgrown your pact: well done.")] {
                if let Some(w) = roster.iter().find(|w| w.chr == who) {
                    out.note(w.e, true, line);
                }
            }
        }
    }
    if now >= *next {
        *next = now + SYNC_EVERY_S.get();
        for g in groups.groups.values() {
            for m in &g.members {
                if let Some(e) = online.get(m) {
                    out.dirty.insert(*e);
                }
            }
        }
        // Mentees see their mentor on the compass while both are online.
        for p in &book.pacts {
            if let Some(w) = roster.iter().find(|w| w.chr == p.mentee_char)
                && roster.iter().any(|m| m.chr == p.mentor_char)
            {
                out.dirty.insert(w.e);
            }
        }
    }
}

type ActQ<'a> = (
    Entity,
    &'a PlayerId,
    &'a PlayerName,
    &'a ServerPlayer,
    &'a Position,
    Option<&'a PlayerWorld>,
    Option<&'a Student>,
    Option<&'a Persisted>,
    Option<&'a mut Vitals>,
    Option<&'a MaxHealth>,
    Option<&'a Appearance>,
    Option<&'a mut Inventory>,
    Option<&'a mut CombatState>,
);

fn roster_of(players: &Query<ActQ>) -> Vec<Who> {
    players.iter().map(|(e, pid, n, sp, pos, w, st, p, v, m, look, _, _)| who_of((e, pid, n, sp, pos, w, st, p, v, m, look))).collect()
}

/// Requests: the study group, mentoring and duel commands.
fn handle_requests(
    time: Res<Time<Real>>,
    tick: Res<LocalTimeline>,
    store: Option<Res<Store>>,
    school: Option<Res<crate::school::SchoolData>>,
    (mut groups, mut book, mut duels, mut out): (ResMut<Groups>, ResMut<MentorBook>, ResMut<Duels>, ResMut<Outbox>),
    (mut club, clock): (ResMut<club::Club>, Option<Res<crate::clock::GameClock>>),
    mut links: Query<(&mut MessageReceiver<GroupsRequest>, &ClientInfo), With<ClientOf>>,
    mut players: Query<ActQ>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    let tick = tick.tick().0;
    let sw = switches();
    let mut reqs: Vec<(Entity, GroupsRequest)> = vec![];
    for (mut rx, info) in &mut links {
        let got: Vec<GroupsRequest> = rx.receive().take(8).collect();
        if let Some(me) = info.player {
            reqs.extend(got.into_iter().map(|r| (me, r)));
        }
    }
    if reqs.is_empty() {
        return;
    }
    let roster = roster_of(&players);
    for (me_e, req) in reqs {
        let Some(me) = roster.iter().find(|w| w.e == me_e).cloned() else { continue };
        out.dirty.insert(me.e);
        match req {
            GroupsRequest::Sync => {}
            GroupsRequest::Group(_) if !sw.groups => out.note(me.e, false, "Study groups are closed on this server."),
            GroupsRequest::Group(cmd) => group_cmd(&mut groups, &mut out, &roster, &me, cmd, now),
            GroupsRequest::Mentor(_) if !sw.mentoring => out.note(me.e, false, "Mentoring is closed on this server."),
            GroupsRequest::Mentor(cmd) => mentor_cmd(&mut book, &mut out, store.as_deref(), &roster, &me, cmd, now),
            GroupsRequest::Duel(DuelCmd::Ladder) => {
                out.ladder.insert(me.e);
            }
            GroupsRequest::Duel(_) if !sw.duels => out.note(me.e, false, "Formal duels are closed on this server."),
            GroupsRequest::Duel(DuelCmd::Club { leave }) => club_cmd(&mut club, &duels, &mut out, clock.as_deref(), &me, leave),
            GroupsRequest::Duel(cmd) => duel_cmd(&mut duels, &mut out, school.as_deref(), &roster, &me, cmd, now, tick, &mut players, &mut inv_tx),
        }
    }
}

fn group_cmd(groups: &mut Groups, out: &mut Outbox, roster: &[Who], me: &Who, cmd: GroupCmd, now: f32) {
    let max = (MAX_SIZE.get() as usize).clamp(2, MAX_GROUP);
    let members_of = |g: &Groups, id: u64| -> Vec<Entity> { g.group_of(id).map(|g| g.members.iter().filter_map(|m| roster.iter().find(|w| w.id == *m).map(|w| w.e)).collect()).unwrap_or_default() };
    match cmd {
        GroupCmd::Invite(name) => match find(roster, &name, me.id) {
            Err(why) => out.note(me.e, false, why),
            Ok(t) => match groups.invite(me.id, t.id, max, now) {
                Err(why) => out.note(me.e, false, why),
                Ok(()) => {
                    info!("groups: {} invites {} to a study group", me.name, t.name);
                    out.note(me.e, true, format!("You invited {} to your study group.", t.name));
                    out.note(t.e, true, format!("{} invites you to their study group: /group accept", me.name));
                }
            },
        },
        GroupCmd::Accept => match groups.accept(me.id, max, now) {
            Err(why) => out.note(me.e, false, why),
            Ok(g) => {
                info!("groups: {} joins study group {g}", me.name);
                for e in members_of(groups, me.id) {
                    out.note(e, true, if e == me.e { "You joined the study group: /p to talk to it.".to_owned() } else { format!("{} joined your study group.", me.name) });
                }
            }
        },
        GroupCmd::Decline => match groups.decline(me.id) {
            None => out.note(me.e, false, "Nobody has invited you to a study group."),
            Some(from) => {
                out.note(me.e, true, "You declined.");
                if let Some(w) = roster.iter().find(|w| w.id == from) {
                    out.note(w.e, false, format!("{} declined your invitation.", me.name));
                }
            }
        },
        GroupCmd::Leave => match groups.leave(me.id) {
            None => out.note(me.e, false, "You aren't in a study group."),
            Some((_, left)) => {
                info!("groups: {} leaves their study group", me.name);
                out.note(me.e, true, "You left the study group.");
                for m in left {
                    if let Some(w) = roster.iter().find(|w| w.id == m) {
                        out.note(w.e, true, format!("{} left your study group.", me.name));
                    }
                }
            }
        },
        GroupCmd::Kick(name) => match find(roster, &name, me.id).map_err(|e| e.to_string()).and_then(|t| groups.kick(me.id, t.id).map(|r| (t, r)).map_err(str::to_owned)) {
            Err(why) => out.note(me.e, false, why),
            Ok((t, (_, left))) => {
                out.note(t.e, false, format!("{} removed you from the study group.", me.name));
                for m in left {
                    if let Some(w) = roster.iter().find(|w| w.id == m) {
                        out.note(w.e, true, format!("{} left the study group.", t.name));
                    }
                }
            }
        },
        GroupCmd::Lead(name) => match find(roster, &name, me.id).map_err(|e| e.to_string()).and_then(|t| groups.lead(me.id, t.id).map(|_| t).map_err(str::to_owned)) {
            Err(why) => out.note(me.e, false, why),
            Ok(t) => {
                for e in members_of(groups, me.id) {
                    out.note(e, true, format!("{} leads the study group now.", t.name));
                }
            }
        },
    }
}

fn mentor_cmd(book: &mut MentorBook, out: &mut Outbox, store: Option<&Store>, roster: &[Who], me: &Who, cmd: MentorCmd, now: f32) {
    if !book.loaded {
        out.note(me.e, false, "The school's records are still being fetched.");
        return;
    }
    let r = rules();
    match cmd {
        MentorCmd::Offer(name) => {
            let t = match find(roster, &name, me.id) {
                Ok(t) => t,
                Err(why) => return out.note(me.e, false, why),
            };
            if me.chr == 0 || t.chr == 0 {
                return out.note(me.e, false, "Mentoring needs a saved character on both sides.");
            }
            if let Err(why) = book.can_pair(&r, (me.chr, me.acct, me.year), (t.chr, t.acct, t.year)) {
                return out.note(me.e, false, why);
            }
            book.offers.insert(t.chr, (me.chr, now));
            out.note(me.e, true, format!("You offered to mentor {}.", t.name));
            out.note(t.e, true, format!("{} (Year {}) offers to mentor you: /mentor accept", me.name, me.year));
        }
        MentorCmd::Accept => {
            let Some((mentor_chr, _)) = book.offers.remove(&me.chr) else {
                return out.note(me.e, false, "Nobody has offered to mentor you.");
            };
            let Some(m) = roster.iter().find(|w| w.chr == mentor_chr && w.chr != 0) else {
                return out.note(me.e, false, "Your would-be mentor has left.");
            };
            if let Err(why) = book.can_pair(&r, (m.chr, m.acct, m.year), (me.chr, me.acct, me.year)) {
                return out.note(me.e, false, why);
            }
            let pact = Pact { mentee_char: me.chr, mentee_acct: me.acct, mentor_char: m.chr, mentor_acct: m.acct, since: crate::store::now() };
            book.pacts.push(pact.clone());
            save(store, vec![SocialOp::Pact(crate::store::social::PactRow { mentee_char: pact.mentee_char, mentee_acct: pact.mentee_acct, mentor_char: pact.mentor_char, mentor_acct: pact.mentor_acct, since: pact.since })]);
            info!("groups: {} mentors {}", m.name, me.name);
            out.note(me.e, true, format!("{} is your mentor. Study with them (/group invite {}) and your firsts earn their house points.", m.name, m.name));
            out.note(m.e, true, format!("You mentor {} now. Their firsts in your study group earn you house points.", me.name));
        }
        MentorCmd::Decline => match book.offers.remove(&me.chr) {
            None => out.note(me.e, false, "Nobody has offered to mentor you."),
            Some((m, _)) => {
                out.note(me.e, true, "You declined.");
                if let Some(w) = roster.iter().find(|w| w.chr == m) {
                    out.note(w.e, false, format!("{} declined your offer.", me.name));
                }
            }
        },
        MentorCmd::End(name) => {
            let ended: Vec<Pact> = if let Some(p) = book.end(me.chr) {
                vec![p]
            } else {
                let mine: Vec<i64> = book
                    .mentees_of(me.chr)
                    .iter()
                    .filter(|p| name.trim().is_empty() || roster.iter().any(|w| w.chr == p.mentee_char && w.name.eq_ignore_ascii_case(name.trim())))
                    .map(|p| p.mentee_char)
                    .collect();
                mine.into_iter().filter_map(|c| book.end(c)).collect()
            };
            if ended.is_empty() {
                return out.note(me.e, false, "You have no mentoring pact to end.");
            }
            save(store, ended.iter().map(|p| SocialOp::EndPact { mentee_char: p.mentee_char }).collect());
            out.note(me.e, true, "The mentoring pact is over.");
            for p in &ended {
                let other = if p.mentee_char == me.chr { p.mentor_char } else { p.mentee_char };
                if let Some(w) = roster.iter().find(|w| w.chr == other) {
                    out.note(w.e, true, format!("{} ended your mentoring pact.", me.name));
                }
            }
        }
    }
}

fn save(store: Option<&Store>, ops: Vec<SocialOp>) {
    if let Some(s) = store
        && !ops.is_empty()
    {
        s.save("social", move |r| r.commit_social(&ops, crate::store::now()));
    }
}

fn hhmm_label(t: u16) -> String {
    format!("{:02}:{:02}", t / 100, t % 100)
}

/// `/duel club [leave]`: enter tonight's Duelling Club bracket, or withdraw before the draw.
fn club_cmd(club: &mut club::Club, duels: &Duels, out: &mut Outbox, clock: Option<&crate::clock::GameClock>, me: &Who, leave: bool) {
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    if !club::enabled() {
        return out.note(me.e, false, "The Duelling Club bracket is closed on this server.");
    }
    let Some(clock) = clock else {
        return out.note(me.e, false, "The Duelling Club meets on the school calendar, and this world has none.");
    };
    let (day, draw) = (CLUB_DAY.get() % 7, CLUB_DRAW_HHMM.get());
    if club.running {
        return out.note(me.e, false, if club.in_bracket(me.id) { "You're in tonight's bracket: stay at the Viaduct Courtyard for your call (/duel forfeit yields a match)." } else { "Tonight's bracket is under way: watch from the courtyard, or enter next week." });
    }
    if leave {
        return if club.leave(me.id) { out.note(me.e, true, "You withdrew from tonight's Duelling Club.") } else { out.note(me.e, false, "You aren't entered.") };
    }
    let open = clock.day == day && clock.hhmm() < draw && club.drawn != Some(clock.days);
    if !open {
        return out.note(me.e, false, format!("Lucan's Duelling Club meets {}s at {} in the Viaduct Courtyard: enter that day with /duel club.", DAYS[day as usize], hhmm_label(draw)));
    }
    let e = club::Entrant { id: me.id, chr: me.chr, acct: me.acct, name: me.name.clone() };
    match club.enter(clock.days, e, CLUB_MAX.get() as usize) {
        Err(why) => out.note(me.e, false, why),
        Ok(n) => {
            let rating = duels.ladder.get(&me.chr).map_or(duels::START_RATING, |l| l.rating);
            info!("groups: {} enters the Duelling Club ({n} entered)", me.name);
            out.note(me.e, true, format!("You're entered ({n} so far, seeded at {rating}). Be in the Viaduct Courtyard for the draw at {}.", hhmm_label(draw)));
        }
    }
}

/// The Tuesday Duelling Club: the call to enter, the draw, each round's matches on the duel code
/// (called, fought or walked over), the champion's awards (applied by [`club_awards`]).
#[allow(clippy::too_many_arguments)]
fn club_night(
    time: Res<Time<Real>>,
    clock: Option<Res<crate::clock::GameClock>>,
    school: Option<Res<crate::school::SchoolData>>,
    (mut club, mut duels, mut out): (ResMut<club::Club>, ResMut<Duels>, ResMut<Outbox>),
    mut players: Query<ActQ>,
    links: Query<&ServerPlayer>,
    mut news: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
) {
    let results = std::mem::take(&mut duels.results);
    let Some(clock) = clock else { return };
    if !club::enabled() || !switches().duels {
        return;
    }
    let now = time.elapsed_secs();
    let (day, hhmm, night) = (CLUB_DAY.get() % 7, clock.hhmm(), clock.days);
    let shout = |news: &mut Query<&mut MessageSender<QuestNotice>, With<ClientOf>>, line: &str| {
        for sp in &links {
            toast(news, sp.link, "Duelling Club", line.to_owned());
        }
    };
    // The call, once a night; rc134: only once enough students for a bracket are online.
    if clock.day == day && hhmm >= CLUB_OPEN_HHMM.get() && hhmm < CLUB_DRAW_HHMM.get() && club.announced != Some(night) && links.iter().count() >= CLUB_MIN.get() as usize {
        club.announced = Some(night);
        shout(&mut news, &format!("Lucan's Duelling Club meets in the Viaduct Courtyard: enter with /duel club before {}.", hhmm_label(CLUB_DRAW_HHMM.get())));
    }
    if !club.running && !(clock.day == day && hhmm >= CLUB_DRAW_HHMM.get() && club.drawn != Some(night)) {
        return;
    }
    let roster = roster_of(&players);
    let here = |id: u64| roster.iter().find(|w| w.id == id).filter(|w| w.world == PlayerWorld::Overland && at_venue(school.as_deref(), w.feet) == Some(true));
    // The draw.
    if !club.running {
        club.drawn = Some(night);
        let entered = if club.night == Some(night) { std::mem::take(&mut club.entrants) } else { vec![] };
        let mut present: Vec<(i32, club::Entrant)> = entered.iter().filter(|e| here(e.id).is_some()).map(|e| (duels.ladder.get(&e.chr).map_or(duels::START_RATING, |l| l.rating), e.clone())).collect();
        present.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.cmp(&b.1.name)));
        if present.len() < CLUB_MIN.get() as usize {
            for e in &entered {
                if let Some(w) = roster.iter().find(|w| w.id == e.id) {
                    out.note(w.e, false, format!("Too few duellists were in the Viaduct Courtyard at the draw ({} of {}): no bracket tonight.", present.len(), CLUB_MIN.get()));
                }
            }
            return;
        }
        let seeds: Vec<u64> = present.iter().map(|p| p.1.id).collect();
        club.entrants = present.into_iter().map(|p| p.1).collect();
        club.running = true;
        club.round = 1;
        club.matches = club::pair_round(&seeds, now);
        info!("groups: the Duelling Club draws {} duellists", seeds.len());
        shout(&mut news, &format!("The Duelling Club draw: {} duellists in the Viaduct Courtyard. Round 1 is called.", seeds.len()));
    }
    let name = |c: &club::Club, id: u64| c.entrants.iter().find(|e| e.id == id).map_or_else(|| "a duellist".to_owned(), |e| e.name.clone());
    // Each match: call, fight, settle.
    let show = CLUB_SHOW_S.get();
    for i in 0..club.matches.len() {
        let m = club.matches[i].clone();
        let Some(b) = m.b else { continue };
        match m.state {
            club::MatchState::Waiting { .. } => {
                let (wa, wb) = (here(m.a).filter(|_| duels.duel_of(m.a).is_none()), here(b).filter(|_| duels.duel_of(b).is_none()));
                let next = club::call(&m, wa.is_some(), wb.is_some(), now, show);
                if next == club::MatchState::Fighting
                    && let (Some(a), Some(bw)) = (wa.cloned(), wb.cloned())
                {
                    let rated = a.acct != bw.acct && a.acct > 0 && bw.acct > 0;
                    start_duel(&mut duels, &mut out, &mut players, &a, &bw, 2, 0, rated, now);
                } else if let club::MatchState::Done(w) = next {
                    let line = match w {
                        Some(w) => format!("{} advances: {} wasn't at the venue.", name(&club, w), name(&club, if w == m.a { b } else { m.a })),
                        None => format!("Neither {} nor {} answered the call.", name(&club, m.a), name(&club, b)),
                    };
                    shout(&mut news, &line);
                }
                club.matches[i].state = next;
            }
            club::MatchState::Fighting => {
                let res = results.iter().find(|(ids, _)| ids.contains(&m.a) && ids.contains(&b));
                if let Some((ids, w)) = res {
                    club.matches[i].state = club::settle(&m, w.map(|s| ids[s]));
                } else if !duels.pair(m.a, b) {
                    // The duel vanished without a result (shouldn't happen): the higher seed goes on.
                    club.matches[i].state = club::settle(&m, None);
                }
            }
            club::MatchState::Done(_) => {}
        }
    }
    // The round's end: the next round, or the champion.
    let seeds: Vec<u64> = club.entrants.iter().map(|e| e.id).collect();
    let Some(alive) = club::round_winners(&club.matches, &seeds) else { return };
    if alive.len() >= 2 {
        club.round += 1;
        club.matches = club::pair_round(&alive, now);
        let r = club.round;
        shout(&mut news, &format!("Duelling Club: round {r} is called ({} left).", alive.len()));
        return;
    }
    let last = club.matches.iter().find(|m| m.b.is_some()).cloned();
    match alive.first().copied() {
        Some(champ) => {
            let runner = last.as_ref().filter(|m| m.winner() == Some(champ)).and_then(club::Match::loser);
            let line = match runner {
                Some(r) => format!("{} wins the Duelling Club, beating {} in the final.", name(&club, champ), name(&club, r)),
                None => format!("{} wins the Duelling Club.", name(&club, champ)),
            };
            info!("groups: {line}");
            shout(&mut news, &line);
            // Lore-loop §2: the champion is news for the Daily Prophet.
            crate::prophet::note_champion(&name(&club, champ), runner.map(|r| name(&club, r)).as_deref());
            club.awards.push((champ, CLUB_CHAMPION_POINTS.get(), true, format!("club:{night}:champion")));
            if let Some(r) = runner {
                club.awards.push((r, CLUB_FINALIST_POINTS.get(), false, format!("club:{night}:final")));
            }
        }
        None => shout(&mut news, "The Duelling Club ends without a champion tonight."),
    }
    club.running = false;
    club.matches.clear();
    club.entrants.clear();
}

/// The Duelling Club's house points and the champion's title.
fn club_awards(store: Option<Res<Store>>, mut club: ResMut<club::Club>, mut out: ResMut<Outbox>, mut ledger: Option<ResMut<HouseLedger>>, mut q: Query<(Entity, &PlayerId, Option<&mut Student>, Option<&Persisted>)>) {
    if club.awards.is_empty() {
        return;
    }
    for (id, pts, title, idem) in std::mem::take(&mut club.awards) {
        let Some((e, _, Some(mut st), p)) = q.iter_mut().find(|r| r.1.0 == id) else { continue };
        let chr = p.map_or(0, |p| p.character_id);
        let mut ops = vec![];
        if pts > 0
            && let Some(l) = ledger.as_deref_mut()
        {
            ops.push(l.award(&mut st, pts, "duelling_club", "Duelling Club", format!("{idem}:{chr}")));
        }
        if title && !st.titles.iter().any(|t| t == club::CHAMPION_TITLE) {
            st.titles.push(club::CHAMPION_TITLE.to_owned());
            ops.push(SchoolOp::Title { id: club::CHAMPION_TITLE.to_owned() });
            ops.push(SchoolOp::Ledger { track: "title".into(), delta: 1, source_kind: "duelling_club".into(), source_ref: idem.clone(), idem: format!("club:{chr}:title") });
        }
        crate::school::commit(store.as_deref(), &st, None, ops);
        let tail = if title { format!(", and you are \"{}\"", club::CHAMPION_TITLE) } else { String::new() };
        out.note(e, true, format!("Your house is awarded {pts} points{tail}."));
    }
}

/// Starts a formal duel between `a` and `b` (any stake already escrowed): both flagged as
/// duelling and made whole; the ring is around their midpoint.
#[allow(clippy::too_many_arguments)]
fn start_duel(duels: &mut Duels, out: &mut Outbox, players: &mut Query<ActQ>, a: &Who, b: &Who, rounds: u8, stake: u32, rated: bool, now: f32) {
    let mut prev = [false; 2];
    for (i, w) in [a, b].into_iter().enumerate() {
        if let Ok(mut p) = players.get_mut(w.e) {
            if let Some(st) = p.12.as_deref_mut() {
                prev[i] = st.duel;
                // A formal duel is mutual consent (consent mode lets them hit; `conduct` never
                // counts a duel knock-out against either).
                st.duel = true;
            }
            if let Some(v) = p.8.as_deref_mut() {
                v.hp = w.max;
            }
        }
    }
    let centre = (a.feet + b.feet) * 0.5;
    duels.duels.push(Duel {
        ids: [a.id, b.id],
        bodies: [a.e, b.e],
        names: [a.name.clone(), b.name.clone()],
        chars: [(a.chr, a.acct), (b.chr, b.acct)],
        rounds,
        score: [0, 0],
        stake,
        rated,
        centre,
        ring: DUEL_RING_M.get(),
        started: now,
        out_since: [None; 2],
        pause_until: now + duels::ROUND_PAUSE_S,
        prev_flag: prev,
        forfeit: None,
    });
    info!("groups: duel {} v {} (first to {rounds}, stake {stake}, rated {rated})", a.name, b.name);
    let line = format!("Wands at the ready: first to {rounds} round{}. Stay within {:.0} m.", if rounds > 1 { "s" } else { "" }, DUEL_RING_M.get());
    out.note(a.e, true, line.clone());
    out.note(b.e, true, line);
}

fn duel_cmd(
    duels: &mut Duels,
    out: &mut Outbox,
    school: Option<&crate::school::SchoolData>,
    roster: &[Who],
    me: &Who,
    cmd: DuelCmd,
    now: f32,
    tick: u32,
    players: &mut Query<ActQ>,
    inv_tx: &mut Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
) {
    let sw = switches();
    let busy = |d: &Duels, id: u64| d.duel_of(id).is_some();
    match cmd {
        DuelCmd::Challenge { name, rounds, stake } => {
            let t = match find(roster, &name, me.id) {
                Ok(t) => t,
                Err(why) => return out.note(me.e, false, why),
            };
            if busy(duels, me.id) || busy(duels, t.id) {
                return out.note(me.e, false, "One of you is duelling already.");
            }
            if me.world != PlayerWorld::Overland || t.world != PlayerWorld::Overland {
                return out.note(me.e, false, "Formal duels aren't fought in dungeons.");
            }
            if me.feet.distance(t.feet) > DUEL_REACH_M.get() {
                return out.note(me.e, false, format!("Stand closer to {} to challenge them.", t.name));
            }
            if stake > 0 {
                if !sw.wagers {
                    return out.note(me.e, false, "Wagers are closed on this server.");
                }
                if stake > DUEL_MAX_STAKE.get() {
                    return out.note(me.e, false, format!("Wagers are at most {} galleons.", DUEL_MAX_STAKE.get()));
                }
                if me.acct == t.acct {
                    return out.note(me.e, false, "No wagers between characters of one account.");
                }
                match (at_venue(school, me.feet), at_venue(school, t.feet)) {
                    (Some(true), Some(true)) => {}
                    (None, _) | (_, None) => return out.note(me.e, false, "There is no Crossed Wands club in this world, so no wagers."),
                    _ => return out.note(me.e, false, "Wagers are fought at Lucan's Crossed Wands club, in the Viaduct Courtyard."),
                }
                let gold = players.get(me.e).ok().and_then(|p| p.11.map(|i| i.money)).unwrap_or(0);
                if gold < stake || !me.ready {
                    return out.note(me.e, false, "You don't have that wager on you.");
                }
            }
            let rated = at_venue(school, me.feet) == Some(true) && at_venue(school, t.feet) == Some(true) && duels.may_rate(me.acct, t.acct, crate::store::now());
            duels.challenges.insert(t.id, Challenge { from: me.id, to: t.id, rounds: rounds.clamp(1, 2), stake, at: now });
            let what = format!("{}{}{}", if rounds >= 2 { "best of three" } else { "one round" }, if stake > 0 { format!(", {stake} galleons each") } else { String::new() }, if rated { ", rated" } else { "" });
            info!("groups: {} challenges {} ({what})", me.name, t.name);
            out.note(me.e, true, format!("You challenged {} ({what}).", t.name));
            out.note(t.e, true, format!("{} challenges you to a duel ({what}): /duel accept", me.name));
        }
        DuelCmd::Accept => {
            let Some(c) = duels.challenges.remove(&me.id) else {
                return out.note(me.e, false, "Nobody has challenged you.");
            };
            let Some(a) = roster.iter().find(|w| w.id == c.from).cloned() else {
                return out.note(me.e, false, "Your challenger has left.");
            };
            if busy(duels, a.id) || busy(duels, me.id) {
                return out.note(me.e, false, "One of you is duelling already.");
            }
            if a.feet.distance(me.feet) > DUEL_REACH_M.get() * 1.5 || a.world != me.world {
                return out.note(me.e, false, format!("{} is too far away now.", a.name));
            }
            let down = |e: Entity, players: &Query<ActQ>| players.get(e).ok().and_then(|p| p.12.map(|s| s.knocked_out(tick))).unwrap_or(false);
            if down(a.e, players) || down(me.e, players) {
                return out.note(me.e, false, "Not while one of you is down.");
            }
            // Escrow: both stakes or neither.
            if c.stake > 0 {
                let has = |e: Entity, players: &Query<ActQ>| players.get(e).ok().and_then(|p| p.11.map(|i| i.money)).unwrap_or(0) >= c.stake;
                if !(a.ready && me.ready && has(a.e, players) && has(me.e, players)) {
                    out.note(a.e, false, "The wager couldn't be covered.");
                    return out.note(me.e, false, "The wager couldn't be covered.");
                }
                for w in [&a, me] {
                    if let Ok(mut p) = players.get_mut(w.e)
                        && let Some(inv) = p.11.as_deref_mut()
                    {
                        crate::economy::debit(inv, c.stake, crate::economy::Reason::Kind("duel"));
                        if let Ok(mut tx) = inv_tx.get_mut(w.link) {
                            tx.send::<ReliableChannel>(inv.sync());
                        }
                    }
                }
            }
            let rated = at_venue(school, a.feet) == Some(true) && at_venue(school, me.feet) == Some(true) && duels.may_rate(a.acct, me.acct, crate::store::now());
            start_duel(duels, out, players, &a, me, c.rounds, c.stake, rated, now);
        }
        DuelCmd::Club { .. } => {}
        DuelCmd::Decline => match duels.challenges.remove(&me.id) {
            None => out.note(me.e, false, "Nobody has challenged you."),
            Some(c) => {
                out.note(me.e, true, "You declined the duel.");
                if let Some(w) = roster.iter().find(|w| w.id == c.from) {
                    out.note(w.e, false, format!("{} declined your challenge.", me.name));
                }
            }
        },
        DuelCmd::Forfeit => match duels.duel_of_mut(me.id) {
            None => out.note(me.e, false, "You aren't duelling."),
            Some(d) => d.forfeit = d.side(me.id),
        },
        DuelCmd::Ladder => {}
    }
}

/// Mentees' milestones (noted by [`on_quest_events`]): pay their mentors.
fn milestones(
    store: Option<Res<Store>>,
    mut book: ResMut<MentorBook>,
    groups: Res<Groups>,
    mut out: ResMut<Outbox>,
    mut ledger: Option<ResMut<HouseLedger>>,
    mut q: Query<(Entity, &PlayerId, &PlayerName, Option<&mut Student>, Option<&Persisted>)>,
) {
    let got = MILESTONES.lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default();
    if got.is_empty() || !book.loaded {
        return;
    }
    let r = rules();
    let week = shared::school::utc_week(crate::store::now());
    for (e, m) in got {
        let Ok((_, pid, pname, _, Some(p))) = q.get(e) else { continue };
        let (pid, name, mentee_chr, mentee_acct) = (*pid, pname.0.clone(), p.character_id, p.account_id);
        let Some(pact) = book.mentor_of(mentee_chr).cloned() else { continue };
        // The mentor is online and studying with the mentee.
        let Some((me, mid)) = q.iter().find(|(_, _, _, _, mp)| mp.is_some_and(|mp| mp.character_id == pact.mentor_char)).map(|(me, mid, ..)| (me, mid.0)) else { continue };
        if !groups.same_group(pid.0, mid) {
            continue;
        }
        let Some((mentor_chr, pts, title)) = book.milestone(&r, mentee_chr, mentee_acct, m, week) else { continue };
        let credit = book.credit.get(&mentor_chr).copied().unwrap_or_default();
        save(store.as_deref(), vec![SocialOp::Milestone { mentee_acct, claim: m.claim(), mentor_char: mentor_chr, week, week_points: credit.week_points, paid: credit.paid }]);
        let Ok((_, _, mname, Some(mut st), _)) = q.get_mut(me) else { continue };
        let mut ops = vec![];
        if pts > 0
            && let Some(l) = ledger.as_deref_mut()
        {
            ops.push(l.award(&mut st, pts, "mentoring", &name, format!("mentor:{mentee_acct}:{}", m.key())));
        }
        if title && !st.titles.iter().any(|t| t == MENTOR_TITLE) {
            st.titles.push(MENTOR_TITLE.to_owned());
            ops.push(SchoolOp::Title { id: MENTOR_TITLE.to_owned() });
            ops.push(SchoolOp::Ledger { track: "title".into(), delta: 1, source_kind: "mentor".into(), source_ref: name.clone(), idem: format!("mentor:{mentor_chr}:title") });
        }
        crate::school::commit(store.as_deref(), &st, None, ops);
        info!("groups: {} {} with mentor {}: {pts:+} house points{}", name, m.label(), mname.0, if title { ", the Mentor title" } else { "" });
        let tail = if pts > 0 { format!(": {pts:+} house points") } else { " (this week's mentoring points are spent)".to_owned() };
        out.note(me, true, format!("{name} {}{tail}.{}", m.label(), if title { " You are a Mentor." } else { "" }));
        out.note(e, true, format!("Your mentor's house thanks them: you {}.", m.label()));
    }
}

/// Every player's [`Nameplate`] (house, chosen title, Dark, Combat Level, group).
fn nameplates(time: Res<Time<Real>>, mut next: Local<f32>, groups: Res<Groups>, mut q: Query<(&PlayerId, &mut Nameplate, Option<&Student>, Option<&Quester>, Option<&crate::conduct::DarkFlag>, Option<&Appearance>)>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    let unix = crate::store::now();
    for (pid, mut plate, st, qs, dark, look) in &mut q {
        let title = qs.and_then(|q| q.book.title.clone()).filter(|t| st.is_none_or(|s| !s.loaded || s.titles.contains(t))).unwrap_or_default();
        let want = Nameplate {
            house: st.filter(|s| s.loaded).map(|s| s.house).or(look.map(|a| a.house)),
            title,
            dark: dark.is_some_and(|d| d.until > unix),
            cl: st.map_or(1, |s| s.cl),
            group: groups.of.get(&pid.0).copied().unwrap_or(0),
        };
        if *plate != want {
            *plate = want;
        }
    }
}

/// Cancels hits a study group or a formal duel forbids, and keeps duellists above the yield line.
pub fn social_gate(time: Res<Time<Real>>, mut pending: ResMut<PendingHits>, groups: Res<Groups>, duels: Res<Duels>, vitals: Query<(&Vitals, Option<&MaxHealth>)>) {
    if pending.0.is_empty() || (groups.groups.is_empty() && duels.duels.is_empty()) {
        return;
    }
    let sw = switches();
    let now = time.elapsed_secs();
    let mut hp: HashMap<Entity, f32> = HashMap::new();
    for hit in pending.0.iter_mut().filter(|h| !h.cancelled && h.attacker_is_player && h.victim_is_player) {
        let Some(att) = hit.attacker_id else { continue };
        let vic = hit.victim_id;
        if att == vic {
            continue;
        }
        if let Some(d) = duels.duel_of(vic).filter(|d| d.opponent(vic) == Some(att)) {
            if now < d.pause_until {
                hit.cancelled = true;
                continue;
            }
            let Ok((v, m)) = vitals.get(hit.victim) else { continue };
            let left = hp.entry(hit.victim).or_insert(v.hp);
            let line = crate::combat::max_hp(m) * DUEL_YIELD_FRAC.get();
            let (amount, _) = duels::clamp_to_yield(*left, hit.amount, line);
            if amount != hit.amount {
                hit.amount = amount;
            }
            *left -= amount;
            continue;
        }
        // A formal duel is private: no one else's spells reach in, and no duellist's reach out.
        if duels.duel_of(vic).is_some() || duels.duel_of(att).is_some() {
            hit.cancelled = true;
            continue;
        }
        if sw.friendly && groups.same_group(att, vic) {
            hit.cancelled = true;
        }
    }
}

type WatchQ<'a> = (
    Entity,
    &'a PlayerId,
    &'a PlayerName,
    &'a ServerPlayer,
    &'a Position,
    Option<&'a PlayerWorld>,
    &'a mut Vitals,
    Option<&'a MaxHealth>,
    &'a mut CombatState,
    Option<&'a mut Inventory>,
    Option<&'a mut Student>,
    Option<&'a Persisted>,
);

/// Formal duels: rounds, the ring, knock-outs and departures, the end (stakes, standings, titles,
/// the quest feed's duel win, the news to those near).
fn duel_watch(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    store: Option<Res<Store>>,
    bus: Option<Res<crate::quests::feed::GameBus>>,
    (mut duels, mut out): (ResMut<Duels>, ResMut<Outbox>),
    mut kos: MessageReader<KnockedOut>,
    mut players: Query<WatchQ>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    mut news: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
) {
    let kos: Vec<KnockedOut> = kos.read().copied().collect();
    if duels.duels.is_empty() {
        return;
    }
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let yield_frac = DUEL_YIELD_FRAC.get();
    // (duel index, winner side or None for a draw, why).
    let mut ended: Vec<(usize, Option<usize>, String)> = vec![];
    for (i, d) in duels.duels.iter_mut().enumerate() {
        if let Some(s) = d.forfeit {
            ended.push((i, Some(1 - s), format!("{} yields", d.names[s])));
            continue;
        }
        let mut done = None;
        let mut beaten = None;
        for s in 0..2 {
            let Ok((_, _, _, _, pos, world, vit, maxh, st, ..)) = players.get(d.bodies[s]) else {
                done = Some((Some(1 - s), format!("{} left", d.names[s])));
                break;
            };
            if kos.iter().any(|k| k.victim == d.bodies[s]) || st.knocked_out(tick) {
                done = Some((Some(1 - s), format!("{} was knocked out", d.names[s])));
                break;
            }
            if world.is_some_and(|w| *w != PlayerWorld::Overland) {
                done = Some((Some(1 - s), format!("{} left the ring", d.names[s])));
                break;
            }
            let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
            if feet.with_y(0.0).distance(d.centre.with_y(0.0)) > d.ring || (feet.y - d.centre.y).abs() > d.ring {
                let since = *d.out_since[s].get_or_insert(now);
                if now - since >= duels::OUT_OF_RING_S {
                    done = Some((Some(1 - s), format!("{} left the ring", d.names[s])));
                    break;
                }
            } else {
                d.out_since[s] = None;
            }
            if now >= d.pause_until && vit.hp <= crate::combat::max_hp(maxh) * yield_frac + 0.5 {
                beaten = Some(s);
                break;
            }
        }
        if done.is_none()
            && let Some(s) = beaten
        {
            if let Some(w) = d.round_lost(s, now) {
                done = Some((Some(w), format!("{} is beaten", d.names[s])));
            } else {
                let line = format!("Round to {}: {}-{}.", d.names[1 - s], d.score[0], d.score[1]);
                // Both start the next round whole.
                for e in d.bodies {
                    out.note(e, true, line.clone());
                    if let Ok(mut p) = players.get_mut(e) {
                        let m = p.7;
                        p.6.hp = crate::combat::max_hp(m);
                    }
                }
            }
        }
        if let Some((w, why)) = done {
            ended.push((i, w, why));
        } else if now - d.started > DUEL_MAX_S.get() {
            ended.push((i, None, "time ran out".into()));
        }
    }
    if ended.is_empty() {
        return;
    }
    ended.sort_by_key(|e| std::cmp::Reverse(e.0));
    let unix = crate::store::now();
    for (i, winner, why) in ended {
        let d = duels.duels.remove(i);
        duels.results.push((d.ids, winner));
        // Flags back, everyone whole.
        for s in 0..2 {
            if let Ok((_, _, _, _, _, _, mut v, m, mut st, ..)) = players.get_mut(d.bodies[s]) {
                st.duel = d.prev_flag[s];
                v.hp = crate::combat::max_hp(m);
            }
        }
        // Stakes: the pot to the winner, or back to each on a draw.
        if d.stake > 0 {
            let pays: Vec<(usize, u32)> = match winner {
                Some(w) => vec![(w, d.stake * 2)],
                None => vec![(0, d.stake), (1, d.stake)],
            };
            for (s, g) in pays {
                if let Ok((_, _, _, sp, _, _, _, _, _, Some(mut inv), ..)) = players.get_mut(d.bodies[s]) {
                    crate::economy::credit(&mut inv, g, crate::economy::Reason::Kind("duel"));
                    if let Ok(mut tx) = inv_tx.get_mut(sp.link) {
                        tx.send::<ReliableChannel>(inv.sync());
                    }
                } else {
                    warn!("groups: duel stake of {g} g for {} had no inventory to go to", d.names[s]);
                }
            }
        }
        let line = match winner {
            Some(w) => format!("{} wins the duel against {} ({}-{}): {why}.", d.names[w], d.names[1 - w], d.score[w], d.score[1 - w]),
            None => format!("The duel between {} and {} is drawn: {why}.", d.names[0], d.names[1]),
        };
        info!("groups: {line}");
        for e in d.bodies {
            out.note(e, winner.is_some(), line.clone());
        }
        let Some(w) = winner else { continue };
        let l = 1 - w;
        // The quest feed's duel win (weekly "win 3 duels", the Duelling Club Hour), once an hour a pair.
        let pair = (d.ids[w], d.ids[l]);
        if duels.quest_wins.get(&pair).is_none_or(|t| now - t >= crate::quests::tuning::DUEL_REPEAT_S.get()) {
            duels.quest_wins.insert(pair, now);
            crate::quests::emit(bus.as_deref(), d.bodies[w], Ev::DuelWin);
        }
        // The standings.
        if d.rated && d.chars[w].0 > 0 && d.chars[l].0 > 0 {
            duels.rated_pairs.insert(duels::key(d.chars[w].1, d.chars[l].1), unix);
            let rw = duels.ladder.get(&d.chars[w].0).map_or(duels::START_RATING, |e| e.rating);
            let rl = duels.ladder.get(&d.chars[l].0).map_or(duels::START_RATING, |e| e.rating);
            let (nw, nl) = duels::elo(rw, rl, DUEL_K.get());
            let ew = duels.ladder.entry(d.chars[w].0).or_insert(LadderEntry { name: d.names[w].clone(), rating: rw, wins: 0, losses: 0 });
            ew.rating = nw;
            ew.wins += 1;
            ew.name = d.names[w].clone();
            let wins = ew.wins;
            let ow = SocialOp::Ladder { character: d.chars[w].0, rating: nw, wins: ew.wins, losses: ew.losses };
            let el = duels.ladder.entry(d.chars[l].0).or_insert(LadderEntry { name: d.names[l].clone(), rating: rl, wins: 0, losses: 0 });
            el.rating = nl;
            el.losses += 1;
            el.name = d.names[l].clone();
            let ol = SocialOp::Ladder { character: d.chars[l].0, rating: nl, wins: el.wins, losses: el.losses };
            save(store.as_deref(), vec![ow, ol]);
            for e in d.bodies {
                out.ladder.insert(e);
                out.note(e, true, format!("Crossed Wands: {} {rw} → {nw}, {} {rl} → {nl}.", d.names[w], d.names[l]));
            }
            if wins == DUEL_TITLE_WINS.get()
                && let Ok((.., Some(mut st), _)) = players.get_mut(d.bodies[w])
                && !st.titles.iter().any(|t| t == DUEL_TITLE)
            {
                st.titles.push(DUEL_TITLE.to_owned());
                let ops = vec![SchoolOp::Title { id: DUEL_TITLE.to_owned() }, SchoolOp::Ledger { track: "title".into(), delta: 1, source_kind: "duel".into(), source_ref: d.names[l].clone(), idem: format!("duel:{}:title", d.chars[w].0) }];
                crate::school::commit(store.as_deref(), &st, None, ops);
                out.note(d.bodies[w], true, format!("You earned the title \"{DUEL_TITLE}\"."));
            }
        }
        // Those near hear of it.
        let r = DUEL_NEWS_M.get();
        if r > 0.0 {
            let near: Vec<Entity> = players.iter().filter(|p| !d.bodies.contains(&p.0) && (p.4.0 - Vec3::Y * FLOAT_HEIGHT).distance(d.centre) <= r).map(|p| p.3.link).collect();
            for link in near {
                toast(&mut news, link, "Crossed Wands", line.clone());
            }
        }
    }
}

/// Polish pass: every few seconds, each online player's mentoring suggestions for the quest guide
/// ([`hints::hints`]; `OPENHL_GUIDE_SOCIAL=0`: none).
fn social_hints(time: Res<Time<Real>>, mut next: Local<f32>, book: Res<MentorBook>, groups: Res<Groups>, players: Query<RosterQ>, mut out: Query<&mut hints::SocialHints>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 5.0;
    let on = hints::enabled() && switches().mentoring && book.loaded;
    let roster: Vec<Who> = if on { players.iter().map(who_of).collect() } else { vec![] };
    let (r, week) = (rules(), shared::school::utc_week(crate::store::now()));
    for w in &roster {
        let Ok(mut h) = out.get_mut(w.e) else { continue };
        let pts = book.credit.get(&w.chr).filter(|c| c.week == week).map_or(0, |c| c.week_points);
        let want = hints::hints(&book, &groups, &r, &roster, w, pts);
        if h.0 != want {
            h.0 = want;
        }
    }
    if !on {
        for mut h in &mut out {
            if !h.0.is_empty() {
                h.0.clear();
            }
        }
    }
}

/// Polish pass: each formal duellist carries a [`crate::combat::HpFloor`] at the yield line while
/// the duel runs (a combo judged live, a blast or a damage-over-time tick can't knock them out, so
/// a duel never records a PvP knock-out or its XP); everyone else carries none.
fn duel_floors(mut commands: Commands, duels: Res<Duels>, q: Query<(Entity, Option<&MaxHealth>, Option<&crate::combat::HpFloor>), With<ServerPlayer>>) {
    let frac = DUEL_YIELD_FRAC.get();
    for (e, m, floor) in &q {
        let want = duels.duels.iter().any(|d| d.bodies.contains(&e)).then(|| crate::combat::HpFloor(crate::combat::max_hp(m) * frac));
        match (floor.copied(), want) {
            (None, None) => {}
            (Some(_), None) => {
                commands.entity(e).remove::<crate::combat::HpFloor>();
            }
            (f, Some(w)) if f != Some(w) => {
                commands.entity(e).insert(w);
            }
            _ => {}
        }
    }
}

/// One [`GroupsSync`] per player that changed (or whose group moved).
fn send_syncs(
    groups: Res<Groups>,
    book: Res<MentorBook>,
    duels: Res<Duels>,
    mut out: ResMut<Outbox>,
    players: Query<RosterQ>,
    mut tx: Query<&mut MessageSender<GroupsSync>, With<ClientOf>>,
) {
    if out.dirty.is_empty() {
        return;
    }
    let roster: Vec<Who> = players.iter().map(who_of).collect();
    let dirty: Vec<Entity> = out.dirty.drain().collect();
    for e in dirty {
        let Some(me) = roster.iter().find(|w| w.e == e) else { continue };
        let (ok, text) = out.notes.remove(&e).unwrap_or((true, String::new()));
        let ladder = out.ladder.remove(&e);
        let s = build_sync(&groups, &book, &duels, &roster, me, ok, text, ladder);
        if let Ok(mut t) = tx.get_mut(me.link) {
            t.send::<ReliableChannel>(s);
        }
    }
    out.notes.clear();
    out.ladder.clear();
}

/// What `me` sees of the social state.
pub fn build_sync(groups: &Groups, book: &MentorBook, duels: &Duels, roster: &[Who], me: &Who, ok: bool, text: String, ladder: bool) -> GroupsSync {
    let group = groups
        .group_of(me.id)
        .map(|g| {
            g.members
                .iter()
                .filter_map(|m| roster.iter().find(|w| w.id == *m))
                .map(|w| Mate { name: w.name.clone(), year: w.year, house: w.house, leader: g.leader == w.id, pos: (w.world == me.world).then_some(w.feet), hp: if w.max > 0.0 { (w.hp / w.max).clamp(0.0, 1.0) } else { 0.0 } })
                .collect()
        })
        .unwrap_or_default();
    let name_of_chr = |c: i64| roster.iter().find(|w| w.chr == c && c != 0);
    let pact = (me.chr != 0).then(|| book.mentor_of(me.chr)).flatten();
    let credit = book.credit.get(&me.chr).copied().unwrap_or_default();
    let week = shared::school::utc_week(crate::store::now());
    let mentor = MentorView {
        mentor: pact.map(|p| name_of_chr(p.mentor_char).map_or_else(|| "your mentor (away)".to_owned(), |w| w.name.clone())),
        mentor_pos: pact.and_then(|p| name_of_chr(p.mentor_char)).filter(|w| w.world == me.world).map(|w| w.feet),
        mentees: if me.chr != 0 { book.mentees_of(me.chr).iter().map(|p| name_of_chr(p.mentee_char).map_or_else(|| "a student (away)".to_owned(), |w| w.name.clone())).collect() } else { vec![] },
        paid: credit.paid,
        week_points: if credit.week == week { credit.week_points } else { 0 },
        week_cap: MENTOR_WEEK_CAP.get(),
    };
    let mentor_offer = book.offers.get(&me.chr).and_then(|(m, _)| name_of_chr(*m)).map(|w| w.name.clone());
    let duel = duels.duel_of(me.id).and_then(|d| {
        let s = d.side(me.id)?;
        Some(DuelView { opponent: d.names[1 - s].clone(), rounds: d.rounds, score: (d.score[s], d.score[1 - s]), stake: d.stake, rated: d.rated, centre: d.centre, ring_m: d.ring })
    });
    let challenge = duels.challenges.get(&me.id).and_then(|c| roster.iter().find(|w| w.id == c.from).map(|w| DuelOffer { from: w.name.clone(), rounds: c.rounds, stake: c.stake, rated: false }));
    let ladder = if ladder { duels.standings(10).into_iter().map(|(_, e)| LadderRow { name: e.name.clone(), rating: e.rating, wins: e.wins, losses: e.losses }).collect() } else { vec![] };
    GroupsSync { ok, text, group, invite: groups.invites.get(&me.id).and_then(|i| roster.iter().find(|w| w.id == i.from)).map(|w| w.name.clone()), mentor, mentor_offer, duel, challenge, ladder }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(id: u64, name: &str, acct: i64) -> Who {
        Who {
            e: Entity::from_bits(1 << 32 | id),
            id,
            name: name.into(),
            link: Entity::PLACEHOLDER,
            feet: Vec3::new(id as f32, 0.0, 0.0),
            world: PlayerWorld::Overland,
            year: 1,
            house: Some(House::Hufflepuff),
            acct,
            chr: id as i64 * 10,
            hp: 50.0,
            max: 100.0,
            ready: true,
        }
    }

    #[test]
    fn names_resolve_like_whispers() {
        let r = vec![who(1, "Ada", 1), who(2, "Adalbert", 2), who(3, "Ben", 3)];
        assert_eq!(find(&r, "ada", 3).unwrap().id, 1, "an exact name beats a prefix");
        assert_eq!(find(&r, "be", 1).unwrap().id, 3);
        assert!(find(&r, "Ad", 3).unwrap_err().contains("matches 2"));
        assert_eq!(find(&r, "Ben", 3).unwrap_err(), "That's you.");
        assert!(find(&r, "Zed", 1).is_err());
    }

    #[test]
    fn the_sync_shows_the_group_and_the_offers() {
        let r = vec![who(1, "Ada", 1), who(2, "Ben", 2), who(3, "Cora", 3)];
        let mut g = Groups::default();
        g.invite(1, 2, 5, 0.0).unwrap();
        g.accept(2, 5, 0.0).unwrap();
        g.invite(1, 3, 5, 0.0).unwrap();
        let book = MentorBook::default();
        let duels = Duels::default();
        let s = build_sync(&g, &book, &duels, &r, &r[1], true, "hi".into(), false);
        assert_eq!(s.group.iter().map(|m| (m.name.as_str(), m.leader)).collect::<Vec<_>>(), vec![("Ada", true), ("Ben", false)]);
        assert_eq!(s.group[0].pos, Some(r[0].feet));
        assert_eq!(s.group[1].hp, 0.5);
        let s = build_sync(&g, &book, &duels, &r, &r[2], true, String::new(), false);
        assert_eq!(s.invite.as_deref(), Some("Ada"));
        assert!(s.group.is_empty());
    }

    #[test]
    fn deliveries_count_for_mates_nearby() {
        // Published as `upkeep` would: Ada (e1) and Ben (e2) in one group.
        let (a, b, c) = (Entity::from_bits(1 << 32 | 1), Entity::from_bits(1 << 32 | 2), Entity::from_bits(1 << 32 | 3));
        let _g = lock_published();
        let mut p = Published::default();
        p.mates_e.insert(a, vec![b]);
        p.mates_e.insert(b, vec![a]);
        *PUBLISHED.write().unwrap() = Some(p);
        let ov = PlayerWorld::Overland;
        let bodies = vec![(a, Vec3::ZERO, ov.clone()), (b, Vec3::new(10.0, 0.0, 0.0), ov.clone()), (c, Vec3::ZERO, ov.clone())];
        let mut ev = vec![(a, Ev::Deliver { item: "Maxima".into(), qty: 2, commission: String::new() }), (a, Ev::KeyCaught)];
        on_quest_events(&mut ev, &bodies);
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[2], (b, Ev::Deliver { item: "Maxima".into(), qty: 2, commission: String::new() }));
        // Far away: no share.
        let bodies = vec![(a, Vec3::ZERO, ov.clone()), (b, Vec3::new(100.0, 0.0, 0.0), ov)];
        let mut ev = vec![(a, Ev::Deliver { item: "Maxima".into(), qty: 1, commission: String::new() })];
        on_quest_events(&mut ev, &bodies);
        assert_eq!(ev.len(), 1);
        *PUBLISHED.write().unwrap() = None;
        MILESTONES.lock().unwrap().clear();
    }

    /// Fun pass 2: a study group's drops go round the mates near the kill, whoever lands the blow.
    #[test]
    fn drops_go_round_the_mates_near_the_kill() {
        let _g = lock_published();
        let mut p = Published::default();
        for (id, mates) in [(1u64, vec![2u64, 3]), (2, vec![1, 3]), (3, vec![1, 2])] {
            p.group_of.insert(id, 77);
            p.mates.insert(id, mates);
        }
        *PUBLISHED.write().unwrap() = Some(p);
        let ov = PlayerWorld::Overland;
        // Ada (1) kills everything; Ben (2) fights beside her; Cal (3) is 200 m away.
        let bodies = vec![(1, Vec3::ZERO, ov.clone()), (2, Vec3::new(10.0, 0.0, 0.0), ov.clone()), (3, Vec3::new(200.0, 0.0, 0.0), ov.clone()), (9, Vec3::ZERO, ov.clone())];
        let got: Vec<u64> = (0..4).map(|_| loot_taker(1, Vec3::ZERO, &ov, &bodies)).collect();
        assert_eq!(got, vec![1, 2, 1, 2], "in turn between the mates at the fight");
        assert_eq!(loot_taker(9, Vec3::ZERO, &ov, &bodies), 9, "no group: the killer");
        let dungeon = PlayerWorld::Dungeon("Castle_Dungeon_1".into());
        assert_eq!(loot_taker(1, Vec3::ZERO, &dungeon, &bodies), 1, "a mate in another world isn't at the fight");
        *PUBLISHED.write().unwrap() = None;
        LOOT_TURNS.lock().unwrap().take();
    }

    /// The systems initialise in a World (B0001: no conflicting queries).
    /// Polish pass: duellists carry the yield-line floor while the duel runs, and lose it after.
    #[test]
    fn duellists_carry_a_floor_while_the_duel_runs() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = World::new();
        let sp = |id: u64| ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None };
        let a = w.spawn((sp(1), MaxHealth { max: 200.0, cl: 1, primed: true })).id();
        let b = w.spawn(sp(2)).id();
        let c = w.spawn(sp(3)).id();
        let mut duels = Duels::default();
        duels.duels.push(Duel {
            ids: [1, 2],
            bodies: [a, b],
            names: ["Ada".into(), "Ben".into()],
            chars: [(1, 1), (2, 2)],
            rounds: 2,
            score: [0, 0],
            stake: 0,
            rated: false,
            centre: Vec3::ZERO,
            ring: 12.0,
            started: 0.0,
            out_since: [None; 2],
            pause_until: 0.0,
            prev_flag: [false; 2],
            forfeit: None,
        });
        w.insert_resource(duels);
        w.run_system_once(duel_floors).unwrap();
        let frac = DUEL_YIELD_FRAC.get();
        assert_eq!(w.get::<crate::combat::HpFloor>(a), Some(&crate::combat::HpFloor(200.0 * frac)));
        assert_eq!(w.get::<crate::combat::HpFloor>(b), Some(&crate::combat::HpFloor(crate::combat::max_hp(None) * frac)));
        assert!(w.get::<crate::combat::HpFloor>(c).is_none());
        w.resource_mut::<Duels>().duels.clear();
        w.run_system_once(duel_floors).unwrap();
        assert!(w.get::<crate::combat::HpFloor>(a).is_none() && w.get::<crate::combat::HpFloor>(b).is_none());
    }

    /// Polish pass: a Tuesday night in a World: the draw among those at the venue, a bye, a duel
    /// started on the duel code, results carried round by round to a champion and the awards.
    #[test]
    fn the_tuesday_bracket_runs_on_the_duel_code() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = World::new();
        w.insert_resource(Time::<Real>::default());
        w.insert_resource(crate::clock::GameClock { day: 2, minutes: 19.0 * 60.0 + 31.0, scale: 0.5, days: 7 });
        let mut school = crate::school::SchoolData::default();
        school.places = vec![crate::school::data::Place { id: duels::VENUE.into(), feet: Vec3::ZERO, vol: None }];
        school.ix = school.places.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
        w.insert_resource(school);
        w.init_resource::<Duels>();
        w.init_resource::<Outbox>();
        w.init_resource::<club::Club>();
        let spawn = |w: &mut World, id: u64, x: f32| {
            let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None };
            w.spawn((PlayerId(id), PlayerName(format!("p{id}")), sp, Position(Vec3::new(x, FLOAT_HEIGHT, 0.0)), PlayerWorld::Overland, Vitals::default(), CombatState::default())).id()
        };
        spawn(&mut w, 1, 1.0);
        spawn(&mut w, 2, 2.0);
        spawn(&mut w, 3, 3.0);
        spawn(&mut w, 4, 200.0); // entered, but not at the venue at the draw
        {
            let mut c = w.resource_mut::<club::Club>();
            for id in 1..=4u64 {
                c.enter(7, club::Entrant { id, chr: 0, acct: id as i64, name: format!("p{id}") }, 16).unwrap();
            }
        }
        // The draw (all rated 1000: seeded by name): p1 has the bye, p2 v p3 is called and starts.
        w.run_system_once(club_night).unwrap();
        {
            let c = w.resource::<club::Club>();
            assert!(c.running && c.entrants.len() == 3, "p4 wasn't at the venue: {c:?}");
            assert_eq!(c.matches.iter().map(|m| (m.a, m.b)).collect::<Vec<_>>(), vec![(1, None), (2, Some(3))]);
        }
        w.run_system_once(club_night).unwrap();
        assert!(w.resource::<Duels>().pair(2, 3), "the called pair duels");
        assert_eq!(w.resource::<club::Club>().matches[1].state, club::MatchState::Fighting);
        // p3 wins (duel_watch's result): round 2, the final, p1 v p3.
        {
            let mut d = w.resource_mut::<Duels>();
            d.duels.clear();
            d.results.push(([2, 3], Some(1)));
        }
        w.run_system_once(club_night).unwrap();
        assert_eq!(w.resource::<club::Club>().matches.iter().map(|m| (m.a, m.b)).collect::<Vec<_>>(), vec![(1, Some(3))]);
        w.run_system_once(club_night).unwrap();
        {
            let mut d = w.resource_mut::<Duels>();
            assert!(d.pair(1, 3));
            d.duels.clear();
            d.results.push(([1, 3], Some(0)));
        }
        w.run_system_once(club_night).unwrap();
        let c = w.resource::<club::Club>();
        assert!(!c.running);
        assert_eq!(c.awards.iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(), vec![(1, true), (3, false)], "the champion's title and the runner-up's points");
        assert_eq!(c.drawn, Some(7), "one draw a night");
    }

    /// rc134: the club's call goes out only once a bracket's worth of students (`groups.club_min`) is online.
    #[test]
    fn the_club_call_waits_for_enough_students() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = World::new();
        w.insert_resource(Time::<Real>::default());
        w.insert_resource(crate::clock::GameClock { day: 2, minutes: 19.0 * 60.0 + 5.0, scale: 0.5, days: 7 });
        w.init_resource::<Duels>();
        w.init_resource::<Outbox>();
        w.init_resource::<club::Club>();
        let spawn = |w: &mut World, id: u64| {
            let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None };
            w.spawn((PlayerId(id), PlayerName(format!("p{id}")), sp, Position(Vec3::ZERO), PlayerWorld::Overland, Vitals::default(), CombatState::default()));
        };
        for id in 1..CLUB_MIN.get() as u64 {
            spawn(&mut w, id);
        }
        w.run_system_once(club_night).unwrap();
        if !club::enabled() || !switches().duels {
            return;
        }
        assert_eq!(w.resource::<club::Club>().announced, None, "too few online: no call");
        spawn(&mut w, 99);
        w.run_system_once(club_night).unwrap();
        assert_eq!(w.resource::<club::Club>().announced, Some(7), "the call, once enough are online");
    }

    /// Polish pass: a mentor and their mentee write to each other postage-free; nobody else does.
    #[test]
    fn mentoring_letters_travel_postage_free() {
        let _l = lock_published();
        let mut book = MentorBook::default();
        book.pacts.push(Pact { mentee_char: 20, mentee_acct: 2, mentor_char: 10, mentor_acct: 1, since: 0 });
        publish_pacts(&book);
        assert!(post_free(10, 20) && post_free(20, 10));
        assert!(!post_free(10, 30) && !post_free(30, 20));
        assert!(has_pact(10) && has_pact(20) && !has_pact(30));
        let send = shared::trade::MailSend { to: "p2".into(), text: "Good luck in Potions".into(), items: vec![], gold: 0, cod: 0 };
        assert_eq!(crate::owlpost::send_cost_with(&send, true), (0, 0));
        assert!(crate::owlpost::send_cost(&send).1 > 0);
        publish_pacts(&MentorBook::default());
        assert!(!post_free(10, 20));
    }

    #[test]
    fn groups_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(upkeep);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(handle_requests);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(milestones);
        c.initialize(&mut w);
        let mut d = IntoSystem::into_system(nameplates);
        d.initialize(&mut w);
        let mut e = IntoSystem::into_system(social_gate);
        e.initialize(&mut w);
        let mut f = IntoSystem::into_system(duel_watch);
        f.initialize(&mut w);
        let mut g = IntoSystem::into_system(send_syncs);
        g.initialize(&mut w);
        let mut h = IntoSystem::into_system(poll_load);
        h.initialize(&mut w);
        // Shared store phase 3.
        let mut reload = IntoSystem::into_system(reload_on_change);
        reload.initialize(&mut w);
        let mut i = IntoSystem::into_system(duel_floors);
        i.initialize(&mut w);
        let mut j = IntoSystem::into_system(social_hints);
        j.initialize(&mut w);
        let mut k = IntoSystem::into_system(club_night);
        k.initialize(&mut w);
        let mut l = IntoSystem::into_system(club_awards);
        l.initialize(&mut w);
    }
}
