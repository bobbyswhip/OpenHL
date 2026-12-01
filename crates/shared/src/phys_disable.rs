//! Keeps avian 0.7's broad-phase `BODY_DISABLED` proxy flag in step with [`RigidBodyDisabled`]
//! (RC57 gate crash, `scratch\notes\seatpin-crash-protocol.md`).
//!
//! Avian sets the flag in one observer on `Discard<RigidBodyDisabled>` from
//! `Has<RigidBodyDisabled>` (`collider_tree/update.rs`, "Case 11"). `Discard` does not fire when the
//! component is first added, and when it is removed the component is still there, so the flag is
//! never set on disable and is set (to "disabled") on enable. After one disable / enable cycle every
//! collider of the body carries `BODY_DISABLED` while the body is live.
//!
//! The broad phase creates each new pair of such a collider with `GENERATE_CONSTRAINTS` off. The
//! narrow phase sees a live body, turns it on and raises `STARTED_GENERATING_CONSTRAINTS`; if the
//! pair is already touching, its "started touching" branch adds the manifolds to the constraint
//! graph and the island and leaves that flag set. The next manifold-count change on the pair then
//! takes the "started generating" branch: every manifold is added again (handle indices past
//! `manifolds.len()`) and the contact is linked into its island a second time. The solver's
//! `prepare_contact_constraints` then indexes past the manifolds (`plugin.rs:398`, "len is 1 but
//! the index is 1") and the island lists are corrupt (`islands/mod.rs:620`).
//!
//! The NPC seat pin (`population::steer`) is the first code that toggles `RigidBodyDisabled` on live
//! bodies. Seated students stand up in a batch on a schedule change; their capsules overlap the
//! bench and desk trimeshes, so they touch at once and their manifold counts change as they walk off.
//!
//! Fix: two observers set the flag from the actual edge (`Add` -> on, `Remove` -> off; `Remove` runs
//! after avian's `Discard` observer, so it has the last word). `OPENHL_PHYS_DISABLE_FLAG_FIX=0`
//! leaves avian's own (crash-prone) behaviour, for A/B only.
//!
//! Second defect (pvpbots pass, 2026-10-31, `scratch\notes\pvpbots-protocol.md`): the narrow
//! phase's "started touching" branch adds a pair's manifolds but leaves
//! `STARTED_GENERATING_CONSTRAINTS` set, so the next manifold-count change adds them again. Any pair
//! that turns constraint generation on while not touching, or in the step it starts touching,
//! is exposed. In avian 0.7 the only live route found is the stale `BODY_DISABLED` flag above:
//! `Sensor` add / remove (`on_add_sensor` / `on_remove_sensor` drop the collider's pairs and the
//! broad phase rebuilds them), `ColliderDisabled` door toggles, `CollisionLayers` swaps and a body
//! added to a bare collider all rebuild pairs with the right flags
//! (`tests::runtime_toggles_never_count_a_contact_twice`). Guard: after the narrow phase, the flag
//! is cleared on every active pair. That is exactly what it means then: a touching pair was just
//! added by one of the two branches, and a pair that is not touching yet is added by "started
//! touching" when it touches, so the flag is never needed past the narrow phase.
//! `OPENHL_PHYS_STARTED_GEN_FIX=0` leaves avian's own.

use avian3d::{
    collider_tree::{ColliderTreeProxyFlags, ColliderTreeProxyKey, ColliderTrees},
    collision::{contact_types::ContactPairFlags, narrow_phase::NarrowPhaseSystems},
    prelude::*,
};
use bevy::prelude::*;

/// Keeps the collider-tree `BODY_DISABLED` flag equal to "the body has `RigidBodyDisabled`", and
/// clears avian's leftover `STARTED_GENERATING_CONSTRAINTS` after each narrow phase. Add it before
/// or after `PhysicsPlugins`: the guard system is registered in `finish`.
pub struct BodyDisableFlagPlugin;

impl Plugin for BodyDisableFlagPlugin {
    fn build(&self, app: &mut App) {
        if !crate::social::env_on("OPENHL_PHYS_DISABLE_FLAG_FIX") {
            info!("phys: OPENHL_PHYS_DISABLE_FLAG_FIX=0, avian's own RigidBodyDisabled proxy flag (stale after re-enable)");
            return;
        }
        add_flag_fix(app);
    }

    fn finish(&self, app: &mut App) {
        if !crate::social::env_on("OPENHL_PHYS_STARTED_GEN_FIX") {
            info!("phys: OPENHL_PHYS_STARTED_GEN_FIX=0, avian's own STARTED_GENERATING_CONSTRAINTS handling (a pair can be added twice)");
            return;
        }
        add_started_generating_guard(app);
    }
}

fn add_flag_fix(app: &mut App) {
    app.add_observer(flag_on_disable).add_observer(flag_on_enable);
}

fn add_started_generating_guard(app: &mut App) {
    app.init_resource::<StartedGeneratingCleared>();
    app.add_systems(PhysicsSchedule, clear_started_generating.in_set(NarrowPhaseSystems::Last));
}

/// The second defect's guard (module doc): no active pair keeps `STARTED_GENERATING_CONSTRAINTS`
/// past the narrow phase. Counts what it cleared on a touching pair (one that "started touching"
/// added this step, the double-add case) in [`StartedGeneratingCleared`].
fn clear_started_generating(mut graph: ResMut<ContactGraph>, mut cleared: ResMut<StartedGeneratingCleared>) {
    let graph = graph.bypass_change_detection();
    for pair in graph.iter_active_mut() {
        if pair.flags.contains(ContactPairFlags::STARTED_GENERATING_CONSTRAINTS) {
            pair.flags.remove(ContactPairFlags::STARTED_GENERATING_CONSTRAINTS);
            if pair.flags.contains(ContactPairFlags::TOUCHING) {
                cleared.0 += 1;
            }
        }
    }
}

/// How many touching pairs the guard saved from a second add (diagnostics and tests).
#[derive(Resource, Default, Debug, Clone, Copy)]
pub struct StartedGeneratingCleared(pub u64);

fn flag_on_disable(
    trigger: On<Add, RigidBodyDisabled>,
    bodies: Query<&RigidBodyColliders>,
    keys: Query<&ColliderTreeProxyKey, Without<ColliderDisabled>>,
    trees: Option<ResMut<ColliderTrees>>,
) {
    set_flag(trigger.entity, true, &bodies, &keys, trees);
}

fn flag_on_enable(
    trigger: On<Remove, RigidBodyDisabled>,
    bodies: Query<&RigidBodyColliders>,
    keys: Query<&ColliderTreeProxyKey, Without<ColliderDisabled>>,
    trees: Option<ResMut<ColliderTrees>>,
) {
    set_flag(trigger.entity, false, &bodies, &keys, trees);
}

fn set_flag(
    body: Entity,
    disabled: bool,
    bodies: &Query<&RigidBodyColliders>,
    keys: &Query<&ColliderTreeProxyKey, Without<ColliderDisabled>>,
    trees: Option<ResMut<ColliderTrees>>,
) {
    let (Some(mut trees), Ok(colliders)) = (trees, bodies.get(body)) else { return };
    for collider in colliders.iter() {
        let Ok(&key) = keys.get(collider) else { continue };
        if key == ColliderTreeProxyKey::PLACEHOLDER {
            continue;
        }
        if let Some(proxy) = trees.get_proxy_mut(key)
            && proxy.collider == collider
        {
            proxy.flags.set(ColliderTreeProxyFlags::BODY_DISABLED, disabled);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use avian3d::dynamics::solver::constraint_graph::ConstraintGraph;
    use bevy::time::TimeUpdateStrategy;

    use super::*;

    fn app(fix: bool) -> App {
        app_with(fix, fix)
    }

    /// A physics app with the flag fix (observers) and / or the started-generating guard.
    fn app_with(flag_fix: bool, guard: bool) -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 64.0)));
        if flag_fix {
            add_flag_fix(&mut app);
        }
        if guard {
            add_started_generating_guard(&mut app);
        }
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app
    }

    fn body_flag(app: &App, collider: Entity) -> bool {
        let key = *app.world().get::<ColliderTreeProxyKey>(collider).unwrap();
        app.world().resource::<ColliderTrees>().get_proxy(key).unwrap().flags.contains(ColliderTreeProxyFlags::BODY_DISABLED)
    }

    /// Every manifold handle in the constraint graph points at a manifold its pair has.
    fn handles_valid(app: &App) -> bool {
        let graph = app.world().resource::<ConstraintGraph>();
        let contacts = app.world().resource::<ContactGraph>();
        graph.colors.iter().flat_map(|c| c.manifold_handles.iter()).all(|h| {
            contacts.get_by_id(h.contact_id).is_some_and(|(_, pair)| h.manifold_index < pair.manifolds.len())
        })
    }

    /// A floor of `n` 1 m boxes in one static compound (one pair, one manifold per box touched),
    /// like a streamed region's trimesh under a bench.
    fn floor(w: &mut World, x0: f32, n: usize) -> Entity {
        let parts = (0..n).map(|i| (Vec3::new(x0 + i as f32 + 0.5, -0.5, 0.0), Quat::IDENTITY, Collider::cuboid(1.0, 1.0, 4.0))).collect();
        w.spawn((RigidBody::Static, Collider::compound(parts), Transform::default())).id()
    }

    /// The seat pin's sequence: a capsule settles on the floor, is disabled (sat down), more floor
    /// streams in and a far region unloads (collider despawn), it is enabled (stood up) and walks off
    /// across the floor's seams (manifold count 1 -> 2 -> 1 ...), then is disabled and enabled again.
    /// Returns (flag after the first enable, every step's handles valid).
    fn seat_pin_sequence(fix: bool) -> (bool, bool) {
        seat_pin_sequence_with(app(fix))
    }

    fn seat_pin_sequence_with(mut app: App) -> (bool, bool) {
        let w = app.world_mut();
        floor(w, -2.0, 8);
        let far = w.spawn((RigidBody::Static, Collider::cuboid(4.0, 1.0, 4.0), Transform::from_xyz(200.0, 0.0, 0.0))).id();
        let npc = w
            .spawn((RigidBody::Dynamic, Collider::capsule(0.3, 1.0), LockedAxes::ROTATION_LOCKED, Transform::from_xyz(0.2, 0.8, 0.0)))
            .id();
        let mut valid = true;
        let mut step = |app: &mut App, n: usize, vx: f32| {
            for _ in 0..n {
                if vx != 0.0 {
                    let mut v = app.world_mut().get_mut::<LinearVelocity>(npc).unwrap();
                    v.0.x = vx;
                }
                app.update();
                valid &= handles_valid(app);
            }
        };
        step(&mut app, 40, 0.0);
        // Sit down.
        app.world_mut().entity_mut(npc).insert(RigidBodyDisabled);
        step(&mut app, 10, 0.0);
        // A region streams in beside it and a far one unloads in the same frames.
        floor(app.world_mut(), 6.0, 4);
        app.world_mut().entity_mut(far).despawn();
        step(&mut app, 5, 0.0);
        // Stand up and walk off over the seams.
        app.world_mut().entity_mut(npc).remove::<RigidBodyDisabled>();
        step(&mut app, 2, 0.0);
        let flag_after_enable = body_flag(&app, npc);
        step(&mut app, 120, 2.0);
        // Sit and stand once more, then walk back.
        app.world_mut().entity_mut(npc).insert(RigidBodyDisabled);
        step(&mut app, 10, 0.0);
        app.world_mut().entity_mut(npc).remove::<RigidBodyDisabled>();
        step(&mut app, 120, -2.0);
        (flag_after_enable, valid)
    }

    /// Avian 0.7 alone: after a disable / enable cycle the body's proxy still says "disabled"
    /// (if this starts failing, avian fixed Case 11 and the plugin can go).
    #[test]
    fn avian_leaves_the_flag_set_after_enable() {
        let mut app = app(false);
        let npc = app.world_mut().spawn((RigidBody::Dynamic, Collider::capsule(0.3, 1.0), Transform::from_xyz(0.0, 5.0, 0.0))).id();
        app.update();
        assert!(!body_flag(&app, npc));
        app.world_mut().entity_mut(npc).insert(RigidBodyDisabled);
        app.update();
        assert!(!body_flag(&app, npc), "avian: not set on the first disable");
        app.world_mut().entity_mut(npc).remove::<RigidBodyDisabled>();
        app.update();
        assert!(body_flag(&app, npc), "avian: set on enable (stale)");
    }

    /// With the plugin the flag follows the component both ways, and the seat pin's sequence keeps
    /// every constraint handle inside its pair's manifolds (no solver panic).
    #[test]
    fn seat_pin_sequence_keeps_avian_consistent() {
        let (flag, valid) = seat_pin_sequence(true);
        assert!(!flag, "enabled body's proxy is not flagged disabled");
        assert!(valid, "constraint handles stay within their manifolds");
    }

    /// The same sequence without the plugin is the RC57 crash: the solver panics in
    /// `prepare_contact_constraints` (or the handles are already out of range).
    #[test]
    fn seat_pin_sequence_without_the_fix_breaks_avian() {
        let r = std::panic::catch_unwind(|| seat_pin_sequence(false));
        match r {
            // Debug builds stop at avian's `add_contact` assert (the contact linked twice), release
            // builds at the solver's out-of-range manifold index.
            Err(_) => {}
            Ok((flag, valid)) => {
                assert!(flag, "stale flag");
                assert!(!valid, "without the fix the sequence should corrupt the constraint graph");
            }
        }
    }

    /// A runtime toggle of ours on a capsule by the compound floor (no gravity, so it stays
    /// where it is put), then it lands and walks over the seams and back. Returns (pairs left
    /// flagged `STARTED_GENERATING_CONSTRAINTS` after the toggle, it touched the floor after
    /// landing, every handle stayed valid).
    fn toggle_route(route: &str, guard: bool) -> (usize, bool, bool) {
        let mut app = app_with(true, guard);
        app.insert_resource(Gravity(Vec3::ZERO));
        let w = app.world_mut();
        let fl = floor(w, -2.0, 8);
        // 0.75: the capsule's foot 0.05 m into the floor (touching); 0.95: 0.15 m above (AABBs overlap).
        let (touching, near) = (Transform::from_xyz(0.2, 0.75, 0.0), Transform::from_xyz(0.2, 0.95, 0.0));
        let body = (RigidBody::Dynamic, Collider::capsule(0.3, 1.0), LockedAxes::ROTATION_LOCKED);
        let npc = match route {
            // The buried inferius (`server::enemies`, `OPENHL_INFERI_SENSOR`) rising.
            "sensor_touching" => w.spawn((body, Sensor, touching)).id(),
            "sensor_near" => w.spawn((body, Sensor, near)).id(),
            // A body given to a bare collider.
            "attach_near" => w.spawn((Collider::capsule(0.3, 1.0), near)).id(),
            "attach_touching" => w.spawn((Collider::capsule(0.3, 1.0), touching)).id(),
            // Dungeon entry / exit (`server::dungeons::layer_of`), spell doors / worldfx / dungeon doors.
            "layers_touching" | "door_touching" => w.spawn((body, touching)).id(),
            // The seat pin standing up next to a bench.
            "enable_near" => w.spawn((body, RigidBodyDisabled, near)).id(),
            other => panic!("route {other}"),
        };
        let mut valid = true;
        let mut step = |app: &mut App, n: usize, v: Vec3| {
            for _ in 0..n {
                if v != Vec3::ZERO
                    && let Some(mut lv) = app.world_mut().get_mut::<LinearVelocity>(npc)
                {
                    lv.0 = v;
                }
                app.update();
                valid &= handles_valid(app);
            }
        };
        step(&mut app, 20, Vec3::ZERO);
        match route {
            "sensor_touching" | "sensor_near" => {
                app.world_mut().entity_mut(npc).remove::<Sensor>();
            }
            "attach_near" | "attach_touching" => {
                app.world_mut().entity_mut(npc).insert((RigidBody::Dynamic, LockedAxes::ROTATION_LOCKED));
            }
            "layers_touching" => {
                app.world_mut().entity_mut(npc).insert(CollisionLayers::new(1u32 << 3, 1u32 << 3));
                step(&mut app, 3, Vec3::ZERO);
                app.world_mut().entity_mut(npc).insert(CollisionLayers::default());
            }
            "door_touching" => {
                app.world_mut().entity_mut(fl).insert(ColliderDisabled);
                step(&mut app, 3, Vec3::ZERO);
                app.world_mut().entity_mut(fl).remove::<ColliderDisabled>();
            }
            _ => {
                app.world_mut().entity_mut(npc).remove::<RigidBodyDisabled>();
            }
        }
        step(&mut app, 2, Vec3::ZERO);
        let flagged = app.world().resource::<ContactGraph>().iter_active().filter(|p| p.flags.contains(ContactPairFlags::STARTED_GENERATING_CONSTRAINTS)).count();
        step(&mut app, 30, Vec3::new(0.0, -1.0, 0.0));
        let landed = app.world().resource::<ContactGraph>().iter_active_touching().count() > 0;
        step(&mut app, 150, Vec3::new(2.0, -0.5, 0.0));
        step(&mut app, 150, Vec3::new(-2.0, -0.5, 0.0));
        (flagged, landed, valid)
    }

    /// The second defect's suspected routes (module doc), with avian alone past the flag fix: each
    /// rebuilds its pairs with the right flags, so none leaves a pair "started generating" and
    /// nothing is counted twice (if one starts failing, an avian update opened a route and the
    /// guard is what holds).
    #[test]
    fn runtime_toggles_never_count_a_contact_twice() {
        for route in ["sensor_touching", "sensor_near", "attach_near", "attach_touching", "enable_near", "layers_touching", "door_touching"] {
            let (flagged, landed, valid) = toggle_route(route, false);
            assert_eq!(flagged, 0, "{route}: a pair left started-generating");
            assert!(valid, "{route}: a constraint handle past its pair's manifolds");
            // (attach_touching's bare collider was inside the floor's speculative band, so it pops up.)
            assert!(landed || route == "attach_touching", "{route}: the capsule reached the floor again");
            assert!(toggle_route(route, true).2, "{route} with the guard");
        }
    }

    /// The guard alone (no flag fix) holds the RC57 seat-pin sequence: the stale flag still makes
    /// the pairs start generating as they start touching, and they are added once.
    #[test]
    fn started_generating_guard_alone_holds_the_seat_pin_sequence() {
        let mut app = app_with(false, true);
        app.update();
        let (flag, valid) = seat_pin_sequence_with(app);
        assert!(flag, "avian's stale flag is still there (no flag fix)");
        assert!(valid, "every pair added once");
    }

    /// The guard's system initialises with avian's narrow phase and counts the pairs it saved.
    #[test]
    fn started_generating_guard_initialises_and_counts() {
        let r = std::panic::catch_unwind(|| {
            let mut app = app_with(false, true);
            let w = app.world_mut();
            floor(w, -2.0, 4);
            let npc = w.spawn((RigidBody::Dynamic, Collider::capsule(0.3, 1.0), LockedAxes::ROTATION_LOCKED, Transform::from_xyz(0.2, 0.8, 0.0))).id();
            for _ in 0..20 {
                app.update();
            }
            app.world_mut().entity_mut(npc).insert(RigidBodyDisabled);
            app.update();
            app.world_mut().entity_mut(npc).remove::<RigidBodyDisabled>();
            for _ in 0..20 {
                app.update();
            }
            app.world().resource::<StartedGeneratingCleared>().0
        });
        assert!(r.expect("no panic") >= 1, "the stale-flag pair was caught on its first touching step");
    }

    /// Initialise rule: the observers' params are valid in a physics world, and they tolerate a body
    /// with no colliders and a despawn while disabled.
    #[test]
    fn observers_initialise_in_world() {
        let mut app = app(true);
        let bare = app.world_mut().spawn((RigidBody::Dynamic, Transform::default())).id();
        let npc = app.world_mut().spawn((RigidBody::Dynamic, Collider::capsule(0.3, 1.0), Transform::from_xyz(0.0, 5.0, 0.0))).id();
        app.update();
        app.world_mut().entity_mut(bare).insert(RigidBodyDisabled);
        app.world_mut().entity_mut(npc).insert(RigidBodyDisabled);
        app.update();
        assert!(body_flag(&app, npc), "flag set on the first disable");
        app.world_mut().entity_mut(bare).remove::<RigidBodyDisabled>();
        app.world_mut().entity_mut(npc).despawn();
        app.update();
        app.update();
    }
}
