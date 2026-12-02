//! Economy Stage D (docs/design/economy.md §6.2): the **Owl Post** page on HL's own screen
//! (`UI_BP_FG_OwlMailScreen`), opened from the Field Guide's Owl Post button
//! (`UI_BP_FieldGuideButton_Owlpost`, `super::fieldguide`) or `/owl`.
//!
//! - HL's sender column (`senderGrid`, `UI_BP_FG_OwlMailSenderButton`s with HL's envelope art) lists
//!   the inbox; HL's `RichPaper` letter shows the selected letter, its parcel in HL's item buttons
//!   (`UI_BP_FG_OwlMailItemButton`, the item's HL icon); HL's "No Owl Post" panel when empty.
//! - `F` collects the selected letter's parcel (paying its Cash on Delivery) or files a plain letter;
//!   `R` sends a COD letter back unopened; `Esc` closes. Parcels are collected at the Owlery or the
//!   Hogsmeade Post Office (the server decides).
//! - An arriving owl shows HL's `UI_BP_OwlMailNotification` with the sender's name.
//! - Letters are written with `/owl send <name> [item:qty ...] [g:N] [cod:N] <text>` at the Owlery or
//!   the Post Office (HL has no letter-writing screen).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::trade::{Command, MailEntry, MailList, MailRequest, Pick};

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, desired_size, set_image, set_shown, set_text, spawn_widget};
use crate::camera::InputBlocked;
use crate::ui_theme::UiTheme;

pub const SCREEN: &str = "UI_BP_FG_OwlMailScreen";
pub const SENDER: &str = "UI_BP_FG_OwlMailSenderButton";
pub const ITEM: &str = "UI_BP_FG_OwlMailItemButton";
pub const NOTICE: &str = "UI_BP_OwlMailNotification";
const LEGEND_ITEM: &str = "UI_BP_LegendItem";
/// HL's closed envelope (the sender tile of a player's letter).
const ENVELOPE: &str = "/Game/UI/Menus/FieldGuide/OwlMail/UI_T_OwlMail_SenderClosed";
const NOTICE_S: f32 = 5.0;

/// The inbox as the server last sent it, and the page's state.
#[derive(Resource, Default)]
pub struct MailView {
    pub list: Option<MailList>,
    /// Real seconds `list` arrived.
    pub at: f32,
    pub open: bool,
    pub selected: Option<i64>,
    /// Senders of owls that arrived (the toast takes them).
    pub arrived: Vec<String>,
}

impl MailView {
    pub fn letters(&self) -> &[MailEntry] {
        self.list.as_ref().map(|l| l.letters.as_slice()).unwrap_or_default()
    }

    pub fn current(&self) -> Option<&MailEntry> {
        let l = self.letters();
        self.selected.and_then(|id| l.iter().find(|m| m.id == id)).or_else(|| l.first())
    }
}

#[derive(Resource, Default)]
pub struct HlOwlPostUi {
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    reason_at: f32,
    notice: Option<(Entity, f32)>,
}

#[derive(Component, Clone, Copy)]
struct Pickletter(i64);

pub fn register(app: &mut App) {
    app.init_resource::<HlOwlPostUi>().init_resource::<MailView>().add_systems(Update, (keys, build, refresh, clicks, toast).chain().in_set(crate::net::NetSet));
}

fn keys(keys: Res<ButtonInput<KeyCode>>, mut view: ResMut<MailView>, mut blocked: ResMut<InputBlocked>, mut was_open: Local<bool>, mut ui: ResMut<HlUi>, shop: Option<ResMut<super::vendor::HlUiBot>>) {
    if view.open != *was_open {
        *was_open = view.open;
        blocked.0 = view.open;
    }
    if !view.open {
        return;
    }
    for n in [SCREEN, SENDER, ITEM, LEGEND_ITEM] {
        ui.request(n);
    }
    if keys.just_pressed(KeyCode::Escape) {
        view.open = false;
        return;
    }
    // rc166-walk: X opens the Gringotts Exchange from here (what `/ex` does; the server still asks for the Owlery or a
    // counter), so a Year 1-2 student reaches their only school-day market without typing a chat command.
    if keys.just_pressed(KeyCode::KeyX) && exchange_key() {
        open_exchange(&mut view);
        return;
    }
    // rc168-gather: S sells gathered goods by owl to the shop that stocks them (the shop screen on its Sell tab; the server
    // picks the shop and checks the Owlery, `owlpost.shop_sales`).
    if keys.just_pressed(KeyCode::KeyS)
        && shop_key()
        && let Some(mut shop) = shop
    {
        sell_by_owl(&mut view, &mut shop);
        return;
    }
    let Some(cur) = view.current().map(|m| m.id) else { return };
    if keys.just_pressed(KeyCode::KeyF) {
        super::trade::push(Command::Collect(Pick::Id(cur)));
    }
    if keys.just_pressed(KeyCode::KeyR) {
        super::trade::push(Command::Return(Pick::Id(cur)));
    }
    // Guidance pass: W replies on the trade window's offer grid (`super::trade::LetterDraft`).
    if keys.just_pressed(KeyCode::KeyW)
        && super::project::interact_enabled()
        && let Some(from) = view.current().map(|m| m.from.clone()).filter(|f| !f.is_empty() && f != "Gringotts")
    {
        view.open = false;
        // UI-fix pass: the letter window takes over the input block; without this the next frame saw
        // the page close and unblocked movement under the letter being written.
        if super::trade::reply_keeps_block() {
            *was_open = false;
        }
        super::trade::write_letter(Some(from), String::new());
        return;
    }
    let n = view.letters().len();
    let step = if keys.just_pressed(KeyCode::ArrowDown) {
        1
    } else if keys.just_pressed(KeyCode::ArrowUp) {
        -1
    } else {
        0
    };
    if step != 0 && n > 0 {
        let i = view.letters().iter().position(|m| m.id == cur).unwrap_or(0) as i32;
        view.selected = Some(view.letters()[(i + step).rem_euclid(n as i32) as usize].id);
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, view: Res<MailView>, mut state: ResMut<HlOwlPostUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    if !view.open || (state.inst.is_some() && (scale - state.built_scale).abs() > 0.01) {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
        if !view.open {
            return;
        }
    }
    if state.inst.is_some() || !theme.settled() || [SCREEN, SENDER, ITEM, LEGEND_ITEM].iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["F", "R", "W", "X", "S", "Esc"]) {
        return;
    }
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(520), Name::new("HL owl post"))).id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, SCREEN, Some(root), None, scale, phys) else { return };
    if let Some(e) = inst.get("owlMailTitle") {
        set_text(&mut commands, e, ui.loc("SettingsControl_UMGOwlMailScreenToggle").unwrap_or("Owl Post").to_owned());
    }
    // HL's legend items along the bottom (the page has no legend bar of its own), centred like the map's: six keys
    // anchored right ran under the HUD's health bar at 1280x720 (rc169-accept).
    let bar = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: px(28.0 * scale), flex_direction: FlexDirection::Row, justify_content: JustifyContent::Center, ..default() }, ChildOf(root)))
        .id();
    let entries: [(&[&str], &str); 6] = [(&["F"], "Collect"), (&["R"], "Return"), (&["W"], "Reply"), (&["X"], "Exchange"), (&["S"], "Sell"), (&["Esc"], ui.loc("Menu_Back").unwrap_or("Back"))];
    for (keys, label) in entries.into_iter().filter(|(k, _)| (k[0] != "X" || exchange_key()) && (k[0] != "S" || shop_key())) {
        if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(bar), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, phys) {
            super::build::bind_legend(&mut commands, &ui, &l, keys, label, scale);
        }
    }
    commands.entity(holder).queue({
        let inst = inst.clone();
        move |mut ew: EntityWorldMut| {
            if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
                p.play(&inst, "introAnimation", false);
            }
        }
    });
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.key = 0;
}

/// Where a nested `UI_BP_ItemScrollBox` takes its content.
fn content_of(inst: &HlInstance, base: &str) -> Option<Entity> {
    [format!("{base}/UI_BP_SimpleScrollBox/ScrollContent"), format!("{base}/UI_BP_SimpleScrollBox/InternalScrollBox"), base.to_owned()].iter().find_map(|n| inst.get(n))
}

/// The letter's text as HL's paper shows it.
fn letter_text(m: &MailEntry) -> String {
    let mut t = m.text.clone();
    let mut tail = vec![];
    if m.gold > 0 {
        tail.push(format!("{} Galleons", m.gold));
    }
    if m.cod > 0 {
        tail.push(format!("Cash on Delivery: {} Galleons", m.cod));
    }
    if !tail.is_empty() {
        if !t.is_empty() {
            t.push_str("\n\n");
        }
        t.push_str(&tail.join("\n"));
    }
    if t.is_empty() {
        t = match m.kind.as_str() {
            "returned" => "Returned unopened.".into(),
            _ => String::new(),
        };
    }
    format!("{}\n\n{t}", m.from)
}

#[allow(clippy::too_many_arguments)]
fn refresh(mut commands: Commands, mut view: ResMut<MailView>, mut state: ResMut<HlOwlPostUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>, mut players: Query<&mut HlAnimPlayer>, mut notes: MessageWriter<super::notify::HlNotify>) {
    // A refusal: HL's notification toast.
    if let Some(l) = &view.list
        && !l.reason.is_empty()
        && view.at > state.reason_at
    {
        state.reason_at = view.at;
        notes.write(super::notify::HlNotify { item: None, header: l.reason.clone(), count: 0 });
    }
    let Some((holder, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    ui.request_images([ENVELOPE]);
    let items: Vec<String> = view.letters().iter().flat_map(|m| m.items.iter().map(|i| i.id.clone())).collect();
    ui.request_icons(items.iter().map(String::as_str));
    if view.selected.is_none_or(|id| !view.letters().iter().any(|m| m.id == id)) {
        view.selected = view.letters().first().map(|m| m.id);
    }
    let icons = items.iter().filter(|i| ui.item_icon(i).is_some()).count();
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (view.list.as_ref().map(|l| (&l.letters, l.at_post)), view.selected, icons, ui.image(ENVELOPE).is_some(), (scale * 100.0) as i32).hash(&mut h);
        h.finish()
    };
    if key == state.key {
        return;
    }
    let first = state.key == 0;
    state.key = key;
    let empty = view.letters().is_empty();
    for (n, on) in [("noMailBorder", empty), ("mailMenu", !empty), ("mailSubMenu", !empty), ("titleBorder", true)] {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, on);
        }
    }
    if let Ok(mut p) = players.get_mut(holder) {
        if empty {
            p.play(&inst, "ShowNoMail", false);
        } else if first {
            p.play(&inst, "ShowMailMenu", false);
            p.play(&inst, "ShowRichPaper", false);
        }
    }
    if empty {
        if let Some(e) = inst.get("description") {
            set_text(&mut commands, e, ui.loc("Menu_NoOwlMail").unwrap_or("No Owl Post").to_owned());
        }
        return;
    }
    // Senders.
    if let Some(list) = content_of(&inst, "senderGrid") {
        commands.entity(list).despawn_children();
        let cell = desired_size(&ui, SENDER).max(Vec2::splat(96.0));
        let grid = commands
            .spawn((Node { display: Display::Grid, grid_template_columns: vec![RepeatedGridTrack::px(3, cell.x * scale)], grid_auto_rows: vec![GridTrack::px(cell.y * scale)], column_gap: px(10.0 * scale), row_gap: px(10.0 * scale), ..default() }, ChildOf(list)))
            .id();
        for m in view.letters() {
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, SENDER, Some(grid), Some(Node { width: px(cell.x * scale), height: px(cell.y * scale), ..default() }), scale, phys) else { continue };
            if let (Some(e), Some((img, _))) = (b.get("TheImage"), ui.image(ENVELOPE)) {
                set_image(&mut commands, e, img);
            }
            let sel = view.selected == Some(m.id);
            if let Some(e) = b.get("highlight") {
                set_shown(&mut commands, e, sel);
            }
            if let Some(e) = b.get("newIndicator") {
                set_shown(&mut commands, e, m.parcel());
            }
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(Pickletter(m.id));
            }
        }
    }
    let Some(cur) = view.current().cloned() else { return };
    if let Some(e) = inst.get("hoveredTitle") {
        set_text(&mut commands, e, cur.from.clone());
    }
    // The letter on HL's paper.
    if let Some(slot) = content_of(&inst, "RichPaper/letter") {
        commands.entity(slot).despawn_children();
        commands.spawn((theme.text(letter_text(&cur), 22.0 * scale, Color::srgb(0.16, 0.11, 0.06), crate::ui_theme::FontRole::Body), Node { margin: UiRect::all(px(28.0 * scale)), max_width: px(560.0 * scale), ..default() }, ChildOf(slot)));
    }
    // The parcel.
    if let Some(list) = content_of(&inst, "senderItemScrollbox") {
        commands.entity(list).despawn_children();
        let cell = desired_size(&ui, ITEM).max(Vec2::splat(80.0));
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(10.0 * scale), ..default() }, ChildOf(list))).id();
        for it in &cur.items {
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, ITEM, Some(row), Some(Node { width: px(cell.x * scale), height: px(cell.y * scale), ..default() }), scale, phys) else { continue };
            if let (Some(e), Some(img)) = (b.get("TheImage"), ui.item_icon(&it.id)) {
                set_image(&mut commands, e, img);
            }
            if let Some(e) = b.get("newItem") {
                set_shown(&mut commands, e, it.qty > 1);
            }
        }
    }
}

fn clicks(q: Query<(&Interaction, &Pickletter), Changed<Interaction>>, mut view: ResMut<MailView>) {
    for (i, p) in &q {
        if *i == Interaction::Pressed {
            if view.selected == Some(p.0) {
                super::trade::push(Command::Collect(Pick::Id(p.0)));
            } else {
                view.selected = Some(p.0);
            }
        }
    }
}

/// HL's owl notification for each arrival (top right, a few seconds).
#[allow(clippy::too_many_arguments)]
fn toast(mut commands: Commands, time: Res<Time<Real>>, mut view: ResMut<MailView>, mut state: ResMut<HlOwlPostUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let now = time.elapsed_secs();
    if let Some((e, until)) = state.notice
        && now >= until
    {
        commands.entity(e).despawn();
        state.notice = None;
    }
    if view.arrived.is_empty() || state.notice.is_some() {
        return;
    }
    ui.request(NOTICE);
    if ui.ready(NOTICE).is_none() || !theme.settled() {
        return;
    }
    let from = view.arrived.remove(0);
    let (scale, phys) = window_scale(&ui, &win);
    let root = commands.spawn((Node { position_type: PositionType::Absolute, right: px(40.0 * scale), top: px(140.0 * scale), ..default() }, GlobalZIndex(560), Name::new("HL owl notice"))).id();
    if let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, NOTICE, Some(root), None, scale, phys) {
        if let Some(e) = inst.get("senderName") {
            set_text(&mut commands, e, from);
        }
        if let Some(e) = inst.get("ReadLegend") {
            set_shown(&mut commands, e, false);
        }
        commands.entity(holder).queue(move |mut ew: EntityWorldMut| {
            if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
                p.play(&inst, "FadeIn", false);
                p.play(&inst, "ShowSender", false);
            }
        });
    }
    state.notice = Some((root, now + NOTICE_S));
}

/// rc166-walk: `OPENHL_OWLPOST_EXCHANGE_KEY=0`: no X (Exchange) on the Owl Post page; the Exchange only by `/ex`, as before.
pub fn exchange_key() -> bool {
    shared::social::env_on("OPENHL_OWLPOST_EXCHANGE_KEY")
}

/// rc168-gather: `OPENHL_OWLPOST_SHOP_KEY=0`: no S (Sell) on the Owl Post page; goods sell only at a shop's counter.
pub fn shop_key() -> bool {
    shared::social::env_on("OPENHL_OWLPOST_SHOP_KEY")
}

/// rc166-walk: X on the page: close it and ask for the Exchange (what `/ex` sends); also the bot's `owlpost x`.
pub fn open_exchange(view: &mut MailView) {
    view.open = false;
    super::exchange::command("/ex");
}

/// rc168-gather: S on the page: close it and open the shop screen by owl on its Sell tab; also the bot's `owlpost s`.
pub fn sell_by_owl(view: &mut MailView, shop: &mut super::vendor::HlUiBot) {
    view.open = false;
    shop.0.push(super::vendor::HlUiBotCmd::Vendor { id: shared::inventory::OWL_SHOP_ID.into(), sell: true });
}

/// The Field Guide's Owl Post button opens the page (and asks for the inbox).
pub fn open(view: &mut MailView) {
    view.open = true;
    super::trade::push(Command::Mail(MailRequest::List));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_read_like_letters() {
        let m = MailEntry { from: "Ada".into(), text: "For your brew".into(), gold: 5, cod: 30, kind: "letter".into(), ..default() };
        let t = letter_text(&m);
        assert!(t.starts_with("Ada\n\nFor your brew\n\n5 Galleons\nCash on Delivery: 30 Galleons"), "{t}");
        assert_eq!(letter_text(&MailEntry { from: "Bea".into(), kind: "returned".into(), ..default() }), "Bea\n\nReturned unopened.");
    }

    /// rc166-walk: X on the Owl Post page closes it and asks the server for the Exchange (what `/ex` sends), even with an
    /// empty inbox.
    #[test]
    fn x_opens_the_exchange_from_the_owl_post() {
        let mut world = World::new();
        world.init_resource::<HlUi>();
        world.init_resource::<InputBlocked>();
        world.insert_resource(MailView { open: true, ..default() });
        let mut input = ButtonInput::<KeyCode>::default();
        input.press(KeyCode::KeyX);
        world.insert_resource(input);
        let mut s = Schedule::default();
        s.add_systems(keys);
        s.run(&mut world);
        assert!(exchange_key());
        assert!(!world.resource::<MailView>().open, "the page closed for the Exchange");
        assert!(super::super::exchange::command("/ex"), "the same request as /ex");
    }

    /// rc168-gather: S on the Owl Post page closes it and opens the shop screen by owl on its Sell tab.
    #[test]
    fn s_sells_to_the_shop_by_owl() {
        let mut world = World::new();
        world.init_resource::<HlUi>();
        world.init_resource::<InputBlocked>();
        world.init_resource::<super::super::vendor::HlUiBot>();
        world.insert_resource(MailView { open: true, ..default() });
        let mut input = ButtonInput::<KeyCode>::default();
        input.press(KeyCode::KeyS);
        world.insert_resource(input);
        let mut s = Schedule::default();
        s.add_systems(keys);
        s.run(&mut world);
        assert!(shop_key());
        assert!(!world.resource::<MailView>().open, "the page closed for the shop");
        let cmds = &world.resource::<super::super::vendor::HlUiBot>().0;
        assert!(matches!(cmds.as_slice(), [super::super::vendor::HlUiBotCmd::Vendor { id, sell: true }] if id == shared::inventory::OWL_SHOP_ID), "{cmds:?}");
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((keys, build, refresh, clicks, toast));
        s.initialize(&mut world).unwrap();
    }
}
