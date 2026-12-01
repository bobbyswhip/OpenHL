//! Lore-loop §6: **Isidora's papers and the Keepers' trail** (docs/design/lore-loop.md §6).
//!
//! - **Papers**: a Year [`MIN_YEAR`]+ student who reads a Restricted Section tome (`school::curfew`'s
//!   `ReadTome`, seen here as `Student::tomes_read` rising) finds the next of Isidora's papers inside it,
//!   in [`PAPERS`] order, once each. The text is HL's own (`RichPaperDefinition` body keys, resolved from
//!   the install's English dictionary at runtime, never stored in source). It arrives as an Owl Post
//!   letter with no parcel (kind [`KIND`]), so it never enters `trade`. The Study Notes reward is unchanged.
//! - **Places**: after some papers the trail points to a place ([`places`]): Percival Rackham's tower (T4),
//!   then the two Pensieve tombs (T5). All are Contested ground. The next paper waits until that place has
//!   been cleared with a study group: at least [`GROUP_MIN`] mates inside the dungeon while
//!   [`CLEAR_SHARE`] of its spawn volumes are cleared in one dungeon cycle (`enemies::Enemies::volume_clears`).
//!   Every mate inside at that moment whose trail stands at that place is credited.
//! - **The last paper** earns the title [`TITLE`] (a name only: no combat effect). No gold is ever paid.
//! - **Store**: the quest store's counters (`quest_counters`, no migration): [`READ`] (papers had) and
//!   [`CLEARED`] (places cleared). The title is the school store's `SchoolOp::Title`.
//! - **"What next?"** ([`suggestion`]): the next step, saying the places are Contested.
//!
//! Escape: `OPENHL_ISIDORA=0` (no papers, no trail, no guide line). Properties: `isidora.*`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    combat::PlayerId,
    net::{PlayerName, PlayerWorld, ReliableChannel, ServerNotice},
    quests::Suggestion,
};

use super::{
    Quester,
    guide::{GuideWorld, Me},
};
use crate::{
    ServerPlayer,
    persist::Persisted,
    school::Student,
    store::{
        Store, now,
        quests::QuestOp,
        school::SchoolOp,
        trade::{MailOp, MailRow},
    },
};

pub mod tuning {
    shared::tunables! {
        prefix = "isidora";
        /// The lowest Year that finds Isidora's papers in a Restricted Section tome.
        #[prop(min = 1.0, max = 7.0)]
        pub static MIN_YEAR: u32 = 6;
        /// Study group mates (counting yourself) who must be inside a trail dungeon for its clear to count.
        /// 1 lets a student clear it alone.
        #[prop(min = 1.0, max = 5.0)]
        pub static GROUP_MIN: u32 = 2;
        /// The share of a trail dungeon's spawn volumes a group clears in one dungeon cycle to clear it.
        #[prop(min = 0.05, max = 1.0)]
        pub static CLEAR_SHARE: f32 = 0.6;
        /// The title the last paper earns (a name only).
        #[prop()]
        pub static TITLE: String = "Keeper of Isidora's Papers".to_owned();
        /// Who the papers' letters are from.
        #[prop()]
        pub static SENDER: String = "Isidora's papers".to_owned();
    }
}
pub use tuning::*;

/// The papers in trail order: HL `RichPaperDefinition` body keys (lore-loop §6; the order is the story's).
/// `NOTE_EVJ_08_02_IsidoraNote2` is left out (no English text in HL's dictionary), and
/// `Quest_EVT_IsidoraNote3` reuses `NOTE_EVJ_08_01_IsidoraNote1`.
pub const PAPERS: [&str; 7] = [
    "NOTE_EVC_01_IsidoraNote1",
    "NOTE_EVC_01_IsidoraNote2",
    "NOTE_EVJ_08_01_IsidoraNote1",
    "Note_EVT_02_IsidoraNote04",
    "Note_EVT_02_IsidoraNote05",
    "Note_EVT_02_IsidoraNote06",
    "Note_EVT_02_IsidoraNote07",
];

/// A place on the trail.
pub struct Place {
    /// It is due once this many papers have been read.
    pub after: usize,
    /// The dungeon's world key (docs/design/dungeons-open-world.md §1.1).
    pub world: &'static str,
    /// HL's mission title key naming it, if one fits.
    pub title_key: Option<&'static str>,
    /// Our name for it when HL's title isn't available.
    pub name: &'static str,
    /// Its danger band.
    pub tier: u8,
}

pub const PLACES_OPEN: [Place; 3] = [
    Place { after: 3, world: "PercivalTower_Dungeon", title_key: Some("FGT_01_PercivalRackhamsTrial_QuestTitle"), name: "Percival Rackham's tower", tier: 4 },
    Place { after: 5, world: "Pensieve_Tomb_1", title_key: None, name: "the first Pensieve tomb", tier: 5 },
    // rc137 (`scratch/notes/rc137-years-protocol.md`): rc76's `DeathlyHallows_Dungeon` has no `DungeonEntrances` row
    // (a mission world: dungeons-open-world.md §1.1), so nobody could enter it and the last paper and title were still
    // out of reach. The last place is the open crypt the Keepers' tomb guardians hold (its band: `dungeon.loot`).
    Place { after: 6, world: "Sanctum_Dungeon_Cavern2", title_key: None, name: "the Sanctum crypt", tier: 2 },
];

/// rc76's trail (`OPENHL_ISIDORA_SANCTUM=0`): the last place is `DeathlyHallows_Dungeon`, which no entrance opens.
const PLACES_RC76: [Place; 3] = [
    Place { after: 3, world: "PercivalTower_Dungeon", title_key: Some("FGT_01_PercivalRackhamsTrial_QuestTitle"), name: "Percival Rackham's tower", tier: 4 },
    Place { after: 5, world: "Pensieve_Tomb_1", title_key: None, name: "the first Pensieve tomb", tier: 5 },
    Place { after: 6, world: "DeathlyHallows_Dungeon", title_key: None, name: "the deepest vault", tier: 5 },
];

/// rc75's trail (`OPENHL_ISIDORA_OPEN_T5=0`): the last place is the closed `Pensieve_Tomb_2`.
const PLACES_RC75: [Place; 3] = [
    Place { after: 3, world: "PercivalTower_Dungeon", title_key: Some("FGT_01_PercivalRackhamsTrial_QuestTitle"), name: "Percival Rackham's tower", tier: 4 },
    Place { after: 5, world: "Pensieve_Tomb_1", title_key: None, name: "the first Pensieve tomb", tier: 5 },
    Place { after: 6, world: "Pensieve_Tomb_2", title_key: Some("FGS_TheFinalRepository_QuestTitle"), name: "the last Pensieve tomb", tier: 5 },
];

/// The trail's places (rc137: the last is the Sanctum crypt; `OPENHL_ISIDORA_SANCTUM=0`: rc76's; `OPENHL_ISIDORA_OPEN_T5=0`:
/// rc75's).
pub fn places() -> &'static [Place; 3] {
    if !shared::social::env_on("OPENHL_ISIDORA_OPEN_T5") {
        &PLACES_RC75
    } else if !shared::social::env_on("OPENHL_ISIDORA_SANCTUM") {
        &PLACES_RC76
    } else {
        &PLACES_OPEN
    }
}

/// Quest counters: papers had, places cleared.
pub const READ: &str = "isidora:read";
pub const CLEARED: &str = "isidora:cleared";
/// The mail kind of a paper.
pub const KIND: &str = "isidora";

/// `OPENHL_ISIDORA=0`: no papers, no trail.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_ISIDORA"))
}

/// Where a character's trail stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The next tome holds paper `n` (0-based).
    Paper(usize),
    /// Place `n` must be cleared first.
    Clear(usize),
    Done,
}

pub fn step(read: u64, cleared: u64) -> Step {
    let (r, c) = (read as usize, cleared as usize);
    if r >= PAPERS.len() {
        Step::Done
    } else if c < places().len() && places()[c].after <= r {
        Step::Clear(c)
    } else {
        Step::Paper(r)
    }
}

/// HL's text for the papers and places, from the install's dictionary (filled by `finish_catalog`).
#[derive(Resource, Default, Clone, Debug)]
pub struct Texts {
    pub ready: bool,
    pub papers: Vec<Option<String>>,
    pub places: Vec<Option<String>>,
}

impl Texts {
    pub fn capture(dict: &HashMap<String, String>) -> Self {
        let get = |k: &str| dict.get(k).map(|s| super::clean_hl_text(s)).filter(|s| !s.is_empty());
        let t = Texts { ready: true, papers: PAPERS.iter().map(|k| get(k)).collect(), places: places().iter().map(|p| p.title_key.and_then(get)).collect() };
        info!("isidora: {} of {} papers and {} of {} place titles resolved from HL's dictionary", t.papers.iter().flatten().count(), PAPERS.len(), t.places.iter().flatten().count(), places().iter().filter(|p| p.title_key.is_some()).count());
        t
    }

    /// A place's label: HL's mission title when it resolved, else our name.
    pub fn label(&self, i: usize) -> String {
        self.places.get(i).cloned().flatten().unwrap_or_else(|| places()[i].name.to_owned())
    }
}

/// The letter for paper `n`: HL's text, then (when a place is due next) where the trail leads.
pub fn letter(texts: &Texts, n: usize) -> Option<String> {
    let mut t = texts.papers.get(n).cloned().flatten()?;
    if let Some(i) = places().iter().position(|p| p.after == n + 1) {
        t.push_str(&format!("\n\nA slip tucked in the tome points to {}.", texts.label(i)));
    }
    Some(t)
}

/// "What next?": the trail's next step for a Year [`MIN_YEAR`]+ student.
pub fn suggestion(me: &Me, g: &GuideWorld, texts: Option<&Texts>) -> Option<Suggestion> {
    if !enabled() || (me.year as u32) < MIN_YEAR.get() {
        return None;
    }
    let (read, cleared) = (me.book.counter(READ), me.book.counter(CLEARED));
    match step(read, cleared) {
        Step::Done => None,
        Step::Paper(n) => {
            let at = g.school.and_then(|s| s.restricted.first().and_then(|&i| s.places.get(i))).map(|p| p.feet);
            Some(Suggestion { text: "Read a Restricted Section tome for Isidora's next paper".into(), why: format!("Paper {} of {}: take a tome after curfew, read it in your common room", n + 1, PAPERS.len()), at, quest: None })
        }
        Step::Clear(i) => {
            let p = &places()[i];
            let label = texts.map_or_else(|| p.name.to_owned(), |t| t.label(i));
            let at = g.dungeons.and_then(|d| d.0.iter().find(|m| !m.is_exit && m.world_key == p.world)).map(|m| m.pos);
            Some(Suggestion { text: format!("Isidora's trail: clear {label} with your study group"), why: format!("T{} and Contested ground: other students can attack you there", p.tier), at, quest: None })
        }
    }
}

/// A study group (or a student alone) for a dungeon clear's tally.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Party {
    Group(u32),
    Solo(u64),
}

fn party_of(pid: u64) -> Party {
    match crate::groups::group_of_id(pid) {
        0 => Party::Solo(pid),
        g => Party::Group(g),
    }
}

/// Volumes each party cleared in a trail dungeon this cycle: (party, world key, cycle) -> volumes.
#[derive(Resource, Default)]
pub struct Trail {
    pub tally: HashMap<(Party, String, u32), HashSet<usize>>,
    /// Papers handed out and places credited since start (tests, logs).
    pub papers: u32,
    pub clears: u32,
    /// Volume clears taken from `enemies` and not yet tallied, and each trail dungeon's volume count.
    pub pending: Vec<(String, usize)>,
    pub volumes: HashMap<String, usize>,
    warned: bool,
}

/// Volumes to clear of `total` (at least one).
pub fn need(total: usize, share: f32) -> usize {
    ((total as f32 * share.clamp(0.0, 1.0)).ceil() as usize).clamp(1, total.max(1))
}

/// Records `volume` cleared in `world` for every party with at least `min` members inside (`inside`:
/// player id and party); returns the parties whose tally reached `need` (their tallies are dropped).
pub fn tally(trail: &mut Trail, world: &str, cycle: u32, volume: usize, inside: &[(u64, Party)], min: usize, need: usize) -> Vec<Party> {
    let mut count: HashMap<Party, usize> = HashMap::new();
    for (_, p) in inside {
        *count.entry(*p).or_default() += 1;
    }
    let mut done = vec![];
    for (party, n) in count {
        if n < min.max(1) {
            continue;
        }
        let key = (party, world.to_owned(), cycle);
        let set = trail.tally.entry(key.clone()).or_default();
        set.insert(volume);
        if set.len() >= need {
            trail.tally.remove(&key);
            done.push(party);
        }
    }
    trail.tally.retain(|k, _| k.1 != world || k.2 == cycle);
    done
}

fn notice(tx: &mut Query<&mut MessageSender<ServerNotice>, With<ClientOf>>, link: Entity, text: String) {
    if let Ok(mut s) = tx.get_mut(link) {
        s.send::<ReliableChannel>(ServerNotice { text, kicked: false });
    }
}

/// A tome read: the next paper (or where the trail waits).
fn watch_reads(
    texts: Res<Texts>,
    mut trail: ResMut<Trail>,
    store: Option<Res<Store>>,
    ids: Option<ResMut<crate::owlpost::MailIds>>,
    mut seen: Local<HashMap<Entity, u32>>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &Persisted, &mut Student, &mut Quester)>,
    mut tx: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    if !enabled() {
        return;
    }
    let mut ids = ids;
    let mut alive = HashSet::new();
    for (e, name, sp, p, mut stu, mut qs) in &mut players {
        alive.insert(e);
        if !stu.loaded || !qs.loaded || p.frozen || p.character_id <= 0 {
            continue;
        }
        let read_now = stu.tomes_read;
        let before = *seen.entry(e).or_insert(read_now);
        if read_now <= before {
            seen.insert(e, read_now);
            continue;
        }
        seen.insert(e, read_now);
        if (stu.year as u32) < MIN_YEAR.get() {
            continue;
        }
        let (read, cleared) = (qs.book.counter(READ), qs.book.counter(CLEARED));
        match step(read, cleared) {
            Step::Done => {}
            Step::Clear(i) => notice(&mut tx, sp.link, format!("No paper in this one: Isidora's trail waits at {}.", texts.label(i))),
            Step::Paper(n) => {
                let Some(text) = letter(&texts, n) else {
                    if !trail.warned {
                        trail.warned = true;
                        warn!("isidora: paper {} has no text (HL's dictionary {}); the trail waits", n + 1, if texts.ready { "lacks its key" } else { "isn't loaded" });
                    }
                    continue;
                };
                let Some(ids) = ids.as_deref_mut() else { continue };
                let character = p.character_id;
                let unix = now();
                let row = MailRow { id: ids.mint(), sender_id: None, sender_name: SENDER.get(), recipient_id: character, kind: KIND.into(), text, sent_at: unix, deliver_at: unix, ..Default::default() };
                let had = n as i64 + 1;
                qs.book.counters.insert(READ.into(), had as u64);
                trail.papers += 1;
                info!("isidora: {} finds paper {had} of {} in a tome (character {character})", name.0, PAPERS.len());
                if let Some(store) = store.as_deref() {
                    // The letter first: a failed counter write repeats a paper, never loses one.
                    store.save("isidora paper", move |r| {
                        r.commit_mail(0, character, None, &MailOp::Send(row.clone()), unix)?;
                        r.commit_quests(character, &[QuestOp::Counter { key: READ.into(), value: had }], unix)
                    });
                }
                notice(&mut tx, sp.link, "Inside the tome: one of Isidora's papers. It's with your owl post.".into());
                if n + 1 == PAPERS.len() {
                    let t = TITLE.get();
                    if !stu.titles.contains(&t) {
                        stu.titles.push(t.clone());
                    }
                    stu.dirty = true;
                    qs.full_sync = true;
                    crate::school::commit(store.as_deref(), &stu, None, vec![SchoolOp::Title { id: t.clone() }]);
                    info!("isidora: {} completes the trail: title \"{t}\"", name.0);
                    notice(&mut tx, sp.link, format!("Isidora's trail is complete. Title: {t}"));
                }
            }
        }
    }
    seen.retain(|e, _| alive.contains(e));
}

/// A trail dungeon's volume cleared: tally it for the parties inside; a party that reaches the share
/// clears the place for its members there whose trail stands at it.
fn watch_clears(
    texts: Res<Texts>,
    mut trail: ResMut<Trail>,
    store: Option<Res<Store>>,
    enemies: Option<ResMut<crate::enemies::Enemies>>,
    worlds: Option<Res<crate::dungeon_world::DungeonWorlds>>,
    mut players: Query<(&PlayerName, &ServerPlayer, &Persisted, &PlayerId, &PlayerWorld, &mut Quester)>,
    mut tx: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    if let Some(mut enemies) = enemies
        && !enemies.volume_clears.is_empty()
    {
        let clears = std::mem::take(&mut enemies.volume_clears);
        if enabled() {
            for (world, volume) in clears.into_iter().filter(|(w, _)| places().iter().any(|p| p.world == w)) {
                let n = enemies.dungeon_volumes(&world);
                trail.volumes.insert(world.clone(), n);
                trail.pending.push((world, volume));
            }
        }
    }
    if trail.pending.is_empty() {
        return;
    }
    for (world, volume) in std::mem::take(&mut trail.pending) {
        let Some(place) = places().iter().position(|p| p.world == world) else { continue };
        let cycle = worlds.as_deref().and_then(|w| w.worlds.get(&world)).map_or(0, |w| w.cycle);
        let inside: Vec<(u64, Party)> = players.iter().filter(|(.., w, _)| matches!(w, PlayerWorld::Dungeon(k) if *k == world)).map(|(_, _, _, pid, ..)| (pid.0, party_of(pid.0))).collect();
        let total = trail.volumes.get(&world).copied().unwrap_or(1);
        let done = tally(&mut trail, &world, cycle, volume, &inside, GROUP_MIN.get() as usize, need(total, CLEAR_SHARE.get()));
        for party in done {
            let label = texts.label(place);
            info!("isidora: {label} ({world}) cleared by {party:?} ({} of {total} volumes this cycle)", need(total, CLEAR_SHARE.get()));
            for (name, sp, p, pid, w, mut qs) in &mut players {
                if !matches!(w, PlayerWorld::Dungeon(k) if *k == world) || party_of(pid.0) != party || !qs.loaded {
                    continue;
                }
                if step(qs.book.counter(READ), qs.book.counter(CLEARED)) != Step::Clear(place) {
                    continue;
                }
                let n = place as i64 + 1;
                qs.book.counters.insert(CLEARED.into(), n as u64);
                trail.clears += 1;
                info!("isidora: {} clears {label} on the trail (character {})", name.0, p.character_id);
                if let Some(store) = store.as_deref()
                    && p.character_id > 0
                {
                    let c = p.character_id;
                    store.save("isidora clear", move |r| r.commit_quests(c, &[QuestOp::Counter { key: CLEARED.into(), value: n }], now()));
                }
                notice(&mut tx, sp.link, format!("Isidora's trail: {label} cleared. Her next paper waits in a Restricted Section tome."));
            }
        }
    }
}

/// Console lines (`/quest isidora ...`, routed by `super::console`).
static CMDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn push_command(line: String) {
    if let Ok(mut c) = CMDS.lock() {
        c.push(line);
    }
}

/// `/quest isidora <player>`: the trail's state and the places a headless check needs (the Restricted
/// Section, the player's common room); `/quest isidora <player> clear`: credits the place the trail
/// waits at, as a study group's clear would (a headless bot can't clear a T4/T5 dungeon).
fn console(
    texts: Res<Texts>,
    store: Option<Res<Store>>,
    school: Option<Res<crate::school::SchoolData>>,
    mut players: Query<(&PlayerName, &Persisted, &Student, &mut Quester)>,
) {
    let lines: Vec<String> = CMDS.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        let Some((name, p, stu, mut qs)) = w.get(2).and_then(|n| players.iter_mut().find(|p| p.0.0.eq_ignore_ascii_case(n))) else {
            println!("usage: /quest isidora <player> [clear]");
            continue;
        };
        let (read, cleared) = (qs.book.counter(READ), qs.book.counter(CLEARED));
        let st = step(read, cleared);
        if w.get(3) == Some(&"clear") {
            let Step::Clear(i) = st else {
                println!("isidora: {} isn't waiting at a place ({st:?})", name.0);
                continue;
            };
            let n = i as i64 + 1;
            qs.book.counters.insert(CLEARED.into(), n as u64);
            if let Some(store) = store.as_deref()
                && p.character_id > 0
            {
                let c = p.character_id;
                store.save("isidora clear", move |r| r.commit_quests(c, &[QuestOp::Counter { key: CLEARED.into(), value: n }], now()));
            }
            println!("isidora: {} clears {} on the trail (console)", name.0, texts.label(i));
            continue;
        }
        let feet = |i: usize| school.as_deref().and_then(|s| s.places.get(i)).map(|p| p.feet);
        let restricted = school.as_deref().and_then(|s| s.restricted.first().copied()).and_then(feet);
        let home = school.as_deref().and_then(|s| s.common_rooms[stu.house as usize]).and_then(feet);
        let at = |v: Option<Vec3>| v.map_or("none".to_owned(), |v| format!("({:.2}, {:.2}, {:.2})", v.x, v.y, v.z));
        println!("isidora: {} Year {} read {read} cleared {cleared} step {st:?} tomes held {} read {}; restricted {} home {}", name.0, stu.year, stu.tomes_held, stu.tomes_read, at(restricted), at(home));
    }
}

pub struct IsidoraPlugin;

impl Plugin for IsidoraPlugin {
    fn build(&self, app: &mut App) {
        info!("isidora: {}", if enabled() { format!("on (Year {}+, groups of {}+, {:.0} % of a dungeon's volumes)", MIN_YEAR.get(), GROUP_MIN.get(), CLEAR_SHARE.get() * 100.0) } else { "off (OPENHL_ISIDORA=0)".to_owned() });
        app.init_resource::<Texts>().init_resource::<Trail>().add_systems(Update, (watch_reads, watch_clears, console).chain().after(super::finish_catalog));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quests::model::Book;

    #[test]
    fn the_trail_runs_in_order() {
        assert_eq!(step(0, 0), Step::Paper(0));
        assert_eq!(step(2, 0), Step::Paper(2));
        assert_eq!(step(3, 0), Step::Clear(0), "the tower after the third paper");
        assert_eq!(step(3, 1), Step::Paper(3));
        assert_eq!(step(5, 1), Step::Clear(1));
        assert_eq!(step(5, 2), Step::Paper(5));
        assert_eq!(step(6, 2), Step::Clear(2));
        assert_eq!(step(6, 3), Step::Paper(6));
        assert_eq!(step(7, 3), Step::Done);
        assert_eq!(step(9, 9), Step::Done);
        assert_eq!(PAPERS.iter().collect::<HashSet<_>>().len(), PAPERS.len(), "each paper once");
        assert!(places().windows(2).all(|w| w[0].after <= w[1].after) && places().iter().all(|p| p.after < PAPERS.len()));
        // rc137: each place's tier is its band (the guide says it), and no place is sealed.
        let cfg = crate::dungeon_loot::tuning::LOOT.get().0;
        for p in places() {
            assert_eq!(p.tier, cfg.band_of(p.world), "{}", p.world);
            assert!(!shared::net::dungeon_sealed(p.world, p.world), "{} is closed by dungeons.disabled", p.world);
        }
    }

    /// rc137: every place on the trail has an entrance in the game's `DungeonEntrances` (rc76's `DeathlyHallows_Dungeon`
    /// had none, so the last paper and title were out of reach). Skips without the HL data.
    #[test]
    fn every_trail_place_has_an_entrance() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            println!("every_trail_place_has_an_entrance: no HL data on this machine; skipped");
            return;
        };
        let marks = crate::dungeons::load_points(&db, [0.0; 3]).expect("dungeon entrances");
        for p in places() {
            assert!(marks.iter().any(|m| !m.is_exit && m.world_key == p.world), "{}: no entrance opens it", p.world);
        }
        assert!(!marks.iter().any(|m| m.world_key == PLACES_RC76[2].world), "rc76's last place has no entrance (the bug)");
    }

    fn texts() -> Texts {
        // Stand-ins: HL's own text is read from the install at runtime, never kept in source.
        let mut d: HashMap<String, String> = PAPERS.iter().enumerate().map(|(i, k)| (k.to_string(), format!("<i>paper {}</i>", i + 1))).collect();
        d.insert("FGT_01_PercivalRackhamsTrial_QuestTitle".into(), "Tower Trial".into());
        Texts::capture(&d)
    }

    #[test]
    fn letters_carry_the_paper_and_where_it_leads() {
        let t = texts();
        assert_eq!(letter(&t, 0).as_deref(), Some("paper 1"), "HL's tags dropped, no pointer yet");
        assert_eq!(letter(&t, 2).unwrap(), "paper 3\n\nA slip tucked in the tome points to Tower Trial.");
        assert!(letter(&t, 4).unwrap().ends_with("points to the first Pensieve tomb."), "our name where HL has no title");
        assert!(letter(&t, 5).unwrap().ends_with("points to the Sanctum crypt."));
        assert_eq!(letter(&t, 6).as_deref(), Some("paper 7"));
        assert_eq!(letter(&Texts::default(), 0), None, "no dictionary, no paper");
    }

    #[test]
    fn a_clear_needs_a_group_and_the_share() {
        assert_eq!(need(10, 0.6), 6);
        assert_eq!(need(3, 0.6), 2);
        assert_eq!(need(1, 0.6), 1);
        assert_eq!(need(0, 0.6), 1);
        let mut t = Trail::default();
        let (a, b, c) = (Party::Group(7), Party::Solo(3), Party::Group(9));
        let inside = [(1, a), (2, a), (3, b), (4, c)];
        assert!(tally(&mut t, "Pensieve_Tomb_1", 0, 0, &inside, 2, 2).is_empty());
        assert!(tally(&mut t, "Pensieve_Tomb_1", 0, 0, &inside, 2, 2).is_empty(), "the same volume again counts once");
        assert_eq!(tally(&mut t, "Pensieve_Tomb_1", 0, 1, &inside, 2, 2), vec![a], "a group of two; a lone student and a lone mate don't count");
        assert!(tally(&mut t, "Pensieve_Tomb_1", 0, 2, &inside, 2, 2).is_empty(), "the tally starts over");
        assert!(tally(&mut t, "Pensieve_Tomb_1", 1, 3, &inside, 2, 2).is_empty());
        assert!(!t.tally.keys().any(|k| k.2 == 0), "a new dungeon cycle drops the old tallies");
        let mut solo = tally(&mut t, "PercivalTower_Dungeon", 0, 0, &inside, 1, 1);
        solo.sort_by_key(|p| format!("{p:?}"));
        assert_eq!(solo.len(), 3, "isidora.group_min 1: anyone inside");
    }

    #[test]
    fn what_next_names_the_step_and_the_danger() {
        let t = texts();
        let mut book = Book::default();
        let s = crate::school::SchoolData::default();
        let g = GuideWorld { school: Some(&s), ..default() };
        let me = |year: u8, book: &Book| -> Option<Suggestion> {
            let m = Me { pos: Vec3::ZERO, year, house: Default::default(), area: crate::quests::model::Area::Hogwarts, discovered: None, chest: None, book, econ: &[], exam_short: None, student: None, alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
            suggestion(&m, &g, Some(&t))
        };
        assert_eq!(me(5, &book), None, "Years 6-7 only");
        assert!(me(6, &book).unwrap().text.contains("Restricted Section tome"));
        book.counters.insert(READ.into(), 3);
        let s3 = me(7, &book).unwrap();
        assert!(s3.text.contains("clear Tower Trial") && s3.why.contains("Contested") && s3.why.starts_with("T4"), "{s3:?}");
        book.counters.insert(CLEARED.into(), 1);
        book.counters.insert(READ.into(), 5);
        assert!(me(7, &book).unwrap().why.starts_with("T5 and Contested"));
        book.counters.insert(READ.into(), 7);
        book.counters.insert(CLEARED.into(), 3);
        assert_eq!(me(7, &book), None, "done");
    }

    /// The trail's systems initialise and run in a World with a real store: a Year 6 student who reads a
    /// tome gets paper 1 by owl once; a Year 5 doesn't; a group clearing the tower moves its member on.
    #[test]
    fn isidora_systems_initialise_and_deliver() {
        let (store, _thread) = Store::spawn(Box::new(crate::store::sqlite::SqliteRepo::memory().unwrap()));
        let (a6, c6, c5) = store
            .call_blocking(|r| {
                let a = r.create_account("isidora_acct", "h", 1).unwrap().unwrap();
                let c6 = r.save_character(a.id, "Ada", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
                let c5 = r.save_character(a.id, "Bea", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
                (a.id, c6, c5)
            })
            .unwrap();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(store.clone()).init_resource::<crate::owlpost::MailIds>().add_plugins(IsidoraPlugin);
        // `after(finish_catalog)` needs the system in the schedule.
        app.add_systems(Update, super::super::finish_catalog);
        app.insert_resource(super::super::Quests::for_test(Default::default())).init_resource::<super::super::feed::WatchedPlaces>();
        *app.world_mut().resource_mut::<Texts>() = texts();
        let spawn = |app: &mut App, name: &str, chr: i64, year: u8, pid: u64| {
            let link = app.world_mut().spawn_empty().id();
            let mut stu = Student::new(Default::default(), false, Some((a6, chr)));
            stu.loaded = true;
            stu.year = year;
            let mut qs = Quester::new(Some((a6, chr)));
            qs.loaded = true;
            app.world_mut()
                .spawn((
                    ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(pid), placed: true, spawned_at: 0.0, cell: None },
                    Persisted::new(a6, chr, 0.0, None, 60.0),
                    PlayerName(name.into()),
                    PlayerId(pid),
                    PlayerWorld::Overland,
                    stu,
                    qs,
                ))
                .id()
        };
        let ada = spawn(&mut app, "Ada", c6, 6, 1);
        let bea = spawn(&mut app, "Bea", c5, 5, 2);
        app.update();
        for e in [ada, bea] {
            app.world_mut().get_mut::<Student>(e).unwrap().tomes_read += 1;
        }
        app.update();
        app.update();
        let inbox = |c: i64| store.call_blocking(move |r| r.load_inbox(c, now() + 5).unwrap()).unwrap();
        let got = inbox(c6);
        assert_eq!(got.iter().filter(|m| m.kind == KIND).count(), 1, "{got:?}");
        assert!(got[0].text == "paper 1" && got[0].items.is_empty() && got[0].gold == 0 && got[0].sender_id.is_none(), "a letter with no parcel: {got:?}");
        assert!(inbox(c5).is_empty(), "Year 5 finds no paper");
        let saved = store.call_blocking(move |r| r.load_quests(c6).unwrap()).unwrap();
        assert!(saved.counters.contains(&(READ.to_owned(), 1)), "{:?}", saved.counters);
        // Two more papers, then the tower: the clear needs the group inside.
        app.world_mut().get_mut::<Quester>(ada).unwrap().book.counters.insert(READ.into(), 3);
        app.world_mut().entity_mut(ada).insert(PlayerWorld::Dungeon("PercivalTower_Dungeon".into()));
        let _g = crate::groups::lock_published();
        crate::groups::publish_for_test(&[(1, 42, vec![2]), (2, 42, vec![1])]);
        let clear = |app: &mut App, v: usize| {
            let mut t = app.world_mut().resource_mut::<Trail>();
            t.volumes.insert("PercivalTower_Dungeon".into(), 2);
            t.pending.push(("PercivalTower_Dungeon".into(), v));
        };
        // Alone inside (the mate is in the Overland): no clear.
        clear(&mut app, 0);
        clear(&mut app, 1);
        app.update();
        assert_eq!(app.world().resource::<Trail>().clears, 0, "a study group must be inside");
        assert_eq!(app.world().get::<Quester>(ada).unwrap().book.counter(CLEARED), 0);
        // The mate comes in: the group clears the tower (2 of 2 volumes at 0.6); only Ada stands at it.
        app.world_mut().entity_mut(bea).insert(PlayerWorld::Dungeon("PercivalTower_Dungeon".into()));
        clear(&mut app, 0);
        app.update();
        assert_eq!(app.world().resource::<Trail>().clears, 0, "one volume of two");
        clear(&mut app, 1);
        app.update();
        crate::groups::publish_for_test(&[]);
        assert_eq!(app.world().resource::<Trail>().clears, 1);
        assert_eq!(app.world().get::<Quester>(ada).unwrap().book.counter(CLEARED), 1);
        assert_eq!(app.world().get::<Quester>(bea).unwrap().book.counter(CLEARED), 0, "Bea's trail isn't at the tower");
        let saved = store.call_blocking(move |r| r.load_quests(c6).unwrap()).unwrap();
        assert!(saved.counters.contains(&(CLEARED.to_owned(), 1)), "{:?}", saved.counters);
        assert_eq!(app.world().resource::<Trail>().papers, 1);
    }

    /// The last paper earns the title, once.
    #[test]
    fn the_last_paper_earns_the_title() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<crate::owlpost::MailIds>().add_plugins(IsidoraPlugin);
        app.add_systems(Update, super::super::finish_catalog);
        app.insert_resource(super::super::Quests::for_test(Default::default())).init_resource::<super::super::feed::WatchedPlaces>();
        *app.world_mut().resource_mut::<Texts>() = texts();
        let link = app.world_mut().spawn_empty().id();
        let mut stu = Student::new(Default::default(), false, None);
        (stu.loaded, stu.year) = (true, 7);
        let mut qs = Quester::new(None);
        qs.book.counters.insert(READ.into(), 6);
        qs.book.counters.insert(CLEARED.into(), 3);
        let e = app
            .world_mut()
            .spawn((ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(5), placed: true, spawned_at: 0.0, cell: None }, Persisted::new(1, 9, 0.0, None, 60.0), PlayerName("Cy".into()), PlayerId(5), PlayerWorld::Overland, stu, qs))
            .id();
        app.update();
        app.world_mut().get_mut::<Student>(e).unwrap().tomes_read += 1;
        app.update();
        let stu = app.world().get::<Student>(e).unwrap();
        assert_eq!(stu.titles, vec![TITLE.get()]);
        assert_eq!(app.world().get::<Quester>(e).unwrap().book.counter(READ), 7);
        app.world_mut().get_mut::<Student>(e).unwrap().tomes_read += 1;
        app.update();
        assert_eq!(app.world().get::<Student>(e).unwrap().titles.len(), 1, "done: no more papers, one title");
    }
}
