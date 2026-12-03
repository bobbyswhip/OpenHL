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
//!
//! Off: `quests.daily_requests = 0`.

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
];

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
            q.objectives = vec![ObjDef::new(Matcher::HandIn { item: r.item.into(), place: r.place.into() }, r.qty, objective_text(r)).at(f.places.get(r.place).copied())];
            q.rewards = vec![Reward::Gold(r.gold)];
            q
        })
        .collect()
}

/// An open request in `book`: (instance, its row, HL location, HL item, units still wanted).
struct Open<'a> {
    inst: &'a str,
    row: &'static Request,
    item: &'a str,
    place: &'a str,
    left: u32,
}

fn open<'a>(cat: &'a Catalog, book: &'a Book) -> impl Iterator<Item = Open<'a>> {
    book.entries.iter().filter(|(_, e)| e.state == QuestState::Active).filter_map(move |(inst, e)| {
        let def = cat.quest(&e.def)?;
        let row = row(&def.id)?;
        def.objectives.iter().enumerate().find_map(|(i, o)| {
            let Matcher::HandIn { item, place } = &o.matcher else { return None };
            let left = o.need.saturating_sub(e.counts.get(i).copied().unwrap_or(0));
            (left > 0).then_some(Open { inst: inst.as_str(), row, item: item.as_str(), place: place.as_str(), left })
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
    /// Hand `units` of `item` in at `place`.
    Take { inst: String, item: String, place: String, units: u32, left: u32, what: String },
    /// Nothing handed in; tell the student why.
    Refuse(String),
    /// Not a request here: the shops' `/deliver` takes it.
    Pass,
}

/// The pure rule behind [`hand_in`]: `carried` units of an item, `here` = the student stands at that HL location.
pub fn plan(cat: &Catalog, book: &Book, inst: &str, carried: impl Fn(&str) -> u32, here: impl Fn(&str) -> bool) -> Plan {
    let mine: Vec<Open> = open(cat, book).filter(|o| inst.is_empty() || o.inst == inst).collect();
    let Some(first) = mine.first() else {
        return if inst.is_empty() { Plan::Pass } else { Plan::Refuse("That request isn't open.".into()) };
    };
    let at: Vec<&Open> = mine.iter().filter(|o| here(o.place)).collect();
    if let Some(o) = at.iter().find(|o| carried(o.item) > 0) {
        let units = carried(o.item).min(o.left);
        return Plan::Take { inst: o.inst.to_owned(), item: o.item.to_owned(), place: o.place.to_owned(), units, left: o.left - units, what: super::model::item_label(o.item) };
    }
    match at.first() {
        Some(o) => Plan::Refuse(format!("You carry no {} for this request.", super::model::item_label(o.row.item))),
        None if inst.is_empty() => Plan::Pass,
        None => Plan::Refuse(format!("Bring the {} to {}.", super::model::item_label(first.row.item), first.row.room)),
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
        let (inst, item, place, units, left, what) = match plan(cat, &qs.book, &inst, |i| inv.qty(i), |p| at_place(school.as_deref(), p, feet)) {
            Plan::Pass => {
                super::commissions::queue_delivery(&who, inst);
                continue;
            }
            Plan::Refuse(why) => {
                tell(&mut fx, why);
                continue;
            }
            Plan::Take { inst, item, place, units, left, what } => (inst, item, place, units, left, what),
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
        inv.take(&item, units);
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
        info!("quests: {who} handed in {units} x {item} at {place} for {inst} ({left} left)");
        tell(&mut fx, handed_text(units, left, &what));
        let year = student.as_deref().filter(|s| s.loaded).map_or(1, |s| s.year);
        let ctx = Ctx { year, now: crate::store::now(), character: qs.ids.map_or(e.to_bits() as i64, |i| i.1), own_room: None, dungeon: None };
        let outcomes = qs.book.apply(cat, &ctx, &Ev::HandIn { item, qty: units, place });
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
        assert!((8..=16).contains(&REQUESTS.len()));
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
                Plan::Take { item, place, units, left: l, .. } => {
                    assert_eq!(l, left);
                    bag.take(&item, units);
                    let out = book.apply(&cat, &ctx, &Ev::HandIn { item, qty: units, place });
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
