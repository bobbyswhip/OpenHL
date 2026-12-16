//! rc98 (progression.md §7.1): the craft-skill tiers through the real [`super::act`] and
//! `crafts::after_act`, on a one-station world (no HL data needed).

use shared::{crafts::Craft, gathering::GatherAction, movement::FLOAT_HEIGHT, net::PlayerWorld};

use super::*;
use crate::plots::HusbandryRules;

const T0: i64 = 2_000_000_000;
const BREW: u64 = 1;
const TABLE: u64 = 2;

fn world() -> (CraftCatalog, Placements) {
    let mut cat = CraftCatalog::default();
    cat.potions.insert("Maxima".into(), PotionRow { id: "Maxima".into(), ingredients: vec![("LeechJuice".into(), 1)], brew_s: 100, yield_qty: 1, recipe_item: None });
    cat.plants.insert("Dittany".into(), PlantRow { id: "Dittany".into(), product: "Dittany_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
    cat.seeds.insert("Dittany_Seed".into(), "Dittany".into());
    let station = |id, kind| StationDef { id, kind, pos: Vec3::ZERO, yaw: 0.0, key: format!("s{id}") };
    let places = Placements { stations: vec![station(BREW, StationKind::Brewing), station(TABLE, StationKind::Potting)], ..Default::default() };
    (cat, places)
}

/// A Year 7 student with these skill points.
struct P {
    inv: Inventory,
    c: Crafting,
    stock: NodeStock,
}

impl P {
    fn new(skills: &[(Craft, u16)]) -> Self {
        let mut c = Crafting { year: 7, ..Default::default() };
        for (k, p) in skills {
            c.skills.points[Craft::ALL.iter().position(|x| x == k).unwrap()] = *p;
        }
        let mut inv = Inventory::default();
        inv.add("LeechJuice", 500);
        inv.add("Dittany_Seed", 20);
        P { inv, c, stock: NodeStock::default() }
    }

    fn act(&mut self, w: &(CraftCatalog, Placements), a: GatherAction, now: i64) -> Result<Done, String> {
        let mut ctx = NodeCtx { rules: NodeRules::env(), climate: Climate::default(), stock: &mut self.stock, husbandry: HusbandryRules { soil: false, ..Default::default() } };
        let mut d = act(&a, &w.0, &w.1, &PlayerWorld::Overland, Vec3::Y * FLOAT_HEIGHT, &mut self.inv, &mut self.c, &mut ctx, false, now)?;
        crate::crafts::after_act(&mut d, &mut self.inv, &mut self.c, None, None, now);
        Ok(d)
    }

    fn job(&self, slot: &str) -> &JobRow {
        &self.c.jobs[slot]
    }
}

fn brew(p: &mut P, w: &(CraftCatalog, Placements), now: i64) -> Result<Done, String> {
    p.act(w, GatherAction::Brew { station: BREW, potion: "Maxima".into() }, now)
}

fn collect(p: &mut P, w: &(CraftCatalog, Placements), now: i64) -> Result<Done, String> {
    p.act(w, GatherAction::Collect { station: BREW }, now)
}

#[test]
fn potioneering_tiers() {
    let w = world();
    // Below 25: HL's time, one bottle.
    let mut p = P::new(&[(Craft::Potioneering, 24)]);
    let d = brew(&mut p, &w, T0).unwrap();
    assert_eq!((p.job("brew:1").ready_at, p.job("brew:1").qty), (T0 + 100, 1), "{}", d.text);
    // Collecting trains it to 25: the tier reached is said in the notice.
    let d = collect(&mut p, &w, T0 + 100).unwrap();
    assert_eq!(p.c.skills.points(Craft::Potioneering), 25);
    assert!(d.text.contains("Potioneering 25: your brews finish 10 % sooner"), "the tier reached is said: {}", d.text);
    // 25: 10 % sooner, in the notice and in the op the store commits.
    let d = brew(&mut p, &w, T0 + 200).unwrap();
    assert_eq!(p.job("brew:1").ready_at, T0 + 290);
    assert!(d.text.contains("Potioneering 25: ready in 90 s"), "{}", d.text);
    assert!(d.ops.iter().any(|o| matches!(o, CraftOp::PutJob(j) if j.slot == "brew:1" && j.ready_at == T0 + 290)), "the store gets the cut time");
    // A second brew on the same station needs 100.
    assert!(brew(&mut p, &w, T0 + 201).unwrap_err().contains("already brewing"));
    // 50: a bottle more about 15 % of the time, decided when the brew starts (the station shows the job's qty).
    let mut p = P::new(&[(Craft::Potioneering, 50)]);
    let (mut extra, mut bottles) = (0, 0);
    for k in 0..400 {
        let t = T0 + k * 1000;
        brew(&mut p, &w, t).unwrap();
        extra += u32::from(p.job("brew:1").qty == 2);
        bottles += collect(&mut p, &w, t + 100).unwrap().gained[0].qty;
    }
    assert!((30..=90).contains(&extra), "about 15 % of 400 brews: {extra}");
    assert_eq!(bottles, 400 + extra, "what the station showed is what was collected");
    // 100: two cauldrons on one station; a third is refused; collect takes the ready one first.
    let mut p = P::new(&[(Craft::Potioneering, 100)]);
    brew(&mut p, &w, T0).unwrap();
    brew(&mut p, &w, T0 + 50).unwrap();
    assert!(p.c.jobs.contains_key("brew:1:2"));
    assert!(brew(&mut p, &w, T0 + 60).unwrap_err().contains("already brewing"));
    assert!(collect(&mut p, &w, T0 + 60).unwrap_err().contains("not ready"));
    collect(&mut p, &w, T0 + 90).unwrap();
    assert!(!p.c.jobs.contains_key("brew:1") && p.c.jobs.contains_key("brew:1:2"), "the first-ready cauldron was emptied");
    collect(&mut p, &w, T0 + 140).unwrap();
    assert!(collect(&mut p, &w, T0 + 141).unwrap_err().contains("nothing brewing"));
}

#[test]
fn herbology_tiers() {
    let w = world();
    let plant = |p: &mut P, now| p.act(&w, GatherAction::Plant { station: TABLE, seed: "Dittany_Seed".into() }, now);
    let harvest = |p: &mut P, now| p.act(&w, GatherAction::HarvestPlant { station: TABLE }, now);
    // Below 25: HL's 600 s and 5 a harvest.
    let mut p = P::new(&[(Craft::Herbology, 10)]);
    plant(&mut p, T0).unwrap();
    assert_eq!((p.job("pot:2:0").ready_at, p.job("pot:2:0").qty), (T0 + 600, 5));
    // 25: 540 s, and the regrowth after a harvest too.
    let mut p = P::new(&[(Craft::Herbology, 30)]);
    let d = plant(&mut p, T0).unwrap();
    assert_eq!(p.job("pot:2:0").ready_at, T0 + 540, "{}", d.text);
    assert!(d.text.contains("Herbology 25: grown in 540 s"), "{}", d.text);
    let d = harvest(&mut p, T0 + 540).unwrap();
    assert_eq!((d.gained[0].qty, p.job("pot:2:0").ready_at), (5, T0 + 1080), "{}", d.text);
    // 50: one more a harvest, set when planted (the table shows 6).
    let mut p = P::new(&[(Craft::Herbology, 50)]);
    plant(&mut p, T0).unwrap();
    assert_eq!(p.job("pot:2:0").qty, 6);
    assert_eq!(harvest(&mut p, T0 + 540).unwrap().gained[0].qty, 6);
    // 75: a fourth (large) pot at the greenhouse table; 74 keeps three.
    for (pts, pots) in [(74u16, 3usize), (75, 4)] {
        let mut p = P::new(&[(Craft::Herbology, pts)]);
        let planted = (0..6).filter(|k| plant(&mut p, T0 + k).is_ok()).count();
        assert_eq!(planted, pots, "Herbology {pts}");
    }
    // Tiers off (`crafts.tiers` false) is the same code path as below 25: 10 points plants at HL's time (above).
}

/// rc99: what the station screens show before a job (`Crafting::recipe_previews` / `plant_previews`, sent in
/// `CraftSync`) is the job a start makes: (brew s, bottles, grow s, a harvest), checked against the started jobs.
fn previews_match_jobs(pts: u16) -> (i64, u32, i64, u32) {
    let w = world();
    let mut p = P::new(&[(Craft::Potioneering, pts), (Craft::Herbology, pts)]);
    let r = p.c.recipe_previews(&w.0, &p.inv).into_iter().find(|r| r.potion == "Maxima").unwrap();
    let pl = p.c.plant_previews(&w.0).into_iter().find(|pl| pl.seed == "Dittany_Seed").unwrap();
    brew(&mut p, &w, T0).unwrap();
    p.act(&w, GatherAction::Plant { station: TABLE, seed: "Dittany_Seed".into() }, T0).unwrap();
    let (b, g) = (p.job("brew:1").clone(), p.job("pot:2:0").clone());
    assert_eq!(b.ready_at - T0, r.brew_s as i64, "skill {pts}: the brew time shown is the brew's");
    assert_eq!(g.ready_at - T0, pl.grow_s as i64, "skill {pts}: the growth time shown is the pot's");
    assert_eq!(g.qty, pl.yield_qty, "skill {pts}: the harvest shown is the pot's");
    // Potioneering 50's extra bottle is a chance, never shown as sure: the job has the shown bottles or one more.
    assert!(b.qty == r.yield_qty || (pts >= 50 && b.qty == r.yield_qty + 1), "skill {pts}: {} bottles shown, {} brewing", r.yield_qty, b.qty);
    (r.brew_s as i64, r.yield_qty, pl.grow_s as i64, pl.yield_qty)
}

#[test]
fn station_previews_are_the_jobs() {
    assert_eq!(previews_match_jobs(0), (100, 1, 600, 5), "HL's times below the tiers");
    assert_eq!(previews_match_jobs(30), (90, 1, 540, 5), "25: 10 % sooner, shown before the start");
    assert_eq!(previews_match_jobs(50), (90, 1, 540, 6), "Herbology 50: one more a harvest; the 15 % bottle is not shown");
    // `crafts.tiers` off is a global prop: flip it only in a child process of this test binary.
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "gathering::tiers::station_previews_tiers_off", "--nocapture", "--test-threads=1"])
        .env("OPENHL_TEST_TIERS_OFF", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "tiers-off child: {text}{}", String::from_utf8_lossy(&out.stderr));
}

/// Run by [`station_previews_are_the_jobs`] in its own process (it turns `crafts.tiers` off for the whole binary).
#[test]
#[ignore = "child of station_previews_are_the_jobs"]
fn station_previews_tiers_off() {
    if std::env::var_os("OPENHL_TEST_TIERS_OFF").is_none() {
        return;
    }
    use shared::props::{AnyProp, PropValue};
    crate::crafts::tuning::TIERS.put(Some(&PropValue::Bool(false))).unwrap();
    assert_eq!(previews_match_jobs(30), (100, 1, 600, 5), "tiers off: HL's times and yields at 30");
    assert_eq!(previews_match_jobs(50), (100, 1, 600, 5), "tiers off: no Herbology 50 harvest");
}

/// rc101 (progression.md §7.1 Potioneering 75 = economy.md §5.1's master): a master at 75 brews Exceptional
/// potions on `crafts.exceptional_chance` of brews, decided at the start (the station shows the job's potion and the
/// store commits it), collected as that potion; nobody else ever does. Same time and bottles as the plain brew.
#[test]
fn exceptional_brews() {
    let mut w = world();
    w.0.potions.insert("AutoDamagePotion".into(), PotionRow { id: "AutoDamagePotion".into(), ingredients: vec![("LeechJuice".into(), 1)], brew_s: 100, yield_qty: 1, recipe_item: None });
    let master = |pts: u16| {
        let mut p = P::new(&[(Craft::Potioneering, pts)]);
        p.c.skills.mastered[Craft::ALL.iter().position(|x| *x == Craft::Potioneering).unwrap()] = true;
        p
    };
    // Not a master (stops at 50 in play; 75 here by hand), or a master below 75: never.
    for mut p in [P::new(&[(Craft::Potioneering, 75)]), master(74)] {
        for k in 0..200 {
            brew(&mut p, &w, T0 + k * 1000).unwrap();
            assert_eq!(collect(&mut p, &w, T0 + k * 1000 + 100).unwrap().gained[0].id, "Maxima");
        }
    }
    // A master at 75: about a quarter of brews.
    let mut p = master(75);
    let (mut exceptional, mut bottles) = (0, 0);
    for k in 0..400 {
        let t = T0 + k * 1000;
        let d = brew(&mut p, &w, t).unwrap();
        let job = p.job("brew:1").clone();
        assert_eq!(job.ready_at - t, p.c.recipe_previews(&w.0, &p.inv).iter().find(|r| r.potion == "Maxima").unwrap().brew_s as i64, "the station's time is the job's");
        assert!(d.ops.iter().any(|o| matches!(o, CraftOp::PutJob(j) if j.item == job.item)), "the store commits the job's potion");
        if job.item == "Maxima_Exceptional" {
            exceptional += 1;
            assert!(d.text.contains("Exceptional"), "{}", d.text);
        } else {
            assert_eq!(job.item, "Maxima");
        }
        let got = collect(&mut p, &w, t + 100).unwrap();
        assert_eq!(got.gained[0].id, job.item, "what the station showed is what was collected");
        if job.item == "Maxima_Exceptional" {
            bottles += got.gained[0].qty;
        }
    }
    assert!((60..=140).contains(&exceptional), "about 25 % of 400 brews: {exceptional}");
    assert_eq!(p.inv.qty("Maxima_Exceptional"), bottles, "carried, Potioneering 50's extra bottles included");
    // A master's second Thunderbrew comes Exceptional too when the brew is.
    let mut p = master(100);
    let got = (0..40)
        .map(|k| {
            let t = T0 + k * 1000;
            p.act(&w, GatherAction::Brew { station: BREW, potion: "AutoDamagePotion".into() }, t).unwrap();
            collect(&mut p, &w, t + 100).unwrap().gained
        })
        .find(|g| g[0].id == "AutoDamagePotion_Exceptional")
        .expect("one Exceptional Thunderbrew in 40");
    assert_eq!(got[0].qty, 2, "a master's pair: {got:?}");
    // `crafts.exceptional` off is a global prop: flip it only in a child process of this test binary.
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "gathering::tiers::exceptional_off", "--nocapture", "--test-threads=1"])
        .env("OPENHL_TEST_EXCEPTIONAL_OFF", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "exceptional-off child: {text}{}", String::from_utf8_lossy(&out.stderr));
}

/// A finished house project's perk: the Greenhouses cut a pot's growth (planting and regrowth) by
/// `school.perk_grow_cut`, the Potions Classroom a brew by `school.perk_brew_cut`, each only its own job, on top of
/// the tier's cut; the station shows the job's time; the Hospital Wing's perk touches neither.
#[test]
fn house_project_perks_quicken_their_own_jobs() {
    use shared::crafts::ProjectPerk;
    let w = world();
    let plant = |p: &mut P, now| p.act(&w, GatherAction::Plant { station: TABLE, seed: "Dittany_Seed".into() }, now);
    let with = |perk, pts| {
        let mut p = P::new(&[(Craft::Potioneering, pts), (Craft::Herbology, pts)]);
        p.c.perk = perk;
        p
    };
    for (perk, brew_s, grow_s) in [(None, 100, 600), (Some(ProjectPerk::Grow), 100, 540), (Some(ProjectPerk::Brew), 90, 600), (Some(ProjectPerk::Nurse), 100, 600)] {
        let mut p = with(perk, 0);
        let shown = (p.c.recipe_previews(&w.0, &p.inv)[0].brew_s as i64, p.c.plant_previews(&w.0)[0].grow_s as i64);
        let d = brew(&mut p, &w, T0).unwrap();
        plant(&mut p, T0).unwrap();
        assert_eq!((p.job("brew:1").ready_at - T0, p.job("pot:2:0").ready_at - T0), (brew_s, grow_s), "{perk:?}: {}", d.text);
        assert_eq!(shown, (brew_s, grow_s), "{perk:?}: the station shows the job's time");
        assert!(d.ops.iter().any(|o| matches!(o, CraftOp::PutJob(j) if j.slot == "brew:1" && j.ready_at == T0 + brew_s)), "the store gets the cut time");
    }
    // The regrowth after a harvest is cut too.
    let mut p = with(Some(ProjectPerk::Grow), 0);
    plant(&mut p, T0).unwrap();
    let d = p.act(&w, GatherAction::HarvestPlant { station: TABLE }, T0 + 540).unwrap();
    assert_eq!(p.job("pot:2:0").ready_at, T0 + 1080, "{}", d.text);
    assert!(d.text.contains("your house's project: ready in 540 s"), "{}", d.text);
    // With Herbology 25 the two cuts stack: 600 → 540 → 486.
    let mut p = with(Some(ProjectPerk::Grow), 30);
    plant(&mut p, T0).unwrap();
    assert_eq!(p.job("pot:2:0").ready_at, T0 + 486);
    assert_eq!(p.c.plant_previews(&w.0)[0].grow_s, 486);
}

/// Run by [`exceptional_brews`] in its own process (it turns `crafts.exceptional` off for the whole binary).
#[test]
#[ignore = "child of exceptional_brews"]
fn exceptional_off() {
    if std::env::var_os("OPENHL_TEST_EXCEPTIONAL_OFF").is_none() {
        return;
    }
    use shared::props::{AnyProp, PropValue};
    crate::crafts::tuning::EXCEPTIONAL.put(Some(&PropValue::Bool(false))).unwrap();
    let w = world();
    let mut p = P::new(&[(Craft::Potioneering, 100)]);
    p.c.skills.mastered[Craft::ALL.iter().position(|x| *x == Craft::Potioneering).unwrap()] = true;
    for k in 0..100 {
        brew(&mut p, &w, T0 + k * 1000).unwrap();
        assert_eq!(collect(&mut p, &w, T0 + k * 1000 + 100).unwrap().gained[0].id, "Maxima", "off: no Exceptional brews");
    }
}
