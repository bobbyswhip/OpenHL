//! Castle requests: named members of staff ask for goods among the daily tasks.
//!
//! - A request is a daily task ([`REQUESTS`]) whose one step is a [`Matcher::HandIn`]: bring so many of an HL item
//!   to an HL location in the castle (the Hospital Wing, the Potions classroom, the Greenhouses...).
//! - At most `quests.daily_requests` of a day's tasks are requests (`Book::offered`); the rest ask for nothing in
//!   the bag. Gated by Year like the other tasks.
//! - Handed in with `/deliver` inside the room (or within `quests.request_m` of HL's point for it), whether or not
//!   the member of staff is there, so nobody is stranded by a timetable. Partial hand-ins count.
//! - The goods are destroyed (audit kind [`KIND`]). The task pays a generic daily's Galleons under the same
//!   rules (once per account per day, `quests.repeat_gold_scale`): no new gold.
//! - By-product pass: the Beasts classroom's **standing order** ([`STANDING`]) is a weekly task every Year 3+ student
//!   has, outside the drawn pools: `quests.standing_units` of any kept beast's by-products, handed in the same way,
//!   paid in house points only (`quests.standing_hp`). Kept beasts grow by-products every cycle; this takes them
//!   every week.
//!
//! Off: `quests.daily_requests = 0`; the standing order `quests.standing_units = 0`.

use std::sync::Mutex;

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    inventory::InventorySync,
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestKind, QuestNotice, QuestState, Txt},
};

use super::{Effects, Quester, Quests, content::WorldFacts, model::*};
use crate::{ServerPlayer, inventory::Inventory, persist::Persisted, school::Student};

/// Audit kind of the goods handed in.
pub const KIND: &str = "request";

/// One request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: &'static str,
    pub giver: &'static str,
    /// HL location handed in at, and how players name it.
    pub place: &'static str,
    pub room: &'static str,
    /// HL item (named by `model::item_label`, as everywhere), units, and where it comes from, in a few words (the game
    /// DB's drops, plants and beasts; the economy design's sources).
    pub item: &'static str,
    pub qty: u32,
    pub from: &'static str,
    pub year: u8,
    /// Hand-written Galleons, as the generic dailies beside them (scaled by `quests.repeat_gold_scale`).
    pub gold: u32,
    pub title: &'static str,
    pub desc: &'static str,
}

const fn r(id: &'static str, giver: &'static str, place: &'static str, room: &'static str, item: &'static str, qty: u32, from: &'static str, year: u8, gold: u32, title: &'static str, desc: &'static str) -> Request {
    Request { id, giver, place, room, item, qty, from, year, gold, title, desc }
}

/// The requests (gathering, growing, brewing, beast-keeping, combat drops).
pub const REQUESTS: &[Request] = &[
    r("req_nurse_wiggenweld", "Nurse Blainey", "HOG_HospitalWing", "the Hospital Wing", "WoundCleaning", 2, "brewed at a potion station", 1, 20, "Beds Full Again", "A bad week for falls from brooms. Nurse Blainey is short of Wiggenweld."),
    r("req_nurse_dittany", "Nurse Blainey", "HOG_HospitalWing", "the Hospital Wing", "Dittany_Byproduct", 3, "grown or picked wild", 1, 20, "A Jar of Dittany", "Nothing closes a cut like fresh Dittany, and the Hospital Wing's jar is nearly empty."),
    r("req_sharp_fangs", "Professor Sharp", "HOG_Class_Potions", "the Potions classroom", "Spider_Fang", 3, "dropped by spiders", 1, 20, "Fangs for the Cupboard", "Professor Sharp wants spider fangs for his Maxima class. He would rather not fetch them himself."),
    r("req_sharp_leeches", "Professor Sharp", "HOG_Class_Potions", "the Potions classroom", "LeechJuice", 3, "gathered in the wild", 1, 20, "By the Bucket", "The Potions classroom gets through Leech Juice faster than anyone can squeeze it."),
    r("req_garlick_mallowsweet", "Professor Garlick", "HOG_Greenhouses", "the Greenhouses", "Mallowsweet_Byproduct", 3, "grown or picked wild", 1, 20, "A New Bed of Mallowsweet", "Professor Garlick is starting a fresh bed and needs cuttings. Grown or picked, she doesn't mind."),
    r("req_ronen_moonstone", "Professor Ronen", "HOG_Class_Charms", "the Charms classroom", "Moonstone", 5, "mined from Moonstone rocks", 1, 20, "Chalk for the Board", "Professor Ronen grinds Moonstone into the chalk he enchants for his demonstrations."),
    r("req_kitchens_shrivelfig", "The house-elves", "HOG_Kitchens", "the Kitchens", "Shrivelfig_Byproduct", 2, "grown in a medium pot", 2, 20, "Pudding for the Great Hall", "The house-elves have promised fig pudding at dinner and have run out of figs."),
    r("req_howin_puffskein", "Professor Howin", "HOG_Class_Beasts", "the Beasts classroom", "Puffskein_Byproduct", 2, "from a kept Puffskein", 3, 20, "Soft Nests", "Professor Howin lines her nesting boxes with Puffskein fluff."),
    r("req_howin_mooncalf", "Professor Howin", "HOG_Class_Beasts", "the Beasts classroom", "Mooncalf_Byproduct", 2, "from a kept Mooncalf", 3, 20, "Blankets for the Young", "The youngest beasts in the pens sleep under Mooncalf fur. Professor Howin needs more."),
    r("req_hecat_mucus", "Professor Hecat", "HOG_Class_DADA", "the Defence classroom", "TrollMucus", 2, "dropped by trolls", 3, 25, "Know Your Troll", "Professor Hecat teaches trolls next week and wants real specimens, not pictures."),
    // Item census (`economy::sim_census`): kept beasts grow these at launch and only the Loom's house project (one
    // term in four) took them.
    r("req_howin_diricawl", "Professor Howin", "HOG_Class_Beasts", "the Beasts classroom", "Diricawl_Byproduct", 2, "from a kept Diricawl", 3, 20, "Proof of a Vanishing Bird", "Half the class swears Diricawls don't exist. Professor Howin means to pass a few feathers round."),
    r("req_howin_hippogriff", "Professor Howin", "HOG_Class_Beasts", "the Beasts classroom", "Hippogriff_Byproduct", 1, "from a kept Hippogriff", 3, 20, "Mind Your Bow", "Professor Howin gives a feather to every student who learns to greet a Hippogriff properly. She has run out."),
    r("req_sharp_graphorn", "Professor Sharp", "HOG_Class_Potions", "the Potions classroom", "Graphorn_Byproduct", 1, "from a kept Graphorn", 3, 20, "Something Stronger", "Professor Sharp's sixth years are on to the harder brews, and the cupboard is out of Graphorn."),
    r("req_ronen_niffler", "Professor Ronen", "HOG_Class_Charms", "the Charms classroom", "Niffler_Byproduct", 2, "from a kept Niffler", 3, 20, "Finders, Keepers", "Professor Ronen wants Niffler fur for a lesson on charms that find lost things."),
    r("req_nurse_toad", "Nurse Blainey", "HOG_HospitalWing", "the Hospital Wing", "Toad_Byproduct", 1, "from a kept purple toad", 3, 20, "An Old Remedy", "Nurse Blainey still makes her grandmother's poultice for stings, and it starts with a toad."),
    // By-product pass: outside the Loom only the night smuggler took a keeper's shed hair. Unicorns are taught in the
    // fourth year, Thestrals in the fifth.
    r("req_howin_unicorn", "Professor Howin", "HOG_Class_Beasts", "the Beasts classroom", "Unicorn_Byproduct", 1, "shed by a kept Unicorn", 4, 20, "Shed, Not Taken", "Professor Howin teaches her fourth years to tell shed unicorn hair from a poacher's."),
    r("req_howin_thestral", "Professor Howin", "HOG_Class_Beasts", "the Beasts classroom", "Thestral_Byproduct", 1, "shed by a kept Thestral", 5, 20, "Seen by Few", "Professor Howin's fifth years study Thestrals. Not all of them can see one."),
];

/// By-product pass: the Beasts classroom's standing order, a weekly task for every Year 3+ student.
pub const STANDING: &str = "req_howin_pens";
/// Where the standing order is handed in, and how players name it.
pub const STANDING_PLACE: &str = "HOG_Class_Beasts";
pub const STANDING_ROOM: &str = "the Beasts classroom";
pub const STANDING_YEAR: u8 = 3;

/// The standing order's line.
pub fn standing_text(units: u32) -> String {
    format!("Bring {units} by-products, from kept beasts, to {STANDING_ROOM} (/deliver)")
}

/// The standing order as a weekly task: any mix of `quests.standing_items`, `quests.standing_units` a week, paid in
/// house points only. None: off (`quests.standing_units` 0) or no Beasts classroom in this world.
pub fn standing_def(f: &WorldFacts) -> Option<QuestDef> {
    let (units, items) = (super::STANDING_UNITS.get(), super::STANDING_ITEMS.get());
    if units == 0 || items.is_empty() || !f.places.contains_key(STANDING_PLACE) {
        return None;
    }
    let mut q = QuestDef::new(STANDING, QuestKind::Weekly, Txt::en("Lining the Pens"), Txt::en("Professor Howin lines the castle's pens with what kept beasts shed."));
    q.giver = Some("Professor Howin".into());
    q.min_year = STANDING_YEAR;
    q.auto = true;
    q.repeat = Repeat::Weekly;
    q.objectives = vec![ObjDef::new(Matcher::HandIn { items, place: STANDING_PLACE.into() }, units, standing_text(units)).at(f.places.get(STANDING_PLACE).copied())];
    q.rewards = vec![Reward::HousePoints(super::STANDING_HP.get() as i32)];
    Some(q)
}

/// The request named `id`.
pub fn row(id: &str) -> Option<&'static Request> {
    REQUESTS.iter().find(|r| r.id == id)
}

/// The request's one line: what (the item's one name), how many, where it comes from, where it goes.
pub fn objective_text(r: &Request) -> String {
    format!("Bring {} {}, {}, to {} (/deliver)", r.qty, super::model::item_label(r.item), r.from, r.room)
}

/// The requests' lines again (HL's item names arrived after the catalog was built).
pub fn relabel(cat: &mut Catalog) {
    for d in &mut cat.quests {
        if let (Some(r), Some(o)) = (row(&d.id), d.objectives.first_mut()) {
            o.text = Txt::en(objective_text(r));
        }
    }
}

/// The requests as daily tasks, for the places this world has.
pub fn defs(f: &WorldFacts) -> Vec<QuestDef> {
    REQUESTS
        .iter()
        .filter(|r| f.places.contains_key(r.place))
        .map(|r| {
            let mut q = QuestDef::new(r.id, QuestKind::Daily, Txt::en(r.title), Txt::en(r.desc));
            q.giver = Some(r.giver.into());
            q.min_year = r.year;
            q.auto = true;
            q.repeat = Repeat::Daily;
            q.objectives = vec![ObjDef::new(Matcher::HandIn { items: vec![r.item.into()], place: r.place.into() }, r.qty, objective_text(r)).at(f.places.get(r.place).copied())];
            q.rewards = vec![Reward::Gold(r.gold)];
            q
        })
        .collect()
}

/// An open request or standing order in `book`: instance, HL items, HL location, units still wanted, what it asks for
/// by name and the room it goes to.
struct Open<'a> {
    inst: &'a str,
    items: &'a [String],
    place: &'a str,
    left: u32,
    what: String,
    room: &'static str,
    standing: bool,
}

fn open<'a>(cat: &'a Catalog, book: &'a Book) -> impl Iterator<Item = Open<'a>> {
    book.entries.iter().filter(|(_, e)| e.state == QuestState::Active).filter_map(move |(inst, e)| {
        let def = cat.quest(&e.def)?;
        let standing = def.id == STANDING;
        let (what, room) = match row(&def.id) {
            Some(r) => (super::model::item_label(r.item), r.room),
            None if standing => ("by-products".to_owned(), STANDING_ROOM),
            None => return None,
        };
        def.objectives.iter().enumerate().find_map(|(i, o)| {
            let Matcher::HandIn { items, place } = &o.matcher else { return None };
            let left = o.need.saturating_sub(e.counts.get(i).copied().unwrap_or(0));
            (left > 0).then(|| Open { inst: inst.as_str(), items: items.as_slice(), place: place.as_str(), left, what: what.clone(), room, standing })
        })
    })
}

/// Is this `/deliver` (`inst`; empty: whatever fits here) one for the castle requests? A named instance that is an
/// open request, or a plain `/deliver` from a student with one open.
pub fn claims(cat: &Catalog, book: &Book, inst: &str) -> bool {
    open(cat, book).any(|o| inst.is_empty() || o.inst == inst)
}

/// What a `/deliver` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Hand `items` (HL item, units) in at `place`.
    Take { inst: String, items: Vec<(String, u32)>, place: String, left: u32, what: String },
    /// Nothing handed in; tell the student why.
    Refuse(String),
    /// Not a request here: the shops' `/deliver` takes it.
    Pass,
}

/// The pure rule behind [`hand_in`]: `carried` units of an item, `here` = the student stands at that HL location.
pub fn plan(cat: &Catalog, book: &Book, inst: &str, carried: impl Fn(&str) -> u32, here: impl Fn(&str) -> bool) -> Plan {
    let mut mine: Vec<Open> = open(cat, book).filter(|o| inst.is_empty() || o.inst == inst).collect();
    // A day's request before the standing order.
    mine.sort_by_key(|o| o.standing);
    let Some(first) = mine.first() else {
        return if inst.is_empty() { Plan::Pass } else { Plan::Refuse("That request isn't open.".into()) };
    };
    let at: Vec<&Open> = mine.iter().filter(|o| here(o.place)).collect();
    if let Some(o) = at.iter().find(|o| o.items.iter().any(|i| carried(i) > 0)) {
        let (mut left, mut items) = (o.left, Vec::<(String, u32)>::new());
        for i in o.items {
            let units = carried(i).min(left);
            if units > 0 && !items.iter().any(|(x, _)| x == i) {
                items.push((i.clone(), units));
                left -= units;
            }
        }
        let what = if let [(i, _)] = items.as_slice() { super::model::item_label(i) } else { o.what.clone() };
        return Plan::Take { inst: o.inst.to_owned(), items, place: o.place.to_owned(), left, what };
    }
    match at.first() {
        Some(o) => Plan::Refuse(format!("You carry no {} for this request.", o.what)),
        None if inst.is_empty() => Plan::Pass,
        None => Plan::Refuse(format!("Bring the {} to {}.", first.what, first.room)),
    }
}

/// At HL location `place`: inside its volume, or within `quests.request_m` of its point.
pub fn at_place(school: Option<&crate::school::SchoolData>, place: &str, feet: Option<Vec3>) -> bool {
    let (Some(s), Some(f)) = (school, feet) else { return false };
    s.ix.get(place).and_then(|&i| s.places.get(i)).is_some_and(|p| p.contains(f, 1.0) || p.feet.distance(f) <= super::REQUEST_M.get())
}

/// What a hand-in tells the student: `units` of `what` handed over, `left` still wanted.
pub fn handed_text(units: u32, left: u32, what: &str) -> String {
    if left == 0 { format!("You hand over the {what}.") } else { format!("You hand over {units} {what}; {left} more to go.") }
}

static QUEUE: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// A student's `/deliver` for a request (`inst`; empty: whatever fits where they stand).
pub fn queue(name: &str, inst: String) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_owned(), inst));
}

/// `/deliver`s for this world only (tests: [`queue`] is process-wide).
#[derive(Resource, Default)]
pub struct HandIns(pub Vec<(String, String)>);

/// `/deliver`s for requests: the goods leave the bag, the step counts, a finished request pays as any daily.
#[allow(clippy::type_complexity)]
pub fn hand_in(
    q: Res<Quests>,
    school: Option<Res<crate::school::SchoolData>>,
    mut fx: Effects,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &Position, Option<&PlayerWorld>, &mut Quester, Option<&mut Student>, &mut Inventory, Option<&mut Persisted>)>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    own: Option<ResMut<HandIns>>,
) {
    let mut reqs = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    reqs.extend(own.map(|mut o| std::mem::take(&mut o.0)).unwrap_or_default());
    let cat = &q.catalog;
    for (who, inst) in reqs {
        let Some((e, name, sp, pos, world, mut qs, mut student, mut inv, mut persisted)) = players.iter_mut().find(|p| p.1.0 == who) else { continue };
        let link = sp.link;
        let tell = |fx: &mut Effects, text: String| super::notice(fx, link, QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Request"), text: Txt::en(text), have: 0, need: 0, quest: None });
        if !qs.loaded {
            continue;
        }
        let feet = crate::wardrobe::overland_feet(Some(pos), world);
        let (inst, items, place, left, what) = match plan(cat, &qs.book, &inst, |i| inv.qty(i), |p| at_place(school.as_deref(), p, feet)) {
            Plan::Pass => {
                super::commissions::queue_delivery(&who, inst);
                continue;
            }
            Plan::Refuse(why) => {
                tell(&mut fx, why);
                continue;
            }
            Plan::Take { inst, items, place, left, what } => (inst, items, place, left, what),
        };
        if fx.store.as_deref().is_some_and(|s| s.ledgers_closed()) {
            tell(&mut fx, crate::store::LEDGERS_CLOSED.into());
            continue;
        }
        if persisted.as_deref().is_some_and(|p| !p.ready_for_craft()) {
            tell(&mut fx, "Your belongings are still being fetched.".into());
            continue;
        }
        // The goods leave the bag, audited as handed in (earlier changes first under their own kinds).
        let pre = persisted.as_deref_mut().and_then(|p| crate::persist::take_inventory_change_as(p, &inv, None));
        for (item, units) in &items {
            inv.take(item, *units);
        }
        let units: u32 = items.iter().map(|x| x.1).sum();
        if let Some(p) = persisted.as_deref_mut() {
            let change = crate::persist::take_inventory_change(p, &inv, KIND);
            let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
            if let Some((_, rows)) = &change {
                audit.extend(rows.iter().cloned().map(|mut r| {
                    r.detail = format!("request {inst}");
                    r
                }));
            }
            let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(&inv));
            if let Some(store) = fx.store.as_deref() {
                let (account, character, what) = (p.account_id, p.character_id, inst.clone());
                store.exec(move |r| {
                    if let Err(e) = r.save_inventory(account, character, &snap, &audit, crate::store::now()) {
                        error!("store: request {what} not stored ({e:#})");
                    }
                });
            }
        }
        if let Ok(mut tx) = inv_tx.get_mut(link) {
            tx.send::<ReliableChannel>(inv.sync());
        }
        info!("quests: {who} handed in {items:?} at {place} for {inst} ({left} left)");
        tell(&mut fx, handed_text(units, left, &what));
        let year = student.as_deref().filter(|s| s.loaded).map_or(1, |s| s.year);
        let ctx = Ctx { year, now: crate::store::now(), character: qs.ids.map_or(e.to_bits() as i64, |i| i.1), own_room: None, dungeon: None };
        let outcomes: Vec<Outcome> = items.into_iter().flat_map(|(item, qty)| qs.book.apply_to(cat, &ctx, &Ev::HandIn { item, qty, place: place.clone() }, Some(&inst))).collect();
        super::settle(&mut fx, cat, e, link, &name.0, student.as_deref_mut(), &outcomes, &[], false);
        for o in &outcomes {
            match o {
                Outcome::Started { inst } | Outcome::Available { inst } | Outcome::Progress { inst, .. } | Outcome::Completed { inst, .. } | Outcome::Expired { inst } => qs.changed.insert(inst.clone()),
                Outcome::Tier { challenge, .. } => qs.changed.insert(challenge.clone()),
                Outcome::Milestone { collection, .. } => qs.changed.insert(collection.clone()),
            };
        }
        qs.next_track = 0.0;
        qs.next_suggest = 0.0;
        super::save(fx.store.as_deref(), &mut qs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quests::content;

    fn facts() -> WorldFacts {
        let mut f = WorldFacts::default();
        for id in ["HOG_GreatHall", "HOG_HospitalWing", "HM_ThePlaza", "HOG_Class_Potions", "HOG_Greenhouses", "HOG_Class_Charms", "HOG_Kitchens", "HOG_Class_Beasts", "HOG_Class_DADA"] {
            f.places.insert(id.into(), Vec3::ZERO);
        }
        f
    }

    fn gold(q: &QuestDef) -> u32 {
        q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum()
    }

    /// 8-16 requests across the trades, each in a castle room HL has, gated so a Year 1 has several; only the
    /// places this world has.
    #[test]
    fn request_pool_and_year_gating() {
        assert!((8..=20).contains(&REQUESTS.len()));
        let (cat, _) = content::build_with(None, &facts(), 1.0, 1.0);
        let reqs: Vec<&QuestDef> = cat.daily_pool.iter().filter_map(|i| cat.quest(i)).filter(|q| q.is_request()).collect();
        assert_eq!(reqs.len(), REQUESTS.len(), "every request is in the daily pool");
        for q in &reqs {
            assert_eq!((q.kind, q.repeat, q.auto), (QuestKind::Daily, Repeat::Daily, true), "{}", q.id);
            assert!(q.giver.is_some() && q.objectives.len() == 1 && q.objectives[0].at.is_some(), "{}", q.id);
            assert!(q.rewards.iter().all(|r| matches!(r, Reward::Gold(_))), "{}: Galleons only", q.id);
        }
        let ids = |year: u8| reqs.iter().filter(|q| q.min_year <= year).map(|q| q.id.as_str()).collect::<Vec<_>>();
        assert!(ids(1).len() >= 4, "a Year 1 has several: {:?}", ids(1));
        assert!(ids(1).contains(&"req_nurse_wiggenweld") && !ids(1).contains(&"req_hecat_mucus") && !ids(2).contains(&"req_howin_puffskein"));
        assert_eq!(ids(7).len(), REQUESTS.len());
        // A world without the Kitchens drops that request (it couldn't be handed in).
        let mut f = facts();
        f.places.remove("HOG_Kitchens");
        let (cat, _) = content::build(None, &f);
        assert!(cat.quest("req_kitchens_shrivelfig").is_none() && !cat.daily_pool.iter().any(|i| i == "req_kitchens_shrivelfig"));
    }

    /// Loopcheck: a request pays less than its goods cost in a shop (intended: requests are for gathered goods), so
    /// its line says where the goods come from, and names the item as the board and the hints do (`item_label`).
    #[test]
    fn a_request_says_where_its_goods_come_from() {
        let (cat, _) = content::build(None, &facts());
        let line = |id: &str| cat.quest(id).unwrap().objectives[0].text.en.clone();
        assert_eq!(line("req_sharp_fangs"), "Bring 3 Spider Fang, dropped by spiders, to the Potions classroom (/deliver)");
        assert_eq!(line("req_hecat_mucus"), "Bring 2 Troll Mucus, dropped by trolls, to the Defence classroom (/deliver)");
        for r in REQUESTS {
            assert!(!r.from.is_empty() && r.from.split_whitespace().count() <= 5, "{}: a few words", r.id);
            assert!(line(r.id).contains(&crate::quests::model::item_label(r.item)), "{}: the one name", r.id);
        }
        // Relabelling (HL's names arrive later) rewrites only the request lines, the same way.
        let mut c2 = cat.clone();
        for d in &mut c2.quests {
            for o in &mut d.objectives {
                o.text = Txt::en("stale");
            }
        }
        relabel(&mut c2);
        assert_eq!(c2.quest("req_sharp_fangs").unwrap().objectives[0].text.en, line("req_sharp_fangs"));
        assert!(c2.quests.iter().filter(|d| row(&d.id).is_none()).flat_map(|d| &d.objectives).all(|o| o.text.en == "stale"));
    }

    /// At most `quests.daily_requests` of a day's tasks are requests, never fitting a Year above the student's; the
    /// count of dailies doesn't change.
    #[test]
    fn a_day_has_at_most_the_request_quota() {
        let (cat, _) = content::build(None, &facts());
        let quota = super::super::DAILY_REQUESTS.get() as usize;
        let mut seen = 0;
        for day in 0..120i64 {
            for year in [1u8, 3, 7] {
                let ctx = Ctx { year, now: 1_760_000_000 + day * 86_400, character: 7 + day, own_room: None, dungeon: None };
                let offered = Book::offered(&cat, &ctx, "Hufflepuff", 3, 0, 0);
                assert_eq!(offered.len(), 3, "the same number of dailies");
                let reqs: Vec<&QuestDef> = offered.iter().filter_map(|i| cat.quest(i)).filter(|q| q.is_request()).collect();
                assert!(reqs.len() <= quota, "{offered:?}");
                assert!(reqs.iter().all(|q| q.min_year <= year));
                seen += reqs.len();
            }
        }
        assert!(quota == 0 || seen > 0, "requests are offered");
    }

    /// Loopcheck (live run): a student who went up a Year mid-day held 4 dailies, 2 of them requests. The day's
    /// tasks already in the book fill the quota, so a promotion adds none.
    #[test]
    fn going_up_a_year_adds_no_dailies() {
        let (cat, _) = content::build(None, &facts());
        let mut changed = 0;
        for day in 0..60i64 {
            let at = |year| Ctx { year, now: 1_760_000_000 + day * 86_400, character: 7 + day, own_room: None, dungeon: None };
            let mut book = Book::default();
            let before = Book::offered(&cat, &at(1), "Hufflepuff", 3, 0, 0);
            book.refresh(&cat, &at(1), &before);
            let after = Book::offered(&cat, &at(3), "Hufflepuff", 3, 0, 0);
            changed += usize::from(before != after);
            book.refresh(&cat, &at(3), &after);
            let today: Vec<&QuestDef> = book.entries.values().filter_map(|e| cat.quest(&e.def)).filter(|q| cat.daily_pool.contains(&q.id)).collect();
            assert_eq!(today.len(), 3, "day {day}: still three dailies");
            assert!(today.iter().filter(|q| q.is_request()).count() <= super::super::DAILY_REQUESTS.get() as usize);
        }
        assert!(changed > 0, "the picks do change with the Year");
    }

    /// No new gold: a request pays what the generic dailies pay, its pool averages no more than theirs at any Year,
    /// and the best three tasks a day pay what they did before requests.
    #[test]
    fn requests_add_no_gold() {
        let (cat, _) = content::build_with(None, &facts(), 1.0, 1.0);
        for year in 1..=7u8 {
            let fits = |q: &&QuestDef| q.min_year <= year;
            let pool: Vec<&QuestDef> = cat.daily_pool.iter().filter_map(|i| cat.quest(i)).filter(fits).collect();
            let (reqs, plain): (Vec<&QuestDef>, Vec<&QuestDef>) = pool.into_iter().partition(|q| q.is_request());
            let avg = |v: &[&QuestDef]| v.iter().map(|q| gold(q)).sum::<u32>() as f32 / v.len().max(1) as f32;
            let (lo, hi) = (plain.iter().map(|q| gold(q)).filter(|g| *g > 0).min().unwrap(), plain.iter().map(|q| gold(q)).max().unwrap());
            for q in &reqs {
                assert!((lo..=hi).contains(&gold(q)), "{}: {} g outside {lo}-{hi}", q.id, gold(q));
            }
            assert!(avg(&reqs) <= avg(&plain), "Year {year}: requests {} g against {} g", avg(&reqs), avg(&plain));
            let top = |v: Vec<u32>| {
                let mut v = v;
                v.sort_unstable_by(|a, b| b.cmp(a));
                v.iter().take(3).sum::<u32>()
            };
            let before = top(plain.iter().map(|q| gold(q)).collect());
            assert_eq!(top(plain.iter().chain(&reqs).map(|q| gold(q)).collect()), before, "Year {year}: the best day pays the same");
        }
        // The repeat scale applies to them as to the generic dailies.
        let (half, _) = content::build_with(None, &facts(), 1.0, 0.5);
        assert_eq!(gold(half.quest("req_nurse_wiggenweld").unwrap()), content::scale_one_time(20, 0.5));
    }

    /// By-product pass: the standing order is a weekly task outside the pools, for Year 3 and up, paying house points
    /// only; every student who fits gets it each week, and last week's unfinished one expires.
    #[test]
    fn the_standing_order_is_a_weekly_task_for_house_points() {
        let (cat, _) = content::build(None, &facts());
        let q = cat.quest(STANDING).expect("the standing order");
        assert_eq!(cat.standing, vec![STANDING.to_owned()]);
        assert!(![&cat.daily_pool, &cat.weekly_pool, &cat.house_pool].iter().any(|p| p.contains(&q.id)), "never drawn");
        assert_eq!((q.kind, q.repeat, q.auto, q.min_year), (QuestKind::Weekly, Repeat::Weekly, true, STANDING_YEAR));
        assert!(q.rewards.iter().all(|r| matches!(r, Reward::HousePoints(_))), "never Galleons: {:?}", q.rewards);
        assert_eq!(q.objectives[0].need, super::super::STANDING_UNITS.get());
        assert_eq!(q.objectives[0].matcher, Matcher::HandIn { items: super::super::STANDING_ITEMS.get(), place: STANDING_PLACE.into() });
        assert_eq!(q.objectives[0].text.en, standing_text(super::super::STANDING_UNITS.get()));
        assert!(super::super::STANDING_ITEMS.get().iter().any(|i| i == "Unicorn_Byproduct") && super::super::STANDING_ITEMS.get().iter().any(|i| i == "Thestral_Byproduct"));
        // Offered every week to a Year 3, never to a Year 2; the dailies are unchanged.
        let week = 7 * 86_400;
        let at = |year, now| Ctx { year, now, character: 9, own_room: None, dungeon: None };
        let mut b = Book::default();
        let offered = Book::offered(&cat, &at(2, 1_760_000_000), "Hufflepuff", 3, 0, 0);
        b.refresh(&cat, &at(2, 1_760_000_000), &offered);
        assert!(!b.entries.values().any(|e| e.def == STANDING), "Year 2: none");
        let mut b = Book::default();
        let offered = Book::offered(&cat, &at(3, 1_760_000_000), "Hufflepuff", 3, 0, 0);
        assert_eq!(offered.len(), 3, "not one of the drawn tasks");
        let out = b.refresh(&cat, &at(3, 1_760_000_000), &offered);
        let first = inst_id(STANDING, &period_of(Repeat::Weekly, 1_760_000_000));
        assert!(out.contains(&Outcome::Started { inst: first.clone() }), "{out:?}");
        let out = b.refresh(&cat, &at(3, 1_760_000_000 + week), &offered);
        assert!(out.contains(&Outcome::Expired { inst: first.clone() }) && b.entries.keys().any(|k| k.starts_with(STANDING) && *k != first), "{out:?}");
        // Off: no standing order.
        let mut f = facts();
        f.places.remove(STANDING_PLACE);
        assert!(standing_def(&f).is_none() && content::build(None, &f).0.standing.is_empty());
    }

    /// By-product pass: one `/deliver` hands in any mix of by-products up to what the week still wants; a day's request
    /// at the same room is served first; the week completes once.
    #[test]
    fn the_standing_order_takes_any_mix_of_by_products() {
        let (cat, _) = content::build(None, &facts());
        let units = super::super::STANDING_UNITS.get();
        let at_beasts = |p: &str| p == STANDING_PLACE;
        let mut book = active(&cat, &[STANDING]);
        assert_eq!(plan(&cat, &book, "", |_| 0, at_beasts), Plan::Refuse("You carry no by-products for this request.".into()));
        assert_eq!(plan(&cat, &book, "", |_| 9, |_| false), Plan::Pass, "elsewhere, the shops'");
        assert_eq!(plan(&cat, &book, &format!("{STANDING}@d1"), |_| 0, |_| false), Plan::Refuse("Bring the by-products to the Beasts classroom.".into()));
        let carried = |i: &str| match i {
            "Mooncalf_Byproduct" => units / 2 + 5,
            "Puffskein_Byproduct" => units,
            "Wolf_Byproduct" => 50,
            _ => 0,
        };
        let Plan::Take { items, left, what, .. } = plan(&cat, &book, "", carried, at_beasts) else { panic!() };
        assert_eq!(items, vec![("Mooncalf_Byproduct".to_owned(), units / 2 + 5), ("Puffskein_Byproduct".to_owned(), units - (units / 2 + 5))], "never Wolf hair, never more than the week wants");
        assert_eq!((left, what.as_str()), (0, "by-products"));
        let ctx = Ctx { year: 3, now: 86_400 + 10, character: 1, own_room: None, dungeon: None };
        let out: Vec<Outcome> = items.into_iter().flat_map(|(item, qty)| book.apply(&cat, &ctx, &Ev::HandIn { item, qty, place: STANDING_PLACE.into() })).collect();
        assert_eq!(out.iter().filter(|o| matches!(o, Outcome::Completed { .. })).count(), 1, "{out:?}");
        assert!(!claims(&cat, &book, ""), "the week is in");
        // One kind carried: named by its own name.
        let book = active(&cat, &[STANDING]);
        let Plan::Take { what, .. } = plan(&cat, &book, "", |i| if i == "Kneazle_Byproduct" { 3 } else { 0 }, at_beasts) else { panic!() };
        assert_eq!(what, crate::quests::model::item_label("Kneazle_Byproduct"));
        // Professor Howin's request for Mooncalf fur that day takes the fur first.
        let mut book = active(&cat, &[STANDING, "req_howin_mooncalf"]);
        let Plan::Take { inst, items, place, .. } = plan(&cat, &book, "", carried, at_beasts) else { panic!() };
        assert_eq!((inst.as_str(), items.clone()), ("req_howin_mooncalf@d1", vec![("Mooncalf_Byproduct".to_owned(), 2)]));
        // Handed to the request, the fur counts for it alone.
        let (item, qty) = items[0].clone();
        book.apply_to(&cat, &ctx, &Ev::HandIn { item, qty, place }, Some(&inst));
        assert_eq!(book.entries[&inst].state, QuestState::Completed);
        assert_eq!(book.entries[&format!("{STANDING}@d1")].counts, vec![0], "not counted twice");
    }

    fn active(cat: &Catalog, ids: &[&str]) -> Book {
        let mut b = Book::default();
        for id in ids {
            let d = cat.quest(id).unwrap();
            b.entries.insert(format!("{id}@d1"), Entry { def: id.to_string(), period: "d1".into(), state: QuestState::Active, counts: vec![0; d.objectives.len()], completed_at: None });
        }
        b
    }

    /// The hand-in takes the goods once, partial deliveries count, the finished request completes (and so pays)
    /// once; a plain `/deliver` away from any request goes to the shops.
    #[test]
    fn delivery_consumes_the_goods_and_completes_once() {
        let (cat, _) = content::build(None, &facts());
        let mut book = active(&cat, &["req_sharp_fangs"]);
        let ctx = Ctx { year: 1, now: 86_400 + 10, character: 1, own_room: None, dungeon: None };
        let at_potions = |p: &str| p == "HOG_Class_Potions";
        assert!(claims(&cat, &book, "") && claims(&cat, &book, "req_sharp_fangs@d1") && !claims(&cat, &book, "commission_3@d1"));
        assert_eq!(plan(&cat, &book, "", |_| 0, |_| false), Plan::Pass, "elsewhere, a plain /deliver is the shops'");
        assert_eq!(plan(&cat, &book, "req_sharp_fangs@d1", |_| 9, |_| false), Plan::Refuse("Bring the Spider Fang to the Potions classroom.".into()));
        assert_eq!(plan(&cat, &book, "", |_| 0, at_potions), Plan::Refuse("You carry no Spider Fang for this request.".into()));
        let mut bag = crate::inventory::Inventory::default();
        bag.add("Spider_Fang", 2);
        let mut completed = 0;
        for left in [1, 0] {
            match plan(&cat, &book, "", |i| bag.qty(i), at_potions) {
                Plan::Take { items, place, left: l, .. } => {
                    assert_eq!(l, left);
                    let [(item, units)] = items.as_slice() else { panic!("{items:?}") };
                    bag.take(item, *units);
                    let out = book.apply(&cat, &ctx, &Ev::HandIn { item: item.clone(), qty: *units, place });
                    completed += out.iter().filter(|o| matches!(o, Outcome::Completed { .. })).count();
                }
                other => panic!("{other:?}"),
            }
            bag.add("Spider_Fang", 1);
        }
        assert_eq!(completed, 1, "it completes once");
        // Loopcheck (live run): a partial hand-in read "You hand over 2; 1 more spider fangs to go."
        assert_eq!(handed_text(2, 1, "spider fangs"), "You hand over 2 spider fangs; 1 more to go.");
        assert_eq!(handed_text(1, 0, "spider fangs"), "You hand over the spider fangs.");
        assert_eq!(book.entries["req_sharp_fangs@d1"].state, QuestState::Completed);
        assert_eq!(bag.qty("Spider_Fang"), 2 + 1 + 1 - 3, "exactly the 3 asked for were taken");
        assert!(!claims(&cat, &book, ""), "done: no open request");
        assert_eq!(plan(&cat, &book, "", |_| 5, at_potions), Plan::Pass);
        // Another place's step doesn't count it.
        let mut b2 = active(&cat, &["req_sharp_fangs"]);
        assert!(b2.apply(&cat, &ctx, &Ev::HandIn { item: "Spider_Fang".into(), qty: 3, place: "HOG_Kitchens".into() }).is_empty());
    }

    /// The system: in the classroom, `/deliver` takes the fangs, completes the request and pays its gold once through
    /// the chest claim; a second one takes nothing.
    #[test]
    fn hand_in_system_takes_goods_and_pays_once() {
        #[derive(Resource, Default)]
        struct Claimed(Vec<crate::persist::ChestClaimed>);
        fn collect(mut r: MessageReader<crate::persist::ChestClaimed>, mut out: ResMut<Claimed>) {
            out.0.extend(r.read().cloned());
        }
        let (cat, _) = content::build(None, &facts());
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::persist::ChestClaimed>().init_resource::<Claimed>().init_resource::<HandIns>();
        let mut school = crate::school::SchoolData::default();
        school.ix.insert("HOG_Class_Potions".into(), 0);
        school.places.push(crate::school::data::Place { id: "HOG_Class_Potions".into(), feet: Vec3::new(30.0, 0.0, 40.0), vol: None });
        app.insert_resource(school).insert_resource(Quests::for_test(cat.clone())).add_systems(Update, (hand_in, collect).chain());
        let mut q = Quester::new(None);
        q.book = active(&cat, &["req_sharp_fangs"]);
        let mut inv = crate::inventory::Inventory::default();
        inv.add("Spider_Fang", 5);
        let float = Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let e = app
            .world_mut()
            .spawn((PlayerName("Ada".into()), ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }, Position(Vec3::new(31.0, 0.0, 41.0) + float), PlayerWorld::Overland, q, inv))
            .id();
        for _ in 0..2 {
            app.world_mut().resource_mut::<HandIns>().0.push(("Ada".into(), String::new()));
            app.update();
        }
        let w = app.world();
        assert_eq!(w.get::<Inventory>(e).unwrap().qty("Spider_Fang"), 2, "three taken, once");
        assert!(w.get::<Quester>(e).unwrap().book.entries.values().all(|en| en.state == QuestState::Completed));
        let claims: Vec<&crate::persist::ChestClaimed> = w.resource::<Claimed>().0.iter().collect();
        assert_eq!(claims.len(), 1, "paid once: {claims:?}");
        let g = gold(cat.quest("req_sharp_fangs").unwrap());
        assert_eq!(claims[0].items, vec![format!("{} x{g}", crate::inventory::LOOT_MONEY_ITEM)]);
    }
}
