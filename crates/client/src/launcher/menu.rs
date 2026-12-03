//! RC66 (docs/design/launcher.md "Launcher v3"): the main menu, the sub-screens' header and the
//! account screen's themed stand-in (HL's own widgets draw it once they're in: `hl_screens::account`).
//!
//! The main menu is one short column under the OpenHL lockup: PLAY, Servers, Character, Settings,
//! Quit, HL's own menu buttons at one width; a newer OpenHL's glowing update button sits right under
//! PLAY (after a crash: above it). While PLAY works, its place shows one line (the
//! realm's state, updated in place every frame: [`flow_line`]) and Cancel; a failure shows one
//! sentence and the one button that fixes it.

// UI builders take many parameters.
#![allow(clippy::too_many_arguments)]

use bevy::prelude::*;

use super::{
    Screen,
    flow::Phase,
    ui::{Act, Focus, LauncherState},
};
use crate::ui_theme::{FontRole, UiTheme};

/// The line under/in place of PLAY: its text follows the flow every frame (the countdown).
#[derive(Component)]
pub(super) struct FlowLine;

/// v3's own buttons (main menu, account screen): centred labels in HL's header face; the primary one
/// gold-filled, the rest a dark plate with a gold line, links bare text. Hover: [`btn_visuals`].
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Btn {
    Primary,
    Normal,
    Link,
}

/// A v3 button `w` x `h` px (`h` 0: a link, sized to its text).
pub(super) fn btn(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, act: Act, kind: Btn, w: f32, h: f32, s: f32) -> Entity {
    let (size, color) = match kind {
        Btn::Primary => (21.0 * s, Color::srgb(0.08, 0.06, 0.03)),
        Btn::Normal => (18.0 * s, theme.text),
        Btn::Link => (15.0 * s, theme.dim),
    };
    let node = if kind == Btn::Link {
        Node { padding: UiRect::axes(px(6.0 * s), px(4.0 * s)), justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() }
    } else {
        Node { width: px(w), height: px(h), justify_content: JustifyContent::Center, align_items: AlignItems::Center, border: UiRect::all(px(1.0)), border_radius: BorderRadius::all(px(6.0 * s)), flex_shrink: 0.0, ..default() }
    };
    let b = commands.spawn((Button, act, kind, crate::sfx::ui::UiSound, node, BackgroundColor(Color::NONE), BorderColor::all(Color::NONE), ChildOf(parent))).id();
    let text = if kind == Btn::Link { label.to_owned() } else { label.to_uppercase() };
    commands.spawn((theme.text(text, size, color, if kind == Btn::Link { FontRole::Body } else { FontRole::Header }), TextLayout::justify(Justify::Center), Pickable::IGNORE, ChildOf(b)));
    b
}

/// Hover / press looks of [`Btn`]s.
pub(super) fn btn_visuals(theme: Res<UiTheme>, mut q: Query<(&Interaction, &Btn, &mut BackgroundColor, &mut BorderColor, &Children), Or<(Changed<Interaction>, Added<Btn>)>>, mut texts: Query<&mut TextColor>) {
    for (i, kind, mut bg, mut border, kids) in &mut q {
        let hot = matches!(i, Interaction::Hovered | Interaction::Pressed);
        let (b, line, text) = match kind {
            Btn::Primary => (theme.gold.with_alpha(if hot { 1.0 } else { 0.86 }), theme.gold, Color::srgb(0.08, 0.06, 0.03)),
            Btn::Normal => (if hot { Color::srgba(0.10, 0.12, 0.22, 0.92) } else { Color::srgba(0.03, 0.04, 0.09, 0.78) }, theme.gold.with_alpha(if hot { 0.95 } else { 0.45 }), if hot { theme.gold } else { theme.text }),
            Btn::Link => (Color::NONE, Color::NONE, if hot { theme.gold } else { theme.dim }),
        };
        bg.0 = b;
        *border = BorderColor::all(line);
        for k in kids.iter() {
            if let Ok(mut c) = texts.get_mut(k) {
                c.0 = text;
            }
        }
    }
}

/// A text field's height (px at scale 1). Fixed: a crowded form never squeezes its fields.
pub(super) const FIELD_H: f32 = 44.0;

/// A text field: a dark well with a thin neutral line (gold when focused). Empty fields show their
/// placeholder, focused or not.
pub(super) fn field(commands: &mut Commands, parent: Entity, theme: &UiTheme, value: &str, placeholder: &str, act: Act, focused: bool, w: f32, s: f32) {
    field_sized(commands, parent, theme, value, placeholder, act, focused, w, FIELD_H * s, 18.0 * s, s);
}

/// [`field`] at `h` px tall with `font` px text (the server list's compact Search / address fields).
pub(super) fn field_sized(commands: &mut Commands, parent: Entity, theme: &UiTheme, value: &str, placeholder: &str, act: Act, focused: bool, w: f32, h: f32, font: f32, s: f32) {
    let b = commands
        .spawn((
            Button,
            act,
            Node {
                width: px(w),
                height: px(h),
                flex_shrink: 0.0,
                padding: UiRect::horizontal(px(12.0 * s)),
                align_items: AlignItems::Center,
                border: UiRect::all(px(1.0)),
                border_radius: BorderRadius::all(px(6.0 * s)),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.42)),
            BorderColor::all(if focused { theme.gold.with_alpha(0.9) } else { Color::srgba(1.0, 1.0, 1.0, 0.22) }),
            ChildOf(parent),
        ))
        .id();
    let (t, c) = if value.is_empty() { (placeholder.to_owned(), theme.dim) } else { (format!("{value}{}", if focused { "_" } else { "" }), theme.text) };
    commands.spawn((theme.text(t, font, c, FontRole::Body), TextLayout { linebreak: bevy::text::LineBreak::NoWrap, ..default() }, Pickable::IGNORE, ChildOf(b)));
}

/// The main menu's widths and heights (px at scale 1).
const MENU_W: f32 = 300.0;
const PLAY_W: f32 = 340.0;
const MENU_H: f32 = 48.0;
const PLAY_H: f32 = 60.0;

/// One line of PLAY's state (gold while working, the error colour on a failure).
fn status_line(commands: &mut Commands, parent: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let phase = &st.flow.machine.phase;
    let color = if matches!(phase, Phase::Failed(_)) { theme.error } else { theme.gold };
    let text = phase.line(st.flow.machine.eta_left(st.now()));
    commands.spawn((theme.text(text, 18.0 * s, color, FontRole::Body), FlowLine, Node { margin: UiRect::vertical(px(4.0 * s)), ..default() }, ChildOf(parent)));
}

pub(super) fn main_menu(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    if st.recovery_shown.is_some() || st.server_confirm.is_some() || st.update.asking() {
        // A modal is up (`modal`): the menu waits under it, not through it.
        return;
    }
    let col = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(10.0 * s), width: percent(100), ..default() }, ChildOf(panel))).id();
    match &st.flow.machine.phase {
        p if p.busy() => {
            status_line(commands, col, st, theme, s);
            btn(commands, col, theme, "Cancel", Act::CancelPlay, Btn::Normal, PLAY_W * s, PLAY_H * s, s);
            update_slot(commands, col, st, theme, s);
        }
        Phase::Failed(f) => {
            status_line(commands, col, st, theme, s);
            let label = if f.action() == super::flow::FailAction::Update && !super::flow::can_update() { "Try again" } else { f.action_label() };
            btn(commands, col, theme, label, Act::FailAction, Btn::Primary, PLAY_W * s, PLAY_H * s, s);
            update_slot(commands, col, st, theme, s);
        }
        // A newer OpenHL after a session that ended badly (`launcher::update`): the update first,
        // Play still one click away.
        _ if st.update.first() => {
            let line = st.update.line().unwrap_or_default();
            update_btn(commands, col, theme, &line, Btn::Primary, PLAY_W * s, PLAY_H * s, s);
            btn(commands, col, theme, "Play", Act::Play, Btn::Normal, MENU_W * s, MENU_H * s, s);
        }
        _ => {
            btn(commands, col, theme, "Play", Act::Play, Btn::Primary, PLAY_W * s, PLAY_H * s, s);
            update_slot(commands, col, st, theme, s);
        }
    }
    // A breath between PLAY and the rest.
    commands.spawn((Node { height: px(10.0 * s), ..default() }, ChildOf(col)));
    for (label, act) in [("Servers", Act::Tab(Screen::Servers)), ("Character", Act::Tab(Screen::Character)), ("Settings", Act::Tab(Screen::Settings)), ("Quit", Act::Quit)] {
        btn(commands, col, theme, label, act, Btn::Normal, MENU_W * s, MENU_H * s, s);
    }
    if !st.status.is_empty() {
        commands.spawn((theme.text(st.status.clone(), 15.0 * s, theme.error, FontRole::Body), ChildOf(col)));
    }
}

/// Under PLAY, a newer OpenHL (`launcher::update`): "Update to X", glowing; "Updating…" once pressed.
fn update_slot(commands: &mut Commands, col: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let Some(line) = st.update.line() else { return };
    if st.update.updating {
        commands.spawn((theme.text(line, 16.0 * s, theme.gold, FontRole::Body), ChildOf(col)));
    } else {
        update_btn(commands, col, theme, &line, Btn::Normal, MENU_W * s, MENU_H * s, s);
    }
}

/// The update button: opens its popup ([`update_modal`]); a soft gold glow ([`update_glow`]).
fn update_btn(commands: &mut Commands, col: Entity, theme: &UiTheme, label: &str, kind: Btn, w: f32, h: f32, s: f32) {
    let b = btn(commands, col, theme, label, Act::UpdateOpen, kind, w, h, s);
    commands.entity(b).insert((UpdateGlow, BoxShadow::new(theme.gold.with_alpha(GLOW.0), px(0), px(0), px(1.0 * s), px(16.0 * s))));
}

/// The update button's glow: gold breathing between these alphas every [`GLOW_S`]; brighter hovered.
#[derive(Component)]
pub(super) struct UpdateGlow;
const GLOW: (f32, f32) = (0.18, 0.42);
const GLOW_HOT: f32 = 0.6;
const GLOW_S: f32 = 2.0;

fn glow_alpha(t: f32, hot: bool) -> f32 {
    if hot {
        return GLOW_HOT;
    }
    let k = 0.5 - 0.5 * (t * std::f32::consts::TAU / GLOW_S).cos();
    GLOW.0 + (GLOW.1 - GLOW.0) * k
}

/// Breathes [`UpdateGlow`]'s shadow (only its colour: [`btn_visuals`] keeps the button's own looks).
pub(super) fn update_glow(time: Res<Time>, theme: Res<UiTheme>, mut q: Query<(&Interaction, &mut BoxShadow), With<UpdateGlow>>) {
    for (i, mut sh) in &mut q {
        let c = theme.gold.with_alpha(glow_alpha(time.elapsed_secs(), matches!(i, Interaction::Hovered | Interaction::Pressed)));
        for st in &mut sh.0 {
            st.color = c;
        }
    }
}

/// The notes' height before they scroll (px at scale 1).
const NOTES_H: f32 = 250.0;

/// The update's popup: "OpenHL <version>", the release's notes (scrolling when long), Update / Later.
pub(super) fn update_modal(commands: &mut Commands, theme: &UiTheme, r: &super::update::Release, top: f32, s: f32) {
    use super::update::NoteLine;
    let p = modal_panel(commands, theme, &format!("OpenHL {}", r.version), top, s);
    let lines = super::update::note_lines(&r.notes);
    if !lines.is_empty() {
        let list = commands
            .spawn((
                super::shell::ScrollList,
                Interaction::default(),
                Node { flex_direction: FlexDirection::Column, row_gap: px(6.0 * s), width: percent(100), max_height: px(NOTES_H * s), min_height: px(0), overflow: Overflow::scroll_y(), ..default() },
                ScrollPosition::default(),
                ChildOf(p),
            ))
            .id();
        for (i, l) in lines.into_iter().enumerate() {
            match l {
                NoteLine::Head(h) => {
                    commands.spawn((theme.text(h, 17.0 * s, theme.gold, FontRole::Header), Node { margin: UiRect::top(px(if i > 0 { 8.0 * s } else { 0.0 })), ..default() }, ChildOf(list)));
                }
                NoteLine::Item(t) => {
                    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(8.0 * s), width: percent(100), ..default() }, ChildOf(list))).id();
                    commands.spawn((theme.text("•", 15.0 * s, theme.gold, FontRole::Body), ChildOf(row)));
                    commands.spawn((theme.text(t, 15.0 * s, theme.text, FontRole::Body), Node { flex_grow: 1.0, flex_shrink: 1.0, min_width: px(0), ..default() }, ChildOf(row)));
                }
                NoteLine::Text(t) => {
                    commands.spawn((theme.text(t, 15.0 * s, theme.text, FontRole::Body), ChildOf(list)));
                }
            }
        }
    }
    modal_buttons(commands, p, &[("Update", Act::UpdateNow, true), ("Later", Act::UpdateLater, false)], s);
}

/// A modal over the launcher: a dim scrim, one plain panel with a title, the body lines (the first
/// can be the big one: a code), and its buttons (the recovery code, Trust it). `top`: the window's
/// band the modal must stay under (the lockup: [`modal_top`]).
pub(super) fn modal(commands: &mut Commands, theme: &UiTheme, title: &str, big: Option<&str>, body: &str, buttons: &[(&str, Act, bool)], top: f32, s: f32) {
    let p = modal_panel(commands, theme, title, top, s);
    if let Some(b) = big {
        commands.spawn((theme.text(b, 30.0 * s, theme.text, FontRole::Header), ChildOf(p)));
    }
    commands.spawn((theme.text(body, 16.0 * s, theme.text, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(p)));
    modal_buttons(commands, p, buttons, s);
}

/// A modal's buttons, in one row (HL's menu buttons).
fn modal_buttons(commands: &mut Commands, p: Entity, buttons: &[(&str, Act, bool)], s: f32) {
    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(10.0 * s), margin: UiRect::top(px(6.0 * s)), ..default() }, ChildOf(p))).id();
    for (label, act, primary) in buttons {
        let act = act.clone();
        super::menu_button::spawn(commands, row, label, *primary, false, s, Box::new(move |e| {
            e.insert(act.clone());
        }));
    }
}

/// The Report dialog over the server list: the five reasons, the details, Send / Cancel; then
/// one line (sending, the refusal) or, once sent, the confirmation and Done.
pub(super) fn report_modal(commands: &mut Commands, theme: &UiTheme, f: &super::directory::ReportForm, focused: bool, s: f32) {
    use super::directory::{Reason, ReportStage};
    let p = modal_panel(commands, theme, &format!("Report {}", f.name), 0.0, s);
    if f.stage == ReportStage::Sent {
        commands.spawn((theme.text("Report sent.", 16.0 * s, theme.text, FontRole::Body), ChildOf(p)));
        modal_buttons(commands, p, &[("Done", Act::CloseReport, true)], s);
        return;
    }
    let reasons = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, justify_content: JustifyContent::Center, column_gap: px(8.0 * s), row_gap: px(8.0 * s), ..default() }, ChildOf(p))).id();
    for r in Reason::ALL {
        let kind = if f.reason == Some(r) { Btn::Primary } else { Btn::Normal };
        btn(commands, reasons, theme, r.label(), Act::ReportReason(r), kind, 210.0 * s, 42.0 * s, s);
    }
    // The field shows the end of long details (the part being typed).
    let n = f.details.chars().count();
    let shown = if n > 44 { format!("…{}", f.details.chars().skip(n - 43).collect::<String>()) } else { f.details.clone() };
    field(commands, p, theme, &shown, "Details", Act::FocusReportDetails, focused, 440.0 * s, s);
    match &f.stage {
        ReportStage::Sending => {
            commands.spawn((theme.text("Sending…", 15.0 * s, theme.gold, FontRole::Body), ChildOf(p)));
        }
        ReportStage::Failed(why) => {
            commands.spawn((theme.text(why.clone(), 15.0 * s, theme.error, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(p)));
        }
        _ => {}
    }
    modal_buttons(commands, p, &[("Send", Act::SendReport, true), ("Cancel", Act::CloseReport, false)], s);
}

/// Under the link confirmation's server list: whose profile they land on.
pub(super) fn link_owner_line(f: &super::servers::LinkForm) -> String {
    format!("They will show on the {} account that made this link.", f.site)
}

/// The character link's title: the question while there is something to send; a statement once
/// sent, or when this PC is signed in to no server (nothing to ask about).
pub(super) fn link_title(f: &super::servers::LinkForm) -> String {
    match &f.stage {
        super::directory::ReportStage::Sent => "Sent".into(),
        _ if f.servers.is_empty() => "Sign in to a server first".into(),
        // Says exactly what goes where: a hostile page can open this link too (docs/design/security.md).
        _ => format!("Send your characters and play time to {}?", f.site),
    }
}

/// The character link's confirmation (`openhl://link/<code>`): the servers it would include, Send /
/// Cancel; then one line (sending, the refusal) or, once sent, the confirmation and Done.
pub(super) fn link_modal(commands: &mut Commands, theme: &UiTheme, f: &super::servers::LinkForm, top: f32, s: f32) {
    use super::directory::ReportStage;
    let p = modal_panel(commands, theme, &link_title(f), top, s);
    if f.stage == ReportStage::Sent {
        commands.spawn((theme.text("They show on the website for 30 minutes.", 16.0 * s, theme.text, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(p)));
        modal_buttons(commands, p, &[("Done", Act::CloseLink, true)], s);
        return;
    }
    if f.servers.is_empty() {
        modal_buttons(commands, p, &[("Close", Act::CloseLink, true)], s);
        return;
    }
    for (_, name) in &f.servers {
        commands.spawn((theme.text(name.clone(), 16.0 * s, theme.text, FontRole::Body), ChildOf(p)));
    }
    commands.spawn((theme.text(link_owner_line(f), 15.0 * s, theme.dim, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(p)));
    match &f.stage {
        ReportStage::Sending => {
            commands.spawn((theme.text("Sending…", 15.0 * s, theme.gold, FontRole::Body), ChildOf(p)));
        }
        ReportStage::Failed(why) => {
            commands.spawn((theme.text(why.clone(), 15.0 * s, theme.error, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(p)));
        }
        _ => {}
    }
    modal_buttons(commands, p, &[("Send", Act::SendLink, true), ("Cancel", Act::CloseLink, false)], s);
}

/// A modal's scrim and panel with its title; returns the panel. The scrim dims the whole window and
/// takes every click; the panel is opaque (UI blends in linear light, so even 97 % let the screen
/// behind read through a dark card) and centred in the band under `top`.
fn modal_panel(commands: &mut Commands, theme: &UiTheme, title: &str, top: f32, s: f32) -> Entity {
    let root = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: px(0),
                top: px(0),
                right: px(0),
                bottom: px(0),
                padding: UiRect::new(px(16.0 * s), px(16.0 * s), px(top + 16.0 * s), px(16.0 * s)),
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                ..default()
            },
            BackgroundColor(SCRIM),
            bevy::ui::FocusPolicy::Block,
            GlobalZIndex(60),
            super::ui::ConfirmRoot,
            Name::new("launcher modal"),
        ))
        .id();
    let p = commands
        .spawn((
            Node { width: px(520.0 * s), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(12.0 * s), padding: UiRect::axes(px(32.0 * s), px(26.0 * s)), border: UiRect::all(px(1.0)), border_radius: BorderRadius::all(px(8.0 * s)), ..default() },
            BackgroundColor(MODAL_BG),
            BorderColor::all(theme.gold.with_alpha(0.45)),
            bevy::ui::FocusPolicy::Block,
            ChildOf(root),
        ))
        .id();
    commands.spawn((theme.text(title, 24.0 * s, theme.gold, FontRole::Header), TextLayout::justify(Justify::Center), ChildOf(p)));
    p
}

/// A modal's scrim and its opaque card.
pub(super) const SCRIM: Color = Color::srgba(0.0, 0.0, 0.0, 0.78);
pub(super) const MODAL_BG: Color = Color::srgb(0.025, 0.035, 0.08);

/// The OpenHL lockup over the main menu and the account screen (`frontend`'s big header): its top
/// margin, the mark's and the wordmark's heights and the gap between them (px at scale 1).
pub(super) const LOCKUP_TOP: f32 = 56.0;
pub(super) const LOCKUP_MARK_H: f32 = 92.0;
pub(super) const LOCKUP_GAP: f32 = 10.0;
pub(super) const LOCKUP_WORD_H: f32 = 46.0;

/// Where a modal's band starts: under the lockup when it is on screen (`big`: v3's big header; `nav`:
/// the top bar above it), else the window's top.
pub(super) fn modal_top(big: bool, nav: bool, s: f32) -> f32 {
    if !big {
        return 0.0;
    }
    (if nav { NAV_H } else { 0.0 } + LOCKUP_TOP + LOCKUP_MARK_H + LOCKUP_GAP + LOCKUP_WORD_H) * s
}

/// v3's panel: a flat navy card with a thin gold line (HL's panel art is offset from its content).
pub(super) const PANEL_BG: Color = Color::srgba(0.025, 0.035, 0.08, 0.88);

/// A sub-screen's header (RC83, owner: "the back button needs to be more pronounced"): a large
/// Back at the top left (Esc does the same), then the title.
pub(super) fn header(commands: &mut Commands, panel: Entity, theme: &UiTheme, title: &str, s: f32) {
    let row = commands
        .spawn((
            Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(18.0 * s), width: percent(100), margin: UiRect::bottom(px(8.0 * s)), ..default() },
            ChildOf(panel),
        ))
        .id();
    back(commands, row, theme, s);
    if !title.is_empty() {
        commands.spawn((theme.text(title, 26.0 * s, theme.gold, FontRole::Header), ChildOf(row)));
    }
}

/// The Back button every sub-screen shows at its top left.
pub(super) fn back(commands: &mut Commands, parent: Entity, theme: &UiTheme, s: f32) -> Entity {
    btn(commands, parent, theme, "Back", Act::Back, Btn::Normal, BACK_W * s, BACK_H * s, s)
}

/// Back's size (px at scale 1).
const BACK_W: f32 = 150.0;
const BACK_H: f32 = 44.0;

/// The tab a launcher screen sits under in the top bar.
pub(super) fn nav_tab(st: &LauncherState) -> Screen {
    match st.screen {
        Screen::Servers | Screen::PlayMenu => Screen::Servers,
        Screen::Character => Screen::Character,
        Screen::Settings => Screen::Settings,
        Screen::Login if st.account_target.as_ref().is_some_and(|t| !t.realm) => Screen::Servers,
        Screen::Login if st.after_ready == Some(Screen::Character) => Screen::Character,
        _ => Screen::Main,
    }
}

/// The tabs, in order.
pub(super) const NAV: [(&str, Screen); 4] = [("Play", Screen::Main), ("Servers", Screen::Servers), ("Character", Screen::Character), ("Settings", Screen::Settings)];

/// RC83 (owner: "there needs to be navigation header at the top so people can always find their way"):
/// the top bar on every launcher screen (not the loading screen or the game): the OpenHL mark (the
/// main menu) and the four tabs, the current one gold with a gold rule under it.
pub(super) fn nav_bar(commands: &mut Commands, slot: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let bar = commands
        .spawn((
            Node {
                width: percent(100),
                height: px(NAV_H * s),
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(28.0 * s),
                padding: UiRect::horizontal(px(24.0 * s)),
                border: UiRect::bottom(px(1.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.02, 0.03, 0.07, 0.86)),
            BorderColor::all(theme.gold.with_alpha(0.3)),
            ChildOf(slot),
        ))
        .id();
    let mark = commands.spawn((Button, Act::Tab(Screen::Main), crate::sfx::ui::UiSound, Node { height: percent(100), align_items: AlignItems::Center, margin: UiRect::right(px(12.0 * s)), ..default() }, ChildOf(bar))).id();
    if let Some(img) = theme.image("mark") {
        let a = theme.size("mark").as_vec2();
        let h = 38.0 * s;
        commands.spawn((ImageNode::new(img), Pickable::IGNORE, Node { width: px(h * a.x / a.y.max(1.0)), height: px(h), ..default() }, ChildOf(mark)));
    }
    let on = nav_tab(st);
    for (label, screen) in NAV {
        let cur = screen == on;
        let t = commands
            .spawn((
                Button,
                Act::Tab(screen),
                NavTab(cur),
                crate::sfx::ui::UiSound,
                Node { height: percent(100), align_items: AlignItems::Center, padding: UiRect::horizontal(px(4.0 * s)), border: UiRect::bottom(px(if cur { 3.0 * s } else { 0.0 })), ..default() },
                BorderColor::all(theme.gold),
                BackgroundColor(Color::NONE),
                ChildOf(bar),
            ))
            .id();
        commands.spawn((theme.text(label.to_uppercase(), 18.0 * s, if cur { theme.gold } else { theme.text }, FontRole::Header), Pickable::IGNORE, ChildOf(t)));
    }
}

/// The top bar's height (px at scale 1).
pub(super) const NAV_H: f32 = 58.0;

/// A top-bar tab (true: the current one).
#[derive(Component, Clone, Copy)]
pub(super) struct NavTab(pub bool);

/// Hover looks of the top bar's tabs (the current one stays gold).
pub(super) fn nav_visuals(theme: Res<UiTheme>, q: Query<(&Interaction, &NavTab, &Children), Changed<Interaction>>, mut texts: Query<&mut TextColor>) {
    for (i, tab, kids) in &q {
        let hot = matches!(i, Interaction::Hovered | Interaction::Pressed);
        for k in kids.iter() {
            if let Ok(mut c) = texts.get_mut(k) {
                c.0 = if tab.0 || hot { theme.gold } else { theme.text };
            }
        }
    }
}

/// A server's address as its identity: `host` (the default port dropped) or `host:port`.
pub(super) fn address_label(addr: &str) -> String {
    let k = crate::net::account::server_key(addr);
    k.strip_suffix(&format!(":{}", shared::net::DEFAULT_PORT)).map_or(k.clone(), str::to_owned)
}

/// The account screen's title. A community server is named by its ADDRESS, never by the name its
/// host chose (which could copy a realm's: F4, docs/design/security.md). The OpenHL account's forms
/// are plain ("Sign in", "Create account", "Reset password"); a claim names the account and the server.
pub(super) fn account_title(st: &LauncherState) -> String {
    match &st.account_target {
        Some(t) if st.acct_form == super::ui::AcctForm::Claim => format!("Claim {} on {}", st.claim_name, address_label(&t.addr)),
        Some(t) if !t.realm && !t.openhl => format!("Sign in to {}", address_label(&t.addr)),
        _ if st.acct_form == super::ui::AcctForm::Recover => "Reset password".into(),
        _ if st.sign_in || (st.browser_login && st.openhl_form()) => "Sign in".into(),
        _ => "Create account".into(),
    }
}

/// Under a community server's title (its own accounts): the host's chosen name, quoted, and the one
/// fixed line that it is not an OpenHL realm.
pub(super) fn account_subtitle(st: &LauncherState) -> Option<String> {
    let t = st.account_target.as_ref().filter(|t| !t.realm && !t.openhl)?;
    let name = shared::untrusted::display_text(&t.name, 32);
    Some(if name.is_empty() || name == t.addr { "Community server with its own accounts".into() } else { format!("\u{201c}{name}\u{201d} · community server with its own accounts") })
}

/// The account screen's error / progress line: PLAY's line while it works or after it failed,
/// else the screen's own sentence.
pub(super) fn account_line(st: &LauncherState) -> Option<(String, bool)> {
    let p = &st.flow.machine.phase;
    if p.busy() || matches!(p, Phase::Failed(_)) {
        return Some((p.line(st.flow.machine.eta_left(st.now())), matches!(p, Phase::Failed(_))));
    }
    if st.job.is_some() {
        return Some((if !st.status.is_empty() { st.status.clone() } else if st.sign_in { "Signing in…".into() } else { "Creating your account…".into() }, false));
    }
    (!st.status.is_empty()).then(|| (st.status.clone(), true))
}

/// The account screen's buttons: (label, act, primary). The primary one is the full-width button;
/// the rest are text links under it.
pub(super) fn account_actions(st: &LauncherState) -> Vec<(&'static str, Act, bool)> {
    let busy = st.flow.machine.phase.busy() || st.job.is_some();
    if busy {
        return vec![("Cancel", Act::CancelPlay, false)];
    }
    if st.acct_form == super::ui::AcctForm::Claim {
        return vec![("Claim", Act::LoginContinue, true)];
    }
    if st.acct_form == super::ui::AcctForm::Recover {
        // (Back to the sign-in is the header's Back: one Back per screen.)
        return if st.openhl_form() { vec![("Reset password", Act::SubmitRecover, true), ("Send code", Act::SendRecoveryCode, false)] } else { vec![("Reset password", Act::SubmitRecover, true)] };
    }
    // Browser sign-in (docs/design/login.md): one button; the password form stays for accounts from before
    // wallets and makes no new ones.
    if st.browser_form() {
        return vec![("Sign in", Act::BrowserSignIn, true)];
    }
    if st.browser_login && st.openhl_form() {
        return vec![("Sign in", Act::LoginContinue, true), ("Forgot password", Act::ForgotPassword, false), ("Sign in with your browser", Act::PasswordForm, false)];
    }
    let third_party = st.account_target.as_ref().is_some_and(|t| !t.realm && !t.openhl);
    let mut v: Vec<(&'static str, Act, bool)> = if st.sign_in {
        vec![("Sign in", Act::LoginContinue, true), ("Create an account", Act::ToggleSignIn, false), ("Forgot password", Act::ForgotPassword, false)]
    } else {
        vec![("Create account", Act::LoginContinue, true), ("I have an account", Act::ToggleSignIn, false)]
    };
    if third_party {
        v.push(("Join without an account", Act::JoinWithoutAccount, false));
    }
    if st.cert_changed.is_some() {
        v.push(("Trust the new certificate", Act::ForgetLoginCert, false));
    }
    // (Back is the header's, top left, on every account screen: RC83.)
    v
}

/// The account screen: Back and the title in one row, the fields, one full-width primary button, the
/// line (progress or error), and text links (Sign in <-> Create account, Forgot password). Every
/// piece keeps its size: the form is a column that never shrinks its fields (three fields, a
/// subtitle and an error line fit the panel under the lockup at every 16:9 size).
pub(super) fn account(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let w = 400.0 * s;
    header(commands, panel, theme, &account_title(st), s);
    let panel = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(8.0 * s), width: percent(100), flex_shrink: 0.0, ..default() }, ChildOf(panel))).id();
    if let Some(sub) = account_subtitle(st) {
        commands.spawn((theme.text(sub, 15.0 * s, theme.text, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(panel)));
    }
    let masked = |v: &str| "*".repeat(v.chars().count());
    if st.acct_form == super::ui::AcctForm::Claim {
        field(commands, panel, theme, &masked(&st.password), "Password", Act::FocusPassword, st.focus == Focus::Password, w, s);
    } else if st.acct_form == super::ui::AcctForm::Recover {
        field(commands, panel, theme, &st.login_name, "Username", Act::FocusLogin, st.focus == Focus::Login, w, s);
        // The OpenHL account takes its recovery code or a code sent to its email in one field.
        field(commands, panel, theme, &st.recovery_typed, if st.openhl_form() { "Code" } else { "Recovery code" }, Act::FocusRecoveryCode, st.focus == Focus::RecoveryCode, w, s);
        field(commands, panel, theme, &masked(&st.new_password), "New password", Act::FocusNewPassword, st.focus == Focus::NewPassword, w, s);
    } else if !st.browser_form() {
        field(commands, panel, theme, &st.login_name, "Username", Act::FocusLogin, st.focus == Focus::Login, w, s);
        field(commands, panel, theme, &masked(&st.password), "Password", Act::FocusPassword, st.focus == Focus::Password, w, s);
        if st.openhl_form() && !st.sign_in {
            field(commands, panel, theme, &st.email_typed, "Email (optional)", Act::FocusEmail, st.focus == Focus::Email, w, s);
        }
    }
    let acts = account_actions(st);
    let mut links = vec![];
    for (label, act, primary) in acts {
        if primary {
            btn(commands, panel, theme, label, act, Btn::Primary, w, 48.0 * s, s);
        } else if label == "Cancel" {
            btn(commands, panel, theme, label, act, Btn::Normal, w, 48.0 * s, s);
        } else {
            links.push((label, act));
        }
    }
    if let Some((line, err)) = account_line(st) {
        commands.spawn((theme.text(line, 16.0 * s, if err { theme.error } else { theme.gold }, FontRole::Body), FlowLine, TextLayout::justify(Justify::Center), ChildOf(panel)));
    }
    if !links.is_empty() {
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, justify_content: JustifyContent::Center, column_gap: px(14.0 * s), ..default() }, ChildOf(panel))).id();
        for (label, act) in links {
            btn(commands, row, theme, label, act, Btn::Link, 0.0, 0.0, s);
        }
    }
}

/// Keeps every [`FlowLine`] on PLAY's current line (the wake countdown ticks without a redraw).
pub(super) fn flow_line(st: Res<LauncherState>, mut q: Query<&mut Text, With<FlowLine>>) {
    if q.is_empty() || !st.v3 {
        return;
    }
    let p = &st.flow.machine.phase;
    if !(p.busy() || matches!(p, Phase::Failed(_))) {
        return;
    }
    let want = p.line(st.flow.machine.eta_left(st.now()));
    for mut t in &mut q {
        if t.0 != want {
            t.0 = want.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// initialise-in-World: the line updater's query.
    #[test]
    fn flow_line_initialises() {
        let mut world = World::new();
        let mut sch = Schedule::default();
        sch.add_systems((flow_line, btn_visuals, update_glow, nav_visuals));
        sch.initialize(&mut world).unwrap();
    }

    fn test_theme() -> UiTheme {
        let mut w = World::new();
        w.init_resource::<UiTheme>();
        w.remove_resource::<UiTheme>().unwrap()
    }

    /// The main menu's column, in order: (act, kind, glows); `None` for text.
    fn menu_rows(st: &LauncherState) -> Vec<Option<(Act, Btn, bool)>> {
        let theme = test_theme();
        let mut world = World::new();
        let panel = world.spawn(Node::default()).id();
        let mut q = bevy::ecs::world::CommandQueue::default();
        main_menu(&mut Commands::new(&mut q, &world), panel, st, &theme, 1.0);
        q.apply(&mut world);
        let Some(col) = world.get::<Children>(panel).map(|c| c[0]) else { return vec![] };
        let kids: Vec<Entity> = world.get::<Children>(col).unwrap().to_vec();
        kids.into_iter().filter(|e| world.get::<Text>(*e).is_some() || world.get::<Act>(*e).is_some()).map(|e| world.get::<Act>(e).map(|a| (a.clone(), *world.get::<Btn>(e).unwrap(), world.get::<UpdateGlow>(e).is_some()))).collect()
    }

    fn labels(rows: &[Option<(Act, Btn, bool)>]) -> Vec<String> {
        rows.iter().map(|r| r.as_ref().map_or("text".into(), |(a, _, g)| format!("{a:?}{}", if *g { "*" } else { "" }))).collect()
    }

    fn release(notes: &str) -> Option<super::super::update::Release> {
        Some(super::super::update::Release { version: "1.0.5".into(), tag: "v1.0.5".into(), setup: None, notes: notes.into() })
    }

    /// Owner: "the update button ... should be near the play button and visible with a slight glow".
    /// It follows PLAY directly (before Servers), glows, and is the menu's only update button.
    #[test]
    fn the_update_button_sits_under_play() {
        let mut st = LauncherState::new(Screen::Main, super::super::Settings::default(), None);
        assert_eq!(labels(&menu_rows(&st)), ["Play", "Tab(Servers)", "Tab(Character)", "Tab(Settings)", "Quit"]);
        st.update.release = release("");
        let rows = menu_rows(&st);
        assert_eq!(labels(&rows), ["Play", "UpdateOpen*", "Tab(Servers)", "Tab(Character)", "Tab(Settings)", "Quit"]);
        assert_eq!(rows[1].as_ref().unwrap().1, Btn::Normal);
        // After a crash: the update first (PLAY's look), Play second.
        st.update.after_crash = true;
        let rows = menu_rows(&st);
        assert_eq!(labels(&rows), ["UpdateOpen*", "Play", "Tab(Servers)", "Tab(Character)", "Tab(Settings)", "Quit"]);
        assert_eq!(rows[0].as_ref().unwrap().1, Btn::Primary);
        // Updating…: its place shows the line.
        st.update.after_crash = false;
        st.update.updating = true;
        assert_eq!(labels(&menu_rows(&st)), ["Play", "text", "Tab(Servers)", "Tab(Character)", "Tab(Settings)", "Quit"]);
        st.update.updating = false;
        st.update.dismiss();
        assert_eq!(labels(&menu_rows(&st)), ["Play", "Tab(Servers)", "Tab(Character)", "Tab(Settings)", "Quit"], "Later: gone for the session");
    }

    /// The glow breathes between its two alphas over GLOW_S and brightens on hover.
    #[test]
    fn the_glow_breathes() {
        assert!((glow_alpha(0.0, false) - GLOW.0).abs() < 1e-4);
        assert!((glow_alpha(GLOW_S / 2.0, false) - GLOW.1).abs() < 1e-4);
        assert!((glow_alpha(GLOW_S, false) - GLOW.0).abs() < 1e-4);
        assert!((0.0..=1.0).contains(&GLOW.0) && GLOW.0 < GLOW.1 && GLOW.1 < GLOW_HOT);
        assert_eq!(glow_alpha(0.3, true), GLOW_HOT);
    }

    /// Pressing the update button opens its popup and starts nothing; Esc closes it (still offered);
    /// Later dismisses; the popup's Update starts the update (against a closed local port: never the
    /// release host).
    #[test]
    fn the_update_asks_first() {
        let mut st = LauncherState::new(Screen::Main, super::super::Settings::default(), None);
        st.update.release = release("### Fixed\n\n- [fixes] One thing.");
        super::super::ui::run(&Act::UpdateOpen, &mut st);
        assert!(st.update.asking() && !st.update.updating && st.job.is_none() && st.request.is_none(), "nothing started");
        assert!(menu_rows(&st).is_empty(), "the menu waits under the popup");
        // The popup: title, the notes, Update / Later.
        let theme = test_theme();
        let mut world = World::new();
        let mut q = bevy::ecs::world::CommandQueue::default();
        update_modal(&mut Commands::new(&mut q, &world), &theme, st.update.release.as_ref().unwrap(), 0.0, 1.0);
        q.apply(&mut world);
        let texts: Vec<String> = world.query::<&Text>().iter(&world).map(|t| t.0.clone()).collect();
        for want in ["OpenHL 1.0.5", "Fixed", "•", "One thing."] {
            assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        }
        assert!(!texts.iter().any(|t| t.contains('#') || t.contains('[')), "{texts:?}");
        assert_eq!(world.query::<&super::super::shell::ScrollList>().iter(&world).count(), 1, "long notes scroll");
        // (HL's buttons: slots materialised later.)
        let slots: Vec<(String, bool)> = world.query::<&super::super::menu_button::MenuButtonSlot>().iter(&world).map(|b| (b.label.clone(), b.primary)).collect();
        assert_eq!(slots, [("Update".to_owned(), true), ("Later".to_owned(), false)]);
        // No notes: the title and the buttons only.
        let mut world = World::new();
        let mut q = bevy::ecs::world::CommandQueue::default();
        update_modal(&mut Commands::new(&mut q, &world), &theme, release("").as_ref().unwrap(), 0.0, 1.0);
        q.apply(&mut world);
        assert_eq!(world.query::<&super::super::shell::ScrollList>().iter(&world).count(), 0);
        // Esc: closed, still offered.
        let mut w = World::new();
        let mut keys = ButtonInput::<KeyCode>::default();
        keys.press(KeyCode::Escape);
        w.insert_resource(keys);
        w.insert_resource(st);
        bevy::ecs::system::RunSystemOnce::run_system_once(&mut w, super::super::ui::escape_back).unwrap();
        let mut st = w.remove_resource::<LauncherState>().unwrap();
        assert!(!st.update.asking() && st.update.line().is_some() && st.screen == Screen::Main);
        // Later.
        super::super::ui::run(&Act::UpdateOpen, &mut st);
        super::super::ui::run(&Act::UpdateLater, &mut st);
        assert!(!st.update.asking() && st.update.line().is_none() && !st.update.updating);
        // Update: the release's setup, downloaded (from a closed local port) in the background.
        if super::super::flow::setup_exe().is_some() {
            return;
        }
        let _g = crate::net::account::PIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // SAFETY: test-only env under PIN_ENV_LOCK.
        unsafe { std::env::set_var("OPENHL_RELEASE_URL", format!("http://127.0.0.1:{port}/releases")) };
        let mut st = LauncherState::new(Screen::Main, super::super::Settings::default(), None);
        st.update.release = release("");
        st.update.release.as_mut().unwrap().setup = Some(super::super::update::Asset { name: "OpenHL-Setup.exe".into(), size: 5, sha256: "ab".repeat(32) });
        super::super::ui::run(&Act::UpdateOpen, &mut st);
        super::super::ui::run(&Act::UpdateNow, &mut st);
        unsafe { std::env::remove_var("OPENHL_RELEASE_URL") };
        assert!(st.update.updating && st.job.is_some() && !st.update.asking());
    }

    /// F4: nothing typed or remembered for one server is offered on another server's form.
    #[test]
    fn credentials_never_cross_servers() {
        let _g = crate::net::account::PIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: test-only env under PIN_ENV_LOCK; an empty session file.
        let p = std::env::temp_dir().join(format!("openhl-cred-cross-{}-none.json", std::process::id()));
        unsafe { std::env::set_var("OPENHL_SESSION_FILE", &p) };
        let mut settings = super::super::Settings::default();
        settings.account_user = Some("realmuser".into());
        let mut st = LauncherState::new(Screen::Login, settings, None);
        st.set_account_target(super::super::ui::AccountTarget { addr: "a.example:5000".into(), name: "A".into(), realm: false, openhl: false });
        assert_eq!(st.login_name, "", "the realm username is not offered to a community server");
        st.login_name = "alice".into();
        st.password = "secret-for-a".into();
        st.recovery_typed = "code-for-a".into();
        st.set_account_target(super::super::ui::AccountTarget { addr: "A.Example.".into(), name: "A".into(), realm: false, openhl: false });
        assert_eq!((st.login_name.as_str(), st.password.as_str()), ("alice", "secret-for-a"), "same server (another spelling): kept");
        st.set_account_target(super::super::ui::AccountTarget { addr: "b.example:5000".into(), name: "B".into(), realm: false, openhl: false });
        assert!(st.login_name.is_empty() && st.password.is_empty() && st.recovery_typed.is_empty() && st.pending_cred.is_none());
        st.set_account_target(super::super::ui::AccountTarget { addr: "realm1.example:5000".into(), name: "Realm".into(), realm: true, openhl: false });
        assert_eq!(st.login_name, "realmuser");
        unsafe { std::env::remove_var("OPENHL_SESSION_FILE") };
    }

    /// The account screen's buttons: one primary, Cancel alone while working, Back only off the first run.
    #[test]
    fn account_actions_are_short() {
        let mut st = LauncherState::new(Screen::Login, super::super::Settings::default(), None);
        st.sign_in = false;
        st.account_target = None;
        let a = account_actions(&st);
        assert_eq!(a.iter().map(|x| x.0).collect::<Vec<_>>(), vec!["Create account", "I have an account"]);
        assert_eq!(a.iter().filter(|x| x.2).count(), 1);
        st.sign_in = true;
        assert_eq!(account_actions(&st)[0].0, "Sign in");
        st.account_target = Some(super::super::ui::AccountTarget { addr: "a:5000".into(), name: "A".into(), realm: false, openhl: false });
        let a = account_actions(&st);
        assert!(a.iter().any(|x| x.0 == "Join without an account") && !a.iter().any(|x| x.0 == "Back"), "Back is the header's");
        assert_eq!(account_title(&st), "Sign in to a");
        // F4: a community server named like a realm is still shown by its address.
        st.account_target = Some(super::super::ui::AccountTarget { addr: "Evil.Example:5001".into(), name: "Hogwarts\u{202e}".into(), realm: false, openhl: false });
        assert_eq!(account_title(&st), "Sign in to evil.example:5001");
        assert_eq!(account_subtitle(&st).as_deref(), Some("\u{201c}Hogwarts\u{201d} · community server with its own accounts"));
        st.account_target = Some(super::super::ui::AccountTarget { addr: "realm1.example:5000".into(), name: "Hogwarts".into(), realm: true, openhl: false });
        assert_eq!(account_subtitle(&st), None, "realms: no extra line");
        st.flow.machine.phase = Phase::Waking { name: "Hogwarts".into() };
        assert_eq!(account_actions(&st).iter().map(|x| x.0).collect::<Vec<_>>(), vec!["Cancel"]);
        assert_eq!(account_line(&st), Some(("Waking Hogwarts…".into(), false)));
    }

    /// wincheck188: a form with three fields, a subtitle or an error line squeezed its fields from ~40 to
    /// ~24 px. Every field keeps [`FIELD_H`] and never shrinks; Reset password has one Back (the header's).
    #[test]
    fn account_fields_keep_their_height() {
        let theme = {
            let mut w = World::new();
            w.init_resource::<UiTheme>();
            w.remove_resource::<UiTheme>().unwrap()
        };
        let build = |st: &LauncherState| {
            let mut world = World::new();
            let panel = world.spawn(Node::default()).id();
            let mut q = bevy::ecs::world::CommandQueue::default();
            account(&mut Commands::new(&mut q, &world), panel, st, &theme, 1.0);
            q.apply(&mut world);
            world.query::<(&Act, &Node)>().iter(&world).map(|(a, n)| (a.clone(), n.clone())).collect::<Vec<_>>()
        };
        let field = |a: &Act| matches!(a, Act::FocusLogin | Act::FocusPassword | Act::FocusEmail | Act::FocusRecoveryCode | Act::FocusNewPassword);
        let mut st = LauncherState::new(Screen::Login, super::super::Settings::default(), None);
        st.sign_in = false;
        st.account_target = None;
        st.status = "Invalid username or password.".into();
        let nodes = build(&st);
        assert_eq!(nodes.iter().filter(|(a, _)| field(a)).count(), 3, "create account: three fields");
        for (_, n) in nodes.iter().filter(|(a, _)| field(a)) {
            assert_eq!((n.height, n.flex_shrink), (px(FIELD_H), 0.0));
        }
        st.acct_form = super::super::ui::AcctForm::Recover;
        let nodes = build(&st);
        assert_eq!(nodes.iter().filter(|(a, _)| field(a)).count(), 3, "reset password: three fields");
        assert!(nodes.iter().filter(|(a, _)| field(a)).all(|(_, n)| n.height == px(FIELD_H) && n.flex_shrink == 0.0));
        assert_eq!(nodes.iter().filter(|(a, _)| matches!(a, Act::Back | Act::BackToSignIn)).count(), 1, "one Back");
    }

    /// The link dialog's title: the question only while there is something to send; a statement when this
    /// PC is signed in to no server (its body then says nothing more) and once sent.
    #[test]
    fn link_title_is_a_statement_without_servers() {
        use super::super::{directory::ReportStage, servers::LinkForm};
        let mut f = LinkForm { code: "ABCD2345".into(), site: "openhl.example".into(), servers: vec![], stage: ReportStage::Editing, sent: 0 };
        assert_eq!(link_title(&f), "Sign in to a server first");
        f.servers = vec![("a.example:5000".into(), "A".into())];
        assert_eq!(link_title(&f), "Send your characters and play time to openhl.example?");
        f.stage = ReportStage::Sent;
        assert_eq!(link_title(&f), "Sent");
    }

    /// Modals stay under the lockup when it shows (never over the wordmark), else use the whole window.
    #[test]
    fn modals_clear_the_lockup() {
        assert_eq!(modal_top(false, true, 1.0), 0.0);
        assert_eq!(modal_top(true, true, 1.0), NAV_H + LOCKUP_TOP + LOCKUP_MARK_H + LOCKUP_GAP + LOCKUP_WORD_H);
        assert_eq!(modal_top(true, false, 2.0), 2.0 * (LOCKUP_TOP + LOCKUP_MARK_H + LOCKUP_GAP + LOCKUP_WORD_H));
        assert_eq!(MODAL_BG.alpha(), 1.0, "an opaque card: nothing reads through it");
    }

    /// The OpenHL account's forms: plain titles, no host-chosen name, never "Join without an account", the email
    /// only when creating, Send code on Forgot password; a claim names the account and the server's address.
    #[test]
    fn openhl_forms() {
        let mut st = LauncherState::new(Screen::Login, super::super::Settings::default(), None);
        assert!(st.openhl_form(), "first run: the OpenHL account");
        st.account_target = Some(super::super::ui::AccountTarget { addr: "Play.Example.com:5000".into(), name: "Hogwarts\u{202e}".into(), realm: false, openhl: true });
        st.sign_in = true;
        assert!(st.openhl_form());
        assert_eq!((account_title(&st).as_str(), account_subtitle(&st)), ("Sign in", None));
        assert!(!account_actions(&st).iter().any(|x| x.0 == "Join without an account"));
        st.sign_in = false;
        assert_eq!(account_title(&st), "Create account");
        st.acct_form = super::super::ui::AcctForm::Recover;
        assert_eq!(account_actions(&st).iter().map(|x| x.0).collect::<Vec<_>>(), vec!["Reset password", "Send code"], "Back is the header's alone");
        st.acct_form = super::super::ui::AcctForm::Claim;
        st.claim_name = "Ada".into();
        assert_eq!(account_title(&st), "Claim Ada on play.example.com");
        assert_eq!(account_actions(&st).iter().map(|x| x.0).collect::<Vec<_>>(), vec!["Claim"]);
        st.acct_form = super::super::ui::AcctForm::Login;
        // Browser sign-in (docs/design/login.md): one button and the way to the old form; that form signs in
        // and recovers but makes no accounts. Off, nothing changed (the assertions above).
        assert!(!st.browser_form(), "off unless the switch is on");
        st.browser_login = true;
        st.sign_in = false;
        assert!(st.browser_form());
        assert_eq!(account_title(&st), "Sign in");
        assert_eq!(account_actions(&st).iter().map(|x| (x.0, x.2)).collect::<Vec<_>>(), vec![("Sign in", true)]);
        assert!(matches!(account_actions(&st)[0].1, Act::BrowserSignIn));
        st.password_form = true;
        st.sign_in = true;
        assert!(!st.browser_form());
        let labels: Vec<_> = account_actions(&st).iter().map(|x| x.0).collect();
        assert_eq!(labels, vec!["Sign in", "Forgot password", "Sign in with your browser"]);
        assert!(matches!(account_actions(&st)[0].1, Act::LoginContinue), "the password form's own submit");
        assert!(!labels.contains(&"Create an account"), "no new password accounts");
        st.acct_form = super::super::ui::AcctForm::Recover;
        assert_eq!(account_actions(&st).iter().map(|x| x.0).collect::<Vec<_>>(), vec!["Reset password", "Send code"]);
        st.acct_form = super::super::ui::AcctForm::Login;
        st.password_form = false;
        st.account_target = Some(super::super::ui::AccountTarget { addr: "a:5000".into(), name: "A".into(), realm: false, openhl: false });
        assert!(!st.openhl_form(), "a server with its own accounts: its own form");
        assert!(!st.browser_form(), "a server's own accounts keep their form");
        assert!(account_actions(&st).iter().any(|x| x.0 == "Create an account" || x.0 == "I have an account"));
    }
}
