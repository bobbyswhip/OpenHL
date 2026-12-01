//! Robe / coat cloth: HL's Chaos clothing on a piece mesh (`hlassets::decode::cloth`), simulated by
//! [`super::clothsim`] and drawn by GPU skinning.
//!
//! - A bound piece ([`super::DynPiece`]) whose mesh carries clothing (`MeshClothingAssets`, the
//!   `*_ClothJoint` robes and coats) gets a [`RobeCloth`] once its decoded data ([`lookup`], a worker
//!   thread: the clothing assets plus LOD 0's per-section `ClothMappingData`, turned into a
//!   [`SkinPlan`]) and its glTF primitives are in: one [`Inst`] per cloth section (a robe has three:
//!   hood, skirt, sleeves), matched to its primitive by material and vertex count.
//! - [`simulate_cloth`] runs after the dangle-bone pass (`super::simulate`), when every joint's
//!   `GlobalTransform` is final: it skins the sim mesh to the animated pose, steps the solver and
//!   turns every particle into a rigid frame ([`clothsim::particle_frames`]) posed on one joint entity
//!   per particle. The section's primitive is swapped (once) to a shared copy of its mesh skinned to
//!   those particle joints by the mapping's barycentric weights, so the GPU places the render
//!   vertices: no per-frame mesh rewrite. (RC48 rewrote and re-uploaded every robe section's vertex
//!   data each frame: 1-1.5 ms on the render thread plus 1-5 ms on the main thread.)
//! - Budget: at most [`MAX_ROBES`] characters simulate, nearest first: full rate within
//!   [`super::NEAR_M`], every other frame to [`super::FAR_M`]; between steps, and while off screen
//!   (last frame's `ViewVisibility`), the frames ride rigidly on the reference bone. Beyond that (or
//!   hidden, or over the budget) the section gets its original skinned mesh back. Hitches, teleports
//!   and coming back on screen reset to the animated pose.
//! - The sim copy and its particle skin stay a pair ([`mesh_guard`]): a mesh another system puts on
//!   a swapped primitive (the NPC mesh LOD) is kept for when the copy comes off, never drawn under
//!   the particle skin.
//! - `OPENHL_ROBE_CLOTH=0` (or `OPENHL_CLOTH_SIM=0`): off; robes are skinned to their cloth joints as
//!   before (`appearance::cloth`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use bevy::gltf::GltfMaterialName;
use bevy::math::Affine3A;
use bevy::mesh::VertexAttributeValues;
use bevy::mesh::skinning::{SkinnedMesh, SkinnedMeshInverseBindposes};
use bevy::prelude::*;

use super::clothsim::{self, MapVert, Model, SkinPlan, SkinSlot, State};
use super::{DynPiece, FAR_M, HITCH_S, NEAR_M, TELEPORT_M};

/// Characters whose robes simulate at once (nearest first).
pub const MAX_ROBES: usize = 4;

/// `OPENHL_ROBE_CLOTH=0` turns robe cloth off.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("OPENHL_ROBE_CLOTH").is_ok_and(|v| v.trim() == "0");
        if !on {
            info!("animdyn: OPENHL_ROBE_CLOTH=0, robe cloth off");
        }
        on
    })
}

/// rc183 (owner: "hit someone with a spell and they glitched out", a long spike off a student's
/// back): the NPC mesh LOD (`net::npcs::npc_mesh_lod`) swaps a section's `Mesh3d` and leaves its
/// `SkinnedMesh` alone. On a robe section under simulation that put the LOD0 / LOD2 mesh (joint
/// indices into the robe's 110-joint skin) under the particle skin (a hood has 32-57 joints): every
/// vertex weighted past it read another skin's matrices on the GPU and was thrown metres away. With
/// the guard a swapped primitive always shows the sim copy over the particle skin (the other mesh is
/// kept and given back with the original skin), and an unswapped one never shows the copy.
/// `OPENHL_CLOTH_MESH_GUARD=0`: off (the copy is swapped in once and the build-time mesh restored).
pub fn mesh_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_CLOTH_MESH_GUARD").is_ok_and(|v| v.trim() == "0"))
}

pub fn plugin(app: &mut App) {
    if !enabled() {
        return;
    }
    app.init_resource::<ClothStats>()
        .add_systems(Update, build_cloth)
        .add_systems(PostUpdate, (simulate_cloth, report).chain().after(super::simulate).before(bevy::camera::visibility::VisibilitySystems::CheckVisibility))
        .add_systems(PostUpdate, record_culling.after(bevy::camera::visibility::VisibilitySystems::MarkNewlyHiddenEntitiesInvisible));
}

// ---------------------------------------------------------------------------
// HL data, per mesh
// ---------------------------------------------------------------------------

/// One cloth render section of a mesh.
#[derive(Debug)]
pub struct SectionCloth {
    pub material: String,
    pub vertices: usize,
    pub model: Arc<Model>,
    pub plan: Arc<SkinPlan>,
}

/// A mesh's cloth sections (empty: no clothing).
pub type MeshCloth = Arc<Vec<SectionCloth>>;

enum Slot {
    Pending,
    Ready(MeshCloth),
}

fn cache() -> &'static Mutex<HashMap<String, Slot>> {
    static C: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// `mesh`'s cloth sections, once read (`None` while pending; the first call queues the read).
pub fn lookup(mesh: &str) -> Option<MeshCloth> {
    let k = mesh.to_ascii_lowercase();
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    match c.get(&k) {
        Some(Slot::Ready(n)) => return Some(n.clone()),
        Some(Slot::Pending) => return None,
        None => {}
    }
    // Only meshes that can carry clothing are read (the robes and coats); the rest answer at once.
    if !k.contains("clothjoint") && !k.contains("robe") && !k.contains("coat") {
        let empty: MeshCloth = Arc::new(vec![]);
        c.insert(k, Slot::Ready(empty.clone()));
        return Some(empty);
    }
    c.insert(k.clone(), Slot::Pending);
    drop(c);
    queue(mesh.to_owned());
    None
}

/// Seeds the cache (tests).
pub fn insert(mesh: &str, sections: Vec<SectionCloth>) {
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(mesh.to_ascii_lowercase(), Slot::Ready(Arc::new(sections)));
}

fn queue(mesh: String) {
    static TX: OnceLock<Mutex<std::sync::mpsc::Sender<String>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let _ = std::thread::Builder::new().name("animdyn-cloth".into()).spawn(move || {
            while let Ok(mesh) = rx.recv() {
                let s = read(&mesh);
                insert(&mesh, s);
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(mesh);
}

#[cfg(not(target_arch = "wasm32"))]
fn read(mesh: &str) -> Vec<SectionCloth> {
    use hlassets::decode::{cloth, skeletalmesh};
    let t = std::time::Instant::now();
    let Some((p, package)) = crate::skel_native::mesh_package(mesh) else { return vec![] };
    let assets = match cloth::for_mesh(&p, &package) {
        Ok(a) if !a.is_empty() => a,
        Ok(_) => return vec![],
        Err(e) => {
            debug!("animdyn: cloth of {mesh}: {e:#}");
            return vec![];
        }
    };
    let sk = match skeletalmesh::decode(&p, &package, skeletalmesh::Options { lod0_only: true, morphs: false }) {
        Ok(m) => m,
        Err(e) => {
            warn!("animdyn: cloth of {mesh}: mesh unreadable: {e:#}");
            return vec![];
        }
    };
    let Some(lod) = sk.lods.first() else { return vec![] };
    // HL's robe meshes (`*_ClothJoint`) run under `ABP_Robe_ClothJoints_Base`'s cloth interactor.
    let interactor = mesh.to_ascii_lowercase().contains("clothjoint");
    let models: Vec<Arc<Model>> = assets.iter().map(|a| Arc::new(Model::new(a, interactor))).collect();
    let mut out = vec![];
    for (si, s) in lod.sections.iter().enumerate() {
        if s.disabled || s.cloth_mapping.is_empty() || s.cloth_asset < 0 {
            continue;
        }
        let Some(model) = models.get(s.cloth_asset as usize) else { continue };
        // One mapping per render vertex (`bUseMultipleInfluences` is off on HL's robes).
        if s.cloth_mapping.len() != s.num_vertices as usize {
            debug!("animdyn: {mesh} section {si}: {} mappings for {} vertices (multiple influences): skipped", s.cloth_mapping.len(), s.num_vertices);
            continue;
        }
        let map: Vec<MapVert> = s.cloth_mapping.iter().map(MapVert::from_hl).collect();
        if map.iter().any(|m| m.tri.iter().any(|&i| i as usize >= model.len())) {
            warn!("animdyn: {mesh} section {si}: mapping beyond the sim mesh of {}", model.name);
            continue;
        }
        let Some(plan) = clothsim::skin_plan(model, &map) else {
            warn!("animdyn: {mesh} section {si}: over {} skin joints even with kinematic particles on bones: not simulated", clothsim::MAX_SKIN_JOINTS);
            continue;
        };
        out.push(SectionCloth {
            material: hlassets::export::skeletal::material_name(&sk, hlassets::export::skeletal::section_material(lod, si)),
            vertices: s.num_vertices as usize,
            model: model.clone(),
            plan: Arc::new(plan),
        });
    }
    info!(
        "animdyn: {mesh}: cloth {} ({} section(s): {}) read in {:.1} ms",
        assets.iter().map(|a| format!("{} {}p", a.name, a.lod0.positions.len())).collect::<Vec<_>>().join(", "),
        out.len(),
        out.iter().map(|s| format!("{} {}v {}j", s.model.name, s.vertices, s.plan.slots.len())).collect::<Vec<_>>().join(", "),
        t.elapsed().as_secs_f32() * 1000.0
    );
    out
}

#[cfg(target_arch = "wasm32")]
fn read(_mesh: &str) -> Vec<SectionCloth> {
    vec![]
}

// ---------------------------------------------------------------------------
// The creature under a rider
// ---------------------------------------------------------------------------

/// `OPENHL_RIDER_CLOTH=0`: a rider's robe ignores what it rides (rc93: the skirt hung through the
/// mount's back, so from behind it looked balled up at the hips and pulled up between the legs): no
/// collision with the creature / broom, no cloth targets (`appearance::cloth`), no reset on (un)seating.
pub fn rider_cloth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_RIDER_CLOTH").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_RIDER_CLOTH_AIM=0`: keep a rider's robe colliding with what it rides but leave its cloth
/// joints on the legs (no `ClothMountTargets` LookAt, `appearance::cloth`).
pub fn rider_cloth_aim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_RIDER_CLOTH_AIM").is_ok_and(|v| v.trim() == "0"))
}

/// On a rider's visual: what it rides (`net::mount`, `net::broom`). HL's mount handlers
/// (`BP_<Kind>MountHandler`) and broom (`BP_FlyingBroomCapsule`) hand the rider's clothing two things
/// while seated: `ClothMountTargets` (the creature's / broom's `Left` / `Right` / `HipsClothTargetSocket`,
/// which the robe AnimBP's LookAt nodes aim the cloth joints at: `appearance::cloth`) and a physics asset
/// for the cloth to collide with (`CreaturePhysicAssetForRiderCloth` / `BroomPhysicAssetForRiderCloth`).
#[derive(Component, Clone, Debug, PartialEq)]
pub struct ClothMount {
    /// The creature / broom entity (its joints and sockets are named descendants).
    pub root: Entity,
    /// The physics asset's leaf name (`SK_Hippogriff_Rider_Cloth_Physics`).
    pub physics: String,
    /// In the saddle: targets and collision apply.
    pub seated: bool,
}

/// One body of a rider-cloth physics asset: its bone (name) and shape in bone space (m).
#[derive(Clone, Debug, PartialEq)]
pub struct MountCollider {
    pub bone: String,
    pub a: Vec3,
    pub b: Vec3,
    pub ra: f32,
    pub rb: f32,
}

/// Rider-cloth physics assets by lower-case name: `None` while one is being read.
type RiderCache = Mutex<HashMap<String, Option<Arc<Vec<MountCollider>>>>>;

fn rider_cache() -> &'static RiderCache {
    static C: OnceLock<RiderCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The bodies of the rider-cloth physics asset named `physics` (`SK_Hippogriff_Rider_Cloth_Physics`).
/// `None` while pending (the first call reads it on a thread); empty when the install has none.
pub fn mount_colliders(physics: &str) -> Option<Arc<Vec<MountCollider>>> {
    let k = physics.to_ascii_lowercase();
    let mut c = rider_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = c.get(&k) {
        return v.clone();
    }
    c.insert(k.clone(), None);
    drop(c);
    let name = physics.to_owned();
    let _ = std::thread::Builder::new().name("animdyn-rider".into()).spawn(move || {
        let cols = read_mount(&name);
        rider_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(k, Some(Arc::new(cols)));
    });
    None
}

/// Seeds the rider-collision cache (tests).
#[cfg(test)]
pub fn insert_mount_colliders(physics: &str, cols: Vec<MountCollider>) {
    rider_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(physics.to_ascii_lowercase(), Some(Arc::new(cols)));
}

#[cfg(not(target_arch = "wasm32"))]
fn read_mount(name: &str) -> Vec<MountCollider> {
    let Some((p, package)) = crate::skel_native::mesh_package(name) else {
        info!("animdyn: no {name} in the install: its riders' robes collide with nothing there");
        return vec![];
    };
    match hlassets::decode::cloth::physics_colliders(&p, &package) {
        Ok(cs) => {
            let out: Vec<MountCollider> = cs.iter().map(|c| MountCollider { bone: c.bone.clone(), a: clothsim::gl(c.a), b: clothsim::gl(c.b), ra: c.ra * 0.01, rb: c.rb * 0.01 }).collect();
            info!("animdyn: {name}: {} rider cloth collider(s) on {}", out.len(), out.iter().map(|c| c.bone.as_str()).collect::<Vec<_>>().join(" "));
            out
        }
        Err(e) => {
            warn!("animdyn: {name}: {e:#}");
            vec![]
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn read_mount(_name: &str) -> Vec<MountCollider> {
    vec![]
}

/// A robe's creature: the mount entity and its colliders bound to the creature's joint entities.
struct RiderSet {
    root: Entity,
    physics: String,
    cols: Vec<(Entity, MountCollider)>,
}

/// The world-space capsules of `set` this frame (radii scaled with the joint).
fn rider_capsules(set: &RiderSet, gts: &Query<&GlobalTransform, Without<ClothParticle>>, out: &mut Vec<clothsim::WorldCapsule>) {
    out.clear();
    for (e, c) in &set.cols {
        let Ok(g) = gts.get(*e) else { continue };
        let m = g.affine();
        let s = (m.matrix3.x_axis.length() + m.matrix3.y_axis.length() + m.matrix3.z_axis.length()) / 3.0;
        out.push((m.transform_point3(c.a), m.transform_point3(c.b), c.ra * s, c.rb * s));
    }
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// A cloth particle's joint entity (its `GlobalTransform` is the particle's frame).
#[derive(Component)]
pub struct ClothParticle;

/// One simulated cloth section of a piece.
struct Inst {
    plan: Arc<SkinPlan>,
    model: Arc<Model>,
    state: State,
    /// The glTF primitive (its `Mesh3d` and `SkinnedMesh` are swapped while simulating).
    prim: Entity,
    /// The LOD0 mesh the section was matched on (the sim copy is made from it).
    original: Handle<Mesh>,
    original_skin: SkinnedMesh,
    /// The mesh to give back when the sim copy comes off: the last one another system (the NPC /
    /// creature mesh LOD) put on the primitive ([`mesh_guard`]).
    restore: Handle<Mesh>,
    /// The simulated skin (particle joints spawned on first use) and its shared mesh copy.
    sim_skin: Option<SkinnedMesh>,
    sim_mesh: Option<Handle<Mesh>>,
    swapped: bool,
    /// Per model bone slot: (joint, its inverse bind).
    joints: Vec<Option<(Entity, Affine3A)>>,
    /// The reference bone: (skin joint index, entity, inverse bind).
    reference: (u16, Entity, Affine3A),
    /// Per plan particle slot: its frame in the reference bone's space (carried between steps).
    local: Vec<Affine3A>,
}

/// On a piece whose mesh has clothing: its simulated sections.
#[derive(Component, Default)]
pub struct RobeCloth {
    owner: Option<Entity>,
    insts: Vec<Inst>,
    pending_dt: f32,
    root_prev: Option<Vec3>,
    /// Every simulated section was culled last frame ([`record_culling`]): no stepping, the frames
    /// ride on the reference bone; reset when it comes back.
    culled: bool,
    hidden: bool,
    /// The creature its wearer rides (collision), once its joints are found.
    rider: Option<RiderSet>,
    /// Seated on a creature last frame: a change snaps the cloth to the animated pose (HL resets the
    /// clothing when the rider attaches to / detaches from the mount socket).
    seated: bool,
    reset_next: bool,
}

/// Pieces checked for clothing (with or without).
#[derive(Component)]
pub struct ClothChecked;

/// Builds [`RobeCloth`] for pieces whose clothing data and primitives are in.
pub fn build_cloth(
    mut commands: Commands,
    pieces: Query<(Entity, &DynPiece), Without<ClothChecked>>,
    children: Query<&Children>,
    prims: Query<(&Mesh3d, &SkinnedMesh, &GltfMaterialName)>,
    names: Query<&Name>,
    meshes: Res<Assets<Mesh>>,
    binds: Res<Assets<SkinnedMeshInverseBindposes>>,
) {
    for (piece, dp) in &pieces {
        let Some(sections) = lookup(&dp.mesh) else { continue };
        if sections.is_empty() {
            commands.entity(piece).try_insert(ClothChecked);
            continue;
        }
        let mut cands: Vec<(Entity, &Mesh3d, &SkinnedMesh, &str, usize)> = vec![];
        let mut waiting = false;
        for e in children.iter_descendants(piece) {
            let Ok((m, skin, mat)) = prims.get(e) else { continue };
            match meshes.get(&m.0) {
                Some(mesh) => cands.push((e, m, skin, mat.0.as_str(), mesh.count_vertices())),
                None => waiting = true,
            }
        }
        if cands.is_empty() || waiting {
            continue;
        }
        let mut used: Vec<Entity> = vec![];
        let mut insts = vec![];
        let mut not_ready = false;
        for s in sections.iter() {
            let Some(&(prim, m, skin, _, _)) = cands.iter().find(|c| !used.contains(&c.0) && c.3 == s.material && c.4 == s.vertices) else {
                debug!("animdyn: {}: no primitive for cloth section {} ({} v)", dp.mesh, s.material, s.vertices);
                continue;
            };
            let Some(ib) = binds.get(&skin.inverse_bindposes) else {
                not_ready = true;
                break;
            };
            used.push(prim);
            let joint_of = |name: &str| -> Option<(u16, Entity, Affine3A)> {
                skin.joints.iter().enumerate().find(|(_, j)| names.get(**j).is_ok_and(|n| n.as_str() == name)).and_then(|(i, j)| Some((i as u16, *j, Affine3A::from_mat4(*ib.get(i)?))))
            };
            let joints: Vec<Option<(Entity, Affine3A)>> = s.model.bones.iter().map(|b| joint_of(b).map(|(_, e, m)| (e, m))).collect();
            let ref_name = s.model.reference.and_then(|r| s.model.bones.get(r)).map_or("Hips", String::as_str);
            let Some(reference) = joint_of(ref_name).or_else(|| joint_of("Hips")) else {
                debug!("animdyn: {}: no reference joint {ref_name}", dp.mesh);
                continue;
            };
            let missing = joints.iter().take(s.model.bones.len()).filter(|j| j.is_none()).count();
            if missing > 0 {
                debug!("animdyn: {}: cloth {}: {missing} bone(s) not in the skin", dp.mesh, s.model.name);
            }
            // The plan's bone slots need their joints.
            if s.plan.slots.iter().any(|sl| matches!(sl, SkinSlot::Bone(b) if joints.get(*b as usize).is_none_or(|j| j.is_none()))) {
                debug!("animdyn: {}: cloth {}: a skin bone is missing: not simulated", dp.mesh, s.model.name);
                continue;
            }
            insts.push(Inst {
                plan: s.plan.clone(),
                model: s.model.clone(),
                state: State::default(),
                prim,
                original: m.0.clone(),
                original_skin: skin.clone(),
                restore: m.0.clone(),
                sim_skin: None,
                sim_mesh: None,
                swapped: false,
                joints,
                reference,
                local: vec![],
            });
        }
        if not_ready {
            continue;
        }
        if !insts.is_empty() {
            info!("animdyn: {} on {piece}: {} cloth section(s)", dp.mesh, insts.len());
            commands.entity(piece).try_insert(RobeCloth { owner: Some(dp.owner), insts, ..default() });
        }
        commands.entity(piece).try_insert(ClothChecked);
    }
}

/// Frame cost and counts (`report` logs them every 10 s).
#[derive(Resource, Default, Debug)]
pub struct ClothStats {
    pub pieces: usize,
    pub simulated: usize,
    pub particles: usize,
    pub joints: usize,
    pub us: f32,
    window_us: f32,
    window_max: f32,
    window_frames: u32,
    /// Primitives put back to their pair (sim copy + particle skin, or mesh + original skin) after
    /// another system swapped their mesh ([`mesh_guard`]): this window, and ever.
    pub guarded: u32,
    pub guarded_total: u32,
}

/// The GPU-skinned copy of a cloth section's mesh: same vertices, each skinned to its sim triangle's
/// particle joints (or a bone, [`SkinSlot::Bone`]) by the mapping's barycentric weights; and its
/// inverse binds (identity for particles: their frames map mesh model space straight to world).
fn skinned_copy(original: &Mesh, plan: &SkinPlan, bone_ib: impl Fn(u16) -> Affine3A) -> (Mesh, SkinnedMeshInverseBindposes) {
    let mut m = original.clone();
    let n = m.count_vertices();
    let mut joints = plan.joints.clone();
    let mut weights = plan.weights.clone();
    joints.resize(n, [0; 4]);
    weights.resize(n, [0.0; 4]);
    m.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(joints));
    m.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, weights);
    if let Err(e) = m.generate_skinned_mesh_bounds() {
        debug!("animdyn: cloth copy bounds: {e:?}");
    }
    let ib: Vec<Mat4> = plan
        .slots
        .iter()
        .map(|s| match s {
            SkinSlot::Particle(_) => Mat4::IDENTITY,
            SkinSlot::Bone(b) => Mat4::from(bone_ib(*b)),
        })
        .collect();
    (m, SkinnedMeshInverseBindposes::from(ib))
}

/// The shared skinned copies, per (original mesh, section plan).
#[derive(Default)]
pub struct CopyCache(HashMap<(AssetId<Mesh>, usize), (Handle<Mesh>, Handle<SkinnedMeshInverseBindposes>)>);

/// [`simulate_cloth`]'s reused buffers: skin matrices, normals, a rider's mount capsules.
type SimScratch = (Vec<Affine3A>, Vec<Vec3>, Vec<clothsim::WorldCapsule>);

/// Steps every robe in budget and poses its particle joints (see the module docs).
#[allow(clippy::too_many_arguments)]
pub fn simulate_cloth(
    mut commands: Commands,
    time: Res<Time>,
    mut frame: Local<u32>,
    mut copies: Local<CopyCache>,
    mut scratch: Local<SimScratch>,
    cams: Query<(&GlobalTransform, &Camera), (With<Camera3d>, Without<ClothParticle>)>,
    mut pieces: Query<(Entity, &mut RobeCloth, Option<&InheritedVisibility>)>,
    gts: Query<&GlobalTransform, Without<ClothParticle>>,
    rides: Query<&ClothMount>,
    children: Query<&Children>,
    names: Query<&Name>,
    mut particle_joints: Query<&mut GlobalTransform, With<ClothParticle>>,
    mut prims: Query<(&mut Mesh3d, &mut SkinnedMesh)>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut binds: ResMut<Assets<SkinnedMeshInverseBindposes>>,
    mut stats: ResMut<ClothStats>,
) {
    let t0 = std::time::Instant::now();
    *frame = frame.wrapping_add(1);
    let dt = time.delta_secs();
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation());
    // Budget: the nearest visible characters within FAR_M.
    let mut order: Vec<(f32, Entity)> = vec![];
    let mut total = 0;
    for (_, rc, vis) in pieces.iter() {
        total += 1;
        let Some(root) = rc.owner.and_then(|o| gts.get(o).ok()) else { continue };
        let d = cam.map_or(0.0, |c| c.distance(root.translation()));
        if vis.is_none_or(|v| v.get()) && d <= FAR_M && root.translation().is_finite() {
            // Hysteresis: a robe in budget keeps its place against one barely nearer (each swap in
            // or out re-specialises the section's pipelines and reallocates its skin).
            let held = if rc.insts.iter().any(|i| i.swapped) { BUDGET_HYSTERESIS_M } else { 0.0 };
            order.push((d - held, rc.owner.unwrap_or(Entity::PLACEHOLDER)));
        }
    }
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    order.truncate(MAX_ROBES);
    let active: HashMap<Entity, f32> = order.into_iter().map(|(_, e)| (e, cam.zip(gts.get(e).ok()).map_or(0.0, |(c, g)| c.distance(g.translation())))).collect();
    let (mut simulated, mut particles, mut joint_writes) = (0, 0, 0);
    let gravity = Vec3::NEG_Y * 9.81;
    let guard = mesh_guard();
    let (frames, nrm, extra) = &mut *scratch;
    for (piece, mut rc, _) in &mut pieces {
        let owner = rc.owner.unwrap_or(Entity::PLACEHOLDER);
        // What the wearer rides: its rider-cloth collision while seated, and a reset on (un)seating.
        if rider_cloth() {
            let ride = rides.get(owner).ok().filter(|r| r.seated);
            if ride.is_some() != rc.seated {
                rc.seated = ride.is_some();
                rc.reset_next = true;
            }
            match ride {
                Some(r) if rc.rider.as_ref().is_none_or(|s| s.root != r.root || s.physics != r.physics) => {
                    rc.rider = None;
                    if let Some(cols) = mount_colliders(&r.physics) {
                        let bones: HashMap<&str, Entity> = children.iter_descendants(r.root).filter_map(|d| names.get(d).ok().map(|n| (n.as_str(), d))).collect();
                        let bound: Vec<(Entity, MountCollider)> = cols.iter().filter_map(|c| bones.get(c.bone.as_str()).map(|&e| (e, c.clone()))).collect();
                        // (Joints not spawned yet, the creature's scene still loading: retry next frame.)
                        if !bound.is_empty() || cols.is_empty() {
                            rc.rider = Some(RiderSet { root: r.root, physics: r.physics.clone(), cols: bound });
                        }
                    }
                }
                Some(_) => {}
                None => {
                    if rc.rider.is_some() {
                        rc.rider = None;
                    }
                }
            }
        }
        let Some(&dist) = active.get(&owner) else {
            // Out of budget / range: the original skinned mesh, no cost.
            rc.pending_dt = 0.0;
            rc.root_prev = None;
            for inst in &mut rc.insts {
                inst.state.live = false;
                inst.local.clear();
                if inst.swapped {
                    if let Ok((mut m, mut sk)) = prims.get_mut(inst.prim) {
                        m.0 = if guard { inst.restore.clone() } else { inst.original.clone() };
                        *sk = inst.original_skin.clone();
                    }
                    inst.swapped = false;
                } else if guard
                    && let Ok((mut m, mut sk)) = prims.get_mut(inst.prim)
                {
                    // A mesh LOD that took the sim copy for its LOD0 put it back: the LOD0 mesh it stands for.
                    if inst.sim_mesh.as_ref().is_some_and(|h| m.0 == *h) {
                        m.0 = inst.original.clone();
                        inst.restore = inst.original.clone();
                        stats.guarded += 1;
                    }
                    if inst.sim_skin.as_ref().is_some_and(|s| s.inverse_bindposes == sk.inverse_bindposes) {
                        *sk = inst.original_skin.clone();
                    }
                }
            }
            continue;
        };
        rc.pending_dt += dt;
        // Off screen (every simulated section culled last frame): the frames just ride on the reference bone.
        let on_screen = !rc.culled;
        let was_hidden = std::mem::replace(&mut rc.hidden, !on_screen);
        let skip = !on_screen || (dist > NEAR_M && (*frame as u64 + owner.to_bits()) % 2 == 1);
        let (mut reset, mut step_dt) = (false, 0.0);
        if !skip {
            step_dt = std::mem::take(&mut rc.pending_dt);
            let root_pos = gts.get(owner).map(|g| g.translation()).unwrap_or_default();
            let jumped = rc.root_prev.is_some_and(|p| p.distance(root_pos) > TELEPORT_M + 15.0 * step_dt);
            reset = step_dt > HITCH_S || step_dt <= 0.0 || jumped || was_hidden || std::mem::take(&mut rc.reset_next);
            rc.root_prev = Some(root_pos);
            simulated += 1;
        } else if !on_screen {
            rc.pending_dt = 0.0;
            rc.root_prev = None;
        }
        match &rc.rider {
            Some(set) if !skip => rider_capsules(set, &gts, extra),
            _ => extra.clear(),
        }
        let seated = rc.seated;
        for inst in &mut rc.insts {
            let Ok(ref_g) = gts.get(inst.reference.1) else { continue };
            let ref_now = ref_g.affine();
            if !skip || inst.local.is_empty() {
                let skin_m: Vec<Affine3A> = inst.joints.iter().map(|j| j.and_then(|(e, ib)| gts.get(e).ok().map(|g| g.affine() * ib)).unwrap_or(Affine3A::IDENTITY)).collect();
                // Seated: the robe interactor's riding anim drive (`clothsim::riding_config`).
                inst.state.riding = seated;
                if reset || inst.local.is_empty() || !inst.state.live {
                    clothsim::reset(&inst.model, &mut inst.state, &skin_m);
                } else {
                    let bone_world: Vec<Option<Affine3A>> = inst.joints.iter().map(|j| j.and_then(|(e, _)| gts.get(e).ok().map(|g| g.affine()))).collect();
                    clothsim::step(&inst.model, &mut inst.state, &skin_m, &bone_world, extra.as_slice(), step_dt, gravity);
                }
                particles += inst.model.len();
                *nrm = clothsim::normals(&inst.state.x, &inst.model.tris, inst.model.winding);
                clothsim::particle_frames(&inst.model, &inst.state.x, nrm, frames);
                let inv = ref_now.inverse();
                inst.local.clear();
                inst.local.extend(inst.plan.particles().map(|(_, i)| inv * frames[i as usize]));
            }
            // The simulated skin: particle joints (spawned once) plus bone joints, over the shared copy.
            if inst.sim_skin.is_none() {
                let key = (inst.original.id(), Arc::as_ptr(&inst.plan) as usize);
                let (mesh_h, ib_h) = match copies.0.get(&key) {
                    Some(c) => c.clone(),
                    None => {
                        let Some(orig) = meshes.get(&inst.original) else { continue };
                        let joints = &inst.joints;
                        let (m, ib) = skinned_copy(orig, &inst.plan, |b| joints.get(b as usize).copied().flatten().map_or(Affine3A::IDENTITY, |j| j.1));
                        let c = (meshes.add(m), binds.add(ib));
                        copies.0.insert(key, c.clone());
                        c
                    }
                };
                let entities: Vec<Entity> = inst
                    .plan
                    .slots
                    .iter()
                    .map(|s| match s {
                        SkinSlot::Particle(_) => commands.spawn((ClothParticle, GlobalTransform::IDENTITY, ChildOf(piece))).id(),
                        SkinSlot::Bone(b) => inst.joints[*b as usize].map_or(Entity::PLACEHOLDER, |j| j.0),
                    })
                    .collect();
                inst.sim_skin = Some(SkinnedMesh { inverse_bindposes: ib_h, joints: entities });
                inst.sim_mesh = Some(mesh_h);
                // The joint entities exist from the next frame on: pose and swap then.
                continue;
            }
            let Some(skin) = inst.sim_skin.as_ref() else { continue };
            for ((k, _), local) in inst.plan.particles().zip(&inst.local) {
                if let Ok(mut g) = particle_joints.get_mut(skin.joints[k]) {
                    *g = GlobalTransform::from(ref_now * *local);
                    joint_writes += 1;
                }
            }
            if !inst.swapped
                && let (Some(h), Ok((mut m, mut sk))) = (inst.sim_mesh.clone(), prims.get_mut(inst.prim))
            {
                // (What the mesh LOD shows now is what comes back.)
                if m.0 != h {
                    inst.restore = m.0.clone();
                }
                m.0 = h;
                *sk = skin.clone();
                inst.swapped = true;
            } else if inst.swapped
                && guard
                && let (Some(h), Ok((mut m, mut sk))) = (inst.sim_mesh.as_ref(), prims.get_mut(inst.prim))
                && (m.0 != *h || sk.inverse_bindposes != skin.inverse_bindposes)
            {
                // Another system changed the primitive under the particle skin (the NPC mesh LOD):
                // keep its mesh for later, draw the sim copy over its own skin.
                if m.0 != *h {
                    if stats.guarded_total < 8 {
                        info!("animdyn: cloth {}: primitive {} got another mesh while simulated (mesh LOD): kept for when the sim copy comes off", inst.model.name, inst.prim);
                    }
                    inst.restore = m.0.clone();
                    m.0 = h.clone();
                }
                if sk.inverse_bindposes != skin.inverse_bindposes {
                    *sk = skin.clone();
                }
                stats.guarded += 1;
                stats.guarded_total += 1;
            }
        }
    }
    let us = t0.elapsed().as_secs_f32() * 1e6;
    *stats = ClothStats {
        pieces: total,
        simulated,
        particles,
        joints: joint_writes,
        us,
        window_us: stats.window_us + us,
        window_max: stats.window_max.max(us),
        window_frames: stats.window_frames + 1,
        guarded: stats.guarded,
        guarded_total: stats.guarded_total,
    };
}

/// Distance (m) a robe in budget may be beaten by before it gives up its place.
const BUDGET_HYSTERESIS_M: f32 = 3.0;

/// After visibility checking: whether each robe's simulated sections were all culled this frame (read
/// by the next frame's [`simulate_cloth`]; `ViewVisibility` is already reset for the new frame by
/// then). Sections not swapped in, or without visibility, count as seen.
pub fn record_culling(mut pieces: Query<&mut RobeCloth>, vis: Query<&ViewVisibility>) {
    for mut rc in &mut pieces {
        let culled = !rc.insts.iter().any(|i| !i.swapped || vis.get(i.prim).map_or(true, |v| v.get()));
        if rc.culled != culled {
            rc.culled = culled;
        }
    }
}

/// Logs [`ClothStats`] every 10 s of real time.
fn report(time: Res<Time<Real>>, mut next: Local<f32>, mut stats: ResMut<ClothStats>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    if stats.window_frames > 0 && stats.pieces > 0 {
        info!(
            "animdyn: cloth: {} robed piece(s), {} simulated ({} particles, {} joints posed); {:.0} us/frame avg, {:.0} us max over {} frames; {} mesh swap(s) kept off the particle skin",
            stats.pieces,
            stats.simulated,
            stats.particles,
            stats.joints,
            stats.window_us / stats.window_frames as f32,
            stats.window_max,
            stats.window_frames,
            stats.guarded
        );
    }
    stats.guarded = 0;
    stats.window_us = 0.0;
    stats.window_max = 0.0;
    stats.window_frames = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::PrimitiveTopology;
    use hlassets::decode::cloth::{ClothAsset, ClothConfig, ClothSimMesh};

    /// A one-triangle cloth (two free corners) under one bone, and a 3-vertex render section mapped
    /// onto its corners.
    fn tiny() -> (Arc<Model>, Arc<Vec<MapVert>>) {
        let m = ClothSimMesh {
            // A horizontal triangle hinged on its pinned edge (v0-v1): the free corner swings down.
            positions: vec![[0.0, 0.0, 100.0], [0.0, 20.0, 100.0], [20.0, 0.0, 100.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            indices: vec![0, 1, 2],
            max_distance: vec![0.0, 0.0, 30.0],
            backstop_distance: vec![0.0; 3],
            backstop_radius: vec![0.0; 3],
            anim_drive: vec![0.0; 3],
            influences: vec![vec![(0, 1.0)]; 3],
        };
        let a = ClothAsset { name: "robe".into(), bones: vec!["Hips".into()], reference_bone: 0, config: ClothConfig::default(), physics_asset: None, colliders: vec![], lod0: m };
        let model = Arc::new(Model::new(&a, true));
        let corner = |k: usize| {
            let mut w = Vec3::ZERO;
            w[k] = 1.0;
            MapVert { tri: [0, 1, 2], pos: w, pos_d: 0.0, nrm: w, nrm_d: 0.01, tan: w, tan_d: 0.0 }
        };
        (model, Arc::new(vec![corner(0), corner(1), corner(2)]))
    }

    /// The systems initialise; a piece with a cloth section builds its sim, swaps in the GPU-skinned
    /// copy over particle joints within range (skinning it as the GPU does: the pinned corners stay, the
    /// free corner falls), and gets its original mesh and skin back out of range.
    #[test]
    fn build_simulate_and_release() {
        let mut app = App::new();
        app.insert_resource(Time::<()>::default())
            .insert_resource(Time::<Real>::default())
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<ClothStats>()
            .add_systems(Update, build_cloth)
            .add_systems(PostUpdate, (simulate_cloth, report, record_culling).chain());
        let (model, map) = tiny();
        let plan = Arc::new(clothsim::skin_plan(&model, &map).unwrap());
        let rest: Vec<[f32; 3]> = model.rest.iter().map(|v| v.to_array()).collect();
        insert("SK_Test_Robe_ClothJoint", vec![SectionCloth { material: "MI_Robe".into(), vertices: 3, model, plan }]);
        let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, rest.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[0; 4]; 3]));
        mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, vec![[1.0f32, 0.0, 0.0, 0.0]; 3]);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 1.0, 0.0]; 3]);
        let mesh_h = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        let ib_h = app.world_mut().resource_mut::<Assets<SkinnedMeshInverseBindposes>>().add(SkinnedMeshInverseBindposes::from(vec![Mat4::IDENTITY]));
        let w = app.world_mut();
        w.spawn((Camera3d::default(), Camera::default(), GlobalTransform::from_xyz(0.0, 1.0, 3.0)));
        let root = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY)).id();
        let hips = w.spawn((Name::new("Hips"), Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(root))).id();
        let piece = w.spawn((Transform::IDENTITY, DynPiece { mesh: "SK_Test_Robe_ClothJoint".into(), owner: root })).id();
        let prim = w.spawn((ChildOf(piece), Mesh3d(mesh_h.clone()), SkinnedMesh { inverse_bindposes: ib_h.clone(), joints: vec![hips] }, GltfMaterialName("MI_Robe".into()))).id();
        app.update();
        assert!(app.world().get::<RobeCloth>(piece).is_some_and(|r| r.insts.len() == 1), "cloth built");
        for _ in 0..30 {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        }
        let now = app.world().get::<Mesh3d>(prim).unwrap().0.clone();
        assert_ne!(now, mesh_h, "simulated copy swapped in");
        let skin = app.world().get::<SkinnedMesh>(prim).unwrap().clone();
        assert_eq!(skin.joints.len(), 3, "one joint per particle");
        assert!(skin.joints.iter().all(|j| app.world().get::<ClothParticle>(*j).is_some()));
        let meshes = app.world().resource::<Assets<Mesh>>();
        let m = meshes.get(&now).unwrap();
        let ibs = app.world().resource::<Assets<SkinnedMeshInverseBindposes>>().get(&skin.inverse_bindposes).unwrap().to_vec();
        let Some(VertexAttributeValues::Uint16x4(j)) = m.attribute(Mesh::ATTRIBUTE_JOINT_INDEX) else { panic!("joints") };
        let Some(VertexAttributeValues::Float32x4(wt)) = m.attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT) else { panic!("weights") };
        let Some(VertexAttributeValues::Float32x3(pos)) = m.attribute(Mesh::ATTRIBUTE_POSITION) else { panic!("positions") };
        // Skin as the GPU does.
        let skinned = |v: usize| -> Vec3 {
            (0..4)
                .map(|k| {
                    let g = app.world().get::<GlobalTransform>(skin.joints[j[v][k] as usize]).unwrap().affine();
                    (g * Affine3A::from_mat4(ibs[j[v][k] as usize])).transform_point3(Vec3::from(pos[v])) * wt[v][k]
                })
                .sum()
        };
        assert!(skinned(0).distance(Vec3::new(0.0, 1.0, 0.0)) < 1e-4, "pinned corner at its rest: {}", skinned(0));
        assert!(skinned(1).distance(Vec3::new(0.0, 1.0, 0.2)) < 1e-4, "pinned corner at its rest: {}", skinned(1));
        assert!(skinned(2).y < 1.0 - 0.02, "free corner swung down: {}", skinned(2));
        assert!(app.world().resource::<ClothStats>().simulated == 1);
        // Culled: no stepping, the joints still ride on the reference bone; seen again: steps.
        let tick = |app: &mut App| {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        };
        app.world_mut().entity_mut(prim).insert(ViewVisibility::HIDDEN);
        tick(&mut app);
        tick(&mut app);
        let st = app.world().resource::<ClothStats>();
        assert!(st.simulated == 0 && st.joints == 3, "culled: {st:?}");
        app.world_mut().entity_mut(prim).insert(ViewVisibility::VISIBLE);
        tick(&mut app);
        tick(&mut app);
        assert_eq!(app.world().resource::<ClothStats>().simulated, 1, "seen again");
        // Out of range: the original mesh comes back.
        *app.world_mut().get_mut::<GlobalTransform>(root).unwrap() = GlobalTransform::from_xyz(500.0, 0.0, 0.0);
        app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
        app.update();
        assert_eq!(app.world().get::<Mesh3d>(prim).unwrap().0, mesh_h);
        assert_eq!(app.world().get::<SkinnedMesh>(prim).unwrap().joints, vec![hips]);
    }

    /// rc94 rider cloth: a robe whose wearer rides a creature collides with the creature's
    /// `*_Rider_Cloth_Physics` bodies, bound to its joints by name; seating snaps the cloth to the
    /// animated pose; dismounting drops the creature's collision.
    #[test]
    fn rider_robe_collides_with_its_mount() {
        let mut app = App::new();
        app.insert_resource(Time::<()>::default())
            .insert_resource(Time::<Real>::default())
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<ClothStats>()
            .add_systems(Update, build_cloth)
            .add_systems(PostUpdate, (simulate_cloth, report, record_culling).chain());
        let (model, map) = tiny();
        let plan = Arc::new(clothsim::skin_plan(&model, &map).unwrap());
        let rest: Vec<[f32; 3]> = model.rest.iter().map(|v| v.to_array()).collect();
        insert("SK_Rider_Robe_ClothJoint", vec![SectionCloth { material: "MI_Robe".into(), vertices: 3, model, plan }]);
        let physics = "SK_Test_Rider_Cloth_Physics";
        // A sphere (r 0.1 m) on the creature's spine, right under the cloth's free corner.
        insert_mount_colliders(physics, vec![MountCollider { bone: "spine02".into(), a: Vec3::new(0.2, 0.9, 0.0), b: Vec3::new(0.2, 0.9, 0.0), ra: 0.1, rb: 0.1 }]);
        let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, rest);
        mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[0; 4]; 3]));
        mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, vec![[1.0f32, 0.0, 0.0, 0.0]; 3]);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 1.0, 0.0]; 3]);
        let mesh_h = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        let ib_h = app.world_mut().resource_mut::<Assets<SkinnedMeshInverseBindposes>>().add(SkinnedMeshInverseBindposes::from(vec![Mat4::IDENTITY]));
        let w = app.world_mut();
        w.spawn((Camera3d::default(), Camera::default(), GlobalTransform::from_xyz(0.0, 1.0, 3.0)));
        let mount = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY)).id();
        let spine = w.spawn((Name::new("spine02"), Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(mount))).id();
        let root = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY, ClothMount { root: mount, physics: physics.into(), seated: true })).id();
        let hips = w.spawn((Name::new("Hips"), Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(root))).id();
        let piece = w.spawn((Transform::IDENTITY, DynPiece { mesh: "SK_Rider_Robe_ClothJoint".into(), owner: root })).id();
        w.spawn((ChildOf(piece), Mesh3d(mesh_h), SkinnedMesh { inverse_bindposes: ib_h, joints: vec![hips] }, GltfMaterialName("MI_Robe".into())));
        let tick = |app: &mut App| {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        };
        for _ in 0..90 {
            tick(&mut app);
        }
        let rc = app.world().get::<RobeCloth>(piece).unwrap();
        assert!(rc.seated && !rc.reset_next, "seated, reset consumed");
        assert_eq!(rc.rider.as_ref().map(|r| (r.root, r.cols.len(), r.cols[0].0)), Some((mount, 1, spine)), "creature collision bound");
        let x = &rc.insts[0].state.x;
        let centre = Vec3::new(0.2, 0.9, 0.0);
        let r = 0.1 + rc.insts[0].model.config.collision_thickness * 0.01;
        assert!(x[2].distance(centre) >= r - 2e-3, "free corner inside the mount: {} < {r}", x[2].distance(centre));
        // Unseated: no creature collision, and the cloth resets again.
        app.world_mut().get_mut::<ClothMount>(root).unwrap().seated = false;
        tick(&mut app);
        let rc = app.world().get::<RobeCloth>(piece).unwrap();
        assert!(rc.rider.is_none() && !rc.seated);
    }

    /// Whether a primitive's mesh and skin are a pair the GPU can draw: every weighted joint index
    /// inside its skin (`bevy_pbr` reads `joint_matrices[skin_index + index]`, so an index past the
    /// skin's joints reads the next skin's matrices: rc182's spike off a student's back).
    fn drawable(app: &App, prim: Entity) -> Result<(), String> {
        let m = app.world().resource::<Assets<Mesh>>().get(&app.world().get::<Mesh3d>(prim).unwrap().0).ok_or("no mesh")?;
        let skin = app.world().get::<SkinnedMesh>(prim).unwrap();
        let Some(VertexAttributeValues::Uint16x4(j)) = m.attribute(Mesh::ATTRIBUTE_JOINT_INDEX) else { return Err("no joints".into()) };
        let Some(VertexAttributeValues::Float32x4(w)) = m.attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT) else { return Err("no weights".into()) };
        let max = j.iter().zip(w).flat_map(|(j, w)| (0..4).filter(|k| w[*k] > 0.0).map(|k| j[k] as usize)).max().unwrap_or(0);
        if max >= skin.joints.len() {
            return Err(format!("joint index {max} past a {}-joint skin", skin.joints.len()));
        }
        Ok(())
    }

    /// rc183: whatever another system (the NPC / creature mesh LOD) writes into a robe section's
    /// `Mesh3d` — its LOD0 mesh, a LOD2 mesh, the sim copy it took for LOD0 — at any point of the
    /// cloth's life (in budget and swapped, out of budget, back in), the primitive is drawable after
    /// the frame's cloth pass: the sim copy over its particle skin while simulated, the LOD's mesh
    /// over the original skin otherwise. The original skin has more joints than the particle skin,
    /// as HL's robes do (110 against a hood's 32-57), and the LOD meshes use the high ones.
    #[test]
    fn mesh_lod_swaps_never_draw_under_the_particle_skin() {
        let mut app = App::new();
        app.insert_resource(Time::<()>::default())
            .insert_resource(Time::<Real>::default())
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<SkinnedMeshInverseBindposes>>()
            .init_resource::<ClothStats>()
            .add_systems(Update, build_cloth)
            .add_systems(PostUpdate, (simulate_cloth, report, record_culling).chain());
        let (model, map) = tiny();
        let plan = Arc::new(clothsim::skin_plan(&model, &map).unwrap());
        let rest: Vec<[f32; 3]> = model.rest.iter().map(|v| v.to_array()).collect();
        insert("SK_Lod_Robe_ClothJoint", vec![SectionCloth { material: "MI_Robe".into(), vertices: 3, model, plan }]);
        // LOD0 and LOD2 of the section, weighted to the robe's last joints (index 5 of 6).
        let section = |n: usize, joint: u16| {
            let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, rest.iter().cycle().take(n).copied().collect::<Vec<_>>());
            mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[joint, 0, 0, 0]; n]));
            mesh.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, vec![[1.0f32, 0.0, 0.0, 0.0]; n]);
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 1.0, 0.0]; n]);
            mesh
        };
        let (lod0, lod2) = {
            let mut meshes = app.world_mut().resource_mut::<Assets<Mesh>>();
            (meshes.add(section(3, 5)), meshes.add(section(6, 5)))
        };
        let ib_h = app.world_mut().resource_mut::<Assets<SkinnedMeshInverseBindposes>>().add(SkinnedMeshInverseBindposes::from(vec![Mat4::IDENTITY; 6]));
        let w = app.world_mut();
        w.spawn((Camera3d::default(), Camera::default(), GlobalTransform::from_xyz(0.0, 1.0, 3.0)));
        let root = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY)).id();
        let hips = w.spawn((Name::new("Hips"), Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(root))).id();
        let mut joints = vec![hips];
        joints.extend((0..5).map(|k| w.spawn((Name::new(format!("cloth_{k}")), Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(hips))).id()));
        let original_skin = SkinnedMesh { inverse_bindposes: ib_h, joints };
        let piece = w.spawn((Transform::IDENTITY, DynPiece { mesh: "SK_Lod_Robe_ClothJoint".into(), owner: root })).id();
        let prim = w.spawn((ChildOf(piece), Mesh3d(lod0.clone()), original_skin.clone(), GltfMaterialName("MI_Robe".into()))).id();
        let tick = |app: &mut App| {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        };
        let place = |app: &mut App, x: f32| *app.world_mut().get_mut::<GlobalTransform>(root).unwrap() = GlobalTransform::from_xyz(x, 0.0, 0.0);
        let set_mesh = |app: &mut App, h: &Handle<Mesh>| app.world_mut().get_mut::<Mesh3d>(prim).unwrap().0 = h.clone();
        let mesh_now = |app: &App| app.world().get::<Mesh3d>(prim).unwrap().0.clone();
        for _ in 0..4 {
            tick(&mut app);
        }
        let sim = mesh_now(&app);
        assert!(sim != lod0 && sim != lod2, "sim copy swapped in");
        drawable(&app, prim).unwrap();
        // In budget: the LOD swaps in its LOD2 mesh, then its LOD0 back (both orders of rc182).
        let mut broken = 0;
        for h in [&lod2, &lod0, &lod2] {
            set_mesh(&mut app, h);
            // What rc182 drew from here on: the LOD's mesh under the particle skin.
            broken += drawable(&app, prim).is_err() as u32;
            tick(&mut app);
            drawable(&app, prim).unwrap_or_else(|e| panic!("after a LOD swap while simulated: {e}"));
            assert_eq!(mesh_now(&app), sim, "the sim copy is drawn while simulated");
        }
        assert_eq!(broken, 3, "every LOD swap while simulated broke the pair before the cloth pass");
        assert!(app.world().resource::<ClothStats>().guarded_total >= 3);
        // Out of budget: the LOD's last mesh comes back with the original skin.
        place(&mut app, 500.0);
        tick(&mut app);
        assert_eq!(mesh_now(&app), lod2, "the LOD's mesh, not the build-time one");
        assert_eq!(app.world().get::<SkinnedMesh>(prim).unwrap().joints, original_skin.joints);
        drawable(&app, prim).unwrap();
        // Out of budget, a LOD that took the sim copy for LOD0 puts it back: LOD0 is drawn.
        set_mesh(&mut app, &sim);
        tick(&mut app);
        assert_eq!(mesh_now(&app), lod0);
        drawable(&app, prim).unwrap();
        // Back in budget at LOD2: simulated again; leaving gives LOD2 back.
        set_mesh(&mut app, &lod2);
        place(&mut app, 0.0);
        for _ in 0..3 {
            tick(&mut app);
            drawable(&app, prim).unwrap();
        }
        assert_eq!(mesh_now(&app), sim);
        place(&mut app, 500.0);
        tick(&mut app);
        assert_eq!(mesh_now(&app), lod2);
        drawable(&app, prim).unwrap();
    }

    #[test]
    fn non_robe_meshes_answer_at_once() {
        assert!(lookup("SK_Hum_F_Hair_Bun01").is_some_and(|s| s.is_empty()));
    }
}
