//! Fun pass 2 (fun-review §1 "the first dead time", §5.4): early to class.
//!
//! A student who arrives up to 45 game minutes before the bell had nothing to do but wait. Now the
//! classroom is where classmates meet: students of the class's Year standing in its room (HL's
//! location volume) in the last [`EARLY_WINDOW_MIN`] game minutes before the bell are "revising
//! together". When the bell rings, if at least [`EARLY_MIN_ACCOUNTS`] different accounts were there
//! and are now in the lesson, the professor notices: each gets [`EARLY_POINTS`] house points (inside
//! the weekly cap, once per class and character). "What next?" says so while you wait
//! (`quests::guide`). No gold, no Knowledge: a reason to come early and meet the people you sit
//! with, not a farm (two accounts, in the lesson, once a class).
//!
//! Escape: `OPENHL_EARLY_TO_CLASS=0`.

use std::collections::{HashMap, HashSet};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    net::PlayerName,
    school::{SchoolEvent, SchoolEventKind, hhmm_min},
};

use super::{SchoolData, Student, event, feet, house::HouseLedger};
use crate::{ServerPlayer, store::Store};

pub mod tuning {
    shared::tunables! {
        prefix = "lessons";
        /// Fun pass 2: students in their classroom this many game minutes before the bell are early
        /// (0: off).
        #[prop(unit = "game min", min = 0.0, max = 120.0)]
        pub static EARLY_WINDOW_MIN: u32 = 20;
        /// House points each early student gets when classmates of other accounts were early too.
        #[prop(min = 0.0, max = 10.0)]
        pub static EARLY_POINTS: i32 = 1;
        /// Different accounts that must have been early together.
        #[prop(min = 2.0, max = 24.0)]
        pub static EARLY_MIN_ACCOUNTS: u32 = 2;
    }
}
pub use tuning::*;

/// `OPENHL_EARLY_TO_CLASS=0`: no early-to-class points (and the guide doesn't mention them).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_EARLY_TO_CLASS"))
}

/// Game minutes from `now` (HHMM) to `start` (HHMM) today; negative once it has begun.
pub fn mins_to(start: u16, now: u16) -> i32 {
    hhmm_min(start) as i32 - hhmm_min(now) as i32
}

/// Who was early for one class today: body → (account, name).
#[derive(Resource, Default)]
pub struct EarlyBirds {
    /// (class index, game day) → early students.
    pub early: HashMap<(usize, u32), HashMap<Entity, (i64, String)>>,
    /// Classes already settled.
    pub settled: HashSet<(usize, u32)>,
}

/// The students to reward when the bell has rung: those early and now in the lesson, if enough
/// different accounts are among them.
pub fn rewarded(early: &HashMap<Entity, (i64, String)>, in_lesson: impl Fn(Entity) -> bool, min_accounts: u32) -> Vec<Entity> {
    let present: Vec<(Entity, i64)> = early.iter().filter(|(e, _)| in_lesson(**e)).map(|(e, (a, _))| (*e, *a)).collect();
    let accounts: HashSet<i64> = present.iter().map(|p| p.1).collect();
    if (accounts.len() as u32) < min_accounts {
        return vec![];
    }
    let mut v: Vec<Entity> = present.into_iter().map(|p| p.0).collect();
    v.sort();
    v
}

/// Every second: note early students; when a bell rings, reward the classmates who were early together.
#[allow(clippy::type_complexity)]
pub fn early_birds(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    clock: Res<crate::clock::GameClock>,
    data: Res<SchoolData>,
    store: Option<Res<Store>>,
    mut birds: ResMut<EarlyBirds>,
    mut ledger: ResMut<HouseLedger>,
    mut students: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position)>,
    mut tx_event: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    if t < *next || !enabled() || EARLY_WINDOW_MIN.get() == 0 {
        return;
    }
    *next = t + 1.0;
    let (day, weekday, hhmm) = (clock.days, clock.day, clock.hhmm());
    birds.early.retain(|k, _| k.1 + 1 >= day);
    birds.settled.retain(|k| k.1 + 1 >= day);
    for (ci, c) in data.classes.iter().enumerate() {
        if c.days & (1 << weekday) == 0 || birds.settled.contains(&(ci, day)) {
            continue;
        }
        let Some(place) = data.places.get(c.place) else { continue };
        let m = mins_to(c.start, hhmm);
        if m > 0 && m <= EARLY_WINDOW_MIN.get() as i32 {
            for (e, name, _, st, pos) in &students {
                if st.loaded && st.year == c.year && place.contains(feet(pos), 1.0) {
                    let account = st.ids.map_or(-((e.to_bits() & 0x7fff_ffff) as i64) - 1, |i| i.0);
                    birds.early.entry((ci, day)).or_default().insert(e, (account, name.0.clone()));
                }
            }
        } else if m <= 0 && m > -10 {
            // The bell has rung (allow the enrolment a few game minutes).
            let Some(early) = birds.early.get(&(ci, day)).cloned() else { continue };
            let lucky = rewarded(&early, |e| students.get(e).is_ok_and(|s| s.3.in_lesson.is_some()), EARLY_MIN_ACCOUNTS.get());
            if lucky.is_empty() && m > -5 {
                continue;
            }
            birds.settled.insert((ci, day));
            let names: Vec<String> = lucky.iter().filter_map(|e| early.get(e).map(|x| x.1.clone())).collect();
            let professor = data.professor(c.subject);
            for e in &lucky {
                let Ok((_, name, sp, mut st, _)) = students.get_mut(*e) else { continue };
                let idem = format!("early:{}:{}:{}", c.activity, day, st.ids.map_or(0, |i| i.1));
                let op = ledger.award(&mut st, EARLY_POINTS.get(), "early_to_class", &c.activity, idem);
                super::commit(store.as_deref(), &st, None, vec![op]);
                let others: Vec<&str> = names.iter().filter(|n| **n != name.0).map(String::as_str).collect();
                info!("school: {} was early for {} with {}: +{} house point(s)", name.0, c.subject.key(), others.join(", "), EARLY_POINTS.get());
                event(&mut tx_event, sp.link, SchoolEventKind::Info, format!("{professor} noticed you revising with {} before the bell: +{} for your house", others.join(", "), EARLY_POINTS.get()), 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_classmates_of_two_accounts_are_noticed() {
        let (a, b, c) = (Entity::from_bits(10), Entity::from_bits(11), Entity::from_bits(12));
        let mut early = HashMap::from([(a, (1, "Ada".to_owned())), (b, (1, "Ada's alt".to_owned()))]);
        assert!(rewarded(&early, |_| true, 2).is_empty(), "one account alone isn't a study group");
        early.insert(c, (2, "Ben".to_owned()));
        assert_eq!(rewarded(&early, |_| true, 2), vec![a, b, c]);
        assert_eq!(rewarded(&early, |e| e != c, 2), Vec::<Entity>::new(), "Ben skipped the lesson: Ada is alone again");
        assert_eq!(mins_to(1200, 1145), 15);
        assert_eq!(mins_to(1200, 1201), -1);
    }

    /// Initialise-in-World: the system's queries don't overlap.
    #[test]
    fn early_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<EarlyBirds>()
            .init_resource::<HouseLedger>()
            .init_resource::<SchoolData>()
            .insert_resource(crate::clock::GameClock { day: 1, minutes: 11.0 * 60.0 + 50.0, scale: 0.5, days: 0 })
            .add_systems(Update, early_birds);
        app.update();
    }
}
