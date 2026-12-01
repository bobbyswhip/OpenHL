//! Fun pass 2 (fun-review §5.1 "scarcity that punishes newcomers"): the professors' store cupboards.
//!
//! Years 1-2 are set two assignments they can't do honestly: Professor Sharp's Year 2 field test
//! wants a Thunderbrew (taught in Year 7, Stench of the Dead from T4-T5 crypts or 200 g at
//! J. Pippin's) and an Invisibility Potion (taught in Year 6), and Professor Garlick's wants a combat
//! plant (wild Mandrake is Contested and cornered; the seeds are sold in Hogsmeade, shut to them on
//! weekdays). As at Hogwarts, the professor keeps a little classwork stock: a Year 1-2 student with
//! that assignment open who comes to the classroom is handed what the field test needs, once per
//! **account** ([`CUPBOARD`]; `account_claims`), so it is a safe, low-yield source and never a faucet.
//! Students are told where to collect it when the assignment opens.
//!
//! Escape: `OPENHL_PROFESSOR_CUPBOARD=0`.

use std::collections::HashSet;

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, QuestState, Txt},
};

use super::Quester;
use crate::{ServerPlayer, school::Student};

pub mod tuning {
    shared::tunables! {
        prefix = "quests";
        /// Fun pass 2: what a professor hands a Year 1-2 student for an assignment's field test, as
        /// `assignment:HL item:units:HL location` entries (the classroom it is collected in). Once per
        /// account. Empty: nothing.
        #[prop()]
        pub static CUPBOARD: String = "asg_ZZN_01:AutoDamagePotion:1:HOG_Class_Potions,asg_ZZN_01:InvisibilityPotion:1:HOG_Class_Potions,asg_ZZF_01:ChompingCabbage_Byproduct:1:HOG_Greenhouses".to_owned();
        /// The highest Year the store cupboards serve.
        #[prop(min = 1.0, max = 7.0)]
        pub static CUPBOARD_MAX_YEAR: u8 = 2;
        /// How close to the classroom's HL location a student must come (m).
        #[prop(unit = "m", min = 1.0, max = 100.0)]
        pub static CUPBOARD_M: f32 = 15.0;
    }
}
pub use tuning::*;

/// `OPENHL_PROFESSOR_CUPBOARD=0`: no store cupboards.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_PROFESSOR_CUPBOARD"))
}

/// One cupboard line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub assignment: String,
    pub item: String,
    pub qty: u32,
    pub place: String,
}

impl Line {
    /// The account claim (store migration 16 `account_claims`, through the chest claim path).
    pub fn claim(&self) -> String {
        format!("cupboard:{}:{}", self.assignment, self.item)
    }
}

/// [`CUPBOARD`]'s entries.
pub fn parse(s: &str) -> Vec<Line> {
    s.split(',')
        .filter_map(|e| {
            let mut p = e.trim().split(':');
            let (a, i, q, l) = (p.next()?, p.next()?, p.next()?.parse::<u32>().ok()?, p.next()?);
            (!a.is_empty() && !i.is_empty() && q > 0 && !l.is_empty()).then(|| Line { assignment: a.into(), item: i.into(), qty: q, place: l.into() })
        })
        .collect()
}

/// The lines a student may still collect: Year ≤ [`CUPBOARD_MAX_YEAR`], the assignment active in
/// their book, not yet claimed by the account (`claimed`).
pub fn open_lines<'a>(lines: &'a [Line], year: u8, active: &HashSet<&str>, claimed: impl Fn(&str) -> bool) -> Vec<&'a Line> {
    if year == 0 || year > CUPBOARD_MAX_YEAR.get() {
        return vec![];
    }
    lines.iter().filter(|l| active.contains(l.assignment.as_str()) && !claimed(&l.claim())).collect()
}

/// The professor's line when the student collects.
pub fn handed_text(l: &Line) -> String {
    let label = super::model::item_label(&l.item);
    if l.place.contains("Greenhouse") {
        format!("Professor Garlick lets you take {} {label} from the Greenhouse beds for your field test.", l.qty)
    } else {
        format!("Professor Sharp hands you {} {label} from the store cupboard: \"For the field test, mind. Not for selling.\"", l.qty)
    }
}

fn where_text(l: &Line) -> &'static str {
    if l.place.contains("Greenhouse") { "the Greenhouses" } else { "the Potions classroom" }
}

/// Every 2 s: students with an open cupboard line are told where to collect it (once a session),
/// and those standing in the classroom are handed it.
#[allow(clippy::type_complexity)]
fn hand_out(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut told: Local<HashSet<(Entity, String)>>,
    school: Option<Res<crate::school::SchoolData>>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &Position, Option<&PlayerWorld>, &Quester, &Student, &mut crate::economy::AccountChests)>,
    mut chests: MessageWriter<crate::persist::ChestClaimed>,
    mut notices: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    if t < *next || !enabled() {
        return;
    }
    *next = t + 2.0;
    let lines = parse(&CUPBOARD.get());
    let Some(school) = school.as_deref() else { return };
    if lines.is_empty() {
        return;
    }
    let place = |id: &str| school.ix.get(id).and_then(|&i| school.places.get(i)).map(|p| p.feet);
    for (e, name, sp, pos, world, q, st, mut ac) in &mut players {
        if !q.loaded || !st.loaded || !ac.loaded {
            continue;
        }
        let active: HashSet<&str> = q.book.entries.values().filter(|en| en.state == QuestState::Active).map(|en| en.def.as_str()).collect();
        let open: Vec<Line> = open_lines(&lines, st.year, &active, |c| ac.ids.contains(c)).into_iter().cloned().collect();
        let feet = crate::wardrobe::overland_feet(Some(pos), world);
        let mut say = |text: String| {
            if let Ok(mut tx) = notices.get_mut(sp.link) {
                tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Assignment"), text: Txt::en(text), have: 0, need: 0, quest: None });
            }
        };
        for l in open {
            let here = feet.zip(place(&l.place)).is_some_and(|(f, at)| f.distance(at) <= CUPBOARD_M.get());
            if !here {
                if told.insert((e, l.claim())) {
                    // RC62 fixes: gate evidence of where the student must stand.
                    let at = place(&l.place);
                    let away = feet.zip(at).map_or_else(|| "not in the Overland world".to_owned(), |(f, a)| format!("{:.1} m away", f.distance(a)));
                    info!("quests: {} told to collect {} x {} at {} {:?} ({away}; within {} m)", name.0, l.qty, l.item, l.place, at, CUPBOARD_M.get());
                    say(format!("{} has set {} {} aside for your field test: collect it in {}.", if l.place.contains("Greenhouse") { "Professor Garlick" } else { "Professor Sharp" }, l.qty, super::model::item_label(&l.item), where_text(&l)));
                }
                continue;
            }
            if !ac.coin_once(&l.claim()) {
                continue;
            }
            info!("quests: {} collects {} x {} from the store cupboard ({})", name.0, l.qty, l.item, l.assignment);
            chests.write(crate::persist::ChestClaimed { player: e, id: l.claim(), items: vec![format!("{} x{}", l.item, l.qty)], tier: 0 });
            say(handed_text(&l));
        }
    }
}

pub struct CupboardPlugin;

impl Plugin for CupboardPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, hand_out.after(super::process));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cupboard_serves_years_one_and_two_once_per_account() {
        let lines = parse(&CUPBOARD.get());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], Line { assignment: "asg_ZZN_01".into(), item: "AutoDamagePotion".into(), qty: 1, place: "HOG_Class_Potions".into() });
        let active: HashSet<&str> = HashSet::from(["asg_ZZN_01"]);
        let none = |_: &str| false;
        assert_eq!(open_lines(&lines, 2, &active, none).len(), 2, "Sharp's two flasks");
        assert!(open_lines(&lines, 3, &active, none).is_empty(), "a Year 3 buys their own");
        assert!(open_lines(&lines, 2, &HashSet::new(), none).is_empty(), "only with the assignment open");
        let claimed = |c: &str| c == "cupboard:asg_ZZN_01:AutoDamagePotion";
        assert_eq!(open_lines(&lines, 2, &active, claimed).iter().map(|l| l.item.as_str()).collect::<Vec<_>>(), vec!["InvisibilityPotion"], "once per account");
        // The account gate the system uses: a re-rolled character's account has the claim.
        let mut ac = crate::economy::AccountChests::loaded(["cupboard:asg_ZZF_01:ChompingCabbage_Byproduct".to_owned()]);
        assert!(!ac.coin_once(&lines[2].claim()), "a re-roll gets nothing again");
        assert!(ac.coin_once(&lines[0].claim()) && !ac.coin_once(&lines[0].claim()));
        assert!(handed_text(&lines[2]).contains("Garlick") && handed_text(&lines[0]).contains("Sharp"));
        assert!(parse("bad,asg:x:0:HOG,asg:y:2").is_empty());
    }

    #[derive(Resource, Default)]
    struct Claimed(Vec<crate::persist::ChestClaimed>);

    fn collect(mut r: MessageReader<crate::persist::ChestClaimed>, mut out: ResMut<Claimed>) {
        out.0.extend(r.read().cloned());
    }

    /// RC62 gate (cupboard FAIL): the live run stood at (3.0, -26.5, -192.5), which is HL's
    /// `HOG_PotionsHallway` outside the classroom, 26.7 m from `HOG_Class_Potions` (29.7, -26.5, -192.5
    /// with the world origin (354430, -443246, -83000) cm). The harness divided the x offset by 1000.
    /// Through the real system in a World: the hallway spot gets the notice (once) and nothing else;
    /// the classroom gets both potions in one claim each, once per account.
    #[test]
    fn hand_out_in_the_classroom_not_the_hallway() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::persist::ChestClaimed>().init_resource::<Claimed>();
        let mut school = crate::school::SchoolData::default();
        let ue = |x: f32, y: f32, z: f32| Vec3::new(x - 354430.0, z + 83000.0, y + 443246.0) * 0.01;
        school.ix.insert("HOG_Class_Potions".into(), 0);
        school.places.push(crate::school::data::Place { id: "HOG_Class_Potions".into(), feet: ue(357404.28, -462495.94, -85650.0), vol: None });
        app.insert_resource(school).add_systems(Update, (hand_out, collect).chain());
        let mut q = Quester::new(None);
        q.book.entries.insert("asg_ZZN_01".into(), super::super::model::Entry { def: "asg_ZZN_01".into(), period: String::new(), state: QuestState::Active, counts: vec![0; 4], completed_at: None });
        let mut st = Student::new(shared::appearance::House::Gryffindor, false, None);
        st.year = 2;
        let float = Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let hallway = Vec3::new(3.0, -26.5, -192.5);
        let e = app
            .world_mut()
            .spawn((
                PlayerName("E1".into()),
                crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None },
                Position(hallway + float),
                PlayerWorld::Overland,
                q,
                st,
                crate::economy::AccountChests::loaded(Vec::<String>::new()),
            ))
            .id();
        app.update();
        std::thread::sleep(std::time::Duration::from_millis(2_100));
        app.update();
        assert!(app.world().resource::<Claimed>().0.is_empty(), "26.7 m away in the hallway: not in the classroom");
        app.world_mut().get_mut::<Position>(e).unwrap().0 = Vec3::new(29.7, -26.5, -192.5) + float;
        std::thread::sleep(std::time::Duration::from_millis(2_100));
        app.update();
        let got: Vec<(String, Vec<String>)> = app.world().resource::<Claimed>().0.iter().map(|c| (c.id.clone(), c.items.clone())).collect();
        assert_eq!(
            got,
            vec![
                ("cupboard:asg_ZZN_01:AutoDamagePotion".to_owned(), vec!["AutoDamagePotion x1".to_owned()]),
                ("cupboard:asg_ZZN_01:InvisibilityPotion".to_owned(), vec!["InvisibilityPotion x1".to_owned()]),
            ],
            "in the classroom: both flasks"
        );
        std::thread::sleep(std::time::Duration::from_millis(2_100));
        app.update();
        assert_eq!(app.world().resource::<Claimed>().0.len(), 2, "once per account");
    }

    /// Initialise-in-World: the system's queries don't overlap.
    #[test]
    fn cupboard_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::persist::ChestClaimed>().add_systems(Update, hand_out);
        app.update();
    }
}
