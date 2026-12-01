//! HL widgets anchored to things in the world (NPC names, interaction prompts, markers): put
//! [`HlWorldWidget`] on any entity with a `GlobalTransform` and HL's widget is drawn over it
//! (projected through the 3D camera each frame, hidden behind the camera or beyond `max_m`),
//! with its texts set by widget name. Removing the component (or despawning the entity)
//! removes the widget.
//!
//! ```ignore
//! commands.entity(npc).insert(HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * 2.1)
//!     .text("DisplayText", "Talk to Ominis"));
//! ```
//! Good HL widgets for this: `UI_BP_InteractButton` (prompt with HL's brackets; `DisplayText`),
//! `UI_BP_LookAtWidget` (`ButtonImage`), `UI_BP_InteractBlip`, `UI_BP_TargetBlip`.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::build::{HlInstance, set_text, spawn_widget};
use crate::ui_theme::UiTheme;

#[derive(Component, Clone, Debug)]
pub struct HlWorldWidget {
    pub widget: &'static str,
    /// World offset from the entity (metres; the widget's centre-bottom sits there).
    pub offset: Vec3,
    /// Text widgets to set, by name.
    pub texts: Vec<(&'static str, String)>,
    /// Hidden beyond this distance from the camera (metres).
    pub max_m: f32,
    /// Extra scale on top of HL's DPI scale.
    pub scale: f32,
    /// Hidden for now (kept spawned, e.g. an enemy's bar out of a fight).
    pub hidden: bool,
    /// Which point of the widget sits on the anchor (fractions of its size; default the
    /// centre-bottom, (0.5, 1.0); a reticle uses its centre).
    pub pivot: Vec2,
}

// The public hook for other features (NPC names / prompts); nothing in this module calls it.
#[allow(dead_code)]
impl HlWorldWidget {
    pub fn new(widget: &'static str, offset: Vec3) -> Self {
        HlWorldWidget { widget, offset, texts: vec![], max_m: 25.0, scale: 0.8, hidden: false, pivot: Vec2::new(0.5, 1.0) }
    }
    pub fn text(mut self, widget: &'static str, s: impl Into<String>) -> Self {
        self.texts.push((widget, s.into()));
        self
    }
}

/// The spawned widget of an [`HlWorldWidget`] (on the anchored entity): features bind more
/// than texts through it (`inst.get(..)`, the holder's `HlAnimPlayer`).
#[derive(Component)]
pub struct Anchored {
    pub holder: Entity,
    pub inst: HlInstance,
    texts: Vec<(&'static str, String)>,
}

/// Anchored entity → its widget holder (so a despawned entity's widget goes too).
#[derive(Resource, Default)]
struct Anchors(std::collections::HashMap<Entity, Entity>);

pub fn register(app: &mut App) {
    app.init_resource::<Anchors>().add_systems(PostUpdate, (spawn_new, place, cleanup).chain().after(bevy::transform::TransformSystems::Propagate));
}

fn spawn_new(mut commands: Commands, mut anchors: ResMut<Anchors>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>, q: Query<(Entity, &HlWorldWidget), Without<Anchored>>) {
    if q.is_empty() {
        return;
    }
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let dpi = ui.dpi_scale(wsize, sf);
    for (e, w) in &q {
        ui.request(w.widget);
        if !theme.settled() || ui.ready(w.widget).is_none() {
            continue;
        }
        let holder = Node { position_type: PositionType::Absolute, display: Display::None, ..default() };
        let Some((h, inst)) = spawn_widget(&mut commands, &ui, &theme, w.widget, None, Some(holder), dpi * w.scale, sf) else { continue };
        commands.entity(h).insert((GlobalZIndex(30), UiTransform::from_translation(Val2::percent(-100.0 * w.pivot.x, -100.0 * w.pivot.y))));
        for (n, t) in &w.texts {
            if let Some(te) = inst.get(n) {
                set_text(&mut commands, te, t.clone());
            }
        }
        anchors.0.insert(e, h);
        commands.entity(e).insert(Anchored { holder: h, inst, texts: w.texts.clone() });
    }
}

fn place(
    mut commands: Commands,
    cams: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut q: Query<(&GlobalTransform, &HlWorldWidget, &mut Anchored)>,
    mut nodes: Query<&mut Node>,
) {
    let Some((cam, cam_t)) = cams.iter().find(|(c, _)| c.is_active) else { return };
    for (gt, w, mut a) in &mut q {
        // Text changes.
        if a.texts != w.texts {
            for (n, t) in &w.texts {
                if let Some(te) = a.inst.get(n) {
                    set_text(&mut commands, te, t.clone());
                }
            }
            a.texts = w.texts.clone();
        }
        let p = gt.translation() + w.offset;
        let near = cam_t.translation().distance(p) <= w.max_m;
        let screen = if near && !w.hidden { cam.world_to_viewport(cam_t, p).ok() } else { None };
        let Ok(mut n) = nodes.get_mut(a.holder) else { continue };
        match screen {
            // Render lead v14: write only on change (a written Node re-lays-out its tree).
            Some(s) => {
                if n.display != Display::Grid || n.left != px(s.x) || n.top != px(s.y) {
                    n.display = Display::Grid;
                    n.left = px(s.x);
                    n.top = px(s.y);
                }
            }
            None => {
                if n.display != Display::None {
                    n.display = Display::None;
                }
            }
        }
    }
}

fn cleanup(mut commands: Commands, mut anchors: ResMut<Anchors>, mut removed: RemovedComponents<HlWorldWidget>) {
    for e in removed.read() {
        if let Some(h) = anchors.0.remove(&e) {
            commands.entity(h).try_despawn();
            if let Ok(mut ec) = commands.get_entity(e) {
                ec.remove::<Anchored>();
            }
        }
    }
}
