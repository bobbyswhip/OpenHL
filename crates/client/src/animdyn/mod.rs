//! Secondary motion of character pieces, the way HL does it: the `AnimDynamics` nodes of each piece
//! mesh's post-process AnimBP (`hlassets::decode::animdyn` has the research), run on the piece's own
//! dangle bones (hair strands, hat brims and feathers, dress panels, scarves, hoods, bags).
//!
//! - A bound piece (players: `appearance::bind_parts`, NPCs / ghosts: `net::npcs::bind_look_pieces`)
//!   gets a [`DynPiece`] via [`mark`]. Its AnimBP is read from the install on a worker thread, once
//!   per mesh ([`lookup`]); then [`build_sims`] maps each node's bone (or `bChain` bone chain) to the
//!   piece's joint entities and gives the piece a [`DynSim`].
//! - [`simulate`] runs after transform propagation: each body's animated target is its parent's fresh
//!   `GlobalTransform` times its rest local transform; [`solver::step`] swings it in the character's
//!   component space (UE's `Component` simulation space), and the bone's and its descendants'
//!   `GlobalTransform`s are rewritten before skinning reads them. Local `Transform`s are never
//!   written, so animation, propagation and the next frame's targets are untouched (no feedback).
//! - Client-side only: nothing is replicated; every client swings what it sees.
//! - Distance LOD (characters, by their root): full rate within [`NEAR_M`], every other frame to
//!   [`FAR_M`] (the skipped frame re-applies the last swing, so it doesn't flicker), frozen at the
//!   animated pose beyond it or when hidden. Large frame hitches and teleports (dungeon swaps,
//!   floo, respawns) reset bodies to the animated pose instead of integrating across the jump.
//! - `OPENHL_CLOTH_SIM=0`: off (no plugin systems; pieces are rigid as before).
//!
//! Robes / coats (the `*_ClothJoint` meshes' Chaos `ClothingAssetCommon`s) simulate in [`cloth`]
//! (`OPENHL_ROBE_CLOTH=0`: off).
//!
//! Not run: the rare `Trail` / `SpringBone` nodes, wind, planar limits (none of HL's
//! human pieces sets one), and the AnimBPs' `BoneDrivenController` / `Constraint` nodes.

pub mod cloth;
pub mod clothsim;
pub mod solver;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use bevy::prelude::*;
use hlassets::decode::animdyn::DynNode;

/// Full-rate simulation within this distance of the camera (m).
pub const NEAR_M: f32 = 20.0;
/// Every other frame up to here; frozen beyond.
pub const FAR_M: f32 = 45.0;
/// A frame longer than this (s) resets instead of integrating.
pub(crate) const HITCH_S: f32 = 0.25;
/// A root that moves farther than this in one frame (m, plus 15 m/s of travel) teleported.
pub(crate) const TELEPORT_M: f32 = 2.0;

/// `OPENHL_CLOTH_SIM=0` turns piece dynamics off.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("OPENHL_CLOTH_SIM").is_ok_and(|v| v.trim() == "0");
        if !on {
            info!("animdyn: OPENHL_CLOTH_SIM=0, hair / dress / hat dynamics off");
        }
        on
    })
}

pub fn plugin(app: &mut App) {
    if !enabled() {
        return;
    }
    app.init_resource::<DynStats>().add_systems(Update, build_sims).add_systems(
        PostUpdate,
        (simulate, report)
            .chain()
            .after(bevy::transform::TransformSystems::Propagate)
            .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
    );
    cloth::plugin(app);
}

// ---------------------------------------------------------------------------
// HL data, per mesh
// ---------------------------------------------------------------------------

enum Slot {
    Pending,
    Ready(Arc<Vec<DynNode>>),
}

fn cache() -> &'static Mutex<HashMap<String, Slot>> {
    static C: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn key(mesh: &str) -> String {
    mesh.to_ascii_lowercase()
}

/// `mesh`'s AnimDynamics nodes, once read (`None` while pending; the first call queues the read).
pub fn lookup(mesh: &str) -> Option<Arc<Vec<DynNode>>> {
    let k = key(mesh);
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    match c.get(&k) {
        Some(Slot::Ready(n)) => return Some(n.clone()),
        Some(Slot::Pending) => return None,
        None => {}
    }
    c.insert(k.clone(), Slot::Pending);
    drop(c);
    queue(k);
    None
}

/// Seeds the cache (tests; pieces with known data).
pub fn insert(mesh: &str, nodes: Vec<DynNode>) {
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key(mesh), Slot::Ready(Arc::new(nodes)));
}

/// One worker thread reads AnimBPs in request order (a crowd's first frames ask for dozens).
fn queue(mesh: String) {
    static TX: OnceLock<Mutex<std::sync::mpsc::Sender<String>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let _ = std::thread::Builder::new().name("animdyn-abp".into()).spawn(move || {
            while let Ok(mesh) = rx.recv() {
                let nodes = read(&mesh);
                insert(&mesh, nodes);
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(mesh);
}

#[cfg(not(target_arch = "wasm32"))]
fn read(mesh: &str) -> Vec<DynNode> {
    let t = std::time::Instant::now();
    let Some((p, package)) = crate::skel_native::mesh_package(mesh) else {
        debug!("animdyn: no package for {mesh}");
        return vec![];
    };
    match hlassets::decode::animdyn::for_mesh(&p, &package) {
        Ok(set) if set.anim_bp.starts_with("/Game/Pawn/") => {
            // The biped's own post-process AnimBP (`ABP_Biped_PostProcess`, on every head / body
            // piece): its AnimDynamics nodes act on rig bones (legs, feet, ears) that our animation
            // runtime owns, and they are gated by gameplay state. Not piece dynamics.
            debug!("animdyn: {mesh}: {} ({} nodes) is the body's AnimBP; skipped", set.anim_bp, set.nodes.len());
            vec![]
        }
        Ok(set) => {
            if !set.nodes.is_empty() || !set.unsupported.is_empty() {
                info!(
                    "animdyn: {mesh}: {} AnimDynamics nodes from {}{} ({:.1} ms)",
                    set.nodes.len(),
                    set.anim_bp,
                    if set.unsupported.is_empty() { String::new() } else { format!(", not run: {}", set.unsupported.join(" ")) },
                    t.elapsed().as_secs_f32() * 1000.0
                );
            }
            set.nodes
        }
        Err(e) => {
            debug!("animdyn: {mesh} ({package}): {e:#}");
            vec![]
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn read(_mesh: &str) -> Vec<DynNode> {
    vec![]
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// A bound piece whose mesh may carry dynamics; `owner` is the character root (component space).
#[derive(Component, Debug, Clone)]
pub struct DynPiece {
    pub mesh: String,
    pub owner: Entity,
}

/// A joint whose pose `simulate` rewrites (a body or a descendant of one).
#[derive(Component)]
pub struct Simulated;

/// Flags `piece` (just bound; its joints are final) for dynamics, dropping any previous sim.
pub fn mark(commands: &mut Commands, piece: Entity, mesh: &str, owner: Entity) {
    if !enabled() {
        return;
    }
    commands.entity(piece).try_remove::<DynSim>().try_insert(DynPiece { mesh: mesh.to_owned(), owner });
}

struct Body {
    bone: Entity,
    rest: Transform,
    params: solver::Params,
    state: solver::State,
    /// Last swung pose relative to the parent (re-applied on skipped frames).
    local: Option<Transform>,
}

enum Op {
    Body(usize),
    /// A joint below a body: re-posed from its parent.
    Follow(Entity),
}

/// The simulation of one piece.
#[derive(Component, Default)]
pub struct DynSim {
    owner: Option<Entity>,
    bodies: Vec<Body>,
    /// Bodies and their descendants, parents first.
    ops: Vec<Op>,
    /// Root position and velocity of the last simulated frame.
    root_prev: Option<(Vec3, Option<Vec3>)>,
    /// Time since the last simulated frame (half-rate LOD).
    pending_dt: f32,
    frozen: bool,
}

impl DynSim {
    #[cfg(test)]
    pub fn bodies(&self) -> usize {
        self.bodies.len()
    }
}

/// Bodies (`bound` alone, or `bound` down to `end`) in the hierarchy, `bound` first.
fn chain(bound: Entity, end: Option<Entity>, parents: &Query<&ChildOf>) -> Vec<Entity> {
    let Some(end) = end else { return vec![bound] };
    let mut path = vec![end];
    let mut cur = end;
    for _ in 0..32 {
        if cur == bound {
            path.reverse();
            return path;
        }
        match parents.get(cur) {
            Ok(p) => {
                cur = p.parent();
                path.push(cur);
            }
            Err(_) => break,
        }
    }
    vec![bound] // `end` is not below `bound`: the bound bone alone
}

/// Builds the sims of pieces whose AnimBP data arrived.
pub fn build_sims(
    mut commands: Commands,
    pieces: Query<(Entity, &DynPiece), Without<DynSim>>,
    children: Query<&Children>,
    skins: Query<&bevy::mesh::skinning::SkinnedMesh>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    transforms: Query<&Transform>,
    rig_joints: Query<(), With<bevy::animation::AnimatedBy>>,
) {
    for (piece, dp) in &pieces {
        let Some(nodes) = lookup(&dp.mesh) else { continue };
        let mut sim = DynSim { owner: Some(dp.owner), ..default() };
        if !nodes.is_empty() {
            // The piece's own joints (after binding, rig-matched joints in the skins are the rig's,
            // which carry `AnimatedBy`: never simulate an animated rig bone).
            let mut by_name: HashMap<&str, Entity> = HashMap::new();
            for e in children.iter_descendants(piece) {
                let Ok(skin) = skins.get(e) else { continue };
                for &j in &skin.joints {
                    if !rig_joints.contains(j)
                        && let Ok(n) = names.get(j)
                    {
                        by_name.entry(n.as_str()).or_insert(j);
                    }
                }
            }
            let mut seen: HashSet<Entity> = HashSet::new();
            for n in nodes.iter() {
                let Some(&bound) = by_name.get(n.bound_bone.as_str()) else { continue };
                let end = n.chain_end.as_deref().and_then(|c| by_name.get(c).copied());
                let params = solver::Params::from_hl(n);
                for bone in chain(bound, end, &parents) {
                    if !seen.insert(bone) || parents.get(bone).is_err() {
                        continue;
                    }
                    let Ok(rest) = transforms.get(bone) else { continue };
                    sim.bodies.push(Body { bone, rest: *rest, params: params.clone(), state: default(), local: None });
                }
            }
            let index: HashMap<Entity, usize> = sim.bodies.iter().enumerate().map(|(i, b)| (b.bone, i)).collect();
            // Top bodies: no body above them. Walk each subtree parents-first.
            let has_body_above = |mut e: Entity| {
                for _ in 0..64 {
                    match parents.get(e) {
                        Ok(p) => e = p.parent(),
                        Err(_) => return false,
                    }
                    if index.contains_key(&e) {
                        return true;
                    }
                }
                false
            };
            let mut queue: std::collections::VecDeque<Entity> = sim.bodies.iter().map(|b| b.bone).filter(|&b| !has_body_above(b)).collect();
            let mut visited: HashSet<Entity> = HashSet::new();
            while let Some(e) = queue.pop_front() {
                if !visited.insert(e) {
                    continue;
                }
                sim.ops.push(match index.get(&e) {
                    Some(&i) => Op::Body(i),
                    None => Op::Follow(e),
                });
                commands.entity(e).try_insert(Simulated);
                if let Ok(c) = children.get(e) {
                    queue.extend(c.iter().filter(|c| transforms.contains(*c)));
                }
            }
            if !sim.bodies.is_empty() {
                debug!("animdyn: {} on {piece}: {} bodies, {} joints posed", dp.mesh, sim.bodies.len(), sim.ops.len());
            }
        }
        commands.entity(piece).try_insert(sim);
    }
}

/// Frame cost and counts (`report` logs them every 10 s).
#[derive(Resource, Default, Debug)]
pub struct DynStats {
    pub pieces: usize,
    pub full: usize,
    pub half: usize,
    pub frozen: usize,
    pub bodies_stepped: usize,
    pub us: f32,
    window_us: f32,
    window_max: f32,
    window_frames: u32,
}

/// Poses every joint of `sim` at its parent's fresh pose times `local(op)`.
fn repose(sim: &DynSim, gts: &mut Query<&mut GlobalTransform, Without<Camera>>, parents: &Query<&ChildOf>, transforms: &Query<&Transform>, last: bool) {
    for op in &sim.ops {
        let (e, local) = match op {
            Op::Body(i) => {
                let b = &sim.bodies[*i];
                (b.bone, if last { b.local.unwrap_or(b.rest) } else { b.rest })
            }
            Op::Follow(e) => match transforms.get(*e) {
                Ok(t) => (*e, *t),
                Err(_) => continue,
            },
        };
        let Ok(p) = parents.get(e) else { continue };
        let Ok(pg) = gts.get(p.parent()).copied() else { continue };
        if let Ok(mut g) = gts.get_mut(e) {
            *g = pg.mul_transform(local);
        }
    }
}

/// Swings every piece's bodies (see the module docs).
pub fn simulate(
    time: Res<Time>,
    mut frame: Local<u32>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut sims: Query<(&mut DynSim, Option<&InheritedVisibility>)>,
    mut gts: Query<&mut GlobalTransform, Without<Camera>>,
    parents: Query<&ChildOf>,
    transforms: Query<&Transform>,
    mut stats: ResMut<DynStats>,
) {
    let t0 = std::time::Instant::now();
    *frame = frame.wrapping_add(1);
    let dt = time.delta_secs();
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation());
    let (mut pieces, mut full, mut half, mut frozen, mut stepped) = (0, 0, 0, 0, 0);
    for (mut sim, vis) in &mut sims {
        if sim.bodies.is_empty() {
            continue;
        }
        pieces += 1;
        let Some(root) = sim.owner.and_then(|o| gts.get(o).ok().copied()) else { continue };
        let root_pos = root.translation();
        let dist = cam.map_or(0.0, |c| c.distance(root_pos));
        let shown = vis.is_none_or(|v| v.get());
        if !shown || dist > FAR_M || !root_pos.is_finite() {
            if !sim.frozen {
                repose(&sim, &mut gts, &parents, &transforms, false);
                let sim = &mut *sim;
                sim.frozen = true;
                sim.root_prev = None;
                sim.pending_dt = 0.0;
                for b in &mut sim.bodies {
                    b.state.live = false;
                    b.local = None;
                }
            }
            frozen += 1;
            continue;
        }
        sim.frozen = false;
        sim.pending_dt += dt;
        if dist > NEAR_M && (*frame as u64 + sim.owner.map_or(0, |o| o.to_bits())) % 2 == 1 {
            repose(&sim, &mut gts, &parents, &transforms, true);
            half += 1;
            continue;
        }
        if dist > NEAR_M {
            half += 1;
        } else {
            full += 1;
        }
        let step_dt = std::mem::take(&mut sim.pending_dt);
        // Component space: the character root. Its acceleration is what the bodies feel of the
        // character starting, stopping and turning (`ComponentLinearAccScale`).
        let mut reset = step_dt > HITCH_S || step_dt <= 0.0;
        let mut comp_acc = Vec3::ZERO;
        if let Some((p0, v0)) = sim.root_prev
            && !reset
        {
            if p0.distance(root_pos) > TELEPORT_M + 15.0 * step_dt {
                reset = true;
            } else {
                let v = (root_pos - p0) / step_dt;
                if let Some(v0) = v0 {
                    comp_acc = root.rotation().inverse() * ((v - v0) / step_dt);
                }
                sim.root_prev = Some((root_pos, Some(v)));
            }
        }
        if reset || sim.root_prev.is_none() {
            sim.root_prev = Some((root_pos, None));
        }
        let root_inv = root.affine().inverse();
        let down = root.rotation().inverse() * Vec3::NEG_Y;
        let sim = &mut *sim;
        for op in &sim.ops {
            match op {
                Op::Body(i) => {
                    let b = &mut sim.bodies[*i];
                    let Ok(p) = parents.get(b.bone) else { continue };
                    let Ok(pg) = gts.get(p.parent()).copied() else { continue };
                    let target = pg.mul_transform(b.rest);
                    let (sc, rc, pc) = GlobalTransform::from(root_inv * target.affine()).to_scale_rotation_translation();
                    if reset {
                        b.state.reset(rc);
                    }
                    let pose = solver::step(&b.params, &mut b.state, rc, pc, comp_acc, down, if reset { 0.0 } else { step_dt });
                    stepped += 1;
                    let g = root.mul_transform(Transform { translation: pose.origin, rotation: pose.rot, scale: sc });
                    b.local = Some(g.reparented_to(&pg));
                    if let Ok(mut out) = gts.get_mut(b.bone) {
                        *out = g;
                    }
                }
                Op::Follow(e) => {
                    let (Ok(p), Ok(t)) = (parents.get(*e), transforms.get(*e)) else { continue };
                    let Ok(pg) = gts.get(p.parent()).copied() else { continue };
                    if let Ok(mut out) = gts.get_mut(*e) {
                        *out = pg.mul_transform(*t);
                    }
                }
            }
        }
    }
    let us = t0.elapsed().as_secs_f32() * 1e6;
    *stats = DynStats {
        pieces,
        full,
        half,
        frozen,
        bodies_stepped: stepped,
        us,
        window_us: stats.window_us + us,
        window_max: stats.window_max.max(us),
        window_frames: stats.window_frames + 1,
    };
}

/// Logs [`DynStats`] every 10 s of real time.
fn report(time: Res<Time<Real>>, mut next: Local<f32>, mut stats: ResMut<DynStats>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    if stats.window_frames > 0 && stats.pieces > 0 {
        info!(
            "animdyn: {} pieces ({} full, {} half-rate, {} frozen), {} bodies stepped; {:.0} us/frame avg, {:.0} us max over {} frames (last {:.0} us)",
            stats.pieces,
            stats.full,
            stats.half,
            stats.frozen,
            stats.bodies_stepped,
            stats.window_us / stats.window_frames as f32,
            stats.window_max,
            stats.window_frames,
            stats.us
        );
    }
    stats.window_us = 0.0;
    stats.window_max = 0.0;
    stats.window_frames = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::decode::animdyn::LinearLimit;

    fn node(bone: &str, end: Option<&str>) -> DynNode {
        DynNode {
            node: "n".into(),
            bound_bone: bone.into(),
            chain_end: end.map(Into::into),
            box_extents: [10.0; 3],
            joint_offset: [-10.0, 0.0, 0.0],
            gravity_scale: 1.0,
            linear_spring: None,
            angular_spring: None,
            linear_damping: None,
            angular_damping: None,
            angular_bias: None,
            linear_types: [LinearLimit::Limited; 3],
            linear_min: [0.0; 3],
            linear_max: [0.0; 3],
            cone: None,
            angular_min: [-30.0; 3],
            angular_max: [30.0; 3],
            acc_scale: [1.0; 3],
            acc_clamp: [100000.0; 3],
            alpha: 1.0,
            sim_space: "Component".into(),
            wind: false,
            lod_threshold: -1,
        }
    }

    /// The systems initialise in a World (no conflicting queries), build a chain from a piece's
    /// skin joints, and swing it: a horizontal strand droops under gravity; a teleport resets it.
    #[test]
    fn systems_initialise_build_and_swing() {
        let mut app = App::new();
        app.insert_resource(Time::<()>::default())
            .insert_resource(Time::<Real>::default())
            .init_resource::<DynStats>()
            .add_systems(Update, build_sims)
            .add_systems(PostUpdate, (simulate, report).chain());
        insert("SK_Test_Hair", vec![node("hair_01", Some("hair_02"))]);
        let w = app.world_mut();
        let root = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY)).id();
        let head = w.spawn((Transform::from_xyz(0.0, 1.6, 0.0), GlobalTransform::from_xyz(0.0, 1.6, 0.0), ChildOf(root))).id();
        // A strand pointing sideways (+X), two bodies and a tip joint.
        let h1 = w.spawn((Name::new("hair_01"), Transform::from_xyz(0.1, 0.0, 0.0), GlobalTransform::from_xyz(0.1, 1.6, 0.0), ChildOf(head))).id();
        let h2 = w.spawn((Name::new("hair_02"), Transform::from_xyz(0.1, 0.0, 0.0), GlobalTransform::from_xyz(0.2, 1.6, 0.0), ChildOf(h1))).id();
        let tip = w.spawn((Name::new("hair_end"), Transform::from_xyz(0.1, 0.0, 0.0), GlobalTransform::from_xyz(0.3, 1.6, 0.0), ChildOf(h2))).id();
        let piece = w.spawn((Transform::IDENTITY, Visibility::Inherited, InheritedVisibility::VISIBLE, DynPiece { mesh: "SK_Test_Hair".into(), owner: root })).id();
        w.spawn((
            ChildOf(piece),
            bevy::mesh::skinning::SkinnedMesh { inverse_bindposes: Handle::default(), joints: vec![h1, h2, tip] },
        ));
        app.update();
        let w = app.world();
        let sim = w.get::<DynSim>(piece).expect("sim built");
        assert_eq!(sim.bodies(), 2);
        assert_eq!(sim.ops.len(), 3);
        assert!(w.get::<Simulated>(tip).is_some());
        // Step at 60 Hz.
        for _ in 0..120 {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        }
        let tip_y = app.world().get::<GlobalTransform>(tip).unwrap().translation().y;
        assert!(tip_y < 1.6 - 0.05, "the strand did not droop: tip at {tip_y}");
        assert!(app.world().resource::<DynStats>().bodies_stepped == 2);
        // Teleport the character 500 m: the bodies reset, nothing is NaN.
        *app.world_mut().get_mut::<GlobalTransform>(root).unwrap() = GlobalTransform::from_xyz(500.0, 0.0, 0.0);
        *app.world_mut().get_mut::<GlobalTransform>(head).unwrap() = GlobalTransform::from_xyz(500.0, 1.6, 0.0);
        app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
        app.update();
        let g = app.world().get::<GlobalTransform>(tip).unwrap().translation();
        assert!(g.is_finite() && (g.x - 500.3).abs() < 0.01 && (g.y - 1.6).abs() < 0.01, "not reset to the animated pose: {g}");
    }

    /// Crowd budget: 60 characters with 18 bodies each (three 3-bone hair chains and nine dress
    /// panels, more than any HL piece set) all at full rate. Prints the cost; release builds assert
    /// it stays well under 1 ms.
    #[test]
    fn crowd_of_sixty_is_cheap() {
        let mut app = App::new();
        app.insert_resource(Time::<()>::default())
            .insert_resource(Time::<Real>::default())
            .init_resource::<DynStats>()
            .add_systems(Update, build_sims)
            .add_systems(PostUpdate, simulate);
        let mut nodes = vec![];
        for s in 0..3 {
            nodes.push(node(&format!("hair_{s}_1"), Some(&format!("hair_{s}_3"))));
        }
        for d in 0..9 {
            nodes.push(node(&format!("dress_{d}"), None));
        }
        insert("SK_Test_Crowd", nodes);
        let mut roots = vec![];
        for c in 0..60 {
            let w = app.world_mut();
            let x = c as f32 * 1.5;
            let root = w.spawn((Transform::from_xyz(x, 0.0, 0.0), GlobalTransform::from_xyz(x, 0.0, 0.0))).id();
            roots.push(root);
            let head = w.spawn((Transform::from_xyz(0.0, 1.6, 0.0), GlobalTransform::from_xyz(x, 1.6, 0.0), ChildOf(root))).id();
            let mut joints = vec![];
            for s in 0..3 {
                let mut parent = head;
                for k in 1..=3 {
                    let j = w.spawn((Name::new(format!("hair_{s}_{k}")), Transform::from_xyz(0.05, -0.05, 0.0), GlobalTransform::IDENTITY, ChildOf(parent))).id();
                    joints.push(j);
                    parent = j;
                }
            }
            for d in 0..9 {
                let a = d as f32 * 0.7;
                joints.push(w.spawn((Name::new(format!("dress_{d}")), Transform::from_xyz(a.cos() * 0.15, -0.7, a.sin() * 0.15), GlobalTransform::IDENTITY, ChildOf(head))).id());
            }
            let piece = w.spawn((Transform::IDENTITY, DynPiece { mesh: "SK_Test_Crowd".into(), owner: root })).id();
            w.spawn((ChildOf(piece), bevy::mesh::skinning::SkinnedMesh { inverse_bindposes: Handle::default(), joints }));
        }
        app.update();
        let mut total = 0.0;
        let frames = 200;
        for f in 0..frames {
            // The crowd walks and turns: every root moves, so every target moves.
            for (i, r) in roots.iter().enumerate() {
                let t = f as f32 / 60.0;
                *app.world_mut().get_mut::<GlobalTransform>(*r).unwrap() =
                    GlobalTransform::from(Transform::from_xyz(i as f32 * 1.5 + t * 2.0, 0.0, (t * 3.0).sin()).with_rotation(Quat::from_rotation_y(t)));
            }
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
            if f >= 20 {
                total += app.world().resource::<DynStats>().us;
            }
        }
        let st = app.world().resource::<DynStats>();
        let mean = total / (frames - 20) as f32;
        println!("animdyn crowd: {} pieces, {} bodies stepped, {mean:.0} us/frame mean", st.pieces, st.bodies_stepped);
        assert_eq!(st.bodies_stepped, 60 * 18);
        if !cfg!(debug_assertions) {
            assert!(mean < 1000.0, "crowd cost {mean} us");
        }
    }

    #[test]
    fn chain_walks_from_bound_to_end() {
        let mut app = App::new();
        let w = app.world_mut();
        let a = w.spawn_empty().id();
        let b = w.spawn(ChildOf(a)).id();
        let c = w.spawn(ChildOf(b)).id();
        let stray = w.spawn_empty().id();
        let mut st: bevy::ecs::system::SystemState<Query<&ChildOf>> = bevy::ecs::system::SystemState::new(w);
        let q = st.get(w).unwrap();
        assert_eq!(chain(a, Some(c), &q), vec![a, b, c]);
        assert_eq!(chain(a, None, &q), vec![a]);
        assert_eq!(chain(a, Some(stray), &q), vec![a]);
    }
}
