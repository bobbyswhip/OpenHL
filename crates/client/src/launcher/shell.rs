//! The launcher shell (docs/design/launcher.md "Launcher shell (v2)"): the top bar (OpenHL brand,
//! the tabs, the profile chip and balance) and the wide tabs drawn from the theme: Home, Play
//! (the server browser), Friends, Profile and Settings. Character select and the sign-in screens
//! stay on HL's own widgets (`hl_screens`).
//!
//! Sizes follow the window: `s` is the launcher's UI scale (window height / 720), and every
//! width below is derived from the window's width so the layout shrinks instead of clipping.
//! Images keep their aspect: the banner covers its box (cropped, never stretched), the logo and
//! crests are drawn at their own aspect.

// UI builders take many parameters.
#![allow(clippy::too_many_arguments)]

use bevy::prelude::*;

use super::{
    Screen,
    friends::Online,
    servers::{Banner, Filter, SortCol, Status, View, key},
    ui::{Act, Focus, LauncherState},
    wallet,
};
use crate::ui_theme::{self, FontRole, UiTheme};

/// The top bar's container (rebuilt with the panel).
#[derive(Component)]
pub(super) struct NavSlot;

/// The big centred lockup (sign-in and folder screens only).
#[derive(Component)]
pub(super) struct BigHeader;

/// A list row: highlighted when selected or hovered (`row_visuals`).
#[derive(Component, Clone, Copy)]
pub(super) struct ShellRow {
    pub selected: bool,
}

/// A list that scrolls with the mouse wheel (`ui::scroll_list`) and shows a bar while its rows
/// don't fit (`scroll_bars`).
#[derive(Component)]
pub(super) struct ScrollList;

/// A [`ScrollList`]'s bar: drawn at the list's right edge, dragged with the mouse.
#[derive(Component)]
pub(super) struct ScrollThumb;

/// The bar's width and least height (px).
const BAR_W: f32 = 5.0;
const BAR_MIN_H: f32 = 28.0;

/// The bar's height and top for a list `view` px tall showing `content` px, scrolled to `pos`;
/// `None` when everything fits.
pub(super) fn bar_rect(view: f32, content: f32, pos: f32) -> Option<(f32, f32)> {
    let max = content - view;
    if max < 1.0 || view < 1.0 {
        return None;
    }
    let h = (view * view / content).clamp(BAR_MIN_H.min(view), view);
    Some((h, (view - h) * (pos / max).clamp(0.0, 1.0)))
}

/// Keeps every [`ScrollList`] inside its rows, and its bar ([`ScrollThumb`]) where the list is: the
/// bar shows only while rows are cut off, and dragging it scrolls.
pub(super) fn scroll_bars(
    mut commands: Commands,
    theme: Res<UiTheme>,
    motion: Res<bevy::input::mouse::AccumulatedMouseMotion>,
    mut lists: Query<(Entity, &ComputedNode, &mut ScrollPosition, Option<&Children>), With<ScrollList>>,
    mut thumbs: Query<(&mut Node, &Interaction), With<ScrollThumb>>,
) {
    for (list, c, mut pos, kids) in &mut lists {
        let (view, content) = (c.size.y * c.inverse_scale_factor, c.content_size.y * c.inverse_scale_factor);
        let max = (content - view).max(0.0);
        let thumb = kids.and_then(|k| k.iter().find(|e| thumbs.contains(*e)));
        let dragged = thumb.and_then(|t| thumbs.get(t).ok()).is_some_and(|(_, i)| *i == Interaction::Pressed);
        let mut y = pos.y;
        if let (true, Some((h, _))) = (dragged, bar_rect(view, content, y)) {
            y += motion.delta.y * max / (view - h).max(1.0);
        }
        let y = y.clamp(0.0, max);
        if pos.y != y {
            pos.y = y;
        }
        match (bar_rect(view, content, y), thumb.and_then(|t| thumbs.get_mut(t).ok())) {
            (Some((h, top)), Some((mut n, _))) => {
                if n.display != Display::Flex || n.height != px(h) || n.top != px(top) {
                    (n.display, n.height, n.top) = (Display::Flex, px(h), px(top));
                }
            }
            (Some((h, top)), None) => {
                commands.spawn((
                    ScrollThumb,
                    Interaction::default(),
                    bevy::ui::IgnoreScroll(BVec2::new(false, true)),
                    Node { position_type: PositionType::Absolute, right: px(0), top: px(top), width: px(BAR_W), height: px(h), border_radius: BorderRadius::all(px(BAR_W / 2.0)), ..default() },
                    BackgroundColor(theme.gold.with_alpha(0.6)),
                    ZIndex(1),
                    ChildOf(list),
                ));
            }
            (None, Some((mut n, _))) if n.display != Display::None => n.display = Display::None,
            _ => {}
        }
    }
}

/// The Settings tab's pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum SettingsTab {
    #[default]
    Graphics,
    Audio,
    Voice,
    Keys,
    Account,
}

/// Waiting for a key press (Settings > Keys / Voice).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Capture {
    Bind(crate::bindings::Act),
    Ptt,
}

/// A change to a resource the launcher's state doesn't own (applied by `apply_ops`).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ShellOp {
    VoiceMode,
    VoiceVolume(f32),
    VoiceDevice,
    ResetKeys,
    /// The hardware tier's recommended quality + texture pool (`hw::HardwareScaling`).
    UseRecommended,
}

/// What the Graphics page shows of the hardware detector (`hw::HardwareScaling`), refreshed by
/// `tick` only when it changes.
#[derive(Clone, Debug, PartialEq, Default)]
pub(super) struct HwView {
    pub detected: String,
    pub recommended: String,
    pub applied: bool,
    pub forced: Option<String>,
}

/// Screens drawn inside the shell (with the top bar). v3 has no top bar.
pub(super) fn in_shell(screen: Screen, v3: bool) -> bool {
    !v3 && matches!(screen, Screen::Home | Screen::Servers | Screen::Character | Screen::Friends | Screen::Profile | Screen::Settings | Screen::PlayMenu)
}

/// The OpenHL lockup above the panel: v2 on the screens outside the shell; v3 on the main menu and
/// the account screen (the sub-screens use the room for their content).
pub(super) fn big_header(screen: Screen, v3: bool) -> bool {
    if v3 { matches!(screen, Screen::Main | Screen::Login | Screen::Folder) } else { !in_shell(screen, false) }
}

/// The content panel's width for `screen` in a window `win` wide.
pub(super) fn panel_width(screen: Screen, v3: bool, win: Vec2, s: f32) -> f32 {
    let full = (win.x - 48.0 * s).min(1500.0 * s).max(320.0);
    match screen {
        Screen::Main => full.min(460.0 * s),
        Screen::Login if v3 => full.min(640.0 * s),
        Screen::Settings if v3 => full.min(1000.0 * s),
        Screen::Login | Screen::Folder | Screen::Character | Screen::PlayMenu => full.min(680.0 * s),
        _ => full,
    }
}

const TABS: [(&str, Screen); 6] = [("Home", Screen::Home), ("Play", Screen::Servers), ("Characters", Screen::Character), ("Friends", Screen::Friends), ("Profile", Screen::Profile), ("Settings", Screen::Settings)];

/// The house crest image path for a character's house (HL's own icon).
fn crest_path(house: shared::appearance::House) -> String {
    format!("/Game/UI/Icons/Misc/UI_T_House_{house:?}")
}

/// The selected character's house (its crest is the avatar).
pub(super) fn avatar_crest(st: &LauncherState) -> Option<String> {
    let name = st.selected_character()?;
    let look = match &st.account {
        Some(a) => a.looks.get(&name).cloned(),
        None => crate::appearance::load_character(&name).ok(),
    };
    look.map(|l| crest_path(l.house))
}

/// RC63: a waking realm's row: "Starting", with the wake's countdown while it lasts.
fn starting_text(st: &LauncherState, addr: &str) -> String {
    match st.servers.wake_eta(addr) {
        Some(left) if left > 0 => format!("Starting {}:{:02}", left / 60, left % 60),
        _ => "Starting".to_owned(),
    }
}

fn display_name(st: &LauncherState) -> String {
    match &st.account {
        Some(a) => a.session.account(),
        None if !st.login_name.trim().is_empty() => st.login_name.trim().to_owned(),
        None => "Player".into(),
    }
}

fn balance(st: &LauncherState) -> wallet::Balance {
    match &st.account {
        Some(a) => wallet::balance(Some(&a.session.server), Some(&a.session.account())),
        None => wallet::balance(None, None),
    }
}

/// An image of `size` (px) drawn at most `w` x `h`, keeping its aspect (contain).
fn contain(size: Vec2, w: f32, h: f32) -> (f32, f32) {
    let k = (w / size.x.max(1.0)).min(h / size.y.max(1.0));
    (size.x * k, size.y * k)
}

/// An avatar: the crest if loaded, else OpenHL's mark; square `d` px.
fn avatar(commands: &mut Commands, parent: Entity, theme: &UiTheme, ui: Option<&crate::hlui::HlUi>, st: &LauncherState, d: f32) {
    let crest = avatar_crest(st).and_then(|c| ui.and_then(|u| u.image(&c)));
    let holder = commands.spawn((Node { width: px(d), height: px(d), flex_shrink: 0.0, align_items: AlignItems::Center, justify_content: JustifyContent::Center, ..default() }, ChildOf(parent))).id();
    let (img, size) = match crest {
        Some((h, sz)) => (Some(h), sz.as_vec2()),
        None => (theme.image("mark"), theme.size("mark").as_vec2()),
    };
    if let Some(img) = img {
        let (w, h) = contain(size, d, d);
        commands.spawn((ImageNode::new(img), Node { width: px(w), height: px(h), ..default() }, ChildOf(holder)));
    }
}

/// Clickable text (tabs, links): header font, gold when `on`, a gold rule under it.
fn tab(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, act: Act, on: bool, size: f32, s: f32) {
    let b = commands
        .spawn((
            Button,
            act,
            crate::sfx::ui::UiSound, ShellRow { selected: on },
            Node { padding: UiRect::axes(px(12.0 * s), px(7.0 * s)), border: UiRect::bottom(px(if on { 2.0 * s } else { 0.0 })), flex_shrink: 0.0, ..default() },
            BorderColor::all(theme.gold),
            BackgroundColor(Color::NONE),
            ChildOf(parent),
        ))
        .id();
    commands.spawn((theme.text(label.to_uppercase(), size, if on { theme.gold } else { theme.text }, FontRole::Header), ChildOf(b)));
}

/// HL's own menu button (`menu_button`: `UI_BP_MenuTextButton` with its hover animations).
fn button(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, act: Act, primary: bool, s: f32) -> Entity {
    let _ = theme;
    super::menu_button::spawn(commands, parent, label, primary, false, s, Box::new(move |e| {
        e.insert(act.clone());
    }))
}

fn text(commands: &mut Commands, parent: Entity, theme: &UiTheme, t: impl Into<String>, size: f32, color: Color) -> Entity {
    let role = if color == theme.dim { FontRole::BodyItalic } else { FontRole::Body };
    commands.spawn((theme.text(t, size, color, role), ChildOf(parent))).id()
}

fn heading(commands: &mut Commands, parent: Entity, theme: &UiTheme, t: impl Into<String>, s: f32) {
    commands.spawn((theme.text(t, 22.0 * s, theme.gold, FontRole::Header), ChildOf(parent)));
}

fn rowbox(commands: &mut Commands, parent: Entity, gap: f32) -> Entity {
    commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(gap), row_gap: px(gap * 0.5), flex_wrap: FlexWrap::Wrap, ..default() }, ChildOf(parent))).id()
}

fn colbox(commands: &mut Commands, parent: Entity, node: Node) -> Entity {
    commands.spawn((Node { flex_direction: FlexDirection::Column, ..node }, ChildOf(parent))).id()
}

/// A text field `w` px wide (HL's input back; gold frame when focused). v3: the launcher's own field
/// (a dark well with a visible line, as every other field), compact for the toolbar rows.
fn input(commands: &mut Commands, parent: Entity, theme: &UiTheme, value: &str, placeholder: &str, act: Act, focused: bool, w: f32, s: f32) {
    if st_v3() {
        super::menu::field_sized(commands, parent, theme, value, placeholder, act, focused, w, 34.0 * s, 15.0 * s, s);
        return;
    }
    let shown = if value.is_empty() && !focused { placeholder.to_owned() } else { format!("{value}{}", if focused { "_" } else { "" }) };
    let color = if value.is_empty() && !focused { theme.dim } else { theme.text };
    let mut e = commands.spawn((Button, act, Node { width: px(w), padding: UiRect::axes(px(12.0 * s), px(8.0 * s)), overflow: Overflow::clip(), ..default() }, ChildOf(parent)));
    let img = if focused { theme.sliced("button_border", Vec4::new(0.2, 0.3, 0.2, 0.3), theme.gold) } else { theme.image("field_back").map(|i| ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(i) }) };
    match img {
        Some(i) => {
            e.insert(i);
        }
        None => {
            e.insert(BackgroundColor(Color::srgb(0.1, 0.1, 0.13)));
        }
    }
    let id = e.id();
    commands.spawn((theme.text(shown, 15.0 * s, color, FontRole::Body), ChildOf(id)));
}

/// What a server row shows before its name: its country's flag, OpenHL's mark for a realm, else
/// nothing (no blank plate).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RowIcon {
    Flag(String),
    Mark,
    None,
}

pub(super) fn row_icon(country: Option<&str>, realm: bool, flag_loaded: bool) -> RowIcon {
    match country {
        Some(c) if flag_loaded => RowIcon::Flag(c.to_owned()),
        _ if realm => RowIcon::Mark,
        _ => RowIcon::None,
    }
}

/// A row's [`RowIcon`] `h` px high (a flag at its aspect, at most twice as wide).
fn flag(commands: &mut Commands, parent: Entity, st: &LauncherState, theme: &UiTheme, cc: Option<&str>, realm: bool, h: f32) {
    let loaded = |c: &str| st.servers.flags.get(c).and_then(|f| f.clone());
    match row_icon(cc, realm, cc.is_some_and(|c| loaded(c).is_some())) {
        RowIcon::Flag(c) => {
            let Some((img, size)) = loaded(&c) else { return };
            let w = (h * size.x as f32 / size.y.max(1) as f32).min(h * 2.0);
            commands.spawn((ImageNode::new(img), Node { width: px(w), height: px(h), flex_shrink: 0.0, ..default() }, ChildOf(parent)));
        }
        RowIcon::Mark => {
            if let Some(img) = theme.image("mark") {
                let a = theme.size("mark").as_vec2();
                let d = h * 1.3;
                commands.spawn((ImageNode::new(img), Node { width: px(d * a.x / a.y.max(1.0)), height: px(d), flex_shrink: 0.0, ..default() }, ChildOf(parent)));
            }
        }
        RowIcon::None => {}
    }
}

/// The expanded server page (a list row, or an `openhl://join/` / `server/` link): name, flag,
/// state, players, ping, version, address; Play (first); the player's characters there when this PC
/// has a session for it; Report once they have played there; the host's listing.
fn server_page(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, i: usize, s: f32) {
    let e = &st.servers.entries[i];
    let k = key(&e.addr);
    let r = st.servers.rows().get(i).cloned().unwrap_or_default();
    let head = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(18.0 * s), width: percent(100), margin: UiRect::bottom(px(8.0 * s)), ..default() }, ChildOf(panel))).id();
    super::menu::btn(commands, head, theme, "Back", Act::ClosePage, super::menu::Btn::Normal, 150.0 * s, 44.0 * s, s);
    flag(commands, head, st, theme, r.country.as_deref(), st.servers.realm(&e.addr).is_some(), 24.0 * s);
    commands.spawn((theme.text(r.name.clone(), 26.0 * s, theme.gold, FontRole::Header), ChildOf(head)));
    let facts = rowbox(commands, panel, 16.0 * s);
    let (line, color) = match st.servers.status.get(&k) {
        Some(Status::Online { players, capacity, .. }) => (format!("{players} / {capacity} players"), theme.text),
        Some(Status::Incompatible(why)) => (why.clone(), theme.error),
        Some(Status::Offline(_)) => ("Offline".to_owned(), theme.error),
        Some(Status::CertChanged { .. }) => ("Certificate changed".to_owned(), theme.error),
        Some(Status::Asleep) => ("Asleep".to_owned(), theme.dim),
        Some(Status::Starting) => (starting_text(st, &e.addr), theme.gold),
        _ => ("Checking...".to_owned(), theme.dim),
    };
    dot(commands, facts, if matches!(st.servers.status.get(&k), Some(Status::Online { .. })) { green() } else { color }, 9.0 * s);
    text(commands, facts, theme, line, 14.0 * s, color);
    text(commands, facts, theme, r.ping.map_or("-".into(), |p| format!("{p} ms")), 14.0 * s, theme.text);
    let info = st.servers.details.get(&k);
    if let Some(v) = info.map(|i| i.version.clone()).filter(|v| !v.is_empty()) {
        text(commands, facts, theme, v, 13.0 * s, theme.dim);
    }
    text(commands, facts, theme, e.addr.clone(), 13.0 * s, theme.dim);
    let acts = rowbox(commands, panel, 6.0 * s);
    if st.servers.page_play {
        // Opened by a website's Play (`openhl://join/`): Play is the big first button.
        super::menu::btn(commands, acts, theme, "Play", Act::JoinServer(i), super::menu::Btn::Primary, 300.0 * s, 56.0 * s, s);
    } else {
        button(commands, acts, theme, "Play", Act::JoinServer(i), true, s);
    }
    button(commands, acts, theme, if r.favourite { "Unfavourite" } else { "Favourite" }, Act::ToggleFavourite, false, s);
    if st.selected_cert_changed() {
        button(commands, acts, theme, "Forget certificate", Act::ForgetCert, false, s);
    }
    if !(st.v3 && st.servers.realm(&e.addr).is_some()) {
        button(commands, acts, theme, "Remove", Act::RemoveServer, false, s);
    }
    if st.servers.can_report(&e.addr) {
        button(commands, acts, theme, "Report", Act::Report, false, s);
    }
    if !st.status.is_empty() {
        text(commands, panel, theme, st.status.clone(), 13.0 * s, theme.error);
    }
    let body = commands.spawn((ScrollList, Interaction::default(), Node { flex_direction: FlexDirection::Column, row_gap: px(6.0 * s), max_height: px(380.0 * s), min_height: px(0), overflow: Overflow::scroll_y(), margin: UiRect::top(px(10.0 * s)), ..default() }, ScrollPosition::default(), ChildOf(panel))).id();
    match st.servers.summaries.get(&k) {
        Some(super::servers::PageSummary::Ready(sum)) if !sum.characters.is_empty() => {
            commands.spawn((theme.text("YOUR CHARACTERS HERE", 13.0 * s, theme.gold, FontRole::Header), ChildOf(body)));
            for c in &sum.characters {
                let row = colbox(commands, body, Node { padding: UiRect::axes(px(8.0 * s), px(4.0 * s)), border: UiRect::left(px(2.0 * s)), ..default() });
                commands.entity(row).insert(BorderColor::all(theme.gold.with_alpha(0.5)));
                commands.spawn((theme.text(super::directory::clean_name(&c.name, "?"), 15.0 * s, theme.text, FontRole::Header), ChildOf(row)));
                let line = super::played::character_line(c);
                if !line.is_empty() {
                    text(commands, row, theme, line, 13.0 * s, theme.dim);
                }
            }
        }
        Some(super::servers::PageSummary::Loading) => {
            text(commands, body, theme, "Loading your characters...", 13.0 * s, theme.dim);
        }
        _ => {}
    }
    if let Some(i) = info {
        if !i.description.is_empty() {
            text(commands, body, theme, i.description.clone(), 14.0 * s, theme.text);
        }
        if !i.tags.is_empty() {
            let tr = rowbox(commands, body, 6.0 * s);
            for t in &i.tags {
                let pill = commands.spawn((Node { padding: UiRect::axes(px(8.0 * s), px(2.0 * s)), border: UiRect::all(px(1.0)), ..default() }, BorderColor::all(theme.gold.with_alpha(0.5)), ChildOf(tr))).id();
                text(commands, pill, theme, t.clone(), 12.0 * s, theme.gold);
            }
        }
        for (label, items) in [("RULES", &i.rules), ("PLUGINS", &i.plugins)] {
            if !items.is_empty() {
                commands.spawn((theme.text(label, 13.0 * s, theme.gold, FontRole::Header), ChildOf(body)));
                for (n, x) in items.iter().enumerate() {
                    text(commands, body, theme, if label == "RULES" { format!("{}. {x}", n + 1) } else { x.clone() }, 13.0 * s, theme.text);
                }
            }
        }
    }
}

/// A checkbox with its label (the server list's filters, List publicly).
fn checkbox(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, act: Act, on: bool, s: f32) {
    let t = commands
        .spawn((
            Button,
            act,
            crate::sfx::ui::UiSound,
            ShellRow { selected: on },
            Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(6.0 * s), padding: UiRect::axes(px(8.0 * s), px(5.0 * s)), flex_shrink: 0.0, ..default() },
            BackgroundColor(Color::NONE),
            ChildOf(parent),
        ))
        .id();
    commands.spawn((Node { width: px(12.0 * s), height: px(12.0 * s), flex_shrink: 0.0, border: UiRect::all(px(1.5 * s)), ..default() }, BorderColor::all(theme.gold), BackgroundColor(if on { theme.gold } else { Color::NONE }), ChildOf(t)));
    commands.spawn((theme.text(label, 13.0 * s, if on { theme.gold } else { theme.text }, FontRole::Body), TextLayout { linebreak: bevy::text::LineBreak::NoWrap, ..default() }, ChildOf(t)));
}

/// A small coloured status dot.
fn dot(commands: &mut Commands, parent: Entity, color: Color, d: f32) {
    commands.spawn((Node { width: px(d), height: px(d), flex_shrink: 0.0, border_radius: BorderRadius::MAX, ..default() }, BackgroundColor(color), ChildOf(parent)));
}

fn green() -> Color {
    Color::srgb(0.36, 0.78, 0.42)
}

// ---------------------------------------------------------------------------
// Top bar
// ---------------------------------------------------------------------------

pub(super) fn nav(commands: &mut Commands, slot: Entity, st: &LauncherState, theme: &UiTheme, ui: Option<&crate::hlui::HlUi>, s: f32) {
    let bar = commands
        .spawn((
            Node {
                width: percent(100),
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::axes(px(20.0 * s), px(8.0 * s)),
                column_gap: px(16.0 * s),
                border: UiRect::bottom(px(1.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.02, 0.03, 0.08, 0.82)),
            BorderColor::all(theme.gold.with_alpha(0.35)),
            ChildOf(slot),
        ))
        .id();
    // Brand: mark + wordmark (our art, at its aspect).
    let brand = commands.spawn((Button, Act::Tab(Screen::Home), Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), ..default() }, ChildOf(bar))).id();
    for (k, h) in [("mark", 40.0 * s), ("wordmark", 30.0 * s)] {
        if let Some(img) = theme.image(k) {
            let a = theme.size(k).as_vec2();
            commands.spawn((ImageNode::new(img), Node { width: px(h * a.x / a.y.max(1.0)), height: px(h), ..default() }, ChildOf(brand)));
        }
    }
    let tabs = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, column_gap: px(4.0 * s), ..default() }, ChildOf(bar))).id();
    for (label, screen) in TABS {
        let on = st.screen == screen || (screen == Screen::Servers && st.screen == Screen::PlayMenu);
        tab(commands, tabs, theme, label, Act::Tab(screen), on, 15.0 * s, s);
    }
    // Right: balance, then the profile chip.
    let right = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(14.0 * s), ..default() }, ChildOf(bar))).id();
    let b = balance(st);
    let bal = commands.spawn((Button, Act::Tab(Screen::Profile), Node { flex_direction: FlexDirection::Column, align_items: AlignItems::FlexEnd, ..default() }, ChildOf(right))).id();
    commands.spawn((theme.text(format!("{} Galleons", b.amount_text()), 15.0 * s, theme.gold, FontRole::Header), ChildOf(bal)));
    if b.placeholder {
        commands.spawn((theme.text("TEMP BALANCE", 10.0 * s, theme.dim, FontRole::Body), ChildOf(bal)));
    }
    let chip = commands
        .spawn((
            Button,
            Act::Tab(Screen::Profile),
            crate::sfx::ui::UiSound, ShellRow { selected: st.screen == Screen::Profile },
            Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), padding: UiRect::axes(px(10.0 * s), px(4.0 * s)), border: UiRect::all(px(1.0)), ..default() },
            BorderColor::all(theme.gold.with_alpha(0.5)),
            BackgroundColor(Color::NONE),
            ChildOf(right),
        ))
        .id();
    avatar(commands, chip, theme, ui, st, 34.0 * s);
    let who = commands.spawn((Node { flex_direction: FlexDirection::Column, ..default() }, ChildOf(chip))).id();
    commands.spawn((theme.text(display_name(st), 14.0 * s, theme.text, FontRole::Header), ChildOf(who)));
    let sub = match (&st.account, st.selected_character()) {
        (Some(a), _) => a.session.server.clone(),
        (None, Some(c)) => format!("{c} (no account)"),
        (None, None) => "No account".into(),
    };
    commands.spawn((theme.text(sub, 11.0 * s, theme.dim, FontRole::Body), ChildOf(who)));
}

// ---------------------------------------------------------------------------
// Home
// ---------------------------------------------------------------------------

pub(super) fn home(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, w: f32, s: f32) {
    let cols = rowbox(commands, panel, 28.0 * s);
    commands.entity(cols).insert(Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, align_items: AlignItems::FlexStart, column_gap: px(28.0 * s), row_gap: px(16.0 * s), ..default() });
    let left_w = if w > 900.0 * s { w * 0.5 } else { w };
    let left = colbox(commands, cols, Node { width: px(left_w), row_gap: px(10.0 * s), ..default() });
    heading(commands, left, theme, format!("Welcome, {}", display_name(st)), s);
    text(commands, left, theme, "OpenHL is an open source client for Hogwarts Legacy. Find a server, meet your friends and play the castle together.", 15.0 * s, theme.text);
    ui_theme::spawn_divider(commands, left, theme, "divider", 240.0 * s);
    // Continue: the selected character on the last server.
    let last = st.servers.meta.recent.first().map(|r| r.addr.clone());
    match (st.selected_character(), &last) {
        (Some(c), Some(addr)) => {
            let name = st.servers.entries.iter().find(|e| key(&e.addr) == key(addr)).map_or(addr.clone(), |e| e.name.clone());
            text(commands, left, theme, format!("Continue as {c} on {name}"), 15.0 * s, theme.gold);
            let r = rowbox(commands, left, 8.0 * s);
            button(commands, r, theme, "Continue", Act::ContinueLast, true, s);
            button(commands, r, theme, "Find a server", Act::Tab(Screen::Servers), false, s);
        }
        (Some(c), None) => {
            text(commands, left, theme, format!("Playing as {c}. Pick a server to join."), 15.0 * s, theme.text);
            let r = rowbox(commands, left, 8.0 * s);
            button(commands, r, theme, "Find a server", Act::Tab(Screen::Servers), true, s);
            button(commands, r, theme, "Play offline", Act::PlayOffline, false, s);
        }
        (None, _) => {
            text(commands, left, theme, "Create your character first: your look, house and name.", 15.0 * s, theme.text);
            let r = rowbox(commands, left, 8.0 * s);
            button(commands, r, theme, "Create a character", Act::NewCharacter, true, s);
        }
    }
    let r = rowbox(commands, left, 8.0 * s);
    button(commands, r, theme, "Characters", Act::Tab(Screen::Character), false, s);
    button(commands, r, theme, "Friends", Act::Tab(Screen::Friends), false, s);
    text(commands, left, theme, "Host your own: run openhl-server on this PC, then join \"This PC\" in Play.", 13.0 * s, theme.dim);
    // News (our own).
    let right_w = if w > 900.0 * s { w - left_w - 28.0 * s } else { w };
    let right = colbox(commands, cols, Node { width: px(right_w), row_gap: px(12.0 * s), ..default() });
    commands.spawn((theme.text("NEWS", 16.0 * s, theme.gold, FontRole::Header), ChildOf(right)));
    for n in super::news::NEWS {
        let card = colbox(commands, right, Node { row_gap: px(4.0 * s), padding: UiRect::all(px(12.0 * s)), border: UiRect::left(px(2.0 * s)), ..default() });
        commands.entity(card).insert((BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.035)), BorderColor::all(theme.gold.with_alpha(0.6))));
        commands.spawn((theme.text(n.title, 16.0 * s, theme.text, FontRole::Header), ChildOf(card)));
        text(commands, card, theme, n.date, 12.0 * s, theme.dim);
        text(commands, card, theme, n.body, 14.0 * s, theme.text);
    }
}

// ---------------------------------------------------------------------------
// Play: the server browser
// ---------------------------------------------------------------------------

pub(super) fn play(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, w: f32, s: f32) {
    if let Some(i) = st.servers.page_index() {
        server_page(commands, panel, st, theme, i, s);
        return;
    }
    if st.v3 {
        super::menu::header(commands, panel, theme, "Servers", s);
    }
    let b = &st.servers.browse;
    // Toolbar: views, search, filters.
    let bar = rowbox(commands, panel, 8.0 * s);
    for (label, v) in [("All servers", View::All), ("Favourites", View::Favourites), ("Recent", View::Recent)] {
        tab(commands, bar, theme, label, Act::ServerView(v), b.view == v, 14.0 * s, s);
    }
    input(commands, bar, theme, &b.search, if st.v3 { "Search" } else { "Search name, tag or address" }, Act::FocusSearch, st.focus == Focus::Search, if st.v3 { 240.0 * s } else { (w * 0.28).clamp(200.0 * s, 360.0 * s) }, s);
    let filters: &[(&str, Filter)] = if st.v3 { &[] } else { &[("Hide offline", Filter::HideOffline), ("Hide full", Filter::HideFull), ("Hide empty", Filter::HideEmpty), ("Same version", Filter::CompatibleOnly)] };
    for &(label, f) in filters {
        checkbox(commands, bar, theme, label, Act::ToggleFilter(f), b.filter_on(f), s);
    }
    if st.v3 {
        // Refresh at the row's right end, level with the tabs.
        commands.spawn((Node { flex_grow: 1.0, ..default() }, ChildOf(bar)));
    }
    button(commands, bar, theme, "Refresh", Act::RefreshServers, false, s);
    if st.v3 {
        commands.entity(bar).insert(Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), width: percent(100), ..default() });
    }

    // Body: list | details.
    let gap = 18.0 * s;
    let detail_w = (w * 0.36).clamp(300.0 * s, 500.0 * s).min(w);
    let wide = w - detail_w - gap > 420.0 * s;
    let list_w = if wide { w - detail_w - gap } else { w };
    let body = commands.spawn((Node { flex_direction: if wide { FlexDirection::Row } else { FlexDirection::Column }, column_gap: px(gap), row_gap: px(gap), margin: UiRect::top(px(8.0 * s)), min_height: px(0), flex_shrink: 1.0, ..default() }, ChildOf(panel))).id();
    let left = colbox(commands, body, Node { width: px(list_w), min_height: px(0), flex_shrink: 1.0, ..default() });
    let rows = st.servers.rows();
    let order = super::servers::visible(&rows, b);
    // Columns: fav | name | players | ping | tags.
    let (c_fav, c_flag, c_players, c_ping) = (22.0 * s, 40.0 * s, 104.0 * s, 72.0 * s);
    let c_tags = if list_w > 760.0 * s { 170.0 * s } else { 0.0 };
    let head = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, padding: UiRect::axes(px(8.0 * s), px(4.0 * s)), border: UiRect::bottom(px(1.0)), ..default() }, BorderColor::all(theme.gold.with_alpha(0.4)), ChildOf(left))).id();
    let col_head = |commands: &mut Commands, label: &str, col: SortCol, width: Option<f32>| {
        let on = b.sort == col;
        let arrow = if on { if b.descending { " v" } else { " ^" } } else { "" };
        let n = commands
            .spawn((
                Button,
                Act::SortBy(col),
                Node { width: width.map_or(Val::Auto, px), flex_grow: if width.is_none() { 1.0 } else { 0.0 }, flex_shrink: 0.0, ..default() },
                ChildOf(head),
            ))
            .id();
        commands.spawn((theme.text(format!("{label}{arrow}"), 12.0 * s, if on { theme.gold } else { theme.dim }, FontRole::Header), ChildOf(n)));
    };
    commands.spawn((Node { width: px(c_fav + c_flag), flex_shrink: 0.0, ..default() }, ChildOf(head)));
    col_head(commands, "NAME", SortCol::Name, None);
    col_head(commands, "PLAYERS", SortCol::Players, Some(c_players));
    col_head(commands, "PING", SortCol::Ping, Some(c_ping));
    if c_tags > 0.0 {
        col_head(commands, "TAGS", SortCol::Tags, Some(c_tags));
    }
    let list = commands.spawn((ScrollList, Interaction::default(), Node { flex_direction: FlexDirection::Column, max_height: px(380.0 * s), min_height: px(0), overflow: Overflow::scroll_y(), ..default() }, ScrollPosition::default(), ChildOf(left))).id();
    if order.is_empty() {
        let msg = match b.view {
            // RC83: v3 says what is empty, no instructions.
            View::Favourites if st.v3 => "No favourites.",
            View::Recent if st.v3 => "No recent servers.",
            View::All if st.v3 && !b.search.is_empty() => "No match.",
            View::All if st.v3 => "No servers.",
            View::Favourites => "No favourites yet: select a server and press Favourite.",
            View::Recent => "No recent servers: the ones you join show here.",
            View::All if !b.search.is_empty() => "No server matches your search.",
            View::All => "No servers match the filters.",
        };
        text(commands, list, theme, msg, 14.0 * s, theme.dim);
    }
    let mut community_head = false;
    for &i in &order {
        let r = &rows[i];
        let e = &st.servers.entries[i];
        let sel = i == st.servers.selected;
        if r.community && !community_head {
            community_head = true;
            let h = commands.spawn((Node { padding: UiRect::new(px(8.0 * s), px(8.0 * s), px(12.0 * s), px(4.0 * s)), border: UiRect::bottom(px(1.0)), ..default() }, BorderColor::all(theme.gold.with_alpha(0.25)), ChildOf(list))).id();
            commands.spawn((theme.text("COMMUNITY", 12.0 * s, theme.gold, FontRole::Header), ChildOf(h)));
        }
        let row = commands
            .spawn((
                Button,
                Act::OpenServer(i),
                crate::sfx::ui::UiSound, ShellRow { selected: sel },
                Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, padding: UiRect::axes(px(8.0 * s), px(7.0 * s)), border: UiRect::bottom(px(1.0)), ..default() },
                BackgroundColor(Color::NONE),
                BorderColor::all(Color::srgba(1.0, 1.0, 1.0, 0.06)),
                ChildOf(list),
            ))
            .id();
        let fav = commands.spawn((Node { width: px(c_fav), flex_shrink: 0.0, ..default() }, ChildOf(row))).id();
        if r.favourite {
            dot(commands, fav, theme.gold, 8.0 * s);
        }
        let fl = commands.spawn((Node { width: px(c_flag), flex_shrink: 0.0, ..default() }, ChildOf(row))).id();
        flag(commands, fl, st, theme, r.country.as_deref(), st.servers.realm(&e.addr).is_some(), 18.0 * s);
        let name = colbox(commands, row, Node { flex_grow: 1.0, flex_shrink: 1.0, min_width: px(0), overflow: Overflow::clip(), ..default() });
        let status = match st.servers.status.get(&key(&e.addr)) {
            None | Some(Status::Checking) => ("Checking...".to_owned(), theme.dim),
            Some(Status::Online { .. }) => (e.addr.clone(), theme.dim),
            Some(Status::Offline(_)) => (format!("{}  Offline", e.addr), theme.error),
            Some(Status::Incompatible(_)) => (format!("{}  Different version", e.addr), theme.error),
            Some(Status::CertChanged { .. }) => (format!("{}  Certificate changed", e.addr), theme.error),
            Some(Status::Asleep) => ("Asleep".to_owned(), theme.dim),
            Some(Status::Starting) => (starting_text(st, &e.addr), theme.gold),
        };
        commands.spawn((theme.text(r.name.clone(), 15.0 * s, if sel { theme.gold } else { theme.text }, FontRole::Body), ChildOf(name)));
        commands.spawn((theme.text(status.0, 12.0 * s, status.1, FontRole::Body), ChildOf(name)));
        let players = if r.online && r.compatible && r.capacity > 0 { format!("{} / {}", r.players, r.capacity) } else { "-".into() };
        let pc = commands.spawn((Node { width: px(c_players), flex_shrink: 0.0, ..default() }, ChildOf(row))).id();
        text(commands, pc, theme, players, 14.0 * s, theme.text);
        let pg = commands.spawn((Node { width: px(c_ping), flex_shrink: 0.0, ..default() }, ChildOf(row))).id();
        let ping_col = match r.ping {
            Some(p) if p < 80 => green(),
            Some(p) if p < 160 => theme.gold,
            Some(_) => theme.error,
            None => theme.dim,
        };
        text(commands, pg, theme, r.ping.map_or("-".into(), |p| format!("{p} ms")), 14.0 * s, ping_col);
        if c_tags > 0.0 {
            let tg = commands.spawn((Node { width: px(c_tags), flex_shrink: 0.0, overflow: Overflow::clip(), ..default() }, ChildOf(row))).id();
            text(commands, tg, theme, r.tags.join(", "), 12.0 * s, theme.dim);
        }
    }
    // Direct connect + offline + who's playing.
    let foot = rowbox(commands, left, 8.0 * s);
    commands.entity(foot).insert(Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), row_gap: px(4.0 * s), flex_wrap: FlexWrap::Wrap, margin: UiRect::top(px(10.0 * s)), ..default() });
    input(commands, foot, theme, &st.servers.direct, if st.v3 { "IP or host:port" } else { "Direct connect: host:port" }, Act::FocusDirect, st.focus == Focus::Direct, if st.v3 { 220.0 * s } else { (list_w * 0.42).clamp(200.0 * s, 340.0 * s) }, s);
    let listing = st.servers.list_publicly && st.servers.directory_on();
    button(commands, foot, theme, if listing && st.v3 { "List" } else if st.v3 { "Join" } else { "Connect" }, Act::DirectConnect, false, s);
    if st.servers.directory_on() {
        checkbox(commands, foot, theme, "List publicly", Act::TogglePublic, st.servers.list_publicly, s);
    }
    if st.v3 {
        // Two rows that never wrap or squeeze: join by address (and Play offline at the right), then
        // hosting this PC (Host, or its address, Copy, Stop; the port line under it).
        commands.spawn((Node { flex_grow: 1.0, ..default() }, ChildOf(foot)));
        commands.entity(foot).insert(Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), width: percent(100), margin: UiRect::top(px(10.0 * s)), ..default() });
        button(commands, foot, theme, "Play offline", Act::PlayOffline, false, s);
        let host = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), width: percent(100), margin: UiRect::top(px(6.0 * s)), ..default() }, ChildOf(left))).id();
        host_controls(commands, left, host, st, theme, s);
    } else {
        button(commands, foot, theme, "Add to list", Act::AddDirect, false, s);
        button(commands, foot, theme, "Play offline", Act::PlayOffline, false, s);
    }
    if let Some((line, ok)) = &st.servers.listing_line {
        text(commands, left, theme, line.clone(), 13.0 * s, if *ok { theme.gold } else { theme.error });
    }
    if !st.v3 {
        let who = st.selected_character().map_or("No character selected".to_owned(), |c| format!("Playing as {c}"));
        let wr = rowbox(commands, left, 8.0 * s);
        text(commands, wr, theme, who, 13.0 * s, theme.dim);
        tab(commands, wr, theme, "Change", Act::Tab(Screen::Character), false, 12.0 * s, s);
    }

    // Details.
    let d = colbox(commands, body, Node { width: px(if wide { detail_w } else { w }), row_gap: px(8.0 * s), padding: UiRect::all(px(12.0 * s)), ..default() });
    commands.entity(d).insert(BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.28)));
    let Some(e) = st.servers.entries.get(st.servers.selected) else {
        if !st.v3 {
            text(commands, d, theme, "Select a server to see its details.", 14.0 * s, theme.dim);
        }
        return;
    };
    let k = key(&e.addr);
    let info = st.servers.details.get(&k);
    let r = rows.get(st.servers.selected).cloned().unwrap_or_default();
    banner(commands, d, st, theme, &k, (if wide { detail_w } else { w }) - 24.0 * s, s);
    commands.spawn((theme.text(r.name.clone(), 20.0 * s, theme.gold, FontRole::Header), ChildOf(d)));
    if !st.v3 {
        text(commands, d, theme, e.addr.clone(), 12.0 * s, theme.dim);
    }
    let facts = rowbox(commands, d, 14.0 * s);
    match st.servers.status.get(&k) {
        Some(Status::Online { players, capacity, ping_ms, pack, .. }) => {
            dot(commands, facts, green(), 9.0 * s);
            text(commands, facts, theme, format!("{players} / {capacity} players"), 14.0 * s, theme.text);
            text(commands, facts, theme, format!("{ping_ms} ms"), 14.0 * s, theme.text);
            // The server's custom content (docs/design/content-packs.md §4.3): its size, nothing fetched.
            if *pack > 0 {
                text(commands, facts, theme, crate::packs::size_text(*pack), 14.0 * s, theme.text);
            }
            if !st.v3 {
                text(commands, facts, theme, "Same version as you", 13.0 * s, green());
            }
        }
        Some(Status::Incompatible(why)) => {
            dot(commands, facts, theme.error, 9.0 * s);
            text(commands, facts, theme, why.clone(), 13.0 * s, theme.error);
        }
        Some(Status::Offline(_)) => {
            dot(commands, facts, theme.error, 9.0 * s);
            text(commands, facts, theme, "Offline (not answering)", 14.0 * s, theme.error);
        }
        Some(Status::CertChanged { .. }) => {
            dot(commands, facts, theme.error, 9.0 * s);
            text(commands, facts, theme, super::ui::CERT_CHANGED_HELP, 13.0 * s, theme.error);
        }
        Some(Status::Asleep) => {
            dot(commands, facts, theme.dim, 9.0 * s);
            text(commands, facts, theme, "Asleep", 14.0 * s, theme.dim);
        }
        Some(Status::Starting) => {
            dot(commands, facts, theme.gold, 9.0 * s);
            text(commands, facts, theme, starting_text(st, &e.addr), 14.0 * s, theme.gold);
        }
        _ => {
            text(commands, facts, theme, "Checking...", 14.0 * s, theme.dim);
        }
    }
    let acts = rowbox(commands, d, 6.0 * s);
    button(commands, acts, theme, "Join", Act::JoinServer(st.servers.selected), true, s);
    button(commands, acts, theme, if r.favourite { "Unfavourite" } else { "Favourite" }, Act::ToggleFavourite, false, s);
    if st.selected_cert_changed() {
        button(commands, acts, theme, "Forget certificate", Act::ForgetCert, false, s);
    }
    if !(st.v3 && st.servers.realm(&e.addr).is_some()) {
        button(commands, acts, theme, "Remove", Act::RemoveServer, false, s);
    }
    if !st.status.is_empty() {
        text(commands, d, theme, st.status.clone(), 13.0 * s, theme.error);
    }
    // The host's listing scrolls inside the column (a long rules list never runs off the panel).
    let d = commands.spawn((ScrollList, Interaction::default(), Node { flex_direction: FlexDirection::Column, row_gap: px(6.0 * s), max_height: px(150.0 * s), min_height: px(0), overflow: Overflow::scroll_y(), ..default() }, ScrollPosition::default(), ChildOf(d))).id();
    if let Some(i) = info {
        if !i.version.is_empty() {
            text(commands, d, theme, format!("Server version {}", i.version), 12.0 * s, theme.dim);
        }
        if !i.description.is_empty() {
            text(commands, d, theme, i.description.clone(), 14.0 * s, theme.text);
        }
        if !i.tags.is_empty() {
            let tr = rowbox(commands, d, 6.0 * s);
            for t in &i.tags {
                let pill = commands.spawn((Node { padding: UiRect::axes(px(8.0 * s), px(2.0 * s)), border: UiRect::all(px(1.0)), ..default() }, BorderColor::all(theme.gold.with_alpha(0.5)), ChildOf(tr))).id();
                text(commands, pill, theme, t.clone(), 12.0 * s, theme.gold);
            }
        }
        for (label, items) in [("RULES", &i.rules), ("PLUGINS", &i.plugins)] {
            if !items.is_empty() {
                commands.spawn((theme.text(label, 13.0 * s, theme.gold, FontRole::Header), ChildOf(d)));
                for (n, x) in items.iter().enumerate() {
                    text(commands, d, theme, if label == "RULES" { format!("{}. {x}", n + 1) } else { x.clone() }, 13.0 * s, theme.text);
                }
            }
        }
    }
}

/// RC83: Host (start a server on this PC) or, while one runs here, its address with Copy and Stop,
/// and one line under the row for internet play.
fn host_controls(commands: &mut Commands, col: Entity, foot: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let pc = key(&super::servers::this_pc().addr);
    let online = matches!(st.servers.status.get(&pc), Some(Status::Online { .. }));
    let ours = st.servers.host.is_some();
    if !ours && !online {
        button(commands, foot, theme, "Host", Act::HostServer, false, s);
        if let Some(e) = &st.servers.host_error {
            text(commands, col, theme, e.clone(), 13.0 * s, theme.error);
        }
        return;
    }
    let port = st.servers.host.as_ref().map_or(super::host::PORT, |h| h.port);
    let addr = super::host::share_addr(port);
    if online {
        dot(commands, foot, green(), 9.0 * s);
        commands.spawn((theme.text(addr, 16.0 * s, theme.text, FontRole::Header), ChildOf(foot)));
        button(commands, foot, theme, "Copy", Act::CopyHostAddr, false, s);
    } else {
        commands.spawn((theme.text("Starting server…", 15.0 * s, theme.gold, FontRole::Body), ChildOf(foot)));
    }
    if ours {
        button(commands, foot, theme, "Stop", Act::StopHost, false, s);
    }
    if online {
        let line = commands.spawn((Node { width: percent(100), justify_content: JustifyContent::FlexEnd, margin: UiRect::top(px(4.0 * s)), ..default() }, ChildOf(col))).id();
        text(commands, line, theme, super::host::internet_line(port), 13.0 * s, theme.dim);
    }
}

/// The selected server's banner in a 32:9 box `w` wide: the server's image covering it
/// (cropped to the box, never stretched), else our backdrop with the OpenHL mark.
fn banner(commands: &mut Commands, parent: Entity, st: &LauncherState, theme: &UiTheme, k: &str, w: f32, s: f32) {
    let w = w.min(420.0 * s);
    let h = (w * 9.0 / 32.0).round();
    let bx = commands.spawn((Node { width: px(w), height: px(h), overflow: Overflow::clip(), flex_shrink: 0.0, align_items: AlignItems::Center, justify_content: JustifyContent::Center, ..default() }, BackgroundColor(Color::srgb(0.03, 0.07, 0.17)), ChildOf(parent))).id();
    let cover = |commands: &mut Commands, img: Handle<Image>, size: Vec2| {
        let k = (w / size.x.max(1.0)).max(h / size.y.max(1.0));
        let (iw, ih) = (size.x * k, size.y * k);
        commands.spawn((ImageNode::new(img), Node { position_type: PositionType::Absolute, width: px(iw), height: px(ih), left: px((w - iw) * 0.5), top: px((h - ih) * 0.5), ..default() }, ChildOf(bx)));
    };
    match st.servers.banners.get(k) {
        Some(Banner::Ready(img, size)) => cover(commands, img.clone(), size.as_vec2()),
        _ => {
            if let Some(bg) = theme.image("background") {
                cover(commands, bg, theme.size("background").as_vec2());
            }
            if let Some(m) = theme.image("mark") {
                let (mw, mh) = contain(theme.size("mark").as_vec2(), h * 0.8, h * 0.8);
                commands.spawn((ImageNode::new(m), Node { width: px(mw), height: px(mh), ..default() }, ChildOf(bx)));
            }
            if matches!(st.servers.banners.get(k), Some(Banner::Loading | Banner::Fetched(_))) {
                let n = commands.spawn((Node { position_type: PositionType::Absolute, right: px(8.0 * s), bottom: px(6.0 * s), ..default() }, ChildOf(bx))).id();
                text(commands, n, theme, "Loading banner...", 11.0 * s, theme.dim);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Friends
// ---------------------------------------------------------------------------

pub(super) fn friends(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, w: f32, s: f32) {
    let fs = &st.friends;
    let list = fs.store.list();
    heading(commands, panel, theme, "Friends", s);
    let online = list.iter().filter(|f| fs.presence.of(f) == Online::Playing).count();
    text(commands, panel, theme, format!("{online} of {} playing now", list.len()), 14.0 * s, theme.dim);
    let body = rowbox(commands, panel, 20.0 * s);
    commands.entity(body).insert(Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, align_items: AlignItems::FlexStart, column_gap: px(20.0 * s), row_gap: px(12.0 * s), margin: UiRect::top(px(6.0 * s)), ..default() });
    let side_w = (w * 0.32).clamp(280.0 * s, 420.0 * s).min(w);
    let list_w = if w - side_w - 20.0 * s > 360.0 * s { w - side_w - 20.0 * s } else { w };
    let left = colbox(commands, body, Node { width: px(list_w), ..default() });
    let rows = commands.spawn((ScrollList, Interaction::default(), Node { flex_direction: FlexDirection::Column, max_height: px(400.0 * s), overflow: Overflow::scroll_y(), ..default() }, ScrollPosition::default(), ChildOf(left))).id();
    if list.is_empty() {
        text(commands, rows, theme, "No friends yet. Add one with their character name and server, like  Ada @ play.example.com", 14.0 * s, theme.dim);
    }
    // Playing first, then by name.
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by_key(|&i| (fs.presence.of(&list[i]) != Online::Playing, list[i].name.to_lowercase()));
    for i in order {
        let f = &list[i];
        let sel = i == fs.selected;
        let r = commands
            .spawn((
                Button,
                Act::SelectFriend(i),
                crate::sfx::ui::UiSound, ShellRow { selected: sel },
                Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(10.0 * s), padding: UiRect::axes(px(10.0 * s), px(8.0 * s)), border: UiRect::bottom(px(1.0)), ..default() },
                BackgroundColor(Color::NONE),
                BorderColor::all(Color::srgba(1.0, 1.0, 1.0, 0.06)),
                ChildOf(rows),
            ))
            .id();
        let p = fs.presence.of(f);
        let server_name = st.servers.entries.iter().find(|e| key(&e.addr) == key(&f.server)).map_or(f.server.clone(), |e| e.name.clone());
        let (c, line) = match &p {
            Online::Playing => (green(), format!("Playing on {server_name}")),
            Online::Offline => (theme.dim, format!("Offline ({server_name})")),
            Online::Checking => (theme.dim, format!("Checking {server_name}...")),
            Online::Unknown(_) => (theme.error, format!("{server_name} isn't answering")),
        };
        dot(commands, r, c, 10.0 * s);
        let col = colbox(commands, r, Node { flex_grow: 1.0, min_width: px(0), ..default() });
        commands.spawn((theme.text(f.name.clone(), 15.0 * s, if sel { theme.gold } else { theme.text }, FontRole::Body), ChildOf(col)));
        text(commands, col, theme, line, 12.0 * s, if p == Online::Playing { green() } else { theme.dim });
    }
    if let Some(f) = list.get(fs.selected) {
        let a = rowbox(commands, left, 6.0 * s);
        commands.entity(a).insert(Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, column_gap: px(6.0 * s), margin: UiRect::top(px(8.0 * s)), ..default() });
        let playing = fs.presence.of(f) == Online::Playing;
        button(commands, a, theme, &format!("Join {}", f.name), Act::JoinFriend, playing, s);
        button(commands, a, theme, "Remove friend", Act::RemoveFriend, false, s);
        button(commands, a, theme, "Refresh", Act::RefreshFriends, false, s);
    }
    // Side: add + requests.
    let side = colbox(commands, body, Node { width: px(if list_w < w { side_w } else { w }), row_gap: px(8.0 * s), padding: UiRect::all(px(12.0 * s)), align_items: AlignItems::FlexStart, ..default() });
    commands.entity(side).insert(BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.28)));
    commands.spawn((theme.text("ADD A FRIEND", 14.0 * s, theme.gold, FontRole::Header), ChildOf(side)));
    text(commands, side, theme, "Their character name and server. Without a server, the one you play on is used.", 13.0 * s, theme.dim);
    input(commands, side, theme, &fs.typed, "Name @ host:port", Act::FocusAddFriend, st.focus == Focus::AddFriend, side_w.min(w) - 24.0 * s, s);
    button(commands, side, theme, "Add friend", Act::AddFriend, false, s);
    commands.spawn((theme.text("PENDING REQUESTS", 14.0 * s, theme.gold, FontRole::Header), ChildOf(side)));
    let reqs = fs.store.requests();
    if reqs.is_empty() {
        text(commands, side, theme, "No pending requests.", 13.0 * s, theme.dim);
    }
    for r in reqs {
        text(commands, side, theme, format!("{} ({})", r.from, r.server), 13.0 * s, theme.text);
    }
    text(commands, side, theme, fs.store.describe(), 12.0 * s, theme.dim);
    if !st.status.is_empty() {
        text(commands, side, theme, st.status.clone(), 13.0 * s, theme.error);
    }
}

// ---------------------------------------------------------------------------
// Profile
// ---------------------------------------------------------------------------

pub(super) fn profile(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, ui: Option<&crate::hlui::HlUi>, w: f32, s: f32) {
    let top = rowbox(commands, panel, 20.0 * s);
    avatar(commands, top, theme, ui, st, 112.0 * s);
    let who = colbox(commands, top, Node { row_gap: px(4.0 * s), ..default() });
    heading(commands, who, theme, display_name(st), s);
    match &st.account {
        Some(a) => text(commands, who, theme, format!("Account on {}", a.session.server), 14.0 * s, theme.text),
        None => text(commands, who, theme, "Playing without an account (offline, or servers that don't use accounts)", 14.0 * s, theme.dim),
    };
    let (total, _) = st.slot_counts();
    text(commands, who, theme, format!("{} of {total} character slots used", st.characters.len()), 13.0 * s, theme.dim);
    ui_theme::spawn_divider(commands, panel, theme, "divider", (w * 0.5).min(240.0 * s));
    let cards = rowbox(commands, panel, 16.0 * s);
    commands.entity(cards).insert(Node { flex_direction: FlexDirection::Row, flex_wrap: FlexWrap::Wrap, align_items: AlignItems::FlexStart, column_gap: px(16.0 * s), row_gap: px(12.0 * s), ..default() });
    let card_w = if w > 760.0 * s { (w - 16.0 * s) * 0.5 } else { w };
    // Balance.
    let c = colbox(commands, cards, Node { width: px(card_w), row_gap: px(6.0 * s), padding: UiRect::all(px(14.0 * s)), ..default() });
    commands.entity(c).insert(BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.28)));
    commands.spawn((theme.text("BALANCE", 14.0 * s, theme.gold, FontRole::Header), ChildOf(c)));
    let b = balance(st);
    commands.spawn((theme.text(format!("{} Galleons", b.amount_text()), 28.0 * s, theme.gold, FontRole::Header), ChildOf(c)));
    if b.placeholder {
        text(commands, c, theme, "Temporary balance: a placeholder until OpenHL's economy arrives. It is not real money and can't be spent yet.", 13.0 * s, theme.dim);
    }
    // Character.
    let c = colbox(commands, cards, Node { width: px(card_w), row_gap: px(6.0 * s), padding: UiRect::all(px(14.0 * s)), ..default() });
    commands.entity(c).insert(BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.28)));
    commands.spawn((theme.text("CHARACTER", 14.0 * s, theme.gold, FontRole::Header), ChildOf(c)));
    match st.selected_character() {
        Some(name) => {
            commands.spawn((theme.text(name.clone(), 20.0 * s, theme.text, FontRole::Header), ChildOf(c)));
            let house = match &st.account {
                Some(a) => a.looks.get(&name).map(|l| l.house),
                None => crate::appearance::load_character(&name).ok().map(|l| l.house),
            };
            if let Some(h) = house {
                text(commands, c, theme, format!("House {h:?}"), 14.0 * s, theme.text);
            }
            let others: Vec<&String> = st.characters.iter().filter(|c| **c != name).collect();
            if !others.is_empty() {
                text(commands, c, theme, format!("Also: {}", others.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")), 13.0 * s, theme.dim);
            }
        }
        None => {
            text(commands, c, theme, "No character yet.", 14.0 * s, theme.dim);
        }
    }
    let r = rowbox(commands, c, 6.0 * s);
    button(commands, r, theme, "Characters", Act::Tab(Screen::Character), false, s);
    let r = rowbox(commands, panel, 8.0 * s);
    commands.entity(r).insert(Node { flex_direction: FlexDirection::Row, column_gap: px(8.0 * s), margin: UiRect::top(px(10.0 * s)), ..default() });
    if st.account.is_some() {
        button(commands, r, theme, "Account settings", Act::SettingsTab(SettingsTab::Account), false, s);
        button(commands, r, theme, "Log out", Act::Logout, false, s);
    } else {
        button(commands, r, theme, "Sign in with an account", Act::SignInAccount, false, s);
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

fn setting_row(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, value: String, w: f32, s: f32) -> Entity {
    let r = commands
        .spawn((
            Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(10.0 * s), padding: UiRect::axes(px(8.0 * s), px(4.0 * s)), border: UiRect::bottom(px(1.0)), width: px(w), ..default() },
            BorderColor::all(Color::srgba(1.0, 1.0, 1.0, 0.06)),
            ChildOf(parent),
        ))
        .id();
    let l = commands.spawn((Node { width: px((w * 0.38).max(160.0 * s)), flex_shrink: 0.0, ..default() }, ChildOf(r))).id();
    text(commands, l, theme, label, 15.0 * s, theme.text);
    let v = commands.spawn((Node { width: px(if st_v3() { 220.0 } else { 150.0 } * s), flex_shrink: 0.0, ..default() }, ChildOf(r))).id();
    text(commands, v, theme, value, 15.0 * s, theme.gold);
    r
}

/// v3 is on (`OPENHL_LAUNCHER_V2` unset).
fn st_v3() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(super::v3)
}

fn small(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, act: Act, s: f32) {
    let _ = theme;
    super::menu_button::spawn(commands, parent, label, false, true, s, Box::new(move |e| {
        e.insert(act.clone());
    }));
}

fn on_off(b: bool) -> String {
    if b { "On".into() } else { "Off".into() }
}

pub(super) fn settings(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, w: f32, s: f32) {
    if st.v3 {
        super::menu::header(commands, panel, theme, "Settings", s);
    } else {
        heading(commands, panel, theme, "Settings", s);
    }
    let tabs = rowbox(commands, panel, 4.0 * s);
    for (label, t) in [("Graphics", SettingsTab::Graphics), ("Audio", SettingsTab::Audio), ("Voice", SettingsTab::Voice), ("Keys", SettingsTab::Keys), ("Account", SettingsTab::Account)] {
        tab(commands, tabs, theme, label, Act::SettingsTab(t), st.settings_tab == t, 14.0 * s, s);
    }
    let rw = w.min(900.0 * s);
    let body = commands.spawn((ScrollList, Interaction::default(), Node { flex_direction: FlexDirection::Column, row_gap: px(2.0 * s), margin: UiRect::top(px(8.0 * s)), max_height: px(440.0 * s), overflow: Overflow::scroll_y(), ..default() }, ScrollPosition::default(), ChildOf(panel))).id();
    if st.v3 {
        settings_v3(commands, body, st, theme, rw, s);
        if !st.status.is_empty() {
            text(commands, panel, theme, st.status.clone(), 13.0 * s, theme.dim);
        }
        return;
    }
    let set = &st.settings;
    match st.settings_tab {
        SettingsTab::Graphics => {
            if let Some(hw) = &st.hw_view {
                if !st.v3 {
                    setting_row(commands, body, theme, "Detected hardware", hw.detected.clone(), rw, s);
                }
                let rec = format!("{}{}", hw.recommended, if hw.applied { " (applied)" } else { "" });
                let r = setting_row(commands, body, theme, "Recommended", rec, rw, s);
                if hw.forced.is_none() {
                    small(commands, r, theme, "Use recommended", Act::Shell(ShellOp::UseRecommended), s);
                }
            }
            let quality = match st.hw_view.as_ref().and_then(|h| h.forced.clone()) {
                Some(f) => format!("{f} (set by OPENHL_HW_TIER)"),
                None => set.quality.label().into(),
            };
            let r = setting_row(commands, body, theme, "Quality", quality, rw, s);
            if st.hw_view.as_ref().is_none_or(|h| h.forced.is_none()) {
                small(commands, r, theme, "Change", Act::QualityCycle, s);
            }
            let r = setting_row(commands, body, theme, "Window", set.window_mode.label().into(), rw, s);
            small(commands, r, theme, "Change", Act::WindowModeCycle, s);
            let r = setting_row(commands, body, theme, "Resolution", format!("{} x {}", set.window_w, set.window_h), rw, s);
            small(commands, r, theme, "Change", Act::ResolutionCycle, s);
            let r = setting_row(commands, body, theme, "VSync", on_off(set.vsync), rw, s);
            small(commands, r, theme, "Toggle", Act::ToggleVsync, s);
            let r = setting_row(commands, body, theme, "Frame rate cap", if set.fps_cap == 0 { "Uncapped".into() } else { format!("{} fps", set.fps_cap) }, rw, s);
            small(commands, r, theme, "Change", Act::FpsCycle, s);
            let r = setting_row(commands, body, theme, "Texture memory", format!("{:.0} MiB", set.texture_pool_mib), rw, s);
            small(commands, r, theme, "-250", Act::TexturePoolStep(-250.0), s);
            small(commands, r, theme, "+250", Act::TexturePoolStep(250.0), s);
            let r = setting_row(commands, body, theme, "Custom content", set.custom_content.label().into(), rw, s);
            small(commands, r, theme, "Change", Act::CustomContentCycle, s);
            small(commands, r, theme, "Clear downloaded content", Act::ClearCustomContent, s);
        }
        SettingsTab::Audio => {
            for (label, v, act_dn, act_up) in [
                ("Music", set.music_volume_db, Act::MusicVolumeStep(-2.0), Act::MusicVolumeStep(2.0)),
                ("Sound effects", set.sfx_volume_db, Act::SfxStep(-2.0), Act::SfxStep(2.0)),
                ("Dialogue", set.dialogue_volume_db, Act::DialogueStep(-2.0), Act::DialogueStep(2.0)),
            ] {
                let r = setting_row(commands, body, theme, label, format!("{v:+.0} dB"), rw, s);
                small(commands, r, theme, "-", act_dn, s);
                small(commands, r, theme, "+", act_up, s);
            }
            let r = setting_row(commands, body, theme, "Mute all", on_off(set.mute_all), rw, s);
            small(commands, r, theme, "Toggle", Act::ToggleMute, s);
            let r = setting_row(commands, body, theme, "Subtitles", on_off(set.subtitles), rw, s);
            small(commands, r, theme, "Toggle", Act::ToggleSubtitles, s);
        }
        SettingsTab::Voice => {
            if !st.v3 {
                text(commands, body, theme, "Voice chat uses your microphone. Push-to-talk sends nothing until you hold the key. Your voice is relayed through the server to players near you; it is not recorded or turned into text.", 13.0 * s, theme.dim);
            }
            match &st.voice_view {
                Some(p) => {
                    use crate::voicechat::capture::TxMode;
                    let mode = match p.mode {
                        TxMode::Off => "Off",
                        TxMode::PushToTalk => "Push to talk",
                        _ => "Voice activation",
                    };
                    let r = setting_row(commands, body, theme, "Voice chat", mode.into(), rw, s);
                    small(commands, r, theme, "Change", Act::Shell(ShellOp::VoiceMode), s);
                    let key = if st.capture == Some(Capture::Ptt) { "Press a key...".to_owned() } else { crate::voicechat::key_label(&p.ptt_key) };
                    let r = setting_row(commands, body, theme, "Push-to-talk key", key, rw, s);
                    small(commands, r, theme, "Set key", Act::CapturePtt, s);
                    let r = setting_row(commands, body, theme, "Voice volume", format!("{:+.0} dB", p.volume_db), rw, s);
                    small(commands, r, theme, "-", Act::Shell(ShellOp::VoiceVolume(-2.0)), s);
                    small(commands, r, theme, "+", Act::Shell(ShellOp::VoiceVolume(2.0)), s);
                    let r = setting_row(commands, body, theme, "Microphone", p.device.clone().unwrap_or_else(|| "System default".into()), rw, s);
                    small(commands, r, theme, "Next", Act::Shell(ShellOp::VoiceDevice), s);
                }
                None => {
                    text(commands, body, theme, "Voice chat is turned off for this session (--no-voicechat).", 14.0 * s, theme.dim);
                }
            }
        }
        SettingsTab::Keys => {
            if !st.v3 {
                text(commands, body, theme, "Click a key to change it, then press the new key (Esc cancels). A key already in use swaps.", 13.0 * s, theme.dim);
            }
            for a in crate::bindings::Act::ALL {
                let (_, label) = a.label();
                let k = if st.capture == Some(Capture::Bind(a)) { "Press a key...".to_owned() } else { crate::bindings::key_label(st.binds_view.key(a)) };
                let r = setting_row(commands, body, theme, label, k, rw, s);
                small(commands, r, theme, "Change", Act::CaptureBind(a), s);
            }
            setting_row(commands, body, theme, "Chat", "Enter".into(), rw, s);
            let ptt = st.voice_view.as_ref().map_or("V".to_owned(), |p| crate::voicechat::key_label(&p.ptt_key));
            let r = setting_row(commands, body, theme, "Voice chat: push to talk", ptt, rw, s);
            small(commands, r, theme, "Voice page", Act::SettingsTab(SettingsTab::Voice), s);
            let r = rowbox(commands, body, 6.0 * s);
            small(commands, r, theme, "Reset all keys", Act::Shell(ShellOp::ResetKeys), s);
        }
        SettingsTab::Account => match &st.account {
            Some(a) => {
                setting_row(commands, body, theme, "Account", a.session.account(), rw, s);
                setting_row(commands, body, theme, "Server", a.session.server.clone(), rw, s);
                // (A server's own account has a password; an OpenHL sign-in has none.)
                let own = !a.session.openhl();
                if own {
                    commands.spawn((theme.text("CHANGE PASSWORD", 14.0 * s, theme.gold, FontRole::Header), ChildOf(body)));
                    let old = "*".repeat(st.old_password.chars().count());
                    input(commands, body, theme, &old, "current password", Act::FocusOldPassword, st.focus == Focus::OldPassword, rw.min(460.0 * s), s);
                    let new = "*".repeat(st.new_password.chars().count());
                    input(commands, body, theme, &new, "new password (8+ characters)", Act::FocusNewPassword, st.focus == Focus::NewPassword, rw.min(460.0 * s), s);
                }
                let r = rowbox(commands, body, 6.0 * s);
                if own {
                    button(commands, r, theme, if st.job.is_some() { "Please wait..." } else { "Change password" }, Act::ChangePassword, false, s);
                }
                button(commands, r, theme, if st.v3 { "Sign out" } else { "Log out" }, Act::Logout, false, s);
            }
            None if st.v3 => {
                button(commands, body, theme, "Sign in", Act::SignInAccount, false, s);
            }
            None => {
                text(commands, body, theme, "You're playing without an account. Accounts keep your characters, inventory and progress on a server, so you can play from any PC.", 14.0 * s, theme.text);
                button(commands, body, theme, "Sign in with an account", Act::SignInAccount, false, s);
            }
        },
    }
    if st.settings_tab == SettingsTab::Account {
        let r = setting_row(commands, body, theme, "Error reports", st.error_reports.label().into(), rw, s);
        small(commands, r, theme, "Change", Act::ErrorReportsCycle, s);
    }
    if !st.status.is_empty() {
        text(commands, panel, theme, st.status.clone(), 13.0 * s, theme.dim);
    }
}

/// v3 Settings: one row per setting, its value is the control (click to cycle, toggle or set a
/// key); volumes keep their − / + steps.
fn vrow(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, value: String, act: Option<Act>, w: f32, s: f32) -> Entity {
    let mut r = commands.spawn((
        Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(10.0 * s), padding: UiRect::axes(px(10.0 * s), px(9.0 * s)), border: UiRect::bottom(px(1.0)), width: px(w), ..default() },
        BorderColor::all(Color::srgba(1.0, 1.0, 1.0, 0.06)),
        BackgroundColor(Color::NONE),
        ChildOf(parent),
    ));
    if let Some(a) = act {
        r.insert((Button, a, crate::sfx::ui::UiSound, ShellRow { selected: false }));
    }
    let r = r.id();
    let l = commands.spawn((Node { flex_grow: 1.0, ..default() }, ChildOf(r))).id();
    text(commands, l, theme, label, 16.0 * s, theme.text);
    let v = commands.spawn((Node { min_width: px(220.0 * s), justify_content: JustifyContent::FlexEnd, ..default() }, ChildOf(r))).id();
    text(commands, v, theme, value, 16.0 * s, theme.gold);
    r
}

/// A path at most `max` characters: the end kept (`…\steamapps\common\Hogwarts Legacy`).
pub(super) fn short_path(p: &std::path::Path, max: usize) -> String {
    let s = p.display().to_string();
    let n = s.chars().count();
    if n <= max { s } else { format!("…{}", s.chars().skip(n - max + 1).collect::<String>()) }
}

fn settings_v3(commands: &mut Commands, body: Entity, st: &LauncherState, theme: &UiTheme, rw: f32, s: f32) {
    let set = &st.settings;
    let pressing = |c: Capture| st.capture == Some(c);
    match st.settings_tab {
        SettingsTab::Graphics => {
            let forced = st.hw_view.as_ref().and_then(|h| h.forced.clone());
            let quality = match (&forced, set.quality_auto) {
                (Some(f), _) => format!("{f} (OPENHL_HW_TIER)"),
                (None, true) => "Auto".into(),
                (None, false) => set.quality.label().into(),
            };
            vrow(commands, body, theme, "Quality", quality, forced.is_none().then_some(Act::QualityCycle), rw, s);
            vrow(commands, body, theme, "Window", set.window_mode.label().into(), Some(Act::WindowModeCycle), rw, s);
            vrow(commands, body, theme, "Resolution", format!("{} x {}", set.window_w, set.window_h), Some(Act::ResolutionCycle), rw, s);
            vrow(commands, body, theme, "VSync", on_off(set.vsync), Some(Act::ToggleVsync), rw, s);
            vrow(commands, body, theme, "Frame rate cap", if set.fps_cap == 0 { "Uncapped".into() } else { format!("{} fps", set.fps_cap) }, Some(Act::FpsCycle), rw, s);
            // RC83: where Hogwarts Legacy is (click to pick another folder; applies on restart).
            let folder = st.game_root.as_ref().map_or("Not found".to_owned(), |p| short_path(p, 34));
            vrow(commands, body, theme, "Game folder", folder, Some(Act::BrowseGameFolder), rw, s);
            // Server content packs (docs/design/content-packs.md §4.1).
            let r = vrow(commands, body, theme, "Custom content", set.custom_content.label().into(), Some(Act::CustomContentCycle), rw, s);
            // The launcher's own button at Back's text size (HL's menu button read tiny on this row).
            super::menu::btn(commands, r, theme, "Clear downloaded content", Act::ClearCustomContent, super::menu::Btn::Normal, 300.0 * s, 38.0 * s, s);
            if st.restart_needed {
                let r = rowbox(commands, body, 6.0 * s);
                commands.entity(r).insert(Node { margin: UiRect::top(px(6.0 * s)), ..default() });
                button(commands, r, theme, "Restart", Act::Relaunch, true, s);
            }
            if std::env::var("OPENHL_SETTINGS_ADVANCED").is_ok_and(|v| v == "1") {
                let r = vrow(commands, body, theme, "Texture memory", format!("{:.0} MiB", set.texture_pool_mib), None, rw, s);
                small(commands, r, theme, "-", Act::TexturePoolStep(-250.0), s);
                small(commands, r, theme, "+", Act::TexturePoolStep(250.0), s);
            }
        }
        SettingsTab::Audio => {
            for (label, v, dn, up) in [
                ("Music", set.music_volume_db, Act::MusicVolumeStep(-2.0), Act::MusicVolumeStep(2.0)),
                ("Sound effects", set.sfx_volume_db, Act::SfxStep(-2.0), Act::SfxStep(2.0)),
                ("Dialogue", set.dialogue_volume_db, Act::DialogueStep(-2.0), Act::DialogueStep(2.0)),
            ] {
                let r = vrow(commands, body, theme, label, format!("{v:+.0} dB"), None, rw, s);
                small(commands, r, theme, "-", dn, s);
                small(commands, r, theme, "+", up, s);
            }
            vrow(commands, body, theme, "Mute all", on_off(set.mute_all), Some(Act::ToggleMute), rw, s);
            vrow(commands, body, theme, "Subtitles", on_off(set.subtitles), Some(Act::ToggleSubtitles), rw, s);
        }
        SettingsTab::Voice => match &st.voice_view {
            Some(p) => {
                use crate::voicechat::capture::TxMode;
                let mode = match p.mode {
                    TxMode::Off => "Off",
                    TxMode::PushToTalk => "Push to talk",
                    _ => "Voice activation",
                };
                vrow(commands, body, theme, "Voice chat", mode.into(), Some(Act::Shell(ShellOp::VoiceMode)), rw, s);
                let key = if pressing(Capture::Ptt) { "Press a key…".to_owned() } else { crate::voicechat::key_label(&p.ptt_key) };
                vrow(commands, body, theme, "Push-to-talk key", key, Some(Act::CapturePtt), rw, s);
                let r = vrow(commands, body, theme, "Voice volume", format!("{:+.0} dB", p.volume_db), None, rw, s);
                small(commands, r, theme, "-", Act::Shell(ShellOp::VoiceVolume(-2.0)), s);
                small(commands, r, theme, "+", Act::Shell(ShellOp::VoiceVolume(2.0)), s);
                vrow(commands, body, theme, "Microphone", p.device.clone().unwrap_or_else(|| "System default".into()), Some(Act::Shell(ShellOp::VoiceDevice)), rw, s);
            }
            None => {
                vrow(commands, body, theme, "Voice chat", "Off".into(), None, rw, s);
            }
        },
        SettingsTab::Keys => {
            for a in crate::bindings::Act::ALL {
                let (_, label) = a.label();
                let k = if pressing(Capture::Bind(a)) { "Press a key…".to_owned() } else { crate::bindings::key_label(st.binds_view.key(a)) };
                vrow(commands, body, theme, label, k, Some(Act::CaptureBind(a)), rw, s);
            }
            vrow(commands, body, theme, "Chat", "Enter".into(), None, rw, s);
            let r = rowbox(commands, body, 6.0 * s);
            commands.entity(r).insert(Node { margin: UiRect::top(px(8.0 * s)), ..default() });
            small(commands, r, theme, "Reset all keys", Act::Shell(ShellOp::ResetKeys), s);
        }
        // One account area: a server's own account while signed in to one, else the OpenHL account.
        SettingsTab::Account => match (st.account.as_ref().filter(|a| !a.session.openhl()), crate::net::openhl::current()) {
            (Some(a), _) => {
                vrow(commands, body, theme, "Account", a.session.account(), None, rw, s);
                commands.spawn((theme.text("CHANGE PASSWORD", 14.0 * s, theme.gold, FontRole::Header), Node { margin: UiRect::top(px(12.0 * s)), ..default() }, ChildOf(body)));
                let old = "*".repeat(st.old_password.chars().count());
                super::menu::field(commands, body, theme, &old, "Current password", Act::FocusOldPassword, st.focus == Focus::OldPassword, rw.min(400.0 * s), s);
                let new = "*".repeat(st.new_password.chars().count());
                super::menu::field(commands, body, theme, &new, "New password", Act::FocusNewPassword, st.focus == Focus::NewPassword, rw.min(400.0 * s), s);
                let r = rowbox(commands, body, 8.0 * s);
                commands.entity(r).insert(Node { margin: UiRect::top(px(6.0 * s)), column_gap: px(8.0 * s), ..default() });
                button(commands, r, theme, if st.job.is_some() { "Please wait…" } else { "Change password" }, Act::ChangePassword, false, s);
                button(commands, r, theme, "Sign out", Act::Logout, false, s);
            }
            (None, Some(c)) => openhl_account(commands, body, theme, &c.username(), rw, s),
            (None, None) => {
                button(commands, body, theme, "Sign in", Act::SignInAccount, false, s);
            }
        },
    }
    if st.settings_tab == SettingsTab::Account {
        vrow(commands, body, theme, "Error reports", st.error_reports.label().into(), Some(Act::ErrorReportsCycle), rw, s);
    }
}

/// Settings > Account for the OpenHL account: its name, its page on openhl.app (its wallets live there),
/// Sign out.
fn openhl_account(commands: &mut Commands, body: Entity, theme: &UiTheme, name: &str, rw: f32, s: f32) {
    vrow(commands, body, theme, "Account", name.to_owned(), None, rw, s);
    let r = rowbox(commands, body, 8.0 * s);
    commands.entity(r).insert(Node { margin: UiRect::top(px(6.0 * s)), column_gap: px(8.0 * s), flex_wrap: FlexWrap::Wrap, ..default() });
    button(commands, r, theme, "Account page", Act::OpenHlPage, false, s);
    button(commands, r, theme, "Sign out", Act::OpenHlSignOut, false, s);
}

// ---------------------------------------------------------------------------
// Systems
// ---------------------------------------------------------------------------

/// A screen change's reveal: an overlay in the panel's colour fading out over its content, and
/// the content sliding up a few pixels (transform only).
#[derive(Component)]
pub(super) struct Reveal {
    start: std::time::Instant,
    panel: Entity,
}

pub(super) const REVEAL_S: f32 = 0.32;

pub(super) fn spawn_reveal(commands: &mut Commands, panel: Entity, theme: &UiTheme) {
    commands.spawn((
        Reveal { start: std::time::Instant::now(), panel },
        Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), ..default() },
        BackgroundColor(theme.panel_a.with_alpha(1.0)),
        GlobalZIndex(45),
        Pickable::IGNORE,
        ChildOf(panel),
    ));
}

pub(super) fn reveal(mut commands: Commands, mut q: Query<(Entity, &Reveal, &mut BackgroundColor)>, mut panels: Query<&mut UiTransform, With<super::ui::PanelSlot>>) {
    // A redraw mid-reveal despawns the overlay with the panel's content: settle the slide.
    if q.is_empty() {
        for mut tf in &mut panels {
            if tf.translation != Val2::ZERO {
                tf.translation = Val2::ZERO;
            }
        }
        return;
    }
    for (e, r, mut bg) in &mut q {
        let t = (r.start.elapsed().as_secs_f32() / REVEAL_S).clamp(0.0, 1.0);
        let k = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t); // ease-out
        bg.0 = bg.0.with_alpha(1.0 - k);
        if let Ok(mut tf) = panels.get_mut(r.panel) {
            tf.translation = Val2::px(0.0, 14.0 * (1.0 - k));
        }
        if t >= 1.0 {
            commands.entity(e).despawn();
        }
    }
}

/// Row hover / selection colours.
pub(super) fn row_visuals(theme: Res<UiTheme>, mut rows: Query<(&Interaction, &ShellRow, &mut BackgroundColor), Or<(Changed<Interaction>, Added<ShellRow>)>>) {
    for (i, r, mut bg) in &mut rows {
        let a = match (r.selected, i) {
            (true, _) => 0.16,
            (false, Interaction::Hovered | Interaction::Pressed) => 0.08,
            _ => 0.0,
        };
        bg.0 = if a > 0.0 { theme.gold.with_alpha(a) } else { Color::NONE };
    }
}

/// Per frame: banners to decode, presence answers, the crest arriving, key captures, and the
/// voice / key changes the screens asked for.
pub(super) fn tick(
    mut st: ResMut<LauncherState>,
    mut images: ResMut<Assets<Image>>,
    keys: Res<ButtonInput<KeyCode>>,
    mut prefs: Option<ResMut<crate::voicechat::VoicePrefs>>,
    mut binds: Option<ResMut<crate::bindings::Bindings>>,
    mut hlui: Option<ResMut<crate::hlui::HlUi>>,
    mut crest_seen: Local<Option<String>>,
    hw: Option<Res<crate::hw::HardwareScaling>>,
) {
    // Banners.
    if st.servers.poll_banner() {
        st.dirty = true;
    }
    let fetched: Vec<(String, Vec<u8>)> = st.servers.banners.iter().filter_map(|(k, b)| if let Banner::Fetched(v) = b { Some((k.clone(), v.clone())) } else { None }).collect();
    for (k, bytes) in fetched {
        // Server bytes: PNG only, decoded with limits (never `Image::from_buffer`).
        let b = match crate::safe_png::image(&bytes, &crate::safe_png::BANNER) {
            Ok(img) => {
                let size = img.size();
                Banner::Ready(images.add(img), size)
            }
            Err(e) => {
                warn!("servers: {k}: banner image refused: {e}");
                Banner::None
            }
        };
        st.servers.banners.insert(k, b);
        st.dirty = true;
    }
    if st.screen == Screen::Servers {
        st.servers.want_banner();
        // Flags: each country's file decoded once.
        let want: Vec<String> = st.servers.entries.iter().filter_map(|e| st.servers.country_of(&e.addr)).filter(|cc| !st.servers.flags.contains_key(cc)).collect();
        for cc in want {
            // The country code comes from the directory: the shipped flag file is decoded with
            // the same limits as anything else the list leads to.
            let img = super::flags::bytes(&cc).and_then(|b| crate::safe_png::image(&b, &crate::safe_png::PngLimits { max_bytes: 64 * 1024, max_side: 512, max_pixels: 512 * 512 }).ok());
            let v = img.map(|img| {
                let size = img.size();
                (images.add(img), size)
            });
            st.servers.flags.insert(cc, v);
            st.dirty = true;
        }
    }
    // Friends' presence.
    if st.screen == Screen::Friends {
        let list = st.friends.store.list();
        st.friends.presence.refresh(&list, false);
    }
    if st.friends.presence.poll() && st.screen == Screen::Friends {
        st.dirty = true;
    }
    // The avatar crest: ask for it; redraw once it is in.
    let crest = avatar_crest(&st);
    if let (Some(c), Some(ui)) = (&crest, hlui.as_deref_mut()) {
        ui.request_images([c.as_str()]);
        let have = ui.image(c).is_some();
        if have && crest_seen.as_ref() != Some(c) {
            *crest_seen = Some(c.clone());
            st.dirty = true;
        }
    }
    // Snapshots the screens draw.
    if let Some(p) = prefs.as_deref()
        && st.voice_view.as_ref() != Some(p)
    {
        st.voice_view = Some(p.clone());
        st.dirty |= st.screen == Screen::Settings;
    }
    if let Some(b) = binds.as_deref()
        && st.binds_view != *b
    {
        st.binds_view = b.clone();
        st.dirty |= st.screen == Screen::Settings;
    }
    if let Some(h) = hw.as_deref()
        && hw.as_ref().is_some_and(|r| r.is_changed())
    {
        let v = HwView { detected: h.profile.summary(), recommended: crate::hw::tier_label(h.recommended).to_owned(), applied: h.applied_this_launch, forced: h.forced.map(|q| crate::hw::tier_label(q).to_owned()) };
        if st.hw_view.as_ref() != Some(&v) {
            st.hw_view = Some(v);
            st.dirty |= st.screen == Screen::Settings;
        }
    }
    // A key capture.
    if let Some(c) = st.capture {
        if keys.just_pressed(KeyCode::Escape) {
            st.capture = None;
            st.dirty = true;
        } else if let Some(k) = keys.get_just_pressed().copied().find(|k| *k != KeyCode::Escape) {
            match c {
                Capture::Bind(a) if crate::bindings::bindable(k) => {
                    if let Some(b) = binds.as_deref_mut() {
                        b.set(a, k);
                        st.settings.bindings = b.to_saved();
                        let _ = st.settings.save();
                    }
                    st.capture = None;
                }
                Capture::Ptt => match crate::voicechat::key_name(k) {
                    Some(n) => {
                        if let Some(p) = prefs.as_deref_mut() {
                            p.ptt_key = n.to_owned();
                            p.save();
                        }
                        st.capture = None;
                    }
                    None => st.status = "That key can't be the push-to-talk key; try V, T, B, Caps Lock or a mouse-free key.".into(),
                },
                _ => {}
            }
            st.dirty = true;
        }
    }
    // Voice / key operations.
    let ops = std::mem::take(&mut st.ops);
    for op in ops {
        match op {
            ShellOp::VoiceMode => {
                if let Some(p) = prefs.as_deref_mut() {
                    use crate::voicechat::capture::TxMode;
                    p.mode = match p.mode {
                        TxMode::PushToTalk => TxMode::VoiceActivation,
                        TxMode::VoiceActivation | TxMode::Open => TxMode::Off,
                        TxMode::Off => TxMode::PushToTalk,
                    };
                    p.save();
                }
            }
            ShellOp::VoiceVolume(d) => {
                if let Some(p) = prefs.as_deref_mut() {
                    p.volume_db = (p.volume_db + d).clamp(-30.0, 12.0);
                    p.save();
                }
            }
            ShellOp::VoiceDevice => {
                if let Some(p) = prefs.as_deref_mut() {
                    let devs = crate::voicechat::capture::list_input_devices();
                    let i = p.device.as_ref().and_then(|d| devs.iter().position(|x| x == d));
                    p.device = match i {
                        None => devs.first().cloned(),
                        Some(i) if i + 1 < devs.len() => Some(devs[i + 1].clone()),
                        Some(_) => None,
                    };
                    p.save();
                }
            }
            ShellOp::UseRecommended => {
                if let Some(h) = hw.as_deref() {
                    let mut s = st.settings.clone();
                    h.recommended_settings(&mut s);
                    st.settings = s;
                    st.settings_dirty = true;
                    let _ = st.settings.save();
                }
            }
            ShellOp::ResetKeys => {
                if let Some(b) = binds.as_deref_mut() {
                    *b = crate::bindings::Bindings::default();
                }
                st.settings.bindings.clear();
                let _ = st.settings.save();
            }
        }
        st.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    /// The bar: none while everything fits, else as tall as the share shown and at the scrolled share.
    #[test]
    fn scroll_bar_rect() {
        assert_eq!(super::bar_rect(250.0, 250.0, 0.0), None);
        assert_eq!(super::bar_rect(250.0, 500.0, 0.0), Some((125.0, 0.0)));
        assert_eq!(super::bar_rect(250.0, 500.0, 250.0), Some((125.0, 125.0)));
        assert_eq!(super::bar_rect(250.0, 500.0, 900.0), Some((125.0, 125.0)), "past the end");
        assert_eq!(super::bar_rect(250.0, 25000.0, 0.0).unwrap().0, 28.0, "never too small to grab");
    }

    use super::*;

    #[test]
    fn contain_keeps_aspect() {
        let (w, h) = contain(Vec2::new(1409.0, 378.0), 470.0, 470.0);
        assert!((w / h - 1409.0 / 378.0).abs() < 1e-3 && w <= 470.0 + 1e-3);
        let (w, h) = contain(Vec2::new(100.0, 400.0), 300.0, 100.0);
        assert!((w - 25.0).abs() < 1e-3 && (h - 100.0).abs() < 1e-3);
    }

    /// wincheck188: realm and own-server rows drew a grey placeholder square. A row shows its flag, OpenHL's
    /// mark for a realm, or nothing.
    #[test]
    fn rows_never_show_a_blank_plate() {
        assert_eq!(row_icon(Some("GB"), false, true), RowIcon::Flag("GB".into()));
        assert_eq!(row_icon(Some("GB"), false, false), RowIcon::None, "flag not loaded: nothing");
        assert_eq!(row_icon(None, true, false), RowIcon::Mark);
        assert_eq!(row_icon(Some("DE"), true, true), RowIcon::Flag("DE".into()), "a realm with a country shows its flag");
        assert_eq!(row_icon(None, false, false), RowIcon::None, "this PC, an unknown server: nothing");
    }

    #[test]
    fn panel_widths_follow_the_window() {
        for (win, s) in [(Vec2::new(1280.0, 720.0), 1.0), (Vec2::new(1920.0, 1080.0), 1.5), (Vec2::new(2560.0, 1440.0), 2.0)] {
            for v3 in [false, true] {
                let w = panel_width(Screen::Servers, v3, win, s);
                assert!(w <= win.x - 40.0 && w >= 320.0, "{win:?}: {w}");
                assert!(panel_width(Screen::Character, v3, win, s) <= 680.0 * s);
                assert!(panel_width(Screen::Main, v3, win, s) <= win.x - 40.0);
            }
            assert!(!in_shell(Screen::Servers, true) && in_shell(Screen::Servers, false));
            assert!(big_header(Screen::Main, true) && !big_header(Screen::Servers, true));
        }
    }

    /// initialise-in-World: the shell's systems' queries don't conflict.
    #[test]
    fn shell_systems_initialise() {
        let mut world = World::new();
        let mut sch = Schedule::default();
        sch.add_systems((tick, row_visuals));
        sch.initialize(&mut world).unwrap();
    }
}
