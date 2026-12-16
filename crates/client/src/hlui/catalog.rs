//! `openhl assets ui catalog [--out <md>] [--src <dir>]`: regenerates the inventory of HL's UI
//! (docs/research/hl-ui-catalog.md) from the player's own install.
//!
//! - every UMG widget blueprint, grouped by its `/Game/UI/<area>/...` folder: widget count, widget
//!   animations, the textures / UI materials its brushes draw, its fonts, the user widgets it nests;
//! - the UI texture folders (icons, map tiles, ...) by count;
//! - fonts (font assets + the `.ufont` faces in the legacy paks);
//! - HL's 3D map levels (`/Game/Levels/UI/**`: the papercraft map scenes the map screen films);
//! - Wwise: UI / menu / map sound banks and named events;
//! - our status per widget: `used` when our code names it (scanned from `--src`, default
//!   `crates/client/src` under the current dir), refined by the hand ledger [`LEDGER`]
//!   (`partial` / `homemade` / notes).
//!
//! The generated part goes between `<!-- BEGIN GENERATED -->` and `<!-- END GENERATED -->` of the
//! output file; anything outside those markers (the hand-written ledger, handoff notes) is kept.
//! Names and paths only: no HL strings, art or text is written (docs/ARCHITECTURE.md §1).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use hlassets::decode::umg;
use hlassets::provider::Provider;

/// Hand ledger: widget blueprint (short name) → (status, note). Status words: `used` (HL's real
/// widget drives the screen), `partial` (HL's widget, parts of it unbound or replaced),
/// `homemade` (our own look-alike still on screen), `missing` (not built), `n/a` (single-player
/// only / no MMO equivalent). Widgets our code names but that are not listed here are `used`.
pub const LEDGER: &[(&str, &str, &str)] = &[
    ("UI_BP_XPMeter", "partial", "combat XP gains + Combat Level-up banner (hlui::hudextra); radial XP fill not bound"),
    ("UI_BP_HUD_ZoneNotification", "used", "region entry banner: HL region name + our band (hlui::hudextra)"),
    ("UI_BP_OverlandMapScreen", "used", "map screen chrome over HL's 3D papercraft map (hlui::map3d)"),
    ("UI_BP_HogwartsMapScreen", "partial", "Hogwarts map: zooms the papercraft scene; floor switcher todo"),
    ("UI_BP_HogsmeadeMapScreen", "partial", "Hogsmeade map: zooms the papercraft scene"),
    ("UI_BP_FG_Map", "n/a", "HL's field-guide map page is an empty native shell; its filters live on our map screen"),
    ("UI_BP_MapFilterItem", "used", "map filter rows (hlui::map, categories = hlui::mapdata::IconKind)"),
    ("UI_BP_FilterCateroyBlip", "used", "map filter ticks"),
    ("UI_BP_MapIconWidget", "used", "region names (HL BP_RegionSpline outlines, tier 1) + Hogwarts wing labels"),
    ("UI_BP_RegionInfo", "used", "region popup: HL's region name + our band from HL's UI_DT_RegionSplineNames ranges (hlui::mapdata::band_of)"),
    ("UI_BP_RegionInfoItem", "missing", "per-region completion rows: no per-region completion data yet"),
    ("UI_BP_MiniMap", "partial", "minimap window + blip; HL's 3D papercraft scene from above (main camera's projection), HL floor-plan tiles inside the castle; no icons, no dungeon minimaps"),
    ("UI_BP_PhoenixHUDWidget", "partial", "health, spell slots, XP, broom HUD, hints, minimap icons bound; Ancient Magic hidden (cut); quest banner hidden"),
    ("UI_BP_ActionHUD_PC", "used", ""),
    // Nested in UI_BP_PhoenixHUDWidget and driven by child name (`QuickHealthActions/...`,
    // `FinisherMeter/section{k}`), so the source scan never names their blueprints.
    ("UI_BP_QuickHealthActions", "used", "HUD health meter + potion count (child `QuickHealthActions` of the HUD, hlui::hud)"),
    ("UI_BP_FinisherMeter", "n/a", "Ancient Magic bar: hidden, Ancient Magic is cut from the release (hlui::hud::ANCIENT_CUT)"),
    ("UI_BP_FinisherMeterSection", "n/a", "Ancient Magic segments: hidden (cut)"),
    ("UI_BP_FieldGuide", "used", "Field Guide shell = HL's pause (Esc): index page + nav bar over our pages (hlui::fieldguide)"),
    ("UI_BP_FG_Index", "partial", "index: Gear/Inventory/Collections/Map/Quests/Settings buttons, house crest, Combat Level badge; Talents/Owl Post/Challenges hidden (no systems); radial XP fill not bound"),
    ("UI_BP_FieldGuideButton_Gear", "used", "index button (hlui::fieldguide)"),
    ("UI_BP_FieldGuideButton_Inventory", "used", "index button (hlui::fieldguide)"),
    ("UI_BP_FieldGuideButton_Collections", "used", "index button (hlui::fieldguide)"),
    ("UI_BP_FieldGuideButton_Map", "used", "index button (hlui::fieldguide)"),
    ("UI_BP_FieldGuideButton_Quests", "used", "index button -> school timetable page (hlui::fieldguide)"),
    ("UI_BP_FieldGuideButton_Settings", "used", "index button -> settings / Save-Load-and-Exit (hlui::fieldguide)"),
    ("UI_BP_FieldGuideButton_Talents", "used", "index button -> family and attributes (school::attributes)"),
    ("UI_BP_FG_ActionsButton", "missing", "hidden: no challenge system"),
    ("UI_BP_NavBarButton", "used", "Field Guide nav tabs (hlui::fieldguide)"),
    ("UI_BP_Legend_Horizontal_Screen", "used", "Field Guide legend (hlui::fieldguide)"),
    ("UI_BP_FG_SettingsScreen", "used", "in-game settings / pause (hlui::settings): Save/Load and Exit, Display, Graphics, Audio, Voice"),
    ("UI_BP_Settings_SaveLoad", "used", "pause actions: Exit to Main Menu (launcher::ExitToMenu, launcher app only) + Exit Game; save/load hidden (saves are server-side)"),
    ("UI_BP_FG_TalentsScreen", "missing", "talents: blocked, no talent system yet (progression.md 4.3); level-ups use UI_BP_XPMeter"),
    ("UI_BP_FG_OwlMailScreen", "n/a", "single-player mail"),
    ("UI_BP_FlooSelect", "n/a", "an empty native list (debug picker); HL's Floo travel is the map screen + the loading screen, as ours"),
    ("UI_BP_NewLoadingScreen", "used", "all loading screens (hlui::loading): HL's tips; the transit curtain shows HL's art set for the destination (Hogwarts / Hogsmeade / Overland / Dungeon)"),
    ("UI_BP_FG_InventoryScreen", "used", "Items (Tab in the gear screen / Field Guide Inventory): HL's category bar (Tools, Resources), grid, details (hlui::inventory); sort bar hidden"),
    ("UI_BP_FG_InventoryDetails", "used", "inventory details panel: name + description (hlui::inventory)"),
    ("UI_BP_FG_IDP_ItemHeader", "used", "inventory details header (hlui::inventory)"),
    ("UI_BP_ItemScrollBox", "used", "gear / inventory grids"),
    ("UI_BP_BrewingMenu", "used", "potion station (gathering::hl_screen): recipes, details, in-progress / complete pages with HL progress diamond, legend, error box"),
    ("UI_BP_HerbologyMenu", "used", "potting table (gathering::hl_screen): seeds, growing (ApplyItemsWidget info rows; fertiliser list hidden: no fertilisers), grown page, progress diamond, legend, error box"),
    ("UI_BP_NurtureProgressDiamond", "used", "station progress (MM_UI_ProgressMeter as MI_UI_NurtureProgressMeter, hlui::uimat::HlMeterMaterial)"),
    ("UI_BP_PotionStation", "partial", ""),
    ("UI_BP_OptionPanel", "missing", "dialogue choices: blocked, no player dialogue system yet"),
    ("UI_BP_TextNotificationPanel", "used", "text toasts (hlui::hudextra::HlTextToast)"),
    ("UI_BP_MissionBanner_New", "missing", "quest banners"),
    ("UI_BP_HUDHint", "used", "F07 RP onboarding hints (hlui::hints): welcome, spells, classes, curfew, PvP, knockout, Floo, dungeons"),
    ("UI_BP_BroomHUD", "used", "U04 broom HUD: health + boost meter while on a broom (hlui::hudextra::broom_hud)"),
    ("UI_BP_BroomBoostMeter", "used", "broom boost meter = Flight::boost (hlui::hudextra)"),
    ("UI_BP_BroomBoostSection", "used", "boost meter bar (hlui::hudextra)"),
    ("UI_BP_ActionSelection_MKB", "used", "U01 spell-loadout editor, K (hlui::spellsel): 4 sets x 4 slots, learned-spell list, details, Essentials"),
    ("UI_BP_CommonActions_PC", "used", "spell sets in the loadout editor (hlui::spellsel)"),
    ("UI_BP_SpellSelectionGroup", "used", "one spell set (hlui::spellsel), toActive on the active set"),
    ("UI_BP_SelectionRingItem", "used", "set slots + spell list items (hlui::spellsel)"),
    ("UI_BP_UnslottableSpells", "used", "Essentials: Basic Cast, Revelio, Protego, Alohomora (hlui::spellsel)"),
    ("UI_BP_EssentialSpellItem", "used", "Essentials entries (hlui::spellsel)"),
    ("UI_BP_FG_ActionSelectionDetails", "used", "spell name / type / description / locked requirement (hlui::spellsel)"),
    ("UI_BP_CompassIcon", "used", "HUD beacons for our objectives (class in session / next), edge arrow, distance, elevation (hlui::hudextra)"),
];

fn short(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `/Game/UI/Menus/FieldGuide/Map/UI_BP_FG_Map` → `Menus/FieldGuide/Map`.
fn area(path: &str) -> String {
    let rest = path.strip_prefix("/Game/UI/").or_else(|| path.strip_prefix("/Game/")).unwrap_or(path);
    match rest.rsplit_once('/') {
        Some((dir, _)) => dir.to_owned(),
        None => "(root)".into(),
    }
}

/// Every widget-blueprint short name our source mentions (the `used` detection).
fn scan_source(dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs")
                && let Ok(s) = std::fs::read_to_string(&p)
            {
                for (i, _) in s.match_indices("UI_BP_") {
                    let name: String = s[i..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    out.insert(name);
                }
            }
        }
    }
    out
}

struct Row {
    path: String,
    widgets: usize,
    anims: Vec<String>,
    textures: BTreeSet<String>,
    materials: BTreeSet<String>,
    fonts: BTreeSet<String>,
    nests: Vec<String>,
    error: Option<String>,
}

fn class_of(p: &Provider, path: &str) -> String {
    p.header_by_path(path).ok().and_then(|h| h.main_export().map(|i| p.class_name(&h, i))).unwrap_or_default()
}

pub fn run(p: &Provider, args: &[String]) -> Result<()> {
    let t0 = Instant::now();
    let val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let out = PathBuf::from(val("--out").unwrap_or_else(|| "docs/research/hl-ui-catalog.md".into()));
    let src = PathBuf::from(val("--src").unwrap_or_else(|| "crates/client/src".into()));
    let used = scan_source(&src);
    let ledger: BTreeMap<&str, (&str, &str)> = LEDGER.iter().map(|(n, s, note)| (*n, (*s, *note))).collect();

    // --- widget blueprints
    let all = umg::list(p, None);
    let mut rows: Vec<Row> = vec![];
    let mut res_class: BTreeMap<String, String> = BTreeMap::new();
    for path in &all {
        let mut row = Row { path: path.clone(), widgets: 0, anims: vec![], textures: BTreeSet::new(), materials: BTreeSet::new(), fonts: BTreeSet::new(), nests: vec![], error: None };
        match umg::decode(p, path) {
            Ok(bp) => {
                row.widgets = bp.widgets.len();
                row.anims = bp.animations.iter().map(|a| a.name.clone()).collect();
                row.nests = bp.user_classes().iter().map(|c| short(c).to_owned()).collect();
                for w in &bp.widgets {
                    for (_, b) in &w.brushes {
                        let Some(r) = &b.resource else { continue };
                        let class = b.resource_class.clone().unwrap_or_else(|| res_class.entry(r.clone()).or_insert_with(|| class_of(p, r)).clone());
                        if class.contains("Material") {
                            row.materials.insert(short(r).to_owned());
                        } else {
                            row.textures.insert(short(r).to_owned());
                        }
                    }
                    if let Some(t) = &w.text
                        && let Some(f) = &t.font.font
                    {
                        row.fonts.insert(format!("{} {}", short(f), t.font.typeface));
                    }
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if msg.contains("is not a widget blueprint") {
                    continue;
                }
                row.error = Some(msg);
            }
        }
        p.clear_header_cache();
        rows.push(row);
    }

    // --- every package under /Game/UI (textures/materials by folder) + map levels + fonts + wwise
    let mut ui_tex: BTreeMap<String, usize> = BTreeMap::new();
    let mut ui_mat: BTreeMap<String, usize> = BTreeMap::new();
    let mut fonts: BTreeSet<String> = BTreeSet::new();
    let mut map_levels: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut events: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, path, _) in p.packages() {
        if let Some(rest) = path.strip_prefix("/Game/UI/") {
            let name = short(path);
            let dir = area(path);
            if name.starts_with("UI_T_") || name.starts_with("T_") {
                *ui_tex.entry(dir).or_default() += 1;
            } else if name.starts_with("MI_") || name.starts_with("M_") || name.starts_with("UI_M_") || name.starts_with("UI_MI_") {
                *ui_mat.entry(dir).or_default() += 1;
            }
            if rest.starts_with("Fonts/") || rest.starts_with("Styles/") {
                fonts.insert(path.to_owned());
            }
        } else if let Some(rest) = path.strip_prefix("/Game/Levels/UI/") {
            let top = rest.split('/').take(2).collect::<Vec<_>>().join("/");
            map_levels.entry(top).or_default().push(short(path).to_owned());
        } else if path.starts_with("/Game/WWise/Events/") || path.starts_with("/Game/Audio/") {
            let lc = path.to_ascii_lowercase();
            if ["/ui", "ui_", "menu", "map", "hud", "fasttravel", "floo", "notification", "fieldguide", "vendor"].iter().any(|k| lc.contains(k)) {
                let dir = path.rsplit_once('/').map_or(path, |(d, _)| d).to_owned();
                events.entry(dir).or_default().insert(short(path).to_owned());
            }
        }
    }
    let ufonts: Vec<String> = p.legacy_files().map(|it| it.filter(|f| f.to_ascii_lowercase().ends_with(".ufont")).map(str::to_owned).collect()).unwrap_or_default();
    let banks: Vec<String> = hlassets::locate::find_install()
        .ok()
        .and_then(|i| hlassets::sfx::SfxCache::open(&i).ok())
        .map(|c| c.all_banks().into_iter().filter(|b| ["ui_", "/ui", "menu", "map", "fasttravel", "hud"].iter().any(|k| b.contains(k))).collect())
        .unwrap_or_default();

    // --- markdown
    let mut md = String::new();
    let _ = writeln!(md, "<!-- BEGIN GENERATED -->");
    let _ = writeln!(md, "_Generated by `openhl assets ui catalog` from the local install ({} widget blueprints, {:.1} s). Do not edit between the markers; edit `hlui::catalog::LEDGER` or the text outside them._\n", rows.len(), t0.elapsed().as_secs_f32());
    let count = |s: &str| rows.iter().filter(|r| status(r, &used, &ledger).0 == s).count();
    let _ = writeln!(md, "Status totals: used {}, partial {}, homemade {}, missing (named in ledger) {}, n/a {}, not referenced {}.\n", count("used"), count("partial"), count("homemade"), count("missing"), count("n/a"), count("-"));
    let _ = writeln!(md, "## Widget blueprints by area\n");
    let mut by_area: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for r in &rows {
        by_area.entry(area(&r.path)).or_default().push(r);
    }
    for (a, rs) in &by_area {
        let n_used = rs.iter().filter(|r| matches!(status(r, &used, &ledger).0, "used" | "partial")).count();
        let _ = writeln!(md, "### {a} ({} widgets, {n_used} bound by us)\n", rs.len());
        let _ = writeln!(md, "| Widget | Status | Widgets / anims | Textures | UI materials | Fonts | Nests | Note |");
        let _ = writeln!(md, "|---|---|---|---|---|---|---|---|");
        for r in rs {
            let (st, note) = status(r, &used, &ledger);
            let list = |s: &BTreeSet<String>| if s.len() > 6 { format!("{} (+{})", s.iter().take(6).cloned().collect::<Vec<_>>().join(", "), s.len() - 6) } else { s.iter().cloned().collect::<Vec<_>>().join(", ") };
            let anims = if r.anims.is_empty() { String::new() } else { format!(": {}", r.anims.iter().take(6).cloned().collect::<Vec<_>>().join(", ")) };
            let nests = r.nests.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            let note = r.error.as_deref().map(|e| format!("DECODE FAIL: {e}")).unwrap_or_else(|| note.to_owned());
            let _ = writeln!(md, "| `{}` | {st} | {} / {}{anims} | {} | {} | {} | {nests} | {} |", short(&r.path), r.widgets, r.anims.len(), list(&r.textures), list(&r.materials), list(&r.fonts), note.replace('|', "/"));
        }
        let _ = writeln!(md);
    }
    let _ = writeln!(md, "## UI textures and materials by folder (`/Game/UI/...`)\n");
    let _ = writeln!(md, "| Folder | Textures | Materials |\n|---|---|---|");
    let dirs: BTreeSet<&String> = ui_tex.keys().chain(ui_mat.keys()).collect();
    for d in dirs {
        let _ = writeln!(md, "| {d} | {} | {} |", ui_tex.get(d).copied().unwrap_or(0), ui_mat.get(d).copied().unwrap_or(0));
    }
    let _ = writeln!(md, "\n## Fonts\n");
    for f in &fonts {
        let _ = writeln!(md, "- `{f}`");
    }
    for f in &ufonts {
        let _ = writeln!(md, "- face: `{f}`");
    }
    let _ = writeln!(md, "\n## Map scenes (`/Game/Levels/UI/**`: the 3D papercraft maps)\n");
    for (k, v) in &map_levels {
        let _ = writeln!(md, "- **{k}** ({}): {}", v.len(), v.iter().take(12).cloned().collect::<Vec<_>>().join(", ") + if v.len() > 12 { ", ..." } else { "" });
    }
    let _ = writeln!(md, "\n## Wwise: UI banks\n");
    for b in &banks {
        let _ = writeln!(md, "- `{b}`");
    }
    let _ = writeln!(md, "\n## Wwise: UI / menu / map events (by folder)\n");
    for (d, names) in &events {
        let _ = writeln!(md, "- `{d}` ({}): {}", names.len(), names.iter().take(20).cloned().collect::<Vec<_>>().join(", ") + if names.len() > 20 { ", ..." } else { "" });
    }
    let _ = writeln!(md, "<!-- END GENERATED -->");

    let existing = std::fs::read_to_string(&out).unwrap_or_default();
    let text = match (existing.find("<!-- BEGIN GENERATED -->"), existing.find("<!-- END GENERATED -->")) {
        (Some(a), Some(b)) if b > a => format!("{}{}{}", &existing[..a], md.trim_end(), &existing[b + "<!-- END GENERATED -->".len()..]),
        _ => format!("{existing}{}{md}", if existing.is_empty() { "# HL UI catalogue\n\n" } else { "\n" }),
    };
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d).ok();
    }
    std::fs::write(&out, text).with_context(|| format!("writing {}", out.display()))?;
    println!("{} widget blueprints catalogued, {} referenced by our source -> {} ({:.1} s)", rows.len(), used.len(), out.display(), t0.elapsed().as_secs_f32());
    Ok(())
}

fn status<'a>(r: &Row, used: &BTreeSet<String>, ledger: &BTreeMap<&str, (&'a str, &'a str)>) -> (&'a str, &'a str) {
    let name = short(&r.path);
    if let Some((s, n)) = ledger.get(name) {
        return (s, n);
    }
    if used.contains(name) { ("used", "") } else { ("-", "") }
}
