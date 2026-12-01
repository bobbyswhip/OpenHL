//! Stream G (2026-10-21): restyling in play, on top of the M4 character creator (`appearance::creator`)
//! and HL's shopkeepers. Nothing here edits looks itself; it opens the existing creator at a venue.
//!
//! - **Madame Snelling's salon**: HL's `CalliopeSnelling` (scheduled at the salon counter all day) gets
//!   HL's `UI_BP_InteractButton` prompt; `E` opens the creator on the body tabs ([`Venue::Salon`]).
//! - **Ollivanders**: Gerbold Ollivander's shop screen (now stocked with HL's wand-handle recipes) takes
//!   `W` to open the creator on the Wand tab ([`Venue::Ollivanders`]).
//! - **Owned things follow the server**: the broom, its upgrade tier and the wand handle change on the
//!   server (bought, used from the bag, or held back as not owned), so the local look takes the
//!   server's values for them whenever the creator isn't editing them; otherwise `send_appearance`
//!   would send the old ones straight back.
//!
//! The server enforces the same venues (`server::wardrobe`). `OPENHL_SALON_ONLY=0`: F12 edits
//! everything anywhere again (and the prompts still work).

use bevy::prelude::*;
use shared::{ambient::NpcKind, appearance::Appearance, net::Npc};

use crate::{
    appearance::{
        AvatarVisual, LocalAppearance,
        creator::{CreatorState, Venue, WAND_TAB, open_at},
    },
    camera::{InputBlocked, LocalPlayer},
    hlui::vendor::HlVendorUi,
};

/// HL's salon owner (`Schedule_Overland`: `HM_SalonVendor` all day).
pub const SALON_NPC: &str = "CalliopeSnelling";
/// Ollivanders' shopkeeper (`VendorStocks`).
pub const WANDMAKER: &str = "GerboldOllivander";
/// Prompt range (the server allows `wardrobe.SALON_M` from the counter).
const INTERACT_M: f32 = 5.0;

pub struct RestylePlugin;

impl Plugin for RestylePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<NearSalon>().add_systems(Update, (salon_prompt, salon_key, wandmaker_key, follow_server_wardrobe).chain().in_set(crate::net::NetSet));
    }
}

/// The salon owner in prompt range, if any.
#[derive(Resource, Default)]
struct NearSalon(Option<Entity>);

fn salon_prompt(mut commands: Commands, local: Query<&GlobalTransform, With<LocalPlayer>>, npcs: Query<(Entity, &GlobalTransform, &Npc)>, mut near: ResMut<NearSalon>) {
    let Ok(me) = local.single() else { return };
    let feet = me.translation();
    let found = npcs.iter().find(|(_, at, npc)| npc.character == SALON_NPC && npc.kind != NpcKind::Ghost && at.translation().distance(feet) <= INTERACT_M).map(|(e, ..)| e);
    if near.0 == found {
        return;
    }
    if let Some(prev) = near.0
        && let Ok(mut ec) = commands.get_entity(prev)
    {
        ec.try_remove::<crate::hlui::world::HlWorldWidget>();
    }
    if let Some(e) = found
        && crate::hlui::enabled()
    {
        commands.entity(e).try_insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * crate::hlui::combat::PLATE_LIFT).text("DisplayText", "Restyle at Madame Snelling's".to_owned()));
    }
    near.0 = found;
}

fn salon_key(keys: Res<ButtonInput<KeyCode>>, near: Res<NearSalon>, blocked: Option<Res<InputBlocked>>, creator: Option<ResMut<CreatorState>>) {
    let (Some(mut st), true) = (creator, keys.just_pressed(KeyCode::KeyE)) else { return };
    if near.0.is_none() || st.open || blocked.is_some_and(|b| b.0) {
        return;
    }
    info!("restyle: the salon opens the creator");
    open_at(&mut st, Venue::Salon);
}

fn wandmaker_key(keys: Res<ButtonInput<KeyCode>>, mut vendor: ResMut<HlVendorUi>, mut blocked: ResMut<InputBlocked>, creator: Option<ResMut<CreatorState>>) {
    let Some(mut st) = creator else { return };
    if !keys.just_pressed(KeyCode::KeyW) || !vendor.open || vendor.vendor.as_deref() != Some(WANDMAKER) {
        return;
    }
    vendor.open = false;
    blocked.0 = false;
    info!("restyle: Ollivanders opens the wand creator");
    open_at(&mut st, Venue::Ollivanders);
}

/// The server's broom / tier (and, outside the wand tab, the wand) into the local look and the
/// local visual (which the creator otherwise owns).
fn follow_server_wardrobe(
    st: Option<Res<CreatorState>>,
    local: Option<ResMut<LocalAppearance>>,
    mut visuals: Query<(&ChildOf, &mut Appearance), (With<crate::play::PlayerVisual>, With<AvatarVisual>)>,
    bodies: Query<Ref<Appearance>, Without<AvatarVisual>>,
) {
    let Some(mut local) = local else { return };
    let editing_wand = st.as_ref().is_some_and(|s| s.open && s.tab == WAND_TAB);
    for (parent, mut shown) in &mut visuals {
        let Ok(server) = bodies.get(parent.parent()) else { continue };
        if !server.is_changed() || *server == Appearance::default() {
            continue;
        }
        let take = |a: &mut Appearance| {
            a.broom = server.broom;
            a.broom_tier = server.broom_tier;
            if !editing_wand {
                a.wand = server.wand;
            }
        };
        let mut want = local.0.clone();
        take(&mut want);
        if want != local.0 {
            info!("restyle: the local look takes the server's broom {} / tier {} / wand {}", want.broom, want.broom_tier, want.wand.style_row());
            local.0 = want;
        }
        let mut v = shown.clone();
        take(&mut v);
        if v != *shown {
            *shown = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restyle_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((salon_prompt, salon_key, wandmaker_key, follow_server_wardrobe).chain());
        schedule.initialize(&mut world).expect("restyle systems initialise");
    }
}
