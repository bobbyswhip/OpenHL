//! rc124 (`scratch\notes\rc124-grow-supply-protocol.md`): a grower's pots in the economy sims, run the way
//! `plots::plant` / `plots::harvest` run them, instead of a fixed crop a step.
//!
//! Measured in play (rc122, `scratch\notes\rc122-grow-brew-trade-protocol.md`, every property default, the Room
//! closed): the one greenhouse potting table gives each character 3 pots; a herb seed grows in 600 s, gives 5 a harvest
//! and 3 harvests 600 s apart (`plots.seed_harvests`), so one seed is 15 units and 3 pots tended every 10 min give 45
//! units in 30 min. The code agrees: a harvest restarts the pot's regrowth at that moment, so a pot gives at most one
//! harvest a visit, and a ripe pot waits for its grower. A grower's crop is therefore 5 units a pot a visit while its
//! visits are at least the growth time apart.
//!
//! Before rc124 the sims gave a grower 8 units (3 Mallowsweet, 2 Knotgrass, 3 Dittany) for half a seed each game
//! half-hour (Stage E: 16 an hour, about half a pot tended every 30 min), and the launch world a quarter of that (rc78:
//! 3 table pots against a Room grower's 3 + 9, applied to the 16), 4 an hour: what a grower who tends once a 4-hour
//! session gets. Nobody chose those as tending rates. Seeds bought were never taken from the bag either, so they were
//! resold to the shop.
//!
//! The sims' grower now tends its pots once a step ([`super::sim_e::STEP_H`], every 30 min: twice an hour), plants the
//! next of [`CROPS`] in each pot it empties (a rotation, so the soil never tires), and replants a crop only while it
//! holds fewer than the cap of its product (bag and Exchange listings; the sims use `exchange.listed_free_units`, what
//! an account may always list), as a brewer holds `BREW_STOCK` of a potion.

use super::sim_e::Sim;
use crate::gathering::CraftCatalog;

/// The herbs the sims' growers have always planted (HL's greenhouse herbs, all Small: any pot takes them).
pub(super) const CROPS: [&str; 3] = ["Mallowsweet_Seed", "Knotgrass_Seed", "Dittany_Seed"];
/// HL's greenhouse potting table: 3 pots a character (`plots::Pots::table`; Herbology 75 adds a fourth).
pub(super) const TABLE_POTS: usize = 3;
/// The Room of Requirement plot a Room-open world's grower also works (rc78: 6 or 12 pots, 9 on average).
pub(super) const PLOT_POTS: usize = 9;

/// One herb: its HL `PlantDefinition` row through the catalog and the harvests a seed gives.
#[derive(Clone, Debug)]
pub(super) struct Crop {
    pub seed: String,
    pub plant: String,
    pub product: String,
    pub growth_s: i64,
    pub regrowth_s: i64,
    pub yield_qty: u32,
    pub harvests: u32,
}

impl Crop {
    /// `seed`'s crop; `harvests` overrides `plots.seed_harvests` for a herb that gives more than one (a sweep).
    pub(super) fn of(cat: &CraftCatalog, seed: &str, harvests: Option<u32>) -> Option<Crop> {
        let id = cat.seeds.get(seed)?;
        let p = cat.plants.get(id)?;
        let n = crate::plots::SEED_HARVESTS.get().0.of(id);
        let harvests = if n > 1 { harvests.unwrap_or(n).max(1) } else { n };
        Some(Crop { seed: seed.to_owned(), plant: id.clone(), product: p.product.clone(), growth_s: p.growth_s.max(1), regrowth_s: p.regrowth_s.max(1), yield_qty: p.yield_planted, harvests })
    }

    pub(super) fn all(cat: &CraftCatalog, harvests: Option<u32>) -> Vec<Crop> {
        CROPS.iter().map(|s| Crop::of(cat, s, harvests).unwrap_or_else(|| panic!("{s}: no HL plant"))).collect()
    }
}

/// A grower's craft tier (rc98, progression §7.1): Herbology 25 cuts growth times, 50 gives one more a harvest, a
/// master one harvest more a seed; Herbology 75's fourth table pot is a pot of the [`Bench`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Skill {
    pub time_mul: f32,
    pub bonus: u32,
    pub extra_harvests: u32,
}

impl Default for Skill {
    fn default() -> Self {
        Skill { time_mul: 1.0, bonus: 0, extra_harvests: 0 }
    }
}

#[derive(Clone, Debug, Default)]
struct Pot {
    /// The crop planted (or, when empty, the next one in turn).
    crop: usize,
    planted: bool,
    left: u32,
    qty: u32,
    ready_at: i64,
    /// The soil row (`plots::soil_slot`): the last crop and plantings of it in a row.
    soil: Option<(usize, u32)>,
}

/// A grower's pots.
#[derive(Clone, Debug, Default)]
pub(super) struct Bench {
    pots: Vec<Pot>,
}

impl Bench {
    /// Grows or shrinks to `n` pots (a new pot starts on the crop after the last pot's).
    pub(super) fn ensure(&mut self, n: usize, crops: usize) {
        while self.pots.len() < n {
            let crop = self.pots.len() % crops.max(1);
            self.pots.push(Pot { crop, ..Default::default() });
        }
        self.pots.truncate(n);
    }

    /// The harvests at a visit at `now`: each grown pot gives one (its regrowth starts now, as `plots::harvest`); a
    /// pot's last harvest empties it, its next crop the one after. (pot index, crop, units).
    pub(super) fn harvest(&mut self, crops: &[Crop], skill: Skill, now: i64) -> Vec<(usize, usize, u32)> {
        let mut out = vec![];
        for (i, p) in self.pots.iter_mut().enumerate() {
            if !p.planted || p.ready_at > now {
                continue;
            }
            out.push((i, p.crop, p.qty + skill.bonus));
            p.left = p.left.saturating_sub(1);
            if p.left > 0 {
                p.ready_at = now + timed(crops[p.crop].regrowth_s, skill);
            } else {
                p.planted = false;
                p.crop = (p.crop + 1) % crops.len();
            }
        }
        out
    }

    /// Plants each empty pot with the first crop, in turn from its next one, that `seed(crop)` finds a seed for
    /// (the yield after the soil rule, as `plots::plant`). Returns the crops planted.
    pub(super) fn plant(&mut self, crops: &[Crop], skill: Skill, now: i64, mut seed: impl FnMut(usize) -> bool) -> Vec<usize> {
        let soil = crate::plots::SOIL.get().0;
        let mut out = vec![];
        for p in self.pots.iter_mut().filter(|p| !p.planted) {
            let Some(k) = (0..crops.len()).map(|j| (p.crop + j) % crops.len()).find(|k| seed(*k)) else { continue };
            let c = &crops[k];
            let (qty, run) = soil.planting(p.soil.map(|(s, n)| (crops[s].plant.as_str(), n)), &c.plant, c.yield_qty);
            *p = Pot { crop: k, planted: true, left: c.harvests + skill.extra_harvests, qty, ready_at: now + timed(c.growth_s, skill), soil: Some((k, run)) };
            out.push(k);
        }
        out
    }
}

fn timed(s: i64, skill: Skill) -> i64 {
    ((s as f32 * skill.time_mul).round() as i64).max(1)
}

impl Sim {
    /// A grower's visit to its pots at `now`: the harvests go to its bag, then each empty pot is planted with a seed
    /// it carries or buys, for a crop of which it holds (bag and sell listings) fewer than `stock`. Returns the
    /// harvests (pot index, product, units) and the seeds bought.
    pub(super) fn tend(&mut self, b: usize, crops: &[Crop], skill: Skill, stock: u32, now: i64) -> (Vec<(usize, String, u32)>, Vec<String>) {
        let mut bench = std::mem::take(&mut self.bots[b].bench);
        let got: Vec<(usize, String, u32)> = bench.harvest(crops, skill, now).into_iter().map(|(i, c, q)| (i, crops[c].product.clone(), q)).collect();
        for (_, it, q) in &got {
            self.bots[b].inv.add(it, *q);
        }
        let account = self.bots[b].account;
        let mut bought = vec![];
        bench.plant(crops, skill, now, |k| {
            let c = &crops[k];
            let listed: u32 = self.market.mine(account).iter().filter(|o| o.item == c.product && o.side == shared::exchange::Side::Sell).map(|o| o.qty).sum();
            if self.bots[b].inv.qty(&c.product) + listed >= stock {
                return false;
            }
            if self.bots[b].inv.qty(&c.seed) == 0 {
                if self.buy_shop(b, &c.seed, 1) == 0 {
                    return false;
                }
                bought.push(c.seed.clone());
            }
            self.bots[b].inv.take(&c.seed, 1) == 1
        });
        self.bots[b].bench = bench;
        (got, bought)
    }
}

/// rc124: where the grown herbs go in the launch world (the Room-closed board, the sinks; seed 0), at 20 / 60 / 150
/// players, with the default grower and with every pot always planted (`grow_stock` unbounded: the pots' whole
/// crop): per herb a day, what growers made, brewers used, commissions took, the shops bought back, players bought
/// on the Exchange, what is left (bags and listings), the Exchange reference / median / shop price at each week's end;
/// and a grower's seeds against what its herbs earned. `GROW_PLAYERS` (20,60,150).
#[test]
#[ignore = "grow supply table: cargo test -p server grow_supply_table -- --ignored --nocapture"]
fn grow_supply_table() {
    let Some(db) = super::sim_e::game_db() else {
        println!("grow_supply_table: no HL data on this machine; skipped");
        return;
    };
    let players: Vec<usize> = std::env::var("GROW_PLAYERS").ok().map(|v| v.split(',').filter_map(|p| p.trim().parse().ok()).collect()).unwrap_or(vec![20, 60, 150]);
    let board = crate::quests::commissions::COMMISSIONS_ROOM_CLOSED.get();
    let path = |o: &super::sim_contraband::Out, item: &str, p: &str| o.flows.items.iter().filter(|((_, i), _)| i == item).filter_map(|(_, m)| m.get(p)).fold((0i64, 0i64), |a, v| (a.0 + v.0, a.1 + v.1));
    for (label, stock) in [("default grower", None), ("every pot always planted", Some(u32::MAX))] {
        println!("
### {label}
");
        println!("| players | herb | growers | made /day | a grower-day | brewed /day | commission /day | shop buy-back /day | Exchange bought /day | left at day 28 (bags + listed) | ref / median / shop g, weeks 1-4 |");
        println!("|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---|");
        let mut money = vec![];
        for &n in &players {
            let mut c = super::sim_launch::world_cfg(n, true, (1, 7), &board, true, 0);
            if let Some(g) = stock {
                c.grow_stock = g;
            }
            let o = super::sim_contraband::run(&c, &db);
            let days = o.days as f64;
            let growers = o.flows.bots.iter().filter(|((r, _), _)| r == "Grower").map(|(_, k)| *k).sum::<usize>() as f64;
            let mut seed_g = 0i64;
            let mut earned = 0i64;
            for seed in CROPS {
                let product = seed.replace("_Seed", "_Byproduct");
                let made = path(&o, &product, "made").0 as f64;
                let used = path(&o, &product, "used").0 as f64;
                let com = path(&o, &product, "commission");
                let shop = path(&o, &product, "shop_sell");
                let ex = path(&o, &product, "ex_buy").0 as f64;
                let held = path(&o, &product, "held").0;
                let w = o.crop_weeks.get(&product).cloned().unwrap_or_default();
                let listed = w.last().map_or(0, |r| r.3) as i64;
                let weeks: Vec<String> = w.iter().map(|r| format!("{}/{}/{}", r.0, r.1.map_or("-".into(), |m| m.to_string()), r.2)).collect();
                println!(
                    "| {n} | {} | {growers:.0} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} |",
                    product.trim_end_matches("_Byproduct"),
                    made / days,
                    made / days / growers.max(1.0),
                    used / days,
                    com.0 as f64 / days,
                    shop.0 as f64 / days,
                    ex / days,
                    held + listed,
                    weeks.join(" ")
                );
                // The growers' own: seeds bought, and the herbs' gold from shops, commissions, the Exchange and the crowd.
                for ((r, i), m) in &o.flows.items {
                    if r != "Grower" {
                        continue;
                    }
                    if i == seed {
                        seed_g += -m.get("shop_buy").map_or(0, |v| v.1);
                    }
                    if *i == product {
                        earned += ["shop_sell", "ex_sell", "commission", "crowd"].iter().filter_map(|p| m.get(p)).map(|v| v.1).sum::<i64>();
                    }
                }
            }
            money.push(format!("| {n} | {:.0} | {:.0} | {:.0} |", seed_g as f64 / days / growers.max(1.0), earned as f64 / days / growers.max(1.0), (earned - seed_g) as f64 / days / growers.max(1.0)));
        }
        println!("
| players | a grower's seeds g/day | its herbs earned g/day (shops, commissions, Exchange, crowd) | net g/day |
|---:|---:|---:|---:|
{}", money.join("
"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gathering::PlantRow;

    /// HL's rows for the three herbs as the rc122 session saw them (600 s, 5 a harvest) and Fluxweed (900 s, Large).
    fn cat() -> CraftCatalog {
        let mut cat = CraftCatalog::default();
        for (plant, growth) in [("Mallowsweet", 600), ("Knotgrass", 600), ("Dittany", 600), ("Fluxweed", 900)] {
            cat.plants.insert(plant.into(), PlantRow { id: plant.into(), product: format!("{plant}_Byproduct"), growth_s: growth, regrowth_s: growth, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
            cat.seeds.insert(format!("{plant}_Seed"), plant.into());
        }
        cat
    }

    /// Units an hour from `pots` pots visited every `every_s` over `hours` (planted at 0, the last visit at the end),
    /// seeds always to hand; and the seeds planted.
    fn rate(crops: &[Crop], pots: usize, every_s: i64, hours: i64) -> (f64, usize) {
        let mut bench = Bench::default();
        bench.ensure(pots, crops.len());
        let (mut units, mut seeds) = (0u32, 0usize);
        let mut t = 0;
        while t <= hours * 3600 {
            units += bench.harvest(crops, Skill::default(), t).iter().map(|h| h.2).sum::<u32>();
            seeds += bench.plant(crops, Skill::default(), t, |_| true).len();
            t += every_s;
        }
        (units as f64 / hours as f64, seeds)
    }

    /// rc124, the measured basis (rc122 in play: 3 pots, 600 s, 5 a harvest, 3 harvests a seed = 45 units in 30 min
    /// tended every 10 min). A pot gives one harvest a visit, so the crop is 5 a pot a visit up to one visit a growth
    /// time: tended every 10 min 90 an hour, every 30 min (the sims' default, once a step) 30, once a 4-hour session
    /// a day 15 a day; a seed is always 15 units.
    #[test]
    fn grower_rates_follow_the_pots() {
        let crops = Crop::all(&cat(), None);
        assert!(crops.iter().all(|c| c.harvests == 3 && c.yield_qty == 5 && c.growth_s == 600));
        let (h10, s10) = rate(&crops, TABLE_POTS, 600, 24);
        assert_eq!(h10, 90.0, "every 10 min");
        assert_eq!(s10, TABLE_POTS * 49, "a seed a pot every 3 visits (the last replanted at the end)");
        let (h30, _) = rate(&crops, TABLE_POTS, 1800, 24);
        assert_eq!(h30, 30.0, "every 30 min");
        // Once a session: one visit a day (24 h apart), 7 days.
        let (day, _) = rate(&crops, TABLE_POTS, 86_400, 24 * 7);
        assert_eq!(day * 24.0, 15.0, "once a day");
        // A Room-open world's grower: the table and a 9-pot plot, every 30 min.
        assert_eq!(rate(&crops, TABLE_POTS + PLOT_POTS, 1800, 24).0, 120.0);
        // Visits quicker than the growth time wait for it: Fluxweed's 900 s visited every 600 s ripens every 1,200 s.
        let flux = vec![Crop::of(&cat(), "Fluxweed_Seed", None).unwrap()];
        let mut bench = Bench::default();
        bench.ensure(1, 1);
        let at: Vec<i64> = (0..=6)
            .map(|v| v * 600)
            .filter(|t| {
                let got = !bench.harvest(&flux, Skill::default(), *t).is_empty();
                bench.plant(&flux, Skill::default(), *t, |_| true);
                got
            })
            .collect();
        assert_eq!(at, vec![1200, 2400, 3600]);
    }

    /// The rotation keeps the soil fresh; one crop in every pot tires it (`plots.soil`: 5, 4, 3, 2, 2 a harvest).
    #[test]
    fn rotation_keeps_the_soil_fresh() {
        let crops = Crop::all(&cat(), None);
        let mut bench = Bench::default();
        bench.ensure(TABLE_POTS, crops.len());
        let mut t = 0;
        let mut yields = vec![];
        for _ in 0..30 {
            yields.extend(bench.harvest(&crops, Skill::default(), t).into_iter().map(|h| h.2));
            bench.plant(&crops, Skill::default(), t, |_| true);
            t += 1800;
        }
        assert!(yields.iter().all(|q| *q == 5), "{yields:?}");
        // Only Dittany wanted: the same plant again and again.
        let mut bench = Bench::default();
        bench.ensure(1, crops.len());
        let mut per_seed = vec![];
        t = 0;
        for _ in 0..16 {
            let h = bench.harvest(&crops, Skill::default(), t);
            if let Some(h) = h.first() {
                per_seed.push(h.2);
            }
            bench.plant(&crops, Skill::default(), t, |k| crops[k].seed == "Dittany_Seed");
            t += 1800;
        }
        assert_eq!(per_seed, vec![5, 5, 5, 4, 4, 4, 3, 3, 3, 2, 2, 2, 2, 2, 2]);
    }

    /// No seed, no planting: a pot stays empty and tries the next crop.
    #[test]
    fn a_pot_without_a_seed_stays_empty() {
        let crops = Crop::all(&cat(), None);
        let mut bench = Bench::default();
        bench.ensure(TABLE_POTS, crops.len());
        assert!(bench.plant(&crops, Skill::default(), 0, |_| false).is_empty());
        assert_eq!(bench.plant(&crops, Skill::default(), 0, |k| k == 2), vec![2, 2, 2]);
        assert!(bench.harvest(&crops, Skill::default(), 599).is_empty());
        assert_eq!(bench.harvest(&crops, Skill::default(), 600).len(), 3);
    }

    /// HL's own rows (when the data is here): the crop an hour of every herb a seed gives several harvests of.
    #[test]
    fn hl_herb_rates() {
        let Some(db) = super::super::sim_e::game_db() else {
            println!("hl_herb_rates: no HL data on this machine; skipped");
            return;
        };
        let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let cat = CraftCatalog::load(&conn).expect("craft catalog");
        let crops = Crop::all(&cat, None);
        assert!(crops.iter().all(|c| c.harvests == 3 && c.yield_qty == 5 && c.growth_s == 600 && c.regrowth_s == 600), "{crops:?}");
        // A pot of each herb in fresh soil (the rotation): one harvest a visit, once it has regrown.
        println!("| seed | grow s | regrow s | a harvest | harvests | a pot, tended every 10 min /h | every 30 min /h | once a day /day |");
        println!("|---|---:|---:|---:|---:|---:|---:|---:|");
        let mut seeds: Vec<&String> = cat.seeds.keys().collect();
        seeds.sort();
        for s in seeds {
            let Some(c) = Crop::of(&cat, s, None) else { continue };
            let per_h = |every: i64| c.yield_qty as f64 * 3600.0 / ((c.regrowth_s + every - 1) / every * every) as f64;
            println!("| {s} | {} | {} | {} | {} | {:.1} | {:.1} | {} |", c.growth_s, c.regrowth_s, c.yield_qty, c.harvests, per_h(600), per_h(1800), c.yield_qty);
        }
    }
}
