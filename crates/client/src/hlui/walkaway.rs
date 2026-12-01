//! UI-fix pass (RC59 gate item 4): the economy windows close when you leave them, as HL's own vendor
//! screen ends when its conversation does. The RC59 gate saw the Exchange stay open through two
//! teleports, the post office and the Plaza, covering the quest HUD ("What next?").
//!
//! A window counts as open from the frame it opens; where the player stood then is its anchor. It
//! closes when the player is more than [`WALK_AWAY_M`] from the anchor (walking off, `/tp`, Floo,
//! a transit, the Hospital Wing respawn: every one of those moves the body) or is knocked out.
//! Windows: the shop / stall / Gringotts screen (`vendor`), the Exchange, the Owl Post, the Loom,
//! the house project, a trade (cancelled on the server, as `Esc` does) and a letter being written.
//! `Esc` already closes each one in its own module.
//!
//! Escape: `OPENHL_ECON_WALKAWAY_CLOSE=0` (windows stay open until `Esc`, as in RC59).

use bevy::prelude::*;
use shared::trade::{Command, TradeRequest};

use super::{exchange::ExchangeView, loom::CraftsView, owlpost::MailView, project::HlProjectUi, trade::LetterDraft, trade::TradeView, vendor::HlVendorUi};
use crate::camera::{InputBlocked, LocalPlayer};

/// Farther than this (m) from where a window opened closes it: past the shopkeeper's E range
/// (`vendor::INTERACT_M`, 6 m) and the trade range, so a step back at the counter keeps it.
pub const WALK_AWAY_M: f32 = 8.0;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_ECON_WALKAWAY_CLOSE"))
}

/// Where the player stood when the first open window opened.
#[derive(Resource, Default)]
pub struct EconAnchor(pub Option<Vec3>);

pub fn register(app: &mut App) {
    if !enabled() {
        return;
    }
    app.init_resource::<EconAnchor>()
        .init_resource::<HlVendorUi>()
        .init_resource::<ExchangeView>()
        .init_resource::<MailView>()
        .init_resource::<CraftsView>()
        .init_resource::<HlProjectUi>()
        .init_resource::<TradeView>()
        .init_resource::<LetterDraft>()
        .init_resource::<InputBlocked>()
        .add_systems(Update, close_on_leave.in_set(crate::net::NetSet));
}

/// Why the open windows close now (`None`: they stay).
pub fn leave_reason(anchor: Vec3, here: Vec3, knocked_out: bool) -> Option<&'static str> {
    if knocked_out {
        Some("knocked out")
    } else if anchor.distance(here) > WALK_AWAY_M {
        Some("walked away")
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn close_on_leave(
    me: Query<(&GlobalTransform, Option<&shared::combat::CombatState>), With<LocalPlayer>>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    mut anchor: ResMut<EconAnchor>,
    mut vendor: ResMut<HlVendorUi>,
    mut exchange: ResMut<ExchangeView>,
    mut mail: ResMut<MailView>,
    mut loom: ResMut<CraftsView>,
    mut project: ResMut<HlProjectUi>,
    trade: Res<TradeView>,
    mut draft: ResMut<LetterDraft>,
    mut blocked: ResMut<InputBlocked>,
) {
    let any = vendor.open || exchange.open || mail.open || loom.open || project.open || trade.open() || draft.to.is_some();
    // No body (uipreview, the loading screen): nothing to leave.
    let Ok((gt, st)) = me.single() else {
        anchor.0 = None;
        return;
    };
    let here = gt.translation();
    if !any {
        anchor.0 = None;
        return;
    }
    let at = *anchor.0.get_or_insert(here);
    let tick = timeline.map_or(0, |t| t.tick().0);
    let Some(why) = leave_reason(at, here, st.is_some_and(|s| s.knocked_out(tick))) else { return };
    info!("hlui: economy window closed ({why}, {:.1} m from where it opened)", at.distance(here));
    anchor.0 = None;
    if vendor.open {
        vendor.open = false;
        // The vendor screen sets the block directly; the others clear it as they see themselves close.
        blocked.0 = false;
    }
    if project.open {
        project.open = false;
        blocked.0 = false;
    }
    exchange.open = false;
    mail.open = false;
    loom.open = false;
    if draft.to.is_some() {
        *draft = LetterDraft::default();
    }
    if trade.open() {
        super::trade::push(Command::Trade(TradeRequest::Cancel));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_rules() {
        let a = Vec3::new(10.0, 0.0, 10.0);
        assert_eq!(leave_reason(a, a + Vec3::X * 5.0, false), None, "a step back at the counter");
        assert_eq!(leave_reason(a, a + Vec3::X * 8.5, false), Some("walked away"));
        assert_eq!(leave_reason(a, Vec3::new(-300.0, 40.0, 900.0), false), Some("walked away"), "a teleport");
        assert_eq!(leave_reason(a, a, true), Some("knocked out"));
    }

    /// The system initialises and runs in a World: an Exchange opened at the counter closes once the
    /// body is teleported away, and a window opened with no body stays.
    #[test]
    fn closes_after_a_teleport() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        register(&mut app);
        app.world_mut().resource_mut::<ExchangeView>().open = true;
        app.update();
        assert!(app.world().resource::<ExchangeView>().open, "no body: stays");
        let me = app.world_mut().spawn((LocalPlayer, GlobalTransform::from_translation(Vec3::new(1.0, 0.0, 1.0)))).id();
        app.update();
        app.world_mut().entity_mut(me).insert(GlobalTransform::from_translation(Vec3::new(3.0, 0.0, 1.0)));
        app.update();
        assert!(app.world().resource::<ExchangeView>().open, "2 m: stays");
        app.world_mut().resource_mut::<HlVendorUi>().open = true;
        app.world_mut().resource_mut::<InputBlocked>().0 = true;
        app.world_mut().entity_mut(me).insert(GlobalTransform::from_translation(Vec3::new(-250.0, 30.0, 700.0)));
        app.update();
        assert!(!app.world().resource::<ExchangeView>().open);
        assert!(!app.world().resource::<HlVendorUi>().open);
        assert!(!app.world().resource::<InputBlocked>().0);
        assert!(app.world().resource::<EconAnchor>().0.is_none());
    }
}
