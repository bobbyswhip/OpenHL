//! rc100 (progression.md §1A.1, "Breakfast … Sit at your house table to eat: **Well Fed**, +5 % XP and KP until the
//! next meal"; "Dinner: same as breakfast"): **Well Fed at HL's meals**.
//!
//! - HL's meals (`SchoolData::meals`: `Breakfast_Early_*` 07:20-09:55, `Dinner_Early_*` 17:00-19:35 at
//!   `HOG_GreatHall`, every day). The bells already announce both and HL's students already walk to them.
//! - A student in the Great Hall at their own house's table (HL's `HOG_GreatHall_<House>` spots: the nearest
//!   table across the hall is yours) for [`REQUIRED_MIN`] game minutes of a meal is **Well Fed** until the next
//!   meal starts ([`DURATION_MIN`] 0), once per meal. Eating at that next meal feeds them again: one buff, never
//!   stacked, refreshed by each meal.
//! - Well Fed adds [`PCT`] % to combat XP ([`super::xp`]) and lesson Knowledge ([`super::lessons`]), nothing else.
//! - The expiry is a Unix second, kept in the quest counters ([`KEY`]) so a relog or restart keeps it.
//! - Notices on gain and expiry; "What next?" names the next meal to anyone not fed. No replicated state.
//! - No gold, no items.
//! - A round bought at the Three Broomsticks (`crate::sinks`, `/round`) gives everyone at the bar the same buff
//!   ([`treat`], [`refresh`]): the end a meal eaten now would give, never longer, never stacked.
//!
//! Off: `wellfed.on = false`.

use std::collections::HashMap;

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    appearance::House,
    net::PlayerName,
    quests::Suggestion,
    school::{SchoolEvent, SchoolEventKind, hhmm_label, hhmm_min},
};

use super::{SchoolData, Student, data::MealDef, data::house_name, event, feet};
use crate::{
    ServerPlayer,
    quests::Quester,
    store::{Store, now, quests::QuestOp},
};

pub mod tuning {
    shared::tunables! {
        prefix = "wellfed";
        /// Well Fed at the Great Hall's meals (progression.md §1A.1).
        #[prop()]
        pub static ON: bool = true;
        /// Extra combat XP and lesson Knowledge while Well Fed, percent.
        #[prop(unit = "%", min = 0.0, max = 50.0)]
        pub static PCT: f32 = 5.0;
        /// Game minutes of a meal at your house table that feed you.
        #[prop(unit = "game min", min = 1.0, max = 150.0)]
        pub static REQUIRED_MIN: u32 = 10;
        /// How long Well Fed lasts, game minutes (0: until the next meal starts).
        #[prop(unit = "game min", min = 0.0, max = 2880.0)]
        pub static DURATION_MIN: u32 = 0;
        /// Only your own house's table feeds you (false: anywhere in the Great Hall).
        #[prop()]
        pub static HOUSE_TABLE: bool = true;
        /// "What next?" names a meal that starts within this many game minutes.
        #[prop(unit = "game min", min = 0.0, max = 1440.0)]
        pub static GUIDE_MIN: u32 = 120;
        /// Slack around the Great Hall's volume.
        #[prop(unit = "m", min = 0.0, max = 20.0)]
        pub static MARGIN_M: f32 = 1.0;
    }
}
pub use tuning::*;

/// Quest counter: the Unix second Well Fed ends (0: not fed).
pub const KEY: &str = "wellfed:until";

/// Meal now (weekday 0 Sunday, HHMM)?
pub fn serving(m: &MealDef, weekday: u8, hhmm: u16) -> bool {
    m.days & (1 << (weekday % 7)) != 0 && hhmm >= m.start && hhmm < m.end
}

/// The meal being served now.
pub fn current(meals: &[MealDef], weekday: u8, hhmm: u16) -> Option<usize> {
    meals.iter().position(|m| serving(m, weekday, hhmm))
}

/// One meal event: the server's game day and the meal.
pub fn meal_key(days: u32, meal: usize) -> u64 {
    days as u64 * 16 + meal as u64
}

/// The next meal to start after now (never the one being served): (meal, game minutes until it starts).
pub fn next_start(meals: &[MealDef], weekday: u8, hhmm: u16) -> Option<(usize, u32)> {
    let now = hhmm_min(hhmm);
    (0..8u32)
        .flat_map(|d| meals.iter().enumerate().filter(move |(_, m)| m.days & (1 << ((weekday as u32 + d) % 7)) != 0).map(move |(i, m)| (i, d * 1440 + hhmm_min(m.start))))
        .filter(|(_, at)| *at > now)
        .min_by_key(|(_, at)| *at)
        .map(|(i, at)| (i, at - now))
}

/// The Unix second Well Fed ends for a student fed now: `game_min` ahead at `scale` game minutes per real second.
pub fn until(unix: i64, game_min: u32, scale: f32) -> i64 {
    let secs = if scale > 0.0 { (game_min as f32 / scale).ceil() as i64 } else { 86_400 };
    unix + secs.max(1)
}

/// Well Fed right now?
pub fn fed(st: &Student, unix: i64) -> bool {
    ON.get() && st.well_fed_until > unix
}

/// XP or Knowledge after Well Fed (one buff: the same `PCT` however often you ate).
pub fn boost(st: &Student, unix: i64, amount: f32) -> f32 {
    if fed(st, unix) && amount > 0.0 { amount * (1.0 + PCT.get().max(0.0) / 100.0) } else { amount }
}

/// "breakfast" / "dinner".
fn lower(m: &MealDef) -> String {
    m.name.to_lowercase()
}

/// HL's table spots of the four houses (`HOG_GreatHall_<House>`).
fn table(data: &SchoolData, h: House) -> Option<Vec3> {
    data.ix.get(&format!("HOG_GreatHall_{}", house_name(h))).and_then(|&i| data.places.get(i)).map(|p| p.feet)
}

/// At this house's table in the Great Hall: inside the hall, and HL's spot of this house's table is the
/// nearest across the hall (the four tables run its length).
pub fn at_table(data: &SchoolData, h: House, p: Vec3, house_table: bool, margin: f32) -> bool {
    let Some(hall) = data.great_hall.and_then(|i| data.places.get(i)) else { return false };
    if !hall.contains(p, margin) {
        return false;
    }
    let (Some(v), true) = (hall.vol, house_table) else { return true };
    let (s, c) = v.rot.sin_cos();
    let across = |q: Vec3| -(q.x - v.center.x) * s + (q.z - v.center.z) * c;
    let me = across(p);
    let tables: Vec<(House, f32)> = House::ALL.iter().filter_map(|&x| table(data, x).map(|t| (x, (across(t) - me).abs()))).collect();
    if tables.len() < 4 {
        return true;
    }
    tables.iter().min_by(|a, b| a.1.total_cmp(&b.1)).is_some_and(|t| t.0 == h)
}

/// Meals in progress: who has been at their table, game minutes, by meal event.
#[derive(Resource, Default)]
pub struct Meals {
    pub present: HashMap<Entity, (u64, f32)>,
    /// Game minutes on the clock at the last tick (days × 1440 + minutes).
    last_min: Option<f64>,
    pub fed: u64,
    told: bool,
}

/// A round at the Three Broomsticks (`crate::sinks`): the Well Fed a meal eaten now would give, never more: (the Unix
/// second it ends, the meal being served, "dinner").
pub fn treat(data: &SchoolData, weekday: u8, hhmm: u16, days: u32, scale: f32, unix: i64) -> (i64, Option<u64>, String) {
    let (ahead, till) = match DURATION_MIN.get() {
        0 => next_start(&data.meals, weekday, hhmm).map_or((1440, "tomorrow".to_owned()), |(n, mins)| (mins, lower(&data.meals[n]))),
        d => (d, format!("{d} game min")),
    };
    (until(unix, ahead, scale), current(&data.meals, weekday, hhmm).map(|i| meal_key(days, i)), till)
}

/// Feeds `st` until `until` unless already fed as long (one buff: refreshed, never stacked). `true`: it changed.
pub fn refresh(st: &mut Student, until: i64, meal: Option<u64>) -> bool {
    if until <= st.well_fed_until {
        return false;
    }
    st.well_fed_until = until;
    st.well_fed_meal = meal;
    true
}

pub(crate) fn save(store: Option<&Store>, cid: i64, until: i64) {
    if let Some(store) = store.filter(|_| cid > 0) {
        let ops = vec![QuestOp::Counter { key: KEY.into(), value: until }];
        store.save("well fed", move |r| r.commit_quests(cid, &ops, now()));
    }
}

/// Every second: restore, expire and feed.
#[allow(clippy::type_complexity)]
pub fn tick(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    clock: Res<crate::clock::GameClock>,
    data: Res<SchoolData>,
    store: Option<Res<Store>>,
    mut meals: ResMut<Meals>,
    mut students: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, Option<&mut Quester>)>,
    mut tx_event: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    if t < *next || !ON.get() || data.meals.is_empty() {
        return;
    }
    *next = t + 1.0;
    if !meals.told {
        meals.told = true;
        let rows: Vec<String> = data.meals.iter().map(|m| format!("{} {}-{}", m.name, hhmm_label(m.start), hhmm_label(m.end))).collect();
        let tables: Vec<String> = House::ALL.iter().filter_map(|&h| table(&data, h).map(|p| format!("{} ({:.1}, {:.1}, {:.1})", house_name(h), p.x, p.y, p.z))).collect();
        info!("wellfed: HL's meals {}; tables {}", rows.join(", "), tables.join(", "));
    }
    let (weekday, hhmm, unix) = (clock.day, clock.hhmm(), now());
    let at = clock.days as f64 * 1440.0 + clock.minutes as f64;
    let step = meals.last_min.map_or(0.0, |l| at - l);
    meals.last_min = Some(at);
    // An operator's clock jump counts as nothing.
    let step = if (0.0..=5.0).contains(&step) { step as f32 } else { 0.0 };
    let serving_now = current(&data.meals, weekday, hhmm);
    let key = serving_now.map(|i| meal_key(clock.days, i));
    meals.present.retain(|_, p| Some(p.0) == key);
    for (e, name, sp, mut st, pos, qs) in &mut students {
        if !st.loaded {
            continue;
        }
        let cid = st.ids.map_or(0, |i| i.1);
        let mut qs = qs.filter(|q| q.loaded);
        // A relog or restart: the expiry comes back from the quest counters.
        if st.well_fed_until == 0
            && let Some(q) = qs.as_deref()
            && q.book.counter(KEY) as i64 > unix
        {
            st.well_fed_until = q.book.counter(KEY) as i64;
            // Fed for the meal being served (its sitting fed them before the relog), never twice for it.
            st.well_fed_meal = key;
            info!("wellfed: {} is still Well Fed ({} s left)", name.0, st.well_fed_until - unix);
        }
        // Worn off: its time is up, or (until-the-next-meal) another meal is being served.
        let next_meal = DURATION_MIN.get() == 0 && key.is_some() && st.well_fed_meal.is_some_and(|m| Some(m) != key);
        if st.well_fed_until > 0 && (st.well_fed_until <= unix || next_meal) {
            st.well_fed_until = 0;
            st.well_fed_meal = None;
            if let Some(q) = qs.as_deref_mut() {
                q.book.counters.insert(KEY.into(), 0);
            }
            save(store.as_deref(), cid, 0);
            let mut text = "Well Fed has worn off".to_owned();
            if let Some(m) = serving_now.map(|i| &data.meals[i]) {
                text.push_str(&format!(": {} is served in the Great Hall", lower(m)));
            }
            info!("wellfed: {} is no longer Well Fed", name.0);
            event(&mut tx_event, sp.link, SchoolEventKind::Info, text, 0);
        }
        // At their table during a meal: fed once its minutes are up (once per meal).
        let (Some(i), Some(k)) = (serving_now, key) else { continue };
        if st.well_fed_meal == Some(k) || !at_table(&data, st.house, feet(pos), HOUSE_TABLE.get(), MARGIN_M.get()) {
            continue;
        }
        let p = meals.present.entry(e).or_insert((k, 0.0));
        p.1 += step;
        if p.1 + 1e-3 < REQUIRED_MIN.get() as f32 {
            continue;
        }
        let (ahead, till) = match DURATION_MIN.get() {
            0 => next_start(&data.meals, weekday, hhmm).map_or((1440, "tomorrow".to_owned()), |(n, mins)| (mins, lower(&data.meals[n]))),
            d => (d, format!("{} game min", d)),
        };
        st.well_fed_until = until(unix, ahead, clock.scale);
        st.well_fed_meal = Some(k);
        if let Some(q) = qs.as_deref_mut() {
            q.book.counters.insert(KEY.into(), st.well_fed_until as u64);
        }
        save(store.as_deref(), cid, st.well_fed_until);
        meals.fed += 1;
        let pct = PCT.get();
        info!("wellfed: {} ate {} at the {} table: Well Fed +{pct}% XP and Knowledge until {till} ({} s)", name.0, lower(&data.meals[i]), house_name(st.house), st.well_fed_until - unix);
        event(&mut tx_event, sp.link, SchoolEventKind::Info, format!("Well Fed: +{pct}% XP and Knowledge until {till}"), 0);
    }
}

/// "What next?": the meal being served, or the next one soon, for a student who isn't fed.
pub fn suggestion(data: Option<&SchoolData>, clock: Option<(u8, u16)>, house: House, fed: bool) -> Option<Suggestion> {
    let (data, (weekday, hhmm)) = (data?, clock?);
    if fed || !ON.get() || PCT.get() <= 0.0 {
        return None;
    }
    let (m, when) = match current(&data.meals, weekday, hhmm) {
        Some(i) => (&data.meals[i], format!("Served until {}", hhmm_label(data.meals[i].end))),
        None => {
            let (i, mins) = next_start(&data.meals, weekday, hhmm).filter(|n| n.1 <= GUIDE_MIN.get())?;
            (&data.meals[i], format!("At {} (in {mins} game min)", hhmm_label(data.meals[i].start)))
        }
    };
    let at = table(data, house).or_else(|| data.great_hall.and_then(|i| data.places.get(i)).map(|p| p.feet));
    Some(Suggestion {
        text: format!("Eat {} at the {} table in the Great Hall", lower(m), house_name(house)),
        why: format!("{when}: Well Fed, +{}% XP and Knowledge until the next meal", PCT.get()),
        at,
        quest: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::school::data::{Place, Vol};

    fn meal(name: &str, start: u16, end: u16) -> MealDef {
        MealDef { name: name.into(), start, end, days: 0x7f }
    }

    fn meals() -> Vec<MealDef> {
        vec![meal("Breakfast", 720, 955), meal("Dinner", 1700, 1935)]
    }

    /// The hall along x (30 m long, 16 m wide); the four tables 5 m apart across it (HL's order).
    fn hall() -> SchoolData {
        let mut d = SchoolData { meals: meals(), ..Default::default() };
        let vol = Vol { center: Vec3::new(0.0, 5.0, 0.0), half: Vec2::new(30.0, 16.0), half_y: 8.0, rot: 0.0 };
        let mut add = |id: &str, feet: Vec3, vol: Option<Vol>| {
            d.ix.insert(id.into(), d.places.len());
            d.places.push(Place { id: id.into(), feet, vol });
        };
        add("HOG_GreatHall", Vec3::ZERO, Some(vol));
        for (h, z) in [("Hufflepuff", -7.5), ("Gryffindor", -2.5), ("Ravenclaw", 2.5), ("Slytherin", 7.5)] {
            add(&format!("HOG_GreatHall_{h}"), Vec3::new(6.0, 0.0, z), None);
        }
        d.great_hall = Some(0);
        d
    }

    #[test]
    fn meals_are_hls_windows() {
        let m = meals();
        assert_eq!(current(&m, 1, 719), None);
        assert_eq!(current(&m, 1, 720), Some(0));
        assert_eq!(current(&m, 1, 954), Some(0));
        assert_eq!(current(&m, 1, 955), None, "over at its end");
        assert_eq!(current(&m, 6, 1800), Some(1), "weekends too");
        assert_eq!(next_start(&m, 1, 800), Some((1, 17 * 60 - 8 * 60)), "breakfast → dinner");
        assert_eq!(next_start(&m, 1, 1710), Some((0, 24 * 60 - (17 * 60 + 10) + 7 * 60 + 20)), "dinner → tomorrow's breakfast");
        assert_eq!(next_start(&m, 1, 720), Some((1, 17 * 60 - (7 * 60 + 20))), "never the meal being served");
        assert_ne!(meal_key(3, 0), meal_key(3, 1));
        assert_ne!(meal_key(3, 0), meal_key(4, 0));
    }

    #[test]
    fn only_your_own_table_in_the_hall() {
        let d = hall();
        let gry = Vec3::new(-10.0, 0.0, -2.0);
        assert!(at_table(&d, House::Gryffindor, gry, true, 1.0));
        assert!(!at_table(&d, House::Slytherin, gry, true, 1.0), "the Gryffindor table");
        assert!(at_table(&d, House::Slytherin, gry, false, 1.0), "anywhere in the hall with the house rule off");
        assert!(at_table(&d, House::Slytherin, Vec3::new(20.0, 0.0, 8.0), true, 1.0));
        assert!(!at_table(&d, House::Gryffindor, Vec3::new(0.0, 0.0, 40.0), false, 1.0), "outside the hall");
    }

    #[test]
    fn one_buff_never_stacked_and_it_wears_off() {
        let mut st = Student::new(House::Ravenclaw, true, None);
        assert_eq!(boost(&st, 1000, 100.0), 100.0, "not fed");
        st.well_fed_until = until(1000, 540, 0.5);
        assert_eq!(st.well_fed_until, 1000 + 1080, "540 game min at 0.5 game min/s");
        assert!((boost(&st, 1000, 100.0) - 105.0).abs() < 1e-3);
        // A second meal refreshes the end; the bonus stays 5 %.
        st.well_fed_until = until(1500, 840, 0.5);
        assert!((boost(&st, 1500, 75.0) - 78.75).abs() < 1e-3, "no stacking");
        assert_eq!(boost(&st, st.well_fed_until, 100.0), 100.0, "worn off at its end");
        assert_eq!(boost(&st, 1500, -5.0), -5.0, "a loss isn't boosted");
    }

    #[test]
    fn guide_names_the_next_meal_when_hungry() {
        let d = hall();
        let s = suggestion(Some(&d), Some((1, 1600)), House::Gryffindor, false).expect("an hour before dinner");
        assert_eq!(s.text, "Eat dinner at the Gryffindor table in the Great Hall");
        assert!(s.why.starts_with("At 17:00 (in 60 game min)"), "{s:?}");
        assert_eq!(s.at, Some(Vec3::new(6.0, 0.0, -2.5)));
        assert!(suggestion(Some(&d), Some((1, 800)), House::Gryffindor, false).unwrap().why.starts_with("Served until 09:55"));
        assert!(suggestion(Some(&d), Some((1, 800)), House::Gryffindor, true).is_none(), "already fed");
        assert!(suggestion(Some(&d), Some((1, 1200)), House::Gryffindor, false).is_none(), "dinner is 5 h off");
    }

    /// HL's own meal rows from the install (read-only).
    #[test]
    fn hl_meals_load_from_the_game_data() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            println!("no HL data on this machine; skipped");
            return;
        };
        let d = SchoolData::load(&db, [354430.0, -443246.0, -83000.0]).expect("school data");
        assert_eq!(d.meals, vec![MealDef { name: "Breakfast".into(), start: 720, end: 955, days: 0x7f }, MealDef { name: "Dinner".into(), start: 1700, end: 1935, days: 0x7f }]);
        for h in House::ALL {
            let t = table(&d, h).expect("HL's table spot");
            assert!(at_table(&d, h, t, true, 1.0), "{h:?}'s own spot is at its table");
        }
    }

    /// The tick's whole path through a World (initialise-in-World too): a student at their table through a meal is
    /// fed once, the next meal wears it off and feeds them again (refreshed, never stacked).
    #[test]
    fn wellfed_system_feeds_refreshes_and_expires() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(1100)))
            .init_resource::<Meals>()
            .insert_resource(hall())
            .insert_resource(crate::clock::GameClock { day: 1, minutes: 7.0 * 60.0 + 25.0, scale: 0.5, days: 0 })
            .add_systems(Update, tick);
        let link = app.world_mut().spawn_empty().id();
        let mut st = Student::new(House::Gryffindor, true, None);
        st.loaded = true;
        let sp = ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let e = app.world_mut().spawn((PlayerName("Ada".into()), sp, st, Position(Vec3::new(-10.0, 0.0, -2.0)), Quester::new(None))).id();
        app.update();
        // One system tick per update (it runs once a real second; the manual clock steps 1.1 s).
        let run = |app: &mut App, minutes: f32| {
            app.world_mut().resource_mut::<crate::clock::GameClock>().minutes = minutes;
            app.update();
            app.world().get::<Student>(e).unwrap().well_fed_until
        };
        assert_eq!(run(&mut app, 7.0 * 60.0 + 26.0), 0, "a minute at the table isn't a meal");
        for m in 27..=35 {
            run(&mut app, 7.0 * 60.0 + m as f32);
        }
        let first = app.world().get::<Student>(e).unwrap().well_fed_until;
        assert!(first > now(), "fed after 10 game minutes");
        assert_eq!(app.world().resource::<Meals>().fed, 1);
        assert_eq!(app.world().get::<Quester>(e).unwrap().book.counter(KEY) as i64, first, "kept for a relog");
        run(&mut app, 7.0 * 60.0 + 37.0);
        assert_eq!(app.world().resource::<Meals>().fed, 1, "once per meal");
        // Dinner: another meal is served, so breakfast's buff wears off; ten minutes at the table feed again.
        app.world_mut().resource_mut::<crate::clock::GameClock>().minutes = 17.0 * 60.0 - 1.0;
        app.world_mut().resource_mut::<Meals>().last_min = None;
        app.update();
        assert_eq!(run(&mut app, 17.0 * 60.0), 0, "worn off when dinner is served");
        assert_eq!(app.world().get::<Quester>(e).unwrap().book.counter(KEY), 0);
        for m in 1..=10 {
            run(&mut app, 17.0 * 60.0 + m as f32);
        }
        assert!(app.world().get::<Student>(e).unwrap().well_fed_until > first, "refreshed to tomorrow's breakfast");
        assert_eq!(app.world().resource::<Meals>().fed, 2);
        // A relog: a fresh record comes back fed from the counter.
        let until = app.world().get::<Quester>(e).unwrap().book.counter(KEY) as i64;
        app.world_mut().get_mut::<Student>(e).unwrap().well_fed_until = 0;
        app.world_mut().get_mut::<Student>(e).unwrap().well_fed_meal = None;
        assert_eq!(run(&mut app, 17.0 * 60.0 + 20.0), until, "restored");
        assert_eq!(app.world().resource::<Meals>().fed, 2, "and not fed twice for dinner");
    }
}
