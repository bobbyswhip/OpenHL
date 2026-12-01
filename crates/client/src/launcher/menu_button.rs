//! The launcher's buttons as HL's own `UI_BP_MenuTextButton`, alive the way HL's front end is.
//!
//! The widget's art: its plate (`BackGorund`), selected overlay, and the HL materials
//! `hlui::uimat` draws from the retail shaders: the gold frame (`Border`,
//! `MI_UI_SquareButtonFrame`), the gold leaves (`goldleafL/R`, `MI_UI_ButtonCornerMotive`), the
//! two smoke side plates (`buttonBackL/R`, `MI_UI_ButtonBgLeft/Rigth`) and `UI_BP_SelectedBox`'s
//! three corner motifs (`MI_UI_Button*Motive`, additive).
//!
//! Hover does what HL's graph does: `OnTextButtonHovered` forward (reverse on leave) and, as HL's
//! menus mark the hovered entry selected, `OnTextButtonSelected` (`OnTextButtonDeselected` on
//! leave). Their transform / colour / opacity tracks run through `hlui::anim`, their
//! material-parameter tracks here ([`run_button_fx`]): the frame and leaves flare to HL's glowing
//! gold and turn silver-blue, the side plates' smoke swells in from the ends, brightens and drifts,
//! and the selected box's motifs fade in with the box. HL's `UI_Menu_Hover` / `UI_Menu_Select` cues
//! sound (`sfx::ui`).
//!
//! Very Low quality: the frame, leaves and motifs keep their rest look (still HL's), no smoke
//! plates, no parameter animation. `OPENHL_UI_BUTTON_FX=0` turns HL's button materials off (the
//! previous still look, A/B).
//!
//! Screens spawn a [`MenuButtonSlot`] (label, size, the action component to carry); `materialize`
//! turns each slot into the HL widget once `HlUi` has it (one spawn per slot, nothing per frame
//! after that), or into the themed button when HL's widgets are off (`OPENHL_HLUI=0`).

use bevy::{ecs::system::EntityCommands, prelude::*, window::PrimaryWindow};

use crate::{
    hlui::{
        HlUi,
        anim::{HlAnimPlayer, HlOpacity},
        build::{HlInstance, set_shown, set_text, set_tint, spawn_widget},
        uimat::{BUTTON_CLOUD_TEX, BUTTON_DETAILS_TEX, BUTTON_FRAME_TEX, ButtonFxKind, ButtonFxLooks, ButtonFxParams, HlButtonFxMaterial, HlButtonMotiveMaterial},
    },
    ui_theme::{self, UiTheme},
};

const WIDGET: &str = "UI_BP_MenuTextButton";

/// The nested selected box and its corner motifs.
const SELECTED_BOX: &str = "UI_BP_SelectedBox";
const MOTIFS: [&str; 3] = ["UI_BP_SelectedBox/topLeft", "UI_BP_SelectedBox/bottomLeft", "UI_BP_SelectedBox/topRight"];

/// HL's hover. `UI_BP_MenuTextButton`'s graph plays `OnTextButtonHovered` forward on hover and in
/// reverse on leave; its menu marks the hovered entry selected (`SetButtonState`:
/// `OnTextButtonSelected` / `OnTextButtonDeselected`), and a selected button skips `ShowSparkles`.
const HOVERED: &str = "OnTextButtonHovered";
const SELECTED: &str = "OnTextButtonSelected";
const DESELECTED: &str = "OnTextButtonDeselected";

/// Inserts the action component onto the real button.
pub type Attach = Box<dyn Fn(&mut EntityCommands) + Send + Sync>;

/// A button to build (see the module docs).
#[derive(Component)]
pub struct MenuButtonSlot {
    pub label: String,
    pub primary: bool,
    /// Compact (setting rows' Change / - / +).
    pub small: bool,
    /// RC66: a fixed width in HL design units (the main menu's column), instead of the label's.
    pub width: Option<f32>,
    /// RC66: drawn this much larger than the launcher's other buttons (the main menu: 1.3).
    pub scale: f32,
    pub attach: Attach,
}

/// On an HL button's `TheButton`: the widget instance whose animations it plays.
#[derive(Component, Clone, Copy)]
pub struct HlMenuButton {
    pub holder: Entity,
}

/// On a button's holder until HL's button materials are bound (`bind_button_fx`).
#[derive(Component, Clone, Copy)]
pub struct PendingButtonFx {
    /// Design units → physical px (the frame's 9-slice corners).
    pub phys: f32,
    pub primary: bool,
}

/// One playing animation's material tracks.
#[derive(Clone, Debug, PartialEq)]
pub struct FxPlaying {
    pub anim: String,
    pub t: f32,
    pub reverse: bool,
}

/// On a button's holder: HL's materials bound to its widgets and the animations driving them.
#[derive(Component, Default)]
pub struct ButtonFx {
    /// Widget name → (master, material).
    pub mats: Vec<(String, ButtonFxKind, Handle<HlButtonFxMaterial>)>,
    /// The selected box's motifs (additive): their opacity follows the box's render opacity.
    pub motifs: Vec<Handle<HlButtonMotiveMaterial>>,
    /// The `UI_BP_SelectedBox` node (its `HlOpacity`).
    pub selected_box: Option<Entity>,
    /// Later entries win, like a later-started UMG animation.
    pub playing: Vec<FxPlaying>,
    /// Very Low: rest look only.
    pub still: bool,
    pub primary: bool,
}

impl ButtonFx {
    pub fn play(&mut self, anim: &str, reverse: bool) {
        if self.still {
            return;
        }
        // A reversed animation resumes from where the forward one got to (UMG's PlayAnimationReverse).
        let t = self.playing.iter().find(|p| p.anim == anim).map(|p| p.t);
        self.playing.retain(|p| p.anim != anim);
        self.playing.push(FxPlaying { anim: anim.to_owned(), t: t.unwrap_or(if reverse { f32::MAX } else { 0.0 }), reverse });
    }
}

/// Asks for HL's button materials on a freshly spawned `UI_BP_MenuTextButton` holder (`k` =
/// its design → logical scale, `sf` = the window scale factor).
pub fn attach_fx(commands: &mut Commands, holder: Entity, k: f32, sf: f32, primary: bool) {
    commands.entity(holder).insert(PendingButtonFx { phys: k * sf, primary });
}

fn fx_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| matches!(std::env::var("OPENHL_UI_BUTTON_FX").as_deref(), Ok("0") | Ok("off") | Ok("false")))
}

/// Swaps the pending buttons' frame, leaves, side plates and selected-box motifs for HL's live
/// materials once their parameters and textures are in (runs only while any button waits).
pub fn bind_button_fx(
    mut commands: Commands,
    pending: Query<(Entity, &PendingButtonFx, &HlInstance)>,
    ui: Option<ResMut<HlUi>>,
    looks: Option<ResMut<ButtonFxLooks>>,
    mats: Option<ResMut<Assets<HlButtonFxMaterial>>>,
    motif_mats: Option<ResMut<Assets<HlButtonMotiveMaterial>>>,
    render: Option<Res<crate::render::RenderSettings>>,
) {
    if pending.is_empty() {
        return;
    }
    let give_up = |commands: &mut Commands| {
        for (e, ..) in &pending {
            commands.entity(e).remove::<PendingButtonFx>();
        }
    };
    let (Some(mut ui), Some(mut looks), Some(mut mats), Some(mut motif_mats)) = (ui, looks, mats, motif_mats) else {
        give_up(&mut commands);
        return;
    };
    if fx_disabled() {
        give_up(&mut commands);
        return;
    }
    looks.request();
    if looks.failed {
        give_up(&mut commands);
        return;
    }
    let Some(params) = looks.ready else { return };
    let texs = [BUTTON_CLOUD_TEX, BUTTON_FRAME_TEX, BUTTON_DETAILS_TEX];
    ui.request_images(texs);
    let img = |p: &str| ui.image(p).map(|(h, _)| h);
    let (Some(cloud), Some(frame), Some(details)) = (img(BUTTON_CLOUD_TEX), img(BUTTON_FRAME_TEX), img(BUTTON_DETAILS_TEX)) else {
        if texs.iter().all(|t| !ui.image_pending(t)) {
            // A texture could not be read: the buttons keep their still look.
            warn!("launcher: HL's button textures could not be read; buttons stay still");
            give_up(&mut commands);
        }
        return;
    };
    let still = render.is_some_and(|r| r.quality == crate::render::Quality::VeryLow);
    for (holder, p, inst) in &pending {
        let mut fx = ButtonFx { still, primary: p.primary, selected_box: inst.get(SELECTED_BOX), ..default() };
        let bp = inst.classes.first().map(|c| c.1.clone());
        let mut bind = |name: &str, kind: ButtonFxKind, mut params: ButtonFxParams, texture: &Handle<Image>| {
            let Some(e) = inst.get(name) else { return };
            if kind == ButtonFxKind::Frame {
                // The frame is a Box brush: Slate 9-slices the material at margin x ImageSize.
                let b = bp.as_ref().and_then(|bp| bp.widget(name)).and_then(|w| w.brush("Brush"));
                let (m, size) = b.map_or((0.4, 32.0), |b| (b.margin.left, b.image_size[0]));
                params.mode.y = m * size * p.phys;
                params.mode.z = m;
            }
            let h = mats.add(HlButtonFxMaterial { params, texture: texture.clone() });
            commands.entity(e).remove::<ImageNode>().insert(MaterialNode(h.clone()));
            fx.mats.push((name.to_owned(), kind, h));
        };
        bind("Border", ButtonFxKind::Frame, params[2], &frame);
        bind("goldleafL", ButtonFxKind::Corner, params[3], &details);
        bind("goldleafR", ButtonFxKind::Corner, params[3], &details);
        if !still {
            bind("buttonBackL", ButtonFxKind::Plate, params[0], &cloud);
            bind("buttonBackR", ButtonFxKind::Plate, params[1], &cloud);
            if let Some(e) = inst.get("HorizontalBox_0") {
                set_shown(&mut commands, e, true);
            }
        }
        for (name, mp) in MOTIFS.iter().zip(&params[4..7]) {
            let Some(e) = inst.get(name) else { continue };
            // Hidden like the box (render opacity 0) until a hover fades it in.
            let mut mp = *mp;
            mp.a.w = 0.0;
            let h = motif_mats.add(HlButtonMotiveMaterial { params: mp, texture: details.clone() });
            commands.entity(e).remove::<ImageNode>().insert(MaterialNode(h.clone()));
            fx.motifs.push(h);
        }
        commands.entity(holder).remove::<PendingButtonFx>().insert(fx);
    }
}

/// HL's material-parameter animation tracks on the buttons' bound materials, and the selected box's
/// render opacity on its motifs.
pub fn run_button_fx(
    time: Res<Time<Real>>,
    mut q: Query<(&HlInstance, &mut ButtonFx)>,
    opacity: Query<&HlOpacity>,
    mats: Option<ResMut<Assets<HlButtonFxMaterial>>>,
    motif_mats: Option<ResMut<Assets<HlButtonMotiveMaterial>>>,
) {
    let (Some(mut mats), Some(mut motif_mats)) = (mats, motif_mats) else { return };
    let dt = time.delta_secs();
    for (inst, mut fx) in &mut q {
        // The motifs fade with the box (Slate multiplies render opacity into the vertex colour).
        // Compared every frame (a lookup per button), so the box's last animated value always lands.
        let a = fx.selected_box.and_then(|e| opacity.get(e).ok()).map_or(1.0, |o| o.0);
        for h in &fx.motifs {
            if motif_mats.get(h).is_some_and(|m| m.params.a.w != a)
                && let Some(mut m) = motif_mats.get_mut(h)
            {
                m.params.a.w = a;
            }
        }
        if fx.playing.is_empty() {
            continue;
        }
        let Some((_, bp)) = inst.classes.first() else { continue };
        let ButtonFx { mats: bound, playing, .. } = &mut *fx;
        for p in playing.iter_mut() {
            let Some(anim) = bp.animations.iter().find(|a| a.name == p.anim) else {
                p.t = f32::NAN;
                continue;
            };
            let (start, end) = (anim.start, anim.end.max(anim.start));
            p.t = if p.reverse { p.t.min(end) - dt } else { p.t + dt };
            let at = p.t.clamp(start, end);
            for track in anim.tracks.iter().filter(|tr| tr.class.contains("MaterialTrack")) {
                for (_, kind, h) in bound.iter().filter(|(w, ..)| *w == track.widget) {
                    let Some(mut m) = mats.get_mut(h) else { continue };
                    for c in &track.channels {
                        if let Some(v) = c.eval(at) {
                            m.params.set(*kind, &c.name, v);
                        }
                    }
                }
            }
            if (p.reverse && p.t <= start) || (!p.reverse && p.t >= end) {
                p.t = f32::NAN;
            }
        }
        playing.retain(|p| !p.t.is_nan());
    }
}

/// Spawns a slot under `parent` (`size` = the launcher's UI scale, for the placeholder's height).
pub fn spawn(commands: &mut Commands, parent: Entity, label: &str, primary: bool, small: bool, s: f32, attach: Attach) -> Entity {
    let (w, h) = design_size(label, small, None);
    let k = s * 0.66 * if small { 0.72 } else { 0.85 };
    commands
        .spawn((MenuButtonSlot { label: label.to_owned(), primary, small, width: None, scale: 1.0, attach }, Node { width: px(w * k), height: px(h * k), flex_shrink: 0.0, ..default() }, ChildOf(parent)))
        .id()
}

/// The widget's box in HL design units for `label` (HL authors it 54 tall; width to the text).
fn design_size(label: &str, small: bool, width: Option<f32>) -> (f32, f32) {
    let n = label.chars().count() as f32;
    let (w, h) = if small { ((n * 13.0 + 70.0).max(110.0), 50.0) } else { ((n * 14.0 + 96.0).max(190.0), 58.0) };
    (width.map_or(w, |f| f.max(w)), h)
}

pub fn materialize(
    mut commands: Commands,
    slots: Query<(Entity, &MenuButtonSlot)>,
    hlui: Option<ResMut<HlUi>>,
    theme: Res<UiTheme>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    if slots.is_empty() || !theme.settled() {
        return;
    }
    let Some(win) = windows.iter().next() else { return };
    let (size, sf) = (crate::shot::view_size(win), win.scale_factor());
    let mut hlui = hlui.filter(|_| crate::hlui::enabled());
    let ready = match hlui.as_deref_mut() {
        Some(ui) => {
            ui.request(WIDGET);
            if ui.ready(WIDGET).is_none() && !ui.failed.contains_key(WIDGET) {
                return; // still decoding: the placeholders hold the layout
            }
            ui.ready(WIDGET).is_some()
        }
        None => false,
    };
    let s = super::ui::ui_scale(Some(win));
    for (slot, b) in &slots {
        commands.entity(slot).remove::<MenuButtonSlot>();
        if let (true, Some(ui)) = (ready, hlui.as_deref()) {
            let dpi = ui.dpi_scale(size, sf);
            let k = dpi * if b.small { 0.72 } else { 0.85 } * b.scale;
            let (w, h) = design_size(&b.label, b.small, b.width);
            commands.entity(slot).insert(Node { width: px(w * k), height: px(h * k), flex_shrink: 0.0, ..default() });
            let Some((holder, inst)) = spawn_widget(&mut commands, ui, &theme, WIDGET, Some(slot), None, k, sf) else { continue };
            // The side plates' still look (their material's first texture) is a flat dark block:
            // hidden until `bind_button_fx` gives them HL's live smoke material.
            if let Some(e) = inst.get("HorizontalBox_0") {
                set_shown(&mut commands, e, false);
            }
            attach_fx(&mut commands, holder, k, sf, b.primary);
            if let Some(e) = inst.get("TheText") {
                set_text(&mut commands, e, b.label.to_uppercase());
                if b.primary {
                    set_tint(&mut commands, e, theme.gold);
                }
            }
            if let Some(e) = inst.get("TheButton") {
                let mut ec = commands.entity(e);
                ec.insert((HlMenuButton { holder }, crate::sfx::ui::UiSound));
                (b.attach)(&mut ec);
            }
        } else {
            commands.entity(slot).insert(Node { flex_shrink: 0.0, ..default() });
            let size = theme.params.button_font * s * if b.small { 0.7 } else { 0.82 } * b.scale;
            let e = ui_theme::spawn_button(&mut commands, slot, &theme, &b.label, (), b.primary, size);
            (b.attach)(&mut commands.entity(e));
        }
    }
}

/// HL's hover / leave animations (only `Changed<Interaction>`).
pub fn hover_anims(buttons: Query<(Ref<Interaction>, &HlMenuButton), Changed<Interaction>>, mut holders: Query<(&HlInstance, &mut HlAnimPlayer, Option<&mut ButtonFx>)>) {
    for (i, b) in &buttons {
        // A new button's first `Interaction::None` is not a "leave": playing HL's deselect then
        // undid `test_hover` on the same frame and cost an animation on every button of every screen.
        if i.is_added() && *i == Interaction::None {
            continue;
        }
        let Ok((inst, mut player, mut fx)) = holders.get_mut(b.holder) else { continue };
        let mut play = |name: &str, reverse: bool| {
            player.play(inst, name, reverse);
            if let Some(fx) = fx.as_deref_mut() {
                fx.play(name, reverse);
            }
        };
        match *i {
            Interaction::Hovered => {
                play(HOVERED, false);
                play(SELECTED, false);
            }
            // Held down: stays hovered and selected (Slate keeps a pressed button hovered).
            Interaction::Pressed => {}
            Interaction::None => {
                play(HOVERED, true);
                play(DESELECTED, false);
            }
        }
    }
}

/// Verification only (`OPENHL_TEST_HOVER_PRIMARY=1`): the primary buttons show their hovered
/// state (widget and material animations), so a screenshot shows HL's hover without synthetic input.
pub fn test_hover(mut added: Query<(&HlInstance, &mut HlAnimPlayer, &mut ButtonFx), Added<ButtonFx>>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_TEST_HOVER_PRIMARY").is_ok_and(|v| v == "1")) {
        return;
    }
    for (inst, mut p, mut fx) in &mut added {
        if !fx.primary {
            continue;
        }
        for a in [HOVERED, SELECTED] {
            p.play(inst, a, false);
            fx.play(a, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// initialise-in-World: the button systems' queries don't conflict.
    #[test]
    fn menu_button_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((materialize, bind_button_fx, test_hover, hover_anims, run_button_fx).chain());
        s.initialize(&mut world).unwrap();
    }

    #[test]
    fn sizes_fit_the_label() {
        assert!(design_size("Forget certificate", false, None).0 > design_size("Join", false, None).0);
        assert_eq!(design_size("-", true, None).0, 110.0);
        assert_eq!(design_size("Play", false, Some(400.0)).0, 400.0, "a fixed width (the main menu)");
        assert!(design_size("A very long label for a button here", false, Some(100.0)).0 > 100.0, "never narrower than the label");
    }

    #[test]
    fn still_buttons_never_animate() {
        let mut fx = ButtonFx { still: true, ..default() };
        fx.play(SELECTED, false);
        assert!(fx.playing.is_empty());
        let mut fx = ButtonFx::default();
        fx.play(SELECTED, false);
        fx.play(DESELECTED, false);
        fx.play(SELECTED, false);
        assert_eq!(fx.playing.iter().map(|p| p.anim.as_str()).collect::<Vec<_>>(), [DESELECTED, SELECTED]);
    }

    #[test]
    fn leaving_reverses_from_where_hover_got_to() {
        let mut fx = ButtonFx::default();
        fx.play(HOVERED, false);
        fx.playing[0].t = 0.12;
        fx.play(HOVERED, true);
        assert_eq!(fx.playing, vec![FxPlaying { anim: HOVERED.into(), t: 0.12, reverse: true }]);
    }
}
