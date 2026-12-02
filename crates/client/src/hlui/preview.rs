//! `openhl uipreview <vendor|inventory|hud|<widget>> [--screenshot <png>] [--size WxH]
//! [--tree <txt>]`: one HL screen in a window of its own over HL's loading art, with sample
//! data (no server, no world), screenshotted through its states and closed — the fast loop
//! for checking a screen against HL's look. `--tree` writes every spawned widget's computed
//! rectangle (the layout, as bevy_ui resolved it). A widget name previews that blueprint raw.

use std::path::PathBuf;

use anyhow::{Context, Result};
use bevy::{
    asset::AssetMetaCheck,
    prelude::*,
    render::view::screenshot::{Screenshot, save_to_disk},
    window::WindowResolution,
};
use shared::inventory::{ItemStack, VendorCatalog, VendorLine};

use super::{HlUi, build::HlName, vendor::HlUiBotCmd};

#[derive(Resource, Clone)]
struct Args {
    target: String,
    shot: Option<PathBuf>,
    tree: Option<PathBuf>,
}

#[derive(Resource, Default)]
struct Run {
    frame: u32,
    built_at: Option<u32>,
    step: usize,
    waited: u32,
}

pub fn main(args: impl Iterator<Item = String>) -> Result<()> {
    let args: Vec<String> = args.collect();
    let target = args.first().cloned().context("uipreview <vendor|inventory|hud|widget> [--screenshot png] [--size WxH] [--tree txt]")?;
    let val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let (w, h) = val("--size").and_then(|s| s.split_once('x').and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))).unwrap_or((1920, 1080));
    let a = Args { target, shot: val("--screenshot").map(PathBuf::from), tree: val("--tree").map(PathBuf::from) };
    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins
            .set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() })
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: "OpenHL UI preview".into(),
                    resolution: WindowResolution::new(w, h).with_scale_factor_override(1.0),
                    // `OPENHL_CAPTURE_DIR` set (an agent's background run): open unfocused at the bottom of
                    // the window stack, as the game's capture window does (play.rs `capture_window`).
                    focused: std::env::var_os("OPENHL_CAPTURE_DIR").is_none(),
                    window_level: if std::env::var_os("OPENHL_CAPTURE_DIR").is_some() { bevy::window::WindowLevel::AlwaysOnBottom } else { bevy::window::WindowLevel::Normal },
                    ..default()
                }),
                ..default()
            }),
    );
    configure(&mut app, &a)?;
    match app.run() {
        AppExit::Success => Ok(()),
        AppExit::Error(c) => anyhow::bail!("uipreview exited with {c}"),
    }
}

/// The screens `uipreview` builds with sample data (every other target previews a widget raw).
pub(crate) const SCREENS: [&str; 30] = [
    "vendor", "inventory", "hud", "map", "settings", "collections", "notify", "fieldguide", "spellsel", "trade", "owlpost", "exchange", "loom", "stall", "project", "letter", "plot", "vivarium", "decor", "pots",
    "pots4", "brew", "brew2", "brewpick", "seeds", "grown", "brewclass", "potsclass", "record", "pots5",
];

/// The greenhouse table / potion station previews ([`sample_station`]).
const STATIONS: [&str; 10] = ["pots", "pots4", "brew", "brew2", "brewpick", "seeds", "grown", "brewclass", "potsclass", "pots5"];

/// rc104: HL's potion recipes (`PotionDefinition`: ingredients, brew seconds), as the server sends them.
const RECIPES: [(&str, &[&str], u32); 7] = [
    ("Edurus", &["AshwinderEggs", "Wolf_Byproduct"], 30),
    ("Maxima", &["LeechJuice", "Spider_Fang"], 30),
    ("FelixFelicis", &["LacewingFlies", "Fluxweed_Byproduct"], 60),
    ("WoundCleaning", &["HorklumpJuice", "Dittany_Byproduct"], 15),
    ("AMFillPotion", &["LacewingFlies", "Fluxweed_Byproduct", "Dugbog_Pellet"], 60),
    ("AutoDamagePotion", &["LeechJuice", "Shrivelfig_Byproduct", "StenchOfTheDead"], 90),
    ("InvisibilityPotion", &["LeapingToadstool_Byproduct", "Knotgrass_Byproduct", "TrollMucus"], 60),
];

/// Everything `uipreview <target>` adds on top of the window and render plugins (`DefaultPlugins`):
/// split out so a headless test builds every screen's app (the UI-fix pass's regression test).
fn configure(app: &mut App, a: &Args) -> Result<()> {
    app.add_plugins(crate::ui_theme::UiThemePlugin)
        .insert_resource(ClearColor(Color::srgb(0.08, 0.08, 0.1)))
        .init_resource::<crate::camera::InputBlocked>()
        .init_resource::<Run>()
        .insert_resource(a.clone());
    match a.target.as_str() {
        t if SCREENS.contains(&t) => {
            // Economy Stage D: a trade in progress and an inbox (sample data, as the server sends them).
            if a.target == "trade" {
                app.insert_resource(sample_trade());
            }
            let trade_bag = (a.target == "trade").then(|| crate::inventory::PlayerInventory { items: TRADE_BAG.iter().map(|(id, qty)| ItemStack { id: (*id).into(), qty: *qty }).collect(), ..sample_inventory() });
            if a.target == "owlpost" {
                app.insert_resource(sample_mail());
            }
            // Economy Stage E: the Exchange counter (sample data, as the server sends it).
            if a.target == "exchange" {
                app.insert_resource(sample_exchange());
            }
            // Economy Stage F: the Enchanted Loom (sample data, as the server sends it).
            if a.target == "loom" {
                app.insert_resource(sample_loom());
            }
            // Guidance pass: the house project at the house chest, and a letter on the trade window.
            if a.target == "project" {
                app.insert_resource(sample_project());
                super::project::open();
            }
            // ror-decor pass: HL's conjuration HUD over a sample Room (the catalog is the install's).
            if a.target == "decor" {
                app.insert_resource(crate::ror::hud::sample_view());
                app.add_systems(Startup, |mut h: ResMut<crate::ror::hud::DecorHud>| h.open = true);
            }
            if a.target == "letter" {
                app.insert_resource(super::trade::LetterDraft {
                    to: Some("Bea Hartley".into()),
                    text: "Thanks for the fangs: here's the Wiggenweld I owe you.".into(),
                    parcel: shared::trade::Offer { items: vec![ItemStack { id: "WoundCleaning".into(), qty: 2 }], gold: 10 },
                });
            }
            if a.target == "collections" {
                let mut p = crate::collect::progress::Progress::default();
                for (i, k) in ["field_guide_page", "field_guide_page", "moth_painting", "demiguise_statue", "balloon", "balloon", "balloon"].iter().enumerate() {
                    p.found.insert(format!("obj{i}"), crate::collect::progress::FoundEntry { kind: (*k).into(), name: None });
                }
                app.insert_resource(p);
            }
            if a.target == "map" {
                let (points, discovery) = sample_floo()?;
                app.add_message::<crate::floo::travel::FlooTravelRequest>()
                    .insert_resource(points)
                    .insert_resource(discovery)
                    .insert_resource({
                        let mut m = crate::floo::map_ui::MapState::default();
                        m.open = true;
                        m
                    });
            }
            if a.target == "fieldguide" {
                app.insert_resource(super::fieldguide::HlFieldGuide::opened());
            }
            // rc105: the school record page (`[`, HL's field-guide quest page): a graduate's exam grades and timetable.
            if a.target == "record" {
                app.insert_resource(sample_record());
            }
            if a.target == "spellsel" {
                use shared::combat::Spell as S;
                let mut lo = crate::net::combat::ClientLoadout::default();
                lo.sets[0] = [S::Levioso as u8, S::Accio as u8, S::Depulso as u8, S::Incendio as u8];
                lo.sets[1] = [S::Stupefy as u8, S::Expelliarmus as u8, 0, 0];
                // Gated: the first eight learned, two seen in class, the rest unknown.
                let mut sync = shared::school::SchoolSync { gated: true, ..default() };
                sync.spells = shared::combat::DEFAULT_ORDER[..8].iter().map(|s| shared::school::spell_key(*s).to_owned()).collect();
                sync.introduced = shared::combat::DEFAULT_ORDER[8..10].iter().map(|s| shared::school::spell_key(*s).to_owned()).collect();
                app.insert_resource(lo).insert_resource(crate::school::SchoolView { sync: Some(sync), ..default() });
                app.add_systems(Startup, |mut s: ResMut<super::spellsel::HlSpellSel>| s.open = true);
            }
            app.add_plugins(super::HlScreensPlugin)
                .init_resource::<crate::inventory::LastFeedback>()
                .insert_resource(trade_bag.unwrap_or_else(sample_inventory))
                // Economy Stage G: a player's Market Day stall on HL's vendor screen (sample data, as the server sends it).
                .insert_resource(if a.target == "stall" { sample_stall() } else { sample_browser() });
            // UI-fix pass: the Room of Requirement plot on HL's potting screen, and HL's Vivarium screen
            // (the gathering screens, registered as `GatheringClientPlugin` does, sample data).
            // rc99: a greenhouse table at Herbology 50 (three pots growing, the fourth locked) / 75 (four), a potion
            // station at Potioneering 60 (one brew, the second cauldron locked) / 100 (two).
            // rc104: the recipe page through every HL recipe, a seed grid, a grown plant, and a class (lesson) job alone.
            let station = STATIONS.contains(&a.target.as_str());
            if a.target == "plot" || a.target == "vivarium" || station {
                use crate::gathering::{GatherInput, hl_screen, ui::CraftPanel, vivarium_screen};
                let mut panel = CraftPanel::default();
                if a.target == "plot" {
                    panel.set(Some((shared::gathering::ROR_PLOT_STATION, shared::gathering::StationKind::Potting)));
                }
                let craft = if station {
                    let (view, kind, skills) = sample_station(&a.target);
                    panel.set(Some((SAMPLE_STATION, kind)));
                    app.insert_resource(super::loom::CraftsView { sync: Some(shared::crafts::CraftsSync { ok: true, skills, ..Default::default() }), ..Default::default() });
                    view
                } else {
                    sample_craft()
                };
                if station {
                    app.insert_resource(station_inventory());
                }
                app.insert_resource(panel).insert_resource(craft).add_message::<GatherInput>();
                hl_screen::register(app);
                vivarium_screen::register(app);
                if a.target == "vivarium" {
                    app.add_systems(Startup, |mut v: ResMut<vivarium_screen::VivariumScreen>| v.open = true);
                }
            }
        }
        // Social pass: player name plates (house crest and colour, a title, the Dark marker).
        "plate" => {
            app.add_plugins(super::HlUiPlugin).add_systems(Update, plate_preview);
        }
        _ => {
            app.add_plugins(super::HlUiPlugin);
        }
    }
    app.add_message::<super::notify::HlNotify>().add_systems(Startup, setup).add_systems(Update, (backdrop, drive).chain());
    Ok(())
}

/// The real Floo points (unfiltered: no world is streamed here), every other one discovered.
fn sample_floo() -> Result<(crate::floo::FlooPoints, crate::floo::discovery::Discovery)> {
    let install = hlassets::locate::find_install()?;
    let rows = hlassets::gamedb::GameDb::open(&install)?.fast_travel_rows()?;
    let all = [(Vec3::splat(-1e6), Vec3::splat(1e6))];
    let points = crate::floo::data::points_from_rows(rows, [354430.0, -443246.0, -83000.0], &all, 0.0);
    let mut d = crate::floo::discovery::Discovery::default();
    for (i, p) in points.iter().enumerate() {
        if i % 2 == 0 {
            d.points.insert(p.name.clone());
        }
    }
    Ok((crate::floo::FlooPoints(points), d))
}

fn sample_inventory() -> crate::inventory::PlayerInventory {
    crate::inventory::PlayerInventory {
        money: 1405,
        items: vec![
            ItemStack { id: "Back_001_Common".into(), qty: 1 },
            ItemStack { id: "Head_004_Rare".into(), qty: 1 },
            ItemStack { id: "WoundCleaning".into(), qty: 3 },
            ItemStack { id: "Moonstone".into(), qty: 12 },
            ItemStack { id: "Maxima".into(), qty: 2 },
        ],
        equipped: [Some("Head_002_Common".into()), None, None, Some("Back_003_Rare".into()), None, Some("Outfit_001_Common".into())],
        gear: vec![],
    }
}

/// rc104: what a crafter carries to a station: seeds for the grid, some recipes' ingredients (others short).
fn station_inventory() -> crate::inventory::PlayerInventory {
    let items = [("Dittany_Seed", 4), ("Mandrake_Seed", 2), ("Fluxweed_Seed", 1), ("AshwinderEggs", 3), ("Wolf_Byproduct", 2), ("HorklumpJuice", 5), ("Dittany_Byproduct", 8), ("LacewingFlies", 1)];
    crate::inventory::PlayerInventory { items: items.iter().map(|(id, qty)| ItemStack { id: (*id).into(), qty: *qty }).collect(), ..sample_inventory() }
}

/// rc105: the record page's rows as `school::ui` writes them for a graduate (title, exam grades, timetable, exams).
fn sample_record() -> crate::school::ui::SchoolUi {
    use shared::school::{SchoolSync, Subject, SubjectStanding};
    let grades = [(Subject::Astronomy, "A", "P"), (Subject::Charms, "O", "O"), (Subject::Dada, "O", "O"), (Subject::Herbology, "O", "A"), (Subject::History, "E", "O"), (Subject::Potions, "O", "O"), (Subject::Transfiguration, "E", "E")];
    let standing = |subject: Subject, year: u8, grade: &str| SubjectStanding { subject, year, kp: 1000, lessons: 12, grade: grade.into() };
    let sync = SchoolSync { year: 7, graduated: true, subjects: grades.iter().flat_map(|(s, owl, newt)| [standing(*s, 5, owl), standing(*s, 7, newt)]).collect(), ..default() };
    let timetable = ["1 10:00–10:30  Herbology  · Greenhouses · Professor Garlick", "2 10:00–10:30  History of Magic  · History of Magic Classroom · Professor Binns", "3 11:00–11:30  Astronomy  · Astronomy Classroom · Professor Sinistra"];
    let mut ui = crate::school::ui::SchoolUi::default();
    ui.panel = std::iter::once("Year 7 timetable — Mon–Fri".to_owned()).chain(crate::school::ui::exam_grades(&sync)).chain(timetable.iter().map(|r| (*r).to_owned())).collect();
    ui
}

fn sample_loom() -> super::loom::CraftsView {
    use shared::crafts::{Craft, CraftsSync, GearRef, LoomCost, LoomPiece, SkillInfo};
    use shared::inventory::Rarity;
    let cost = |items: &[(&str, u32, u32)], gold: u32, needs_master: bool| Some(LoomCost { items: items.iter().map(|(i, n, h)| ((*i).into(), *n, *h)).collect(), gold, needs_master });
    let sync = CraftsSync {
        ok: false,
        text: "missing 1 x Diricawl_Byproduct".into(),
        skills: Craft::ALL.iter().map(|c| SkillInfo { craft: *c, points: 40, cap: 50, mastered: *c == Craft::Enchanting, unlocked: false }).collect(),
        loom: Some(vec![
            LoomPiece {
                gear: GearRef::Worn(5),
                id: "Outfit_001_Rare".into(),
                rarity: Rarity::Rare,
                off: 2,
                def: 0,
                trait_id: None,
                bound: true,
                next_off: cost(&[("Diricawl_Byproduct", 1, 0), ("Jobberknoll_Byproduct", 2, 3), ("Moonstone", 10, 24)], 10, false),
                next_def: cost(&[("Mooncalf_Byproduct", 1, 4), ("Moonstone", 2, 24)], 10, false),
            },
            LoomPiece { gear: GearRef::Inst(7), id: "Back_003_Rare".into(), rarity: Rarity::Rare, off: 3, def: 3, trait_id: Some("Gear_Armor_Troll_1".into()), bound: true, next_off: None, next_def: None },
            LoomPiece {
                gear: GearRef::Carried("Head_002_Epic".into()),
                id: "Head_002_Epic".into(),
                rarity: Rarity::Epic,
                off: 0,
                def: 0,
                trait_id: None,
                bound: false,
                next_off: cost(&[("Jobberknoll_Byproduct", 2, 3), ("Moonstone", 2, 24)], 25, false),
                next_def: cost(&[("Mooncalf_Byproduct", 2, 4), ("Moonstone", 2, 24)], 25, false),
            },
        ]),
        ..Default::default()
    };
    super::loom::CraftsView { sync: Some(sync), open: true, at: 1.0 }
}

fn sample_exchange() -> super::exchange::ExchangeView {
    use shared::exchange::{ExchangeSync, Level, OrderEntry, Quote, Side};
    let q = |item: &str, ask: Option<(u32, u32)>, bid: Option<(u32, u32)>, last: Option<u32>, band: (u32, u32)| Quote { item: item.into(), ask, bid, last, volume_24h: 12, median_7d: last, band };
    let sync = ExchangeSync {
        ok: true,
        at_counter: true,
        tax_permille: 50,
        event: "Troll Season".into(),
        quotes: vec![
            q("Maxima", Some((52, 6)), Some((45, 3)), Some(50), (15, 240)),
            q("WoundCleaning", Some((18, 20)), Some((14, 8)), Some(17), (5, 80)),
            q("LeechJuice", Some((24, 40)), None, Some(25), (7, 120)),
            q("Mallowsweet_Byproduct", None, Some((15, 10)), None, (5, 80)),
        ],
        mine: vec![OrderEntry { id: 41, side: Side::Sell, item: "Maxima".into(), price: 55, qty: 4, filled: 2, expires_at: 0 }, OrderEntry { id: 42, side: Side::Buy, item: "LeechJuice".into(), price: 22, qty: 10, filled: 0, expires_at: 0 }],
        book: Some(("Maxima".into(), vec![Level { price: 52, qty: 6 }, Level { price: 55, qty: 4 }], vec![Level { price: 45, qty: 3 }])),
        ..Default::default()
    };
    super::exchange::ExchangeView { sync: Some(sync), open: true, ..Default::default() }
}

/// Guidance pass: a house project mid-term, as the server's `CraftsSync` carries it.
/// The Room of Requirement plot (6 pots, two growing, one ready) and a Vivarium with three beasts.
fn sample_craft() -> crate::gathering::CraftView {
    use shared::gathering::{CraftJob, CraftSync, JobKind, OwnedBeast, PlantInfo, PlotInfo, ROR_PLOT_STATION, VivariumInfo};
    let now = 1_800_000_000;
    let job = |slot: &str, item: &str, started: i64, ready_at: i64, left: i32| CraftJob { station: ROR_PLOT_STATION, kind: JobKind::Grow, item: item.into(), qty: 1, started, ready_at, left, fertilised: false, slot: slot.into() };
    let plant = |seed: &str, product: &str, grow_s: u32, size: u8| PlantInfo { seed: seed.into(), product: product.into(), grow_s, yield_qty: 1, size };
    let beast = |id: i64, species: &str, biome: &str| OwnedBeast { id, species: species.into(), variant: 0, captured_at: now - 86_400, byproduct_at: now + 600, fed_until: now + 600, brushed_until: now - 1, biome: biome.into() };
    let sync = CraftSync {
        server_unix: now,
        jobs: vec![job("0", "Mandrake_Byproduct", now - 300, now + 900, 2), job("1", "Dittany_Byproduct", now - 1200, now - 5, 1)],
        plants: vec![plant("Mandrake_Seed", "Mandrake_Byproduct", 1200, 0), plant("Dittany_Seed", "Dittany_Byproduct", 900, 0), plant("ChineseChompingCabbage_Seed", "ChineseChompingCabbage_Byproduct", 1800, 1)],
        beasts: vec![beast(1, "Mooncalf", "Forest_Biome"), beast(2, "Puffskein", "Forest_Biome"), beast(3, "Graphorn", "Grasslands_Biome")],
        plot: PlotInfo { tier: 1, paid_until: now + 5 * 86_400, pots: [4, 2, 0], rent: vec![(1, 2, 30), (2, 4, 60)], harvests: vec![("Mandrake_Byproduct".into(), 3), ("Dittany_Byproduct".into(), 3)] },
        vivarium: VivariumInfo { needs: true, licence: false, dung: 2, pens: vec![("Forest_Biome".into(), 1, 2), ("Grasslands_Biome".into(), 1, 1)], licence_above: 4 },
        ..Default::default()
    };
    crate::gathering::CraftView { sync, synced_at: 1.0, last: None }
}

const SAMPLE_STATION: u64 = 7;

/// rc99: a greenhouse table or potion station with rc98's tier slots (see `configure`).
fn sample_station(target: &str) -> (crate::gathering::CraftView, shared::gathering::StationKind, Vec<shared::crafts::SkillInfo>) {
    use shared::crafts::{Craft, SkillInfo};
    use shared::gathering::{CraftJob, CraftSync, JobKind, PlantInfo, RecipeInfo, StationKind};
    let now = 1_800_000_000;
    let job = |kind: JobKind, slot: &str, item: &str, qty: u32, ready_in: i64| CraftJob { station: SAMPLE_STATION, kind, item: item.into(), qty, started: now - 60, ready_at: now + ready_in, left: -1, fertilised: false, slot: slot.into() };
    let (kind, craft, points, jobs) = match target {
        "pots" => (StationKind::Potting, Craft::Herbology, 50, vec![job(JobKind::Grow, "0", "Dittany_Byproduct", 6, 240), job(JobKind::Grow, "1", "Mandrake_Byproduct", 3, 420), job(JobKind::Grow, "2", "ChompingCabbage_Byproduct", 3, 545)]),
        "pots4" => (
            StationKind::Potting,
            Craft::Herbology,
            75,
            vec![job(JobKind::Grow, "0", "Dittany_Byproduct", 6, 240), job(JobKind::Grow, "1", "Mandrake_Byproduct", 3, 420), job(JobKind::Grow, "2", "ChompingCabbage_Byproduct", 3, 545), job(JobKind::Grow, "3", "Dittany_Byproduct", 6, 590)],
        ),
        "brew" => (StationKind::Brewing, Craft::Potioneering, 60, vec![job(JobKind::Brew, "", "WoundCleaning", 2, 14)]),
        // rc104: a free cauldron (the recipe page), a Dittany pot growing beside free pots (the seed grid), a ready one.
        "brewpick" => (StationKind::Brewing, Craft::Potioneering, 60, vec![]),
        "seeds" => (StationKind::Potting, Craft::Herbology, 50, vec![job(JobKind::Grow, "0", "Dittany_Byproduct", 6, 240)]),
        "grown" => (StationKind::Potting, Craft::Herbology, 50, vec![job(JobKind::Grow, "0", "Dittany_Byproduct", 6, -5), job(JobKind::Grow, "1", "Mandrake_Byproduct", 3, 420)]),
        // rc104: a lesson practical's class job alone (`brew:<id>:class`, `pot:<id>:class`): the student's own slots free.
        "brewclass" => (StationKind::Brewing, Craft::Potioneering, 60, vec![job(JobKind::Brew, "class", "WoundCleaning", 1, 30)]),
        "potsclass" => (StationKind::Potting, Craft::Herbology, 50, vec![job(JobKind::Grow, "class", "Dittany_Byproduct", 5, 40)]),
        // rc105: the most a bar holds: four pots at Herbology 75 and a lesson's class pot (five slots).
        "pots5" => (
            StationKind::Potting,
            Craft::Herbology,
            75,
            vec![
                job(JobKind::Grow, "0", "Dittany_Byproduct", 6, 535),
                job(JobKind::Grow, "1", "Mandrake_Byproduct", 3, 600),
                job(JobKind::Grow, "2", "ChompingCabbage_Byproduct", 3, 545),
                job(JobKind::Grow, "3", "Dittany_Byproduct", 6, 590),
                job(JobKind::Grow, "class", "Dittany_Byproduct", 5, 25),
            ]
            .into_iter()
            .map(|j| CraftJob { left: if j.slot == "class" { 0 } else { 2 }, ..j })
            .collect(),
        ),
        _ => (StationKind::Brewing, Craft::Potioneering, 100, vec![job(JobKind::Brew, "", "WoundCleaning", 3, 14), job(JobKind::Brew, "2", "Edurus", 1, 52)]),
    };
    let plant = |seed: &str, product: &str, grow_s: u32, size: u8| PlantInfo { seed: seed.into(), product: product.into(), grow_s, yield_qty: 5, size };
    let recipe = |(potion, ingredients, brew_s): (&str, &[&str], u32)| RecipeInfo { potion: potion.into(), ingredients: ingredients.iter().map(|i| ItemStack { id: (*i).into(), qty: 1 }).collect(), brew_s, yield_qty: 1 };
    let sync = CraftSync {
        server_unix: now,
        jobs,
        recipes: RECIPES.into_iter().map(recipe).collect(),
        plants: vec![
            plant("Dittany_Seed", "Dittany_Byproduct", 600, 0),
            plant("Mandrake_Seed", "Mandrake_Byproduct", 600, 0),
            plant("Fluxweed_Seed", "Fluxweed_Byproduct", 900, 2),
            plant("ChompingCabbage_Seed", "ChompingCabbage_Byproduct", 720, 1),
        ],
        ..Default::default()
    };
    let skills = Craft::ALL.iter().map(|c| SkillInfo { craft: *c, points: if *c == craft { points } else { 0 }, cap: 100, mastered: *c == craft, unlocked: *c == craft }).collect();
    (crate::gathering::CraftView { sync, synced_at: 1.0, last: None }, kind, skills)
}

fn sample_project() -> super::loom::CraftsView {
    let project = shared::crafts::ProjectInfo {
        term: 7,
        house: shared::appearance::House::Hufflepuff,
        id: "greenhouses".into(),
        title: "Restore the Greenhouses".into(),
        needs: vec![("Dittany_Byproduct".into(), 400, 312), ("Mandrake_Byproduct".into(), 60, 14), ("Fertiliser".into(), 50, 50)],
        done: false,
        mine: 36,
        hp_week: 7,
        hp_week_cap: 60,
    };
    super::loom::CraftsView { sync: Some(shared::crafts::CraftsSync { ok: true, project: Some(project), ..Default::default() }), ..Default::default() }
}

fn sample_trade() -> super::trade::TradeView {
    super::trade::TradeView { sync: trade_state("accepted"), ..Default::default() }
}

/// What a trader carries in the trade preview (a full offer's eight stacks and more).
const TRADE_BAG: [(&str, u32); 14] = [
    ("WoundCleaning", 3),
    ("Moonstone", 12),
    ("Maxima", 2),
    ("Edurus", 4),
    ("FelixFelicis", 1),
    ("InvisibilityPotion", 2),
    ("AutoDamagePotion", 3),
    ("LeechJuice", 6),
    ("Spider_Fang", 9),
    ("Fluxweed_Byproduct", 5),
    ("Mandrake_Byproduct", 2),
    ("Back_001_Common", 1),
    ("Head_004_Rare", 1),
    ("Back_003_Rare", 1),
];

/// The trade preview's states (`tradestate:<name>` steps), as the server sends them.
fn trade_state(name: &str) -> shared::trade::TradeSync {
    use shared::trade::{Offer, TradePhase, TradeSync};
    let st = |id: &str, qty| ItemStack { id: id.into(), qty };
    let one = (Offer { items: vec![st("WoundCleaning", 2)], gold: 0 }, Offer { items: vec![st("Maxima", 1)], gold: 0 });
    // Eight stacks a side (the most), galleons, and names long enough to be cut.
    let full = (
        Offer { items: TRADE_BAG[..8].iter().map(|(id, q)| st(id, (*q).min(3))).collect(), gold: 150 },
        Offer {
            items: vec![
                st("Ashwinder_Eggs_From_The_Forbidden_Forest_Edge", 4),
                st("TrollMucus", 2),
                st("Back_002_Rare", 1),
                st("Knotgrass_Byproduct", 10),
                st("LeapingToadstool_Byproduct", 6),
                st("StenchOfTheDead", 1),
                st("Shrivelfig_Byproduct", 3),
                st("Dugbog_Pellet", 2),
            ],
            gold: 2000,
        },
    );
    let (offers, phase, accepted, confirmed, freeze_ms, reason) = match name {
        "empty" => ((Offer::default(), Offer::default()), TradePhase::Open, (false, false), (false, false), 0, ""),
        "one" => (one, TradePhase::Open, (false, false), (false, false), 0, ""),
        "notice" => (one, TradePhase::Open, (false, false), (false, false), 0, "galleons can be traded after 5 hours of play (0.5 h so far); goods can be traded now"),
        "full" => (full, TradePhase::Open, (false, false), (false, false), 0, ""),
        "accepted" => (full, TradePhase::Open, (false, true), (false, false), 0, ""),
        "frozen" => (full, TradePhase::Locked, (true, true), (false, false), 3000, ""),
        "confirm" => (full, TradePhase::Locked, (true, true), (false, true), 0, ""),
        _ => (one, TradePhase::Open, (false, false), (false, false), 0, ""),
    };
    TradeSync { phase, partner: "Bea Hartley".into(), mine: offers.0, theirs: offers.1, accepted, confirmed, freeze_ms, reason: reason.into() }
}

fn sample_mail() -> super::owlpost::MailView {
    use shared::trade::{MailEntry, MailList};
    let letters = vec![
        MailEntry { id: 1, from: "Bea Hartley".into(), text: "The fangs for your Maxima, as promised. Pay the owl and they are yours.".into(), items: vec![ItemStack { id: "Moonstone".into(), qty: 6 }], gold: 0, cod: 30, kind: "letter".into(), delivered_at: 0, expires_at: 0 },
        MailEntry { id: 2, from: "Ada Pemberton".into(), text: "Thank you for the Wiggenweld. Here is your share.".into(), items: vec![], gold: 25, cod: 0, kind: "letter".into(), delivered_at: 0, expires_at: 0 },
        MailEntry { id: 3, from: "Cyril Moss".into(), text: "See you at the Three Broomsticks on Saturday.".into(), items: vec![], gold: 0, cod: 0, kind: "letter".into(), delivered_at: 0, expires_at: 0 },
    ];
    super::owlpost::MailView { list: Some(MailList { ok: true, reason: String::new(), letters, at_post: true }), open: true, ..Default::default() }
}

fn sample_stall() -> crate::inventory::VendorBrowser {
    let lines = [("Maxima", 44, 6), ("WoundCleaning", 18, 10), ("Mallowsweet_Byproduct", 14, 25), ("Dittany_Byproduct", 9, 30), ("Back_002_Rare", 35, 1)]
        .iter()
        .map(|(id, price, stock)| VendorLine { item_id: (*id).into(), price: *price, stock: *stock })
        .collect();
    let id = super::stall::vendor_id("Ada");
    crate::inventory::VendorBrowser {
        vendors: vec![(id.clone(), "Ada's stall".into())],
        requested: true,
        open: Some(id.clone()),
        catalog: Some(VendorCatalog { vendor_id: id, lines, ok: true, reason: String::new() }),
        refused: None,
    }
}

fn sample_browser() -> crate::inventory::VendorBrowser {
    let lines = ["Back_001_Common", "Back_002_Rare", "Head_004_Rare", "Hand_003_Epic", "WoundCleaning", "Maxima", "Moonstone", "Dittany_Byproduct", "Mallowsweet_Byproduct"]
        .iter()
        .enumerate()
        .map(|(i, id)| VendorLine { item_id: (*id).into(), price: 50 + 75 * i as u32, stock: 1 })
        .collect();
    crate::inventory::VendorBrowser {
        vendors: vec![("AugustusHill".into(), "Augustus Hill".into()), ("Arn".into(), "Arn".into())],
        requested: true,
        open: Some("AugustusHill".into()),
        catalog: Some(VendorCatalog { vendor_id: "AugustusHill".into(), lines, ok: true, reason: String::new() }),
        refused: None,
    }
}

/// `uipreview plate`: three players' plates as other clients draw them (sample nameplates, as the
/// server replicates them): a Hufflepuff mentor, a Dark Slytherin duellist, an unsorted student.
fn plate_preview(mut commands: Commands, mut ui: ResMut<HlUi>, theme: Res<crate::ui_theme::UiTheme>, mut built: Local<Vec<(super::HlInstance, &'static str, shared::groups::Nameplate, bool)>>) {
    use shared::{appearance::House, groups::Nameplate};
    ui.request(super::combat::PLATE);
    if built.is_empty() && theme.settled() && ui.ready(super::combat::PLATE).is_some() {
        let row = commands
            .spawn(Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: percent(40.0), justify_content: JustifyContent::SpaceEvenly, ..default() })
            .id();
        let samples = [
            ("Ada Hartley", Nameplate { house: Some(House::Hufflepuff), title: "Mentor".into(), dark: false, cl: 31, group: 1 }),
            ("Ben Ollerton", Nameplate { house: Some(House::Slytherin), title: "Crossed Wands Duellist".into(), dark: true, cl: 27, group: 0 }),
            ("Cora Finch", Nameplate { house: None, title: String::new(), dark: false, cl: 2, group: 0 }),
        ];
        for (name, plate) in samples {
            if let Some((_, inst)) = super::spawn_widget(&mut commands, &ui, &theme, super::combat::PLATE, Some(row), None, 1.5, 1.0) {
                for hide in ["CreaturePanel", "HealthBorder", "npcStatusBorder", "Border_GenderColor", "Border_AlbinoColour"] {
                    if let Some(e) = inst.get(hide) {
                        super::build::set_shown(&mut commands, e, false);
                    }
                }
                built.push((inst, name, plate, false));
            }
        }
    }
    for (inst, name, plate, done) in built.iter_mut().filter(|b| !b.3) {
        *done = super::combat::apply_plate(&mut commands, &mut ui, inst, name, plate);
    }
}

fn setup(mut commands: Commands, args: Res<Args>, bot: Option<ResMut<super::vendor::HlUiBot>>) {
    commands.spawn(Camera2d);
    if args.target == "hud" {
        // A stand-in local player: 70 % health, half mana, Ancient Magic 3/5 charged, one
        // spell on cooldown.
        let mut cd = shared::combat::Cooldowns::default();
        cd.spell_ready[shared::combat::Spell::Incendio.index()] = 10_000;
        commands.spawn((
            crate::camera::LocalPlayer,
            shared::combat::Vitals { hp: shared::combat::MAX_HEALTH.get() * 0.7, mana: 5.0, ancient: shared::combat::ANCIENT_MAX * 0.62 },
            cd,
            shared::combat::CombatState::default(),
        ));
    }
    if let Some(mut bot) = bot {
        match args.target.as_str() {
            "vendor" => bot.0.push(HlUiBotCmd::Vendor { id: "AugustusHill".into(), sell: false }),
            "stall" => bot.0.push(HlUiBotCmd::Vendor { id: super::stall::vendor_id("Ada"), sell: false }),
            "inventory" => bot.0.push(HlUiBotCmd::Inventory),
            _ => {}
        }
    }
}

#[derive(Component)]
struct Backdrop;

/// HL's loading art behind the screen (a stand-in for the game world).
fn backdrop(mut commands: Commands, theme: Res<crate::ui_theme::UiTheme>, q: Query<(), With<Backdrop>>) {
    if !q.is_empty() || !theme.settled() {
        return;
    }
    let mut e = commands.spawn((Backdrop, Node { position_type: PositionType::Absolute, width: percent(100), height: percent(100), ..default() }, GlobalZIndex(-10)));
    if let Some(img) = theme.image("loading_art") {
        e.insert(ImageNode { color: Color::srgb(0.75, 0.75, 0.75), image_mode: NodeImageMode::Stretch, ..ImageNode::new(img) });
    }
}

fn drive(
    mut commands: Commands,
    args: Res<Args>,
    mut run: ResMut<Run>,
    mut ui: ResMut<HlUi>,
    theme: Res<crate::ui_theme::UiTheme>,
    insts: Query<&super::HlInstance>,
    vendor: Option<ResMut<super::vendor::HlVendorUi>>,
    inv_ui: Option<ResMut<super::inventory::HlInventoryUi>>,
    map_ui: Option<ResMut<super::map::HlMapUi>>,
    mut m3: Option<ResMut<super::map3d::Map3d>>,
    settings_ui: Option<ResMut<super::settings::HlSettingsUi>>,
    col_ui: Option<ResMut<super::collections::HlCollectionsUi>>,
    nodes: DumpNodes,
    roots: Query<Entity, (With<Node>, Without<ChildOf>)>,
    mut notes: MessageWriter<super::notify::HlNotify>,
    mut exit: MessageWriter<AppExit>,
) {
    run.frame += 1;
    let mut settings_ui = settings_ui;
    let mut col_ui = col_ui;
    if args.target == "collections"
        && let Some(c) = col_ui.as_deref_mut()
        && !c.open
    {
        c.open = true;
    }
    if args.target == "settings"
        && let Some(s) = settings_ui.as_deref_mut()
        && !s.open
    {
        s.open = true;
    }
    // (RC59 left "loom" out of this list: its preview also requested a widget named "loom".)
    let raw = !(SCREENS.contains(&args.target.as_str()) || args.target == "plate");
    if raw {
        ui.request(&args.target);
        if insts.is_empty() && theme.settled() && ui.ready(&args.target).is_some() {
            // `OPENHL_UIPREVIEW_SET="Widget=text;..."` (+ `OPENHL_UIPREVIEW_PLAY=<anim>`): the widget
            // hosted as the quest HUD hosts its toasts (centred, 8 % down), with those strings and
            // that animation (e.g. a long challenge name on `UI_BP_ChallengeComplete`).
            let set = std::env::var("OPENHL_UIPREVIEW_SET").ok();
            let host = set.as_ref().map(|_| {
                commands
                    .spawn(Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), justify_content: JustifyContent::Center, ..default() })
                    .id()
            });
            let node = host.map(|_| Node { margin: UiRect::top(percent(8.0)), ..default() });
            if let Some((h, inst)) = super::spawn_widget(&mut commands, &ui, &theme, &args.target, host, node, 1.0, 1.0) {
                for (w, t) in set.iter().flat_map(|s| s.split(';')).filter_map(|kv| kv.split_once('=')) {
                    if let Some(e) = inst.get(w) {
                        super::build::set_text(&mut commands, e, t.to_owned());
                    }
                }
                if let Ok(anim) = std::env::var("OPENHL_UIPREVIEW_PLAY") {
                    commands.entity(h).queue(move |mut ew: EntityWorldMut| {
                        if let Some(mut p) = ew.get_mut::<super::anim::HlAnimPlayer>() {
                            p.play(&inst, &anim, false);
                        }
                    });
                }
            }
        }
    }
    // Notifications build on demand: start the steps once the theme is in.
    if args.target == "notify" && run.built_at.is_none() && theme.settled() {
        run.built_at = Some(run.frame);
    }
    if run.built_at.is_none() {
        if let Some(i) = insts.iter().next() {
            info!("uipreview: {} built ({} named widgets)", i.path, i.names.len());
            run.built_at = Some(run.frame);
        } else if run.frame > 60 * 60 {
            error!("uipreview: {} never became ready ({:?})", args.target, ui.failed);
            exit.write(AppExit::error());
        }
        return;
    }
    let since = run.frame - run.built_at.unwrap_or(0);
    // Steps: settle, shoot, change state, shoot... then exit.
    let steps: &[&str] = match args.target.as_str() {
        "vendor" => &["shot:buy", "select:Back_002_Rare", "shot:selected", "rebuild", "shot:rebuilt", "sell", "shot:sell", "exit"],
        "stall" => &["shot:stall", "select:Maxima", "shot:selected", "exit"],
        "trade" => &[
            "tradestate:empty",
            "wait",
            "shot:1_empty",
            "tradestate:one",
            "wait",
            "shot:2_one",
            "tradestate:full",
            "wait",
            "shot:3_full",
            "tradestate:accepted",
            "wait",
            "shot:4_accepted",
            // No wait: the shot lands mid-freeze (the button counting down).
            "tradestate:frozen",
            "shot:5_frozen",
            "tradestate:confirm",
            "wait",
            "shot:6_confirm",
            "tradestate:notice",
            "wait",
            "shot:7_notice",
            "tradeoffers",
            "wait",
            "shot:8_nobag",
            "exit",
        ],
        "letter" => &["wait", "shot:bag", "tradeoffers", "wait", "shot:parcel", "exit"],
        "project" => &["wait", "shot:needs", "projbag", "wait", "shot:bag", "exit"],
        "decor" => &["wait", "wait", "shot:conjure", "decorroom", "wait", "shot:room", "decortransform", "wait", "shot:transform", "exit"],
        "exchange" => &["wait", "expick", "wait", "shot:market", "extab:1", "wait", "shot:sell", "extab:2", "wait", "shot:orders", "exit"],
        "loom" => &["wait", "shot:offence", "loomstat", "wait", "shot:defence", "loompick", "wait", "shot:maxed", "exit"],
        "owlpost" => &["wait", "shot:inbox", "owlnext", "wait", "shot:second", "owltoast", "wait", "wait", "shot:toast", "exit"],
        "notify" => &["notify", "wait", "shot:in", "notify", "wait", "wait", "shot:more", "exit"],
        "collections" => &["shot:main", "colsel:Gear", "shot:gear", "exit"],
        "settings" => &["page:0", "shot:pause", "page:1", "shot:display", "page:2", "shot:graphics", "page:3", "shot:audio", "page:5", "wait", "shot:keys", "exit"],
        "fieldguide" => &["shot:index", "fgpage:Gear", "wait", "shot:gear", "fgpage:Collections", "wait", "shot:collections", "fgpage:Settings", "wait", "shot:settings", "fgpage:Index", "wait", "shot:index_again", "exit"],
        "map" => &[
            "mapwait:Overland",
            // HL's paper transition held part way (the scene spreading over paper), then released.
            "mappaper:0.04",
            "shot:paper",
            "mappaper:1",
            "shot:overland",
            "mapsel:FT_OL_HamletKeenbridge_HS_AR",
            "shot:selected",
            "maplist",
            "wait",
            "shot:list",
            "maplist",
            "mapicon:BC_LRG_Chepstow_X=247268 Y=-286625 Z=-91012",
            "shot:icon",
            "mapfilter:Vault",
            "mapregion:HogwartsValleyRegion",
            "shot:region",
            // Pulled all the way out: HL's tier 1 (region names, Floo seals as dots).
            "mapzoom:15000",
            "shot:zoomed_out",
            "mapworld:Hogwarts",
            "mapwait:Hogwarts",
            "wait",
            "shot:hogwarts",
            "mapworld:Hogsmeade",
            "mapwait:Hogsmeade",
            "wait",
            "shot:hogsmeade",
            "exit",
        ],
        "spellsel" => &["shot:main", "spellsel:hold:Glacius", "shot:held", "spellsel:slot:1:2", "wait", "shot:assigned", "spellsel:slot:0:0", "spellsel:slot:0:3", "wait", "shot:swapped", "spellsel:hold:Confringo", "shot:locked", "spellsel:set:2", "wait", "shot:set3", "exit"],
        "inventory" => &["shot:slots", "slot:3", "shot:grid", "pick:Back_003_Rare", "shot:picked", "items", "wait", "shot:items", "pick:WoundCleaning", "shot:items_picked", "invcat:1", "shot:items_resources", "exit"],
        // rc104: every HL recipe's details panel (two- and three-ingredient rows).
        "brewpick" => &[
            "craftsel:Edurus",
            "shot:Edurus",
            "craftsel:Maxima",
            "shot:Maxima",
            "craftsel:FelixFelicis",
            "shot:FelixFelicis",
            "craftsel:WoundCleaning",
            "shot:WoundCleaning",
            "craftsel:AMFillPotion",
            "shot:AMFillPotion",
            "craftsel:AutoDamagePotion",
            "shot:AutoDamagePotion",
            "craftsel:InvisibilityPotion",
            "shot:InvisibilityPotion",
            "exit",
        ],
        _ => &["shot:main", "exit"],
    };
    if since < 150 + run.step as u32 * 90 {
        return;
    }
    let Some(step) = steps.get(run.step) else { return };
    // `mapwait:<world>`: hold until HL's 3D map scene for that tab is up (or failed / 60 s).
    if let Some(w) = step.strip_prefix("mapwait:") {
        let s = super::map3d::MapScene::from_world(w);
        let done = m3.as_ref().is_none_or(|m| m.ready(s) || m.failed(s).is_some());
        run.waited += 1;
        if !done && run.waited < 60 * 60 {
            return;
        }
        if !done {
            warn!("uipreview: map scene {w} not ready after 60 s");
        }
        run.waited = 0;
        // Re-base the step clock so the next step still gets its 90 frames after the wait.
        run.built_at = Some(run.frame.saturating_sub(150 + run.step as u32 * 90));
    }
    run.step += 1;
    if let Some(name) = step.strip_prefix("shot:") {
        if let Some(path) = &args.shot {
            let p = suffixed(path, name);
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            info!("uipreview: screenshot -> {}", p.display());
            commands.spawn(Screenshot::primary_window()).observe(save_to_disk(p));
        }
        if let Some(t) = &args.tree {
            let mut out = String::new();
            for r in &roots {
                dump(r, 0, &nodes, &mut out);
            }
            let p = suffixed(t, name);
            let _ = std::fs::write(&p, out);
        }
    } else if let Some(id) = step.strip_prefix("select:") {
        if let Some(mut v) = vendor {
            v.selected = Some(id.into());
        }
    } else if *step == "sell" {
        if let Some(mut v) = vendor {
            v.sell = true;
            v.selected = None;
        }
    } else if let Some(n) = step.strip_prefix("slot:") {
        if let Some(mut v) = inv_ui {
            v.slot = n.parse().ok();
            v.items = false;
        }
    } else if let Some(id) = step.strip_prefix("pick:") {
        if let Some(mut v) = inv_ui {
            v.selected = Some(id.into());
        }
    } else if *step == "items" {
        if let Some(mut v) = inv_ui {
            v.items = true;
            v.slot = None;
            v.selected = None;
        }
    } else if *step == "rebuild" {
        if let Some(mut v) = vendor {
            v.rebuild = true;
        }
    } else if let Some(n) = step.strip_prefix("colsel:") {
        if let Some(mut c) = col_ui {
            c.selected = super::collections::CATEGORIES.iter().find(|x| **x == n).copied();
        }
    } else if let Some(n) = step.strip_prefix("invcat:") {
        let c = n.parse().unwrap_or(0);
        commands.queue(move |w: &mut World| {
            if let Some(mut i) = w.get_resource_mut::<super::inventory::HlInventoryUi>() {
                i.cat = c;
                i.selected = None;
            }
        });
    } else if let Some(n) = step.strip_prefix("spellsel:") {
        let n = n.to_owned();
        commands.queue(move |w: &mut World| super::spellsel::script_step(w, &n));
    } else if let Some(id) = step.strip_prefix("craftsel:") {
        let id = id.to_owned();
        commands.queue(move |w: &mut World| crate::gathering::hl_screen::preview_select(w, &id));
    } else if let Some(n) = step.strip_prefix("fgpage:") {
        let n = n.to_owned();
        commands.queue(move |w: &mut World| super::fieldguide::preview_page(w, &n));
    } else if let Some(n) = step.strip_prefix("page:") {
        if let Some(mut s) = settings_ui {
            s.open = true;
            s.page = n.parse().unwrap_or(0);
        }
    } else if *step == "maplist" {
        if let Some(mut m) = map_ui {
            m.list_open = !m.list_open;
        }
    } else if let Some(n) = step.strip_prefix("mapsel:") {
        if let Some(mut m) = map_ui {
            m.selected = Some(n.into());
        }
    } else if let Some(a) = step.strip_prefix("mappaper:") {
        if let Some(m) = m3.as_mut() {
            m.paper_hold = a.parse::<f32>().ok();
        }
    } else if let Some(r) = step.strip_prefix("mapzoom:") {
        if let (Some(m), Ok(r)) = (m3.as_mut(), r.parse::<f32>()) {
            m.view.radius = r;
            m.view.target_radius = r;
        }
    } else if let Some(k) = step.strip_prefix("mapregion:") {
        if let Some(mut m) = map_ui {
            m.preview_region(k);
        }
    } else if let Some(k) = step.strip_prefix("mapicon:") {
        if let Some(mut m) = map_ui {
            m.preview_icon(k);
        }
    } else if let Some(k) = step.strip_prefix("mapfilter:") {
        if let (Some(mut m), Some(kind)) = (map_ui, super::mapdata::IconKind::ALL.into_iter().find(|x| format!("{x:?}") == k)) {
            m.toggle_filter(kind);
        }
    } else if let Some(w) = step.strip_prefix("mapworld:") {
        if let Some(mut m) = map_ui {
            m.show_world(w);
        }
    } else if *step == "notify" {
        notes.write(super::notify::HlNotify { item: Some("WoundCleaning".into()), header: String::new(), count: 2 });
        notes.write(super::notify::HlNotify { item: Some("Galleons".into()), header: String::new(), count: 150 });
    } else if *step == "loomstat" {
        commands.queue(|w: &mut World| {
            if let Some(mut t) = w.get_resource_mut::<super::loom::HlLoomUi>() {
                t.stat = Some(shared::crafts::GearStat::Defence);
            }
        });
    } else if *step == "loompick" {
        commands.queue(|w: &mut World| {
            if let Some(mut t) = w.get_resource_mut::<super::loom::HlLoomUi>() {
                (t.selected, t.stat) = (Some(shared::crafts::GearRef::Inst(7)), Some(shared::crafts::GearStat::Offence));
            }
        });
    } else if *step == "expick" {
        commands.queue(|w: &mut World| {
            if let Some(mut t) = w.get_resource_mut::<super::exchange::HlExchangeUi>() {
                t.selected = Some("Maxima".into());
                (t.price, t.qty) = (52, 3);
            }
        });
    } else if let Some(t) = step.strip_prefix("extab:") {
        let tab = match t {
            "1" => super::exchange::Tab::Sell,
            "2" => super::exchange::Tab::Orders,
            _ => super::exchange::Tab::Market,
        };
        commands.queue(move |w: &mut World| {
            if let Some(mut x) = w.get_resource_mut::<super::exchange::HlExchangeUi>() {
                x.tab = tab;
                x.selected = None;
            }
        });
    } else if let Some(name) = step.strip_prefix("tradestate:") {
        let sync = trade_state(name);
        commands.queue(move |w: &mut World| {
            let at = w.resource::<Time<Real>>().elapsed_secs();
            if let Some(mut t) = w.get_resource_mut::<super::trade::TradeView>() {
                (t.sync, t.at) = (sync, at);
            }
        });
    } else if *step == "tradebag" || *step == "tradeoffers" {
        let bag = *step == "tradebag";
        commands.queue(move |w: &mut World| {
            if let Some(mut t) = w.get_resource_mut::<super::trade::HlTradeUi>() {
                t.bag = bag;
            }
        });
    } else if *step == "decorroom" {
        commands.queue(|w: &mut World| {
            if let Some(mut h) = w.get_resource_mut::<crate::ror::hud::DecorHud>() {
                h.page = crate::ror::hud::Page::Room;
            }
        });
    } else if *step == "decortransform" {
        // ror-shell: HL's Transform All page.
        commands.queue(|w: &mut World| {
            if let Some(mut h) = w.get_resource_mut::<crate::ror::hud::DecorHud>() {
                h.page = crate::ror::hud::Page::Transform;
                h.style = 2;
            }
        });
    } else if *step == "projbag" {
        commands.queue(|w: &mut World| {
            if let Some(mut t) = w.get_resource_mut::<super::project::HlProjectUi>() {
                t.bag = true;
            }
        });
    } else if *step == "owlnext" || *step == "owltoast" {
        let toast = *step == "owltoast";
        commands.queue(move |w: &mut World| {
            if let Some(mut m) = w.get_resource_mut::<super::owlpost::MailView>() {
                if toast {
                    m.arrived.push("Bea Hartley".into());
                } else {
                    m.selected = m.letters().get(1).map(|l| l.id);
                }
            }
        });
    } else if *step == "exit" {
        exit.write(AppExit::Success);
    }
}

/// The UI tree as [`dump`] reads it.
#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct DumpNodes<'w, 's> {
    #[allow(clippy::type_complexity)]
    q: Query<'w, 's, (Entity, &'static ComputedNode, &'static UiGlobalTransform, Option<&'static HlName>, Option<&'static Children>, &'static Node, Option<&'static ImageNode>, Option<&'static super::anim::HlOpacity>, &'static Visibility, Option<&'static BackgroundColor>, Option<&'static InheritedVisibility>, Option<&'static ZIndex>, Option<&'static GlobalZIndex>, Option<&'static Text>)>,
    images: Option<Res<'w, Assets<Image>>>,
}

pub(crate) fn dump(e: Entity, depth: usize, nodes: &DumpNodes, out: &mut String) {
    let Ok((_, cn, gt, name, kids, node, img, op, vis, bg, inherited, z, gz, text)) = nodes.q.get(e) else { return };
    if node.display == Display::None {
        return;
    }
    let s = cn.size * cn.inverse_scale_factor;
    let c = gt.translation * cn.inverse_scale_factor;
    let tl = c - s / 2.0;
    let mut style = String::new();
    let d = Node::default();
    for (k, v, dv) in [("w", node.width, d.width), ("h", node.height, d.height), ("minw", node.min_width, d.min_width), ("minh", node.min_height, d.min_height), ("maxw", node.max_width, d.max_width), ("maxh", node.max_height, d.max_height), ("basis", node.flex_basis, d.flex_basis)] {
        if v != dv {
            style.push_str(&format!(" {k}={v:?}"));
        }
    }
    if node.flex_grow != 0.0 || node.flex_shrink != 1.0 {
        style.push_str(&format!(" grow={} shrink={}", node.flex_grow, node.flex_shrink));
    }
    if node.display != Display::Flex {
        style.push_str(&format!(" {:?}", node.display));
    }
    let extra = format!(
        "{style}{}{}{}",
        format!(
            "{}{}",
            img.map(|i| {
                let c = i.color.to_srgba();
                // ui-17: what the texture itself holds (a blank or missing image draws nothing).
                let tex = match nodes.images.as_deref().map(|a| a.get(&i.image)) {
                    Some(Some(im)) => {
                        let sz = im.size();
                        let alpha = im.data.as_ref().filter(|_| im.texture_descriptor.format == bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb || im.texture_descriptor.format == bevy::render::render_resource::TextureFormat::Rgba8Unorm).map(|d| d.chunks_exact(4).map(|p| p[3] as u32).max().unwrap_or(0));
                        format!(" texinfo={}x{} {:?} layers={} max_a={}", sz.x, sz.y, im.texture_descriptor.format, im.texture_descriptor.size.depth_or_array_layers, alpha.map_or("?".into(), |a| a.to_string()))
                    }
                    Some(None) => " texinfo=MISSING".into(),
                    None => String::new(),
                };
                format!(" img rgba=({:.2},{:.2},{:.2},{:.2}) tex={:?} mode={:?}{tex}", c.red, c.green, c.blue, c.alpha, i.image.id(), i.image_mode)
            })
            .unwrap_or_default(),
            bg.filter(|b| b.0.alpha() > 0.0).map(|b| {
                let c = b.0.to_srgba();
                format!(" bg=({:.2},{:.2},{:.2},{:.2})", c.red, c.green, c.blue, c.alpha)
            })
            .unwrap_or_default()
        ),
        op.map(|o| format!(" op={:.2}", o.0)).unwrap_or_default(),
        format!(
            "{}{}{}{}{}{}",
            if *vis == Visibility::Hidden { " HIDDEN" } else { "" },
            if inherited.is_some_and(|v| !v.get()) { " INVISIBLE" } else { "" },
            z.filter(|z| z.0 != 0).map(|z| format!(" z={}", z.0)).unwrap_or_default(),
            gz.map(|z| format!(" gz={}", z.0)).unwrap_or_default(),
            if node.overflow.x != OverflowAxis::Visible || node.overflow.y != OverflowAxis::Visible { " CLIP" } else { "" },
            text.map(|t| format!(" text={:?}", t.0.chars().take(48).collect::<String>())).unwrap_or_default()
        )
    );
    out.push_str(&format!("{}{} [{:.0},{:.0} {:.0}x{:.0}]{extra}\n", "  ".repeat(depth), name.map_or("-", |n| n.0.as_str()), tl.x, tl.y, s.x, s.y));
    if depth < 60
        && let Some(k) = kids
    {
        for c in k.iter() {
            dump(c, depth + 1, nodes, out);
        }
    }
}

fn suffixed(p: &std::path::Path, s: &str) -> PathBuf {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("shot");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("png");
    p.with_file_name(format!("{stem}_{s}.{ext}"))
}

/// `OPENHL_UI_TREE_DUMP=<txt>` with `OPENHL_UI_TREE_AT=<s>[,<s>...]` (seconds of real time after
/// start): writes every UI node's computed rectangle, image colour / texture and background
/// colour to `<txt>` suffixed with the time, in any client (the in-game counterpart of
/// uipreview's `--tree`).
pub fn register_tree_dump(app: &mut App) {
    if std::env::var_os("OPENHL_UI_TREE_DUMP").is_some() {
        app.init_resource::<TreeDumpRequest>().add_systems(Last, tree_dump);
    }
}

/// Extra tree dumps asked for by a system at the moment something brief shows (seconds of real
/// time); present only while `OPENHL_UI_TREE_DUMP` is set.
#[derive(Resource, Default)]
pub struct TreeDumpRequest(pub Vec<f32>);

fn tree_dump(
    time: Res<Time<Real>>,
    mut pending: Local<Option<Vec<f32>>>,
    mut asked: ResMut<TreeDumpRequest>,
    nodes: DumpNodes,
    roots: Query<Entity, (With<Node>, Without<ChildOf>)>,
) {
    let p = pending.get_or_insert_with(|| {
        let mut v: Vec<f32> = std::env::var("OPENHL_UI_TREE_AT").unwrap_or_else(|_| "40".into()).split(',').filter_map(|s| s.trim().parse().ok()).collect();
        v.sort_by(|a, b| b.total_cmp(a));
        v
    });
    if !asked.0.is_empty() {
        p.append(&mut asked.0);
        p.sort_by(|a, b| b.total_cmp(a));
    }
    let now = time.elapsed_secs();
    while p.last().is_some_and(|t| now >= *t) {
        let t = p.pop().unwrap_or_default();
        let Ok(path) = std::env::var("OPENHL_UI_TREE_DUMP") else { return };
        let mut out = String::new();
        for r in &roots {
            dump(r, 0, &nodes, &mut out);
        }
        let file = suffixed(std::path::Path::new(&path), &format!("{t:.0}s"));
        info!("hlui: UI tree dumped -> {}", file.display());
        let _ = std::fs::write(file, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DefaultPlugins` with no window, no renderer, no log subscriber and no audio device: the
    /// preview's main-world systems run as they do in the window.
    fn headless_defaults() -> impl PluginGroup {
        DefaultPlugins
            .set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() })
            .set(WindowPlugin { primary_window: None, exit_condition: bevy::window::ExitCondition::DontExit, close_when_requested: false, ..default() })
            .set(bevy::render::RenderPlugin { render_creation: bevy::render::settings::WgpuSettings { backends: None, ..default() }.into(), ..default() })
            .disable::<bevy::winit::WinitPlugin>()
            .disable::<bevy::log::LogPlugin>()
            .disable::<bevy::audio::AudioPlugin>()
    }

    /// UI-fix pass (RC59 gate item 4: every `uipreview <screen>` panicked at start on a missing
    /// `QuestJournal`): every screen's app builds and runs its schedules without a system's
    /// parameter failing validation (a missing resource panics the update). In a process of its own:
    /// the screens' loaders run on Bevy's process-wide task pools and outlive their apps, which
    /// starved other tests' pool tasks (`world::levelfx` polls one for 250 ms).
    #[test]
    fn every_preview_screen_starts_headless() {
        // Needs the game: the map and plate screens read the install.
        let Ok(_) = hlassets::locate::find_install() else { return };
        let name = "hlui::preview::tests::preview_screens_in_this_process";
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--ignored", "--exact", name, "--test-threads=1"]).output().unwrap();
        let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && log.contains("1 passed"), "{log}");
    }

    #[test]
    #[ignore = "run in its own process by every_preview_screen_starts_headless"]
    fn preview_screens_in_this_process() {
        for t in SCREENS.iter().copied().chain(["plate", "UI_BP_LegendItem"]) {
            let mut app = App::new();
            app.add_plugins(headless_defaults());
            configure(&mut app, &Args { target: t.into(), shot: None, tree: None }).unwrap_or_else(|e| panic!("{t}: {e:#}"));
            for _ in 0..3 {
                app.update();
            }
            assert!(app.world().contains_resource::<crate::quests::QuestJournal>() || !SCREENS.contains(&t), "{t}");
        }
    }
}
