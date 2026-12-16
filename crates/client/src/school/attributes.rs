//! The attributes page (docs/design/bloodlines.md): the character's family, a bar per attribute and a
//! button to put an earned point into it. Opened from the Field Guide's Talents button
//! (`hlui::fieldguide`); the server keeps the points (`SchoolSync::sheet`).

use bevy::prelude::*;
use shared::{
    bloodline::{ATTR_CAP, Attr, family},
    school::SchoolAction,
};

use super::{SchoolInput, SchoolView};
use crate::{
    camera::InputBlocked,
    ui_theme::{self, FontRole, UiTheme},
};

#[derive(Resource, Default)]
pub struct AttributesUi {
    pub open: bool,
    /// What the page was last drawn for.
    drawn: Option<(bool, shared::bloodline::Sheet, u8)>,
}

#[derive(Component)]
struct Root;

#[derive(Component, Clone, Copy)]
enum Act {
    Spend(Attr),
    Close,
}

pub fn register(app: &mut App) {
    app.init_resource::<AttributesUi>().add_systems(Startup, build_root).add_systems(Update, (rebuild, clicks).chain().in_set(crate::net::NetSet));
}

fn build_root(mut commands: Commands) {
    commands.spawn((
        Root,
        Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), display: Display::None, justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
        BackgroundColor(Color::BLACK.with_alpha(0.45)),
        GlobalZIndex(720),
    ));
}

fn rebuild(
    mut ui: ResMut<AttributesUi>,
    view: Res<SchoolView>,
    theme: Res<UiTheme>,
    keys: Res<ButtonInput<KeyCode>>,
    mut blocked: Option<ResMut<InputBlocked>>,
    mut root: Query<(Entity, &mut Node), With<Root>>,
    children: Query<&Children>,
    mut commands: Commands,
) {
    let Ok((root, mut node)) = root.single_mut() else { return };
    if ui.open && keys.just_pressed(KeyCode::Escape) {
        ui.open = false;
    }
    let (sheet, free) = view.sync.as_ref().map_or_else(Default::default, |s| (s.sheet, s.points_free));
    let want = Some((ui.open, sheet, free));
    if ui.drawn == want {
        return;
    }
    let was_open = ui.drawn.is_some_and(|d| d.0);
    ui.drawn = want;
    if let Ok(kids) = children.get(root) {
        for &k in kids {
            commands.entity(k).despawn();
        }
    }
    if !ui.open {
        node.display = Display::None;
        if was_open && let Some(b) = blocked.as_deref_mut() {
            b.0 = false;
        }
        return;
    }
    node.display = Display::Flex;
    if let Some(b) = blocked.as_deref_mut() {
        b.0 = true;
    }
    let p = ui_theme::spawn_panel(&mut commands, root, &theme, Node { flex_direction: FlexDirection::Column, width: px(640), padding: UiRect::all(px(24)), row_gap: px(8), ..default() });
    let title = family(sheet.family).map_or_else(|| "Attributes".to_owned(), |f| format!("House of {}", f.name));
    commands.spawn((theme.text(title, 24.0, theme.gold, FontRole::Header), ChildOf(p)));
    let points = if free == 1 { "1 point to spend".to_owned() } else { format!("{free} points to spend") };
    commands.spawn((theme.text(points, 15.0, if free > 0 { theme.text } else { theme.dim }, FontRole::Body), ChildOf(p)));
    for a in Attr::ALL {
        let pts = sheet.points(a);
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(12), ..default() }, ChildOf(p))).id();
        commands.spawn((theme.text(a.name(), 15.0, theme.text, FontRole::Body), Node { width: px(150), ..default() }, ChildOf(row)));
        // The bar: the family's share in gold, the points spent on top in a lighter gold.
        let base = family(sheet.family).map_or(0, |f| f.spread[a as usize]).min(pts);
        let track = commands
            .spawn((Node { width: px(200), height: px(10), flex_direction: FlexDirection::Row, ..default() }, BackgroundColor(Color::BLACK.with_alpha(0.55)), ChildOf(row)))
            .id();
        for (n, tint) in [(base, theme.gold.with_alpha(0.75)), (pts - base, theme.gold)] {
            commands.spawn((Node { width: percent(n as f32 * 100.0 / ATTR_CAP as f32), height: percent(100), ..default() }, BackgroundColor(tint), ChildOf(track)));
        }
        commands.spawn((theme.text(format!("{:.1} % {}", sheet.pct(a), a.effect()), 13.0, if pts > 0 { theme.text } else { theme.dim }, FontRole::Body), Node { flex_grow: 1.0, ..default() }, ChildOf(row)));
        if free > 0 && pts < ATTR_CAP && sheet.family != 0 {
            ui_theme::spawn_button(&mut commands, row, &theme, "+", Act::Spend(a), false, 12.0);
        }
    }
    let close = commands.spawn((Node { justify_content: JustifyContent::Center, margin: UiRect::top(px(10)), ..default() }, ChildOf(p))).id();
    ui_theme::spawn_button(&mut commands, close, &theme, "Close", Act::Close, false, 14.0);
}

fn clicks(buttons: Query<(&Interaction, &Act), Changed<Interaction>>, mut ui: ResMut<AttributesUi>, mut out: MessageWriter<SchoolInput>) {
    for (i, act) in &buttons {
        if *i != Interaction::Pressed {
            continue;
        }
        match act {
            Act::Spend(a) => {
                out.write(SchoolInput(SchoolAction::SpendPoint(*a)));
            }
            Act::Close => ui.open = false,
        }
    }
}
