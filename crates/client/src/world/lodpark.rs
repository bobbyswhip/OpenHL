//! LOD parking: tier mesh parts far outside their [`VisibilityRange`] leave the ECS's
//! per-frame work.
//!
//! Every LOD of every instance is its own entity (~210k meshes in the Great Hall, ~7k drawn).
//! Bevy walks all of them every frame even though most are out of range: visibility-range
//! masks, frustum culling per view, `reset_view_visibility` / `mark_newly_hidden`, our
//! texture-demand pass and the census. UE keeps one primitive per instance and picks a LOD on
//! the render thread, so out-of-range LODs cost nothing there.
//!
//! Here a part beyond its range by a margin gets Bevy's [`Disabled`]: default queries skip it,
//! so it drops out of all those loops. It comes back (the marker removed) well before it can
//! enter its range again. A parked part is never visible (it is out of range), and its render
//! instance is not queued (it is in no view's visible list), so nothing is drawn stale.
//!
//! Safety rules:
//! - Only root tier parts (`TierMember`, no parent) with a range and an applied material, at
//!   least one pass after the material went on (so `Added<MeshMaterial3d>` swaps, wind and
//!   surfaces, have run).
//! - Systems that address tier parts by entity (`areas::apply_visibility`,
//!   `tier::lod0_residency`) query with `Allow<Disabled>`.
//! - At most [`PARK_PER_PASS`] parks a pass (the first passes after a load park ~100k parts);
//!   unparks are never limited.
//!
//! - Hidden tier parts park too (areas' exterior/interior/swap hides set `Visibility::Hidden`; a
//!   hidden entity is still walked by every view's visibility pass). They unpark the same frame
//!   areas shows them again ([`unpark_shown`], ordered after `areas::apply_visibility`), so a shown
//!   room is never drawn late. Parts without a range park only while hidden.
//!
//! - Parts that would park straight away are spawned parked ([`spawn_parked`], RC24 flight lag):
//!   a tier or stream cell spawns every LOD of every instance, and most far / near LODs used to be
//!   spawned, get their material, and park a pass later (~440k parks per 6-minute broom flight,
//!   each an archetype move plus a render-world add and remove). They now spawn with
//!   [`Disabled`] and get their material when they unpark (`hlmaterial` skips disabled entities;
//!   unparking is at half the margin, ≥ 15 m before their range). `OPENHL_SPAWN_PARKED=0` = old.
//!
//! On by default since render-8 (meshes 210.8k → 73.8k, MAIN 25–28 ms, no holes); `OPENHL_LOD_PARK=0` turns it off.
//! `OPENHL_LOD_PARK_HIDDEN=0` keeps hidden parts out of it (range parking only).

use bevy::{
    camera::visibility::{NoCpuCulling, VisibilityRange},
    ecs::{entity_disabling::Disabled, query::Allow},
    prelude::*,
};

use super::tier::TierMember;
use crate::camera::LocalPlayer;

/// Parks per pass (archetype moves are ~1 µs each).
const PARK_PER_PASS: usize = 4000;
/// Frames between passes (each part is checked every pass).
const PASS_EVERY: u32 = 3;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LOD_PARK").map_or(true, |v| v != "0"))
}

/// Margin beyond a range before a part parks: 30 m or 30 % of the distance, whichever is more
/// (a broom at 40 m/s covers 2 m between passes). Main-thread pass (2026-10-31):
/// `OPENHL_LOD_PARK_MARGIN=<min m>,<fraction>` sets both (default [`MARGIN_DEFAULT`]).
fn margin(d: f32) -> f32 {
    let (min_m, frac) = margin_knobs();
    (d * frac).max(min_m)
}

/// The park margin's (minimum m, fraction of the distance) without `OPENHL_LOD_PARK_MARGIN`.
const MARGIN_DEFAULT: (f32, f32) = (30.0, 0.3);

/// `OPENHL_LOD_PARK_MARGIN` parsed once.
fn margin_knobs() -> (f32, f32) {
    static V: std::sync::OnceLock<(f32, f32)> = std::sync::OnceLock::new();
    *V.get_or_init(|| parse_margin(std::env::var("OPENHL_LOD_PARK_MARGIN").ok().as_deref()))
}

/// `"<min m>,<fraction>"` (either may be left out or invalid: its default stays).
fn parse_margin(v: Option<&str>) -> (f32, f32) {
    let mut it = v.unwrap_or("").split(',').map(|x| x.trim().parse::<f32>().ok().filter(|x| x.is_finite() && *x >= 0.0));
    let min_m = it.next().flatten().unwrap_or(MARGIN_DEFAULT.0);
    let frac = it.next().flatten().unwrap_or(MARGIN_DEFAULT.1);
    (min_m, frac)
}

/// `OPENHL_LOD_PARK_HIDDEN=0`: hidden tier parts are not parked (range only).
fn park_hidden() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LOD_PARK_HIDDEN").map_or(true, |v| v != "0"))
}

/// Whether a part should park: hidden (when enabled), or far outside its range (and not within
/// `lead` m of travel of coming back).
fn should_park(r: Option<&VisibilityRange>, hidden: bool, d: f32, lead: f32) -> bool {
    (hidden && park_hidden()) || r.is_some_and(|r| outside(r, d) && !near_lead(r, d, lead))
}

/// Whether a parked part should come back: shown, and near its range (or unranged), counting
/// `lead` m of travel either way.
fn should_unpark(r: Option<&VisibilityRange>, hidden: bool, d: f32, lead: f32) -> bool {
    !(hidden && park_hidden()) && r.is_none_or(|r| near_lead(r, d, lead))
}

/// RC27 (owner: castle roofs blink out while flying): the unpark band (half the park margin,
/// ≥ 15 m) is crossed in ~0.25 s at broom turbo, about what a park pass (every 3 frames) plus the
/// material frame of a spawned-parked part takes on a 60 ms flight frame, so the incoming LOD could
/// still be parked when the outgoing one's range ended. The band now also leads by
/// [`UNPARK_LEAD_S`] of the camera's speed.
const UNPARK_LEAD_S: f32 = 0.75;
/// Cap on that lead (m): teleports and cuts are not speeds.
const UNPARK_LEAD_MAX_M: f32 = 60.0;

/// [`near`] anywhere within `lead` m of `d`.
fn near_lead(r: &VisibilityRange, d: f32, lead: f32) -> bool {
    near(r, d) || {
        let (lo, hi) = ((d - lead).max(0.0), d + lead);
        let start = r.start_margin.start - 0.5 * margin(r.start_margin.start);
        let end = r.end_margin.end + 0.5 * margin(r.end_margin.end);
        lo <= end && hi >= start
    }
}

/// Whether a part at distance `d` is far enough outside `r` to park.
fn outside(r: &VisibilityRange, d: f32) -> bool {
    d < r.start_margin.start - margin(r.start_margin.start) || d > r.end_margin.end + margin(r.end_margin.end)
}

/// Unpark sooner than park (hysteresis: half the margin).
fn near(r: &VisibilityRange, d: f32) -> bool {
    d >= r.start_margin.start - 0.5 * margin(r.start_margin.start) && d <= r.end_margin.end + 0.5 * margin(r.end_margin.end)
}

#[derive(Resource, Default)]
pub struct LodParkStats {
    pub parked: usize,
    pub parks: u64,
    pub unparks: u64,
    /// Parts spawned already parked ([`spawn_parked`]).
    pub spawned_parked: u64,
}

/// Where parking measures from (last pass): camera, player, the transit arrival point behind a
/// curtain. `None` until the first pass, or with parking off.
#[derive(Resource, Default, Clone, Copy)]
pub struct ParkFocus {
    cam: Option<Vec3>,
    player: Option<Vec3>,
    arrival: Option<Vec3>,
    /// Behind a transition's curtain: nothing parks.
    covered: bool,
    /// Unpark lead (m) from the camera's speed ([`UNPARK_LEAD_S`]).
    lead: f32,
}

impl ParkFocus {
    fn dist(&self, p: Vec3) -> Option<f32> {
        let cam = self.cam?;
        let d = self.player.map_or(p.distance(cam), |pl| p.distance(cam).min(p.distance(pl)));
        Some(self.arrival.map_or(d, |a| d.min(p.distance(a))))
    }

    /// Distance (m) from `p` to the nearest of camera / player / arrival point, less the
    /// camera-speed lead; `None` before the first pass or behind a transition curtain without an
    /// arrival point. Used by `tier`'s far-collider deferral (RC48 RAM work).
    pub(crate) fn near_dist(&self, p: Vec3) -> Option<f32> {
        if self.covered && self.arrival.is_none() {
            return None;
        }
        self.dist(p).map(|d| (d - self.lead).max(0.0))
    }

    #[cfg(test)]
    pub(crate) fn at(cam: Vec3) -> Self {
        Self { cam: Some(cam), ..Default::default() }
    }
}

/// `OPENHL_SPAWN_PARKED=0`: spawn every tier part live and let the next pass park it (old).
fn spawn_parked_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPAWN_PARKED").map_or(true, |v| v != "0"))
}

/// Whether a ranged tier part about to spawn at `pos` would park at once (far outside its range
/// by the park margin): it is then spawned with [`Disabled`]. Never for unranged or GPU-culled
/// parts (never parked by range), and never behind a curtain.
pub fn spawn_parked(focus: &ParkFocus, range: Option<&VisibilityRange>, pos: Vec3, gpu_cull: bool) -> bool {
    if gpu_cull || focus.covered || !enabled() || !spawn_parked_enabled() {
        return false;
    }
    let (Some(r), Some(d)) = (range, focus.dist(pos)) else { return false };
    outside(r, d) && !near_lead(r, d, focus.lead)
}

type PartQuery<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static GlobalTransform, Option<&'static VisibilityRange>, &'static Visibility, Has<Disabled>, Option<Ref<'static, crate::hlmaterial::HlApplied>>),
    (With<TierMember>, Without<ChildOf>, Without<NoCpuCulling>, Allow<Disabled>),
>;

/// One thread's scan result: to park, to unpark, still parked, and (census) live ranged parts
/// outside their range (walked by every view's visibility pass, never drawn).
type ScanOut = (Vec<Entity>, Vec<Entity>, usize, usize);

#[allow(clippy::too_many_arguments)]
pub fn park_lods(
    mut commands: Commands,
    // One ParamSet: the scan reads `Visibility`, the unpark pass writes it (B0001 otherwise —
    // testqueue 2026-10-03: every session panicked at startup).
    mut q: ParamSet<(PartQuery, Query<&mut Visibility, (With<TierMember>, Allow<Disabled>)>)>,
    cams: Query<&GlobalTransform, (With<Camera3d>, Without<TierMember>)>,
    players: Query<&GlobalTransform, (With<LocalPlayer>, Without<TierMember>)>,
    mut stats: ResMut<LodParkStats>,
    mut view_vis: TouchQuery,
    over: Option<Res<super::stream::StreamOverride>>,
    mut focus: ResMut<ParkFocus>,
    mut frame: Local<u32>,
    mut last_cam: Local<Option<Vec3>>,
    // RC27: (last pass time, smoothed camera speed m/s) for the unpark lead.
    mut speed: Local<(f32, f32)>,
    mut log_at: Local<f32>,
    mut acc: Local<bevy::utils::Parallel<ScanOut>>,
    time: Res<Time<Real>>,
) {
    if !enabled() {
        return;
    }
    let Some(cam) = cams.iter().next().map(|c| c.translation()) else { return };
    // The streaming focus can be the player rather than the camera: use the nearer.
    let player = players.iter().next().map(|p| p.translation());
    *frame = frame.wrapping_add(1);
    let jumped = last_cam.is_none_or(|c| c.distance(cam) > 20.0);
    if !jumped && !frame.is_multiple_of(PASS_EVERY) {
        return;
    }
    // The camera's speed since the last pass (a jump is not a speed), smoothed.
    let now = time.elapsed_secs();
    let dt = now - speed.0;
    let v = match *last_cam {
        Some(c) if !jumped && dt > 1e-3 => c.distance(cam) / dt,
        _ => 0.0,
    };
    *speed = (now, if jumped { speed.1 } else { speed.1 + (v - speed.1) * 0.5 });
    let lead = (speed.1 * UNPARK_LEAD_S).min(UNPARK_LEAD_MAX_M);
    *last_cam = Some(cam);
    // Behind a curtain the arrival point counts too (unparks around it before the reveal).
    let arrival = over.as_ref().filter(|o| o.covered).and_then(|o| o.focus);
    *focus = ParkFocus { cam: Some(cam), player, arrival, covered: over.as_ref().is_some_and(|o| o.covered), lead };
    let dist = |p: Vec3| {
        let d = player.map_or(p.distance(cam), |pl| p.distance(cam).min(p.distance(pl)));
        arrival.map_or(d, |a| d.min(p.distance(a)))
    };
    // Parallel scan (200k parts); only the changes come back.
    q.p0().par_iter().for_each_init(
        || acc.borrow_local_mut(),
        |local, (e, tf, r, v, disabled, applied)| {
            let hidden = *v == Visibility::Hidden;
            // Unranged, shown parts: nothing to do (the common case is cheap).
            if r.is_none() && !hidden && !disabled {
                return;
            }
            let d = dist(tf.translation());
            if disabled {
                if should_unpark(r, hidden, d, lead) {
                    local.1.push(e);
                } else {
                    local.2 += 1;
                }
            } else {
                if applied.is_some_and(|a| !a.is_added()) && should_park(r, hidden, d, lead) {
                    local.0.push(e);
                }
                if r.is_some_and(|r| d < r.start_margin.start || d > r.end_margin.end) {
                    local.3 += 1;
                }
            }
        },
    );
    let mut parked = 0usize;
    let mut to_park = vec![];
    let mut to_unpark = vec![];
    let mut live_out = 0usize;
    for (p, u, n, o) in acc.iter_mut() {
        to_park.append(p);
        to_unpark.append(u);
        parked += std::mem::take(n);
        live_out += std::mem::take(o);
    }
    let mut vis = q.p1();
    for e in to_unpark {
        commands.entity(e).remove::<Disabled>();
        // Visibility propagation skipped it while parked: recompute.
        if let Ok(mut v) = vis.get_mut(e) {
            v.set_changed();
        }
        touch_render_instance(&mut view_vis, e);
        stats.unparks += 1;
    }
    // Behind a transition's curtain nothing parks (the arrival view must be complete).
    let park_cap = if over.as_ref().is_some_and(|o| o.covered) { 0 } else { PARK_PER_PASS };
    for e in to_park.into_iter().take(park_cap) {
        commands.entity(e).insert(Disabled);
        parked += 1;
        stats.parks += 1;
    }
    stats.parked = parked;
    // Every 5 s (was 30): transit reads unparks against its reveal times (transit-13 jump 7).
    if now - *log_at > 5.0 {
        *log_at = now;
        info!("lodpark: {parked} tier part(s) parked ({} parks, {} unparks so far; {} spawned parked) | {live_out} live out of range", stats.parks, stats.unparks, stats.spawned_parked);
    }
}

type ShownQuery<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static GlobalTransform, Option<&'static VisibilityRange>, &'static Visibility),
    (With<TierMember>, With<Disabled>, Changed<Visibility>, Allow<Disabled>),
>;

/// Parked parts that `areas::apply_visibility` just showed come back this frame (not at the next
/// pass), unless they are out of range anyway.
pub fn unpark_shown(
    mut commands: Commands,
    shown: ShownQuery,
    cams: Query<&GlobalTransform, (With<Camera3d>, Without<TierMember>)>,
    players: Query<&GlobalTransform, (With<LocalPlayer>, Without<TierMember>)>,
    mut stats: ResMut<LodParkStats>,
    mut view_vis: TouchQuery,
    focus: Res<ParkFocus>,
) {
    if !enabled() || !park_hidden() {
        return;
    }
    let Some(cam) = cams.iter().next().map(|c| c.translation()) else { return };
    let player = players.iter().next().map(|p| p.translation());
    for (e, tf, r, v) in &shown {
        let p = tf.translation();
        let d = player.map_or(p.distance(cam), |pl| p.distance(cam).min(p.distance(pl)));
        if should_unpark(r, *v == Visibility::Hidden, d, focus.lead) {
            commands.entity(e).remove::<Disabled>();
            touch_render_instance(&mut view_vis, e);
            stats.unparks += 1;
        }
    }
}

/// An unparked part re-extracts its render instance (t11a1 flicker hunt). While parked, Bevy's
/// mesh extraction skips it: re-extract requests (a material whose bind-group slot moved, slab
/// compaction) are dropped for Disabled entities, so it would come back with a stale
/// `MaterialBindingId` / mesh offsets. `Changed<ViewVisibility>` is in Bevy's extraction filter.
///
/// rc172-castle (owner: "a lot of the interior is not rendering, I can see through some floors"): its
/// `Mesh3d` is touched too, so the renderer specializes, extracts and queues it again. A part that
/// parked while hidden (a room left behind) could come back shown, unparked and in range in the ECS and
/// still never be drawn: after a walk out of the castle's Central Hall and back, parts of the Viaduct
/// Entrance floor and stairwell stayed undrawn. Which render-world record the hidden park leaves stale
/// is not pinned down (`OPENHL_LOD_PARK_HIDDEN=0` avoids it; stock Bevy re-specialized every entity on
/// each material change, which the vendored `OPENHL_MAT_KEYCHECK` skips for texture swaps, and is the
/// likely reason nothing else brought such a part back). `OPENHL_UNPARK_RESPECIALIZE=0` = old behaviour.
fn touch_render_instance(view_vis: &mut TouchQuery, e: Entity) {
    if let Ok((mut v, mesh)) = view_vis.get_mut(e) {
        v.set_changed();
        if let Some(mut mesh) = mesh.filter(|_| unpark_respecialize()) {
            mesh.set_changed();
        }
    }
}

/// The render-instance touch of an unparked part ([`touch_render_instance`]).
type TouchQuery<'w, 's> = Query<'w, 's, (&'static mut ViewVisibility, Option<&'static mut Mesh3d>), (With<TierMember>, Allow<Disabled>)>;

/// `OPENHL_UNPARK_RESPECIALIZE=0`: an unparked part's `Mesh3d` is not touched (see [`touch_render_instance`]).
fn unpark_respecialize() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_UNPARK_RESPECIALIZE").map_or(true, |v| v != "0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis() {
        let r = VisibilityRange { start_margin: 95.0..105.0, end_margin: 190.0..210.0, use_aabb: false };
        // Inside the range: neither parks nor counts as far.
        assert!(!outside(&r, 150.0) && near(&r, 150.0));
        // Just past the end: not parked, and close enough to unpark.
        assert!(!outside(&r, 230.0) && near(&r, 230.0));
        // The band between (end + margin/2, end + margin]: a part keeps its state.
        assert!(!outside(&r, 260.0) && !near(&r, 260.0));
        // Far past: parked; unparks only once back within half the margin.
        assert!(outside(&r, 300.0) && !near(&r, 300.0));
        // LOD0 (start 0): never parks for being too close.
        let r0 = VisibilityRange { start_margin: 0.0..0.0, end_margin: 40.0..44.0, use_aabb: false };
        assert!(!outside(&r0, 0.0));
        // Hidden parts park whatever their range; unranged parts only while hidden.
        assert!(should_park(Some(&r), true, 150.0, 0.0) && should_park(None, true, 0.0, 0.0));
        assert!(!should_park(None, false, 1.0e6, 0.0));
        assert!(!should_unpark(None, true, 0.0, 0.0) && should_unpark(None, false, 1.0e6, 0.0));
        assert!(should_unpark(Some(&r), false, 150.0, 0.0) && !should_unpark(Some(&r), false, 300.0, 0.0));
        // RC27: moving fast, a part within the speed lead of its range unparks (and does not park).
        assert!(should_unpark(Some(&r), false, 280.0, 50.0) && !should_park(Some(&r), false, 280.0, 50.0));
        assert!(should_park(Some(&r), false, 400.0, 50.0) && !should_unpark(Some(&r), false, 400.0, 50.0));
    }

    #[test]
    fn margin_knob_parses() {
        assert_eq!(parse_margin(None), MARGIN_DEFAULT);
        assert_eq!(parse_margin(Some("12,0.15")), (12.0, 0.15));
        assert_eq!(parse_margin(Some("12")), (12.0, MARGIN_DEFAULT.1));
        assert_eq!(parse_margin(Some("x,-1")), MARGIN_DEFAULT);
    }

    #[test]
    fn spawn_parked_only_far_outside_a_range() {
        let r = VisibilityRange { start_margin: 95.0..105.0, end_margin: 190.0..210.0, use_aabb: false };
        let f = ParkFocus { cam: Some(Vec3::ZERO), player: None, arrival: None, covered: false, lead: 0.0 };
        if !enabled() || !spawn_parked_enabled() {
            return;
        }
        // Too near for this LOD (start 95 - 30 m margin), or far past its end.
        assert!(spawn_parked(&f, Some(&r), Vec3::new(50.0, 0.0, 0.0), false));
        assert!(spawn_parked(&f, Some(&r), Vec3::new(400.0, 0.0, 0.0), false));
        // In (or near) range, unranged, GPU-culled, no focus yet, behind a curtain: live.
        assert!(!spawn_parked(&f, Some(&r), Vec3::new(150.0, 0.0, 0.0), false));
        assert!(!spawn_parked(&f, Some(&r), Vec3::new(230.0, 0.0, 0.0), false));
        assert!(!spawn_parked(&f, None, Vec3::new(1.0e5, 0.0, 0.0), false));
        assert!(!spawn_parked(&f, Some(&r), Vec3::new(400.0, 0.0, 0.0), true));
        assert!(!spawn_parked(&ParkFocus::default(), Some(&r), Vec3::new(400.0, 0.0, 0.0), false));
        assert!(!spawn_parked(&ParkFocus { covered: true, ..f }, Some(&r), Vec3::new(400.0, 0.0, 0.0), false));
        // The player (or the arrival point) near the part keeps it live.
        assert!(!spawn_parked(&ParkFocus { player: Some(Vec3::new(150.0, 0.0, 0.0)), ..f }, Some(&r), Vec3::new(400.0, 0.0, 0.0), false));
    }

    /// A part spawned parked (no material yet) unparks when the camera nears its range, and
    /// is not parked again before its material went on.
    #[test]
    fn spawned_parked_part_unparks_without_material() {
        if !enabled() {
            return;
        }
        let mut world = World::new();
        world.init_resource::<LodParkStats>();
        world.init_resource::<ParkFocus>();
        world.init_resource::<Time<Real>>();
        world.spawn((Camera3d::default(), GlobalTransform::default()));
        let r = VisibilityRange { start_margin: 0.0..0.0, end_margin: 190.0..210.0, use_aabb: false };
        let far = world.spawn((TierMember(super::super::tier::TierId(1)), GlobalTransform::from_xyz(1000.0, 0.0, 0.0), r.clone(), Visibility::default(), Disabled)).id();
        let near = world.spawn((TierMember(super::super::tier::TierId(1)), GlobalTransform::from_xyz(100.0, 0.0, 0.0), r, Visibility::default(), Disabled)).id();
        let mut schedule = Schedule::default();
        schedule.add_systems(park_lods);
        schedule.run(&mut world);
        assert!(world.entity(far).contains::<Disabled>());
        assert!(!world.entity(near).contains::<Disabled>());
        // Live without a material: never parked (even out of range) until it has one.
        world.entity_mut(near).insert(GlobalTransform::from_xyz(1000.0, 0.0, 0.0));
        // Passes run every PASS_EVERY frames.
        for _ in 0..PASS_EVERY {
            schedule.run(&mut world);
        }
        assert!(!world.entity(near).contains::<Disabled>());
    }

    /// Both systems initialise without a query access conflict (B0001 panicked every session).
    #[test]
    fn systems_have_no_access_conflict() {
        let mut world = World::new();
        world.init_resource::<LodParkStats>();
        world.init_resource::<ParkFocus>();
        world.init_resource::<Time<Real>>();
        let mut schedule = Schedule::default();
        schedule.add_systems((unpark_shown, park_lods).chain());
        schedule.initialize(&mut world).expect("lodpark systems initialise");
        schedule.run(&mut world);
    }

    /// RC48 RAM: the far-collider deferral measures from the nearest focus, less the speed lead,
    /// and defers nothing before the first pass or behind a curtain without an arrival point.
    #[test]
    fn near_dist_for_collider_deferral() {
        let f = ParkFocus { cam: Some(Vec3::ZERO), player: Some(Vec3::new(100.0, 0.0, 0.0)), arrival: None, covered: false, lead: 10.0 };
        assert_eq!(f.near_dist(Vec3::new(150.0, 0.0, 0.0)), Some(40.0));
        assert_eq!(f.near_dist(Vec3::new(5.0, 0.0, 0.0)), Some(0.0));
        assert_eq!(ParkFocus::default().near_dist(Vec3::ZERO), None);
        assert_eq!(ParkFocus { covered: true, ..f }.near_dist(Vec3::ZERO), None);
        let a = ParkFocus { covered: true, arrival: Some(Vec3::new(0.0, 0.0, 500.0)), ..f };
        assert_eq!(a.near_dist(Vec3::new(0.0, 0.0, 520.0)), Some(10.0));
        assert_eq!(ParkFocus::at(Vec3::ZERO).near_dist(Vec3::new(0.0, 3.0, 4.0)), Some(5.0));
    }

    /// rc172-castle: a part unparked (shown again, or back near its range) has its `Mesh3d` marked
    /// changed, so the renderer specializes and queues it again (see `touch_render_instance`).
    #[test]
    fn unparked_part_is_respecialized() {
        if !enabled() || !unpark_respecialize() {
            return;
        }
        let mut world = World::new();
        world.init_resource::<LodParkStats>();
        world.init_resource::<ParkFocus>();
        world.init_resource::<Time<Real>>();
        world.spawn((Camera3d::default(), GlobalTransform::default()));
        let r = VisibilityRange { start_margin: 0.0..0.0, end_margin: 190.0..210.0, use_aabb: false };
        let e = world
            .spawn((TierMember(super::super::tier::TierId(1)), GlobalTransform::from_xyz(100.0, 0.0, 0.0), r, Visibility::default(), ViewVisibility::default(), Mesh3d::default(), Disabled))
            .id();
        let before = world.change_tick();
        world.increment_change_tick();
        let mut schedule = Schedule::default();
        schedule.add_systems(park_lods);
        schedule.run(&mut world);
        assert!(!world.entity(e).contains::<Disabled>(), "near its range: unparked");
        assert!(world.entity(e).get_ref::<Mesh3d>().unwrap().last_changed().is_newer_than(before, world.change_tick()), "Mesh3d touched");
    }
}
