//! F02: controller navigation for HL's menu screens. While a screen holds input
//! (`camera::InputBlocked`) and a gamepad is connected:
//! - the d-pad or left stick moves focus between visible buttons, to the nearest one in that
//!   direction;
//! - South (A / Cross) presses the focused button;
//! - East (B / Circle) acts as `Esc` (back / close);
//! - Start opens or closes the Field Guide (also `Esc`).
//!
//! The focused button gets a gold outline (HL's highlight gold). Pressing sets the button's
//! `Interaction` to `Pressed` right after bevy_ui's focus pass, so every screen's own click
//! handling runs unchanged. The mouse keeps working alongside.

use bevy::input::gamepad::{GamepadAxis, GamepadButton};
use bevy::prelude::*;
use bevy::ui::{ComputedNode, UiGlobalTransform, UiSystems};

use crate::camera::InputBlocked;

/// The focused button (its outline is ours to remove).
#[derive(Resource, Default)]
pub struct PadFocus {
    pub focused: Option<Entity>,
    /// Stick held past the threshold last frame (edge-triggered moves).
    stick_held: bool,
    /// An `Esc` we pressed, to release next frame.
    esc_down: bool,
}

#[derive(Component)]
struct PadOutline;

pub fn register(app: &mut App) {
    app.init_resource::<PadFocus>().add_systems(PreUpdate, pad_nav.after(UiSystems::Focus));
}

const GOLD: Color = Color::srgb(0.88, 0.70, 0.26);
const STICK: f32 = 0.6;

/// The best candidate from `from` in direction `dir` (screen space, y down): ahead of it, scored
/// by distance with sideways offset weighted double.
pub fn pick(from: Vec2, dir: Vec2, cands: &[(Entity, Vec2)]) -> Option<Entity> {
    cands
        .iter()
        .filter_map(|(e, p)| {
            let d = *p - from;
            let along = d.dot(dir);
            if along <= 1.0 {
                return None;
            }
            let side = (d - dir * along).length();
            Some((*e, along + side * 2.0))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(e, _)| e)
}

#[allow(clippy::too_many_arguments)]
fn pad_nav(
    mut commands: Commands,
    mut st: ResMut<PadFocus>,
    blocked: Option<Res<InputBlocked>>,
    pads: Query<&Gamepad>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
    mut buttons: Query<(Entity, &ComputedNode, &UiGlobalTransform, &InheritedVisibility, &mut Interaction)>,
    outlined: Query<Entity, With<PadOutline>>,
) {
    if st.esc_down {
        keys.release(KeyCode::Escape);
        st.esc_down = false;
    }
    let Some(pad) = pads.iter().next() else { return };
    if pad.just_pressed(GamepadButton::Start) && !blocked.as_ref().is_some_and(|b| b.0) {
        keys.press(KeyCode::Escape);
        st.esc_down = true;
        return;
    }
    let open = blocked.as_ref().is_some_and(|b| b.0);
    if !open {
        if let Some(e) = st.focused.take()
            && let Ok(mut ec) = commands.get_entity(e)
        {
            ec.try_remove::<(Outline, PadOutline)>();
        }
        return;
    }
    if pad.just_pressed(GamepadButton::East) || pad.just_pressed(GamepadButton::Start) {
        keys.press(KeyCode::Escape);
        st.esc_down = true;
        return;
    }
    let cands: Vec<(Entity, Vec2)> = buttons
        .iter()
        .filter(|(_, n, _, v, _)| v.get() && n.size().x > 4.0 && n.size().y > 4.0)
        .map(|(e, _, t, _, _)| (e, t.translation))
        .collect();
    if cands.is_empty() {
        return;
    }
    // A focus that vanished (screen rebuilt / page switched) falls back to the top-left button.
    let cur = st.focused.and_then(|f| cands.iter().find(|c| c.0 == f).copied());
    let stick = Vec2::new(pad.get(GamepadAxis::LeftStickX).unwrap_or(0.0), pad.get(GamepadAxis::LeftStickY).unwrap_or(0.0));
    let stick_on = stick.length() > STICK;
    let mut dir = None;
    for (b, d) in [(GamepadButton::DPadUp, Vec2::NEG_Y), (GamepadButton::DPadDown, Vec2::Y), (GamepadButton::DPadLeft, Vec2::NEG_X), (GamepadButton::DPadRight, Vec2::X)] {
        if pad.just_pressed(b) {
            dir = Some(d);
        }
    }
    if dir.is_none() && stick_on && !st.stick_held {
        // Stick up is +y; screen up is -y.
        let s = Vec2::new(stick.x, -stick.y);
        dir = Some(if s.x.abs() > s.y.abs() { Vec2::new(s.x.signum(), 0.0) } else { Vec2::new(0.0, s.y.signum()) });
    }
    st.stick_held = stick_on;
    let next = match (cur, dir) {
        (None, _) => cands.iter().min_by(|a, b| (a.1.y * 4.0 + a.1.x).total_cmp(&(b.1.y * 4.0 + b.1.x))).map(|c| c.0),
        (Some((e, p)), Some(d)) => pick(p, d, &cands).or(Some(e)),
        (Some((e, _)), None) => Some(e),
    };
    if next != st.focused {
        for e in &outlined {
            if let Ok(mut ec) = commands.get_entity(e) {
                ec.try_remove::<(Outline, PadOutline)>();
            }
        }
        if let Some(e) = next
            && let Ok(mut ec) = commands.get_entity(e)
        {
            ec.try_insert((Outline::new(Val::Px(3.0), Val::Px(1.0), GOLD), PadOutline));
        }
        st.focused = next;
    }
    if pad.just_pressed(GamepadButton::South)
        && let Some(e) = st.focused
        && let Ok((_, _, _, _, mut i)) = buttons.get_mut(e)
    {
        *i = Interaction::Pressed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        world.init_resource::<ButtonInput<KeyCode>>();
        let mut s = Schedule::default();
        s.add_systems(pad_nav);
        s.initialize(&mut world).unwrap();
    }

    #[test]
    fn picks_nearest_ahead() {
        let (a, b, c) = (Entity::from_raw_u32(1).unwrap(), Entity::from_raw_u32(2).unwrap(), Entity::from_raw_u32(3).unwrap());
        let cands = [(a, Vec2::new(100.0, 0.0)), (b, Vec2::new(100.0, 100.0)), (c, Vec2::new(0.0, 100.0))];
        assert_eq!(pick(Vec2::ZERO, Vec2::X, &cands), Some(a));
        assert_eq!(pick(Vec2::ZERO, Vec2::Y, &cands), Some(c));
        assert_eq!(pick(Vec2::ZERO, Vec2::NEG_X, &cands), None);
    }
}
