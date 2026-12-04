//! Object behaviours: ours, keyed by HL's class family and driven by HL's data
//! (timeline curves, lock difficulty, rotation rates, schedules). HL's Blueprint
//! graphs are not run; see docs/design/objects-format.md for what each one reproduces.

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::{
    animation::AnimatedBy,
    ecs::schedule::ScheduleConfigs,
    ecs::system::ScheduleSystem,
    gltf::GltfNode,
    prelude::*,
};
use serde_json::Value;
use shared::door_swing;

use super::{
    Brazier, Collectible, InteractAction, InteractChanged, InteractKind, InteractRequest, InteractState, Layer, LockDifficulty, ObjectOwned, ObjectPart,
    ObjectSettings, SkeletalPart, Trial, WorldObject,
    data::{CurveJson, Loaded, ObjectJson},
};
use crate::collect::data::{CollectibleKind, TrialKind};
use crate::{
    anim::retarget,
    world::{LevelCollider, LevelEntity, tier::TierMember},
};

pub(super) fn systems() -> ScheduleConfigs<ScheduleSystem> {
    (
        (update_focus, tick_clock),
        (interact_input, auto_approach),
        apply_requests,
        (plan_door_swings.before(doors), doors, gates, chests, clocks, rotators, swings, floats, staircases),
        bind_skeletal,
        drive_anims,
    )
        .chain()
}

// ---------------------------------------------------------------------------
// Distance budget (docs/design/performance.md "Objects layer, courtyard cost",
// item 3): the player/camera position, computed once per frame and shared by every
// per-frame motion system below, so a door/chest/swing/float/rotator past the same
// distance its mesh already stops drawing at (`super::view_range`) skips its float +
// quaternion math and `Transform` write entirely — invisible either way, since the
// mesh's own `VisibilityRange` already culls it from the render phases at that range.
// Gates and clocks have no finite `view_range` (drawn at any distance: a castle gate,
// the clock tower face) and are therefore never budgeted.
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
pub(super) struct Focus(Option<Vec3>);

impl Focus {
    /// The player / camera position the per-frame motion is budgeted around.
    pub(super) fn pos(&self) -> Option<Vec3> {
        self.0
    }
}

fn update_focus(players: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>, cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>, mut out: ResMut<Focus>) {
    out.0 = focus(&players, &cams).map(|(p, _)| p);
}

/// `super::view_range(family)`'s far distance (+ a 10 m margin), or `f32::INFINITY` for
/// families drawn at any distance (gate, clock) — never budgeted. Perf A/B only:
/// `OPENHL_OBJECT_BUDGET=0` disables this distance budget everywhere (every door/chest/
/// swing/float/rotator updates every frame regardless of distance, like before this pass).
fn cull_radius(family: &str) -> f32 {
    if std::env::var("OPENHL_OBJECT_BUDGET").is_ok_and(|v| v == "0") {
        return f32::INFINITY;
    }
    super::view_range(family).map_or(f32::INFINITY, |r| r.end_margin.end + 10.0)
}

/// True if `p` is far enough from the focus that the mesh it drives isn't drawn anyway.
fn culled(foc: &Focus, p: Vec3, radius: f32) -> bool {
    radius.is_finite() && foc.0.is_some_and(|f| p.distance_squared(f) > radius * radius)
}

// ---------------------------------------------------------------------------
// World clock
// ---------------------------------------------------------------------------

/// Time of day the objects follow (clock hands, portcullis schedule): the day/night
/// cycle's game clock (`daynight::GameTime`: the server's online, else local) when it
/// runs; otherwise UTC or `OPENHL_CLOCK=HH:MM` at real-time pace.
#[derive(Resource, Debug, Clone)]
pub struct WorldClock {
    /// Seconds since midnight.
    pub seconds: f64,
}

impl Default for WorldClock {
    fn default() -> Self {
        let from_env = std::env::var("OPENHL_CLOCK").ok().and_then(|v| {
            let (h, m) = v.split_once(':')?;
            Some(h.trim().parse::<f64>().ok()? * 3600.0 + m.trim().parse::<f64>().ok()? * 60.0)
        });
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        WorldClock { seconds: from_env.unwrap_or(now % 86400.0) }
    }
}

impl WorldClock {
    pub fn hour(&self) -> f64 {
        self.seconds / 3600.0
    }
}

fn tick_clock(time: Res<Time>, settings: Res<ObjectSettings>, game: Option<Res<crate::daynight::GameTime>>, mut clock: ResMut<WorldClock>) {
    clock.seconds = match game {
        Some(g) => g.total.rem_euclid(1440.0) * 60.0,
        None => (clock.seconds + time.delta_secs_f64() * settings.time_scale as f64).rem_euclid(86400.0),
    };
}

/// Seconds of object time this frame.
fn dt(time: &Time, s: &ObjectSettings) -> f32 {
    time.delta_secs() * s.time_scale
}

/// The shared ambient clock (docs/design/ambient-life.md): online, seconds of the **server's**
/// tick (`net::npcs` sets it from the remote render tick every frame), so every looping motion —
/// lanterns bobbing, lights swinging, rotators, looping props, portraits — is at the same pose on
/// every client and for a late joiner, with nothing replicated. Offline: local time.
#[derive(Resource, Default, Debug, Clone, Copy)]
pub struct AmbientClock {
    pub server: Option<f64>,
    /// The client's own (predicted) server tick: what the local player's movement is simulated
    /// at, so collision that depends on server time (the flying stairs) is evaluated there — the
    /// same tick the server checks that input against — not at the interpolated render time.
    pub predicted_tick: Option<f64>,
}

impl AmbientClock {
    pub fn now(&self, time: &Time, s: &ObjectSettings) -> f64 {
        self.server.unwrap_or(time.elapsed_secs_f64() * s.time_scale as f64)
    }
}

/// A flying-stair manager's server-owned state (`net::npcs` copies the replicated
/// `shared::ambient::StairPhase` onto the object): online, the build follows it exactly.
#[derive(Component, Clone, Copy, Debug)]
pub struct ServerStair(pub shared::ambient::StairPhase);

/// An objects-layer collider the **server simulates too** (the Grand Staircase's landed-section
/// proxies online: `server::ambient` spawns the same shapes at the same tick). Every other
/// object-owned collider is client-only (`net::tag_client_only_collider`), which the predicted
/// local player ignores — RC22: the stairs were tagged client-only as well, so the client
/// predicted a fall through stairs the server stood the player on: a rollback every tick, the
/// body bobbing 1-2 m under the steps ("walked onto it, fell through and got stuck").
#[derive(Component, Clone, Copy, Debug)]
pub struct SharedCollider;

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// Traversal polish: a door next to the local player just started swinging open (HL's
/// `ABL_OpenDoor{Left,Right}Hand`). `right_hand`: the leaf's free side is to the player's right.
/// `crate::traverse` plays `Hu_Door_Push_Open_{Lft,Rht}` on the local character.
#[derive(Message, Clone, Copy, Debug)]
pub struct DoorPush {
    pub right_hand: bool,
}

/// Within this distance of a door's pivot when it starts to open, the local player pushes it.
const DOOR_PUSH_RADIUS: f32 = 3.2;

#[derive(Component)]
pub struct Door {
    leaf: Entity,
    collider: Option<Entity>,
    /// 0 closed .. 1 open (curve time fraction).
    alpha: f32,
    /// Swing direction chosen when opening (away from whoever opened it).
    sign: f32,
    swing_deg: f32,
    curve: Option<CurveJson>,
    open_s: f32,
    /// rc90: HL's `CloseCurve` / `TimeToCloseDoor` and the door's own limits
    /// (`shared::door_swing`); `planned`: this swing's side and angle are chosen (reset once shut).
    close_curve: Option<CurveJson>,
    close_s: f32,
    spec: door_swing::SwingSpec,
    /// The leaf's test box and closed pose relative to the root (the clearance test).
    probe: Option<door_swing::LeafProbe>,
    rest: Transform,
    planned: bool,
    /// The last eased fraction drawn (0 shut .. 1 open): a reversal mid-swing continues from it.
    k: f32,
    closing: bool,
    /// Leaf centre in leaf-local space (for choosing the swing side).
    leaf_center: Vec3,
    /// Seconds since nobody was near (HL's TimeToKeepDoorOpen / TimeToCloseDoor).
    away_s: f32,
    /// Distance budget (see module header); doors always have a finite `view_range`.
    cull_m: f32,
    /// HL's `FrontIsExterior` (BP_Door): one side of this door is the outdoors. The streaming
    /// gate's "view out" rule (`world::areas::door_gate`) uses it where the volume test can't
    /// tell (the outside sample lands in a preload / keep-alive pad).
    exterior: bool,
}

impl Door {
    /// How far open the leaf is, 0 closed .. 1 open (read by `sfx::objects` for HL's
    /// end-of-swing sounds; added by the 2026-10-15 audio gap pass).
    pub fn alpha(&self) -> f32 {
        self.alpha
    }

    /// The leaf's kinematic collider, if it has simple collision shapes.
    pub fn collider(&self) -> Option<Entity> {
        self.collider
    }

    /// One side of this door is the outdoors (HL's `FrontIsExterior`).
    pub fn is_exterior(&self) -> bool {
        self.exterior
    }

    /// How far open (0 shut .. 1 open) the leaf is drawn at swing time `alpha`: HL's `OpenCurve`
    /// while opening, its `CloseCurve` (run from open to shut) while closing.
    fn eased(&self, alpha: f32) -> f32 {
        match (&self.close_curve, self.closing) {
            (Some(c), true) => 1.0 - c.eval((1.0 - alpha) * c.duration()),
            _ => self.curve.as_ref().map_or(alpha, |c| c.eval(alpha * c.duration())),
        }
    }

    /// The swing time at which [`Self::eased`] draws `k` (both curves rise monotonically).
    fn alpha_for(&self, k: f32) -> f32 {
        if self.close_curve.is_none() {
            return self.alpha;
        }
        if k <= 0.0 || k >= 1.0 {
            return k.clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if self.eased(mid) < k {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) * 0.5
    }
}

#[derive(Component)]
pub struct Gate {
    moving: Vec<Entity>,
    lift_m: f32,
    up_local: Vec3,
    curve: Option<CurveJson>,
    length_s: f32,
    alpha: f32,
    /// HL `useSchedule` openTime / closeTime hours.
    schedule: Option<(f64, f64)>,
}

#[derive(Component)]
pub struct Chest {
    lid: Option<Entity>,
    curve: Option<CurveJson>,
    length_s: f32,
    alpha: f32,
    lid_axis: Vec3,
    loot_category: Option<String>,
    cull_m: f32,
}

struct Hand {
    entity: Entity,
    minutes_per_rev: f64,
    axis_local: Vec3,
    placed_deg: f32,
}

#[derive(Component)]
pub struct Clock {
    hands: Vec<Hand>,
    /// Hand relative roll (deg) that reads 12 o'clock.
    roll_at_12: f32,
    /// HL's minute tick (MinuteTimeline): the eased jump each minute.
    tick: Option<CurveJson>,
}

#[derive(Component)]
pub struct Rotator {
    target: Entity,
    axis_local: Vec3,
    deg_s: f32,
    angle: f32,
    cull_m: f32,
}

#[derive(Component)]
pub struct Swing {
    amplitude_deg: f32,
    period_s: f32,
    phase: f32,
    axis: Vec3,
    rest: Quat,
    cull_m: f32,
    /// Render lead v14: current update rate band (`lod_skip`).
    lod: u32,
}

#[derive(Component)]
pub struct Float {
    curve: Option<CurveJson>,
    period_s: f32,
    phase: f32,
    rest: Vec3,
    cull_m: f32,
    /// Render lead v14: current update rate band (`lod_skip`).
    lod: u32,
}

#[derive(Component)]
pub struct Staircase {
    /// Section scene entities (with `ObjectAnim` once bound), in build order.
    sections: Vec<Entity>,
    /// Collision proxies (COL meshes) with the section (build-order index) each lands with;
    /// enabled exactly while that section has landed (`shared::ambient::sections_built`).
    colliders: Vec<(usize, Collider, Transform)>,
    /// Spawned proxies: (index into `colliders`, entity, spawned as [`SharedCollider`]) — a
    /// section has several proxies.
    live_colliders: Vec<(usize, Entity, bool)>,
    trigger: Vec3,
    radius: f32,
    /// Object seconds along the build (0 = apart, `total()` = built).
    t: f32,
    dir: f32,
    hold: f32,
    clip_s: f32,
    stagger_s: f32,
    tier: Option<TierMember>,
}

impl Staircase {
    fn total(&self) -> f32 {
        self.clip_s + self.stagger_s * self.sections.len().saturating_sub(1) as f32
    }
}

/// Skeletal animation playback of one part (seek-driven: looping or by a behaviour).
#[derive(Component)]
pub struct ObjectAnim {
    pub(super) node: AnimationNodeIndex,
    /// Further clips on the same graph (armour idle breaks): node + duration.
    pub(super) extra: Vec<(AnimationNodeIndex, f32)>,
    pub duration: f32,
    pub time: f32,
    pub looping: bool,
    /// Render lead v13: the seek time last applied to a non-looping clip. A held pose (a built or
    /// fallen staircase section) stops its clip once applied, so `animate_targets` stops
    /// rewriting the part's joints every frame (render-67 census: 832 tier meshes under them got
    /// a new GlobalTransform each frame in the central hall); the pose stays as left.
    pub(super) applied: Option<f32>,
    /// Render lead v14: the looping prop's current pose rate (every n-th frame, see
    /// `anim_lod_stride`; 0 = not set yet), kept for the hysteresis at the band edges.
    pub(super) lod_stride: u32,
    /// How far (m) the rig's meshes reach from its root (`PropSeen::reach`; 0 = not measured yet).
    /// Distances are taken to the nearest part of the rig: the Clock Tower's 40 m pendulum hangs
    /// from a root high above the floor it swings over.
    pub(super) reach: f32,
}

/// Loop the part's clip (props HL plays on a loop: tea sets, books, stair idles).
#[derive(Component)]
pub struct LoopAnim;

/// Hold the part's clip at one pose (its last frame, or its first) instead of looping it.
#[derive(Component, Clone, Copy)]
pub struct HoldPose {
    pub at_end: bool,
}

/// The Merlin Trial pieces (`BP_Sphinx_Puzzle_*` other than the Lumos / pulley trials' own
/// actors: vine platforms and bowls, `VFX_SK_MerlinPuzzle_Vines_*`) carry HL's one-shot grow clip,
/// which HL plays when a trial is solved. Exported as `animated`, they looped it forever: five of
/// them were ~2.3k of the Grounds' ~3.6k joint writes a frame, 480-500 m away. Held at either end
/// of the clip the ivy over the trial's stones is gone (`scratch/mainthread/sheets/trial_vines.png`),
/// a visible change, so they still loop by default (owner decision): `OPENHL_TRIAL_VINES_HOLD=end`
/// holds the clip's last frame, `start` its first. `Some(at_end)` when held.
pub fn trial_vines_hold(class: &str) -> Option<bool> {
    static V: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let mode = *V.get_or_init(|| match std::env::var("OPENHL_TRIAL_VINES_HOLD").ok().as_deref().map(str::trim) {
        Some("end") => Some(true),
        Some("start") => Some(false),
        _ => None,
    });
    let c = class.to_ascii_lowercase();
    (c.contains("sphinx_puzzle") && !c.contains("lumos") && !c.contains("pulley")).then_some(mode).flatten()
}

// ---------------------------------------------------------------------------
// Attach (at spawn)
// ---------------------------------------------------------------------------

fn curve(d: &Loaded, key: Option<&str>) -> Option<CurveJson> {
    key.and_then(|k| d.json.curves.get(k)).cloned()
}

fn timeline(d: &Loaded, o: &ObjectJson, name: Option<&str>) -> (Option<CurveJson>, f32) {
    let tl = match name {
        Some(n) => o.params.pointer(&format!("/timelines/{n}")),
        None => o.params.get("timelines").and_then(Value::as_object).and_then(|m| m.values().next()),
    };
    let Some(tl) = tl else { return (None, 1.0) };
    let len = tl.get("length_s").and_then(Value::as_f64).unwrap_or(1.0) as f32;
    let key = tl.get("tracks").and_then(Value::as_object).and_then(|m| m.values().next()).and_then(Value::as_str);
    (curve(d, key), len.max(0.05))
}

fn lock_of(o: &ObjectJson) -> (bool, LockDifficulty) {
    let l = o.params.get("lock");
    let locked = l.and_then(|l| l.get("locked")).and_then(Value::as_bool).unwrap_or(false);
    let diff = l.and_then(|l| l.get("difficulty")).and_then(Value::as_str).map_or(LockDifficulty::Default, LockDifficulty::parse);
    (locked, diff)
}

/// Stable per-object phase (0..1) so identical props don't move in lockstep.
pub(super) fn phase_of(id: &str) -> f32 {
    let h = id.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    (h % 10007) as f32 / 10007.0
}

pub(super) fn attach(
    commands: &mut Commands,
    root: Entity,
    o: &ObjectJson,
    parts: &HashMap<String, Entity>,
    d: &Loaded,
    settings: &ObjectSettings,
    l: &Layer,
) {
    let root_tf = super::data::tf(&o.t);
    let root_rot_inv = root_tf.rotation.inverse();
    let tag = TierMember(l.tier);
    let part_of = |name: &str| o.parts.iter().find(|p| p.name == name);
    let state = |kind: InteractKind| {
        let (locked, lock) = lock_of(o);
        InteractState { kind, open: false, latched: false, locked, lock, looted: false, revision: 0 }
    };
    match o.family.as_str() {
        "door" => {
            let leaf_name = o.params.pointer("/door/leaf").and_then(Value::as_str).unwrap_or("DoorMesh");
            let Some(&leaf) = parts.get(leaf_name) else { return };
            let leaf_part = part_of(leaf_name);
            let key = leaf_part.and_then(|p| p.mesh.clone()).unwrap_or_default();
            let leaf_center = d.bounds.get(&key).map_or(Vec3::new(0.5, 1.0, 0.0), |(a, b)| (*a + *b) * 0.5);
            // A kinematic collider that follows the leaf (HL blocks with a DoorBox while locked/closed).
            let collider = leaf_part.and_then(|p| {
                let shapes = d.shapes.get(&key)?;
                let t = super::data::tf(&p.t);
                // Frameless doors: the closed leaf (as `spawn_object` rests it); `doors` moves it on.
                let t = super::door_leaf_closed_fix(&o.params).map_or(t, |fix| {
                    let mut local = Transform::from_matrix(root_tf.to_matrix().inverse() * t.to_matrix());
                    local.rotation = (fix * local.rotation).normalize();
                    Transform::from_matrix(root_tf.to_matrix() * local.to_matrix())
                });
                let (col, _) = crate::world::colliders::build(shapes, t.scale);
                let col = col?;
                Some(
                    commands
                        .spawn((
                            Name::new(format!("{} door collider", o.id)),
                            RigidBody::Kinematic,
                            col,
                            Transform { translation: t.translation, rotation: t.rotation, scale: Vec3::ONE },
                            tag,
                            LevelEntity,
                            LevelCollider,
                            ObjectOwned,
                        ))
                        .id(),
                )
            });
            // rc90: the door's own swing (HL limits, times, close curve) and its leaf's test box.
            let per_door = door_swing::per_door();
            let spec = if per_door { door_swing::spec(Some(&o.params)) } else { door_swing::SwingSpec::default() };
            let rest = leaf_part.map_or(Transform::IDENTITY, |p| {
                let mut local = Transform::from_matrix(root_tf.to_matrix().inverse() * super::data::tf(&p.t).to_matrix());
                if let Some(fix) = super::door_leaf_closed_fix(&o.params) {
                    local.rotation = (fix * local.rotation).normalize();
                }
                local
            });
            let probe = d.bounds.get(&key).filter(|_| per_door).map(|(lo, hi)| door_swing::leaf_probe(*lo, *hi, rest.scale));
            commands.entity(root).insert((
                state(InteractKind::Door),
                Door {
                    leaf,
                    collider,
                    alpha: 0.0,
                    sign: 1.0,
                    swing_deg: if per_door { spec.pos_deg } else { door_swing::OLD_SWING_DEG },
                    curve: curve(d, o.params.pointer("/door/open_curve").and_then(Value::as_str)),
                    open_s: spec.open_s,
                    close_curve: curve(d, o.params.pointer("/door/close_curve").and_then(Value::as_str)).filter(|_| per_door),
                    close_s: spec.close_s,
                    spec,
                    probe,
                    rest,
                    planned: false,
                    k: 0.0,
                    closing: false,
                    leaf_center,
                    away_s: 0.0,
                    cull_m: cull_radius(&o.family),
                    exterior: o.params.pointer("/door/front_is_exterior").and_then(Value::as_bool).unwrap_or(false),
                },
            ));
        }
        "gate" => {
            let moving: Vec<Entity> = o.parts.iter().filter(|p| p.moves).filter_map(|p| parts.get(&p.name).copied()).collect();
            let lift = o
                .parts
                .iter()
                .filter(|p| p.moves)
                .filter_map(|p| p.mesh.as_ref().and_then(|k| d.bounds.get(k)).map(|(a, b)| (b.y - a.y) * super::data::tf(&p.t).scale.y))
                .fold(0.0f32, f32::max);
            let (c, len) = timeline(d, o, o.params.pointer("/gate/open_timeline").and_then(Value::as_str));
            let sched = |k: &str| o.params.pointer(&format!("/hl/{k}/Hour")).and_then(Value::as_f64).filter(|h| *h >= 0.0);
            let use_sched = o.params.pointer("/hl/useSchedule").and_then(Value::as_bool).unwrap_or(false);
            commands.entity(root).insert((
                state(InteractKind::Gate),
                Gate {
                    moving,
                    lift_m: if lift > 0.1 { lift * 0.92 } else { 3.0 },
                    up_local: root_rot_inv * Vec3::Y,
                    curve: c,
                    length_s: len,
                    alpha: 0.0,
                    schedule: if use_sched { sched("openTime").zip(sched("closeTime")) } else { None },
                },
            ));
        }
        "chest" => {
            let lid = o.params.pointer("/chest/lid").and_then(Value::as_str).and_then(|n| parts.get(n)).copied();
            let (c, len) = timeline(d, o, o.params.pointer("/chest/lid_timeline").and_then(Value::as_str));
            let cat = o
                .params
                .pointer("/chest/loot_drop")
                .and_then(Value::as_object)
                .and_then(|m| {
                    ["LootCategory", "LootCategoryID", "CategoryID", "LootTable", "ContainerType"]
                        .iter()
                        .find_map(|k| m.get(*k).and_then(Value::as_str))
                })
                .map(str::to_owned);
            commands.entity(root).insert((
                state(InteractKind::Chest),
                Chest { lid, curve: c, length_s: len.min(3.0), alpha: 0.0, lid_axis: Vec3::X, loot_category: cat, cull_m: cull_radius(&o.family) },
            ));
        }
        "clock" => {
            let mut hands = vec![];
            if let Some(h) = o.params.pointer("/clock/hands").and_then(Value::as_object) {
                for (name, v) in h {
                    let Some(&e) = parts.get(name) else { continue };
                    let axis = v.get("roll_axis_gl").and_then(Value::as_array).map_or(Vec3::X, |a| {
                        let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        Vec3::new(f(0), f(1), f(2))
                    });
                    let minutes_per_rev = match v.get("unit").and_then(Value::as_str) {
                        Some("hour") => 720.0,
                        Some("minute") => 60.0,
                        _ => 1.0,
                    };
                    hands.push(Hand {
                        entity: e,
                        minutes_per_rev,
                        axis_local: (root_rot_inv * axis).normalize_or(Vec3::X),
                        placed_deg: v.get("placed_roll_deg").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    });
                }
            }
            let (tick, _) = timeline(d, o, Some("MinuteTimeline"));
            let roll_at_12 = o.params.pointer("/clock/roll_at_12_deg").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            commands.entity(root).insert(Clock { hands, roll_at_12, tick });
        }
        "swing" => {
            let ph = phase_of(&o.id);
            commands.entity(root).insert(Swing {
                amplitude_deg: 1.6 + ph,
                period_s: 3.2 + ph * 1.5,
                phase: ph * std::f32::consts::TAU,
                axis: (root_rot_inv * Vec3::X).normalize_or(Vec3::X),
                rest: root_tf.rotation,
                cull_m: cull_radius(&o.family),
                lod: 0,
            });
        }
        // Castle magic (docs/design/castle-magic.md).
        "selfarrange" => super::magic::attach(commands, root, o, parts, d),
        "houseglass" => super::magic::attach_houseglass(commands, root, o, parts),
        "banner" => super::magic::attach_banner(commands, root, parts),
        "ceiling" => super::magic::attach_ceiling(commands, root, parts),
        "float" => {
            let (c, len) = timeline(d, o, None);
            commands.entity(root).insert(Float { curve: c, period_s: len.max(1.0), phase: phase_of(&o.id) * len, rest: root_tf.translation, cull_m: cull_radius(&o.family), lod: 0 });
        }
        "staircase" => {
            let names: Vec<String> = ["/staircase/stairs_up", "/staircase/stairs_down"]
                .iter()
                .filter_map(|p| o.params.pointer(p).and_then(Value::as_array))
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let mut sections: Vec<(f32, Entity)> = vec![];
            for n in &names {
                if let (Some(p), Some(&e)) = (part_of(n), parts.get(n)) {
                    sections.push((p.t[1], e)); // build bottom → top
                }
            }
            sections.sort_by(|a, b| a.0.total_cmp(&b.0));
            let section_ys: Vec<f32> = sections.iter().map(|s| s.0).collect();
            let trigger = o
                .params
                .pointer("/staircase/trigger")
                .and_then(Value::as_str)
                .and_then(part_of)
                .map_or(root_tf.translation, |p| super::data::tf(&p.t).translation);
            // Same grouping as the server (`server::ambient::read_staircases`): a proxy belongs to
            // the section nearest its height, so both sides enable the same proxies per section.
            // Same shape too: the sidecar's simple shapes, else the `_COL` glb's trimesh with the
            // instance scale baked (`data::load` built it; HL's `_COL` meshes have no simple shapes,
            // so before RC23 neither side had any stair collision at all).
            let cols = o
                .parts
                .iter()
                .filter(|p| p.mesh.as_deref().is_some_and(|m| m.to_ascii_uppercase().ends_with("_COL")))
                .filter_map(|p| {
                    let key = p.mesh.as_ref()?;
                    let t = super::data::tf(&p.t);
                    let placed = Transform { translation: t.translation, rotation: t.rotation, scale: Vec3::ONE };
                    let col = match d.shapes.get(key).filter(|s| !s.is_empty()) {
                        Some(shapes) => crate::world::colliders::build(shapes, t.scale).0?,
                        None => shared::worldcol::scaled_trimesh(d.trimeshes.get(key)?, t.scale),
                    };
                    Some((shared::ambient::nearest_section(t.translation.y, &section_ys), col, placed))
                })
                .collect();
            let clip_s = 2.4;
            let mut st = Staircase {
                sections: sections.into_iter().map(|s| s.1).collect(),
                colliders: cols,
                live_colliders: vec![],
                trigger,
                radius: 8.0,
                t: 0.0,
                dir: 1.0,
                hold: 0.0,
                clip_s,
                stagger_s: 0.18,
                tier: Some(tag),
            };
            st.t = match settings.stairs.as_deref() {
                Some("apart") => 0.0,
                _ => st.total(),
            };
            commands.entity(root).insert(st);
        }
        "animated" => {
            // Main-thread pass: the Merlin Trial vine pieces hold one pose instead of looping
            // their grow clip (see [`trial_vines_hold`]).
            let hold = trial_vines_hold(if o.class.is_empty() { &o.id } else { &o.class });
            for p in o.parts.iter().filter(|p| p.anim.is_some()) {
                if let Some(&e) = parts.get(&p.name) {
                    match hold {
                        Some(at_end) => {
                            commands.entity(e).insert(HoldPose { at_end });
                        }
                        None => {
                            commands.entity(e).insert(LoopAnim);
                        }
                    }
                }
            }
        }
        // World interactivity (backlog item 6, docs/design/collectibles.md). The specific
        // Field-Guide-page / moth-painting / astronomy-table split is a DB position match the
        // offline path can't do (no game DB loaded here); it defaults to a page, same as the
        // server does when nothing matched within tolerance (see the design doc's "Confidence"
        // section) — online play's `CollectibleFound` always carries the server's real answer.
        "collectible" => {
            commands.entity(root).insert((state(InteractKind::Collectible), Collectible { kind: CollectibleKind::FieldGuidePage }));
        }
        "demiguise" => {
            commands.entity(root).insert((state(InteractKind::Collectible), Collectible { kind: CollectibleKind::DemiguiseStatue }));
        }
        // Balloons are popped by a spell hit the server sees directly (`WorldSpellHit`), never an
        // E press — deliberately no `InteractState` here (see `InteractKind`'s doc).
        "brazier" => {
            commands.entity(root).insert((state(InteractKind::Brazier), Brazier));
        }
        "trial_lumos" => {
            commands.entity(root).insert((state(InteractKind::Trial), Trial { kind: TrialKind::Lumos }));
        }
        "trial_pulley" => {
            commands.entity(root).insert((state(InteractKind::Trial), Trial { kind: TrialKind::Pulley }));
        }
        _ => {}
    }
    if let Some(r) = o.params.get("rotator") {
        let axis = r.get("axis_gl").and_then(Value::as_array).map_or(Vec3::Y, |a| {
            let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32;
            Vec3::new(f(0), f(1), f(2))
        });
        let target = r.get("target").and_then(Value::as_str).and_then(|n| parts.get(n)).copied().unwrap_or(root);
        commands.entity(root).insert(Rotator {
            target,
            axis_local: (root_rot_inv * axis).normalize_or(Vec3::Y),
            deg_s: r.get("deg_s").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            angle: 0.0,
            cull_m: cull_radius(&o.family),
        });
    }
}

// ---------------------------------------------------------------------------
// Interaction
// ---------------------------------------------------------------------------

/// The interest point: the local player when there is one, else the active camera.
fn focus(players: &Query<&GlobalTransform, With<crate::camera::LocalPlayer>>, cams: &Query<(&GlobalTransform, &Camera), With<Camera3d>>) -> Option<(Vec3, bool)> {
    if let Some(p) = players.iter().next() {
        return Some((p.translation(), true));
    }
    cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| (t.translation(), false))
}

/// E: use the nearest interactable in reach (play mode only; the inspector binds E to fly-up).
fn interact_input(
    keys: Option<Res<ButtonInput<KeyCode>>>,
    settings: Res<ObjectSettings>,
    players: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    objects: Query<(Entity, &GlobalTransform), With<InteractState>>,
    mut req: MessageWriter<InteractRequest>,
) {
    let Some(keys) = keys else { return };
    if !keys.just_pressed(crate::bindings::key(crate::bindings::Act::Interact)) {
        return;
    }
    let Some(p) = players.iter().next().map(GlobalTransform::translation) else { return };
    let best = objects
        .iter()
        .map(|(e, t)| (e, t.translation().distance(p)))
        .filter(|(_, d)| *d <= settings.interact_radius)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((e, _)) = best {
        req.write(InteractRequest { object: e, action: InteractAction::Use });
    }
}

/// Doors open as you approach and close behind you (unless latched with E); gates
/// follow HL's schedule. Locked doors never auto-open.
fn auto_approach(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    clock: Res<WorldClock>,
    players: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    // M2.6 door gate: a door whose far-side room is still streaming stays shut. Online, a door
    // the server replicates is the server's alone (`net::doors::ServerDoor`): mirrored, never
    // re-opened or closed here, so the two authorities can't fight.
    mut doors: Query<(Entity, &GlobalTransform, &InteractState, &mut Door), (Without<crate::world::areas::HeldForStreaming>, Without<crate::net::doors::ServerDoor>)>,
    gates: Query<(Entity, &GlobalTransform, &InteractState, &Gate)>,
    chests: Query<(Entity, &InteractState), With<Chest>>,
    mut req: MessageWriter<InteractRequest>,
) {
    let f = focus(&players, &cams);
    if let Some(force) = settings.force_doors {
        for (e, st) in &chests {
            if st.open != force {
                req.write(InteractRequest { object: e, action: InteractAction::Approach(force) });
            }
        }
    }
    for (e, gt, st, mut door) in &mut doors {
        if let Some(force) = settings.force_doors {
            if st.open != force {
                req.write(InteractRequest { object: e, action: InteractAction::Approach(force) });
            }
            continue;
        }
        let near = f.is_some_and(|(p, _)| p.distance(gt.translation()) < settings.door_auto_radius + 0.8);
        if near {
            door.away_s = 0.0;
            if !st.open && !st.locked {
                req.write(InteractRequest { object: e, action: InteractAction::Approach(true) });
            }
        } else {
            door.away_s += time.delta_secs();
            if st.open && !st.latched && door.away_s > 1.5 {
                req.write(InteractRequest { object: e, action: InteractAction::Approach(false) });
            }
        }
    }
    for (e, gt, st, gate) in &gates {
        let scheduled = gate.schedule.map(|(o, c)| {
            let h = clock.hour();
            if o <= c { h >= o && h < c } else { h >= o || h < c }
        });
        let near = f.is_some_and(|(p, _)| p.distance(gt.translation()) < 6.0);
        let want = scheduled.unwrap_or(near) && !st.locked;
        if want != st.open {
            req.write(InteractRequest { object: e, action: InteractAction::Approach(want) });
        }
    }
}

/// The single-player authority for [`InteractState`]. TODO(server): M3 sends requests to the
/// server and applies its InteractChanged instead; this function becomes the server's rules.
fn apply_requests(
    settings: Res<ObjectSettings>,
    mut reqs: MessageReader<InteractRequest>,
    mut q: Query<(&WorldObject, &mut InteractState, Option<&Chest>, Option<&Collectible>, Option<&Trial>)>,
    mut changed: MessageWriter<InteractChanged>,
    mut loot: Local<Option<super::loot::LootDb>>,
    mut pick: MessageWriter<crate::alohomora::StartPick>,
) {
    for r in reqs.read() {
        let Ok((obj, mut st, chest, collectible, trial)) = q.get_mut(r.object) else { continue };
        // A padlock: E starts the Alohomora minigame (`crate::alohomora`), whose success unlocks it
        // (the server's answer online, an `Unlock` request offline).
        // A `NeedsKey` padlock goes there too: online it asks the server whether we hold its key
        // (`shared::locks::key_items_for`; `OPENHL_KEY_LOCKS=0`: never, as before).
        if r.action == InteractAction::Use && st.locked && (st.lock != LockDifficulty::NeedsKey || shared::locks::key_locks_on()) {
            pick.write(crate::alohomora::StartPick { object: r.object });
            continue;
        }
        let before = st.clone();
        match r.action {
            InteractAction::Approach(open) => {
                if !st.locked {
                    st.open = open;
                }
            }
            InteractAction::Unlock => {
                if st.lock.level() <= settings.alohomora_level {
                    st.locked = false;
                }
            }
            InteractAction::Use => {
                if st.locked {
                    // Only a `NeedsKey` padlock gets here (the others go to the Alohomora
                    // minigame above); there are no key items yet.
                    info!("objects: {} is locked ({:?}): it needs a key", obj.id, st.lock);
                    continue;
                }
                match st.kind {
                    InteractKind::Door | InteractKind::Gate => {
                        st.open = !st.open;
                        st.latched = st.open;
                    }
                    InteractKind::Chest => {
                        st.open = true;
                        if !st.looted {
                            st.looted = true;
                            // Online: server::collectibles rolls (per-player, ChestLooted) and the
                            // log shows its answer; this local roll is the offline-only fallback
                            // (and still what single-player screenshots/testing see).
                            let db = loot.get_or_insert_with(super::loot::LootDb::open);
                            let cat = chest.and_then(|c| c.loot_category.clone());
                            let items = db.roll(cat.as_deref(), obj.id.as_str());
                            info!("objects: {} looted ({}): {:?}", obj.id, cat.as_deref().unwrap_or("default category"), items);
                        }
                    }
                    // World interactivity (backlog item 6, docs/design/collectibles.md): local
                    // cosmetic optimism only. Online, the server's own answer
                    // (`CollectibleFound`/replicated `InteractState`) is the record —
                    // `collect::send_use_requests` / `collect::apply_shared_state`.
                    InteractKind::Collectible => {
                        st.open = true;
                        st.looted = true;
                        let kind = collectible.map_or(CollectibleKind::FieldGuidePage, |c| c.kind);
                        info!("objects: {} collected ({})", obj.id, kind.display());
                    }
                    InteractKind::Brazier => {
                        if !st.open {
                            st.open = true;
                            info!("objects: {} lit", obj.id);
                        }
                    }
                    InteractKind::Trial => {
                        if !st.open {
                            st.open = true;
                            let kind = trial.map_or(TrialKind::Lumos, |t| t.kind);
                            info!("objects: {} solved ({})", obj.id, kind.family());
                        }
                    }
                }
            }
        }
        if *st != before {
            st.revision += 1;
            changed.write(InteractChanged { object: r.object, id: obj.id.clone(), state: st.clone() });
        }
    }
}

// ---------------------------------------------------------------------------
// Behaviours
// ---------------------------------------------------------------------------

/// HL's jog speed (`Doors.SlowPlayerInFrontOfDoorsSpeed`, 450 cm/s): the speed a door's authored swing time assumes.
const DOOR_JOG_SPEED: f32 = 4.5;

/// `OPENHL_DOOR_SPEED_SCALE=0`: doors swing at their authored speed whatever the player's speed.
fn door_speed_scale() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DOOR_SPEED_SCALE").map_or(true, |v| v != "0"))
}

/// rc90: as a door starts to open, its side and angle (`shared::door_swing`): away from the
/// focus (HL's `AwayFromPlayer`), each side only as far as the door's HL limit and the room allow.
/// The leaf's box is turned step by step about its hinge against the static level colliders,
/// skipping what already touches the shut leaf (the doorway) and the door's own frame (same
/// pivot); HL's invisible pawn blockers and the moving leaves of other doors don't count.
/// `OPENHL_DOOR_SWING=0`: 92° away from the focus, as rc89.
fn plan_door_swings(
    focus_res: Res<Focus>,
    spatial: SpatialQuery,
    statics: Query<(&RigidBody, &Position, &Rotation), With<LevelCollider>>,
    mut doors: Query<(&InteractState, &mut Door, &GlobalTransform, Option<&WorldObject>)>,
    leaves: Query<&GlobalTransform, (With<ObjectPart>, Without<Door>)>,
    mut logged: Local<u32>,
) {
    for (st, mut door, root_gt, obj) in &mut doors {
        if !st.open {
            if door.alpha == 0.0 {
                door.planned = false;
            }
            continue;
        }
        if door.planned || door.alpha > 0.0 || culled(&focus_res, root_gt.translation(), door.cull_m) {
            continue;
        }
        door.planned = true;
        let (Some(p), Ok(gt)) = (focus_res.pos(), leaves.get(door.leaf)) else { continue };
        let c = gt.transform_point(door.leaf_center);
        let hinge = gt.translation();
        let up = gt.up().as_vec3();
        let d_plus = (hinge + Quat::from_axis_angle(up, 0.6) * (c - hinge)).distance(p);
        let d_minus = (hinge + Quat::from_axis_angle(up, -0.6) * (c - hinge)).distance(p);
        let away = if d_plus >= d_minus { 1.0 } else { -1.0 };
        door.sign = away;
        if !door_swing::per_door() {
            continue;
        }
        let (spec, rest) = (door.spec, door.rest);
        let Some(probe) = door.probe else {
            door.swing_deg = spec.limit(away);
            continue;
        };
        let root_m = root_gt.to_matrix();
        let (root_p, root_r) = (root_gt.translation(), root_gt.rotation());
        let shape = Collider::cuboid(probe.half.x * 2.0, probe.half.y * 2.0, probe.half.z * 2.0);
        let filter = SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
        let hits = |deg: f32| -> Vec<Entity> {
            let (pos, rot) = door_swing::probe_pose(&probe, &door_swing::leaf_at(&root_m, &rest, deg));
            spatial
                .shape_intersections(&shape, pos, rot, &filter)
                .into_iter()
                .filter(|e| {
                    statics.get(*e).is_ok_and(|(rb, cp, cr)| *rb == RigidBody::Static && !(cp.0.distance(root_p) < 0.02 && cr.0.dot(root_r).abs() > 0.9995))
                })
                .collect()
        };
        let near = |s: f32| -> Vec<Entity> { door_swing::doorway_steps().flat_map(|a| hits(s * a)).collect() };
        let skip = door_swing::doorway(hits(0.0), &near(1.0), &near(-1.0));
        let mut blocked = |deg: f32| hits(deg).iter().any(|e| !skip.contains(e));
        let free_pos = door_swing::free_deg(spec.pos_deg, 1.0, &mut blocked);
        let free_neg = door_swing::free_deg(spec.neg_deg, -1.0, &mut blocked);
        let (side, deg) = door_swing::choose(&spec, away, free_pos, free_neg);
        door.sign = side;
        door.swing_deg = deg;
        if *logged < 40 && (side != away || deg < spec.limit(side)) {
            *logged += 1;
            info!(
                "objects: door {} swings {}{deg:.0}° (clear +{free_pos:.0}° / -{free_neg:.0}°, limits {:.0}° / {:.0}°, away from you {})",
                obj.map_or("?", |o| o.id.as_str()),
                if side > 0.0 { "+" } else { "-" },
                spec.pos_deg,
                spec.neg_deg,
                if away > 0.0 { "+" } else { "-" }
            );
        }
    }
}

fn approach(alpha: &mut f32, target: bool, step: f32) {
    *alpha = if target { (*alpha + step).min(1.0) } else { (*alpha - step).max(0.0) };
}

fn doors(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    focus_res: Res<Focus>,
    mut doors: Query<(&InteractState, &mut Door, &GlobalTransform)>,
    mut parts: Query<(&ObjectPart, &mut Transform, &GlobalTransform), Without<Door>>,
    mut cols: Query<&mut Transform, (With<RigidBody>, Without<ObjectPart>, Without<Door>)>,
    mut speed: Local<(Option<Vec3>, f32)>,
    mut push: MessageWriter<DoorPush>,
) {
    let step = dt(&time, &settings);
    let f = focus_res.0;
    // HL scales a door's swing by the opener's speed ("The expected speed of a character opening
    // the door. Door opening speed will be scaled using the actual character speed", clamped;
    // docs/research/hl-castle-streaming.md step 5): jog speed (4.5 m/s) = the authored swing.
    let dts = time.delta_secs().max(1e-4);
    if let Some(p) = f {
        let v = speed.0.map_or(0.0, |q| (p - q).with_y(0.0).length() / dts);
        speed.1 = if v > 30.0 { speed.1 } else { speed.1 + (v - speed.1) * (dts * 8.0).min(1.0) };
    }
    speed.0 = f;
    let swing_scale = if door_speed_scale() { (speed.1 / DOOR_JOG_SPEED).clamp(0.6, 1.6) } else { 1.0 };
    for (st, mut door, root_gt) in &mut doors {
        if culled(&focus_res, root_gt.translation(), door.cull_m) {
            // The collider is spawned at the leaf's *local* transform; place it in the world even
            // while the door is culled, or every far door's collider piles up at the world origin
            // (the courtyard spawn) — found by the netcode diagnostics (docs/design/M3-multiplayer.md).
            if settings.colliders
                && let Some(c) = door.collider
                && let Ok((_, tf, _)) = parts.get(door.leaf)
                && let Ok(mut ct) = cols.get_mut(c)
            {
                let (_, r, t) = (root_gt.affine() * tf.compute_affine()).to_scale_rotation_translation();
                if ct.translation != t || ct.rotation != r {
                    ct.translation = t;
                    ct.rotation = r;
                }
            }
            continue;
        }
        let Ok((part, mut tf, gt)) = parts.get_mut(door.leaf) else { continue };
        // The side and angle were chosen as it started to open (`plan_door_swings`). The local
        // player pushes it if close: the hand on the leaf's free side.
        if st.open
            && door.alpha == 0.0
            && let Some(p) = f
        {
            let c = gt.transform_point(door.leaf_center);
            let hinge = gt.translation();
            if p.distance(hinge) < DOOR_PUSH_RADIUS {
                let fwd = (c - p).with_y(0.0).normalize_or_zero();
                let right = fwd.cross(Vec3::Y);
                // The free edge is beyond the leaf centre, away from the hinge.
                let free = c + (c - hinge).with_y(0.0);
                push.write(DoorPush { right_hand: (free - p).dot(right) > 0.0 });
            }
        }
        // rc90: a reversal mid-swing (open → close or back) continues from the drawn pose on the
        // other curve.
        if door.closing == st.open {
            door.closing = !st.open;
            let k = door.k;
            door.alpha = door.alpha_for(k);
        }
        let near = f.is_some_and(|p| p.distance(root_gt.translation()) < 5.0);
        let secs = if st.open { door.open_s } else { door.close_s };
        let s = step / secs.max(0.05) * if st.open && near { swing_scale } else { 1.0 };
        approach(&mut door.alpha, st.open, s);
        let k = door.eased(door.alpha);
        door.k = k;
        let angle = (door.swing_deg * k * door.sign).to_radians();
        let want = part.rest.rotation * Quat::from_rotation_y(angle);
        if tf.rotation != want {
            tf.rotation = want;
        }
        if settings.colliders
            && let Some(c) = door.collider
            && let Ok(mut ct) = cols.get_mut(c)
        {
            // The leaf's world transform this frame (root × new local); the collider follows it.
            let (_, r, t) = (root_gt.affine() * tf.compute_affine()).to_scale_rotation_translation();
            if ct.translation != t || ct.rotation != r {
                ct.translation = t;
                ct.rotation = r;
            }
        }
    }
}

fn gates(time: Res<Time>, settings: Res<ObjectSettings>, mut gates: Query<(&InteractState, &mut Gate)>, mut parts: Query<(&ObjectPart, &mut Transform)>) {
    let step = dt(&time, &settings);
    for (st, mut g) in &mut gates {
        let s = step / g.length_s;
        approach(&mut g.alpha, st.open, s);
        let k = g.curve.as_ref().map_or(g.alpha, |c| c.eval(g.alpha * c.duration()));
        for &e in &g.moving {
            if let Ok((part, mut tf)) = parts.get_mut(e) {
                tf.translation = part.rest.translation + g.up_local * g.lift_m * k;
            }
        }
    }
}

fn chests(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    focus_res: Res<Focus>,
    mut chests: Query<(&InteractState, &mut Chest, &GlobalTransform)>,
    mut parts: Query<(&ObjectPart, &mut Transform)>,
) {
    let step = dt(&time, &settings);
    for (st, mut c, gt) in &mut chests {
        if culled(&focus_res, gt.translation(), c.cull_m) {
            continue;
        }
        let s = step / c.length_s.max(0.05);
        approach(&mut c.alpha, st.open, s);
        let k = c.curve.as_ref().map_or(c.alpha, |cv| cv.eval(c.alpha * cv.duration()));
        if let Some(lid) = c.lid
            && let Ok((part, mut tf)) = parts.get_mut(lid)
        {
            // Only a moving lid changes its Transform (a write marks it changed: propagation every frame).
            let rot = part.rest.rotation * Quat::from_axis_angle(c.lid_axis, (-100.0f32 * k).to_radians());
            if !tf.rotation.abs_diff_eq(rot, 1e-6) {
                tf.rotation = rot;
            }
        }
    }
}

fn clocks(clock: Res<WorldClock>, clocks: Query<&Clock>, mut parts: Query<(&ObjectPart, &mut Transform)>) {
    let minutes = clock.seconds / 60.0;
    let (whole, frac) = (minutes.floor(), (clock.seconds % 60.0) as f32);
    for c in &clocks {
        // HL ticks once a minute, eased by its MinuteTimeline curve (1.5 s).
        let ease = c.tick.as_ref().map_or(1.0, |cv| cv.eval(frac.min(cv.duration())));
        let m = whole - 1.0 + ease as f64;
        for h in &c.hands {
            let Ok((part, mut tf)) = parts.get_mut(h.entity) else { continue };
            // HL's hands read 12 o'clock at `roll_at_12` (minus the actor's own roll) and
            // turn clockwise (seen from the face) with decreasing roll — measured on the
            // Clock Tower: 03:00 / 09:30 hand positions, see docs/design/objects-format.md.
            let roll = c.roll_at_12 - ((m / h.minutes_per_rev).fract() * 360.0) as f32;
            let delta = (roll - h.placed_deg).to_radians();
            // HL's hands move only during the once-a-minute tick: write only then.
            let rot = Quat::from_axis_angle(h.axis_local, delta) * part.rest.rotation;
            if !tf.rotation.abs_diff_eq(rot, 1e-6) {
                tf.rotation = rot;
            }
        }
    }
}

fn rotators(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    clock: Res<AmbientClock>,
    focus_res: Res<Focus>,
    mut rots: Query<(&mut Rotator, &GlobalTransform)>,
    mut parts: Query<(&ObjectPart, &mut Transform)>,
) {
    let t = clock.now(&time, &settings);
    for (mut r, gt) in &mut rots {
        if culled(&focus_res, gt.translation(), r.cull_m) {
            continue;
        }
        // An absolute angle of the shared clock (every client turns the same gear the same way).
        r.angle = (r.deg_s as f64 * t).rem_euclid(360.0) as f32;
        if let Ok((part, mut tf)) = parts.get_mut(r.target) {
            tf.rotation = Quat::from_axis_angle(r.axis_local, r.angle.to_radians()) * part.rest.rotation;
        }
    }
}

/// Render lead v14: the per-frame LOD gate for clock-driven props (swings, floats): true when this
/// prop skips its update this frame (see `anim_lod_stride`; `lod` keeps its band for hysteresis).
fn lod_skip(focus: &Focus, p: Vec3, e: Entity, frame: u32, lod: &mut u32) -> bool {
    let Some(f) = focus.0 else { return false };
    *lod = anim_lod_stride(p.distance_squared(f), *lod);
    *lod > 1 && frame.wrapping_add(e.index_u32()) % *lod != 0
}

fn swings(time: Res<Time>, settings: Res<ObjectSettings>, clock: Res<AmbientClock>, focus_res: Res<Focus>, mut q: Query<(Entity, &mut Swing, &GlobalTransform, &mut Transform)>, mut frame: Local<u32>) {
    let t = clock.now(&time, &settings);
    *frame = frame.wrapping_add(1);
    for (e, mut s, gt, mut tf) in &mut q {
        if culled(&focus_res, gt.translation(), s.cull_m) {
            continue;
        }
        // Swinging lights: a swing rotates its whole subtree (render-74: 833 tier meshes a frame).
        if lod_skip(&focus_res, gt.translation(), e, *frame, &mut s.lod) {
            continue;
        }
        let x = (t.rem_euclid(s.period_s as f64) as f32) / s.period_s;
        let a = s.amplitude_deg.to_radians() * (x * std::f32::consts::TAU + s.phase).sin();
        tf.rotation = s.rest * Quat::from_axis_angle(s.axis, a);
    }
}

fn floats(time: Res<Time>, settings: Res<ObjectSettings>, clock: Res<AmbientClock>, focus_res: Res<Focus>, mut q: Query<(Entity, &mut Float, &GlobalTransform, &mut Transform)>, mut frame: Local<u32>) {
    let t = clock.now(&time, &settings);
    *frame = frame.wrapping_add(1);
    for (e, mut f, gt, mut tf) in &mut q {
        if culled(&focus_res, gt.translation(), f.cull_m) {
            continue;
        }
        if lod_skip(&focus_res, gt.translation(), e, *frame, &mut f.lod) {
            continue;
        }
        let x = ((t + f.phase as f64).rem_euclid(f.period_s as f64)) as f32;
        // HL's lantern timeline: ±5 (cm) over 8 s.
        let cm = f.curve.as_ref().map_or((x / f.period_s * std::f32::consts::TAU).sin() * 5.0, |c| c.eval(x));
        tf.translation = f.rest + Vec3::Y * cm * 0.01;
    }
}

/// The Grand Staircase's flying stairs: sections build (their clip plays forward,
/// staggered bottom → top) when the player comes near the manager's trigger and fall
/// apart when they leave; without a player they cycle. Collision: the whole flight from the start
/// of a build until it has fully come apart (HL's rule, `shared::ambient::solid_sections`).
fn staircases(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    players: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    clock: Res<AmbientClock>,
    mut stairs: Query<(&mut Staircase, Option<&ServerStair>)>,
    mut anims: Query<&mut ObjectAnim>,
    children: Query<&Children>,
) {
    let step = dt(&time, &settings);
    let f = focus(&players, &cams);
    for (mut s, server) in &mut stairs {
        let total = s.total();
        match settings.stairs.as_deref() {
            Some("built") => s.t = total,
            Some("apart") => s.t = 0.0,
            // Online: the server's build state, at the shared clock (everyone sees the same section
            // at the same frame; the server's colliders exist exactly while it is built).
            _ if server.is_some() && clock.server.is_some() => {
                if let (Some(ServerStair(p)), Some(secs)) = (server, clock.server) {
                    s.t = p.at(secs * shared::movement::TICK_HZ, total);
                }
            }
            Some("cycle") | None if f.is_none_or(|(_, player)| !player) || settings.stairs.as_deref() == Some("cycle") => {
                // Demo cycle: build, hold, fall apart, hold.
                if s.hold > 0.0 {
                    s.hold -= step;
                } else {
                    s.t += s.dir * step;
                    if s.t >= total || s.t <= 0.0 {
                        s.t = s.t.clamp(0.0, total);
                        s.dir = -s.dir;
                        s.hold = if s.t > 0.0 { 4.0 } else { 2.0 };
                    }
                }
            }
            _ => {
                let near = f.is_some_and(|(p, _)| p.distance(s.trigger) < s.radius);
                let far = f.is_none_or(|(p, _)| p.distance(s.trigger) > s.radius * 1.5);
                if near {
                    s.dir = 1.0;
                } else if far {
                    s.dir = -1.0;
                }
                s.t = (s.t + s.dir * step).clamp(0.0, total);
            }
        }
        let (t, clip, stagger) = (s.t, s.clip_s, s.stagger_s);
        for (i, &sec) in s.sections.iter().enumerate() {
            let local = (t - i as f32 * stagger).clamp(0.0, clip);
            // The section's scene is a child of the part; its ObjectAnim sits on the scene root.
            for c in children.get(sec).into_iter().flatten() {
                if let Ok(mut a) = anims.get_mut(*c) {
                    a.time = local / clip * a.duration;
                }
            }
        }
        // Collision: online exactly the server's rule (`shared::ambient::solid_sections` of the
        // replicated phase — rc92, HL's: the whole flight from the first tick of a build until it
        // has fully come apart) at the predicted tick, so the local player's prediction and the
        // server stand on the same proxies (no rollbacks). Offline the same rule on the local build.
        let n = s.sections.len();
        let online = server.is_some() && clock.predicted_tick.is_some() && settings.stairs.is_none();
        let landed = match (server, clock.predicted_tick) {
            (Some(ServerStair(p)), Some(tick)) if settings.stairs.is_none() => shared::ambient::solid_sections(p, tick, n),
            _ if shared::ambient::stair_landed_only() => shared::ambient::sections_built(s.t, n),
            _ if s.t > 0.0 || (s.dir > 0.0 && settings.stairs.as_deref() != Some("apart")) => n,
            _ => 0,
        };
        let tag = s.tier;
        let Staircase { colliders, live_colliders, .. } = &mut *s;
        sync_stair_proxies(&mut commands, colliders, live_colliders, landed, online, tag);
    }
}

/// `OPENHL_STAIR_RETAG=0`: as rc92 (a proxy keeps the layers it was spawned with).
fn stair_retag() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STAIR_RETAG").map_or(true, |v| v != "0"))
}

/// Keeps a manager's live proxies exactly the solid sections', each on the layers its state calls
/// for: server-simulated (`online`, [`SharedCollider`]) or client-only. rc93: a proxy spawned
/// before the server's phase reached the object (the tier streams in, then `net::npcs` finds it up
/// to a second later) was client-only and stayed so for as long as the flight stood, so the
/// prediction fell through every flight that was already built when the player arrived (owner
/// log 2026-11-17 12:57: `grounded=0 anim=Fall` on the stairs, 78-151 rollbacks per 5 s, the body
/// sunk in the steps). A proxy whose layers no longer match is respawned.
pub(crate) fn sync_stair_proxies(commands: &mut Commands, colliders: &[(usize, Collider, Transform)], live: &mut Vec<(usize, Entity, bool)>, landed: usize, online: bool, tag: Option<TierMember>) {
    let retag = stair_retag();
    live.retain(|(i, e, shared)| {
        if colliders.get(*i).is_some_and(|(sec, _, _)| *sec < landed) && (*shared == online || !retag) {
            return true;
        }
        commands.entity(*e).try_despawn();
        false
    });
    for (i, (sec, col, tf)) in colliders.iter().enumerate().filter(|(_, (sec, _, _))| *sec < landed) {
        if live.iter().any(|(l, _, _)| *l == i) {
            continue;
        }
        let mut e = if online { spawn_shared_stair_collider(commands, *sec, col.clone(), *tf) } else { commands.spawn((Name::new(format!("stair collider s{sec}")), RigidBody::Static, col.clone(), *tf, LevelEntity, LevelCollider, ObjectOwned)) };
        if let Some(tag) = tag {
            e.insert(tag);
        }
        live.push((i, e.id(), online));
    }
}

/// A stair proxy the server simulates too (online): `SharedCollider` goes in the **same bundle** as
/// `ObjectOwned`. rc92: it was inserted by a later command, but `net::tag_client_only_collider`
/// runs as `ObjectOwned` is added (the spawn command), saw no `SharedCollider` yet and tagged the
/// proxy client-only — so the predicted player fell through every flight the server stood it on
/// (owner log 2026-11-17 10:03: climbing with `grounded=0 anim=Fall`, 54-145 rollbacks per 5 s).
pub fn spawn_shared_stair_collider<'a>(commands: &'a mut Commands, sec: usize, col: Collider, tf: Transform) -> EntityCommands<'a> {
    commands.spawn((Name::new(format!("stair collider s{sec}")), RigidBody::Static, col, tf, LevelEntity, LevelCollider, SharedCollider, ObjectOwned))
}

// ---------------------------------------------------------------------------
// Skeletal parts
// ---------------------------------------------------------------------------

/// Per clip set (main clip, then extras): (graph, node, duration, extra nodes) once retargeted by joint name.
type ClipEntry = Option<(Handle<AnimationGraph>, AnimationNodeIndex, f32, Vec<(AnimationNodeIndex, f32)>)>;
#[derive(Default)]
struct ClipCache(HashMap<Vec<AssetId<Gltf>>, ClipEntry>);

fn bind_skeletal(
    mut commands: Commands,
    settings: Res<ObjectSettings>,
    mut q: Query<(Entity, &mut SkeletalPart, Option<&ChildOf>)>,
    loops: Query<(), With<LoopAnim>>,
    holds: Query<&HoldPose>,
    children: Query<&Children>,
    names: Query<&Name>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    mut clips: ResMut<Assets<AnimationClip>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    server: Res<AssetServer>,
    mut cache: Local<ClipCache>,
    ranges: Query<&bevy::camera::visibility::VisibilityRange>,
    mesh_q: Query<(), With<Mesh3d>>,
) {
    for (e, mut sk, parent) in &mut q {
        if sk.bound || !sk.ready {
            continue;
        }
        // The part's draw distance onto the scene's meshes (VisibilityRange isn't inherited).
        if let Some(r) = parent.and_then(|p| ranges.get(p.parent()).ok()) {
            for d in children.iter_descendants(e).filter(|d| mesh_q.contains(*d)) {
                commands.entity(d).insert(r.clone());
            }
        }
        let Some(clip_glb) = sk.clip.clone().filter(|_| settings.skeletal) else {
            sk.bound = true; // a posed skeletal prop (armour, busts), or `OPENHL_SKELETAL=0`: bind pose only
            continue;
        };
        if !server.is_loaded_with_dependencies(&clip_glb) {
            if server.load_state(&clip_glb).is_failed() {
                sk.bound = true;
            }
            continue;
        }
        // Extra clips (armour idle breaks) load with the main one; a failed one is dropped.
        let mut extras: Vec<Handle<Gltf>> = vec![];
        let mut pending = false;
        for x in &sk.extra {
            if server.is_loaded_with_dependencies(x) {
                extras.push(x.clone());
            } else if !server.load_state(x).is_failed() {
                pending = true;
            }
        }
        if pending {
            continue;
        }
        let key: Vec<AssetId<Gltf>> = std::iter::once(clip_glb.id()).chain(extras.iter().map(Handle::id)).collect();
        let entry = cache.0.entry(key).or_insert_with(|| {
            let mut retarget_one = |gh: &Handle<Gltf>| -> Option<(Handle<AnimationClip>, f32)> {
                let g = gltfs.get(gh)?;
                let h = g.animations.first()?.clone();
                let map = retarget::target_names(g, &nodes);
                let mut clip = clips.get_mut(&h)?;
                let (hit, unknown) = retarget::retarget_clip(&mut clip, &map);
                let dur = clip.duration();
                debug!("objects: clip {:?} retargeted: {hit} tracks ({unknown} unresolved), {dur:.2} s", h.path());
                Some((h, dur))
            };
            let (h, dur) = retarget_one(&clip_glb)?;
            let (mut graph, node) = AnimationGraph::from_clip(h);
            let root = graph.root;
            let mut more = vec![];
            for x in &extras {
                if let Some((xh, xd)) = retarget_one(x) {
                    more.push((graph.add_clip(xh, 1.0, root), xd));
                }
            }
            Some((graphs.add(graph), node, dur, more))
        });
        let Some((graph, node, dur, more)) = entry.clone() else {
            sk.bound = true;
            continue;
        };
        for d in children.iter_descendants(e) {
            if let Ok(n) = names.get(d) {
                commands.entity(d).insert((retarget::bone_id(n.as_str()), AnimatedBy(e)));
            }
        }
        let mut player = AnimationPlayer::default();
        player.start(node).pause();
        // Main-thread pass: the meshes this rig deforms (for `prop_seen`).
        commands.entity(e).insert(AnimMeshes(children.iter_descendants(e).filter(|d| mesh_q.contains(*d)).collect()));
        let looping = parent.is_some_and(|p| loops.contains(p.parent()));
        let armour = !more.is_empty();
        // A held pose (`HoldPose`): the clip's last frame (or its first).
        let time = match parent.and_then(|p| holds.get(p.parent()).ok()) {
            Some(h) if h.at_end => (dur - 1e-3).max(0.0),
            _ => 0.0,
        };
        commands.entity(e).insert((player, AnimationGraphHandle(graph), ObjectAnim { node, extra: more, duration: dur.max(1e-3), time, looping, applied: None, lod_stride: 0, reach: 0.0 }));
        if armour {
            commands.entity(e).insert(super::magic::ArmourIdle::new(sk.cycle));
        }
        sk.bound = true;
    }
}

fn drive_anims(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    clock: Res<AmbientClock>,
    focus: Res<Focus>,
    mut q: Query<(Entity, &mut ObjectAnim, &mut AnimationPlayer, &GlobalTransform, Option<&AnimMeshes>), Without<super::magic::ArmourIdle>>,
    mut frame: Local<u32>,
    seen: PropSeen,
    mut stats: ResMut<PropAnimStats>,
) {
    let t = clock.now(&time, &settings);
    *frame = frame.wrapping_add(1);
    let view = seen.view();
    // Looping props past the distance their mesh is drawn at (`view_range`'s default, 80 m + margin)
    // skip the seek: invisible either way, and the pose is a pure function of the clock so it
    // catches up on return. Staircase sections (not looping) are always driven.
    let far2 = cull_radius("animated").powi(2);
    for (e, mut a, mut p, gt, meshes) in &mut q {
        if a.looping {
            if a.reach == 0.0 {
                a.reach = seen.reach(meshes, gt.translation()).unwrap_or(0.0);
            }
            let d2 = focus.pos().map(|f| (gt.translation().distance(f) - a.reach).max(0.0).powi(2));
            if d2.is_some_and(|d2| far2.is_finite() && d2 > far2) {
                // Main-thread pass: also stop the clip. Left active (paused at its last seek),
                // `animate_targets` re-applied that same pose to every joint every frame: the five
                // Merlin Trial vine rigs ~490 m from the Grounds were ~2.3k joint writes a frame.
                if far_stop_enabled() && p.animation(a.node).is_some() {
                    p.stop(a.node);
                }
                continue;
            }
            // Main-thread pass: nothing of it (mesh or shadow) was drawn last frame and it is not
            // near the camera's view: no seek; the clip stops so its joints keep their pose and
            // `animate_targets` / transform propagation leave them alone. The pose is a pure
            // function of the shared clock, so it is exact again the frame it is seen.
            if !seen.seen(&view, meshes, gt.translation()) {
                stats.skipped += 1;
                if p.animation(a.node).is_some() {
                    p.stop(a.node);
                }
                continue;
            }
            stats.posed += 1;
            // Render lead v14: distant looping props pose at a lower rate (staggered per entity).
            // Animating writes every joint's Transform, and those changes drive
            // `propagate_parent_transforms` over the props' tier meshes (render-71: 6.6k joints,
            // 832 meshes a frame, mostly swinging lights). Off frames the clip is stopped, so the
            // joints keep their pose and aren't marked changed.
            // A big rig (the giant pendulum, the gears) moves metres a step: every frame while seen.
            let stride = if a.reach > BIG_RIG_M { 1 } else { d2.map_or(1, |d2| anim_lod_stride(d2, a.lod_stride)) };
            a.lod_stride = stride;
            if stride > 1 && (frame.wrapping_add(e.index_u32())) % stride != 0 {
                if p.animation(a.node).is_some() {
                    p.stop(a.node);
                }
                continue;
            }
            // Looping props run on the shared clock: the same frame on every client.
            a.time = t.rem_euclid(a.duration as f64) as f32;
        }
        let t = a.time;
        if !a.looping && held_pose(&mut a, &mut p, t) {
            continue;
        }
        let anim = match p.animation_mut(a.node) {
            Some(x) => x,
            None => p.start(a.node).pause(),
        };
        anim.set_seek_time(t);
    }
}

/// `OPENHL_PROP_FAR_STOP=0`: a looping prop / armour idle past its distance budget keeps its
/// paused clip active (re-applied every frame, as before). Same pose either way.
pub fn far_stop_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PROP_FAR_STOP").map_or(true, |v| v.trim() != "0"))
}


/// The meshes an `ObjectAnim` rig deforms (its scene's `Mesh3d` descendants), recorded at bind.
#[derive(Component, Default)]
pub struct AnimMeshes(pub Vec<Entity>);

/// Looping props / armour idles posed and skipped (off view) since the last census line.
#[derive(Resource, Default)]
pub struct PropAnimStats {
    pub posed: u64,
    pub skipped: u64,
}

/// A rig reaching further than this (m) from its root is posed every frame it is seen.
const BIG_RIG_M: f32 = 6.0;

/// Always posed within this distance (m) of the camera: a near prop swinging into view on a
/// fast turn never shows a stale frame.
const PROP_SEEN_NEAR_M: f32 = 8.0;

/// `OPENHL_PROP_ANIM_SEEN=0`: looping props and armour idles are posed whether seen or not (before).
pub fn prop_seen_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PROP_ANIM_SEEN").map_or(true, |v| v.trim() != "0"))
}

/// The active 3D camera's position and frustum (last frame's: `update_frusta` runs in PostUpdate).
pub struct SeenView(Option<(Vec3, bevy::camera::primitives::Frustum)>);

/// Whether a looping prop was seen: any of its meshes drawn by some view last frame (camera or a
/// shadow cascade: `ViewVisibility`), any mesh's bounds (grown by a margin for camera turns)
/// inside the camera's frustum, or the prop within [`PROP_SEEN_NEAR_M`]. Unknown = seen.
#[derive(bevy::ecs::system::SystemParam)]
pub struct PropSeen<'w, 's> {
    cams: Query<'w, 's, (&'static GlobalTransform, &'static Camera, &'static bevy::camera::primitives::Frustum), With<Camera3d>>,
    meshes: Query<'w, 's, (&'static ViewVisibility, &'static GlobalTransform, Option<&'static bevy::camera::primitives::Aabb>), Without<ObjectAnim>>,
}

impl PropSeen<'_, '_> {
    pub fn view(&self) -> SeenView {
        SeenView(self.cams.iter().find(|(_, c, _)| c.is_active).map(|(t, _, f)| (t.translation(), f.clone())))
    }

    pub fn seen(&self, view: &SeenView, meshes: Option<&AnimMeshes>, at: Vec3) -> bool {
        if !prop_seen_enabled() {
            return true;
        }
        let (Some((cam, frustum)), Some(meshes)) = (&view.0, meshes) else { return true };
        if meshes.0.is_empty() || at.distance_squared(*cam) < PROP_SEEN_NEAR_M * PROP_SEEN_NEAR_M {
            return true;
        }
        let mut known = false;
        for &m in &meshes.0 {
            let Ok((vv, gt, aabb)) = self.meshes.get(m) else { continue };
            known = true;
            if vv.get() {
                return true;
            }
            let Some(aabb) = aabb else { return true };
            let (scale, _, _) = gt.to_scale_rotation_translation();
            let center = gt.transform_point(Vec3::from(aabb.center));
            let radius = Vec3::from(aabb.half_extents).length() * scale.abs().max_element() * 1.25 + 1.0;
            if frustum.intersects_sphere(&bevy::camera::primitives::Sphere { center: center.into(), radius }, true) {
                return true;
            }
        }
        // No mesh found (despawned / not yet spawned): pose it.
        !known
    }

    /// How far the rig's meshes reach from `at` (its root): the farthest edge of their bounds.
    /// `None` until every mesh has its bounds.
    pub fn reach(&self, meshes: Option<&AnimMeshes>, at: Vec3) -> Option<f32> {
        let mut reach = None::<f32>;
        for &m in &meshes?.0 {
            let (_, gt, aabb) = self.meshes.get(m).ok()?;
            let aabb = aabb?;
            let (scale, _, _) = gt.to_scale_rotation_translation();
            let edge = gt.transform_point(Vec3::from(aabb.center)).distance(at) + Vec3::from(aabb.half_extents).length() * scale.abs().max_element();
            reach = Some(reach.map_or(edge, |r| r.max(edge)));
        }
        reach
    }
}

/// Census (`OPENHL_PERF_CENSUS=1` / `OPENHL_FRAME_PHASES=1` / `OPENHL_PERF_PHASES=1`), every 10 s:
/// looping props / armour idles posed vs skipped (not seen) per frame, and the biggest rigs by
/// animated joint count (object id, clip, distance, seen).
#[allow(clippy::type_complexity)]
pub fn prop_anim_census(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut frames: Local<u32>,
    mut stats: ResMut<PropAnimStats>,
    rigs: Query<(Entity, &ObjectAnim, &SkeletalPart, &GlobalTransform, Option<&AnimMeshes>, Has<super::magic::ArmourIdle>)>,
    joints: Query<(&AnimatedBy, Ref<Transform>)>,
    players: Query<&AnimationPlayer>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    objects: Query<&WorldObject>,
    seen: PropSeen,
) {
    *frames += 1;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| ["OPENHL_PERF_CENSUS", "OPENHL_FRAME_PHASES", "OPENHL_PERF_PHASES"].iter().any(|k| std::env::var(k).is_ok_and(|v| v == "1"))) {
        return;
    }
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 10.0;
    let f = (*frames).max(1) as f64;
    *frames = 0;
    let view = seen.view();
    let cam = view.0.as_ref().map(|(c, _)| *c);
    // Big rigs (posed every frame while seen, `BIG_RIG_M`), whatever their joint count.
    let big: Vec<String> = rigs
        .iter()
        .filter(|(_, a, ..)| a.reach > BIG_RIG_M)
        .map(|(e, a, sk, gt, meshes, _)| {
            let id = parents.iter_ancestors(e).find_map(|p| objects.get(p).ok()).map_or("?", |o| o.id.as_str());
            let clip = sk.clip.as_ref().and_then(|h| h.path()).map_or("-".to_owned(), |p| p.to_string());
            let d = cam.map_or(-1.0, |c| (gt.translation().distance(c) - a.reach).max(0.0));
            let p = gt.translation();
            format!("{id} [{clip}] at ({:.0}, {:.0}, {:.0}) reach {:.0} m, stride {}, {d:.0} m{}", p.x, p.y, p.z, a.reach, a.lod_stride, if seen.seen(&view, meshes, gt.translation()) { " seen" } else { " unseen" })
        })
        .collect();
    let mut v: Vec<(usize, String)> = rigs
        .iter()
        .map(|(e, a, sk, gt, meshes, armour)| {
            let mine: Vec<bool> = children.iter_descendants(e).filter_map(|d| joints.get(d).ok().filter(|(b, _)| b.0 == e).map(|(_, t)| t.is_changed())).collect();
            let n = mine.len();
            let changed = mine.iter().filter(|c| **c).count();
            let active = players.get(e).map_or(0, |p| p.playing_animations().count());
            let id = parents.iter_ancestors(e).find_map(|p| objects.get(p).ok()).map_or("?", |o| o.id.as_str());
            let clip = sk.clip.as_ref().and_then(|h| h.path()).map_or("-".to_owned(), |p| p.to_string());
            let d = cam.map_or(-1.0, |c| gt.translation().distance(c));
            let p = gt.translation();
            (n, format!("{id} [{clip}] {n} joints ({changed} changed, stride {}, {active} active) at ({:.0}, {:.0}, {:.0}) {d:.0} m{}{}{}", a.lod_stride, p.x, p.y, p.z, if a.looping { " loop" } else { "" }, if armour { " armour" } else { "" }, if seen.seen(&view, meshes, gt.translation()) { " seen" } else { " unseen" }))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    info!(
        "objects: prop anims: {} rigs, posed {:.1}/frame, skipped (not seen) {:.1}/frame | biggest: {} | big rigs: {}",
        v.len(),
        stats.posed as f64 / f,
        stats.skipped as f64 / f,
        v.iter().take(6).map(|x| x.1.as_str()).collect::<Vec<_>>().join(" | "),
        if big.is_empty() { "none".to_owned() } else { big.join(" | ") }
    );
    *stats = PropAnimStats::default();
}

/// Render lead v14: update every `n`th frame for a looping prop `d2` (squared m) from the focus
/// (the local player, else the camera): 1 inside 20 m, 2 to 40 m, 4 beyond (HL's URO does the
/// same for distant skeletal meshes). A prop changes band only 1.5 m past an edge, so one standing
/// at the edge doesn't flip rates; the pose is a function of the shared clock, so a rate change
/// never jumps it. Only `ObjectAnim` looping props use this: never characters or held poses.
/// `OPENHL_ANIM_LOD=0` = every frame.
fn anim_lod_stride(d2: f32, prev: u32) -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_ANIM_LOD").map_or(true, |v| v != "0")) {
        return 1;
    }
    const HYST: f32 = 1.5;
    let band = |d: f32| if d < 20.0 { 1 } else if d < 40.0 { 2 } else { 4 };
    let d = d2.max(0.0).sqrt();
    let want = band(d);
    if prev == 0 || want == prev {
        return want;
    }
    // Move only if the band still differs 1.5 m further along (towards `want`).
    let probe = if want > prev { d - HYST } else { d + HYST };
    if band(probe) == want { want } else { prev }
}

/// Render lead v13: true when a non-looping clip's seek time hasn't moved since it was applied.
/// The frame after it was applied the clip is stopped (the joints keep that pose and
/// `animate_targets` leaves them alone); a new seek time restarts it paused at that time.
/// `OPENHL_HOLD_STOPS_ANIM=0` keeps re-seeking every frame (as before).
fn held_pose(a: &mut ObjectAnim, p: &mut AnimationPlayer, t: f32) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_HOLD_STOPS_ANIM").map_or(true, |v| v != "0")) {
        return false;
    }
    if a.applied == Some(t) {
        if p.animation(a.node).is_some() {
            p.stop(a.node);
        }
        return true;
    }
    a.applied = Some(t);
    false
}


#[cfg(test)]
mod anim_lod_tests {
    use super::anim_lod_stride;

    /// Main-thread pass: the off-view gate's systems initialise without access conflicts and run
    /// on an empty world; a rig with no recorded meshes or no camera counts as seen.
    #[test]
    fn trial_vines_loop_unless_held() {
        if std::env::var("OPENHL_TRIAL_VINES_HOLD").is_ok() {
            return;
        }
        assert_eq!(super::trial_vines_hold("BP_Sphinx_Puzzle_C_Part_C"), None, "loop by default");
        assert_eq!(super::trial_vines_hold("BP_Sphinx_Puzzle_D_Ball"), None);
        assert_eq!(super::trial_vines_hold("BP_Sphinx_Lumos_Puzzle_C"), None);
        assert_eq!(super::trial_vines_hold("SkeletalMeshActor"), None);
    }

    #[test]
    fn prop_seen_systems_initialise_in_world() {
        use bevy::prelude::*;
        let mut world = World::new();
        world.init_resource::<super::PropAnimStats>();
        world.init_resource::<Time>();
        world.init_resource::<Time<Real>>();
        world.insert_resource(super::super::ObjectSettings::from_env());
        world.init_resource::<super::AmbientClock>();
        world.init_resource::<super::Focus>();
        let mut sched = Schedule::default();
        sched.add_systems((super::drive_anims, super::prop_anim_census, super::super::magic::armour_idle));
        sched.initialize(&mut world).expect("prop anim systems initialise");
        sched.run(&mut world);
        let mut state = bevy::ecs::system::SystemState::<super::PropSeen>::new(&mut world);
        let seen = state.get(&world).expect("PropSeen params");
        let view = seen.view();
        assert!(seen.seen(&view, None, Vec3::ZERO), "no camera: seen");
        assert!(seen.seen(&view, Some(&super::AnimMeshes(vec![])), Vec3::splat(1000.0)), "no meshes: seen");
    }

    /// rc90: the door swing planner (avian spatial query + the door / leaf queries) has no access
    /// conflict.
    #[test]
    fn door_swing_systems_initialise_in_world() {
        use bevy::prelude::*;
        let mut w = World::new();
        IntoSystem::into_system(super::plan_door_swings).initialize(&mut w);
        IntoSystem::into_system(super::doors).initialize(&mut w);
    }

    /// rc90: HL's `C_Door_Open` while opening, `C_Door_Close` while closing, and a reversal
    /// mid-swing continues from the drawn pose (no jump).
    #[test]
    fn a_door_reverses_mid_swing_without_a_jump() {
        use bevy::prelude::*;
        let c = |keys: Vec<(f32, f32, f32, f32, &str)>| super::CurveJson { keys: keys.into_iter().map(|(t, v, a, b, m)| (t, v, a, b, m.to_owned())).collect() };
        let open = c(vec![(0.0, 0.0, 0.0629, 0.0629, "cubic"), (0.5, 0.9, 0.877, 0.877, "cubic"), (1.0, 1.0, 0.0424, 0.0424, "cubic")]);
        let close = c(vec![(0.0, 0.0, 0.0026, 0.0026, "cubic"), (1.0, 1.0, -0.0117, -0.0117, "cubic")]);
        let mut d = super::Door {
            leaf: Entity::PLACEHOLDER,
            collider: None,
            alpha: 0.5,
            sign: 1.0,
            swing_deg: 90.0,
            curve: Some(open),
            open_s: 1.0,
            close_curve: Some(close),
            close_s: 1.0,
            spec: shared::door_swing::SwingSpec::default(),
            probe: None,
            rest: Transform::IDENTITY,
            planned: true,
            k: 0.0,
            closing: false,
            leaf_center: Vec3::ZERO,
            away_s: 0.0,
            cull_m: f32::INFINITY,
            exterior: false,
        };
        let k = d.eased(0.5);
        assert!((k - 0.9).abs() < 1e-3, "{k}");
        d.closing = true;
        let a = d.alpha_for(k);
        assert!((d.eased(a) - k).abs() < 1e-3, "close curve picks up at {k}: alpha {a}");
        assert!(a > 0.5, "the close curve is slower near open: more swing time left ({a})");
        assert_eq!(d.alpha_for(0.0), 0.0);
        assert_eq!(d.alpha_for(1.0), 1.0);
        // Shut and open ends are exact on both curves.
        assert!(d.eased(0.0).abs() < 1e-3 && (d.eased(1.0) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn near_props_animate_every_frame_far_ones_less() {
        let sq = |d: f32| d * d;
        assert_eq!(anim_lod_stride(sq(10.0), 0), 1);
        assert_eq!(anim_lod_stride(sq(30.0), 0), 2);
        assert_eq!(anim_lod_stride(sq(70.0), 0), 4);
        // Hysteresis: just past an edge keeps the old rate, well past it switches.
        assert_eq!(anim_lod_stride(sq(20.5), 1), 1);
        assert_eq!(anim_lod_stride(sq(22.0), 1), 2);
        assert_eq!(anim_lod_stride(sq(19.5), 2), 2);
        assert_eq!(anim_lod_stride(sq(18.0), 2), 1);
        assert_eq!(anim_lod_stride(sq(41.0), 2), 2);
        assert_eq!(anim_lod_stride(sq(42.0), 2), 4);
    }
}

#[cfg(test)]
mod stair_tests {
    use super::*;

    /// rc93 regression at the owner's stuck position (log 2026-11-17 12:57-12:58, rc92: on
    /// `UpperMiddle` at (87.82, 17.5, -112.79) the server stood the body while the prediction
    /// fell through, `grounded=0 anim=Fall`, until they quit). `staircases` initialises in a World
    /// and, online, a flight that streamed in built before `net::npcs` copied the server's phase
    /// onto it ends up with server-simulated proxies (`SharedCollider`), not the client-only ones
    /// its first frames spawned. The observer that tags client-only colliders lives in `net`
    /// (`stair_layer_tests`); here the marker is checked.
    #[test]
    fn a_built_flight_streamed_in_before_its_server_phase_gets_shared_proxies() {
        if !stair_retag() || shared::ambient::stair_landed_only() {
            return;
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(ObjectSettings { stairs: None, ..ObjectSettings::from_env() }).init_resource::<AmbientClock>().add_systems(Update, staircases);
        let at = Transform::from_xyz(87.82, 17.0, -112.79);
        let colliders = (0..5).flat_map(|s| (0..2).map(move |_| (s, Collider::cuboid(2.0, 0.2, 2.0), at))).collect();
        let st = Staircase {
            sections: vec![Entity::PLACEHOLDER; 5],
            colliders,
            live_colliders: vec![],
            trigger: Vec3::new(82.88, 20.0, -110.7),
            radius: 8.0,
            t: 0.0,
            dir: 1.0,
            hold: 0.0,
            clip_s: 2.4,
            stagger_s: 0.18,
            tier: None,
        };
        let total = st.total();
        let e = app.world_mut().spawn(Staircase { t: total, ..st }).id();
        let shared_count = |app: &mut App| app.world_mut().query_filtered::<(), (With<Collider>, With<SharedCollider>)>().iter(app.world()).count();
        let count = |app: &mut App| app.world_mut().query::<&Collider>().iter(app.world()).count();
        // Joined (the predicted tick runs), the tier is in, the server's phase is not on the object yet.
        app.world_mut().resource_mut::<AmbientClock>().predicted_tick = Some(184_500.0);
        app.world_mut().resource_mut::<AmbientClock>().server = Some(184_500.0 / shared::movement::TICK_HZ);
        app.update();
        app.update();
        assert_eq!(count(&mut app), 10, "the local build's proxies");
        assert_eq!(shared_count(&mut app), 0, "not server-simulated before the phase is known");
        // `net::npcs::apply_stairs` finds the object: the server holds the flight built.
        app.world_mut().entity_mut(e).insert(ServerStair(shared::ambient::StairPhase { built: true, since_tick: 181_807, from_s: 0.0 }));
        app.update();
        app.update();
        assert_eq!(count(&mut app), 10, "one proxy per part, no duplicates");
        assert_eq!(shared_count(&mut app), 10, "every proxy of the built flight is server-simulated once its phase is in");
        // The server lets it come apart: gone once fully apart at the predicted tick.
        app.world_mut().entity_mut(e).insert(ServerStair(shared::ambient::StairPhase { built: false, since_tick: 184_500, from_s: total }));
        app.update();
        assert_eq!(shared_count(&mut app), 10, "solid until fully apart");
        app.world_mut().resource_mut::<AmbientClock>().predicted_tick = Some(184_500.0 + (total as f64 + 0.5) * shared::movement::TICK_HZ);
        app.update();
        app.update();
        assert_eq!(count(&mut app), 0, "apart: no proxies");
    }
}
