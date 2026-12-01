//! The creator's house step: HL's own `UI_BP_HouseSelection` screen (`UniformGridPanel` of four
//! `UI_BP_HouseSelectButton` instances named `gryffindor` / `hufflepuff` / `ravenclaw` /
//! `slytherin`) with HL's real crest art (`/Game/UI/Icons/Misc/UI_T_<House>_Large[_HL]`,
//! confirmed present in the install — `openhl assets probe`, 2026-10-02).
//!
//! HL's own per-house icon swap runs in a Blueprint construction script we don't execute
//! (docs/design/hl-ui.md "Blueprint graphs never run"), so each named button keeps the class
//! default (`UI_T_Gryffindor_Large`) until we override it here by the instance's own name —
//! the same per-id icon override pattern `vendor`/`inventory` use for gear icons, just by a
//! fixed house name instead of a looked-up item id.
//!
//! Chosen at character creation (docs/design/progression.md "players choose their house at
//! character creation"): sets `Appearance::house`, which M8 already persists as the
//! `characters.house` column (`server::store::sqlite::house_of`) for the school-life agent's
//! house points / common rooms — this module only ever writes `Appearance::house`, never that
//! column directly, so there is nothing to coordinate beyond picking the value.

use bevy::prelude::*;
use shared::appearance::House;

use super::HlUi;
use super::build::{set_image, set_opacity, set_shown, spawn_widget};
use crate::ui_theme::UiTheme;

pub const HOUSE_SELECT: &str = "UI_BP_HouseSelection";
pub const HOUSE_BUTTON: &str = "UI_BP_HouseSelectButton";

const HOUSES: [(House, &str); 4] = [(House::Gryffindor, "Gryffindor"), (House::Hufflepuff, "Hufflepuff"), (House::Ravenclaw, "Ravenclaw"), (House::Slytherin, "Slytherin")];

fn crest_path(name: &str, hover: bool) -> String {
    format!("/Game/UI/Icons/Misc/UI_T_{name}_Large{}", if hover { "_HL" } else { "" })
}

/// Requests the screen's widgets and every house's crest art; true once the screen itself is
/// ready (crests stream in separately — tiles show HL's class-default crest, then swap, same as
/// a gear tile waiting on `ui.icon`).
pub fn ready(ui: &mut HlUi) -> bool {
    ui.request(HOUSE_SELECT);
    ui.request(HOUSE_BUTTON);
    for (_, name) in HOUSES {
        let (a, b) = (crest_path(name, false), crest_path(name, true));
        ui.request_images([a.as_str(), b.as_str()]);
    }
    ui.ready(HOUSE_SELECT).is_some()
}

/// Whether every house's crest art has arrived (the caller keeps redrawing until this is true,
/// same pattern as the loading-indicator / icon-retry checks elsewhere in the creator).
pub fn crests_ready(ui: &HlUi) -> bool {
    HOUSES.iter().all(|(_, name)| ui.image(&crest_path(name, false)).is_some() && ui.image(&crest_path(name, true)).is_some())
}

/// Spawns HL's house grid as a child of `parent`; returns each house's clickable button.
pub fn spawn(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, parent: Entity, selected: House, scale: f32, phys: f32) -> Option<(Entity, Vec<(Entity, House)>)> {
    // HL's screen is built for the full 1080p canvas: its two rows of crests are ~440 px tall and
    // grow out of the middle of their box, so at full scale they overran the content pane (under
    // the nav bar above, over the action buttons below — creator-2). Build it at half scale
    // into a pane tall enough for both rows.
    // rc162: the crests overflow the 250-unit pane above (about 60 units) and below, and the creator's column cut both
    // rows: the pane starts 60 units lower and is 290 tall (`OPENHL_CREATOR_LAYOUT=0`: as before).
    let lay = super::creator::layout_on();
    let holder = Node { width: px(560.0 * scale), height: px(if lay { 290.0 } else { 250.0 } * scale), margin: UiRect::top(px(if lay { 60.0 * scale } else { 0.0 })), flex_shrink: 0.0, ..default() };
    let (root, inst) = spawn_widget(commands, ui, theme, HOUSE_SELECT, Some(parent), Some(holder), scale * 0.5, phys)?;
    // HL plays this full-screen over gameplay with a dark blur behind it; our own creator frame
    // already provides the backdrop.
    for n in ["boxBlur", "blackScrim"] {
        if let Some(e) = inst.get(n) {
            set_shown(commands, e, false);
        }
    }
    let mut clicks = vec![];
    for (house, name) in HOUSES {
        let key = name.to_ascii_lowercase();
        let sel = house == selected;
        if let Some(e) = inst.get(&format!("{key}/buttonIcon")) {
            if let Some((img, _)) = ui.image(&crest_path(name, false)) {
                set_image(commands, e, img);
            }
            // HL fades the unselected crests back (its hideHighlight animation, which we don't
            // play): dim them so the chosen house reads at a glance.
            set_opacity(commands, e, if sel { 1.0 } else { 0.55 });
        }
        // HL's showHighlight animation fades these in; with no animation running they stay at
        // their authored opacity 0, so show *and* force opaque (creator-2: no crest looked selected).
        if let Some(e) = inst.get(&format!("{key}/buttonHighlight")) {
            if let Some((img, _)) = ui.image(&crest_path(name, true)) {
                set_image(commands, e, img);
            }
            set_shown(commands, e, sel);
            set_opacity(commands, e, if sel { 1.0 } else { 0.0 });
        }
        if let Some(e) = inst.get(&format!("{key}/highlightFlame")) {
            set_shown(commands, e, sel);
            set_opacity(commands, e, if sel { 1.0 } else { 0.0 });
        }
        if let Some(e) = inst.get(&format!("{key}/theButton")) {
            if sel {
                super::creator::spawn_selection_frame(commands, theme, e, scale);
            }
            clicks.push((e, house));
        }
    }
    Some((root, clicks))
}
