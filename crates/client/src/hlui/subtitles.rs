//! HL's subtitles (`UI_BP_Subtitle_HUD` → `UI_BP_Subtitle` → one `UI_BP_Subtitle_Element` per
//! line: HL's tooltip-plate backdrop and rich text, bottom-centre) for the voice line playing now
//! (`crate::voice::SubtitleNow`). The text is HL's own subtitle string for the line id (HL's
//! dictionaries cover every voiced line, unlike the VO table's sparse override column), with
//! the speaker's HL display name in front, as HL writes them.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::build::{HlInstance, plain_text, set_text, spawn_widget};
use crate::ui_theme::UiTheme;
use crate::voice::SubtitleNow;

pub const SUBTITLE_HUD: &str = "UI_BP_Subtitle_HUD";
pub const SUBTITLE_ELEMENT: &str = "UI_BP_Subtitle_Element";

#[derive(Resource, Default)]
struct HlSubtitles {
    root: Option<Entity>,
    inst: Option<HlInstance>,
    shown: Option<String>,
    built_scale: f32,
}

pub fn register(app: &mut App) {
    app.init_resource::<HlSubtitles>().add_systems(Update, update);
}

/// HL's subtitle line for a voice line id: `Speaker: text` (speaker from HL's name strings).
pub fn subtitle_text(ui: &HlUi, line_id: &str, speaker: &str) -> Option<String> {
    let line = plain_text(ui.loc(line_id)?).trim().to_owned();
    if line.is_empty() {
        return None;
    }
    let name = ui.loc(speaker).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    Some(match name {
        Some(n) => format!("{n}: {line}"),
        None => line,
    })
}

fn update(mut commands: Commands, mut st: ResMut<HlSubtitles>, now: Option<Res<SubtitleNow>>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let Some(now) = now else { return };
    let want = now.line_id.as_ref().and_then(|id| subtitle_text(&ui, id, &now.speaker));
    if want.is_some() {
        ui.request(SUBTITLE_HUD);
        ui.request(SUBTITLE_ELEMENT);
    }
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    if st.root.is_some() && (scale - st.built_scale).abs() > 0.01 {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.shown = None;
    }
    if st.inst.is_none() {
        if want.is_none() || !theme.settled() || ui.ready(SUBTITLE_HUD).is_none() || ui.ready(SUBTITLE_ELEMENT).is_none() {
            return;
        }
        let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(40), Name::new("HL subtitles"))).id();
        let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, SUBTITLE_HUD, Some(root), None, scale, sf) else { return };
        st.root = Some(root);
        st.inst = Some(inst);
        st.built_scale = scale;
    }
    if st.shown == want {
        return;
    }
    st.shown = want.clone();
    let Some(inst) = &st.inst else { return };
    let Some(boxe) = inst.get("UI_BP_Subtitle/Subtitle_Box") else { return };
    commands.entity(boxe).despawn_children();
    if let Some(text) = want {
        let holder = Node { max_width: px(1100.0 * scale), margin: UiRect::top(px(8.0 * scale)), ..default() };
        if let Some((_, e)) = spawn_widget(&mut commands, &ui, &theme, SUBTITLE_ELEMENT, Some(boxe), Some(holder), scale, sf)
            && let Some(t) = e.get("Text_Element")
        {
            set_text(&mut commands, t, text);
            commands.entity(t).entry::<TextLayout>().and_modify(|mut l| {
                l.justify = Justify::Center;
                l.linebreak = bevy::text::LineBreak::WordBoundary;
            });
        }
    }
}
