//! Set loading/compilation and the per-frame state machine.

use std::collections::HashMap;

use bevy::{
    animation::AnimatedBy,
    app::AnimationSystems,
    gltf::GltfNode,
    prelude::*,
};

use super::{
    AnimSet, Locomotion,
    def::{Cond, LoadedDef, Motion, Param},
    retarget,
};

/// Most states blended at once (current + fading-out ones). Older fades are
/// dropped when a new transition would exceed it.
const MAX_LAYERS: usize = 4;

pub(super) fn build(app: &mut App, sets: &[(LoadedDef, String)], on_demand: &[String]) {
    // rc164-mem3: a set named in `on_demand` loads when its first character appears, unless it
    // shares a clip file with another set (a shared, stripped glb could not compile it again).
    let files: Vec<Vec<String>> = sets.iter().map(|(d, src)| d.def.clips.iter().map(|c| clip_path(src, &c.file)).collect()).collect();
    let shared = shares_files(&files);
    let demand = on_demand_enabled();
    let lib = AnimLibrary {
        sets: sets
            .iter()
            .enumerate()
            .map(|(i, (d, src))| SetRt {
                name: d.name.clone(),
                def: d.clone(),
                source: src.clone(),
                gltfs: vec![],
                status: Status::NotStarted,
                compiled: None,
                on_demand: demand && !shared[i] && on_demand.contains(&d.name),
                shared: shared[i],
                wanted: false,
                stripped: false,
                last_used: 0.0,
                requested: None,
            })
            .collect(),
    };
    let n = lib.sets.iter().filter(|s| s.on_demand).count();
    if n > 0 {
        info!("anim: {n} of {} sets load on demand and are released {:.0} s after their last character (OPENHL_ANIM_ON_DEMAND=0 = all preloaded)", lib.sets.len(), hold_s());
        app.add_systems(bevy::app::SpawnScene, gate_scenes.before(bevy::world_serialization::world_instance_spawner)).add_systems(Update, release_idle_sets.before(start_loads));
    }
    app.insert_resource(lib)
        .add_systems(Update, (start_loads, compile_sets, strip_set_glbs, attach).chain())
        .add_systems(PostUpdate, (idle_fidgets, drive, drive_overlays).chain().before(AnimationSystems));
}

/// Wall time (ns) spent in this module's per-frame systems (`idle_fidgets`, `drive`, `drive_overlays`)
/// since the last [`take_machine_ns`]: the NPC cost log's "machine" figure (npcperf, 2026-10-11).
static MACHINE_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn add_machine_ns(t0: std::time::Instant) {
    MACHINE_NS.fetch_add(t0.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Machine time (ns) since the last call (diagnostics).
pub(crate) fn take_machine_ns() -> u64 {
    MACHINE_NS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Idle fidgets
// ---------------------------------------------------------------------------

/// Overlays named `idle_fidget_*` in a set are its idle breaks (biped / npc: HL's
/// `Hu_BM_IdleBreak_LF_*`, which start and end in the `Hu_BM_LF_Idle` stance).
const FIDGET_PREFIX: &str = "idle_fidget_";

/// Per character: how long it has stood idle and quiet, and when its next fidget is due.
#[derive(Component)]
struct IdleFidget {
    quiet: f32,
    next: f32,
    count: u32,
}

/// Seconds of standing idle before a character's next fidget (`k`-th, seeded per entity):
/// 3-9 s for the first, then 6-16 s, like HL's avatar idle breaks.
fn fidget_wait(seed: u32, k: u32) -> f32 {
    let h = seed.wrapping_mul(2_654_435_761).wrapping_add(k.wrapping_mul(40_503)).rotate_left(13).wrapping_mul(2_246_822_519);
    let u = (h >> 8) as f32 / (1u32 << 24) as f32;
    if k == 0 { 3.0 + 6.0 * u } else { 6.0 + 10.0 * u }
}

/// How fast (s) a running idle fidget fades out once the character moves (or leaves the ground).
const FIDGET_CUT_S: f32 = 0.2;

/// Player emotes and interaction clips (`crate::social`, `biped.ron` `emote_*` / `interact_*`) are
/// standing, full-body clips: like a fidget, moving cuts them (an emote cancels on movement).
const MOVE_CUT_PREFIXES: [&str; 2] = ["emote_", "interact_"];

/// An emote or interaction clip is not cut by movement in its first this-many seconds: E pressed
/// (or a harvest granted) while the character still coasts to a stop would otherwise cut the pick
/// before it showed (trailer8: the bend-down harvest was cut 30 ms in, on arrival at the plant).
const MOVE_CUT_GRACE_S: f32 = 0.5;

/// `OPENHL_EMOTE_MOVE_CUT=0`: emotes and interaction clips play to their end even while moving.
fn emote_move_cut() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_EMOTE_MOVE_CUT"))
}

/// HL's characters never stand frozen in the base idle: after a few seconds standing still they
/// shift their weight, look around, roll their shoulders (the LF idle breaks). Any character on a
/// set with `idle_fidget_*` overlays (players, remote players, NPCs) plays one of them now and
/// then while it stands on the ground with nothing else layered (no cast, Protego, task hold or
/// reaction). Moving or anything layered resets the wait, so fidgets never cut into combat or a
/// station task.
///
/// A fidget runs to its end only while the character keeps standing: the moment it moves (or
/// leaves the ground / its stance) the fidget is cut ([`OverlayState::cut_fidgets`]). Fidgets are
/// FULL-body overlays that claim ~99.9 % of the pose (`drive_overlays`' `w / (1 - Σw)`), and two
/// of HL's idle breaks are long (`Look_LR_Interest` 12.3 s, `Look_LR_Sbtl` 8.6 s): left to run,
/// a player who started walking a few seconds into one slid along at jog speed in a standing
/// look-around pose with the machine correctly in `Locomotion` (owner, RC27 2026-10-13 17:03:10:
/// `idle_fidget_5` started, jogging 17:03:15.1-19.7 inside it: "I'm walking without moving").
fn idle_fidgets(
    mut commands: Commands,
    time: Res<Time>,
    lib: Res<AnimLibrary>,
    mut q: Query<(Entity, &AnimSm, Option<&Locomotion>, Option<&mut OverlayState>, Option<&mut super::AnimOverlay>, Option<&mut IdleFidget>)>,
    mut logged: Local<u32>,
) {
    let t0 = std::time::Instant::now();
    let dt = time.delta_secs();
    for (e, sm, loc, mut state, req, fidget) in &mut q {
        let Some(set) = lib.compiled(sm.set) else { continue };
        let n = set.overlays.iter().filter(|o| o.name.starts_with(FIDGET_PREFIX)).count();
        if n == 0 {
            continue;
        }
        let seed = e.index().index();
        let Some(mut f) = fidget else {
            commands.entity(e).try_insert(IdleFidget { quiet: 0.0, next: fidget_wait(seed, 0), count: 0 });
            continue;
        };
        let still = loc.is_some_and(|l| {
            l.ground_speed < 0.15
                && (l.grounded || sm.supported())
                && !l.seated
                && l.mode == shared::flight::MoveMode::Ground
                && l.phase == shared::flight::MovePhase::None
                && l.wading < 0.1
                && (l.vertical_speed.abs() < 0.5 || sm.supported())
        });
        if !still
            && let Some(s) = state.as_deref_mut()
            && s.cut_fidgets(&set.overlays) > 0
            && *logged < 40
        {
            *logged += 1;
            info!("anim: entity {e} ({}) moved: idle fidget cut", lib.sets[sm.set].name);
        }
        let busy = state.as_deref().is_some_and(|s| !s.active.is_empty() || s.held_req.is_some()) || req.as_ref().is_some_and(|r| r.hold.is_some() || r.play.is_some());
        if !still || busy {
            f.quiet = 0.0;
            continue;
        }
        f.quiet += dt;
        if f.quiet < f.next {
            continue;
        }
        let k = (fidget_wait(seed ^ 0x5bd1_e995, f.count + 1) * 1000.0) as usize % n;
        let Some(name) = set.overlays.iter().filter(|o| o.name.starts_with(FIDGET_PREFIX)).nth(k).map(|o| o.name.clone()) else { continue };
        if *logged < 40 {
            *logged += 1;
            info!("anim: entity {e} ({}) idle fidget {} (#{})", lib.sets[sm.set].name, name, f.count + 1);
        }
        match req {
            Some(mut r) => r.play = Some(name),
            None => {
                commands.entity(e).try_insert(super::AnimOverlay { play: Some(name), hold: None });
            }
        }
        f.count += 1;
        f.quiet = 0.0;
        f.next = fidget_wait(seed, f.count);
    }
    add_machine_ns(t0);
}

// ---------------------------------------------------------------------------
// M6 overlays
// ---------------------------------------------------------------------------

/// Running overlays of one character (added on first use).
#[derive(Component, Default)]
pub(crate) struct OverlayState {
    active: Vec<ActiveOverlay>,
    /// The `AnimOverlay::hold` currently honoured.
    held_req: Option<usize>,
    /// Overlay nodes given a weight last frame: the only ones to zero this frame (npcperf: zeroing all
    /// ~56 of an NPC set's overlay nodes was a hash lookup each, per rig per frame).
    weighted: Vec<AnimationNodeIndex>,
}

impl OverlayState {
    /// The overlays playing now (name, weight, clip time), for diagnostics (`npc-anim` log).
    pub(crate) fn playing(&self, lib: &AnimLibrary, sm: &AnimSm) -> Vec<(String, f32, f32)> {
        let Some(set) = lib.compiled(sm.set) else { return vec![] };
        self.active.iter().map(|a| (set.overlays[a.idx].name.clone(), a.weight, a.time)).collect()
    }

    /// The character moved: every idle fidget (and player emote / interaction clip,
    /// [`MOVE_CUT_PREFIXES`]) still playing fades out over [`FIDGET_CUT_S`] (see [`idle_fidgets`]).
    /// Returns how many were cut this call.
    fn cut_fidgets(&mut self, overlays: &[OverlayRt]) -> usize {
        let mut n = 0;
        let cuts = |o: &OverlayRt, a: &ActiveOverlay| {
            o.name.starts_with(FIDGET_PREFIX) || (emote_move_cut() && MOVE_CUT_PREFIXES.iter().any(|p| o.name.starts_with(p)) && a.time - o.start >= MOVE_CUT_GRACE_S)
        };
        for a in self.active.iter_mut().filter(|a| !a.cut && overlays.get(a.idx).is_some_and(|o| cuts(o, a))) {
            a.leaving = true;
            a.cut = true;
            n += 1;
        }
        n
    }

    /// One frame of every running overlay: advance its clip time, fade it in / out, chain the
    /// `then` overlays, drop the faded-out ones.
    fn step(&mut self, overlays: &[OverlayRt], dt: f32) {
        let mut chain = vec![];
        for a in &mut self.active {
            let o = &overlays[a.idx];
            a.time += dt * o.speed;
            if a.time >= o.end {
                if o.looping {
                    a.time = o.start + (a.time - o.start).rem_euclid((o.end - o.start).max(1e-3));
                } else if let Some(next) = o.then.filter(|_| !a.leaving) {
                    a.time = o.end;
                    a.leaving = true;
                    chain.push((next, a.held));
                } else {
                    a.time = o.end;
                    // A held one-shot freezes on its last frame; others fade out.
                    if !a.held {
                        a.leaving = true;
                    }
                }
            }
            let out = if a.cut { o.blend_out.min(FIDGET_CUT_S) } else { o.blend_out };
            a.weight = if a.leaving {
                (a.weight - dt / out.max(1e-3)).max(0.0)
            } else {
                (a.weight + dt / o.blend_in.max(1e-3)).min(1.0)
            };
        }
        for (next, held) in chain {
            self.active.push(ActiveOverlay { idx: next, time: overlays[next].start, weight: 1.0, leaving: false, held, cut: false });
        }
        self.active.retain(|a| !(a.leaving && a.weight <= 0.0));
        while self.active.len() > 3 {
            self.active.remove(0);
        }
    }
}

#[derive(Clone, Copy)]
struct ActiveOverlay {
    idx: usize,
    time: f32,
    weight: f32,
    /// Fading out (finished or released).
    leaving: bool,
    /// Started by `AnimOverlay::hold` (stays until released).
    held: bool,
    /// An idle fidget cut short because the character moved: fades over [`FIDGET_CUT_S`].
    cut: bool,
}

/// Plays requested overlays over the state machine: weight `w` of an overlay
/// becomes `w / (1 - Σw)` against the locomotion's total of 1 (the root blend
/// normalises), i.e. exactly fraction `w` of the bones it animates.
type OverlayQuery<'a> = (Entity, &'a AnimSm, &'a mut AnimationPlayer, Option<&'a mut super::AnimOverlay>, Option<&'a mut OverlayState>);

fn drive_overlays(
    mut commands: Commands,
    time: Res<Time>,
    lib: Res<AnimLibrary>,
    mut q: Query<OverlayQuery>,
    seeks: Query<&super::OverlaySeek>,
    phases: Query<&super::OverlayPhase>,
    scales: Query<&super::AnimTimeScale>,
) {
    let t0 = std::time::Instant::now();
    let frame_dt = time.delta_secs();
    for (e, sm, mut player, req, state) in &mut q {
        // HL `CharacterTimeDilation` (Arresto Momentum): this character's clock.
        let dt = scales.get(e).map_or(frame_dt, |s| frame_dt * s.0.clamp(0.0, 4.0));
        let Some(set) = lib.compiled(sm.set) else { continue };
        if set.overlays.is_empty() {
            continue;
        }
        let Some(mut state) = state else {
            if req.is_some() {
                commands.entity(e).insert(OverlayState::default());
            }
            continue;
        };
        // `a|b|c`: the first overlay this set has (per-spell casts fall back to the generic ones).
        let find = |n: &str| n.split('|').find_map(|n| set.overlays.iter().position(|o| o.name == n));
        let start = |state: &mut OverlayState, idx: usize, held: bool| {
            for a in &mut state.active {
                a.leaving = true;
            }
            let seek = seeks.get(e).map_or(0.0, |s| s.0);
            let (o_start, o_end) = (set.overlays[idx].start, set.overlays[idx].end);
            // A held start on the shared clock: that far into the clip (wrapped), blending in.
            let phased = if held && seek <= 0.0 { phases.get(e).ok().map(|p| p.0.rem_euclid(((o_end - o_start) as f64).max(1e-3)) as f32) } else { None };
            let t0 = match phased {
                Some(p) => (o_start + p).min(o_end - 1e-3),
                None => (o_start + seek).min(o_end - 1e-3),
            };
            state.active.push(ActiveOverlay { idx, time: t0, weight: if seek > 0.0 { 1.0 } else { 0.0 }, leaving: false, held, cut: false });
        };
        if let Some(mut req) = req {
            if let Some(name) = req.play.take() {
                match find(&name) {
                    Some(i) => start(&mut state, i, false),
                    None => warn!("entity {e}: no overlay '{name}'"),
                }
            }
            // Held overlay: (re)start when the request changes, release when cleared.
            let want = req.hold.as_deref().and_then(find);
            if want != state.held_req {
                if seeks.contains(e) {
                    // `start` below reads the seek; drop it afterwards.
                    commands.entity(e).remove::<super::OverlaySeek>();
                }
                for a in state.active.iter_mut().filter(|a| a.held) {
                    a.leaving = true;
                }
                if let Some(i) = want {
                    start(&mut state, i, true);
                }
                state.held_req = want;
            }
        }
        // Advance, fade, chain.
        state.step(&set.overlays, dt);
        // Weights: overlays share the fraction they claim from the locomotion.
        let total: f32 = state.active.iter().map(|a| a.weight).sum::<f32>().min(0.999);
        // Every overlay node is weight 0 except the ones weighted last frame (attach starts them all
        // at 0, and only this system weights them).
        let mut weighted = std::mem::take(&mut state.weighted);
        for &n in &weighted {
            if let Some(a) = player.animation_mut(n) {
                a.set_weight(0.0);
            }
        }
        weighted.clear();
        for a in &state.active {
            let w = a.weight / (1.0 - total);
            let node = set.overlays[a.idx].node;
            put(&mut player, node, w, a.time);
            weighted.push(node);
        }
        state.weighted = weighted;
    }
    add_machine_ns(t0);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    NotStarted,
    Loading,
    Ready,
    Failed,
}

/// All registered animation sets and their compiled runtime data.
#[derive(Resource)]
pub struct AnimLibrary {
    sets: Vec<SetRt>,
}

struct SetRt {
    name: String,
    def: LoadedDef,
    source: String,
    gltfs: Vec<Handle<Gltf>>,
    status: Status,
    compiled: Option<Compiled>,
    /// rc164-mem3: loads when a character asks for it ([`gate_scenes`]) and is released when none
    /// has used it for [`hold_s`] ([`release_idle_sets`]). `false` = loaded at start, for the session.
    on_demand: bool,
    /// Some clip file of this set is also another set's.
    shared: bool,
    /// On demand: a character needs it (cleared when the set is released).
    wanted: bool,
    /// Its clip glbs keep only their animations ([`strip_set_glbs`]).
    stripped: bool,
    /// On demand: `Time<Real>` seconds when a character last had this set.
    last_used: f32,
    /// On demand: when the load was asked for (logged once it is ready).
    requested: Option<std::time::Instant>,
}

/// The asset path of a set's clip file.
fn clip_path(source: &str, file: &str) -> String {
    format!("{source}://{}", file.replace('\\', "/"))
}

/// Per set: does any of its clip files also belong to another set?
fn shares_files(sets: &[Vec<String>]) -> Vec<bool> {
    (0..sets.len()).map(|i| sets[i].iter().any(|f| sets.iter().enumerate().any(|(j, o)| j != i && o.contains(f)))).collect()
}

/// `OPENHL_ANIM_ON_DEMAND=0`: every registered set loads at start and stays for the session (the
/// rc163 behaviour). Default: creature sets load when the first creature of the kind appears.
pub(crate) fn on_demand_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_ANIM_ON_DEMAND").map_or(true, |v| v.trim() != "0"))
}

/// Seconds an on-demand set stays loaded after its last character is gone (`OPENHL_ANIM_HOLD_S`,
/// default 120): long enough that walking away from a creature and back does not load it twice.
fn hold_s() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_ANIM_HOLD_S").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s >= 0.0).unwrap_or(120.0))
}

/// A character's scene, withheld until its on-demand animation set is ready ([`gate_scenes`]).
#[derive(Component)]
pub(crate) struct HeldScene(pub(crate) Handle<bevy::world_serialization::WorldAsset>);

/// rc164-mem3, no T-pose with on-demand sets: a character whose set is not compiled yet does not
/// get its scene. Runs in `SpawnScene` right before Bevy's spawner, every frame: the
/// `WorldAssetRoot` of an un-attached character with an on-demand set that is not ready moves
/// into [`HeldScene`] (the handle stays alive, so the mesh keeps loading) and the set is asked
/// for; once the set is ready (or failed: the character then stands unanimated, as before) the
/// root goes back and the rig spawns, and [`attach`] binds it as it always did. The rig can
/// therefore never be drawn before its animations exist.
fn gate_scenes(
    mut commands: Commands,
    mut lib: ResMut<AnimLibrary>,
    time: Res<Time<Real>>,
    new: Query<(Entity, &AnimSet, &bevy::world_serialization::WorldAssetRoot), Without<AnimSm>>,
    held: Query<(Entity, &AnimSet, &HeldScene)>,
) {
    let now = time.elapsed_secs();
    for (e, set, root) in &new {
        let Some(si) = lib.index_of(&set.0) else { continue };
        let s = &lib.sets[si];
        if !s.on_demand || matches!(s.status, Status::Ready | Status::Failed) {
            continue;
        }
        commands.entity(e).try_remove::<bevy::world_serialization::WorldAssetRoot>().try_insert(HeldScene(root.0.clone()));
        if !s.wanted {
            let s = &mut lib.sets[si];
            s.wanted = true;
            s.last_used = now;
            s.requested = Some(std::time::Instant::now());
        }
    }
    for (e, set, h) in &held {
        let ready = lib.index_of(&set.0).is_none_or(|si| matches!(lib.sets[si].status, Status::Ready | Status::Failed));
        if ready {
            commands.entity(e).try_remove::<HeldScene>().try_insert(bevy::world_serialization::WorldAssetRoot(h.0.clone()));
        }
    }
}

/// rc164-mem3: releases an on-demand set no character has had for [`hold_s`]: its clip glbs,
/// clips and graph go (nothing else holds them: an on-demand set shares no file), and the next
/// character of the kind loads it again. Checked once a second.
fn release_idle_sets(time: Res<Time<Real>>, mut lib: ResMut<AnimLibrary>, users: Query<&AnimSet>, mut next: Local<f32>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let mut used = vec![false; lib.sets.len()];
    for a in &users {
        if let Some(i) = lib.index_of(&a.0) {
            used[i] = true;
        }
    }
    let hold = hold_s();
    for (i, u) in used.into_iter().enumerate() {
        let s = &lib.sets[i];
        if !s.on_demand {
            continue;
        }
        if u {
            lib.sets[i].last_used = now;
        } else if s.status == Status::Ready && now - s.last_used >= hold {
            let s = &mut lib.sets[i];
            info!("animset {}: released, no character for {:.0} s ({} clips; OPENHL_ANIM_ON_DEMAND)", s.name, now - s.last_used, s.gltfs.len());
            s.gltfs.clear();
            s.compiled = None;
            s.status = Status::NotStarted;
            s.wanted = false;
            s.stripped = false;
            s.requested = None;
        }
    }
}

/// Read-only per-set data shared by every character using the set.
pub(crate) struct Compiled {
    pub(crate) graph: Handle<AnimationGraph>,
    pub(crate) all_nodes: Vec<AnimationNodeIndex>,
    pub(crate) clips: Vec<ClipRt>,
    pub(crate) states: Vec<StateRt>,
    transitions: Vec<TransRt>,
    initial: usize,
    pub(crate) root_bone: String,
    pub(crate) foot_bones: Vec<String>,
    /// M4c voices: facial bones (mask group 0 on `graph`, already masked off every body state node above).
    pub(crate) face_bones: Vec<String>,
    /// M6: clips layered over the machine (see [`super::AnimOverlay`]).
    overlays: Vec<OverlayRt>,
    /// Graph clip node (state or overlay) -> its clip index.
    node_clip: HashMap<AnimationNodeIndex, usize>,
}

/// M6: mask groups for overlays (group 0 is the face, `super::FACE_MASK_GROUP`).
const UPPER_MASK_GROUP: u32 = 1;
const LOWER_MASK_GROUP: u32 = 2;

struct OverlayRt {
    name: String,
    node: AnimationNodeIndex,
    speed: f32,
    blend_in: f32,
    blend_out: f32,
    start: f32,
    end: f32,
    looping: bool,
    then: Option<usize>,
}

pub(crate) struct ClipRt {
    pub(crate) name: String,
    pub(crate) duration: f32,
    looping: bool,
    /// m/s at rate 1; 0 = not a travelling clip (idle etc.).
    pub(crate) ref_speed: f32,
    phase_offset: f32,
    /// Does any track of the clip change over its length? (HL's broom prop clips are one static
    /// 6-frame pose: see [`Compiled::state_is_static`].)
    pub(crate) moves: bool,
    /// Does the clip move the trunk joint `anim::health` watches ([`super::health::TRUNK_BONES`],
    /// the first one the clip has a track for; else [`Self::moves`])? HL's broom turbo pose holds the
    /// rider's trunk still while the broom flies at its top speed (render-137 FLY / R3: every
    /// "LOCAL rig has not moved ... in state BroomFly" was at exactly 28 m/s, turbo alone weighted).
    pub(crate) trunk_moves: bool,
}

pub(crate) struct StateRt {
    pub(crate) name: String,
    speed: f32,
    pub(crate) kind: StateKind,
}

pub(crate) enum StateKind {
    Clip {
        clip: usize,
        node: AnimationNodeIndex,
    },
    Blend {
        param: Param,
        points: Vec<BlendPt>,
        sync: bool,
        min_rate: f32,
        max_rate: f32,
    },
}

pub(crate) struct BlendPt {
    pub(crate) value: f32,
    pub(crate) clip: usize,
    node: AnimationNodeIndex,
}

struct TransRt {
    /// Empty = any state.
    from: Vec<usize>,
    to: usize,
    when: Vec<Cond>,
    blend: f32,
}

impl Compiled {
    /// Every clip the player weights this frame (machine states and overlays alike) holds the
    /// trunk still (`ClipRt::trunk_moves`), so a still probe is the pose as authored, not a stall.
    /// `false` with nothing weighted, or a weighted node this set does not know.
    pub(crate) fn weighted_trunk_static(&self, player: &AnimationPlayer) -> bool {
        let mut any = false;
        for (node, a) in player.playing_animations() {
            if a.weight() <= 0.0 {
                continue;
            }
            match self.node_clip.get(node).and_then(|&c| self.clips.get(c)) {
                Some(c) if !c.trunk_moves => any = true,
                _ => return false,
            }
        }
        any
    }

    /// Every clip state `state` can play is a static pose (no track changes over the clip), so the
    /// rig legitimately never moves in it. A bad index is not static.
    pub(crate) fn state_is_static(&self, state: usize) -> bool {
        let Some(st) = self.states.get(state) else { return false };
        let still = |c: usize| self.clips.get(c).is_some_and(|c| !c.moves);
        match &st.kind {
            StateKind::Clip { clip, .. } => still(*clip),
            StateKind::Blend { points, .. } => !points.is_empty() && points.iter().all(|p| still(p.clip)),
        }
    }
}

impl AnimLibrary {
    pub(crate) fn index_of(&self, name: &str) -> Option<usize> {
        self.sets.iter().position(|s| s.name == name)
    }
    pub(crate) fn compiled(&self, set: usize) -> Option<&Compiled> {
        self.sets.get(set).and_then(|s| s.compiled.as_ref())
    }
    /// True once every set loaded at start has either compiled or failed (on-demand sets, which
    /// come and go during play, never hold this).
    pub fn settled(&self) -> bool {
        self.sets.iter().all(|s| s.on_demand || matches!(s.status, Status::Ready | Status::Failed))
    }
    /// Did set `name` fail to load (or isn't registered)?
    pub fn failed(&self, name: &str) -> bool {
        self.sets.iter().find(|s| s.name == name).is_none_or(|s| s.status == Status::Failed)
    }
    /// The name of the set a machine runs (diagnostics).
    pub fn set_name(&self, sm: &AnimSm) -> &str {
        self.sets.get(sm.set).map_or("?", |s| s.name.as_str())
    }
    /// What the probe sees is the pose as authored: [`Compiled::weighted_trunk_static`].
    pub(crate) fn weighted_trunk_static(&self, sm: &AnimSm, player: Option<&AnimationPlayer>) -> bool {
        player.is_some_and(|p| self.compiled(sm.set).is_some_and(|c| c.weighted_trunk_static(p)))
    }
    /// `sm` is in a state whose clips are all static poses (a prop rig such as the broom): a still
    /// probe is expected there, not a fault.
    pub(crate) fn state_is_static(&self, sm: &AnimSm) -> bool {
        self.compiled(sm.set).is_some_and(|c| c.state_is_static(sm.current_state()))
    }
    /// Name of the state `sm` is in (for HUDs/logs).
    pub fn state_name(&self, sm: &AnimSm) -> &str {
        self.compiled(sm.set)
            .and_then(|c| c.states.get(sm.current_state()))
            .map_or("?", |s| s.name.as_str())
    }
    /// The `mem ledger` line: clip files loaded (each once, whichever sets share it) and the
    /// keyframe bytes they hold, with what they held before their constant tracks were collapsed.
    pub(crate) fn ledger_line(&self) -> String {
        let mut seen = std::collections::HashSet::new();
        let (mut kb, mut unread) = (super::clipmem::KeyBytes::default(), 0);
        for s in self.sets.iter().filter(|s| !s.gltfs.is_empty()) {
            for c in &s.def.def.clips {
                let p = clip_path(&s.source, &c.file);
                if !seen.contains(&p) {
                    match super::clipmem::key_bytes(&p) {
                        Some(b) => {
                            kb.before += b.before;
                            kb.after += b.after;
                        }
                        None => unread += 1,
                    }
                    seen.insert(p);
                }
            }
        }
        let mib = |b: u64| b as f64 / 1_048_576.0;
        let unread = if unread > 0 { format!(", {unread} not counted") } else { String::new() };
        format!("animation clips {} loaded, keyframes {:.0} MiB ({:.0} MiB uncollapsed){unread}", seen.len(), mib(kb.after), mib(kb.before))
    }
}

fn start_loads(mut lib: ResMut<AnimLibrary>, assets: Res<AssetServer>) {
    if !lib.sets.iter().any(|s| s.status == Status::NotStarted && (!s.on_demand || s.wanted)) {
        return;
    }
    for s in lib.sets.iter_mut().filter(|s| s.status == Status::NotStarted && (!s.on_demand || s.wanted)) {
        s.gltfs = s.def.def.clips.iter().map(|c| assets.load(clip_path(&s.source, &c.file))).collect();
        s.status = Status::Loading;
        info!(
            "animset {}: loading {} clips from {} ({})",
            s.name,
            s.gltfs.len(),
            s.def.clip_dir.display(),
            s.def.file.display()
        );
    }
}

/// Default on since rc164-mem3 (run with NPC crowds, creatures fighting, mounts: `animhealth`
/// T-pose 0, frozen 0): clip glbs keep only their animations once their set has compiled.
/// `OPENHL_ANIM_GLB_STRIP=0`: they stay whole for the session.
fn strip_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_ANIM_GLB_STRIP").map_or(true, |v| v.trim() != "0"))
}

/// Drops everything of a clip glb but its animations. Returns (scenes, nodes) dropped.
fn strip_clip_glb(g: &mut Gltf) -> (usize, usize) {
    let n = (g.scenes.len(), g.nodes.len());
    g.scenes.clear();
    g.named_scenes.clear();
    g.default_scene = None;
    // (Skins hold their joints' node handles.)
    g.skins.clear();
    g.named_skins.clear();
    g.nodes.clear();
    g.named_nodes.clear();
    n
}

/// rc163-mem2: a set needs a clip glb's nodes once, when it compiles (bone names for the
/// retarget, the upper-body subtree). The glbs then stayed whole for the session: every clip file
/// carries its skeleton again as glTF nodes and a scene (a little world), ~150k node assets and
/// ~770 scenes for the ~790 clips of a play session, each with its own handle, path and
/// asset-server record, whichever creatures are around. Once no set will read a file's nodes
/// again, the glb keeps only its animations: a set that shares no file is stripped as soon as it
/// has compiled (rc164-mem3: also every time an on-demand set loads again); sets that share
/// files wait until every set loaded at start has compiled or failed. `OPENHL_ANIM_GLB_STRIP=0` = off.
fn strip_set_glbs(mut lib: ResMut<AnimLibrary>, mut gltfs: ResMut<Assets<Gltf>>) {
    if !lib.sets.iter().any(|s| s.status == Status::Ready && !s.stripped) {
        return;
    }
    let settled = lib.settled();
    let on = strip_enabled();
    let (mut files, mut scenes, mut nodes, mut sets) = (0, 0, 0, 0);
    for s in lib.sets.iter_mut().filter(|s| s.status == Status::Ready && !s.stripped) {
        if s.shared && !settled {
            continue;
        }
        s.stripped = true;
        if !on {
            continue;
        }
        sets += 1;
        for h in &s.gltfs {
            let whole = gltfs.get(h).is_some_and(|g| !g.scenes.is_empty() || !g.nodes.is_empty() || g.default_scene.is_some());
            if whole && let Some(mut g) = gltfs.get_mut(h) {
                let (s, n) = strip_clip_glb(&mut g);
                files += 1;
                scenes += s;
                nodes += n;
            }
        }
    }
    if files > 0 {
        info!("anim: {files} clip glbs of {sets} set(s) keep only their animations ({scenes} scenes, {nodes} nodes dropped; OPENHL_ANIM_GLB_STRIP=0 = off)");
    }
}

/// Root travel measured per clip asset, so a glb shared by two sets is only
/// retargeted/stripped once.
#[derive(Default)]
struct Processed(HashMap<AssetId<AnimationClip>, retarget::RootTravel>, std::collections::HashSet<AssetId<AnimationClip>>);

/// An emote clip whose trunk starts further than this from the idle stance's is re-based onto it;
/// one whose trunk wanders further than this across the floor is kept in place.
const EMOTE_TRUNK_REBASE_M: f32 = 0.25;
/// The window (s) an emote's trunk travel is averaged over when it is kept in place: sway quicker
/// than this stays (HL's ghost dance keeps ~0.1 m of it).
const EMOTE_SWAY_WINDOW_S: f32 = 1.0;

/// Every emote (`emote_*` overlay) starts from the set's standing trunk: its pelvis track is shifted
/// onto the `idle` clip's first pose when it starts more than [`EMOTE_TRUNK_REBASE_M`] away
/// ([`retarget::rebase_track`]). An emote is played standing on the ground, so a trunk far from the
/// stance is the source rig's, not the motion: HL's ghost bow and dance hover 0.94 m up, which lifted
/// the player off the ground (trailer shoot). An emote also stays on the player's spot: a pelvis that
/// travels across the floor loses the travel and keeps its sway ([`retarget::keep_track_in_place`];
/// the ghost dance wandered 1.4 m, rc188). Each clip asset is processed once (`done`).
fn rebase_emote_trunks(set: &str, d: &super::def::AnimSetDef, handles: &[Handle<AnimationClip>], clips: &mut Assets<AnimationClip>, done: &mut std::collections::HashSet<AssetId<AnimationClip>>) {
    let Some(idle) = d.clips.iter().position(|c| c.name == "idle") else { return };
    let Some((bone, stance)) = clips.get(&handles[idle]).and_then(|c| retarget::PELVIS_BONES.iter().find_map(|b| retarget::track_start(c, b).map(|v| (*b, v)))) else { return };
    // The standing pelvis sits straight above the root: its largest axis is up.
    let up = (0..3).max_by(|a, b| stance[*a].abs().total_cmp(&stance[*b].abs())).unwrap_or(1);
    for o in d.overlays.iter().filter(|o| o.name.starts_with("emote_")) {
        let Some(h) = d.clips.iter().position(|c| c.name == o.clip).map(|i| &handles[i]) else { continue };
        if !done.insert(h.id()) {
            continue;
        }
        let Some(mut clip) = clips.get_mut(h) else { continue };
        if let Some(shift) = retarget::rebase_track(&mut clip, bone, stance, EMOTE_TRUNK_REBASE_M) {
            info!("animset {set}: emote clip {} re-based onto the idle stance ({bone} shifted {shift:.2?} m)", o.clip);
        }
        if let Some(wander) = retarget::keep_track_in_place(&mut clip, bone, up, EMOTE_SWAY_WINDOW_S, EMOTE_TRUNK_REBASE_M) {
            info!("animset {set}: emote clip {} kept in place ({bone} wandered {wander:.2} m)", o.clip);
        }
    }
}

fn compile_sets(
    mut lib: ResMut<AnimLibrary>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    mut clips: ResMut<Assets<AnimationClip>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    mut processed: Local<Processed>,
) {
    if !lib.sets.iter().any(|s| s.status == Status::Loading) {
        return;
    }
    for s in lib.sets.iter_mut().filter(|s| s.status == Status::Loading) {
        // Optional clips (`task_*`: NPC station clips, docs/design/npc-schedules.md; and any clip no
        // state plays, i.e. one only overlays use — the living-NPC table / bench / aisle clips) that
        // fail to load are dropped with the overlays using them instead of failing the whole set
        // (their `a|b` fallbacks take over).
        let failed: Vec<usize> = s.gltfs.iter().enumerate().filter(|(_, h)| server.load_state(*h).is_failed()).map(|(i, _)| i).collect();
        if !failed.is_empty() && failed.iter().all(|&i| optional_clip(&s.def.def, &s.def.def.clips[i].name)) {
            for &i in failed.iter().rev() {
                let clip = s.def.def.clips.remove(i);
                s.gltfs.remove(i);
                s.def.def.overlays.retain(|o| o.clip != clip.name);
                warn!("animset {}: optional clip {} ({}) unavailable; its overlays are dropped", s.name, clip.name, clip.file);
            }
        }
        if let Some((i, _)) = s.gltfs.iter().enumerate().find(|(_, h)| server.load_state(*h).is_failed()) {
            error!("animset {}: failed to load clip file {}", s.name, s.def.def.clips[i].file);
            s.status = Status::Failed;
            continue;
        }
        if !s.gltfs.iter().all(|h| server.is_loaded_with_dependencies(h)) {
            continue;
        }
        let t0 = std::time::Instant::now();
        match compile(s, &gltfs, &nodes, &mut clips, &mut graphs, &mut processed) {
            Ok(c) => {
                s.compiled = Some(c);
                s.status = Status::Ready;
                if let Some(r) = s.requested.take() {
                    info!("animset {}: loaded on demand, ready {:.0} ms after its first character asked (compile {:.1} ms on the main thread)", s.name, r.elapsed().as_secs_f64() * 1000.0, t0.elapsed().as_secs_f64() * 1000.0);
                }
            }
            Err(e) => {
                error!("animset {}: {e:#}", s.name);
                s.status = Status::Failed;
            }
        }
    }
}

/// A clip the set can do without: an NPC station clip (`task_*`) or one no state plays (only
/// overlays use it). A state's clip (locomotion, seats) failing still fails the set.
fn optional_clip(d: &super::def::AnimSetDef, clip: &str) -> bool {
    use super::def::Motion;
    clip.starts_with("task_")
        || !d.states.iter().any(|s| match &s.motion {
            Motion::Clip(c) => c == clip,
            Motion::Blend1D { points, .. } => points.iter().any(|(c, _)| c == clip),
        })
}

fn compile(
    s: &SetRt,
    gltfs: &Assets<Gltf>,
    nodes: &Assets<GltfNode>,
    clips: &mut Assets<AnimationClip>,
    graphs: &mut Assets<AnimationGraph>,
    processed: &mut Processed,
) -> anyhow::Result<Compiled> {
    let d = &s.def.def;
    let mut handles = vec![];
    let mut rts = vec![];
    for (cd, gh) in d.clips.iter().zip(&s.gltfs) {
        let gltf = gltfs.get(gh).ok_or_else(|| anyhow::anyhow!("{} not loaded", cd.file))?;
        let h = gltf.animations.first().ok_or_else(|| anyhow::anyhow!("{} has no animation", cd.file))?;
        let travel = if let Some(t) = processed.0.get(&h.id()) {
            *t
        } else {
            let map = retarget::target_names(gltf, nodes);
            let mut clip = clips.get_mut(h).ok_or_else(|| anyhow::anyhow!("{} clip asset missing", cd.file))?;
            let (hit, unknown) = retarget::retarget_clip(&mut clip, &map);
            let t = retarget::strip_root_motion(&mut clip, &d.root_bone, cd.root_motion);
            if !t.found && cd.root_motion != super::def::RootMotion::Keep {
                warn!("animset {}: clip {} has no {} translation track", s.name, cd.name, d.root_bone);
            }
            info!(
                "animset {}: clip {:<8} {:.2}s {} tracks ({} unresolved), root travel {:.2?} m, y {:.2}..{:.2}, measured {:.3} m/s, root motion {:?}",
                s.name,
                cd.name,
                t.duration,
                hit,
                unknown,
                t.displacement,
                t.min_y,
                t.max_y,
                t.horizontal_speed(),
                cd.root_motion
            );
            processed.0.insert(h.id(), t);
            t
        };
        let ref_speed = match cd.ref_speed {
            Some(v) => v,
            None if cd.looping => travel.horizontal_speed(),
            None => 0.0,
        };
        // A loop that barely moves (idle) is not a travelling clip.
        let ref_speed = if ref_speed < 0.05 { 0.0 } else { ref_speed };
        if cd.looping {
            info!(
                "animset {}: reference speed {:<8} = {:.3} m/s{}",
                s.name,
                cd.name,
                ref_speed,
                if cd.ref_speed.is_some() { " (given)" } else { " (measured)" }
            );
        }
        rts.push(ClipRt {
            name: cd.name.clone(),
            duration: travel.duration.max(1e-3),
            looping: cd.looping,
            ref_speed,
            phase_offset: cd.phase_offset,
            moves: clips.get(h).is_none_or(retarget::clip_has_motion),
            trunk_moves: clips.get(h).is_none_or(|c| {
                super::health::TRUNK_BONES.iter().find_map(|b| retarget::bone_has_motion(c, b)).unwrap_or_else(|| retarget::clip_has_motion(c))
            }),
        });
        handles.push(h.clone());
    }
    rebase_emote_trunks(&s.name, d, &handles, clips, &mut processed.1);

    let clip_ix =|n: &str| d.clips.iter().position(|c| c.name == n).expect("validated");
    let state_ix = |n: &str| d.states.iter().position(|s| s.name == n).expect("validated");
    let mut graph = AnimationGraph::new();
    let root = graph.root;
    // M4c voices: reserve the face bones for the voice module's lip-sync layer — no body-state clip
    // node may animate them, whatever its own tracks contain (see `AnimSetDef::face_bones`).
    let has_face = !d.face_bones.is_empty();
    let body_mask: bevy::animation::graph::AnimationMask = if has_face { 1 << super::FACE_MASK_GROUP } else { 0 };
    for name in &d.face_bones {
        graph.add_target_to_mask_group(super::retarget::bone_id(name), super::FACE_MASK_GROUP);
    }
    let mut all_nodes = vec![];
    let mut states = vec![];
    for st in &d.states {
        let kind = match &st.motion {
            Motion::Clip(c) => {
                let clip = clip_ix(c);
                let node = graph.add_clip_with_mask(handles[clip].clone(), body_mask, 1.0, root);
                all_nodes.push(node);
                StateKind::Clip { clip, node }
            }
            Motion::Blend1D {
                param,
                points,
                sync,
                min_rate,
                max_rate,
            } => StateKind::Blend {
                param: *param,
                points: points
                    .iter()
                    .map(|(c, v)| {
                        let clip = clip_ix(c);
                        let node = graph.add_clip_with_mask(handles[clip].clone(), body_mask, 1.0, root);
                        all_nodes.push(node);
                        BlendPt { value: *v, clip, node }
                    })
                    .collect(),
                sync: *sync,
                min_rate: min_rate.unwrap_or(0.0),
                max_rate: max_rate.unwrap_or(2.0),
            },
        };
        states.push(StateRt {
            name: st.name.clone(),
            speed: st.speed,
            kind,
        });
    }
    let transitions = d
        .transitions
        .iter()
        .map(|t| TransRt {
            from: if t.from.iter().any(|f| f == "*") { vec![] } else { t.from.iter().map(|f| state_ix(f)).collect() },
            to: state_ix(&t.to),
            when: t.when.clone(),
            blend: t.blend.max(0.0),
        })
        .collect();

    // M6 overlays: split the skeleton (as the first clip file names it) into
    // upper body (the `upper_body_root` subtree) and the rest, and give every
    // overlay its own node masked to its part of the body.
    let mut overlays = vec![];
    if !d.overlays.is_empty() {
        let face: std::collections::HashSet<&str> = d.face_bones.iter().map(String::as_str).collect();
        if let (Some(root_name), Some(gltf)) = (&d.upper_body_root, s.gltfs.first().and_then(|h| gltfs.get(h))) {
            let all: Vec<&GltfNode> = gltf.nodes.iter().filter_map(|h| nodes.get(h)).collect();
            let mut upper: std::collections::HashSet<String> = Default::default();
            let mut stack: Vec<&GltfNode> = all.iter().copied().filter(|n| n.name == *root_name).collect();
            while let Some(n) = stack.pop() {
                upper.insert(n.name.clone());
                stack.extend(n.children.iter().filter_map(|h| nodes.get(h)));
            }
            if upper.is_empty() {
                warn!("animset {}: upper_body_root '{root_name}' not found in the skeleton", s.name);
            }
            for n in all.iter().filter(|n| !face.contains(n.name.as_str())) {
                let group = if upper.contains(&n.name) { UPPER_MASK_GROUP } else { LOWER_MASK_GROUP };
                graph.add_target_to_mask_group(super::retarget::bone_id(&n.name), group);
            }
            info!("animset {}: upper body = {} bones under {root_name}", s.name, upper.len());
        }
        for o in &d.overlays {
            let clip = clip_ix(&o.clip);
            let mask = match o.body {
                super::def::OverlayBody::Upper => body_mask | (1 << LOWER_MASK_GROUP),
                super::def::OverlayBody::Full => body_mask,
            };
            let node = graph.add_clip_with_mask(handles[clip].clone(), mask, 1.0, root);
            let dur = rts[clip].duration;
            overlays.push(OverlayRt {
                name: o.name.clone(),
                node,
                speed: o.speed.max(0.01),
                blend_in: o.blend_in.max(0.0),
                blend_out: o.blend_out.max(0.0),
                start: o.start.clamp(0.0, dur),
                end: o.end.unwrap_or(dur).clamp(0.0, dur),
                looping: rts[clip].looping,
                then: None,
            });
        }
        for (i, o) in d.overlays.iter().enumerate() {
            overlays[i].then = o.then.as_ref().and_then(|t| d.overlays.iter().position(|x| x.name == *t));
        }
    }
    let mut node_clip: HashMap<AnimationNodeIndex, usize> = HashMap::new();
    for st in &states {
        match &st.kind {
            StateKind::Clip { clip, node } => {
                node_clip.insert(*node, *clip);
            }
            StateKind::Blend { points, .. } => node_clip.extend(points.iter().map(|p| (p.node, p.clip))),
        }
    }
    for o in &d.overlays {
        if let Some(rt) = overlays.iter().find(|r| r.name == o.name) {
            node_clip.insert(rt.node, clip_ix(&o.clip));
        }
    }
    info!(
        "animset {}: ready, {} states, {} graph clip nodes, {} overlays",
        s.name,
        states.len(),
        all_nodes.len(),
        overlays.len()
    );
    Ok(Compiled {
        graph: graphs.add(graph),
        all_nodes,
        clips: rts,
        states,
        transitions,
        initial: state_ix(&d.initial),
        root_bone: d.root_bone.clone(),
        foot_bones: d.foot_bones.clone(),
        face_bones: d.face_bones.clone(),
        overlays,
        node_clip,
    })
}

/// Per-character state machine (added by the plugin once the rig has spawned).
#[derive(Component, Debug)]
pub struct AnimSm {
    set: usize,
    /// Active states; the last one is the current state, earlier ones fade out.
    layers: Vec<Layer>,
    /// Crossfade progress into the current state (0..1) and its length.
    alpha: f32,
    fade: f32,
    /// Fastest fall (m/s, negative) of the current airtime, and the last touchdown's speed.
    air_min_vy: f32,
    impact: f32,
    /// "Airborne" per the controller while the body visibly stands: see [`Support`].
    support: Support,
    /// This character's own place in its loops ([`loop_offset`]): where a looping state starts
    /// (0..1 of its cycle) and how fast its loops run, so two characters walking side by side, or
    /// idling together, are never on the same frame of the same clip (trailer2: two NPCs walking
    /// in lockstep looked robotic).
    phase0: f32,
    rate: f32,
}

/// Per-character loop offset from a stable seed (the rig's entity): (start phase 0..1, loop rate).
/// The rate is within [`LOOP_RATE_SPREAD`] of 1; synced walk / run cycles take a quarter of it
/// (their stride is matched to the ground speed, so a larger change would slide the feet).
pub fn loop_offset(seed: u64) -> (f32, f32) {
    let mut h = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 31;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 29;
    let u = |bits: u64| (bits & 0xFF_FFFF) as f32 / (1u32 << 24) as f32;
    (u(h), 1.0 + (u(h >> 24) * 2.0 - 1.0) * LOOP_RATE_SPREAD)
}

/// Largest change of a character's loop rate from 1 (±5 %).
pub const LOOP_RATE_SPREAD: f32 = 0.05;

/// The controller's `grounded` checked against what the body actually does.
///
/// Owner play-test 2026-10-12 (RC22, "my character stopped walk animations entirely and it's
/// frozen"): the log's status line showed the local body standing still to the centimetre, or
/// jogging at 4.5 m/s, for up to 25 s at a stretch with `grounded=0` and `vy -4..-6` (267 of
/// 1753 samples, 147 of them moving): the character controller's ground sensor saw no floor and
/// its velocity said falling, while the capsule rested on world collision (shared::movement's
/// sweep / depenetration keeps the position). Every ground transition in the biped set is gated
/// on `Grounded`, so the machine sat in `Fall` — a near-static loop — while the body walked.
///
/// A body that the controller calls airborne but that is not moving vertically (the rig's own
/// world position, measured frame to frame) for [`Support::SETTLE_S`] is *supported*: the machine
/// animates it as grounded with a vertical speed of 0 until the controller says grounded again
/// or the body really moves vertically (faster than [`Support::MOVING_M_S`]: a real fall picks
/// up 2.5 m/s in the first quarter second, a jump leaves the apex in a tenth). The movement
/// controller's own sensing is not touched here (it is the server's too); this is the player
/// animation refusing to freeze on a stale flag, and logging when it has to.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Support {
    prev_y: Option<f32>,
    /// Seconds of "airborne but not moving vertically" in a row.
    settled_s: f32,
    /// Seconds the controller has called the body airborne in a row (diagnostics).
    airborne_s: f32,
    pub(crate) supported: bool,
    /// The last measured vertical speed of the body (m/s).
    pub(crate) measured_vy: f32,
    /// Overrides so far (the log line is capped per entity).
    pub(crate) overrides: u32,
}

impl Support {
    /// How long a body must stand on nothing before it counts as supported (a jump apex dwells
    /// within [`Self::MOVING_M_S`] for ~0.1 s at most).
    pub(crate) const SETTLE_S: f32 = 0.25;
    /// Vertical speed (m/s) at which a body counts as really moving vertically.
    pub(crate) const MOVING_M_S: f32 = 0.5;

    /// One frame: the controller's `grounded` for a ground-mode body at world height `y`.
    /// Returns `Some(entered)` when the override flips (`true` = now supported).
    pub(crate) fn update(&mut self, grounded: bool, ground_mode: bool, y: f32, dt: f32) -> Option<bool> {
        let was = self.supported;
        let measured = match self.prev_y {
            Some(p) if dt > 0.0 => (y - p) / dt,
            _ => 0.0,
        };
        self.prev_y = Some(y);
        if grounded || !ground_mode || dt <= 0.0 {
            self.settled_s = 0.0;
            self.airborne_s = 0.0;
            self.supported = false;
            self.measured_vy = measured;
        } else {
            self.airborne_s += dt;
            // A huge jump in one frame is a teleport / respawn, not motion.
            let moving = measured.abs() >= Self::MOVING_M_S && measured.abs() < 100.0;
            self.measured_vy = measured;
            if moving {
                self.settled_s = 0.0;
                self.supported = false;
            } else {
                self.settled_s += dt;
                if self.settled_s >= Self::SETTLE_S {
                    self.supported = true;
                }
            }
        }
        if self.supported != was {
            if self.supported {
                self.overrides += 1;
            }
            Some(self.supported)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Layer {
    state: usize,
    /// Seconds in this state.
    state_time: f32,
    /// Time of a single-clip state, or free-running time of unsynced blend clips.
    clip_time: f32,
    /// Normalized shared phase of synced blend clips.
    phase: f32,
    /// Weight when the current crossfade started (fading layers only).
    w0: f32,
    weight: f32,
    /// Just entered: a looping state starts at the character's own phase ([`AnimSm::phase0`]).
    fresh: bool,
}

impl AnimSm {
    fn new(set: usize, initial: usize, seed: u64) -> Self {
        let mut layers = Vec::with_capacity(MAX_LAYERS + 1);
        layers.push(Layer {
            state: initial,
            state_time: 0.0,
            clip_time: 0.0,
            phase: 0.0,
            w0: 1.0,
            weight: 1.0,
            fresh: true,
        });
        let (phase0, rate) = loop_offset(seed);
        Self {
            set,
            layers,
            alpha: 1.0,
            fade: 0.0,
            air_min_vy: 0.0,
            impact: 0.0,
            support: Support::default(),
            phase0,
            rate,
        }
    }
    pub fn current_state(&self) -> usize {
        self.layers.last().map_or(0, |l| l.state)
    }
    /// The controller calls this body airborne but it stands on something (see [`Support`]):
    /// the machine is animating it as grounded.
    pub fn supported(&self) -> bool {
        self.support.supported
    }
    /// Seconds the controller has called this ground-mode body airborne in a row.
    pub fn airborne_s(&self) -> f32 {
        self.support.airborne_s
    }
    pub(crate) fn set_index(&self) -> usize {
        self.set
    }
    /// (state index, weight) of every active layer, current last.
    pub fn layers(&self) -> impl Iterator<Item = (usize, f32)> + '_ {
        self.layers.iter().map(|l| (l.state, l.weight))
    }

    fn start_transition(&mut self, to: usize, blend: f32) {
        // Re-entering a state that is still fading out continues it.
        let (mut next, alpha0) = match self.layers[..self.layers.len() - 1].iter().position(|l| l.state == to) {
            Some(i) => {
                let l = self.layers.remove(i);
                (l, l.weight)
            }
            None => (
                Layer {
                    state: to,
                    state_time: 0.0,
                    clip_time: 0.0,
                    phase: 0.0,
                    w0: 0.0,
                    weight: 0.0,
                    fresh: true,
                },
                0.0,
            ),
        };
        next.state_time = 0.0;
        if blend <= 0.0 {
            self.layers.clear();
            next.weight = 1.0;
            self.layers.push(next);
            self.alpha = 1.0;
            self.fade = 0.0;
            return;
        }
        // Old layers keep their current weights at alpha0 and fade to 0 at 1.
        let rest = (1.0 - alpha0).max(1e-4);
        for l in &mut self.layers {
            l.w0 = l.weight / rest;
        }
        if self.layers.len() >= MAX_LAYERS {
            self.layers.remove(0);
        }
        self.layers.push(next);
        self.alpha = alpha0;
        self.fade = blend;
    }
}

/// Binds characters whose rig has spawned: bone ids on every named descendant,
/// the set's graph and a paused player on the `AnimSet` entity.
fn attach(
    mut commands: Commands,
    lib: Res<AnimLibrary>,
    new: Query<(Entity, &AnimSet), Without<AnimSm>>,
    children: Query<&Children>,
    names: Query<&Name>,
    players: Query<(), With<AnimationPlayer>>,
    mut failed: Local<Vec<Entity>>,
) {
    for (e, set) in &new {
        let Some(si) = lib.index_of(&set.0) else {
            if !failed.contains(&e) {
                error!("entity {e}: animset '{}' was not registered", set.0);
                failed.push(e);
            }
            continue;
        };
        let s = &lib.sets[si];
        if s.status == Status::Failed {
            if !failed.contains(&e) {
                error!("entity {e}: animset '{}' failed to load", set.0);
                failed.push(e);
            }
            continue;
        }
        let Some(c) = &s.compiled else { continue };
        // Wait for the rig: some descendant named like the root bone.
        let has_rig = children
            .iter_descendants(e)
            .any(|d| names.get(d).is_ok_and(|n| n.as_str() == c.root_bone));
        if !has_rig {
            continue;
        }
        let mut named = 0;
        for d in children.iter_descendants(e) {
            if players.contains(d) {
                commands.entity(d).try_remove::<(AnimationPlayer, AnimationGraphHandle)>();
            }
            if let Ok(n) = names.get(d) {
                commands.entity(d).try_insert((retarget::bone_id(n.as_str()), AnimatedBy(e)));
                named += 1;
            }
        }
        let mut player = AnimationPlayer::default();
        for &n in c.all_nodes.iter().chain(c.overlays.iter().map(|o| &o.node)) {
            player.start(n).pause().set_weight(0.0);
        }
        commands
            .entity(e)
            .try_insert((player, AnimationGraphHandle(c.graph.clone()), AnimSm::new(si, c.initial, e.to_bits())));
        info!("entity {e}: animset {} attached ({named} named nodes)", s.name);
    }
}

fn cond_holds(c: Cond, loc: &Locomotion, l: &Layer, set: &Compiled, impact: f32) -> bool {
    let single = match set.states[l.state].kind {
        StateKind::Clip { clip, .. } => Some(&set.clips[clip]),
        StateKind::Blend { .. } => None,
    };
    match c {
        Cond::Grounded => loc.grounded,
        Cond::Airborne => !loc.grounded,
        Cond::VerticalSpeedAbove(v) => loc.vertical_speed > v,
        Cond::VerticalSpeedBelow(v) => loc.vertical_speed < v,
        Cond::GroundSpeedAbove(v) => loc.ground_speed > v,
        Cond::GroundSpeedBelow(v) => loc.ground_speed < v,
        Cond::ClipFinished => single.is_some_and(|c| !c.looping && l.clip_time >= c.duration - 1e-4),
        Cond::TimeRemainingBelow(v) => single.is_some_and(|c| !c.looping && c.duration - l.clip_time < v),
        Cond::StateTimeAbove(v) => l.state_time > v,
        Cond::OnBroom => loc.mode == shared::flight::MoveMode::Broom,
        Cond::OnFoot => loc.mode == shared::flight::MoveMode::Ground,
        Cond::Mounted => matches!(loc.mode, shared::flight::MoveMode::MountGround | shared::flight::MoveMode::MountFly),
        Cond::MountFlying => loc.mode == shared::flight::MoveMode::MountFly,
        Cond::MountIs(k) => loc.mount_kind == k,
        Cond::Swimming => loc.mode == shared::flight::MoveMode::Swim,
        Cond::Seated => loc.seated,
        Cond::Standing => !loc.seated,
        Cond::PhaseIs(p) => loc.phase == p,
        Cond::WadingAbove(v) => loc.wading > v,
        Cond::WadingBelow(v) => loc.wading < v,
        Cond::LandImpactAbove(v) => impact > v,
        Cond::LandImpactBelow(v) => impact < v,
    }
}

/// Sets `node`'s weight and seek time (restarting it paused if something else
/// cleared the player).
fn put(player: &mut AnimationPlayer, node: AnimationNodeIndex, weight: f32, t: f32) {
    let a = match player.animation_mut(node) {
        Some(a) => a,
        None => player.start(node).pause(),
    };
    a.set_weight(weight).set_seek_time(t);
}

/// The per-frame machine: transitions, crossfades, clip times and weights.
fn drive(time: Res<Time>, lib: Res<AnimLibrary>, mut q: Query<(Entity, &mut AnimSm, Option<&Locomotion>, &mut AnimationPlayer, Option<&GlobalTransform>)>, scales: Query<&super::AnimTimeScale>) {
    let t0 = std::time::Instant::now();
    let dt = time.delta_secs();
    for (e, mut sm, loc, mut player, gt) in &mut q {
        // The pose's clock (HL `CharacterTimeDilation`): crossfades and clip times only; the
        // support / airtime measurements above stay on real time.
        let adt = scales.get(e).map_or(dt, |s| dt * s.0.clamp(0.0, 4.0));
        let Some(set) = lib.compiled(sm.set) else { continue };
        let mut loc = loc.copied().unwrap_or(Locomotion::IDLE);

        // 0a. A stale "airborne" from the controller while the body stands (see `Support`).
        let ground_mode = loc.mode == shared::flight::MoveMode::Ground && !loc.seated;
        let y = gt.map_or(0.0, |g| g.translation().y);
        if let Some(entered) = sm.support.update(loc.grounded, ground_mode, y, dt)
            && sm.support.overrides <= 20
        {
            let s = sm.support;
            if entered {
                info!(
                    "anim: entity {e} ({}): the controller has called the body airborne for {:.2} s (vy {:+.1} m/s) but it is not moving vertically (measured {:+.2} m/s): animating as grounded (#{})",
                    lib.sets[sm.set].name, s.airborne_s, loc.vertical_speed, s.measured_vy, s.overrides
                );
            } else {
                info!(
                    "anim: entity {e} ({}): back to the controller's ground state (grounded {}, measured vy {:+.2} m/s)",
                    lib.sets[sm.set].name, loc.grounded, s.measured_vy
                );
            }
        }
        if sm.support.supported {
            loc.grounded = true;
            loc.vertical_speed = sm.support.measured_vy;
        }

        // 0. Airtime: the fastest fall, kept as the touchdown speed once grounded.
        if !loc.grounded && loc.mode == shared::flight::MoveMode::Ground {
            sm.air_min_vy = sm.air_min_vy.min(loc.vertical_speed);
        } else if sm.air_min_vy < 0.0 {
            sm.impact = -sm.air_min_vy;
            sm.air_min_vy = 0.0;
        }
        let impact = sm.impact;

        // 1. Transitions (first match from the current state wins).
        let cur = *sm.layers.last().expect("never empty");
        // Riding (broom / mount) or seated: only transitions naming that state's
        // condition, so ground rules (jump, fall, land) never fire mid-ride or mid-sit.
        // Seated takes priority: a mode change can't reach the body while it's pinned
        // to a seat (NPCs only; mode stays Ground throughout).
        let gate: &[Cond] = if loc.seated {
            &[Cond::Seated, Cond::Standing]
        } else {
            match loc.mode {
                shared::flight::MoveMode::Ground => &[],
                shared::flight::MoveMode::Broom => &[Cond::OnBroom],
                shared::flight::MoveMode::MountGround | shared::flight::MoveMode::MountFly => &[Cond::Mounted, Cond::MountFlying],
                shared::flight::MoveMode::Swim => &[Cond::Swimming],
                // rc95: only the traversal transitions while one plays (no fall / land mid-climb).
                shared::flight::MoveMode::Mantle => &[
                    Cond::PhaseIs(shared::flight::MovePhase::StepUp),
                    Cond::PhaseIs(shared::flight::MovePhase::Climb),
                    Cond::PhaseIs(shared::flight::MovePhase::ClimbHigh),
                    Cond::PhaseIs(shared::flight::MovePhase::Vault),
                ],
            }
        };
        if let Some(t) = set.transitions.iter().find(|t| {
            (gate.is_empty() || t.when.iter().any(|c| gate.contains(c)))
                && t.to != cur.state
                && (t.from.is_empty() || t.from.contains(&cur.state))
                && t.when.iter().all(|&c| cond_holds(c, &loc, &cur, set, impact))
        }) {
            sm.start_transition(t.to, t.blend);
        }

        // 2. Crossfade weights.
        let sm = &mut *sm;
        if sm.alpha < 1.0 {
            sm.alpha = if sm.fade > 0.0 { (sm.alpha + adt / sm.fade).min(1.0) } else { 1.0 };
        }
        let n = sm.layers.len();
        for (i, l) in sm.layers.iter_mut().enumerate() {
            l.weight = if i + 1 == n { sm.alpha } else { l.w0 * (1.0 - sm.alpha) };
        }
        if sm.alpha >= 1.0 && n > 1 {
            sm.layers.drain(..n - 1);
        }

        // 3. Clip times and node weights.
        for &node in &set.all_nodes {
            if let Some(a) = player.animation_mut(node) {
                a.set_weight(0.0);
            }
        }
        let (phase0, rate) = (sm.phase0, sm.rate);
        for l in &mut sm.layers {
            l.state_time += adt;
            let st = &set.states[l.state];
            let fresh = std::mem::take(&mut l.fresh);
            match &st.kind {
                StateKind::Clip { clip, node } => {
                    let c = &set.clips[*clip];
                    // A loop runs from the character's own phase at its own rate; one-shots (a jump,
                    // a landing) play from their start at authored speed.
                    let ldt = if c.looping {
                        if fresh {
                            l.clip_time = phase0 * c.duration;
                        }
                        adt * rate
                    } else {
                        adt
                    };
                    l.clip_time = advance(l.clip_time, ldt * st.speed, c.duration, c.looping);
                    put(&mut player, *node, l.weight, l.clip_time);
                }
                StateKind::Blend {
                    param,
                    points,
                    sync,
                    min_rate,
                    max_rate,
                } => {
                    let x = match param {
                        Param::GroundSpeed => loc.ground_speed,
                        Param::VerticalSpeed => loc.vertical_speed,
                        Param::Speed => loc.velocity.length(),
                    };
                    // Neighbours and weight of the upper one.
                    let (a, b, t) = neighbours(points, x);
                    // Synced phase rate: feet travel at x when the blended stride
                    // (metres per cycle) is covered once per cycle.
                    let stride = |p: &BlendPt| {
                        let c = &set.clips[p.clip];
                        c.ref_speed * c.duration
                    };
                    let (sa, sb) = (stride(&points[a]), stride(&points[b]));
                    let (stride_mix, dom) = match (sa > 0.0, sb > 0.0) {
                        (true, true) => (sa + (sb - sa) * t, if t < 0.5 { a } else { b }),
                        (true, false) => (sa, a),
                        (false, true) => (sb, b),
                        (false, false) => (0.0, a),
                    };
                    // The character's own phase and rate (see the `Clip` arm); a synced cycle takes a
                    // quarter of the rate change, its stride being matched to the ground speed.
                    let looping = points.iter().all(|p| set.clips[p.clip].looping);
                    if fresh && looping {
                        l.phase = phase0;
                        l.clip_time = phase0 * set.clips[points[dom].clip].duration;
                    }
                    if *sync && stride_mix > 0.0 {
                        let dur = set.clips[points[dom].clip].duration;
                        let freq = (x.abs() / stride_mix).clamp(min_rate / dur, max_rate / dur);
                        l.phase = (l.phase + adt * freq * st.speed * (1.0 + (rate - 1.0) * 0.25)).fract();
                    }
                    l.clip_time += adt * st.speed * if looping { rate } else { 1.0 };
                    // At or beyond an end point a == b and the single clip gets weight 1.
                    let pair = if a == b { [(a, 1.0), (b, 0.0)] } else { [(a, 1.0 - t), (b, t)] };
                    for (i, w) in pair {
                        if w <= 0.0 {
                            continue;
                        }
                        let p = &points[i];
                        let c = &set.clips[p.clip];
                        let seek = if *sync && c.ref_speed > 0.0 {
                            (l.phase + c.phase_offset).rem_euclid(1.0) * c.duration
                        } else if c.looping {
                            l.clip_time.rem_euclid(c.duration)
                        } else {
                            l.clip_time.min(c.duration)
                        };
                        put(&mut player, p.node, l.weight * w, seek);
                    }
                }
            }
        }
    }
    add_machine_ns(t0);
}

/// Returns (lower index, upper index, weight of upper) for `x` over ascending points.
pub(crate) fn neighbours(points: &[BlendPt], x: f32) -> (usize, usize, f32) {
    let last = points.len() - 1;
    if x <= points[0].value {
        return (0, 0, 0.0);
    }
    if x >= points[last].value {
        return (last, last, 0.0);
    }
    let b = points.iter().position(|p| p.value > x).unwrap_or(last);
    let a = b - 1;
    let t = (x - points[a].value) / (points[b].value - points[a].value);
    (a, b, t)
}

fn advance(t: f32, dt: f32, dur: f32, looping: bool) -> f32 {
    if looping { (t + dt).rem_euclid(dur) } else { (t + dt).clamp(0.0, dur) }
}

#[cfg(test)]
mod strip_tests {
    use super::*;

    /// A stripped clip glb keeps its animations and nothing else.
    #[test]
    fn stripped_clip_glb_keeps_only_its_animations() {
        let mut clips = Assets::<AnimationClip>::default();
        let clip = clips.add(AnimationClip::default());
        let mut g = Gltf {
            scenes: vec![],
            named_scenes: Default::default(),
            meshes: vec![],
            named_meshes: Default::default(),
            materials: vec![],
            named_materials: Default::default(),
            nodes: vec![],
            named_nodes: Default::default(),
            skins: vec![],
            named_skins: Default::default(),
            default_scene: None,
            animations: vec![clip.clone()],
            named_animations: Default::default(),
            source: None,
        };
        g.named_animations.insert("walk".into(), clip.clone());
        assert_eq!(strip_clip_glb(&mut g), (0, 0));
        assert_eq!(g.animations, vec![clip.clone()]);
        assert_eq!(g.named_animations.len(), 1);
        assert!(g.scenes.is_empty() && g.nodes.is_empty() && g.skins.is_empty() && g.default_scene.is_none());
    }

    /// The system initialises and runs in a World, with no set and with an unsettled one.
    #[test]
    fn strip_set_glbs_runs_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Gltf>>().insert_resource(AnimLibrary { sets: vec![] }).add_systems(Update, strip_set_glbs);
        app.update();
        app.update();
    }
}

#[cfg(test)]
mod on_demand_tests {
    use super::*;
    use bevy::world_serialization::WorldAssetRoot;

    fn set(name: &str, on_demand: bool, status: Status) -> SetRt {
        let def: crate::anim::def::AnimSetDef = ron::from_str(r#"(skeleton: "s", root_bone: "root", clip_dir: ".", clips: [], initial: "idle", states: [])"#).unwrap();
        SetRt {
            name: name.into(),
            def: LoadedDef { name: name.into(), file: "x.ron".into(), clip_dir: ".".into(), def },
            source: "animset0".into(),
            gltfs: vec![],
            status,
            compiled: None,
            on_demand,
            shared: false,
            wanted: false,
            stripped: false,
            last_used: 0.0,
            requested: None,
        }
    }

    #[test]
    fn sets_that_share_a_clip_file_are_found() {
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sets = vec![f(&["animset0://a.glb", "animset0://b.glb"]), f(&["animset0://b.glb"]), f(&["animset1://a.glb"]), vec![]];
        assert_eq!(shares_files(&sets), vec![true, true, false, false]);
        assert_eq!(clip_path("animset3", "sub\\walk.glb"), "animset3://sub/walk.glb");
    }

    /// A character of an on-demand set that is not loaded loses its scene root until the set is
    /// ready, and asks for the set; a character of a loaded set is left alone.
    #[test]
    fn scenes_wait_for_their_on_demand_set() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(AnimLibrary { sets: vec![set("biped", false, Status::Ready), set("troll", true, Status::NotStarted)] })
            .add_systems(Update, gate_scenes);
        let troll = app.world_mut().spawn((AnimSet::new("troll"), WorldAssetRoot(Handle::default()))).id();
        let student = app.world_mut().spawn((AnimSet::new("biped"), WorldAssetRoot(Handle::default()))).id();
        let unknown = app.world_mut().spawn((AnimSet::new("nothing"), WorldAssetRoot(Handle::default()))).id();
        app.update();
        let w = app.world();
        assert!(w.get::<WorldAssetRoot>(troll).is_none() && w.get::<HeldScene>(troll).is_some(), "the troll's scene is held");
        assert!(w.get::<WorldAssetRoot>(student).is_some() && w.get::<HeldScene>(student).is_none());
        assert!(w.get::<WorldAssetRoot>(unknown).is_some(), "an unregistered set is not this system's business");
        let lib = w.resource::<AnimLibrary>();
        assert!(lib.sets[1].wanted && lib.sets[1].requested.is_some() && !lib.sets[0].wanted);
        assert!(lib.settled(), "an on-demand set never holds the loading gate");
        // Still loading: still held.
        app.world_mut().resource_mut::<AnimLibrary>().sets[1].status = Status::Loading;
        app.update();
        assert!(app.world().get::<HeldScene>(troll).is_some());
        // Ready: the root comes back (the rig spawns and `attach` binds it).
        app.world_mut().resource_mut::<AnimLibrary>().sets[1].status = Status::Ready;
        app.update();
        let w = app.world();
        assert!(w.get::<WorldAssetRoot>(troll).is_some() && w.get::<HeldScene>(troll).is_none());
        // A failed set lets the scene through too (the character stands unanimated, as before).
        let goblin = app.world_mut().spawn((AnimSet::new("troll"), HeldScene(Handle::default()))).id();
        app.world_mut().resource_mut::<AnimLibrary>().sets[1].status = Status::Failed;
        app.update();
        assert!(app.world().get::<WorldAssetRoot>(goblin).is_some());
    }

    /// With no hold, a ready on-demand set without a character is released on the first check;
    /// one with a character, a set still loading and a preloaded set stay.
    #[test]
    fn idle_on_demand_sets_are_released() {
        // SAFETY (test): set before `hold_s` is first read; only this test reads it.
        unsafe { std::env::set_var("OPENHL_ANIM_HOLD_S", "0") };
        let mut app = App::new();
        let mut loading = set("spider", true, Status::Loading);
        loading.wanted = true;
        let mut idle = set("troll", true, Status::Ready);
        idle.wanted = true;
        idle.stripped = true;
        app.add_plugins(MinimalPlugins)
            .insert_resource(AnimLibrary { sets: vec![set("biped", false, Status::Ready), idle, set("cat", true, Status::Ready), loading] })
            .add_systems(Update, release_idle_sets);
        app.world_mut().spawn(AnimSet::new("cat"));
        app.update();
        let lib = app.world().resource::<AnimLibrary>();
        assert_eq!(lib.sets[0].status, Status::Ready, "preloaded sets are never released");
        assert_eq!(lib.sets[1].status, Status::NotStarted);
        assert!(!lib.sets[1].wanted && !lib.sets[1].stripped && lib.sets[1].compiled.is_none());
        assert_eq!(lib.sets[2].status, Status::Ready, "a set with a character stays");
        assert_eq!(lib.sets[3].status, Status::Loading);
        // The released set loads again when asked: `start_loads` takes wanted, not-started sets only.
        assert!(!lib.sets.iter().any(|s| s.status == Status::NotStarted && (!s.on_demand || s.wanted)));
    }

    /// Stripping: a ready set that shares no file is stripped at once; a sharing set waits for
    /// every preloaded set.
    #[test]
    fn sets_are_stripped_once_no_set_reads_their_nodes_again() {
        let mut app = App::new();
        let mut a = set("biped", false, Status::Ready);
        a.shared = true;
        let mut b = set("npc", false, Status::Loading);
        b.shared = true;
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Gltf>>().insert_resource(AnimLibrary { sets: vec![a, b, set("troll", true, Status::Ready)] }).add_systems(Update, strip_set_glbs);
        app.update();
        let lib = app.world().resource::<AnimLibrary>();
        assert!(!lib.sets[0].stripped && lib.sets[2].stripped);
        app.world_mut().resource_mut::<AnimLibrary>().sets[1].status = Status::Ready;
        app.update();
        let lib = app.world().resource::<AnimLibrary>();
        assert!(lib.sets[0].stripped && lib.sets[1].stripped);
    }
}

#[cfg(test)]
mod support_tests {
    use super::Support;

    const DT: f32 = 1.0 / 60.0;

    /// The owner's case: the controller says airborne (vy -5) while the body stands to the
    /// centimetre; after a quarter second the machine treats it as grounded, and drops the
    /// override the moment the controller agrees or the body really moves.
    #[test]
    fn a_standing_body_called_airborne_is_supported() {
        let mut s = Support::default();
        let mut flips = vec![];
        for i in 0..30 {
            // 32.46..32.86 m: the log's half-metre jitter, well under MOVING_M_S per frame.
            let y = 32.6 + 0.002 * (i % 3) as f32;
            if let Some(f) = s.update(false, true, y, DT) {
                flips.push((i, f));
            }
        }
        assert_eq!(flips.len(), 1, "one override: {flips:?}");
        assert!(flips[0].1 && (14..=16).contains(&flips[0].0), "entered after ~0.25 s: {flips:?}");
        assert!(s.supported && s.overrides == 1);
        // The controller grounds it: back to normal at once.
        assert_eq!(s.update(true, true, 32.6, DT), Some(false));
        assert!(!s.supported);
        // Supported again, then the body really drops (a ledge): override off within a frame.
        for _ in 0..20 {
            s.update(false, true, 32.6, DT);
        }
        assert!(s.supported);
        assert_eq!(s.update(false, true, 32.6 - 0.05, DT), Some(false), "falling at 3 m/s is airborne");
    }

    /// A real jump (apex dwell ~0.1 s under MOVING_M_S) and a real fall never trigger it; broom /
    /// swim modes and a seated body are left alone.
    #[test]
    fn jumps_falls_and_other_modes_are_not_supported() {
        let mut s = Support::default();
        let (mut y, mut vy) = (0.0f32, 4.5f32);
        for _ in 0..80 {
            vy -= 9.8 * DT;
            y += vy * DT;
            assert_eq!(s.update(false, true, y, DT), None, "jump: never supported (vy {vy:.2})");
        }
        let mut s = Support::default();
        let (mut y, mut vy) = (10.0f32, 0.0f32);
        for _ in 0..60 {
            vy -= 9.8 * DT;
            y += vy * DT;
            assert_eq!(s.update(false, true, y, DT), None, "fall: never supported");
        }
        let mut s = Support::default();
        for _ in 0..60 {
            assert_eq!(s.update(false, false, 5.0, DT), None, "not ground mode: untouched");
        }
        // A teleport (hundreds of metres in a frame) is not vertical motion either way.
        let mut s = Support::default();
        for _ in 0..20 {
            s.update(false, true, 0.0, DT);
        }
        assert!(s.supported);
        assert_eq!(s.update(false, true, 500.0, DT), None, "a teleport keeps the state");
    }
}

#[cfg(test)]
mod optional_tests {
    /// Living NPCs: a table / bench / aisle clip the install can't provide drops only its overlays
    /// (its `a|b` fallback takes over); a locomotion or seat clip still fails the set.
    #[test]
    fn overlay_only_clips_are_optional() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/animsets/npc.ron");
        let d: super::super::def::AnimSetDef = ron::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        for c in ["dine_eat1_m", "aisle_m1", "sit_bench_idle", "fidget_1", "task_talk"] {
            assert!(super::optional_clip(&d, c), "{c}");
        }
        for c in ["idle", "walk", "sit_loop", "sit_enter"] {
            assert!(!super::optional_clip(&d, c), "{c}");
        }
    }
}

#[cfg(test)]
mod fidget_tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    /// trailer2: neighbours (consecutive entities, as two NPCs spawned together are) never share a
    /// loop phase or rate; every rate stays within the spread; a seed always gives the same offset.
    #[test]
    fn neighbours_loop_out_of_step() {
        let mut phases = vec![];
        for seed in 0..64u64 {
            // An entity's bits: generation 1, consecutive indices.
            let bits = (1u64 << 32) | (seed + 7);
            let (p, r) = loop_offset(bits);
            assert!((0.0..1.0).contains(&p), "{p}");
            assert!((r - 1.0).abs() <= LOOP_RATE_SPREAD + 1e-6, "{r}");
            assert_eq!(loop_offset(bits), (p, r), "stable");
            phases.push((p, r));
        }
        for w in phases.windows(2) {
            let dp = (w[0].0 - w[1].0).abs();
            assert!(dp.min(1.0 - dp) > 0.01 || (w[0].1 - w[1].1).abs() > 0.002, "neighbours in step: {w:?}");
        }
        // Spread over the cycle, not bunched.
        let mean = phases.iter().map(|p| p.0).sum::<f32>() / phases.len() as f32;
        assert!((0.3..0.7).contains(&mean), "mean phase {mean}");
    }

    fn overlay(name: &str, dur: f32, blend_in: f32, blend_out: f32) -> OverlayRt {
        OverlayRt {
            name: name.into(),
            node: AnimationNodeIndex::new(0),
            speed: 1.0,
            blend_in,
            blend_out,
            start: 0.0,
            end: dur,
            looping: false,
            then: None,
        }
    }

    fn playing(idx: usize) -> ActiveOverlay {
        ActiveOverlay { idx, time: 0.0, weight: 0.0, leaving: false, held: false, cut: false }
    }

    /// The share of the pose the locomotion machine keeps under the running overlays
    /// (`drive_overlays`: each overlay node gets `w / (1 - Σw)` against the machine's 1).
    fn locomotion_share(s: &OverlayState) -> f32 {
        let total: f32 = s.active.iter().map(|a| a.weight).sum::<f32>().min(0.999);
        let over: f32 = s.active.iter().map(|a| a.weight / (1.0 - total)).sum();
        1.0 / (1.0 + over)
    }

    /// Owner RC27 (2026-10-13 17:03:10): `idle_fidget_5` (HL's 12.33 s `Look_LR_Interest` idle
    /// break, a FULL-body overlay) started while standing; 5 s in the player jogged off for 4.6 s
    /// with the machine in `Locomotion` at 4.5 m/s, and slid along in the standing look-around
    /// pose ("I'm walking without moving"). Moving must cut the fidget within FIDGET_CUT_S.
    #[test]
    fn moving_cuts_a_running_idle_fidget() {
        let overlays = vec![overlay("idle_fidget_5", 12.33, 0.35, 0.45), overlay("cast", 1.3, 0.06, 0.3)];
        let mut before_fix = OverlayState::default();
        let mut s = OverlayState::default();
        before_fix.active.push(playing(0));
        s.active.push(playing(0));
        // Standing for 5 s: the fidget owns the pose (as intended while idle).
        for _ in 0..300 {
            before_fix.step(&overlays, DT);
            s.step(&overlays, DT);
        }
        assert!(locomotion_share(&s) < 0.01, "an idle fidget owns the standing pose: {}", locomotion_share(&s));
        // The stuck case: nothing cuts it, so for the next 4.6 s of jogging the locomotion keeps
        // under 1 % of the pose (the legs never cycle).
        for _ in 0..276 {
            before_fix.step(&overlays, DT);
        }
        assert!(locomotion_share(&before_fix) < 0.01, "reproduces the slide: {}", locomotion_share(&before_fix));
        // The fix: the first moving frame cuts it (once), and the locomotion has the body back in
        // FIDGET_CUT_S.
        assert_eq!(s.cut_fidgets(&overlays), 1);
        assert_eq!(s.cut_fidgets(&overlays), 0, "already cut");
        let frames = (FIDGET_CUT_S / DT).ceil() as usize + 1;
        for _ in 0..frames / 2 {
            s.step(&overlays, DT);
        }
        assert!(locomotion_share(&s) > 0.3, "half-way through the cut: {}", locomotion_share(&s));
        for _ in 0..frames {
            s.step(&overlays, DT);
        }
        assert!(s.active.is_empty() && locomotion_share(&s) == 1.0, "cut within {FIDGET_CUT_S} s");
    }

    /// Only idle fidgets are cut by moving: a cast (or a hit reaction, a held Protego) plays on.
    #[test]
    fn moving_keeps_other_overlays() {
        let overlays = vec![overlay("idle_fidget_1", 2.53, 0.35, 0.45), overlay("cast", 1.3, 0.06, 0.3)];
        let mut s = OverlayState::default();
        s.active.push(playing(1));
        for _ in 0..10 {
            s.step(&overlays, DT);
        }
        assert_eq!(s.cut_fidgets(&overlays), 0);
        assert!(s.active.iter().all(|a| !a.leaving && !a.cut));
    }

    /// trailer8: a harvest granted as the player coasts to a stop at the plant played no pick (the
    /// first moving frame cut `interact_harvest` 30 ms in). Coasting inside MOVE_CUT_GRACE_S keeps it;
    /// still moving after that (walking off mid-pick) cuts it, as before.
    #[test]
    fn coasting_into_a_pick_keeps_it() {
        let overlays = vec![overlay("interact_harvest", 5.03, 0.2, 0.3)];
        let mut s = OverlayState::default();
        s.active.push(playing(0));
        for _ in 0..2 {
            s.step(&overlays, DT);
        }
        assert_eq!(s.cut_fidgets(&overlays), 0, "coasting at the start of the pick");
        let frames = (MOVE_CUT_GRACE_S / DT).ceil() as usize;
        for _ in 0..frames {
            s.step(&overlays, DT);
        }
        assert_eq!(s.cut_fidgets(&overlays), 1, "walking off after the grace");
    }

    fn clip(name: &str, trunk_moves: bool) -> ClipRt {
        ClipRt { name: name.into(), duration: 1.0, looping: true, ref_speed: 0.0, phase_offset: 0.0, moves: true, trunk_moves }
    }

    /// render-137 FLY / R3: every LOCAL stall warning was in BroomFly at exactly 28 m/s, where only
    /// HL's turbo pose (trunk held still) is weighted. That is the pose as authored, not a stall;
    /// any weighted clip that moves the trunk (or an unknown node) makes the probe count again.
    #[test]
    fn weighted_trunk_static_follows_the_weighted_clips() {
        let (hover, turbo) = (AnimationNodeIndex::new(1), AnimationNodeIndex::new(2));
        let c = Compiled {
            graph: Handle::default(),
            all_nodes: vec![hover, turbo],
            clips: vec![clip("broom_hover", true), clip("broom_turbo", false)],
            states: vec![StateRt {
                name: "BroomFly".into(),
                speed: 1.0,
                kind: StateKind::Blend {
                    param: Param::Speed,
                    points: vec![BlendPt { value: 0.0, clip: 0, node: hover }, BlendPt { value: 28.0, clip: 1, node: turbo }],
                    sync: false,
                    min_rate: 0.0,
                    max_rate: 2.0,
                },
            }],
            transitions: vec![],
            initial: 0,
            root_bone: "Reference".into(),
            foot_bones: vec![],
            face_bones: vec![],
            overlays: vec![],
            node_clip: [(hover, 0), (turbo, 1)].into_iter().collect(),
        };
        assert!(!c.state_is_static(0), "the state as a whole moves");
        let mut p = AnimationPlayer::default();
        put(&mut p, hover, 0.0, 0.0);
        put(&mut p, turbo, 1.0, 0.3);
        assert!(c.weighted_trunk_static(&p), "turbo alone: posed as authored");
        put(&mut p, hover, 0.2, 0.0);
        assert!(!c.weighted_trunk_static(&p), "hover weighted too: the trunk must move");
        let mut q = AnimationPlayer::default();
        assert!(!c.weighted_trunk_static(&q), "nothing weighted is not static");
        put(&mut q, AnimationNodeIndex::new(9), 1.0, 0.0);
        assert!(!c.weighted_trunk_static(&q), "an unknown node is not static");
    }
}

#[cfg(test)]
mod time_scale_tests {
    use bevy::prelude::*;

    /// `drive` / `drive_overlays` with their `AnimTimeScale` reads initialise next to each other
    /// (B0001: the scale query is read-only and disjoint from the machine's).
    #[test]
    fn drive_systems_initialise_with_time_scale() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(super::drive);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(super::drive_overlays);
        b.initialize(&mut w);
    }
}
