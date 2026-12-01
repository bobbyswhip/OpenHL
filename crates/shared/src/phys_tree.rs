//! Paced static collider-tree optimisation (client and server).
//!
//! render-27 (a trace of a /tp arrival in Hogsmeade): avian's `block_on_optimize_trees` took up to
//! 451 ms in one physics step, and the fixed loop then ran 4–5 catch-up steps. That gave the
//! 431–692 ms arrival hitches.
//!
//! Every collider added to a tree is inserted into its BVH at once (`ColliderTree::add_proxy`,
//! `insert_primitive`) and also queued in `moved_proxies` for a quality pass. A tier arrival
//! inserts thousands of static colliders in a few steps. That pushes the queued share past avian's
//! Adaptive thresholds (0.15 reinsert, 0.45 partial), so it rebuilds the whole static BVH (~69k
//! colliders in an Overland tile). The rest of the step then waits for that rebuild, even with
//! `optimize_in_place` and async tasks on, because `EndOptimize` blocks on it.
//!
//! Inserted primitives are already valid in the BVH; the pass only tightens them. So each step,
//! the static and standalone trees keep at most [`MAX_QUEUED`] queued proxies, and never more
//! than [`MAX_RATIO`] of the tree. Avian then always takes the cheap reinsert path. The rest stay
//! where insertion put them. That only means a slightly looser static tree near freshly streamed
//! areas, which costs little for static-vs-character queries.
//!
//! The dynamic and kinematic trees are untouched (their proxies really move).
//! Avian clears `moved_proxies` after every step and removes deleted proxies from it itself, so
//! truncating it holds no stale ids.
//! `OPENHL_PHYS_TREE_PACE=0` restores avian's own behaviour.

use avian3d::{
    collider_tree::{ColliderTreeSystems, ColliderTrees},
    collision::broad_phase::BroadPhaseSystems,
    prelude::*,
};
use bevy::prelude::*;

/// Most queued (moved or new) proxies a static tree keeps per step.
pub const MAX_QUEUED: usize = 512;
/// The queue never exceeds this share of the tree (below avian's 0.15 reinsert threshold).
pub const MAX_RATIO: f32 = 0.1;

pub struct PhysTreePacePlugin;

impl Plugin for PhysTreePacePlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("OPENHL_PHYS_TREE_PACE").is_ok_and(|v| v == "0") {
            return;
        }
        app.add_systems(
            PhysicsSchedule,
            pace_static_tree_optimization.in_set(BroadPhaseSystems::Last).before(ColliderTreeSystems::BeginOptimize),
        );
    }
}

/// How many queued proxies a tree of `proxies` keeps.
pub fn queue_cap(proxies: usize) -> usize {
    MAX_QUEUED.min(((proxies as f32 * MAX_RATIO) as usize).max(1))
}

fn pace_static_tree_optimization(trees: Option<ResMut<ColliderTrees>>, mut dropped: Local<(u64, f32)>, time: Res<Time<Real>>) {
    let Some(mut trees) = trees else { return };
    let trees = &mut *trees;
    for tree in [&mut trees.static_tree, &mut trees.standalone_tree] {
        let cap = queue_cap(tree.proxies.len());
        if tree.moved_proxies.len() > cap {
            dropped.0 += (tree.moved_proxies.len() - cap) as u64;
            tree.moved_proxies.truncate(cap);
        }
    }
    let now = time.elapsed_secs();
    if dropped.0 > 0 && now - dropped.1 >= 10.0 {
        info!("phys tree: {} static collider(s) inserted without a quality pass in the last 10 s (paced arrival)", dropped.0);
        *dropped = (0, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_stays_under_the_reinsert_threshold() {
        assert_eq!(queue_cap(69_000), MAX_QUEUED);
        assert_eq!(queue_cap(2_000), 200);
        assert_eq!(queue_cap(3), 1);
        assert!((queue_cap(10_000) as f32) / 10_000.0 < 0.15);
    }

    /// The system's params are valid in a world (startup-conflict rule).
    #[test]
    fn system_initialises() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<Time<Real>>();
        world.run_system_once(pace_static_tree_optimization).expect("params valid");
    }
}
