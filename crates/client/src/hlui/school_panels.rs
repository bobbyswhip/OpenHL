//! The school's timetable (`[`) and House Cup (`]`) panels in HL's own field-guide page
//! (`/Game/UI/Menus/FieldGuide/Quests/UI_BP_FG_QuestsScreen`, authenticity pass): HL's category
//! title between its dividers, one HL quest button (`UI_BP_FG_QuestButton`) per row in HL's
//! scroll box, and HL's details card (`UI_BP_FG_QuestsDetails`) for the class in session. HL has
//! no timetable of its own; its mission log is the closest real page. Rows come from
//! `school::ui::SchoolUi::panel` (the school module still decides what they say and the keys).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, set_shown, set_text, spawn_widget};
use crate::ui_theme::UiTheme;

pub const SCREEN: &str = "UI_BP_FG_QuestsScreen";
pub const BUTTON: &str = "UI_BP_FG_QuestButton";

#[derive(Resource, Default)]
struct Panels {
    root: Option<Entity>,
    inst: Option<HlInstance>,
    rows: Vec<String>,
    built_scale: f32,
}

pub fn register(app: &mut App) {
    app.init_resource::<Panels>().add_systems(Update, drive.in_set(crate::net::NetSet));
}

/// The row of the class in session (the school module marks it with "▶").
fn current_row(rows: &[String]) -> Option<&String> {
    rows.iter().skip(1).find(|r| r.contains('▶'))
}

/// HL's `ScaleBox_0` (scale to fit, down only) around the page's columns: the scale it gives the
/// two columns we show (the nav bar stays hidden) in a window of `view` design units. At 1080p
/// the card's scroll box (35 + 875) is taller than the 880 between the box's margins, so HL
/// draws the page at 880 / 910 and the list ends 100 above the bottom edge.
fn fit(ui: &HlUi, view: Vec2) -> f32 {
    let Some(bp) = ui.ready(SCREEN) else { return 1.0 };
    let Some(off) = bp.widget("ScaleBox_0").and_then(|w| w.slot.as_ref()).and_then(|s| s.canvas).map(|c| c.offsets) else { return 1.0 };
    let area = view - Vec2::new(off.left + off.right, off.top + off.bottom);
    let mut content = Vec2::ZERO;
    for col in ["cardBorder", "Overlay_0"] {
        let p = bp.widget(col).and_then(|w| w.slot.as_ref()).map(|s| s.padding).unwrap_or_default();
        let d = super::build::desired_of(ui, SCREEN, col) + Vec2::new(p.left + p.right, p.top + p.bottom);
        content = Vec2::new(content.x + d.x, content.y.max(d.y));
    }
    scale_down(area, content)
}

/// A down-only scale-to-fit: `content` into `area`, never enlarged.
fn scale_down(area: Vec2, content: Vec2) -> f32 {
    if content.min_element() <= 0.0 || area.min_element() <= 0.0 {
        return 1.0;
    }
    (area / content).min_element().min(1.0)
}

fn drive(
    mut commands: Commands,
    mut st: ResMut<Panels>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    school: Option<Res<crate::school::ui::SchoolUi>>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let rows = school.map(|s| s.panel.clone()).unwrap_or_default();
    let (scale, phys, view) = match win.single() {
        Ok(w) => {
            let view = crate::shot::view_size(w);
            (ui.dpi_scale(view, w.scale_factor()), w.scale_factor(), view)
        }
        Err(_) => (1.0, 1.0, Vec2::new(1920.0, 1080.0)),
    };
    let scale = scale * fit(&ui, view / scale);
    if rows.is_empty() || rows != st.rows || (scale - st.built_scale).abs() > 0.01 {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.rows.clear();
    }
    if rows.is_empty() || st.inst.is_some() {
        return;
    }
    ui.request(SCREEN);
    ui.request(BUTTON);
    if !theme.settled() || ui.ready(SCREEN).is_none() || ui.ready(BUTTON).is_none() {
        return;
    }
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(450), Name::new("HL field guide page (school)"))).id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, SCREEN, Some(root), None, scale, phys) else { return };
    // rc105: HL's main-quest card (`lighthouseCard`, `UI_BP_FG_Quests_MainCard`: the story's current goal and its
    // checklist) has nothing of ours to show; left up, it drew its authored placeholder text.
    for (name, show) in [("menu", true), ("navBar", false), ("lighthouseCard", false), ("selectedQuestDetails/HorizontalBox_1", false), ("selectedQuestDetails/extraCards", false)] {
        if let Some(e) = inst.get(name) {
            set_shown(&mut commands, e, show);
        }
    }
    if let Some(t) = inst.get("categoryTitle") {
        set_text(&mut commands, t, rows[0].clone());
    }
    // One HL quest button per row, in HL's scroll box.
    if let Some(list) = inst.get("questScrollBox/ScrollContent").or_else(|| inst.get("questScrollBox/InternalScrollBox")) {
        let col = commands.spawn((Node { flex_direction: FlexDirection::Column, row_gap: px(6.0 * scale), width: percent(100), ..default() }, ChildOf(list))).id();
        for r in &rows[1..] {
            let cell = Node { width: percent(100), height: px(64.0 * scale), ..default() };
            if let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, BUTTON, Some(col), Some(cell), scale, phys)
                && let Some(t) = b.get("questTitle")
            {
                set_text(&mut commands, t, r.clone());
            }
        }
    }
    // HL's details card for the class in session.
    match (current_row(&rows), inst.get("selectedQuestDetails")) {
        (Some(cur), Some(d)) => {
            set_shown(&mut commands, d, true);
            if let Some(t) = inst.get("selectedQuestDetails/missionTitle") {
                set_text(&mut commands, t, cur.replace('▶', "").trim().to_owned());
            }
            if let Some(t) = inst.get("selectedQuestDetails/missionDescription") {
                set_text(&mut commands, t, rows[0].clone());
            }
            if let Ok(mut p) = players.get_mut(holder) {
                p.play(&inst, "ShowQuestDetails", false);
            }
        }
        (None, Some(d)) => set_shown(&mut commands, d, false),
        _ => {}
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(&inst, "IntroAnim", false);
    }
    st.root = Some(root);
    st.inst = Some(inst);
    st.rows = rows;
    st.built_scale = scale;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_class_in_session() {
        let rows: Vec<String> = ["Year 1 timetable", "1 09:00 Charms", "2 ▶ 10:00 Potions", "Exams"].iter().map(|s| s.to_string()).collect();
        assert_eq!(current_row(&rows).map(String::as_str), Some("2 ▶ 10:00 Potions"));
        assert_eq!(current_row(&rows[..2]), None);
    }

    /// rc107: HL's scale box shrinks the page to fit between its margins (1080p: 880 / 910) and never enlarges it.
    #[test]
    fn the_page_scales_down_to_fit_like_hl() {
        let at_1080 = scale_down(Vec2::new(1820.0, 880.0), Vec2::new(1750.0, 910.0));
        assert!((at_1080 - 880.0 / 910.0).abs() < 1e-6);
        // Laid out at that scale the list's bottom is the box's: (100 + 880 / 910 * 910) = 980, 100 above the edge.
        assert!((100.0 + at_1080 * 910.0 - 980.0).abs() < 1e-3);
        assert_eq!(scale_down(Vec2::new(1820.0, 1000.0), Vec2::new(1750.0, 910.0)), 1.0);
        assert_eq!(scale_down(Vec2::new(1820.0, 880.0), Vec2::ZERO), 1.0);
    }
}
