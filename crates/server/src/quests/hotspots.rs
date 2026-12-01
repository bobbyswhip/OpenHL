//! Lore-loop §10: **Ancient Magic hotspots** (docs/design/lore-loop.md §10, owner gate Q1).
//!
//! - **What it is**: HL's 20 `AncientMagicLocations` rows (read from the player's `PhoenixGameData.sqlite`) are places
//!   in the Highlands where ancient magic lingers. A student who walks within [`REACH_M`] of one finds it, once ever.
//!   Within [`SENSE_M`] of one not yet found they are told, once a session, that ancient magic stirs nearby; "What
//!   next?" names the nearest one within [`GUIDE_M`].
//! - **The challenge**: each find feeds HL's locked `FGC_Ancient_Magic` challenge (tiers 2 / 6 / 12, HL's own
//!   `AchievementCriteria`). Its only HL reward, the combat ability `RPG_BonusAncientMagicBars`, is dropped: a tier
//!   pays nothing but the journal line, and the last tier the title [`TITLE`] (a name only). `Vitals::ancient` is
//!   never touched, no gold, items or house points are paid, and no collection row is added (collection
//!   milestones pay galleons).
//! - **Store**: the quest store's counters (`quest_counters`, no migration): `seen:hotspot:<HL row name>`, one per
//!   hotspot; the challenge reads their count (`uniq:seen:hotspot:`).
//! - **Wire**: none. Finds and the sense line are `ServerNotice`s, the tiers the existing `QuestNotice`s, the
//!   suggestion the existing "What next?" list. HL's glow sphere and map icons need client work (see the notes).
//!
//! Gate: `hotspots.enabled` (default **off** until the owner answers Q1; read at startup). Off: nothing is
//! loaded or tracked and the challenge stays locked as before.

#![allow(clippy::type_complexity)]

use std::collections::HashSet;

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    net::{PlayerName, PlayerWorld, ReliableChannel, ServerNotice},
    quests::Suggestion,
};

use super::{
    Quester,
    feed::GameBus,
    guide::{GuideWorld, Me},
    model::Ev,
};
use crate::{ServerPlayer, ServerSettings, school::Student};

pub mod tuning {
    shared::tunables! {
        prefix = "hotspots";
        /// Owner gate (lore-loop Q1): HL's Ancient Magic hotspots as a collection with no combat effect,
        /// feeding the `FGC_Ancient_Magic` challenge. Off: the challenge stays locked and nothing is tracked.
        #[prop(reload = Restart)]
        pub static ENABLED: bool = false;
        /// A student this close to a hotspot finds it (3D, so a broom passing high over it doesn't).
        #[prop(unit = "m", min = 1.0, max = 50.0)]
        pub static REACH_M: f32 = 6.0;
        /// Within this of a hotspot not yet found, a student is told once a session that ancient magic stirs nearby (0: never).
        #[prop(unit = "m", min = 0.0, max = 500.0)]
        pub static SENSE_M: f32 = 60.0;
        /// "What next?" names the nearest hotspot not yet found within this (0: never).
        #[prop(unit = "m", min = 0.0, max = 5000.0)]
        pub static GUIDE_M: f32 = 600.0;
        /// The lowest Year that finds hotspots (1: everyone; fun-review §3.2's alternative is a Year 6-7 line).
        #[prop(min = 1.0, max = 7.0)]
        pub static MIN_YEAR: u32 = 1;
        /// The title the challenge's last tier earns (a name only; read when the catalog is built).
        #[prop(reload = Restart)]
        pub static TITLE: String = "Seeker of Ancient Magic".to_owned();
    }
}
pub use tuning::*;

/// HL's challenge these finds feed.
pub const CHALLENGE: &str = "FGC_Ancient_Magic";
/// The challenge's counter: how many `seen:hotspot:` keys are set.
pub const COUNTER: &str = "uniq:seen:hotspot:";

/// The owner gate (`hotspots.enabled`).
pub fn enabled() -> bool {
    ENABLED.get()
}

/// A hotspot's quest counter (0/1).
pub fn key(name: &str) -> String {
    format!("seen:hotspot:{name}")
}

/// One HL hotspot: its `AncientMagicLocations.Name` and position (world m).
#[derive(Clone, Debug, PartialEq)]
pub struct Hotspot {
    pub name: String,
    pub pos: Vec3,
}

/// This world's hotspots (empty when off or without the game DB).
#[derive(Resource, Default, Clone, Debug)]
pub struct Hotspots(pub Vec<Hotspot>);

/// HL's UE centimetres (X, Y, Z-up) → this world's metres (Y-up), as `collect::data` converts.
fn ue_to_world(x: f64, y: f64, z: f64, origin: [f32; 3]) -> Vec3 {
    Vec3::new((x as f32 - origin[0]) * 0.01, (z as f32 - origin[2]) * 0.01, (y as f32 - origin[1]) * 0.01)
}

/// The `AncientMagicLocations` rows near this world's regions (within `near_m` of one), by name.
pub fn load(db: &std::path::Path, origin: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> anyhow::Result<Vec<Hotspot>> {
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let rows = hlassets::gamedb::named_points(&conn, "AncientMagicLocations", None)?;
    let mut v: Vec<Hotspot> = rows
        .into_iter()
        .map(|r| Hotspot { pos: ue_to_world(r.x, r.y, r.z, origin), name: r.name })
        .filter(|h| region_bounds.is_empty() || region_bounds.iter().any(|b| shared::worldcol::aabb_dist(h.pos, *b) <= near_m))
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

/// The nearest hotspot `found` says isn't found yet: (index, distance).
pub fn nearest_unfound(spots: &[Hotspot], pos: Vec3, found: impl Fn(&str) -> bool) -> Option<(usize, f32)> {
    spots.iter().enumerate().filter(|(_, h)| !found(&h.name)).map(|(i, h)| (i, h.pos.distance(pos))).min_by(|a, b| a.1.total_cmp(&b.1))
}

/// What a student at `pos` meets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Meet {
    /// Within reach of hotspot `i`: found.
    Found(usize),
    /// Within sensing range of hotspot `i`.
    Sense(usize),
}

/// The rule: the nearest hotspot not yet found is found within `reach`, sensed within `sense` (0: never).
pub fn meet(spots: &[Hotspot], pos: Vec3, found: impl Fn(&str) -> bool, reach: f32, sense: f32) -> Option<Meet> {
    let (i, d) = nearest_unfound(spots, pos, found)?;
    if d <= reach {
        Some(Meet::Found(i))
    } else if sense > 0.0 && d <= sense {
        Some(Meet::Sense(i))
    } else {
        None
    }
}

/// Session state of [`discover`]: finds sent to the quest bus and not yet in the book, sense lines said.
#[derive(Default)]
pub struct Seen {
    pending: HashSet<(Entity, usize)>,
    sensed: HashSet<(Entity, usize)>,
}

/// Twice a second: every Overland student of [`MIN_YEAR`]+ near a hotspot finds or senses it. The find is a quest
/// event ([`Ev::Hotspot`]), so `super::process` counts it, pays the challenge's tiers and saves the counter.
pub fn discover(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut seen: Local<Seen>,
    spots: Res<Hotspots>,
    bus: Option<Res<GameBus>>,
    players: Query<(Entity, &ServerPlayer, &PlayerName, &Position, Option<&PlayerWorld>, &Quester, Option<&Student>)>,
    mut notices: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    if now < *next || spots.0.is_empty() {
        return;
    }
    *next = now + 0.5;
    let seen = &mut *seen;
    seen.pending.retain(|(e, i)| players.get(*e).is_ok_and(|p| p.5.book.counter(&key(&spots.0[*i].name)) == 0));
    seen.sensed.retain(|(e, _)| players.contains(*e));
    let (reach, sense, total) = (REACH_M.get(), SENSE_M.get(), spots.0.len());
    for (e, sp, name, pos, world, qs, student) in &players {
        if !qs.loaded || world.is_some_and(|w| !crate::dungeons::in_overland(w)) || student.map_or(1, |s| s.year) < MIN_YEAR.get() as u8 {
            continue;
        }
        let found = |n: &str| qs.book.counter(&key(n)) > 0 || spots.0.iter().position(|h| h.name == n).is_some_and(|i| seen.pending.contains(&(e, i)));
        let text = match meet(&spots.0, pos.0, found, reach, sense) {
            Some(Meet::Found(i)) => {
                seen.pending.insert((e, i));
                super::emit(bus.as_deref(), e, Ev::Hotspot { name: spots.0[i].name.clone() });
                let have = spots.0.iter().filter(|h| qs.book.counter(&key(&h.name)) > 0).count() + 1;
                info!("hotspots: {} found {} ({have}/{total})", name.0, spots.0[i].name);
                format!("Ancient magic lingers here. Hotspots found: {have}/{total}.")
            }
            Some(Meet::Sense(i)) if seen.sensed.insert((e, i)) => {
                info!("hotspots: {} senses {} ({:.0} m)", name.0, spots.0[i].name, spots.0[i].pos.distance(pos.0));
                "Ancient magic stirs nearby.".to_owned()
            }
            _ => continue,
        };
        if let Ok(mut tx) = notices.get_mut(sp.link) {
            tx.send::<ReliableChannel>(ServerNotice { text, kicked: false });
        }
    }
}

/// "What next?": the nearest hotspot not yet found within [`GUIDE_M`].
pub fn suggestion(me: &Me, g: &GuideWorld) -> Option<Suggestion> {
    let spots = g.hotspots?;
    let r = GUIDE_M.get();
    if r <= 0.0 || (me.year as u32) < MIN_YEAR.get() {
        return None;
    }
    let (i, d) = nearest_unfound(&spots.0, me.pos, |n| me.book.counter(&key(n)) > 0).filter(|(_, d)| *d <= r)?;
    Some(Suggestion { text: "Seek the Ancient Magic hotspot".into(), why: format!("{d:.0} m away"), at: Some(spots.0[i].pos), quest: None })
}

/// Console lines (`/quest hotspots ...`, routed by `super::console`).
static CMDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn push_command(line: String) {
    if let Ok(mut c) = CMDS.lock() {
        c.push(line);
    }
}

/// `/quest hotspots`: the gate and every hotspot's place; `/quest hotspots <player>`: which they've found and how
/// far the nearest other one is.
fn console(spots: Res<Hotspots>, players: Query<(&PlayerName, &Position, &Quester)>) {
    let lines: Vec<String> = CMDS.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        let at = |v: Vec3| format!("({:.1}, {:.1}, {:.1})", v.x, v.y, v.z);
        match w.get(2) {
            None => {
                println!("hotspots: {} ({} in this world; reach {} m, sense {} m, guide {} m, Year {}+)", if enabled() { "on" } else { "off (hotspots.enabled = false)" }, spots.0.len(), REACH_M.get(), SENSE_M.get(), GUIDE_M.get(), MIN_YEAR.get());
                for h in &spots.0 {
                    println!("  {:<48} {}", h.name, at(h.pos));
                }
            }
            Some(n) => {
                let Some((name, pos, qs)) = players.iter().find(|p| p.0.0.eq_ignore_ascii_case(n)) else {
                    println!("usage: /quest hotspots [player]");
                    continue;
                };
                let got: Vec<&str> = spots.0.iter().filter(|h| qs.book.counter(&key(&h.name)) > 0).map(|h| h.name.as_str()).collect();
                let near = nearest_unfound(&spots.0, pos.0, |n| qs.book.counter(&key(n)) > 0).map_or("none".to_owned(), |(i, d)| format!("{} {} ({d:.0} m)", spots.0[i].name, at(spots.0[i].pos)));
                println!("hotspots: {} found {}/{} {got:?}; nearest other: {near}", name.0, got.len(), spots.0.len());
            }
        }
    }
}

/// Loads this world's hotspots when the gate is on; `super::finish_catalog` reads the count.
pub struct HotspotsPlugin {
    pub db: Option<std::path::PathBuf>,
}

impl Plugin for HotspotsPlugin {
    fn build(&self, app: &mut App) {
        let mut spots = vec![];
        if enabled() {
            let world = app.world().get_resource::<ServerSettings>().and_then(|s| s.world.clone());
            match (&self.db, world) {
                (Some(db), Some(w)) => {
                    let bounds: Vec<(Vec3, Vec3)> = w.regions.iter().filter(|r| !r.is_backdrop()).filter_map(|r| r.bounds).collect();
                    match load(db, w.origin_ue_cm, &bounds, crate::collectibles::tuning::LOAD_RADIUS.get()) {
                        Ok(v) => spots = v,
                        Err(e) => warn!("hotspots: no AncientMagicLocations ({e:#})"),
                    }
                }
                _ => warn!("hotspots: on, but no game DB or world: none"),
            }
            info!("hotspots: on ({} of HL's Ancient Magic hotspots in this world)", spots.len());
        } else {
            info!("hotspots: off (hotspots.enabled = false)");
        }
        app.insert_resource(Hotspots(spots)).add_systems(Update, (discover.before(super::process), console.after(super::console)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quests::model::{Book, Catalog, ChallengeDef, Ctx, Reward, counter_keys};
    use shared::quests::Txt;

    fn spots() -> Vec<Hotspot> {
        vec![Hotspot { name: "AMagic_A".into(), pos: Vec3::ZERO }, Hotspot { name: "AMagic_B".into(), pos: Vec3::new(100.0, 0.0, 0.0) }]
    }

    #[test]
    fn reach_finds_sense_warns_and_found_ones_are_skipped() {
        let s = spots();
        let none = |_: &str| false;
        assert_eq!(meet(&s, Vec3::new(5.0, 0.0, 0.0), none, 6.0, 60.0), Some(Meet::Found(0)));
        assert_eq!(meet(&s, Vec3::new(30.0, 0.0, 0.0), none, 6.0, 60.0), Some(Meet::Sense(0)));
        assert_eq!(meet(&s, Vec3::new(30.0, 0.0, 0.0), none, 6.0, 0.0), None, "sense 0: never");
        assert_eq!(meet(&s, Vec3::new(0.0, 20.0, 0.0), none, 6.0, 10.0), None, "a broom high overhead");
        assert_eq!(meet(&s, Vec3::new(5.0, 0.0, 0.0), |n| n == "AMagic_A", 6.0, 60.0), None, "A found; B is 95 m off");
        assert_eq!(meet(&s, Vec3::new(97.0, 0.0, 0.0), |n| n == "AMagic_A", 6.0, 60.0), Some(Meet::Found(1)));
    }

    #[test]
    fn ue_rows_convert_like_the_collectibles() {
        assert_eq!(ue_to_world(100.0, 200.0, 300.0, [0.0, 0.0, 0.0]), Vec3::new(1.0, 3.0, 2.0));
    }

    /// The finds count once each, through the challenge's counter; the tiers pay only the title.
    #[test]
    fn finds_fill_the_challenge_once_each_and_pay_only_the_title() {
        let tiers = [2, 6, 12].iter().enumerate().map(|(t, n)| (*n, Txt::en(format!("tier {t}")), if t == 2 { vec![Reward::Title("T".into())] } else { vec![] })).collect();
        let cat = Catalog { challenges: vec![ChallengeDef { id: CHALLENGE.into(), title: Txt::en("AM"), desc: Txt::en(""), counter: COUNTER.into(), tiers, unavailable: None, category: String::new() }], ..Default::default() };
        let ctx = Ctx { year: 1, now: 0, character: 1, own_room: None, dungeon: None };
        let mut b = Book::default();
        assert_eq!(counter_keys(&Ev::Hotspot { name: "X".into() }), vec![key("X")]);
        let mut tiers_hit = vec![];
        for i in 0..12 {
            let ev = Ev::Hotspot { name: format!("AMagic_{i}") };
            tiers_hit.extend(b.apply(&cat, &ctx, &ev));
            tiers_hit.extend(b.apply(&cat, &ctx, &ev));
        }
        assert_eq!(b.counter(COUNTER), 12, "a hotspot found twice counts once");
        assert_eq!(tiers_hit.len(), 3, "{tiers_hit:?}");
    }

    /// The real HL table (skipped without the player's game DB): 20 rows, and HL's tiers 2 / 6 / 12 come through
    /// `content::hl_challenges` with no gold, items or house points.
    #[test]
    fn hl_rows_and_tiers_from_the_game_db() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()).and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            return;
        };
        let v = load(&db, [0.0; 3], &[], 0.0).unwrap();
        assert_eq!(v.len(), 20);
        assert!(v.iter().all(|h| h.name.starts_with("AMagic_")));
        let c = super::super::content::hl_challenges(&db).unwrap();
        let am = c.iter().find(|c| c.id == CHALLENGE).expect("HL's challenge");
        assert_eq!(am.tiers.iter().map(|t| t.0).collect::<Vec<_>>(), [2, 6, 12]);
        assert!(am.tiers.iter().flat_map(|t| &t.2).all(|r| matches!(r, Reward::Title(_))), "{:?}", am.tiers);
        assert_eq!(am.tiers.iter().flat_map(|t| &t.2).count(), 1, "the last tier's title only");
    }

    /// The gate (`hotspots.enabled`): off, HL's challenge stays locked; on, it reads the hotspot counter, unless
    /// this world has none of HL's hotspots.
    #[test]
    fn the_gate_unlocks_the_challenge() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()).and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            return;
        };
        let am = |n: u32| {
            let f = super::super::content::WorldFacts { hotspots: n, ..Default::default() };
            super::super::content::build(Some(&db), &f).0.challenges.into_iter().find(|c| c.id == CHALLENGE).expect("HL's challenge")
        };
        tuning::register();
        assert!(!ENABLED.get(), "off by default");
        assert!(am(20).unavailable.is_some(), "off: locked as before");
        let set = |on: bool| crate::props_cfg::with_layers(|l| l.set_console("hotspots.enabled", &shared::props::PropValue::Bool(on))).expect("hotspots.enabled");
        set(true);
        let (on, none) = (am(20), am(0));
        let _ = crate::props_cfg::with_layers(|l| l.reset_console("hotspots.enabled"));
        assert_eq!((on.counter.as_str(), on.unavailable.as_deref()), (COUNTER, None));
        assert!(none.unavailable.is_some(), "no hotspots in this world: locked");
    }

    /// The system end to end: a Year 1 walking up to a hotspot gets one find on the quest bus (not one per tick), and
    /// nothing in a dungeon or below `hotspots.min_year`.
    #[test]
    fn walking_up_to_a_hotspot_sends_one_find() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<GameBus>().insert_resource(Hotspots(spots())).add_systems(Update, discover);
        let sp = || crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let ada = app.world_mut().spawn((sp(), PlayerName("Ada".into()), Position(Vec3::new(3.0, 1.0, 0.0)), Quester::new(None))).id();
        app.world_mut().spawn((sp(), PlayerName("Bea".into()), Position(Vec3::new(3.0, 1.0, 0.0)), Quester::new(None), PlayerWorld::Dungeon("Test".into())));
        app.update();
        let evs = app.world().resource::<GameBus>().drain();
        assert_eq!(evs, vec![(ada, Ev::Hotspot { name: "AMagic_A".into() })]);
        // Half a second later, the book not yet updated: still pending, not sent again.
        std::thread::sleep(std::time::Duration::from_millis(600));
        app.update();
        assert!(app.world().resource::<GameBus>().drain().is_empty(), "pending, not sent twice");
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((discover, console));
        schedule.initialize(&mut world).expect("hotspot systems initialise");
    }
}
