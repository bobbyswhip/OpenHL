//! RC66 (docs/design/launcher.md "Launcher v3"): the main menu, the sub-screens' header and the
//! account screen's themed stand-in (HL's own widgets draw it once they're in: `hl_screens::account`).
//!
//! The main menu is one short column under the OpenHL lockup: PLAY, Servers, Character, Settings,
//! Quit, HL's own menu buttons at one width. While PLAY works, its place shows one line (the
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

/// A text field: a dark well with a thin neutral line (gold when focused). Empty fields show their
/// placeholder, focused or not.
pub(super) fn field(commands: &mut Commands, parent: Entity, theme: &UiTheme, value: &str, placeholder: &str, act: Act, focused: bool, w: f32, s: f32) {
    let b = commands
        .spawn((
            Button,
            act,
            Node { width: px(w), height: px(46.0 * s), padding: UiRect::horizontal(px(14.0 * s)), align_items: AlignItems::Center, border: UiRect::all(px(1.0)), border_radius: BorderRadius::all(px(6.0 * s)), overflow: Overflow::clip(), ..default() },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.42)),
            BorderColor::all(if focused { theme.gold.with_alpha(0.9) } else { Color::srgba(1.0, 1.0, 1.0, 0.16) }),
            ChildOf(parent),
        ))
        .id();
    let (t, c) = if value.is_empty() { (placeholder.to_owned(), theme.dim) } else { (format!("{value}{}", if focused { "_" } else { "" }), theme.text) };
    commands.spawn((theme.text(t, 18.0 * s, c, FontRole::Body), Pickable::IGNORE, ChildOf(b)));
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
    if st.recovery_shown.is_some() || st.server_confirm.is_some() {
        // A modal is up (`modal`): the menu waits under it, not through it.
        return;
    }
    let col = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(10.0 * s), width: percent(100), ..default() }, ChildOf(panel))).id();
    match &st.flow.machine.phase {
        p if p.busy() => {
            status_line(commands, col, st, theme, s);
            btn(commands, col, theme, "Cancel", Act::CancelPlay, Btn::Normal, PLAY_W * s, PLAY_H * s, s);
        }
        Phase::Failed(f) => {
            status_line(commands, col, st, theme, s);
            let label = if f.action() == super::flow::FailAction::Update && !super::flow::can_update() { "Try again" } else { f.action_label() };
            btn(commands, col, theme, label, Act::FailAction, Btn::Primary, PLAY_W * s, PLAY_H * s, s);
        }
        _ => {
            btn(commands, col, theme, "Play", Act::Play, Btn::Primary, PLAY_W * s, PLAY_H * s, s);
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

/// A modal over the launcher: a dim scrim, one plain panel with a title, the body lines (the first
/// can be the big one: a code), and its buttons (the recovery code, Trust it).
pub(super) fn modal(commands: &mut Commands, theme: &UiTheme, title: &str, big: Option<&str>, body: &str, buttons: &[(&str, Act, bool)], s: f32) {
    let root = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), align_items: AlignItems::Center, justify_content: JustifyContent::Center, ..default() },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.72)),
            GlobalZIndex(60),
            super::ui::ConfirmRoot,
            Name::new("launcher modal"),
        ))
        .id();
    let p = commands
        .spawn((
            Node { width: px(520.0 * s), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(12.0 * s), padding: UiRect::axes(px(32.0 * s), px(26.0 * s)), border: UiRect::all(px(1.0)), border_radius: BorderRadius::all(px(8.0 * s)), ..default() },
            BackgroundColor(PANEL_BG.with_alpha(0.97)),
            BorderColor::all(theme.gold.with_alpha(0.45)),
            ChildOf(root),
        ))
        .id();
    commands.spawn((theme.text(title, 24.0 * s, theme.gold, FontRole::Header), ChildOf(p)));
    if let Some(b) = big {
        commands.spawn((theme.text(b, 30.0 * s, theme.text, FontRole::Header), ChildOf(p)));
    }
    commands.spawn((theme.text(body, 16.0 * s, theme.text, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(p)));
    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(10.0 * s), margin: UiRect::top(px(6.0 * s)), ..default() }, ChildOf(p))).id();
    for (label, act, primary) in buttons {
        let act = act.clone();
        super::menu_button::spawn(commands, row, label, *primary, false, s, Box::new(move |e| {
            e.insert(act.clone());
        }));
    }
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

/// The account screen's title.
pub(super) fn account_title(st: &LauncherState) -> String {
    match &st.account_target {
        Some(t) if !t.realm => format!("Sign in to {}", t.name),
        _ if st.acct_form == super::ui::AcctForm::Recover => "Reset password".into(),
        _ if st.sign_in => "Sign in".into(),
        _ => "Create account".into(),
    }
}

/// The account screen's error / progress line: PLAY's line while it works or after it failed,
/// else the screen's own sentence.
pub(super) fn account_line(st: &LauncherState) -> Option<(String, bool)> {
    let p = &st.flow.machine.phase;
    if p.busy() || matches!(p, Phase::Failed(_)) {
        return Some((p.line(st.flow.machine.eta_left(st.now())), matches!(p, Phase::Failed(_))));
    }
    if st.job.is_some() {
        return Some((if st.sign_in { "Signing in…".into() } else { "Creating your account…".into() }, false));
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
    if st.acct_form == super::ui::AcctForm::Recover {
        return vec![("Reset password", Act::SubmitRecover, true), ("Back", Act::BackToSignIn, false)];
    }
    let third_party = st.account_target.as_ref().is_some_and(|t| !t.realm);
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

/// The account screen: title, the fields, one full-width primary button, the line (progress or
/// error), and text links (Sign in <-> Create account, Forgot password, Back).
pub(super) fn account(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let w = 400.0 * s;
    header(commands, panel, theme, "", s);
    commands.spawn((theme.text(account_title(st), 26.0 * s, theme.gold, FontRole::Header), ChildOf(panel)));
    crate::ui_theme::spawn_divider(commands, panel, theme, "divider", 220.0 * s);
    let masked = |v: &str| "*".repeat(v.chars().count());
    if st.acct_form == super::ui::AcctForm::Recover {
        field(commands, panel, theme, &st.login_name, "Username", Act::FocusLogin, st.focus == Focus::Login, w, s);
        field(commands, panel, theme, &st.recovery_typed, "Recovery code", Act::FocusRecoveryCode, st.focus == Focus::RecoveryCode, w, s);
        field(commands, panel, theme, &masked(&st.new_password), "New password", Act::FocusNewPassword, st.focus == Focus::NewPassword, w, s);
    } else {
        field(commands, panel, theme, &st.login_name, "Username", Act::FocusLogin, st.focus == Focus::Login, w, s);
        field(commands, panel, theme, &masked(&st.password), "Password", Act::FocusPassword, st.focus == Focus::Password, w, s);
    }
    let acts = account_actions(st);
    let gap = commands.spawn((Node { height: px(4.0 * s), ..default() }, ChildOf(panel))).id();
    let _ = gap;
    let mut links = vec![];
    for (label, act, primary) in acts {
        if primary {
            btn(commands, panel, theme, label, act, Btn::Primary, w, 52.0 * s, s);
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
        sch.add_systems((flow_line, btn_visuals, nav_visuals));
        sch.initialize(&mut world).unwrap();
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
        st.account_target = Some(super::super::ui::AccountTarget { addr: "a:5000".into(), name: "A".into(), realm: false });
        let a = account_actions(&st);
        assert!(a.iter().any(|x| x.0 == "Join without an account") && !a.iter().any(|x| x.0 == "Back"), "Back is the header's");
        assert_eq!(account_title(&st), "Sign in to A");
        st.flow.machine.phase = Phase::Waking { name: "Hogwarts".into() };
        assert_eq!(account_actions(&st).iter().map(|x| x.0).collect::<Vec<_>>(), vec!["Cancel"]);
        assert_eq!(account_line(&st), Some(("Waking Hogwarts…".into(), false)));
    }
}
