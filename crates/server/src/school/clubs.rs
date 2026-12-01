//! rc97 (progression.md §1A.1, §4.2: "club attendance +2", club titles): **HL's school clubs meet**.
//!
//! The bells announced a club every evening, but nothing happened there. HL's own `Club` rows
//! (`SchoolData::clubs`: the Grubs in the Greenhouses on Monday, Music in the Transfiguration classroom on
//! Wednesday, Art Appreciation on Thursday, the Dare Club on Saturday morning, the Rat Race at
//! Hogsmeade's water mill on Saturday night, the Troll Club on the Viaduct Bridge on Sunday) now meet at
//! HL's day, time and place, and HL's students already walk there (`population`'s club rows).
//!
//! - A student inside the club's location volume for [`ATTEND_MIN`] game minutes of the meeting
//!   attends: [`POINTS`] house points (inside the weekly cap, once per meeting and character), when at
//!   least [`MIN_ACCOUNTS`] accounts attended.
//! - The meetings are counted (quest counter `club:<activity>`); the [`TITLE_MEETINGS`]th of one club
//!   gives its title ("Grubs Club Member").
//! - The Grubs (HL's Herbology club, [`GRUBS`]) turn the soil of the attending student's greenhouse pots
//!   ([`GRUBS_SOIL`]): fun pass 2's tired soil forgets their last crop, as rotating crops already does.
//! - The bells announce every club at its HL day and place; "What next?" names the next meeting.
//! - No gold, no items, no Knowledge.
//!
//! Escape: `OPENHL_CLUBS=0` (no attendance, the old fixed club announcements).

use std::collections::{HashMap, HashSet};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    net::PlayerName,
    quests::Suggestion,
    school::{SchoolEvent, SchoolEventKind, hhmm_label, hhmm_min},
};

use super::{SchoolData, Student, data::ClubDef, data::display_name, data::room_name, event, feet, house::HouseLedger};
use crate::{
    ServerPlayer,
    gathering::Crafting,
    inventory::Inventory,
    persist::Persisted,
    quests::Quester,
    store::{CraftOp, Store, now, quests::QuestOp},
};

pub mod tuning {
    shared::tunables! {
        prefix = "clubs";
        /// House points for attending a club meeting (progression.md §4.2), inside the weekly cap (0: none).
        #[prop(min = 0.0, max = 10.0)]
        pub static POINTS: i32 = 2;
        /// Game minutes of a meeting a student must be there (HL's meetings run 30).
        #[prop(unit = "game min", min = 1.0, max = 120.0)]
        pub static ATTEND_MIN: u32 = 10;
        /// Different accounts that must attend before anyone is paid (1: a club of one still meets).
        #[prop(min = 1.0, max = 24.0)]
        pub static MIN_ACCOUNTS: u32 = 1;
        /// Meetings of one club that earn its title (0: no titles).
        #[prop(min = 0.0, max = 100.0)]
        pub static TITLE_MEETINGS: u32 = 4;
        /// HL club rows that pay nothing here, comma-separated (the Tuesday Duelling Club has its own bracket;
        /// HL's detention row is a `Club` row too).
        #[prop()]
        pub static SKIP: String = "DuelingClub,Detention".to_owned();
        /// HL's Herbology club.
        #[prop()]
        pub static GRUBS: String = "GrubsClub".to_owned();
        /// The Grubs turn the soil of an attending student's greenhouse pots (tired soil forgets the last crop).
        #[prop()]
        pub static GRUBS_SOIL: bool = true;
        /// "What next?" names a club meeting that starts within this many game minutes.
        #[prop(unit = "game min", min = 0.0, max = 600.0)]
        pub static GUIDE_MIN: u32 = 120;
        /// Slack around the club's location volume.
        #[prop(unit = "m", min = 0.0, max = 20.0)]
        pub static MARGIN_M: f32 = 2.0;
    }
}
pub use tuning::*;

/// `OPENHL_CLUBS=0`: clubs pay nothing and the bells keep their old fixed lines.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_CLUBS"))
}

/// `GrubsClub` → `Grubs Club`, `DuelingClub` → `Duelling Club`.
pub fn name(activity: &str) -> String {
    match activity {
        "DuelingClub" => "Duelling Club".into(),
        a => display_name(a),
    }
}

/// The title a club's regulars earn.
pub fn title(activity: &str) -> String {
    format!("{} Member", name(activity))
}

/// Quest counter keys: meetings attended, and the last meeting counted (its Unix minute).
pub fn count_key(activity: &str) -> String {
    format!("club:{activity}")
}
fn last_key(activity: &str) -> String {
    format!("club:{activity}:last")
}

/// A club that pays (not in [`SKIP`]).
pub fn pays(c: &ClubDef) -> bool {
    !SKIP.get().split(',').any(|s| s.trim().eq_ignore_ascii_case(&c.activity))
}

/// Meeting now (weekday 0 Sunday, HHMM)?
pub fn meeting(c: &ClubDef, weekday: u8, hhmm: u16) -> bool {
    c.days & (1 << (weekday % 7)) != 0 && hhmm >= c.start && hhmm < c.end
}

/// The bell's line for a club starting now, if any.
pub fn announcement(data: &SchoolData, weekday: u8, hhmm: u16) -> Option<String> {
    let c = data.clubs.iter().find(|c| c.start == hhmm && c.days & (1 << (weekday % 7)) != 0 && (pays(c) || c.activity == "DuelingClub"))?;
    let room = data.places.get(c.place).map(|p| room_name(&p.id)).unwrap_or_default();
    Some(match c.activity.as_str() {
        "DuelingClub" => format!("Duelling Club tonight at the {room}"),
        a => format!("The {} meets at the {room} until {}", name(a), hhmm_label(c.end)),
    })
}

/// Who attended one meeting: body → (account, name, game minutes there).
pub type Present = HashMap<Entity, (i64, String, f32)>;

/// The students to reward when a meeting ends: there long enough, if enough different accounts were.
pub fn attended(present: &Present, attend_min: f32, min_accounts: u32) -> Vec<Entity> {
    let there: Vec<(Entity, i64)> = present.iter().filter(|(_, p)| p.2 + 1e-3 >= attend_min).map(|(e, p)| (*e, p.0)).collect();
    if (there.iter().map(|p| p.1).collect::<HashSet<_>>().len() as u32) < min_accounts {
        return vec![];
    }
    let mut v: Vec<Entity> = there.into_iter().map(|p| p.0).collect();
    v.sort();
    v
}

/// One student's credit for a meeting: (count after it, title earned now). `None`: already counted
/// (`last` is the last meeting counted, `meeting` this one's Unix minute).
pub fn credit(count: u64, last: u64, meeting: u64, title_meetings: u32) -> Option<(u64, bool)> {
    if last >= meeting {
        return None;
    }
    let n = count + 1;
    Some((n, title_meetings > 0 && n == title_meetings as u64))
}

/// Greenhouse pots' soil rows the Grubs turn (a table's pots, never the Room's plot).
pub fn grubs_rows<'a>(jobs: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut v: Vec<String> = jobs.filter(|k| k.starts_with("soil:pot:")).cloned().collect();
    v.sort();
    v
}

/// Meetings in progress: (club index, its Unix minute) → who is there.
#[derive(Resource, Default)]
pub struct Clubs {
    pub meetings: HashMap<(usize, u64), Present>,
    /// Game minutes on the clock at the last tick (days × 1440 + minutes).
    last_min: Option<f64>,
    /// The meeting each club is holding now: its id, the Unix minute the server first saw it running (rc97 r1: an id
    /// recomputed every tick from the game clock drifted by a minute and split a meeting in two).
    open: HashMap<usize, u64>,
    /// The last id each club's meetings had (ids only grow, so a counted meeting is never counted again).
    last_id: HashMap<usize, u64>,
    pub paid: u64,
}

/// A new meeting's id: the Unix minute now, after every earlier meeting of the club.
pub fn next_id(unix: i64, last: Option<u64>) -> u64 {
    ((unix.max(0) / 60) as u64).max(last.map_or(0, |l| l + 1))
}

/// Every second: note who is at a meeting; when it ends, pay them.
#[allow(clippy::type_complexity)]
pub fn tick(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    clock: Res<crate::clock::GameClock>,
    data: Res<SchoolData>,
    store: Option<Res<Store>>,
    mut clubs: ResMut<Clubs>,
    mut ledger: ResMut<HouseLedger>,
    mut students: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, Option<&mut Quester>, Option<&mut Crafting>, Option<&mut Persisted>, Option<&Inventory>)>,
    mut tx_event: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    if t < *next || !enabled() || data.clubs.is_empty() {
        return;
    }
    *next = t + 1.0;
    let (weekday, hhmm, unix) = (clock.day, clock.hhmm(), now());
    let at = clock.days as f64 * 1440.0 + clock.minutes as f64;
    // Game minutes since the last tick; an operator's clock jump counts as nothing.
    let step = clubs.last_min.map_or(0.0, |l| at - l);
    clubs.last_min = Some(at);
    let step = if (0.0..=5.0).contains(&step) { step as f32 } else { 0.0 };
    let mut live: HashSet<(usize, u64)> = HashSet::new();
    for (ci, c) in data.clubs.iter().enumerate() {
        if !pays(c) || !meeting(c, weekday, hhmm) {
            continue;
        }
        let Some(place) = data.places.get(c.place) else { continue };
        let last = clubs.last_id.get(&ci).copied();
        let id = *clubs.open.entry(ci).or_insert_with(|| next_id(unix, last));
        clubs.last_id.insert(ci, id);
        let key = (ci, id);
        live.insert(key);
        let m = clubs.meetings.entry(key).or_default();
        for (e, name, _, st, pos, ..) in &students {
            if st.loaded && place.contains(feet(pos), MARGIN_M.get()) {
                let account = st.ids.map_or(-((e.to_bits() & 0x7fff_ffff) as i64) - 1, |i| i.0);
                m.entry(e).or_insert((account, name.0.clone(), 0.0)).2 += step;
            }
        }
    }
    clubs.open.retain(|ci, id| live.contains(&(*ci, *id)));
    let ended: Vec<(usize, u64)> = clubs.meetings.keys().filter(|k| !live.contains(k)).copied().collect();
    for key in ended {
        let Some(present) = clubs.meetings.remove(&key) else { continue };
        let c = &data.clubs[key.0];
        let lucky = attended(&present, ATTEND_MIN.get() as f32, MIN_ACCOUNTS.get());
        let club = name(&c.activity);
        let room = data.places.get(c.place).map(|p| room_name(&p.id)).unwrap_or_default();
        info!("clubs: the {club} met at the {room} ({} there, {} attended)", present.len(), lucky.len());
        let names: Vec<String> = lucky.iter().filter_map(|e| present.get(e).map(|p| p.1.clone())).collect();
        for e in &lucky {
            let Ok((_, pname, sp, mut st, _, qs, cr, p, inv)) = students.get_mut(*e) else { continue };
            let cid = st.ids.map_or(0, |i| i.1);
            let mut ops = vec![];
            if POINTS.get() > 0 {
                ops.push(ledger.award(&mut st, POINTS.get(), "club", &c.activity, format!("club:{}:{}:{cid}", c.activity, key.1)));
            }
            // The tally and the title (the quest store's counters; a counted meeting is never counted twice).
            let mut earned = None;
            if let Some(mut qs) = qs.filter(|q| q.loaded) {
                let (ck, lk) = (count_key(&c.activity), last_key(&c.activity));
                if let Some((n, title_now)) = credit(qs.book.counter(&ck), qs.book.counter(&lk), key.1, TITLE_MEETINGS.get()) {
                    qs.book.counters.insert(ck.clone(), n);
                    qs.book.counters.insert(lk.clone(), key.1);
                    if let Some(store) = store.as_deref().filter(|_| cid > 0) {
                        let qops = vec![QuestOp::Counter { key: ck, value: n as i64 }, QuestOp::Counter { key: lk, value: key.1 as i64 }];
                        store.save("club tally", move |r| r.commit_quests(cid, &qops, now()));
                    }
                    if title_now {
                        let t = title(&c.activity);
                        if !st.titles.contains(&t) {
                            st.titles.push(t.clone());
                        }
                        ops.push(super::SchoolOp::Title { id: t.clone() });
                        earned = Some(t);
                    }
                }
            }
            super::commit(store.as_deref(), &st, None, ops);
            // The Grubs turn the soil of your greenhouse pots.
            let mut turned = 0;
            if GRUBS_SOIL.get()
                && c.activity == GRUBS.get()
                && let (Some(mut cr), Some(mut p), Some(inv)) = (cr, p, inv)
            {
                let rows = grubs_rows(cr.jobs.keys());
                if !rows.is_empty() {
                    for k in &rows {
                        cr.jobs.remove(k);
                    }
                    turned = rows.len();
                    if let Some(store) = store.as_deref() {
                        crate::persist::commit_craft(store, &mut p, inv, "club", rows.into_iter().map(CraftOp::DeleteJob).collect(), |_| {});
                    }
                }
            }
            clubs.paid += 1;
            let others: Vec<&str> = names.iter().filter(|n| **n != pname.0).map(String::as_str).collect();
            let with = if others.is_empty() { String::new() } else { format!(" with {}", others.join(", ")) };
            let mut text = format!("The {club} met at the {room}{with}: +{} for your house", POINTS.get());
            if turned > 0 {
                text.push_str(&format!(". The Grubs turned the soil of your {turned} greenhouse pot{}", if turned == 1 { "" } else { "s" }));
            }
            if let Some(t) = &earned {
                text.push_str(&format!(". Title: {t}"));
            }
            info!("clubs: {} attended the {club}{with}: +{} house points{}{}", pname.0, POINTS.get(), if turned > 0 { format!(", {turned} pot(s) turned") } else { String::new() }, earned.map(|t| format!(", title \"{t}\"")).unwrap_or_default());
            event(&mut tx_event, sp.link, SchoolEventKind::Info, text, POINTS.get());
        }
    }
}

/// "What next?": the next club meeting today (or one running), with its place.
pub fn suggestion(data: Option<&SchoolData>, clock: Option<(u8, u16)>) -> Option<Suggestion> {
    let (data, (weekday, hhmm)) = (data?, clock?);
    if !enabled() || POINTS.get() <= 0 {
        return None;
    }
    let c = data
        .clubs
        .iter()
        .filter(|c| pays(c) && c.days & (1 << (weekday % 7)) != 0 && c.end > hhmm)
        .filter(|c| hhmm_min(c.start) as i32 - hhmm_min(hhmm) as i32 <= GUIDE_MIN.get() as i32)
        .min_by_key(|c| c.start)?;
    let p = data.places.get(c.place)?;
    let mins = hhmm_min(c.start) as i32 - hhmm_min(hhmm) as i32;
    let when = if mins <= 0 { format!("Meeting now, until {}", hhmm_label(c.end)) } else { format!("At {} (in {mins} game min)", hhmm_label(c.start)) };
    let mut why = format!("{when}: {} house points for being there", POINTS.get());
    if GRUBS_SOIL.get() && c.activity == GRUBS.get() {
        why.push_str("; they turn the soil of your greenhouse pots");
    }
    Some(Suggestion { text: format!("The {} meets at the {}", name(&c.activity), room_name(&p.id)), why, at: Some(p.feet), quest: None })
}

/// Console `/clubs`: HL's clubs and the meetings in progress.
pub fn print(data: &SchoolData, clubs: &Clubs) {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    println!("clubs ({}; {} paid since start):", if enabled() { "on" } else { "off" }, clubs.paid);
    for (i, c) in data.clubs.iter().enumerate() {
        let days: Vec<&str> = (0..7).filter(|d| c.days & (1 << d) != 0).map(|d| DAYS[d]).collect();
        let (room, at) = data.places.get(c.place).map_or(("?", Vec3::ZERO), |p| (p.id.as_str(), p.vol.map_or(p.feet, |v| Vec3::new(v.center.x, p.feet.y, v.center.z))));
        let now: usize = clubs.meetings.iter().filter(|(k, _)| k.0 == i).map(|(_, m)| m.len()).sum();
        println!("  {:<22} {} {}-{} at {room} ({:.1}, {:.1}, {:.1}){}{}", c.activity, days.join(","), hhmm_label(c.start), hhmm_label(c.end), at.x, at.y, at.z, if pays(c) { "" } else { " (pays nothing here)" }, if now > 0 { format!(" — {now} there now") } else { String::new() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn club(id: &str, days: u8, start: u16, end: u16) -> ClubDef {
        ClubDef { activity: id.into(), start, end, days, place: 0 }
    }

    fn greenhouses(clubs: Vec<ClubDef>) -> SchoolData {
        SchoolData { places: vec![crate::school::data::Place { id: "HOG_Greenhouses".into(), feet: Vec3::ZERO, vol: None }], clubs, ..Default::default() }
    }

    #[test]
    fn meetings_follow_hls_day_and_hours() {
        let grubs = club("GrubsClub", 1 << 1, 1900, 1930);
        assert!(meeting(&grubs, 1, 1900) && meeting(&grubs, 1, 1929));
        assert!(!meeting(&grubs, 1, 1930), "over at its end");
        assert!(!meeting(&grubs, 2, 1910), "Mondays only");
        assert!(pays(&grubs));
        assert!(!pays(&club("DuelingClub", 1 << 2, 1900, 1930)), "the Tuesday bracket owns the Duelling Club");
        assert!(!pays(&club("Detention", 0x3e, 1830, 1930)));
        assert_eq!(name("ArtAppreciationClub"), "Art Appreciation Club");
        assert_eq!(title("RatRaceClub"), "Rat Race Club Member");
    }

    #[test]
    fn attendance_needs_the_minutes_and_the_accounts() {
        let (a, b, c) = (Entity::from_bits(10), Entity::from_bits(11), Entity::from_bits(12));
        let mut p: Present = HashMap::from([(a, (1, "Ada".into(), 12.0)), (b, (2, "Ben".into(), 4.0))]);
        assert_eq!(attended(&p, 10.0, 1), vec![a], "Ben only looked in");
        assert!(attended(&p, 10.0, 2).is_empty(), "a club of one account, when two are asked for");
        p.insert(c, (3, "Cy".into(), 30.0));
        assert_eq!(attended(&p, 10.0, 2), vec![a, c]);
    }

    #[test]
    fn a_meeting_counts_once_and_the_fourth_earns_the_title() {
        assert_eq!(credit(0, 0, 100, 4), Some((1, false)));
        assert_eq!(credit(3, 90, 100, 4), Some((4, true)));
        assert_eq!(credit(4, 100, 100, 4), None, "the same meeting again (a restart, a second tick)");
        assert_eq!(credit(4, 100, 160, 4), Some((5, false)), "the title once");
        assert_eq!(credit(3, 0, 100, 0), Some((4, false)), "titles off");
        assert_eq!(next_id(6_000, None), 100);
        assert_eq!(next_id(6_030, Some(100)), 101, "two meetings in one minute (a clock jump) are still two");
        assert_eq!(next_id(9_000, Some(101)), 150);
    }

    #[test]
    fn the_grubs_turn_only_greenhouse_soil() {
        let jobs = ["soil:pot:4:0", "pot:4:0", "soil:plot:2", "soil:pot:4:2", "node:x"].map(String::from);
        assert_eq!(grubs_rows(jobs.iter()), vec!["soil:pot:4:0".to_owned(), "soil:pot:4:2".to_owned()]);
    }

    #[test]
    fn bells_and_guide_name_the_club_and_its_room() {
        let d = greenhouses(vec![club("GrubsClub", 1 << 1, 1900, 1930), club("DuelingClub", 1 << 2, 1900, 1930)]);
        assert_eq!(announcement(&d, 1, 1900).as_deref(), Some("The Grubs Club meets at the Greenhouses until 19:30"));
        assert_eq!(announcement(&d, 2, 1900).as_deref(), Some("Duelling Club tonight at the Greenhouses"));
        assert_eq!(announcement(&d, 3, 1900), None);
        let s = suggestion(Some(&d), Some((1, 1800))).expect("an hour before");
        assert!(s.text.contains("Grubs Club") && s.why.contains("in 60 game min"), "{s:?}");
        assert!(suggestion(Some(&d), Some((1, 1500))).is_none(), "too early to mention");
        assert!(suggestion(Some(&d), Some((1, 1915))).unwrap().why.starts_with("Meeting now"));
        assert!(suggestion(Some(&d), Some((2, 1800))).is_none(), "the Duelling Club is the bracket's");
    }

    /// HL's own club rows from the install (read-only): days, hours and places.
    #[test]
    fn hl_clubs_load_from_the_game_data() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            println!("no HL data on this machine; skipped");
            return;
        };
        let d = SchoolData::load(&db, [354430.0, -443246.0, -83000.0]).expect("school data");
        let at = |id: &str| d.clubs.iter().find(|c| c.activity == id).map(|c| (c.days, c.start, d.places[c.place].id.clone()));
        assert_eq!(at("GrubsClub"), Some((1 << 1, 1900, "HOG_Greenhouses".into())));
        assert_eq!(at("ArtAppreciationClub"), Some((1 << 4, 1900, "HOG_Class_ArtAppreciation".into())), "Thursday in HL, not Friday");
        assert_eq!(at("RatRaceClub"), Some((1 << 6, 2000, "HM_WaterMill".into())));
        assert!(at("TrollClub").is_some() && at("DareClub").is_some() && at("MusicClub").is_some());
        assert!(d.clubs.iter().all(|c| !c.activity.starts_with("M_")), "HL's mission rows aren't clubs");
        let paying: Vec<&str> = d.clubs.iter().filter(|c| pays(c)).map(|c| c.activity.as_str()).collect();
        println!("HL clubs: {:?}; paying {paying:?}", d.clubs.iter().map(|c| &c.activity).collect::<Vec<_>>());
        assert_eq!(paying.len(), 6, "{paying:?}");
        assert_eq!(announcement(&d, 4, 1900).as_deref(), Some("The Art Appreciation Club meets at the Art Appreciation Classroom until 19:30"));
        assert_eq!(announcement(&d, 5, 1900), None, "nothing on Friday");
    }

    /// Initialise-in-World: the system's queries don't overlap (and run with a meeting on).
    #[test]
    fn clubs_system_initialises() {
        let d = greenhouses(vec![club("GrubsClub", 1 << 1, 1900, 1930)]);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Clubs>()
            .init_resource::<HouseLedger>()
            .insert_resource(d)
            .insert_resource(crate::clock::GameClock { day: 1, minutes: 19.0 * 60.0 + 5.0, scale: 0.5, days: 0 })
            .add_systems(Update, tick);
        app.update();
    }
}
