//! Traversal polish, client side (docs/design/M3b-movement-modes.md "As built — traversal
//! polish"): the cosmetic bits that aren't simulation.
//!
//! - **Door push:** when a door next to the local player starts to swing open
//!   (`objects::behave::DoorPush`), the local character plays HL's partial-body push,
//!   `Hu_Door_Push_Open_{Lft,Rht}` (the `door_push_l` / `door_push_r` overlays of
//!   `assets/animsets/biped.ron`, upper body only so the legs keep walking). Doors are opened
//!   client-side by the local focus only, so other players' pushes aren't shown.

use bevy::prelude::*;
use shared::{Locomotion, flight::MoveMode};

use crate::{
    anim::{AnimOverlay, AnimSet},
    camera::LocalPlayer,
    objects::behave::DoorPush,
};

/// Plays the push overlay on the local character (on foot only: a rider doesn't push doors).
pub fn door_push(
    mut commands: Commands,
    mut pushes: MessageReader<DoorPush>,
    player: Query<(Entity, &Locomotion), With<LocalPlayer>>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
) {
    let Some(push) = pushes.read().last().copied() else { return };
    let Ok((me, loco)) = player.single() else { return };
    if loco.mode != MoveMode::Ground || !loco.grounded {
        return;
    }
    let Some(anim) = std::iter::once(me).chain(children.iter_descendants(me)).find(|d| sets.contains(*d)) else { return };
    let name = if push.right_hand { "door_push_r" } else { "door_push_l" };
    match overlays.get_mut(anim) {
        Ok(mut o) => o.play = Some(name.to_owned()),
        Err(_) => {
            commands.entity(anim).insert(AnimOverlay { play: Some(name.to_owned()), hold: None });
        }
    }
}
