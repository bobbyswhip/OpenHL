//! Hogsmeade permission, enforced (docs/design/progression.md §1A.5): a student in the village
//! (HL's `hm_*` regions) without permission right now — suspended by the curfew ladder, a
//! detention pending, Years 1-2 on a weekday, or curfew hours — is told so once on arrival, and
//! the village's shopkeepers won't serve them (`inventory::handle_vendor_open` / `handle_buy` /
//! `handle_sell` consult [`HogsmeadeBarred`]). Nobody is teleported or punished for being there:
//! the curfew watchers handle the night, this only closes the shops.
//!
//! rc76 (owner ruling, 2026-11-14: Hogsmeade is soft): nobody is barred any more. The rule stays the
//! school's (Years 1-2 visit at weekends, `school.hogsmeade_weekday_years`), so a student without
//! permission is told once, and school staff in the village (the caretaker on his daytime errands
//! there, the Headmaster) can spot them with the curfew's own sight rules and send them back through
//! the curfew catch ladder (`curfew::tick`; Disillusionment hides you, breaking line of sight escapes).
//! Shops, the vault, the Exchange, commissions and stalls serve everyone; `school.hogsmeade_hard_bar`
//! true closes the village's shops to them again (rc75). `OPENHL_HOGSMEADE_WATCH=0`: nobody watches.

use std::collections::HashMap;

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{net::PlayerName, school::*};

use super::{SchoolSettings, Student, event};
use crate::{ServerPlayer, ServerSettings};

/// rc76: the Hogsmeade rule's properties (docs/properties/school.md).
pub mod tuning {
    shared::tunables! {
        prefix = "school";
        /// Students of this Year and below may visit Hogsmeade only at weekends (HL's lore: Year 3+); 0 =
        /// any day. Without permission nobody is barred: staff in the village may send them back.
        #[prop(min = 0.0, max = 7.0)]
        pub static HOGSMEADE_WEEKDAY_YEARS: u8 = 2;
        /// rc75's hard bar: the village's shopkeepers refuse students without permission.
        #[prop()]
        pub static HOGSMEADE_HARD_BAR: bool = false;
        /// The caretaker's daytime errand stops in Hogsmeade (HL `Locations` ids), one each half hour of
        /// game time; empty = he stays at the castle.
        #[prop()]
        pub static HOGSMEADE_ERRANDS: String = "HM_EntranceBridge,HM_BulletinBoard,HM_EastMeadows".to_owned();
        /// How far a staff member in the village can be from a student and still watch them (m); a
        /// staff member further away (the caretaker back at the castle) sees nothing of the village.
        #[prop(unit = "m", min = 0.0)]
        pub static HOGSMEADE_WATCH_M: f32 = 40.0;
    }
}
pub use tuning::*;

/// The Headmaster: HL schedules him in Hogsmeade, so he counts as staff there.
pub const HEADMASTER: &str = "PhineasBlack";

/// rc76: staff in Hogsmeade spot students without permission (`OPENHL_HOGSMEADE_WATCH=0`: nobody does).
pub fn watch_on() -> bool {
    shared::social::env_on("OPENHL_HOGSMEADE_WATCH")
}

/// A staff eye close enough to a village student to count ([`HOGSMEADE_WATCH_M`]).
pub fn in_village_eye(eye: Vec3, chest: Vec3) -> bool {
    eye.distance(chest) <= HOGSMEADE_WATCH_M.get()
}

/// Students in Hogsmeade without permission right now, and why; and (economy integrity, `crate::conduct`)
/// the players marked Dark, whom shopkeepers won't serve.
#[derive(Resource, Default)]
pub struct HogsmeadeBarred(pub HashMap<Entity, &'static str>, pub std::collections::HashSet<Entity>);

impl HogsmeadeBarred {
    /// The shopkeeper's refusal for `e`, if barred or Dark.
    pub fn refusal(&self, e: Entity) -> Option<String> {
        self.permission_refusal(e).or_else(|| self.1.contains(&e).then(|| "\"Not to you. The Ministry has been asking about you.\"".to_owned()))
    }

    /// The school's refusal only (the Gringotts goblins don't care what the Ministry thinks of you).
    pub fn permission_refusal(&self, e: Entity) -> Option<String> {
        self.0.get(&e).map(|why| format!("Shouldn't you be at school? (no Hogsmeade permission: {why})"))
    }
}

/// In the village (HL's `hm_*` world regions)?
pub fn in_hogsmeade(settings: &ServerSettings, cell: Option<usize>) -> bool {
    match (settings.world.as_ref(), cell) {
        (Some(w), Some(c)) => w.regions.get(c).is_some_and(|r| r.key.starts_with("hm_")),
        _ => false,
    }
}

impl Student {
    /// Permission to be in Hogsmeade right now (`Err`: why not).
    pub fn hogsmeade_permission(&self, unix: i64, weekday: u8, hhmm: u16, curfew: (u16, u16)) -> Result<(), &'static str> {
        if self.graduated_at.is_some() {
            return Ok(());
        }
        if self.hogsmeade_suspended_until > unix {
            return Err("suspended after a curfew catch");
        }
        if !self.detentions.is_empty() {
            return Err("a detention is pending");
        }
        if in_window(curfew.0, curfew.1, hhmm) {
            return Err("it's after curfew");
        }
        if self.year <= HOGSMEADE_WEEKDAY_YEARS.get() && (1..=5).contains(&weekday) {
            return Err("Years 1 and 2 only visit at weekends");
        }
        Ok(())
    }
}

pub fn tick(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    clock: Res<crate::clock::GameClock>,
    server: Res<ServerSettings>,
    settings: Res<SchoolSettings>,
    mut barred: ResMut<HogsmeadeBarred>,
    mut told: Local<std::collections::HashSet<Entity>>,
    mut q: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student)>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 1.0;
    let unix = crate::store::now();
    let mut now_barred: HashMap<Entity, &'static str> = HashMap::new();
    for (e, name, sp, mut st) in &mut q {
        if !st.loaded {
            continue;
        }
        let perm = if st.gated { st.hogsmeade_permission(unix, clock.day, clock.hhmm(), settings.curfew) } else { Ok(()) };
        if st.hogsmeade_open != perm.is_ok() {
            st.hogsmeade_open = perm.is_ok();
            st.dirty = true;
        }
        let Err(why) = perm else {
            told.remove(&e);
            continue;
        };
        if !in_hogsmeade(&server, sp.cell) {
            told.remove(&e);
            continue;
        }
        let hard = HOGSMEADE_HARD_BAR.get();
        if hard {
            now_barred.insert(e, why);
        }
        if told.insert(e) {
            if hard {
                info!("school: {} is in Hogsmeade without permission ({why}); the shops won't serve them", name.0);
                event(&mut links, sp.link, SchoolEventKind::Info, format!("You shouldn't be in Hogsmeade ({why}): the shops won't serve you"), 0);
            } else {
                info!("school: {} is in Hogsmeade without permission ({why})", name.0);
                event(&mut links, sp.link, SchoolEventKind::Info, format!("You shouldn't be in Hogsmeade ({why}): if school staff spot you, you'll be sent back"), 0);
            }
        }
    }
    told.retain(|e| q.contains(*e));
    barred.0 = now_barred;
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::appearance::House;

    #[test]
    fn permission_rules() {
        let mut st = Student::new(House::Hufflepuff, true, None);
        let unix = 1_800_000_000;
        let curfew = (CURFEW_START.get(), CURFEW_END.get());
        assert_eq!(st.hogsmeade_permission(unix, 3, 1400, curfew), Err("Years 1 and 2 only visit at weekends"));
        assert_eq!(st.hogsmeade_permission(unix, 6, 1400, curfew), Ok(()));
        assert_eq!(st.hogsmeade_permission(unix, 6, 2300, curfew), Err("it's after curfew"));
        st.year = 3;
        assert_eq!(st.hogsmeade_permission(unix, 3, 1400, curfew), Ok(()));
        st.hogsmeade_suspended_until = unix + 10;
        assert!(st.hogsmeade_permission(unix, 6, 1400, curfew).is_err());
    }
}
