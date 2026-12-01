//! HL's collections page (`UI_BP_FG_Collections`: ten `UI_BP_COLButton` category cards with
//! HL's card art and counts, and the category description panel). `L` opens it (the old
//! collection log stays behind `OPENHL_HLUI=0`), `Esc` closes; clicking a card shows HL's
//! title and description for it, with our per-kind breakdown.
//!
//! Counts come from [`CollectionCounts`], which any feature fills for its HL category
//! (`Exploration`, `Gear`, `Potions`, `Beasts`, `Seeds`, `Brooms`, `Wands`, `Traits`, `Enemies`,
//! `Conjuration`): a card shows once its category has an entry. This module fills
//! Exploration (our collectibles), Gear and Potions (the bag) itself.

use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::build::{HlInstance, set_opacity, set_shown, set_text, spawn_widget};
use crate::camera::InputBlocked;
use crate::ui_theme::UiTheme;

pub const COLLECTIONS: &str = "UI_BP_FG_Collections";
pub const CATEGORIES: [&str; 10] = ["Potions", "Enemies", "Gear", "Exploration", "Beasts", "Traits", "Wands", "Conjuration", "Seeds", "Brooms"];

/// Found / total per HL collection category (`None` total = unknown, shown without "/ max"),
/// plus breakdown lines for its description panel.
#[derive(Resource, Default)]
pub struct CollectionCounts(pub BTreeMap<&'static str, (u32, Option<u32>, Vec<String>)>);

#[derive(Resource, Default)]
pub struct HlCollectionsUi {
    pub open: bool,
    pub selected: Option<&'static str>,
    root: Option<Entity>,
    inst: Option<HlInstance>,
    key: u64,
    built_scale: f32,
}

#[derive(Component, Clone, Copy)]
struct Card(&'static str);

/// HL's card art per category (`UI_T_Collections_*`, an icon id).
fn card_art(c: &str) -> &'static str {
    match c {
        "Potions" => "Collections_Potions",
        "Enemies" => "Collections_Enemies",
        "Gear" => "Collections_Gear",
        "Exploration" => "Collections_PointsOfInterest",
        "Beasts" => "Collections_Beasts",
        "Traits" => "Collections_Traits",
        "Wands" => "Collections_Wands",
        "Conjuration" => "Collections_Conjurations",
        "Seeds" => "Collections_Plants",
        "Brooms" => "Collections_Brooms",
        _ => "Collections_Generic",
    }
}

pub fn register(app: &mut App) {
    app.init_resource::<HlCollectionsUi>().init_resource::<CollectionCounts>().add_systems(Update, (toggle, fill_counts, build, refresh, clicks).chain().in_set(crate::net::NetSet));
}

fn toggle(keys: Res<ButtonInput<KeyCode>>, mut st: ResMut<HlCollectionsUi>, mut blocked: ResMut<InputBlocked>, mut ui: ResMut<HlUi>) {
    if keys.just_pressed(crate::bindings::key(crate::bindings::Act::Collections)) && (st.open || !blocked.0) {
        st.open = !st.open;
        st.selected = None;
        blocked.0 = st.open;
    } else if st.open && keys.just_pressed(KeyCode::Escape) {
        st.open = false;
        blocked.0 = false;
    }
    if st.open {
        ui.request(COLLECTIONS);
        ui.request_icons(CATEGORIES.iter().map(|c| card_art(c)));
    }
}

fn fill_counts(mut counts: ResMut<CollectionCounts>, progress: Option<Res<crate::collect::progress::Progress>>, inv: Option<Res<crate::inventory::PlayerInventory>>) {
    if let Some(p) = progress.filter(|p| p.is_changed()) {
        let kinds = [("field_guide_page", "Field Guide Pages"), ("moth_painting", "Moth Paintings"), ("astronomy_table", "Astronomy Tables"), ("demiguise_statue", "Demiguise Statues"), ("balloon", "Balloons")];
        let lines = kinds.iter().map(|(k, n)| format!("{n}: {}", p.count(k))).collect();
        counts.0.insert("Exploration", (p.found.len() as u32, None, lines));
    }
    if let Some(inv) = inv.filter(|i| i.is_changed()) {
        let mut gear: Vec<&str> = inv.items.iter().map(|s| s.id.as_str()).filter(|id| crate::inventory::is_gear(id)).chain(inv.equipped.iter().flatten().map(String::as_str)).collect();
        gear.sort_unstable();
        gear.dedup();
        counts.0.insert("Gear", (gear.len() as u32, None, vec![]));
        let potions = inv.items.iter().filter(|s| shared::inventory::consumable(&s.id).is_some()).count() as u32;
        counts.0.insert("Potions", (potions, None, vec![]));
    }
}

fn build(mut commands: Commands, mut st: ResMut<HlCollectionsUi>, ui: Res<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    if !st.open || (st.root.is_some() && (scale - st.built_scale).abs() > 0.01) {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        if !st.open {
            return;
        }
    }
    if st.root.is_some() || !theme.settled() || ui.ready(COLLECTIONS).is_none() {
        return;
    }
    let root = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, BackgroundColor(Color::srgba(0.02, 0.02, 0.04, 0.88)), GlobalZIndex(500), Name::new("HL collections")))
        .id();
    let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, COLLECTIONS, Some(root), None, scale, sf) else { return };
    for c in CATEGORIES {
        if let Some(b) = inst.get(&format!("button_{c}/TheButton")) {
            commands.entity(b).insert(Card(c));
        }
        for hide in ["newIndicator", "magicParticles"] {
            if let Some(e) = inst.get(&format!("button_{c}/{hide}")) {
                set_shown(&mut commands, e, false);
            }
        }
    }
    st.root = Some(root);
    st.inst = Some(inst);
    st.built_scale = scale;
    st.key = 0;
}

fn refresh(mut commands: Commands, mut st: ResMut<HlCollectionsUi>, ui: Res<HlUi>, counts: Res<CollectionCounts>) {
    let Some(inst) = st.inst.clone() else { return };
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (st.selected, format!("{:?}", counts.0), CATEGORIES.iter().filter(|c| ui.icon(card_art(c)).is_some()).count()).hash(&mut h);
        h.finish()
    };
    if key == st.key {
        return;
    }
    st.key = key;
    for c in CATEGORIES {
        let entry = counts.0.get(c);
        if let Some(e) = inst.get(&format!("button_{c}")) {
            set_shown(&mut commands, e, entry.is_some());
        }
        let Some((n, max, _)) = entry else { continue };
        if let (Some(e), Some(img)) = (inst.get(&format!("button_{c}/buttonImage")), ui.icon(card_art(c))) {
            super::build::set_image(&mut commands, e, img);
        }
        if let Some(e) = inst.get(&format!("button_{c}/currentCount")) {
            set_text(&mut commands, e, n.to_string());
        }
        for (w, show) in [("slash", max.is_some()), ("maxCount", max.is_some())] {
            if let Some(e) = inst.get(&format!("button_{c}/{w}")) {
                set_shown(&mut commands, e, show);
            }
        }
        if let (Some(e), Some(m)) = (inst.get(&format!("button_{c}/maxCount")), max) {
            set_text(&mut commands, e, m.to_string());
        }
    }
    let sel = st.selected.or_else(|| counts.0.keys().next().copied());
    if let Some(panel) = inst.get("categoryDescription") {
        set_shown(&mut commands, panel, sel.is_some());
        set_opacity(&mut commands, panel, 1.0);
    }
    if let Some(c) = sel {
        if let Some(e) = inst.get("mainCategoryTitle") {
            set_text(&mut commands, e, ui.loc(&format!("Category_{c}")).unwrap_or(c).to_uppercase());
        }
        let mut desc = ui.loc(&format!("Category_{c}_desc")).unwrap_or("").to_owned();
        if let Some((_, _, lines)) = counts.0.get(c)
            && !lines.is_empty()
        {
            desc = format!("{desc}\n\n{}", lines.join("    "));
        }
        if let Some(e) = inst.get("mainCategoryDescription") {
            set_text(&mut commands, e, desc);
        }
    }
}

fn clicks(q: Query<(&Interaction, &Card), Changed<Interaction>>, mut st: ResMut<HlCollectionsUi>) {
    for (i, c) in &q {
        if matches!(i, Interaction::Pressed | Interaction::Hovered) && st.selected != Some(c.0) {
            st.selected = Some(c.0);
        }
    }
}
