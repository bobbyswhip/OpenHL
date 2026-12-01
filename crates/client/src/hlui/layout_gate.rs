//! UI layout gate (main-thread pass, 2026-10-31).
//!
//! Bevy's `ui_layout_system` (the only system in `UiSystems::Layout`) walks every node of every
//! UI root twice a frame (children sync, then geometry) even when nothing changed: 1.13 ms of
//! single-threaded `PostUpdate` with the HL HUD's ~2.6k nodes on the Grounds. Its inputs are the
//! nodes' `Node`, `ContentSize`, `ComputedUiRenderTargetInfo`, `UiTransform`, `ScrollPosition`,
//! `Outline`, `LayoutConfig`, `IgnoreScroll`, the UI hierarchy and `UiScale`. This gate runs the
//! set only on a frame where one of them changed (a `Node` only when its value differs from the
//! last one seen: HUD code that rewrites an identical `Node` no longer costs a layout), and once a
//! second regardless as a safety net. Everything the system reads is compared against its own
//! last run, so a skipped frame is caught up exactly on the next run.
//!
//! `OPENHL_UI_LAYOUT_GATE=0`: layout every frame (Bevy's default).

use bevy::{
    ecs::entity::EntityHashMap,
    prelude::*,
    ui::{ComputedUiRenderTargetInfo, ContentSize, IgnoreScroll, LayoutConfig, ScrollPosition, UiScale, UiSystems, UiTransform},
};

/// Safety net: layout at least this often (s) even with no detected change.
const FALLBACK_S: f32 = 1.0;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_UI_LAYOUT_GATE").map_or(true, |v| v.trim() != "0"))
}

/// Frames seen, layout runs and fallback runs since the last census line (a run condition must
/// be read-only, so atomics rather than a resource).
/// [frames, runs, fallback, then the run reasons: node value, removal, other input, hierarchy,
/// scale, `ContentSize`, `UiTransform`].
static STATS: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

fn bump(i: usize) {
    STATS[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn register(app: &mut App) {
    app.add_systems(Last, log_gate);
    if enabled() {
        app.configure_sets(PostUpdate, UiSystems::Layout.run_if(layout_needed));
    }
}

/// Census (`OPENHL_PERF_CENSUS` / `OPENHL_FRAME_PHASES` / `OPENHL_PERF_PHASES` = 1), every 10 s.
fn log_gate(time: Res<Time<Real>>, mut next: Local<f32>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| ["OPENHL_PERF_CENSUS", "OPENHL_FRAME_PHASES", "OPENHL_PERF_PHASES"].iter().any(|k| std::env::var(k).is_ok_and(|v| v == "1"))) {
        return;
    }
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 10.0;
    let [frames, runs, fallback, node, gone, input, hier, scale, content, xform] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9].map(|i| STATS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    info!(
        "hlui: layout gate {}: {runs} layouts in {frames} frames ({fallback} by the 1 s fallback) | frames with: Node value {node}, UI removal {gone}, other input {input} (ContentSize {content}, UiTransform {xform}), hierarchy {hier}, UiScale {scale}",
        if enabled() { "on" } else { "off" }
    );
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn layout_needed(
    mut prev: Local<EntityHashMap<Node>>,
    changed_nodes: Query<(Entity, &Node), Changed<Node>>,
    inputs: Query<
        (),
        Or<(
            Changed<ContentSize>,
            Changed<ComputedUiRenderTargetInfo>,
            Changed<UiTransform>,
            Changed<ScrollPosition>,
            Changed<Outline>,
            Changed<LayoutConfig>,
            Changed<IgnoreScroll>,
        )>,
    >,
    hierarchy: Query<(), (With<Node>, Or<(Changed<Children>, Changed<ChildOf>)>)>,
    ui_nodes: Query<(), With<Node>>,
    (content, xform): (Query<(), Changed<ContentSize>>, Query<(), Changed<UiTransform>>),
    mut removed_nodes: RemovedComponents<Node>,
    mut removed_children: RemovedComponents<Children>,
    mut removed_parents: RemovedComponents<ChildOf>,
    scale: Option<Res<UiScale>>,
    time: Res<Time<Real>>,
    mut last_run: Local<Option<f32>>,
) -> bool {
    bump(0);
    // Value check for every changed `Node` (all of them: the cache must stay current).
    let mut need = false;
    for (e, node) in &changed_nodes {
        match prev.get_mut(&e) {
            Some(p) if p == node => {}
            Some(p) => {
                *p = node.clone();
                need = true;
            }
            None => {
                prev.insert(e, node.clone());
                need = true;
            }
        }
    }
    // Drain every removal reader (no short-circuit: their cursors must advance). `Children` /
    // `ChildOf` removals count only on live UI nodes (a re-parent or a last child gone); any other
    // entity's despawn in the world (effects, NPC pieces) is not a layout input, and a despawned UI
    // node shows up as a `Node` removal.
    let mut gone = 0usize;
    for e in removed_nodes.read() {
        prev.remove(&e);
        gone += 1;
    }
    gone += removed_children.read().filter(|e| ui_nodes.contains(*e)).count();
    gone += removed_parents.read().filter(|e| ui_nodes.contains(*e)).count();
    let input = !inputs.is_empty();
    let hier = !hierarchy.is_empty();
    let scaled = scale.is_some_and(|s| s.is_changed());
    for (i, hit) in [(3, need), (4, gone > 0), (5, input), (6, hier), (7, scaled), (8, input && !content.is_empty()), (9, input && !xform.is_empty())] {
        if hit {
            bump(i);
        }
    }
    need |= gone > 0 || input || hier || scaled;
    let now = time.elapsed_secs();
    let due = last_run.is_none_or(|t| now - t >= FALLBACK_S);
    if due && !need {
        bump(2);
    }
    if need || due {
        *last_run = Some(now);
        bump(1);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> (World, Schedule) {
        let mut w = World::new();
        w.init_resource::<Time<Real>>();
        w.init_resource::<Runs>();
        let mut s = Schedule::default();
        s.add_systems(count.run_if(layout_needed));
        (w, s)
    }

    #[derive(Resource, Default)]
    struct Runs(u32);

    fn count(mut r: ResMut<Runs>) {
        r.0 += 1;
    }

    /// Initialises in a World; runs on new / changed-in-value nodes, not on identical rewrites.
    #[test]
    fn gate_runs_on_value_changes_only() {
        let (mut w, mut s) = world();
        s.initialize(&mut w).expect("layout gate initialises");
        let e = w.spawn(Node { width: Val::Px(10.0), ..default() }).id();
        s.run(&mut w);
        assert_eq!(w.resource::<Runs>().0, 1, "first frame (and a new node) lays out");
        // Rewriting the same value: no layout (the fallback is 1 s away in real time; the clock
        // here does not advance).
        *w.get_mut::<Node>(e).unwrap() = Node { width: Val::Px(10.0), ..default() };
        s.run(&mut w);
        assert_eq!(w.resource::<Runs>().0, 1, "identical Node rewrite: skipped");
        w.get_mut::<Node>(e).unwrap().width = Val::Px(12.0);
        s.run(&mut w);
        assert_eq!(w.resource::<Runs>().0, 2, "a real change lays out");
        s.run(&mut w);
        assert_eq!(w.resource::<Runs>().0, 2, "nothing changed: skipped");
        w.entity_mut(e).despawn();
        s.run(&mut w);
        assert_eq!(w.resource::<Runs>().0, 3, "a removed node lays out");
    }
}
