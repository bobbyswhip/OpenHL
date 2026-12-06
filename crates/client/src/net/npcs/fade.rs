//! NPC bodies never pop on screen: they dither in and out (HL's screen-door fade, the one the
//! region tiers use: vendored bevy_pbr `OpenhlMeshFade`, 0.3 s).
//!
//! - Distance: every look section carries a `VisibilityRange` ending at the draw distance
//!   (`CrowdBudget::draw_m`), so a body dithers away over the last [`RANGE_FADE_M`] metres. The
//!   avatar's own hide / show (`npc_lod`) happens past that, where nothing is drawn.
//! - Appearing (`fade_in_shown`): a look that turns visible for any reason (revealed whole, a piece
//!   re-bound, back under the body cap) fades in from that frame.
//! - Leaving: a body past the cap, and an NPC the server took away (asleep, out of hours, gone
//!   indoors) while it is drawn, fade out first ([`FadeOut`]); then the avatar is hidden or despawned.
//!
//! Ghosts (a translucent material without the dither) are left as they were.
//! `OPENHL_NPC_FADE=0` (or `OPENHL_LOD_FADE_S=0`) turns it all off.

use bevy::{camera::visibility::VisibilityRange, pbr::OpenhlMeshFade, prelude::*};

use super::{LookSection, NpcLookVisual};

/// A body dithers away over this many metres before the draw distance.
pub const RANGE_FADE_M: f32 = 5.0;

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_NPC_FADE").map_or(true, |v| v.trim() != "0")) && fade_s() > 0.0
}

fn fade_s() -> f32 {
    bevy::pbr::openhl_lod_fade_s()
}

/// The range a look section is drawn in at a draw distance of `draw_m`.
pub fn range(draw_m: f32) -> VisibilityRange {
    let end = draw_m.max(2.0);
    VisibilityRange { start_margin: 0.0..0.0, end_margin: (end - RANGE_FADE_M).max(1.0)..end, use_aabb: false }
}

/// Gives every look section its distance range and fade slot; follows the draw distance.
pub(super) fn tag_sections(
    mut commands: Commands,
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    new: Query<Entity, Added<LookSection>>,
    mut all: Query<&mut VisibilityRange, With<LookSection>>,
    mut last: Local<f32>,
) {
    if !on() {
        return;
    }
    let r = super::crowd_budget(knobs.as_deref()).draw_m;
    if r != *last {
        *last = r;
        for mut v in &mut all {
            *v = range(r);
        }
    }
    for e in &new {
        commands.entity(e).try_insert((range(r), OpenhlMeshFade::NONE));
    }
}

/// On an NPC avatar: its drawn body is fading out, then [`Then`] happens.
#[derive(Component)]
pub struct FadeOut {
    then: Then,
    /// `Time::elapsed_secs_f64` at which the fade is over (None: not started yet).
    until: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Then {
    Hide,
    Despawn,
}

impl FadeOut {
    pub fn hide() -> Self {
        Self { then: Then::Hide, until: None }
    }

    pub fn despawn() -> Self {
        Self { then: Then::Despawn, until: None }
    }
}

/// Whether `avatar` has a look on screen right now (worth fading rather than cutting).
pub fn drawn(avatar: Entity, children: &Query<&Children>, looks: &Query<&InheritedVisibility, With<NpcLookVisual>>) -> bool {
    on() && children.get(avatar).is_ok_and(|kids| kids.iter().any(|c| looks.get(c).is_ok_and(|v| v.get())))
}

/// On a look: whether it was visible last frame.
#[derive(Component)]
pub(super) struct WasShown(bool);

/// Fade-ins still to be cleared: (look, the fade written, when it is over).
#[derive(Default)]
pub(super) struct Running(Vec<(Entity, OpenhlMeshFade, f64)>);

fn write(root: Entity, fade: OpenhlMeshFade, children: &Query<&Children>, sections: &mut Query<&mut OpenhlMeshFade, With<LookSection>>, only: Option<OpenhlMeshFade>) {
    for d in children.iter_descendants(root) {
        if let Ok(mut f) = sections.get_mut(d)
            && *f != fade
            && only.is_none_or(|o| *f == o)
        {
            *f = fade;
        }
    }
}

/// A look that turned visible this frame fades in; one that turned hidden gets its fade cleared.
/// Runs after visibility propagation, so the fade is on the frame the look is first drawn.
pub(super) fn fade_in_shown(
    mut commands: Commands,
    time: Res<Time>,
    mut looks: Query<(Entity, &InheritedVisibility, Option<&mut WasShown>), With<NpcLookVisual>>,
    children: Query<&Children>,
    mut sections: Query<&mut OpenhlMeshFade, With<LookSection>>,
    mut running: Local<Running>,
) {
    if !on() {
        return;
    }
    let now = time.elapsed_secs_f64();
    for (look, vis, was) in &mut looks {
        let shown = vis.get();
        let Some(mut was) = was else {
            commands.entity(look).try_insert(WasShown(shown));
            continue;
        };
        if was.0 == shown {
            continue;
        }
        was.0 = shown;
        if shown {
            let fade = OpenhlMeshFade::fade_in(OpenhlMeshFade::start_unit(time.elapsed_secs_wrapped()));
            write(look, fade, &children, &mut sections, None);
            running.0.push((look, fade, now + f64::from(fade_s()) + 0.2));
        } else {
            write(look, OpenhlMeshFade::NONE, &children, &mut sections, None);
        }
    }
    // Finished fade-ins are cleared (a fade's bits are only good for a few seconds).
    running.0.retain(|(look, fade, until)| {
        if now < *until {
            return true;
        }
        write(*look, OpenhlMeshFade::NONE, &children, &mut sections, Some(*fade));
        false
    });
}

/// Runs [`FadeOut`]: dithers the avatar's sections away, then hides or despawns it.
pub(super) fn run_fade_outs(
    mut commands: Commands,
    time: Res<Time>,
    mut fading: Query<(Entity, &mut FadeOut, &mut Visibility)>,
    children: Query<&Children>,
    mut sections: Query<&mut OpenhlMeshFade, With<LookSection>>,
) {
    let now = time.elapsed_secs_f64();
    for (av, mut f, mut vis) in &mut fading {
        match f.until {
            None => {
                let fade = OpenhlMeshFade::fade_out(OpenhlMeshFade::start_unit(time.elapsed_secs_wrapped()));
                write(av, fade, &children, &mut sections, None);
                f.until = Some(now + f64::from(fade_s()) + 0.1);
            }
            Some(until) if now >= until => match f.then {
                // The sections keep their finished fade (fully dithered away) until the look is
                // seen hidden (`fade_in_shown`): cleared now, they would draw for a frame.
                Then::Hide => {
                    *vis = Visibility::Hidden;
                    commands.entity(av).try_remove::<FadeOut>();
                }
                Then::Despawn => commands.entity(av).try_despawn(),
            },
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_dithers_away_before_the_draw_distance() {
        let r = range(40.0);
        assert_eq!(r.end_margin, 35.0..40.0);
        assert!(!r.is_abrupt());
        // A tiny draw distance still gives a real range.
        let r = range(3.0);
        assert!(r.end_margin.start < r.end_margin.end && r.end_margin.start >= 1.0);
    }
}
