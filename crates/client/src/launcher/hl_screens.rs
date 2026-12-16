//! The front end's character select, server list and delete confirmation built from HL's own
//! front-end widgets (docs/design/hl-ui.md), bound to our data — the standing rule: HL's real
//! widgets wherever HL has them. [`ui`](super::ui)'s themed screens remain as the fallback
//! while these widgets load (or with `OPENHL_HLUI=0`).
//!
//! | Our screen | HL widget (`/Game/UI/...`) | Bound |
//! |---|---|---|
//! | Character select | `Menus/UI_BP_CharacterSelectButton` (the slots `UI_BP_FrontEnd_Menu`'s `characterList` holds) | `ButtonTitle` name, `dateInfo` house, `existingCharacter` / `newGame` states, `NewGameTitle` ("Locked - Membership" only on a server that reports membership slots) |
//! | Server list | `Menus/UI_BP_SavedGameButton` (the rows of HL's load-game list `UI_BP_LoadMenu`) | `MissionNameText` name, `SaveVersionText` ping, `SaveTypeText` status, `PlayTimeText` players, `placeText` address |
//! | Actions | `Menus/UI_BP_MenuTextButton` | label |
//! | Add-server field | `Common/Buttons/UI_BP_InputButton` | `inputText` |
//! | Confirm delete | `Common/Popup/UI_BP_GenericPopupScreen` | `popupTitle`, `popupBody`, buttons in `TooltipContentContainer` |
//! | Rename character (M11) | `UI_BP_GenericPopupScreen` + `UI_BP_InputButton` + `UI_BP_MenuTextButton` | `popupTitle`, `popupBody` (with the server's reason on failure), `inputText` |

use bevy::prelude::*;

use super::{
    Screen,
    ui::{Act, Focus, LauncherState},
};
use crate::{
    hlui::{
        HlUi,
        build::{desired_size, set_image, set_opacity, set_shown, set_text, set_tint, spawn_widget},
        creator::spawn_selection_frame,
    },
    ui_theme::{self, FontRole, UiTheme},
};

const SLOT_BUTTON: &str = "UI_BP_CharacterSelectButton";
const ROW_BUTTON: &str = "UI_BP_SavedGameButton";
const ACTION: &str = "UI_BP_MenuTextButton";
const INPUT: &str = "UI_BP_InputButton";
const POPUP: &str = "UI_BP_GenericPopupScreen";

/// HL's house crest for a save slot (`UI_BP_CharacterSelectButton/TheImage` is authored with
/// Slytherin's; HL swaps in the slot's house).
fn crest(house: shared::appearance::House) -> String {
    format!("/Game/UI/Icons/Misc/UI_T_House_{house:?}")
}

/// Requests the widgets `screen` draws; true once they're all decoded.
pub(super) fn ready(ui: &mut HlUi, screen: Screen, confirm: bool) -> bool {
    let names: &[&str] = match screen {
        Screen::Character if confirm => &[SLOT_BUTTON, ACTION, POPUP, INPUT],
        Screen::Character => &[SLOT_BUTTON, ACTION],
        Screen::Servers if confirm => &[ROW_BUTTON, ACTION, INPUT, POPUP],
        Screen::Servers => &[ROW_BUTTON, ACTION, INPUT],
        Screen::Settings => &[ACTION, INPUT],
        _ => return false,
    };
    for n in names {
        ui.request(n);
    }
    let crests: Vec<String> = if screen == Screen::Character { shared::appearance::House::ALL.iter().map(|h| crest(*h)).collect() } else { vec![] };
    ui.request_images(crests.iter().map(String::as_str));
    // A crest that fails to load must not hold the screen back: only wait while it is pending.
    names.iter().all(|n| ui.ready(n).is_some()) && crests.iter().all(|c| ui.image(c).is_some() || !ui.image_pending(c))
}

/// Row width in logical px that fits the launcher panel: HL's own scale, shrunk if the widget is wider.
fn fit(ui: &HlUi, name: &str, dpi: f32, avail: f32) -> f32 {
    let w = desired_size(ui, name).x.max(1.0);
    dpi.min(avail / w)
}

fn action_row(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, parent: Entity, items: &[(&str, Act, bool)], dpi: f32, sf: f32) {
    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(8.0 * dpi), flex_wrap: FlexWrap::Wrap, margin: UiRect::top(px(6.0 * dpi)), ..default() }, ChildOf(parent))).id();
    for (label, act, primary) in items {
        let w = (label.chars().count() as f32 * 11.0 + 90.0).max(170.0);
        let holder = Node { width: px(w * dpi), height: px(54.0 * dpi), flex_shrink: 0.0, ..default() };
        let Some((h, b)) = spawn_widget(commands, ui, theme, ACTION, Some(row), Some(holder), dpi, sf) else { continue };
        if let Some(e) = b.get("TheText") {
            set_text(commands, e, label.to_uppercase());
            if *primary {
                set_tint(commands, e, theme.gold);
            }
        }
        if let Some(e) = b.get("HorizontalBox_0") {
            set_shown(commands, e, false);
        }
        super::menu_button::attach_fx(commands, h, dpi, sf, *primary);
        if let Some(e) = b.get("TheButton") {
            // HL's hover animations, button materials and menu sounds (`menu_button`).
            commands.entity(e).insert((act.clone(), super::menu_button::HlMenuButton { holder: h }, crate::sfx::ui::UiSound));
        }
    }
}

fn wsize(windows: &Query<&Window>) -> (Vec2, f32) {
    windows.iter().next().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1280.0, 720.0), 1.0))
}

/// The house of a saved look, for the slot's sub-line and crest.
fn house_of(st: &LauncherState, name: &str) -> Option<shared::appearance::House> {
    let look = match &st.account {
        Some(a) => a.looks.get(name).cloned(),
        None => crate::appearance::load_character(name).ok(),
    };
    look.map(|l| l.house)
}

pub(super) fn character(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, panel: Entity, st: &LauncherState, windows: &Query<&Window>, s: f32) {
    let (win, sf) = wsize(windows);
    let dpi = ui.dpi_scale(win, sf);
    let k = fit(ui, SLOT_BUTTON, dpi, 640.0 * s);
    let (total, _) = st.slot_counts();
    let used = st.characters.len();
    if st.v3 {
        super::menu::header(commands, panel, theme, "Character", s);
    } else {
        commands.spawn((theme.text(if st.login_name.is_empty() { "Choose your character".to_owned() } else { format!("Welcome, {}", st.login_name) }, 24.0 * s, theme.gold, FontRole::Header), ChildOf(panel)));
        ui_theme::spawn_divider(commands, panel, theme, "divider", 240.0 * s);
        commands.spawn((theme.text(format!("{used} of {total} character slots used. Pick one, then Continue to choose a server."), 14.0 * s, theme.dim, FontRole::BodyItalic), ChildOf(panel)));
    }
    if let Some(a) = st.account.as_ref().filter(|a| !a.import_offer.is_empty()) {
        let line = if st.v3 { format!("Bring {} from this PC?", a.import_offer.join(", ")) } else { format!("Import your {} local character(s) ({}) to this account? This is offered once.", a.import_offer.len(), a.import_offer.join(", ")) };
        commands.spawn((theme.text(line, 15.0 * s, theme.gold, FontRole::Body), ChildOf(panel)));
        let skip = if st.v3 { "No thanks" } else { "Skip (don't ask again)" };
        action_row(commands, ui, theme, panel, &[("Import", Act::ImportLocal, true), (skip, Act::SkipImport, false)], k, sf);
    }
    // HL's slot list: existing characters, then empty slots (membership slots only where the
    // server reports any: `LauncherState::shown_slots`).
    let shown = st.shown_slots();
    let size = desired_size(ui, SLOT_BUTTON);
    let list = commands
        .spawn((
            super::ui::CharList,
            Node { flex_direction: FlexDirection::Column, row_gap: px(4.0 * k), margin: UiRect::vertical(px(4.0 * s)), max_height: px(330.0 * s), min_height: px(0), flex_shrink: 1.0, overflow: Overflow::scroll_y(), ..default() },
            ScrollPosition::default(),
            ChildOf(panel),
        ))
        .id();
    for i in 0..shown {
        let holder = Node { width: px(size.x * k), height: px(size.y * k), flex_shrink: 0.0, ..default() };
        let Some((h, b)) = spawn_widget(commands, ui, theme, SLOT_BUTTON, Some(list), Some(holder), k, sf) else { continue };
        let existing = st.characters.get(i);
        let locked = existing.is_none() && i >= total as usize;
        for (n, on) in [("existingCharacter", existing.is_some()), ("newGame", existing.is_none())] {
            if let Some(e) = b.get(n) {
                set_shown(commands, e, on);
            }
        }
        for n in ["houseFlag", "playerLevel", "outlineHighlight"] {
            if let Some(e) = b.get(n) {
                set_shown(commands, e, false);
            }
        }
        if let Some(name) = existing {
            if let Some(e) = b.get("ButtonTitle") {
                set_text(commands, e, name.clone());
            }
            let house = house_of(st, name);
            if let Some(e) = b.get("dateInfo") {
                set_text(commands, e, if st.lacks_family(name) { "Choose a family".to_owned() } else { house.map(|h| format!("{h:?}")).unwrap_or_default() });
            }
            if let (Some(e), Some((img, _))) = (b.get("TheImage"), house.and_then(|h| ui.image(&crest(h)))) {
                set_image(commands, e, img);
            }
            if i == st.char_sel {
                spawn_selection_frame(commands, theme, h, k);
            }
        } else if let Some(e) = b.get("NewGameTitle") {
            set_text(commands, e, if locked { "Locked - Membership".to_owned() } else if st.v3 { "New character".to_owned() } else { "Create new character".to_owned() });
        }
        if locked {
            set_opacity(commands, h, 0.45);
            if let Some(e) = b.get("plusIcon").or_else(|| b.get("newIcon")) {
                set_shown(commands, e, false);
            }
        }
        if let Some(btn) = b.get("TheButton") {
            match (existing.is_some(), locked) {
                (true, _) => {
                    commands.entity(btn).insert(Act::SelectCharacter(i));
                }
                (false, false) => {
                    commands.entity(btn).insert(Act::NewCharacter);
                }
                (false, true) => {}
            }
        }
    }
    let mut acts: Vec<(&str, Act, bool)> = vec![];
    if used < total as usize && !st.v3 {
        acts.push(("Create", Act::NewCharacter, false));
    }
    if used > 0 {
        acts.push((if st.v3 { "Customize" } else { "Edit" }, Act::EditCharacter, st.v3));
        acts.push(("Rename", Act::RenameCharacter, false));
        acts.push(("Delete", Act::DeleteCharacter, false));
        if !st.v3 {
            acts.push(("Continue", Act::ToPlayMenu, true));
        }
    }
    if !st.v3 {
        acts.push(("Settings", Act::ToSettings, false));
        acts.push((if st.account.is_some() { "Log out" } else { "Back" }, if st.account.is_some() { Act::Logout } else { Act::ToLogin }, false));
    }
    action_row(commands, ui, theme, panel, &acts, k, sf);
    if !st.status.is_empty() && !st.confirm_delete && !st.renaming {
        commands.spawn((theme.text(st.status.clone(), 14.0 * s, if st.job.is_some() { theme.dim } else { theme.error }, FontRole::Body), ChildOf(panel)));
    }
    if st.confirm_delete
        && let Some(name) = st.selected_character()
    {
        confirm_delete(commands, ui, theme, &name, dpi, sf);
    } else if st.renaming
        && let Some(name) = st.selected_character()
    {
        rename_popup(commands, ui, theme, st, &name, dpi, sf);
    }
}

/// Rename (M11, `POST /v1/characters/rename`) in HL's generic popup: HL's input field for the
/// new name, Rename / Cancel, and the server's reason when it refuses (name taken or invalid, the
/// character is in the game).
fn rename_popup(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, st: &LauncherState, name: &str, dpi: f32, sf: f32) {
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(60), super::ui::ConfirmRoot, Name::new("HL rename character"))).id();
    let Some((_, b)) = spawn_widget(commands, ui, theme, POPUP, Some(root), None, dpi, sf) else { return };
    if let Some(e) = b.get("popupTitle") {
        set_text(commands, e, "RENAME CHARACTER");
    }
    if let Some(e) = b.get("popupBody") {
        let mut body = format!("A new name for \"{name}\". Its look, inventory and progress stay with it.");
        if !st.status.is_empty() {
            body.push_str(&format!("

{}", st.status));
        }
        set_text(commands, e, body);
    }
    for n in ["PleaseWaitSection", "popupLegend"] {
        if let Some(e) = b.get(n) {
            set_shown(commands, e, false);
        }
    }
    let parent = b.get("TooltipContentContainer").unwrap_or(root);
    set_shown(commands, parent, true);
    input_field(commands, ui, theme, parent, &st.rename_typed, "new name (2-24 letters)", st.focus == Focus::Rename, Act::FocusRename, dpi.min(0.9), sf);
    let busy = st.job.is_some();
    action_row(commands, ui, theme, parent, &[(if busy { "Please wait..." } else { "Rename" }, Act::RenameConfirm, true), ("Cancel", Act::RenameCancel, false)], dpi, sf);
}

/// HL's generic popup as the delete confirmation: a full-screen modal over the launcher.
fn confirm_delete(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, name: &str, dpi: f32, sf: f32) {
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(60), super::ui::ConfirmRoot, Name::new("HL delete confirm"))).id();
    let Some((_, b)) = spawn_widget(commands, ui, theme, POPUP, Some(root), None, dpi, sf) else { return };
    if let Some(e) = b.get("popupTitle") {
        set_text(commands, e, "DELETE CHARACTER");
    }
    if let Some(e) = b.get("popupBody") {
        set_text(commands, e, format!("Permanently delete \"{name}\"? Its look, inventory and progress are lost for good."));
    }
    for n in ["PleaseWaitSection", "popupLegend"] {
        if let Some(e) = b.get(n) {
            set_shown(commands, e, false);
        }
    }
    let parent = b.get("TooltipContentContainer").unwrap_or(root);
    set_shown(commands, parent, true);
    action_row(commands, ui, theme, parent, &[("Delete", Act::DeleteCharacter, true), ("Cancel", Act::CancelDelete, false)], dpi, sf);
}


/// Forget certificate / Remove server, confirmed in HL's generic popup (as Delete character).
pub(super) fn server_confirm(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, c: &super::ui::ServerConfirm, dpi: f32, sf: f32) {
    // Dimmed behind (HL's popup is translucent; the browser's text must not read through it).
    let root = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.7)), GlobalZIndex(60), super::ui::ConfirmRoot, Name::new("HL server confirm")))
        .id();
    let Some((_, b)) = spawn_widget(commands, ui, theme, POPUP, Some(root), None, dpi, sf) else { return };
    let (title, body) = c.text();
    if let Some(e) = b.get("popupTitle") {
        set_text(commands, e, title);
    }
    if let Some(e) = b.get("popupBody") {
        set_text(commands, e, body);
    }
    for n in ["PleaseWaitSection", "popupLegend"] {
        if let Some(e) = b.get(n) {
            set_shown(commands, e, false);
        }
    }
    let parent = b.get("TooltipContentContainer").unwrap_or(root);
    set_shown(commands, parent, true);
    action_row(commands, ui, theme, parent, &[(c.confirm_label(), Act::ConfirmServerAction, true), ("Cancel", Act::CancelServerAction, false)], dpi, sf);
}

/// HL's text field (`UI_BP_InputButton`) showing `value` (or a dim `placeholder`), a caret
/// when focused; clicking it sends `act`.
fn input_field(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, parent: Entity, value: &str, placeholder: &str, focused: bool, act: Act, k: f32, sf: f32) {
    // `UI_BP_InputButton`'s root is a bare canvas (no desired size of its own: sized from it,
    // the field collapsed to a sliver left of ADD, testqueue frontend-2); its `inputButton`
    // stretches across the width at 60 units tall, so the holder gives it HL's 500-wide field.
    let w = desired_size(ui, INPUT);
    let field_w = if w.x >= 200.0 { w.x.min(520.0) } else { 500.0 };
    let field_h = w.y.max(60.0);
    let holder = Node { width: px(field_w * k), height: px(field_h * k), flex_shrink: 0.0, ..default() };
    let Some((_, b)) = spawn_widget(commands, ui, theme, INPUT, Some(parent), Some(holder), k, sf) else { return };
    if let Some(e) = b.get("inputText") {
        let placeholder_shown = value.is_empty() && !focused;
        let shown = if placeholder_shown { placeholder.to_owned() } else { format!("{value}{}", if focused { "_" } else { "" }) };
        set_text(commands, e, shown);
        if placeholder_shown {
            set_tint(commands, e, theme.dim);
        }
        // Slate draws a single-line editable text vertically centred in its box, inset from
        // the frame; bevy_ui lays text out from the top of its node, so the canvas-filling
        // node put HL's 24 pt line on the field's top edge under the frame art ("piay",
        // testqueue frontend-3). Place the line at the middle of the 60-unit field instead.
        let line = 24.0 * 4.0 / 3.0 * 1.2;
        let (top, inset) = (((field_h - line) * 0.5).max(0.0) * k, 16.0 * k);
        commands.entity(e).queue(move |mut ew: EntityWorldMut| {
            if let Some(mut n) = ew.get_mut::<Node>() {
                n.top = px(top);
                n.bottom = Val::Auto;
                n.height = Val::Auto;
                n.left = px(inset);
                n.right = px(inset);
            }
        });
    }
    if let Some(e) = b.get("inputButton") {
        commands.entity(e).insert(act);
    }
}

