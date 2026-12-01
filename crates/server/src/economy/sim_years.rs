//! rc137 (`scratch\notes\rc137-years-protocol.md`): Years 3 to 7 and the end game, alone at 2 h a day.
//!
//! A child of `sim_week` (its students, rules and gold levers). `cargo test -p server years_ -- --ignored --nocapture`.

use super::*;

/// rc137: what each Year's timetable holds (HL's rows, canonised) and teaches, and the quests of Years 3+.
#[test]
#[ignore = "rc137 Year 3-7 inventory: cargo test -p server years_inventory -- --ignored --nocapture"]
fn years_inventory() {
    let Some(db) = game_db() else {
        println!("years_inventory: no HL data on this machine; skipped");
        return;
    };
    let school = SchoolData::load(&db, [0.0; 3]).expect("school data");
    let cat = catalog(&db, &Gold::TODAY);
    for year in 1..=7u8 {
        println!("\nYear {year} (KP need {}, CL cap {}):", kp_required(year), cl_cap(year));
        for wd in [1u8, 6, 0] {
            let mut rows: Vec<String> = vec![];
            for c in school.classes.iter().filter(|c| c.year == year && c.days & (1 << wd) != 0) {
                let room = school.places.get(c.place).map_or("?".into(), |p| crate::school::data::room_name(&p.id));
                rows.push(format!("{}-{} {}{} [{}] teaches {:?}", hhmm_label(c.start), hhmm_label(c.end), c.subject.key(), if c.elective { " (elective)" } else { "" }, room, teaches(c.subject, year)));
            }
            println!("  weekday {wd}: {}", if rows.is_empty() { "-".into() } else { rows.join(" | ") });
        }
        let (core, el) = canon_subjects(year);
        let missing: Vec<&str> = core.iter().chain(el.iter()).filter(|s| !school.classes.iter().any(|c| c.year == year && c.subject == **s)).map(|s| s.key()).collect();
        println!("  subjects with no class: {missing:?}");
        let quests: Vec<String> = cat.quests.iter().filter(|q| q.min_year == year).map(|q| format!("{} ({:?}): {}", q.id, q.kind, q.objectives.iter().map(|o| format!("{:?} x{}", o.matcher, o.need)).collect::<Vec<_>>().join("; "))).collect();
        println!("  quests opening: {quests:#?}");
    }
}

/// rc137: one kind's runs in Years mode (`phases` starts, `days` real days).
#[allow(clippy::too_many_arguments)]
fn years_runs(kind: Kind, school: &SchoolData, cat: &crate::quests::model::Catalog, phases: &[(u8, i64)], gold: &Gold, days: i64, electives: bool, written: f32, remedial: (f32, &'static str)) -> Vec<Run> {
    let rule = if crate::quests::guide::short_class() { Rule::ShortFree } else { Rule::Next };
    REMEDIAL.with(|r| r.set(remedial));
    YEARS.with(|y| y.set(true));
    ELECTIVE_ASSIGNMENTS.with(|x| x.set(electives));
    WRITTEN.with(|w| w.set(written));
    let runs = phases.iter().enumerate().map(|(i, (wd, m))| run_days(kind, school, cat, *wd, *m, i as u64, crate::school::discipline::TRUANCY_WEEK_MAX.get(), rule, gold, days)).collect();
    YEARS.with(|y| y.set(false));
    ELECTIVE_ASSIGNMENTS.with(|x| x.set(true));
    WRITTEN.with(|w| w.set(0.75));
    REMEDIAL.with(|r| r.set((0.5, "E")));
    runs
}

/// `median (min-max; n of N)` of the values runs have.
fn spread(v: &[Option<i64>]) -> String {
    let got: Vec<i64> = v.iter().flatten().copied().collect();
    if got.is_empty() {
        return format!("- (0 of {})", v.len());
    }
    format!("{} ({}-{}; {} of {})", median(&mut got.clone()), got.iter().min().unwrap(), got.iter().max().unwrap(), got.len(), v.len())
}

/// rc137: promotion to graduation at 2 h a day, alone: the day each Year starts, days in it, Combat Level at each
/// promotion and when the cap binds, XP lost, failed sittings, Knowledge left over, the purse, and the end game's week.
#[test]
#[ignore = "rc137 Years 3-7 tables (minutes): cargo test -p server years_to_seven -- --ignored --nocapture"]
fn years_to_seven() {
    let Some(db) = game_db() else {
        println!("years_to_seven: no HL data on this machine; skipped");
        return;
    };
    let days: i64 = std::env::var("RC137_DAYS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    let per_wd: i64 = std::env::var("RC137_PHASES").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let school = SchoolData::load(&db, [0.0; 3]).expect("school data");
    let phases: Vec<(u8, i64)> = (0..7u8).flat_map(|wd| (0..per_wd).map(move |k| (wd, k * (1440 / per_wd)))).collect();
    let package = Gold { repeat: 0.5, buyback: (30, 50), dungeon_max: 20, ..Gold::TODAY };
    let kinds = [Kind::Quester, Kind::Chooser, Kind::FighterSchool, Kind::GathererSchool, Kind::FighterCap];
    let today_rem = (crate::school::awards::REMEDIAL_KP.get(), "E");
    let only: Option<String> = std::env::var("RC137_ONLY").ok();
    for (gname, g, electives, written, rem) in [
        ("today", Gold::TODAY, true, 0.75, today_rem),
        ("rc124 defaults (before rc140: repeat 1, dungeon 40)", Gold::RC124, true, 0.75, today_rem),
        ("rc136 package (repeat 0.5, buy-back 30/50, dungeon 20)", package, true, 0.75, today_rem),
        ("today, no elective lessons", Gold::TODAY, false, 0.75, today_rem),
        ("today, a 65 % written paper", Gold::TODAY, true, 0.65, today_rem),
        ("today, a 65 % written paper, no elective lessons", Gold::TODAY, false, 0.65, today_rem),
        ("awards.remedial_kp 0.75", Gold::TODAY, true, 0.75, (0.75, "E")),
        ("awards.remedial_kp 1 (no remedial)", Gold::TODAY, true, 0.75, (1.0, "E")),
        ("remedial below A (0.5)", Gold::TODAY, true, 0.75, (0.5, "A")),
        ("awards.remedial_kp 1, a 65 % written paper", Gold::TODAY, true, 0.65, (1.0, "E")),
    ] {
        if only.as_deref().is_some_and(|o| !gname.contains(o)) {
            continue;
        }
        let cat = catalog(&db, &g);
        println!("\n## {gname}: {} phases, days 0-{}", phases.len(), days - 1);
        println!("| player | Y2 | Y3 | Y4 | Y5 | Y6 | Y7 | graduated | failed sittings (phases) |\n|---|---|---|---|---|---|---|---|---|");
        let mut detail = vec![];
        for kind in kinds {
            let runs = years_runs(kind, &school, &cat, &phases, &g, days, electives, written, rem);
            let into = |y: u8| -> Vec<Option<i64>> { runs.iter().map(|r| r.promotions.iter().find(|p| p.0 == y).map(|p| p.1)).collect() };
            let fails = runs.iter().filter(|r| !r.fails.is_empty()).count();
            println!("| {} | {} | {} | {} | {} | {} | {} | {} | {} of {} |", kind.label(), spread(&into(2)), spread(&into(3)), spread(&into(4)), spread(&into(5)), spread(&into(6)), spread(&into(7)), spread(&into(8)), fails, runs.len());
            // Per Year: days in it, CL at the end of it, first day at the cap, XP discarded in it.
            let mut lines = vec![format!("\n### {} ({gname})", kind.label()), "| Year | days in it (median) | CL at promotion | day CL cap binds (from Year start) | XP discarded in it | KP by subject at promotion (median; need) |".into(), "|---:|---:|---:|---|---:|---|".into()];
            for y in 1..=7u8 {
                let span = |r: &Run| -> Option<(i64, i64)> {
                    let a = if y == 1 { 0 } else { r.promotions.iter().find(|p| p.0 == y)?.1 };
                    let b = r.promotions.iter().find(|p| p.0 == y + 1).map_or(days, |p| p.1);
                    Some((a, b))
                };
                let in_y: Vec<Option<i64>> = runs.iter().map(|r| span(r).map(|(a, b)| b - a)).collect();
                let cl: Vec<Option<i64>> = runs.iter().map(|r| r.cl_at_promotion.iter().find(|c| c.0 == y + 1).map(|c| c.1 as i64)).collect();
                let cap: Vec<Option<i64>> = runs.iter().map(|r| span(r).and_then(|(a, b)| r.days[a as usize..b as usize].iter().position(|d| d.year == y && d.cl >= cl_cap(y)).map(|p| p as i64))).collect();
                let lost: Vec<i64> = runs.iter().map(|r| r.days.iter().filter(|d| d.year == y).map(|d| d.discarded).sum::<i64>()).collect();
                let kp: Vec<String> = runs[0].kp_by_year.iter().find(|k| k.0 == y).map_or(vec![], |k| k.1.iter().map(|(s, _)| *s).collect::<Vec<_>>()).iter().map(|s| {
                    let v = median(&mut runs.iter().map(|r| r.kp_by_year.iter().find(|k| k.0 == y).and_then(|k| k.1.iter().find(|x| x.0 == *s)).map_or(0, |x| x.1)).collect::<Vec<_>>());
                    format!("{} {v}", s.key())
                }).collect();
                lines.push(format!("| {y} | {} | {} | {} | {} | {} (need {}) |", spread(&in_y), spread(&cl), spread(&cap), median(&mut lost.clone()), kp.join(", "), kp_required(y)));
            }
            let purse = |d: usize| median(&mut runs.iter().map(|r| r.days[d.min(days as usize - 1)].purse).collect::<Vec<_>>());
            let marks: Vec<String> = [9usize, 28, 56, 84, 112, 140, 168, 199].iter().filter(|d| (**d as i64) < days).map(|d| format!("d{d} {}", purse(*d))).collect();
            lines.push(format!("purse: {}; CL on day {}: {}", marks.join(", "), days - 1, median(&mut runs.iter().map(|r| r.days.last().unwrap().cl as i64).collect::<Vec<_>>())));
            // The end game's week: the last four weeks of runs that graduated by then.
            let grads: Vec<&Run> = runs.iter().filter(|r| r.promotions.iter().any(|p| p.0 == 8 && p.1 + 28 <= days)).collect();
            if !grads.is_empty() {
                let wk = |f: &dyn Fn(&DayRow) -> i64| median(&mut grads.iter().map(|r| r.days[(days - 28) as usize..days as usize].iter().map(f).sum::<i64>() / 4).collect::<Vec<_>>());
                let src: Vec<String> = (0..SOURCES.len()).map(|i| format!("{} {}", SOURCES[i], wk(&|d| d.src[i] as i64))).collect();
                lines.push(format!("graduate week ({} of {} runs graduated 4+ weeks before day {days}): in {} / out {} / house points {} — {}", grads.len(), runs.len(), wk(&|d| d.gold_in as i64), wk(&|d| d.gold_out as i64), wk(&|d| d.hp_won as i64), src.join(", ")));
            }
            let mut seen = std::collections::HashSet::new();
            if let Some(r) = runs.iter().find(|r| !r.fails.is_empty()).or(runs.first()) {
                for (y, d, l) in r.passes.iter().filter(|p| p.0 >= 4) {
                    lines.push(format!("passed Year {y} on day {d}: {l}"));
                }
            }
            for r in &runs {
                for (y, d, l) in &r.fails {
                    if seen.insert(*y) {
                        lines.push(format!("failed Year {y} on day {d}: {l}"));
                    }
                }
                for (y, d, fee) in &r.retakes {
                    if seen.insert(100 + *y) {
                        lines.push(format!("retake Year {y} on day {d}: {fee} g"));
                    }
                }
            }
            detail.push(lines.join("\n"));
        }
        println!("{}", detail.join("\n"));
    }
}

/// rc137: every objective of every quest that opens in Year 3 or later can be met by a lone student of that Year, on
/// the real data: the class it names is on that Year's timetable, the beast has a den, the spell is taught by then
/// (and castable at an enemy), the enemy family has bodies in HL's definitions, the potion is learned by then and its
/// ingredients have a source, no place is missing. Prints the walk. Skips without the HL data.
#[test]
fn years_objectives_reachable() {
    use crate::quests::model::Matcher;
    let Some(db) = game_db() else {
        println!("years_objectives_reachable: no HL data on this machine; skipped");
        return;
    };
    let school = SchoolData::load(&db, [0.0; 3]).expect("school data");
    let cat = catalog(&db, &Gold::TODAY);
    let w = super::super::sim_audit::world_of(&db);
    let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let dens: Vec<&str> = conn.prepare("SELECT Name FROM BeastDenLocations").unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().flatten().filter_map(|n| crate::beasts::species_of(&n)).collect();
    let enemies: Vec<String> = conn.prepare("SELECT EnemyID FROM EnemyDefinition").unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().flatten().collect();
    let taught_by = |key: &str, year: u8| CURRICULUM.iter().any(|(_, y, ks)| *y <= year && ks.contains(&key));
    // rc144: a named dungeon has an open entrance and a band the Year expects.
    let marks = crate::dungeons::load_points(&db, [0.0; 3]).expect("dungeon entrances");
    let bands = crate::dungeon_loot::tuning::LOOT.get().0;
    let mut bad: Vec<String> = vec![];
    for q in cat.quests.iter().filter(|q| q.min_year >= 3) {
        for o in &q.objectives {
            let y = q.min_year;
            let why: Option<String> = match &o.matcher {
                Matcher::Attend { subject: Some(s) } => (!school.classes.iter().any(|c| c.year == y && c.subject.key().eq_ignore_ascii_case(s))).then(|| format!("no Year {y} {s} class")),
                Matcher::Capture { species: Some(s) } => (!dens.contains(&s.as_str())).then(|| format!("no {s} den")),
                Matcher::Capture { species: None } => dens.is_empty().then(|| "no den".into()),
                Matcher::Spell { spell: Some(s), .. } => {
                    let castable = shared::combat::Spell::ALL.iter().any(|x| spell_key(*x) == s && x.utility().is_none() && !x.unforgivable());
                    (!taught_by(s, y) || !castable).then(|| format!("{s}: taught by Year {y} {}, castable {castable}", taught_by(s, y)))
                }
                // rc144: the family the quest feed gives a kill (`feed::family_of`: goblin kinds are `goblin_*`).
                Matcher::Defeat { family: Some(f), .. } => (!enemies.iter().any(|e| crate::enemies::kind_of(e).is_some_and(|k| k == f || crate::quests::feed::family_of(k, e) == f) || (f == "darkwizard" && e.to_ascii_lowercase().starts_with("dw_")))).then(|| format!("no {f} bodies")),
                Matcher::Consume { items } => {
                    let ok = items.iter().any(|i| {
                        w.cat.potions.get(i).is_some_and(|p| {
                            let by_year = super::super::sim_audit::recipe_routes(&w, i).iter().any(|r| r == "known" || r.strip_prefix("Year ").and_then(|r| r.split(' ').next()).and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| n <= y));
                            by_year && p.ingredients.iter().all(|(ing, _)| !super::super::sim_audit::sources(&w, ing).is_empty())
                        })
                    });
                    (!ok).then(|| format!("none of {items:?} is learned by Year {y} with every ingredient found"))
                }
                Matcher::Place(ids) => ids.iter().any(|i| !school.ix.contains_key(i)).then(|| format!("missing place {ids:?}")),
                Matcher::EnterDungeon { key: Some(k) } => {
                    let open = marks.iter().any(|m| !m.is_exit && m.world_key == *k && !crate::dungeons::entry_disabled(m));
                    let (by, _) = crate::dungeon_loot::band_requirement(bands.band_of(k));
                    (!open || by > y).then(|| format!("{k}: open entrance {open}, band T{} expects Year {by}", bands.band_of(k)))
                }
                _ => None,
            };
            println!("Year {} {}: {:?} x{} -> {}", q.min_year, q.id, o.matcher, o.need, why.as_deref().unwrap_or("reachable"));
            if let Some(w) = why {
                bad.push(format!("{} ({:?}): {w}", q.id, o.matcher));
            }
        }
    }
    assert!(bad.is_empty(), "Year 3+ objectives a lone student can't meet: {bad:#?}");
}

/// rc140 (`shops.recipe_year_gate`, walked with the gate off and on): every potion or plant an assignment of any Year (1-7) asks a
/// student to use is obtainable by a lone student of that Year without buying the potion itself: a professor's
/// cupboard line (Years 1-2, once per account), a recipe the student knows by then (known, a Potions class of that
/// Year or earlier, or a card a shop sells to that Year under the gate) with every ingredient found, or a
/// non-potion item with a source. Prints the walk with each item's routes. Skips without the HL data.
#[test]
fn potion_objectives_reachable_with_the_recipe_gate() {
    use crate::quests::{cupboard, model::Matcher};
    let Some(db) = game_db() else {
        println!("potion_objectives_reachable_with_the_recipe_gate: no HL data on this machine; skipped");
        return;
    };
    let cat = catalog(&db, &Gold::TODAY);
    let w = super::super::sim_audit::world_of(&db);
    let shelf = if cupboard::enabled() { cupboard::parse(&cupboard::CUPBOARD.get()) } else { vec![] };
    let mut bad: Vec<String> = vec![];
    for gate in [false, true] {
        println!("shops.recipe_year_gate {gate}:");
        let mut walked = 0;
        for q in &cat.quests {
            for o in &q.objectives {
                let Matcher::Consume { items } = &o.matcher else { continue };
                walked += 1;
                let y = q.min_year.max(1);
                let mut routes: Vec<String> = vec![];
                for i in items {
                    if y <= cupboard::CUPBOARD_MAX_YEAR.get() && shelf.iter().any(|l| &l.item == i && q.id == l.assignment) {
                        routes.push(format!("{i}: cupboard (Year <= {})", cupboard::CUPBOARD_MAX_YEAR.get()));
                    }
                    match w.cat.potions.get(i) {
                        Some(p) => {
                            let learned: Vec<String> = super::super::sim_audit::recipe_routes(&w, i)
                                .into_iter()
                                .filter(|r| {
                                    r == "known"
                                        || r.strip_prefix("Year ").and_then(|r| r.split(' ').next()).and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| n <= y)
                                        || (r.contains(" at ") && p.recipe_item.as_deref().is_some_and(|c| crate::inventory::recipe_year_refusal(Some(&w.cat), c, Some(y), gate).is_none()))
                                })
                                .collect();
                            let found = p.ingredients.iter().all(|(ing, _)| !super::super::sim_audit::sources(&w, ing).is_empty());
                            if !learned.is_empty() && found {
                                routes.push(format!("{i}: brew ({})", learned.join(", ")));
                            }
                            if let Some(c) = &p.recipe_item
                                && let Some(why) = crate::inventory::recipe_year_refusal(Some(&w.cat), c, Some(y), gate)
                            {
                                println!("  Year {y} {}: {c} refused ({why})", q.id);
                            }
                        }
                        None => {
                            let s = super::super::sim_audit::sources(&w, i);
                            if !s.is_empty() {
                                routes.push(format!("{i}: {}", s.join(", ")));
                            }
                        }
                    }
                }
                println!("Year {y} {}: {items:?} -> {}", q.id, if routes.is_empty() { "UNREACHABLE".into() } else { routes.join(" | ") });
                if routes.is_empty() {
                    bad.push(format!("gate {gate}: Year {y} {}: {items:?}", q.id));
                }
            }
        }
        assert!(walked >= 4, "the assignments' potion objectives ({walked})");
    }
    assert!(bad.is_empty(), "potion objectives a lone student can't meet with the recipe gate on: {bad:#?}");
}
