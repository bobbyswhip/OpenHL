//! Combat feel (docs/design/combat-feel.md): HL-style targeting and the incoming-attack read,
//! as **data** — the widgets that draw them (lock-on reticle, telegraph icon) belong to the
//! authenticity pass (docs/design/authenticity-audit.md), which reads [`LockOn`] and
//! [`Threats`] and draws HL's own `UI_BP_AimLock_Reticule` / `MI_UI_LockOnReticle` art.
//!
//! - **Auto-target** (HL): a cast with nothing under the crosshair goes to the best target in a
//!   25° cone around the view (nearest to the centre, then nearest), and that target becomes
//!   the **soft lock** for [`SOFT_LOCK_SECS`] (refreshed by every cast at it).
//! - **Lock** (HL's lock-on mode, middle mouse): keeps the target until toggled off, it dies,
//!   leaves 40 m or stealths; **Tab** cycles to the next target clockwise around the view.
//!   On an enemy the camera eases toward it (HL's `BP_LookAt_LockOnLoose`); on a player it
//!   doesn't: players are players, so a lock is just aim (no camera pull, no boss bar, no music).
//! - **Threats**: every remote bolt that will reach us within [`THREAT_SECS`], with whether
//!   Protego can stop it (HL's blockable / unblockable warning colours).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use avian3d::prelude::*;
use bevy::prelude::*;
use shared::combat::{CombatState, PlayerId, Projectile, Spell};

use super::{RemoteView, RenderTick};
use crate::camera::{InputSource, LocalPlayer, OrbitCam};

/// HL's auto-target cone half-angle (degrees) and reach (m).
pub const AUTO_TARGET_DEG: f32 = 25.0;
pub const AUTO_TARGET_RANGE: f32 = 35.0;
/// A lock lets go beyond this.
pub const LOCK_RANGE: f32 = 40.0;
/// How long an auto-target stays the soft lock after the last cast at it.
pub const SOFT_LOCK_SECS: f32 = 2.5;
/// Bolts arriving within this long are threats.
pub const THREAT_SECS: f32 = 1.0;

/// The current target (data for the targeting widgets and for aiming casts).
#[derive(Resource, Default, Debug, Clone)]
pub struct LockOn {
    /// The target's replicated body entity (carries [`RemoteView`]).
    pub target: Option<Entity>,
    /// Its [`PlayerId`] (creatures have one too).
    pub id: Option<u64>,
    /// Locked with the lock-on button (else a soft lock from auto-target).
    pub hard: bool,
    /// Real-time seconds the soft lock lasts until.
    pub soft_until: f32,
    /// A player (not a creature): no camera pull, minimal registration.
    pub is_player: bool,
    /// Where to aim / draw the reticle this frame (chest height), world space.
    pub point: Option<Vec3>,
}

impl LockOn {
    pub fn active(&self, now: f32) -> bool {
        self.target.is_some() && (self.hard || now < self.soft_until)
    }
    fn clear(&mut self) {
        *self = LockOn::default();
    }
}

/// One incoming bolt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Threat {
    pub spell: Spell,
    pub caster: u64,
    /// Where the bolt is drawn now.
    pub pos: Vec3,
    /// Seconds until it reaches us.
    pub eta: f32,
    /// Protego can't stop it (dodge instead).
    pub unblockable: bool,
}

/// Incoming bolts, soonest first.
#[derive(Resource, Default, Debug, Clone)]
pub struct Threats(pub Vec<Threat>);

pub struct LockOnPlugin;

impl Plugin for LockOnPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<LockOn>()
            .init_resource::<Threats>()
            .init_resource::<DuelView>()
            .add_systems(Update, (duel_view, lock_input, maintain, ease_camera, threats).chain().in_set(super::NetSet));
    }
}

/// A body that can be targeted: (entity, id, chest point, is player).
pub type Candidate = (Entity, u64, Vec3, bool);

pub type TargetQuery<'w, 's> = Query<'w, 's, (Entity, &'static RemoteView, &'static PlayerId, &'static CombatState, Option<&'static shared::enemy::Creature>, Option<&'static shared::enemy::CreatureState>), Without<shared::net::Npc>>;

/// PvP consent (protocol 0032), as targeting needs it: our own duelling flag and whether we are in a
/// dungeon (Contested). Other players we may not hurt are no targets (`combat.pvp_consent`).
#[derive(Resource, Default, Clone, Copy, Debug, PartialEq)]
pub struct DuelView {
    pub me: CombatState,
    pub contested: bool,
}

impl DuelView {
    /// May we target a player in state `them`?
    pub fn may_target(&self, them: &CombatState) -> bool {
        shared::combat::pvp_allowed(&self.me, them, self.contested)
    }
}

fn duel_view(me: Query<(&CombatState, Option<&shared::net::PlayerWorld>), With<LocalPlayer>>, mut view: ResMut<DuelView>) {
    let v = me.single().map_or(DuelView::default(), |(st, w)| DuelView { me: *st, contested: matches!(w, Some(shared::net::PlayerWorld::Dungeon(_))) });
    view.set_if_neq(v);
}

/// Targetable bodies now: hostile creatures and other players we may duel ([`DuelView`]), standing,
/// not stealthed, not lying in wait (a buried inferius / a hidden dugbog, `shared::enemy::lurking`).
pub fn candidates(q: &TargetQuery, tick: u32, duel: &DuelView) -> Vec<Candidate> {
    q.iter()
        .filter(|(_, _, _, st, c, cs)| c.map_or(duel.may_target(st), |c| c.hostile) && !st.knocked_out(tick) && !st.stealthed(tick) && !shared::enemy::lurking(*cs))
        .map(|(e, v, id, _, c, _)| (e, id.0, v.pos + Vec3::Y * c.map_or(0.35, |c| shared::enemy::aim_height(&c.kind)), c.is_none()))
        .collect()
}

/// HL's auto-target: the candidate nearest the view centre inside the cone, in reach and in
/// sight.
pub fn auto_target(cam: &GlobalTransform, me: Entity, cands: &[Candidate], spatial: &SpatialQuery) -> Option<Candidate> {
    let (o, f) = (cam.translation(), cam.forward().as_vec3());
    let cos = AUTO_TARGET_DEG.to_radians().cos();
    cands
        .iter()
        .filter_map(|c| {
            let d = c.2 - o;
            let dist = d.length();
            let dot = d.dot(f) / dist.max(1e-3);
            (dist <= AUTO_TARGET_RANGE + 4.0 && dot >= cos).then_some((*c, dot, dist))
        })
        .filter(|(c, _, dist)| {
            // Line of sight from the camera (bodies don't block).
            let Ok(dir) = Dir3::new(c.2 - o) else { return true };
            spatial.cast_ray(o, dir, *dist, true, &SpatialQueryFilter::from_excluded_entities([me, c.0]).with_mask(avian3d::prelude::LayerMask(!crate::net::creature_proxy::PROXY_LAYER) & crate::world::colliders::WITHOUT_BLOCKERS)).is_none_or(|h| h.distance >= dist - 0.6)
        })
        .max_by(|a, b| (a.1 - a.2 * 0.002).total_cmp(&(b.1 - b.2 * 0.002)))
        .map(|(c, ..)| c)
}

/// Remember `c` as the soft lock (a cast went to it).
pub fn soft_lock(lock: &mut LockOn, c: Candidate, now: f32) {
    if lock.hard && lock.target.is_some() {
        return;
    }
    lock.target = Some(c.0);
    lock.id = Some(c.1);
    lock.is_player = c.3;
    lock.point = Some(c.2);
    lock.soft_until = now + SOFT_LOCK_SECS;
}

fn lock_input(
    source: Res<InputSource>,
    time: Res<Time<Real>>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    cursor: Single<&bevy::window::CursorOptions, With<bevy::window::PrimaryWindow>>,
    cam: Query<&GlobalTransform, With<OrbitCam>>,
    me: Query<Entity, With<LocalPlayer>>,
    render_tick: Res<RenderTick>,
    spatial: SpatialQuery,
    q: TargetQuery,
    mut lock: ResMut<LockOn>,
    duel: Res<DuelView>,
) {
    if *source != InputSource::Live || cursor.grab_mode == bevy::window::CursorGrabMode::None {
        return;
    }
    let (Ok(cam), Ok(me)) = (cam.single(), me.single()) else { return };
    let now = time.elapsed_secs();
    let cands = candidates(&q, render_tick.0.max(0.0) as u32, &duel);
    if mouse.just_pressed(MouseButton::Middle) {
        if lock.hard {
            info!("combat: lock released");
            lock.clear();
        } else if let Some(c) = lock.target.filter(|_| lock.active(now)).and_then(|t| cands.iter().find(|c| c.0 == t).copied()).or_else(|| auto_target(cam, me, &cands, &spatial)) {
            soft_lock(&mut lock, c, now);
            lock.hard = true;
            info!("combat: locked on {} ({})", c.1, if c.3 { "player" } else { "enemy" });
        }
    }
    if keys.just_pressed(crate::bindings::key(crate::bindings::Act::LockOn)) && lock.active(now) {
        // Next target clockwise around the view (by screen bearing from the current one).
        let (o, right, fwd) = (cam.translation(), cam.right().as_vec3(), cam.forward().as_vec3());
        let bearing = |p: Vec3| {
            let d = p - o;
            f32::atan2(d.dot(right), d.dot(fwd))
        };
        let cur = lock.point.map_or(0.0, bearing);
        let next = cands
            .iter()
            .filter(|c| Some(c.0) != lock.target && c.2.distance(o) <= LOCK_RANGE && (c.2 - o).dot(fwd) > 0.0)
            .min_by(|a, b| {
                let da = (bearing(a.2) - cur).rem_euclid(std::f32::consts::TAU);
                let db = (bearing(b.2) - cur).rem_euclid(std::f32::consts::TAU);
                da.total_cmp(&db)
            })
            .copied();
        if let Some(c) = next {
            let hard = lock.hard;
            lock.hard = false;
            soft_lock(&mut lock, c, now);
            lock.hard = hard;
        }
    }
}

/// Keeps the target point fresh and lets go of targets that are gone.
fn maintain(time: Res<Time<Real>>, render_tick: Res<RenderTick>, me: Query<&Transform, With<LocalPlayer>>, q: TargetQuery, mut lock: ResMut<LockOn>) {
    let Some(t) = lock.target else { return };
    let now = time.elapsed_secs();
    let tick = render_tick.0.max(0.0) as u32;
    let mine = me.single().map(|t| t.translation).unwrap_or(Vec3::ZERO);
    let live = q.get(t).ok().filter(|(_, v, _, st, _, cs)| !st.knocked_out(tick) && !st.stealthed(tick) && !shared::enemy::lurking(*cs) && v.pos.distance(mine) <= LOCK_RANGE);
    match live {
        Some((_, v, _, _, c, _)) if lock.active(now) => lock.point = Some(v.pos + Vec3::Y * c.map_or(0.35, |c| shared::enemy::aim_height(&c.kind))),
        _ => lock.clear(),
    }
}

/// HL's loose lock-on camera: on an enemy, the orbit yaw eases toward the target.
fn ease_camera(time: Res<Time>, lock: Res<LockOn>, me: Query<&Transform, With<LocalPlayer>>, mut cam: Query<&mut OrbitCam>) {
    let (Some(p), true, false) = (lock.point, lock.hard, lock.is_player) else { return };
    let (Ok(me), Ok(mut cam)) = (me.single(), cam.single_mut()) else { return };
    let d = p - me.translation;
    if d.xz().length() < 1.0 {
        return;
    }
    let want = f32::atan2(-d.x, -d.z);
    let diff = (want - cam.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    cam.yaw += diff * (1.0 - (-4.0 * time.delta_secs()).exp());
}

/// Remote bolts heading for us.
fn threats(render_tick: Res<RenderTick>, me: Query<(&Transform, &PlayerId), With<LocalPlayer>>, bolts: Query<&Projectile>, mut out: ResMut<Threats>) {
    out.0.clear();
    let Ok((me, my_id)) = me.single() else { return };
    let rt = render_tick.0;
    let chest = me.translation + Vec3::Y * 0.35;
    for p in bolts.iter().filter(|p| p.caster != my_id.0) {
        let pos = p.pos_at(rt);
        let to = chest - pos;
        // Spell feel G7: a bolt homing on us comes at us whatever its launch line.
        let homing = p.target == my_id.0 && shared::combat::homing_accel(p.spell).is_some();
        let along = if homing { to.length() } else { to.dot(p.dir) };
        let speed = p.speed();
        if along <= 0.0 || speed <= 0.0 || p.expired(rt.max(0.0) as u32) {
            continue;
        }
        let miss = if homing { 0.0 } else { (to - p.dir * along).length() };
        let eta = along / speed;
        if miss < 1.4 && eta <= THREAT_SECS {
            let def = p.spell.def();
            out.0.push(Threat { spell: p.spell, caster: p.caster, pos, eta, unblockable: !def.blockable || def.breaks_protego });
        }
    }
    out.0.sort_by(|a, b| a.eta.total_cmp(&b.eta));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PvP consent: another player is a target only when both of us are open to duels, or in a
    /// dungeon (Contested).
    #[test]
    fn duel_view_targets_only_consenting_players() {
        let open = CombatState { duel: true, ..default() };
        let closed = CombatState::default();
        let me_open = DuelView { me: open, contested: false };
        let me_closed = DuelView { me: closed, contested: false };
        shared::combat::tuning::register();
        let mut layers = shared::props::Layers::default();
        // Unrestricted (the default): every player is a target.
        layers.set_console("combat.pvp_consent", &shared::props::PropValue::Bool(false)).unwrap();
        assert!(me_closed.may_target(&closed) && me_open.may_target(&closed));
        // Consent mode.
        layers.set_console("combat.pvp_consent", &shared::props::PropValue::Bool(true)).unwrap();
        assert!(me_open.may_target(&open));
        assert!(!me_open.may_target(&closed) && !me_closed.may_target(&open));
        assert!(DuelView { me: closed, contested: true }.may_target(&closed));
        layers.reset_console("combat.pvp_consent").unwrap();
        let mut w = World::new();
        let mut s = IntoSystem::into_system(duel_view);
        s.initialize(&mut w);
    }
}
