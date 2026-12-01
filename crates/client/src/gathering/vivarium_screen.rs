//! Economy Stage C (docs/design/economy.md §4): HL's own Vivarium screen
//! (`UI_BP_CreatureManagementScreen`) over [`CraftView`]'s beasts, and the `/room` / `/fence` chat
//! commands for the Room of Requirement's plot, generators, pens and licence and the poacher fence.
//!
//! - HL's `vivariumGrid` of `UI_BP_CreatureButton`s (12 cards: HL's creature art, name, the
//!   `UI_BP_CreatureStatusSummary` with HL's `UI_BP_CreatureNeedWidget`s for food and brushing and
//!   the `UI_BP_CreatureByproduct` icon), HL's counters (beasts / pens, species), HL's details panel
//!   for the picked beast, HL's `UI_BP_CreatureToBreedButton` when two adults of its species can be
//!   paired, and HL's "no creatures" panel when there are none.
//! - Keys (HL's legend bar): `F` feed, `B` brush, `C` collect by-products, `N` breed, `Esc` back.
//! - Opened in the Room of Requirement from the plot screen (`V`), or with `/room vivarium`.
//!   The server decides everything (`server::vivarium`); refusals show in the details panel.

use std::sync::Mutex;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::gathering::{GatherAction, OwnedBeast, ROR_PLOT_STATION, StationKind};

use super::{CraftView, GatherInput, ui::CraftPanel};
use crate::{
    camera::InputBlocked,
    hlui::{
        HlUi,
        build::{HlInstance, bind_legend, keys_ready, set_image, set_opacity, set_shown, set_text, spawn_widget},
    },
    inventory::PlayerInventory,
    ui_theme::UiTheme,
};

const SCREEN: &str = "UI_BP_CreatureManagementScreen";
const BREED: &str = "UI_BP_CreatureToBreedButton";
const LEGEND_ITEM: &str = "UI_BP_LegendItem";
const KEYS: [&str; 5] = ["F", "B", "C", "N", "Esc"];
/// HL's management grid holds 12 cards.
const CARDS: usize = 12;

/// HL's creature card art (`/Game/UI/Icons/Generated/UI_T_<Species>`).
fn creature_art(species: &str) -> String {
    let base = species.strip_suffix("Offspring").unwrap_or(species);
    format!("/Game/UI/Icons/Generated/UI_T_{base}")
}

/// Fed for the cycle it is in?
pub fn fed(b: &OwnedBeast) -> bool {
    b.fed_until >= b.byproduct_at
}

/// Brushed recently enough for the cycle it is in?
pub fn brushed(b: &OwnedBeast) -> bool {
    b.brushed_until >= b.byproduct_at
}

#[derive(Resource, Default)]
pub struct VivariumScreen {
    pub open: bool,
    root: Option<Entity>,
    inst: Option<HlInstance>,
    built_scale: f32,
    selected: Option<i64>,
    key: u64,
    breed: Option<(Entity, String)>,
    /// We set [`InputBlocked`] while open.
    blocking: bool,
}

#[derive(Component)]
struct BeastPick(i64);

#[derive(Component)]
struct BreedPick(String);

pub fn register(app: &mut App) {
    app.init_resource::<VivariumScreen>().add_systems(Update, (drain_commands, build, refresh, clicks, keys).chain().in_set(crate::net::NetSet));
}

// ---------------------------------------------------------------------------
// `/room ...`, `/fence ...`
// ---------------------------------------------------------------------------

/// What a chat command asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum RoomCmd {
    Act(GatherAction),
    OpenPlot,
    OpenVivarium,
}

static OUT: Mutex<Vec<RoomCmd>> = Mutex::new(Vec::new());
static CLOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bots: close the screen on the next frame.
pub fn close() {
    CLOSE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// HL's generator ids from a short name (`composter`, `chopping`, `refiner`, `hoppingpot`).
fn generator(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "composter" | "dung" | "dungcomposter" => "Sanc_DungComposter".into(),
        "chopping" | "choppingstation" => "Sanc_ChoppingStation".into(),
        "refiner" | "materialrefiner" => "Sanc_MaterialRefiner".into(),
        "hoppingpot" | "pot" | "hopping" => "Sanc_HoppingPot".into(),
        _ => name.to_owned(),
    }
}

/// `/room plot|vivarium|rent [1|2]|conjure <gen>|run <gen> [potion]|take <gen>|feed|brush|breed <species>|licence|pens <biome>`,
/// `/fence <item> [qty]`.
pub fn parse(line: &str) -> Option<RoomCmd> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let arg = |i: usize| w.get(i).map(|s| s.to_string()).unwrap_or_default();
    Some(match (w.first().copied()?, w.get(1).copied().unwrap_or("")) {
        ("/fence", item) if !item.is_empty() => RoomCmd::Act(GatherAction::FenceSell { item: item.into(), qty: w.get(2).and_then(|q| q.parse().ok()).unwrap_or(1) }),
        ("/room", "plot") => RoomCmd::OpenPlot,
        ("/room", "vivarium" | "beasts") => RoomCmd::OpenVivarium,
        ("/room", "rent") => RoomCmd::Act(GatherAction::PayRent { tier: w.get(2).and_then(|t| t.parse().ok()).unwrap_or(1) }),
        ("/room", "conjure") => RoomCmd::Act(GatherAction::Conjure { generator: generator(&arg(2)) }),
        ("/room", "run") => RoomCmd::Act(GatherAction::RunGenerator { generator: generator(&arg(2)), input: arg(3) }),
        ("/room", "take") => RoomCmd::Act(GatherAction::CollectGenerator { generator: generator(&arg(2)) }),
        ("/room", "feed") => RoomCmd::Act(GatherAction::Feed { beast: 0 }),
        ("/room", "brush") => RoomCmd::Act(GatherAction::Brush { beast: 0 }),
        ("/room", "breed") => RoomCmd::Act(GatherAction::Breed { species: arg(2) }),
        ("/room", "licence" | "license") => RoomCmd::Act(GatherAction::BuyLicence),
        ("/room", "pens") => RoomCmd::Act(GatherAction::ExpandPen { biome: if arg(2).ends_with("_Biome") { arg(2) } else { format!("{}_Biome", arg(2)) } }),
        _ => return None,
    })
}

/// A chat line that is one of these commands (queued; `true`), or not.
pub fn command(line: &str) -> bool {
    match parse(line) {
        Some(c) => {
            OUT.lock().unwrap_or_else(|e| e.into_inner()).push(c);
            true
        }
        None => false,
    }
}

fn drain_commands(mut out: MessageWriter<GatherInput>, mut st: ResMut<VivariumScreen>, mut panel: Option<ResMut<CraftPanel>>) {
    if CLOSE.swap(false, std::sync::atomic::Ordering::Relaxed) {
        st.open = false;
    }
    let cmds = std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner()));
    for c in cmds {
        match c {
            RoomCmd::Act(a) => {
                out.write(GatherInput(a));
            }
            RoomCmd::OpenPlot => {
                if let Some(p) = panel.as_mut() {
                    p.set(Some((ROR_PLOT_STATION, StationKind::Potting)));
                }
            }
            RoomCmd::OpenVivarium => {
                if let Some(p) = panel.as_mut() {
                    p.set(None);
                }
                st.open = true;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// HL's screen
// ---------------------------------------------------------------------------

fn label(ui: &HlUi, id: &str) -> String {
    ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id))
}

fn secs(s: i64) -> String {
    if s >= 60 { format!("{}m {:02}s", s / 60, s % 60) } else { format!("{}s", s.max(0)) }
}

#[allow(clippy::too_many_arguments)]
fn build(
    mut commands: Commands,
    view: Res<CraftView>,
    mut st: ResMut<VivariumScreen>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut blocked: ResMut<InputBlocked>,
) {
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    if !st.open || (st.root.is_some() && (scale - st.built_scale).abs() > 0.01) {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.breed = None;
        if !st.open && st.blocking {
            st.blocking = false;
            blocked.0 = false;
        }
    }
    if !st.open {
        return;
    }
    if !st.blocking {
        st.blocking = true;
        blocked.0 = true;
    }
    ui.request(SCREEN);
    ui.request(BREED);
    ui.request(LEGEND_ITEM);
    let arts: Vec<String> = view.sync.beasts.iter().map(|b| creature_art(&b.species)).collect();
    ui.request_images(arts.iter().map(String::as_str));
    let ids: Vec<String> = view.sync.beasts.iter().flat_map(|b| [format!("{}_Byproduct", b.species.strip_suffix("Offspring").unwrap_or(&b.species)), "CreatureFeed".into(), "CreaturePettingBrush".into()]).collect();
    ui.request_icons(ids.iter().map(String::as_str));
    let glyphs = keys_ready(&mut ui, &KEYS);
    if st.root.is_some() || !theme.settled() || ui.ready(SCREEN).is_none() || ui.ready(BREED).is_none() || ui.ready(LEGEND_ITEM).is_none() || !glyphs {
        return;
    }
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL Vivarium screen"))).id();
    let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, SCREEN, Some(root), None, scale, sf) else { return };
    // Nothing in a Nab-Sack to move in (beasts go straight to their pens here): HL's inventory list stays empty.
    for hide in ["inventoryScroll", "BreedingWarningBox"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    if let Some(panel) = inst.get("ScreenLegend/ParentLegendPanel") {
        let l = |k: &str, f: &str| ui.loc(k).unwrap_or(f).to_owned();
        let items = [
            (&KEYS[0..1], l("Legend_Feed", "Feed")),
            (&KEYS[1..2], l("Legend_Groom", "Brush")),
            (&KEYS[2..3], l("Legend_HarvestByproduct", "Collect")),
            (&KEYS[3..4], l("Legend_Breed", "Breed")),
            (&KEYS[4..5], l("Legend_BackNoButton", "Back")),
        ];
        for (keys, text) in items {
            let node = Node { margin: UiRect::horizontal(px(12.0 * scale)), min_height: px(40.0 * scale), ..default() };
            if let Some((_, li)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(node), scale, sf) {
                bind_legend(&mut commands, &ui, &li, keys, &text, scale);
            }
        }
    }
    if let Some(e) = inst.get("ScreenLegend/CategoryLabel") {
        set_shown(&mut commands, e, false);
    }
    st.root = Some(root);
    st.inst = Some(inst);
    st.built_scale = scale;
    st.key = 0;
}

/// One `UI_BP_CreatureStatusSummary` (`prefix` = its path): HL's need widgets, the by-product, time left.
fn bind_status(commands: &mut Commands, ui: &HlUi, inst: &HlInstance, prefix: &str, b: &OwnedBeast, needs: bool, snow: i64) {
    let g = |n: &str| inst.get(&format!("{prefix}/{n}"));
    let base = b.species.strip_suffix("Offspring").unwrap_or(&b.species);
    if let Some(e) = g("FeedNeed") {
        set_shown(commands, e, needs && !fed(b));
    }
    if let (Some(e), Some(img)) = (g("FeedNeed/NeedIcon"), ui.icon("CreatureFeed")) {
        set_image(commands, e, img);
    }
    if let Some(e) = g("InteractionNeed") {
        set_shown(commands, e, needs && !brushed(b));
    }
    if let Some(e) = g("CooldownText") {
        let t = if b.byproduct_at <= snow { String::new() } else { secs(b.byproduct_at - snow) };
        set_text(commands, e, t);
    }
    if let (Some(e), Some(img)) = (g("ByproductWidget/ByproductIcon"), ui.icon(&format!("{base}_Byproduct"))) {
        set_image(commands, e, img);
    }
}

fn refresh(mut commands: Commands, time: Res<Time<Real>>, view: Res<CraftView>, inv: Res<PlayerInventory>, mut st: ResMut<VivariumScreen>, ui: Res<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let Some(inst) = st.inst.clone() else { return };
    let now = time.elapsed_secs();
    let snow = view.server_now(now);
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (format!("{:?}{:?}{:?}", view.sync.beasts, view.sync.vivarium, st.selected), view.last.as_ref().map(|l| l.1.to_bits()), snow, inv.items.len()).hash(&mut h);
        h.finish()
    };
    if key == st.key {
        return;
    }
    st.key = key;
    let set = |commands: &mut Commands, name: &str, s: String| {
        if let Some(e) = inst.get(name) {
            set_text(commands, e, s);
        }
    };
    let beasts = &view.sync.beasts;
    let viv = &view.sync.vivarium;
    let pens: u32 = viv.pens.iter().map(|p| p.1).sum();
    let mut species: Vec<&str> = beasts.iter().map(|b| b.species.as_str()).collect();
    species.sort();
    species.dedup();
    set(&mut commands, "activeBeastsCurrent", beasts.len().to_string());
    set(&mut commands, "activeBeastsMax", pens.to_string());
    set(&mut commands, "speciesCurrent", species.len().to_string());
    set(&mut commands, "speciesMax", (viv.pens.len() * 4).to_string());
    if let Some(e) = inst.get("NoCreaturesPanel") {
        set_shown(&mut commands, e, beasts.is_empty());
    }
    if st.selected.is_none_or(|s| !beasts.iter().any(|b| b.id == s)) {
        st.selected = beasts.first().map(|b| b.id);
    }
    for k in 0..CARDS {
        let card = format!("creature_{k}");
        let Some(ce) = inst.get(&card) else { continue };
        let Some(b) = beasts.get(k) else {
            set_shown(&mut commands, ce, false);
            continue;
        };
        set_shown(&mut commands, ce, true);
        set_opacity(&mut commands, ce, 1.0);
        let g = |n: &str| inst.get(&format!("{card}/{n}"));
        if let (Some(e), Some((img, _))) = (g("CreatureImage"), ui.image(&creature_art(&b.species))) {
            set_image(&mut commands, e, img);
        }
        if let Some(e) = g("CreatureNameText") {
            set_text(&mut commands, e, label(&ui, &b.species));
        }
        let status = if viv.needs && !fed(b) {
            ui.loc("Creature_Hungry").unwrap_or("Hungry").to_owned()
        } else if viv.needs && !brushed(b) {
            ui.loc("Creature_NeedsGrooming").unwrap_or("Wants brushing").to_owned()
        } else if b.byproduct_at <= snow {
            ui.loc("Menu_Ready").unwrap_or("Ready").to_owned()
        } else {
            String::new()
        };
        if let Some(e) = g("statusText") {
            set_text(&mut commands, e, status);
        }
        for (w, on) in [("CreatureGenderIcon", false), ("CreatureAlbinoIcon", b.variant == 4), ("Highlight", st.selected == Some(b.id)), ("newHighlight", false)] {
            if let Some(e) = g(w) {
                set_shown(&mut commands, e, on);
            }
        }
        bind_status(&mut commands, &ui, &inst, &format!("{card}/UI_BP_CreatureStatusSummary"), b, viv.needs, snow);
        if let Some(btn) = g("TheButton") {
            commands.entity(btn).insert(BeastPick(b.id));
        }
    }
    // The picked beast's details.
    let sel = st.selected.and_then(|s| beasts.iter().find(|b| b.id == s)).cloned();
    if let Some(e) = inst.get("detailsPanel") {
        set_shown(&mut commands, e, sel.is_some());
        set_opacity(&mut commands, e, 1.0);
    }
    let refused = view.last.as_ref().filter(|(r, at)| !r.ok && now - at < 5.0).map(|(r, _)| r.text.clone());
    if let Some(b) = &sel {
        set(&mut commands, "detailsPanel/detailsTitle", label(&ui, &b.species).to_uppercase());
        let pen = viv.pens.iter().find(|p| p.0 == b.biome).map(|p| format!("{} {}/{}", b.biome.strip_suffix("_Biome").unwrap_or(&b.biome), p.2, p.1)).unwrap_or_default();
        set(&mut commands, "detailsPanel/descriptionText", pen);
        for w in ["CreatureGenderIcon", "CreatureAlbinoIcon"] {
            if let Some(e) = inst.get(&format!("detailsPanel/{w}")) {
                set_shown(&mut commands, e, w == "CreatureAlbinoIcon" && b.variant == 4);
            }
        }
        bind_status(&mut commands, &ui, &inst, "detailsPanel/statusSummary", b, viv.needs, snow);
    }
    if let Some(e) = inst.get("detailsPanel/ErrorText") {
        set_shown(&mut commands, e, refused.is_some());
    }
    if let Some(t) = &refused {
        set(&mut commands, "detailsPanel/ErrorTextMain", t.clone());
    }
    // HL's breed button: two adults of the picked species, and the licence.
    let breedable = sel.as_ref().filter(|b| viv.licence && !b.species.ends_with("Offspring") && beasts.iter().filter(|x| x.species == b.species).count() >= 2).map(|b| b.species.clone());
    if st.breed.as_ref().map(|b| &b.1) != breedable.as_ref() {
        if let Some((e, _)) = st.breed.take() {
            commands.entity(e).despawn();
        }
        if let (Some(sp), Some(col)) = (breedable, inst.get("inventoryBeasts")) {
            let sf = win.single().map(|w| w.scale_factor()).unwrap_or(1.0);
            let scale = st.built_scale;
            let holder = Node { width: px(160.0 * scale), height: px(160.0 * scale), align_self: AlignSelf::Center, ..default() };
            if let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, BREED, Some(col), Some(holder), scale, sf) {
                set_opacity(&mut commands, h, 1.0);
                if let (Some(e), Some((img, _))) = (b.get("CreatureImage"), ui.image(&creature_art(&sp))) {
                    set_image(&mut commands, e, img);
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(BreedPick(sp.clone()));
                }
                st.breed = Some((h, sp));
            }
        }
    }
}

fn clicks(beasts: Query<(&Interaction, &BeastPick), Changed<Interaction>>, breeds: Query<(&Interaction, &BreedPick), Changed<Interaction>>, mut st: ResMut<VivariumScreen>, mut out: MessageWriter<GatherInput>) {
    if !st.open {
        return;
    }
    for (i, p) in &beasts {
        if matches!(i, Interaction::Pressed) && st.selected != Some(p.0) {
            st.selected = Some(p.0);
        }
    }
    for (i, b) in &breeds {
        if matches!(i, Interaction::Pressed) {
            out.write(GatherInput(GatherAction::Breed { species: b.0.clone() }));
        }
    }
}

fn keys(keys: Res<ButtonInput<KeyCode>>, view: Res<CraftView>, mut st: ResMut<VivariumScreen>, mut out: MessageWriter<GatherInput>) {
    if !st.open {
        return;
    }
    let sel = st.selected.and_then(|s| view.sync.beasts.iter().find(|b| b.id == s)).map(|b| b.species.clone());
    if keys.just_pressed(KeyCode::Escape) {
        st.open = false;
    } else if keys.just_pressed(KeyCode::KeyF) {
        out.write(GatherInput(GatherAction::Feed { beast: 0 }));
    } else if keys.just_pressed(KeyCode::KeyB) {
        out.write(GatherInput(GatherAction::Brush { beast: 0 }));
    } else if keys.just_pressed(KeyCode::KeyC) {
        out.write(GatherInput(GatherAction::CollectByproducts));
    } else if keys.just_pressed(KeyCode::KeyN)
        && let Some(sp) = sel
    {
        out.write(GatherInput(GatherAction::Breed { species: sp }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((drain_commands, build, refresh, clicks, keys).chain());
        s.initialize(&mut world).unwrap();
    }

    #[test]
    fn room_commands() {
        assert_eq!(parse("/room rent 2"), Some(RoomCmd::Act(GatherAction::PayRent { tier: 2 })));
        assert_eq!(parse("/room conjure composter"), Some(RoomCmd::Act(GatherAction::Conjure { generator: "Sanc_DungComposter".into() })));
        assert_eq!(parse("/room run hoppingpot Maxima"), Some(RoomCmd::Act(GatherAction::RunGenerator { generator: "Sanc_HoppingPot".into(), input: "Maxima".into() })));
        assert_eq!(parse("/room pens Forest"), Some(RoomCmd::Act(GatherAction::ExpandPen { biome: "Forest_Biome".into() })));
        assert_eq!(parse("/fence Mooncalf_Byproduct 4"), Some(RoomCmd::Act(GatherAction::FenceSell { item: "Mooncalf_Byproduct".into(), qty: 4 })));
        assert_eq!(parse("/room vivarium"), Some(RoomCmd::OpenVivarium));
        assert_eq!(parse("/trade Ada"), None);
        assert_eq!(creature_art("MooncalfOffspring"), "/Game/UI/Icons/Generated/UI_T_Mooncalf");
    }
}
